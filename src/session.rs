use crate::{
    auth,
    settings::{self, Config, Provider},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

mod edit;
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Meter {
    pub turn: u64,
    pub tool_calls: u64,
    pub model_calls: u64,
    pub transcript_edits: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub last_context_tokens: u64,
    pub cost_usd: Option<f64>,
    pub partial_cost_usd: f64,
    pub start: u64,
}
impl Meter {
    pub fn account(&mut self, c: &Config, u: &Value) {
        let get = |v: &Value| v.as_u64().unwrap_or(0);
        let (input, output, cache, write) = match c.provider {
            Provider::Anthropic => {
                let cache = get(&u["cache_read_input_tokens"]);
                let write = get(&u["cache_creation_input_tokens"]);
                (
                    get(&u["input_tokens"]) + cache + write,
                    get(&u["output_tokens"]),
                    cache,
                    write,
                )
            }
            Provider::OpenaiChat | Provider::Copilot => (
                get(&u["prompt_tokens"]),
                get(&u["completion_tokens"]),
                get(&u["prompt_tokens_details"]["cached_tokens"]),
                0,
            ),
            Provider::OpenaiResponses => (
                get(&u["input_tokens"]),
                get(&u["output_tokens"]),
                get(&u["input_tokens_details"]["cached_tokens"]),
                get(&u["input_tokens_details"]["cache_write_tokens"]),
            ),
        };
        self.input_tokens += input;
        self.output_tokens += output;
        self.cached_tokens += cache;
        self.cache_write_tokens += write;
        self.last_context_tokens = input;
        let prices: &Value = PRICES.get_or_init(|| {
            serde_json::from_str(include_str!("../assets/pricing.json")).expect("bundled prices")
        });
        let mut rate = if c.pricing_per_token.is_object() {
            &c.pricing_per_token
        } else {
            &prices[&c.model]
        };
        if rate["long"].is_object() && input > rate["long_above"].as_u64().unwrap_or(272000) {
            rate = &rate["long"];
        }
        let cost = if rate.is_object() && u.is_object() {
            let base = rate["input"].as_f64().unwrap_or_default();
            Some(
                input.saturating_sub(cache + write) as f64 * base
                    + cache as f64 * rate["cached_input"].as_f64().unwrap_or_default()
                    + write as f64 * rate["cache_write"].as_f64().unwrap_or(base)
                    + output as f64 * rate["output"].as_f64().unwrap_or_default(),
            )
        } else {
            u["cost_usd"].as_f64().or_else(|| u["cost"].as_f64())
        };
        self.partial_cost_usd =
            self.cost_usd.unwrap_or(self.partial_cost_usd) + cost.unwrap_or(0.0);
        self.partial_cost_usd = (self.partial_cost_usd * 1e6).round_ties_even() / 1e6;
        self.cost_usd = self.cost_usd.and(cost).map(|_| self.partial_cost_usd);
        self.turn += 1;
        self.model_calls += 1;
    }
    pub fn usage(&self) -> Value {
        json!({"model_calls":self.model_calls,"tool_calls":self.tool_calls,"input_tokens":self.input_tokens,"output_tokens":self.output_tokens,"cached_tokens":self.cached_tokens,"cache_write_tokens":self.cache_write_tokens,"cost_usd":self.cost_usd.unwrap_or(self.partial_cost_usd)})
    }
    pub fn line(&self) -> String {
        self.status_line(None)
    }
    pub fn status_line(&self, window: Option<u64>) -> String {
        format!(
            "[harness] turn {} | context {}{} tokens | total in {} (cached {}) out {}{} | {:.1} min elapsed",
            self.turn,
            crate::presentation::number(self.last_context_tokens),
            window
                .map(|n| format!(" / {}", crate::presentation::number(n)))
                .unwrap_or_default(),
            crate::presentation::number(self.input_tokens),
            crate::presentation::number(self.cached_tokens),
            crate::presentation::number(self.output_tokens),
            self.cost_usd
                .map(|c| format!(" | \u{24}{c:.2}"))
                .unwrap_or_default(),
            auth::now().saturating_sub(self.start) as f64 / 60.
        )
    }
}
static PRICES: std::sync::OnceLock<Value> = std::sync::OnceLock::new();

pub struct Entry {
    pub id: String,
    pub cwd: PathBuf,
    pub dir: PathBuf,
    pub updated: SystemTime,
}
pub fn entries(home: &Path) -> Result<Vec<Entry>> {
    let root = home.join("sessions");
    let mut all = Vec::new();
    if root.is_dir() {
        for item in fs::read_dir(root)? {
            let item = item?;
            if !item.file_type()?.is_dir() {
                continue;
            }
            let dir = item.path();
            let file = dir.join("session.json");
            if !file.is_file() {
                continue;
            }
            let Ok(v) = settings::read(&file) else {
                continue;
            };
            let Some(cwd) = v["cwd"].as_str() else {
                continue;
            };
            let updated = fs::metadata(dir.join(".state/meta.json"))
                .or_else(|_| fs::metadata(&file))?
                .modified()?;
            let id = dir.file_name().unwrap().to_string_lossy().into_owned();
            all.push(Entry {
                id,
                cwd: cwd.into(),
                dir,
                updated,
            });
        }
    }
    all.sort_by_key(|e| std::cmp::Reverse(e.updated));
    Ok(all)
}
/// Hide the discovery marker while transferring an idle session. Windows requires
/// child file handles to be closed before their parent directory can move.
fn move_idle(home: &Path, entry: &Entry, target: &Path, to_trash: bool) -> Result<()> {
    let root = home.canonicalize()?;
    ensure!(
        entry.dir.canonicalize()? == root.join("sessions").join(&entry.id),
        "invalid session directory"
    );
    ensure!(!target.try_exists()?, "destination session already exists");
    let lock = settings::lock_existing_dir(&entry.dir, "session.lock", false)?;
    let upstream = settings::lock(&entry.dir.join(".state"), "session.lock", false)?;
    let marker = entry.dir.join("session.json");
    let temporary = format!(".moving-{}.json", uuid::Uuid::new_v4());
    fs::rename(&marker, entry.dir.join(&temporary)).context("hide the session before moving it")?;
    if to_trash && let Err(e) = settings::write(&entry.dir.join(".trashed-at"), b"") {
        fs::rename(entry.dir.join(&temporary), &marker)?;
        return Err(e);
    }
    drop(upstream);
    drop(lock);
    if let Err(e) = fs::rename(&entry.dir, target) {
        fs::rename(entry.dir.join(&temporary), &marker)?;
        if to_trash {
            fs::remove_file(entry.dir.join(".trashed-at"))?;
        }
        return Err(e).context("move the idle session");
    }
    fs::rename(target.join(&temporary), target.join("session.json"))?;
    Ok(())
}
pub fn trash(home: &Path, entry: &Entry) -> Result<()> {
    let trash = home.join("trash");
    fs::create_dir_all(&trash)?;
    ensure!(
        trash.canonicalize()? == home.canonicalize()?.join("trash"),
        "invalid trash directory"
    );
    let mut target = trash.join(&entry.id);
    if target.try_exists()? {
        target = trash.join(format!("{}-{}", entry.id, auth::now()));
    }
    move_idle(home, entry, &target, true)
}
pub fn remove(home: &Path, entry: &Entry) -> Result<()> {
    let trace = home.join("trace").join(&entry.id);
    let have_trace = trace.try_exists()?;
    if have_trace {
        ensure!(
            trace.canonicalize()? == home.canonicalize()?.join("trace").join(&entry.id),
            "invalid trace directory"
        );
    }
    let holder = tempfile::Builder::new()
        .prefix(".removing-")
        .tempdir_in(home)?
        .keep();
    let target = holder.join("session");
    if let Err(err) = move_idle(home, entry, &target, false) {
        // Only remove an empty staging folder. A failed rollback stays recoverable.
        let _ = fs::remove_dir(&holder);
        return Err(err);
    }
    if have_trace && let Err(e) = fs::rename(&trace, holder.join("trace")) {
        fs::rename(&target, &entry.dir)?;
        fs::remove_dir(&holder)?;
        return Err(e.into());
    }
    fs::remove_dir_all(holder).context("delete the session and trace")?;
    Ok(())
}
pub fn find(home: &Path, prefix: &str) -> Result<Entry> {
    ensure!(!prefix.is_empty(), "empty session ID");
    let mut list = entries(home)?
        .into_iter()
        .filter(|e| e.id.starts_with(prefix));
    let first = list.next().context("no matching session")?;
    ensure!(list.next().is_none(), "ambiguous session ID");
    Ok(first)
}
pub fn items(v: Value) -> Result<Vec<Value>> {
    let list = match v {
        Value::Array(a) => a,
        Value::Object(mut o) => match o.remove("items") {
            Some(Value::Array(a)) => a,
            _ => bail!("expected an items array"),
        },
        _ => bail!("expected a transcript object"),
    };
    ensure!(
        list.iter().all(Value::is_object),
        "transcript items must be objects"
    );
    Ok(list)
}
pub struct Session {
    pub id: String,
    pub dir: PathBuf,
    pub cwd: PathBuf,
    pub config: Config,
    pub items: Vec<Value>,
    pub meter: Meter,
    pub trusted: bool,
    pub last_good: Option<Vec<Value>>,
    pub overwritten: Option<crate::snapshots::Backup>,
    guards: Option<(fs::File, fs::File)>,
    released_config: Option<Vec<u8>>,
    saved: Vec<u8>,
}
fn transcript_bytes(items: &[Value]) -> Result<Vec<u8>> {
    let mut raw = crate::mcp::output::pretty(&json!({"items":items}))?.into_bytes();
    raw.push(b'\n');
    Ok(raw)
}
impl Session {
    pub fn new(home: &Path, cwd: &Path, config: Config, trusted: bool) -> Result<Self> {
        Self::create(home, cwd, config, trusted, false)
    }
    pub fn create(
        home: &Path,
        cwd: &Path,
        mut config: Config,
        trusted: bool,
        interactive: bool,
    ) -> Result<Self> {
        config.progress_updates.get_or_insert(interactive);
        let parent = home.join("sessions");
        fs::create_dir_all(&parent)?;
        let (id, dir) = loop {
            let id = format!(
                "{}-{}",
                chrono::Local::now().format("%Y%m%d-%H%M%S"),
                &uuid::Uuid::new_v4().simple().to_string()[..6]
            );
            let dir = parent.join(&id);
            match fs::create_dir(&dir) {
                Ok(()) => break (id, dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        };
        fs::create_dir_all(dir.join("log"))?;
        let guard = settings::lock(&dir, "session.lock", false)?;
        let upstream_guard = settings::lock(&dir.join(".state"), "session.lock", false)?;
        let mut stored = serde_json::to_value(&config)?;
        stored["workdir"] = json!(cwd);
        stored["project_instructions"] = json!(trusted);
        settings::save(&dir.join("config.json"), &stored)?;
        let mut prompt = include_str!("../assets/prompt.md").to_owned();
        if interactive {
            prompt.push_str(crate::compaction::note("interactive"));
        }
        settings::write(&dir.join("prompt.md"), prompt.as_bytes())?;
        let mut s = Self {
            id,
            dir,
            cwd: cwd.into(),
            config,
            items: vec![],
            meter: Meter {
                cost_usd: Some(0.),
                start: auth::now(),
                ..Default::default()
            },
            trusted,
            last_good: None,
            overwritten: None,
            guards: Some((guard, upstream_guard)),
            released_config: None,
            saved: vec![],
        };
        s.persist()?;
        settings::save(
            &s.dir.join("session.json"),
            &json!({"id":s.id,"cwd":cwd,"project":cwd,"interactive":interactive,"trusted":trusted,"created":chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%z").to_string()}),
        )?;
        Ok(s)
    }
    pub fn open(entry: Entry) -> Result<Self> {
        let dir = entry.dir;
        let guard = settings::lock_existing_dir(&dir, "session.lock", false)?;
        let meta = settings::read(&dir.join("session.json"))?;
        let upstream_guard = settings::lock(&dir.join(".state"), "session.lock", false)?;
        let raw_cfg = settings::read(&dir.join("config.json"))?;
        let mut config = Config::from_value(raw_cfg.clone())?;
        config.resolve()?;
        let state = settings::optional(&dir.join(".state/meta.json"))?;
        let transcript = dir.join("transcript.json");
        let raw = if transcript.try_exists()? {
            fs::read(&transcript)?
        } else if state.get("checkpoint").is_some() || state["turn"].as_u64().unwrap_or(0) == 0 {
            let raw = transcript_bytes(
                &state
                    .get("checkpoint")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            )?;
            settings::write(&transcript, &raw)?;
            raw
        } else {
            bail!("saved session transcript is missing")
        };
        let (items, saved) = if let Some(checkpoint) = state.get("checkpoint") {
            let items = items(checkpoint.clone())?;
            let saved = transcript_bytes(&items)?;
            // A crash between the checkpoint and the projection can leave the old projection on disk.
            // Any other difference is a user edit; the runner adopts it before appending new messages.
            if raw != saved && state["previous_sha"] == format!("{:x}", Sha256::digest(&raw)) {
                settings::write(&transcript, &saved)?;
            }
            (items, saved)
        } else {
            (items(serde_json::from_slice(&raw)?)?, raw)
        };
        let mut meter: Meter = serde_json::from_value(state.clone())?;
        if state.get("model_calls").is_none() {
            meter.model_calls = meter.turn;
        }
        if meter.start == 0 {
            meter.start = state["t0"]
                .as_f64()
                .map(|v| v as u64)
                .unwrap_or_else(auth::now);
        }
        if state["cost_known"] == false {
            meter.partial_cost_usd = meter.cost_usd.unwrap_or(meter.partial_cost_usd);
            meter.cost_usd = None;
        }

        let good_path = dir.join(".state/rollback.json");
        let last_good = if good_path.is_file() {
            Some(self::items(settings::read(&good_path)?)?)
        } else {
            None
        };
        Ok(Self {
            id: entry.id,
            dir,
            cwd: entry.cwd,
            config,
            items,
            meter,
            trusted: meta["trusted"]
                .as_bool()
                .unwrap_or(raw_cfg["project_instructions"] == true),
            last_good,
            overwritten: None,
            guards: Some((guard, upstream_guard)),
            released_config: None,
            saved,
        })
    }
    /// A terminal owns the session during an operation. While waiting for a person
    /// both the Microsoft CLI and other Rust processes may complete another turn.
    pub fn release_for_input(&mut self) -> Result<()> {
        if self.guards.is_some() {
            self.released_config = Some(fs::read(self.dir.join("config.json"))?);
            self.guards.take();
        }
        Ok(())
    }
    pub fn resume_operation(&mut self) -> Result<()> {
        if self.guards.is_some() {
            return Ok(());
        }
        ensure!(
            self.dir.join("session.json").is_file(),
            "the saved session was removed"
        );
        let mut current = Self::open(Entry {
            id: self.id.clone(),
            dir: self.dir.clone(),
            cwd: self.cwd.clone(),
            updated: SystemTime::now(),
        })?;
        if self.released_config.as_deref()
            == Some(fs::read(self.dir.join("config.json"))?.as_slice())
        {
            current.config = self.config.clone();
        }
        current.overwritten = self.overwritten.take();
        *self = current;
        Ok(())
    }
    pub fn save_config(&self) -> Result<()> {
        let path = self.dir.join("config.json");
        let mut cfg = settings::optional(&path)?;
        cfg.as_object_mut().unwrap().extend(
            serde_json::to_value(&self.config)?
                .as_object()
                .unwrap()
                .clone(),
        );
        settings::save(&path, &cfg)
    }
    pub fn persist(&mut self) -> Result<()> {
        let raw = transcript_bytes(&self.items)?;
        let mut state = settings::optional(&self.dir.join(".state/meta.json"))?;
        let own = serde_json::to_value(&self.meter)?;
        state
            .as_object_mut()
            .unwrap()
            .extend(own.as_object().unwrap().clone());
        state["cost_known"] = json!(self.meter.cost_usd.is_some());
        state["cost_usd"] = json!(self.meter.cost_usd.unwrap_or(self.meter.partial_cost_usd));
        state["t0"] = json!(self.meter.start);
        if !state["session_id"].is_string() {
            state["session_id"] = uuid::Uuid::new_v4().to_string().into();
        }
        state["transcript_sha"] = format!("{:x}", Sha256::digest(&raw)).into();
        state["transcript_edit_pending"] = self.last_good.is_some().into();
        state["checkpoint"] = json!(self.items);
        state["previous_sha"] = json!(format!("{:x}", Sha256::digest(&self.saved)));
        settings::save(&self.dir.join(".state/meta.json"), &state)?;
        settings::write(&self.dir.join("transcript.json"), &raw)?;
        self.saved = raw;
        Ok(())
    }
    pub fn edit(&mut self, event: &mut impl FnMut(Value)) -> Result<()> {
        if let Some(note) = self.adopt_edit("between turns", 0, event)? {
            crate::provider::append_note(&mut self.items, &self.config, &note);
        }
        Ok(())
    }
    pub fn adopt_edit(
        &mut self,
        when: &str,
        tail: usize,
        event: &mut impl FnMut(Value),
    ) -> Result<Option<String>> {
        let path = self.dir.join("transcript.json");
        if !path.try_exists()? {
            return Ok(None);
        }
        let raw = fs::read(&path)?;
        if raw == self.saved {
            return Ok(None);
        }
        let parsed = serde_json::from_slice(&raw)
            .map_err(anyhow::Error::from)
            .and_then(items);
        let new = match parsed {
            Ok(v) => v,
            Err(e) => {
                self.persist()?;
                return Ok(Some(format!(
                    "[harness] transcript.json was edited but could not be loaded ({e}); the previous transcript is used."
                )));
            }
        };
        let before = self.items.len();
        let after = new.len();
        let (b, bi) = edit::size(&self.items);
        let (a, ai) = edit::size(&new);
        let t0 = self.meter.last_context_tokens;
        let t1 = if t0 > 0 && b > 0 {
            Some(
                (t0.saturating_sub((bi * 1500) as u64) as f64 * a as f64 / b as f64
                    + (ai * 1500) as f64)
                    .round_ties_even() as u64,
            )
        } else {
            None
        };
        let viewed = if when == "between turns" {
            None
        } else {
            edit::viewed(&self.items, &new)
        };
        let metrics = json!({"type":"context_edit","when":when,"before":before,"after":after,"bytes_before":self.saved.len(),"bytes_after":raw.len(),"tokens_before":(t0>0).then_some(t0),"tokens_after_est":t1,"images_before":bi,"images_after":ai,"viewed":viewed});
        if self.last_good.is_none() {
            settings::save(&self.dir.join(".state/rollback.json"), &self.items)?;
            self.last_good = Some(self.items.clone());
        }
        crate::trace::edit(&self.dir, self.meter.turn, when, &self.items, &new)?;
        crate::history::journal::write(
            &self.dir,
            &[
                json!({"kind":"transcript_edit","when":when,"items_before":before,"items_after":after,"tail":tail,"tokens_before":t0,"tokens_after_est":t1,"ts":crate::auth::now()}),
            ],
        )?;
        self.items = new;
        self.saved = raw;
        self.meter.transcript_edits += 1;
        event(metrics);
        let kept = if tail == 0 {
            String::new()
        } else {
            format!("; the {tail} items of the current turn were appended after them")
        };
        Ok(Some(format!(
            "[harness] loaded your edited transcript.json ({before} -> {after} items{kept})."
        )))
    }
    pub fn accept(&mut self) -> Result<()> {
        if self.last_good.take().is_some() {
            let path = self.dir.join(".state/rollback.json");
            if path.try_exists()? {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trash_refuses_busy_sessions_and_moves_the_idle_manifest() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("state");
        let session = Session::new(&home, root.path(), Config::default(), false).unwrap();
        let entry = find(&home, &session.id).unwrap();
        assert!(trash(&home, &entry).is_err());
        assert!(entry.dir.join("session.json").is_file());
        drop(session);
        trash(&home, &entry).unwrap();
        let moved = home.join("trash").join(&entry.id);
        assert!(moved.join(".trashed-at").is_file());
        assert!(moved.join("session.json").is_file());
        assert!(find(&home, &entry.id).is_err());
    }
}
