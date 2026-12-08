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

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Meter {
    pub turn: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub last_context_tokens: u64,
    pub cost_usd: Option<f64>,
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
        self.cost_usd = self.cost_usd.zip(cost).map(|(a, b)| a + b);
        self.turn += 1;
    }
    pub fn line(&self) -> String {
        format!(
            "[harness] turn {} | context {} tokens | total in {} (cached {}) out {}{} | {:.1} min elapsed",
            self.turn,
            self.last_context_tokens,
            self.input_tokens,
            self.cached_tokens,
            self.output_tokens,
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
            let dir = item?.path();
            let file = dir.join("session.json");
            if !file.is_file() {
                continue;
            }
            let v = settings::read(&file)?;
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
    _guard: fs::File,
    _upstream_guard: fs::File,
    saved: Vec<u8>,
}
fn transcript_bytes(items: &[Value]) -> Result<Vec<u8>> {
    let mut raw = serde_json::to_vec_pretty(&json!({"items":items}))?;
    raw.push(b'\n');
    Ok(raw)
}
impl Session {
    pub fn new(home: &Path, cwd: &Path, config: Config, trusted: bool) -> Result<Self> {
        let id = uuid::Uuid::new_v4().to_string();
        let dir = home.join("sessions").join(&id);
        fs::create_dir_all(&dir)?;
        let guard = settings::lock(&dir, "session.lock", false)?;
        let upstream_guard = settings::lock(&dir.join(".state"), "session.lock", false)?;
        let mut stored = serde_json::to_value(&config)?;
        stored["workdir"] = json!(cwd);
        stored["project_instructions"] = json!(trusted);
        settings::save(&dir.join("config.json"), &stored)?;
        settings::write(
            &dir.join("prompt.md"),
            include_bytes!("../assets/prompt.md"),
        )?;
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
            _guard: guard,
            _upstream_guard: upstream_guard,
            saved: vec![],
        };
        s.persist()?;
        settings::save(
            &s.dir.join("session.json"),
            &json!({"id":s.id,"cwd":cwd,"trusted":trusted}),
        )?;
        Ok(s)
    }
    pub fn open(entry: Entry) -> Result<Self> {
        let dir = entry.dir;
        let guard = settings::lock(&dir, "session.lock", false)?;
        let upstream_guard = settings::lock(&dir.join(".state"), "session.lock", false)?;
        let raw_cfg = settings::read(&dir.join("config.json"))?;
        let mut config = Config::from_value(raw_cfg.clone())?;
        config.resolve()?;
        let meta = settings::read(&dir.join("session.json"))?;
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
        if meter.start == 0 {
            meter.start = state["t0"]
                .as_f64()
                .map(|v| v as u64)
                .unwrap_or_else(auth::now);
        }
        if state["cost_known"] == false {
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
            _guard: guard,
            _upstream_guard: upstream_guard,
            saved,
        })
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
        state["checkpoint"] = json!(self.items);
        state["previous_sha"] = json!(format!("{:x}", Sha256::digest(&self.saved)));
        settings::save(&self.dir.join(".state/meta.json"), &state)?;
        settings::write(&self.dir.join("transcript.json"), &raw)?;
        self.saved = raw;
        Ok(())
    }
    pub fn edit(&mut self, event: &mut impl FnMut(Value)) -> Result<()> {
        let mut raw = fs::read(self.dir.join("transcript.json"))?;
        if raw == self.saved {
            return Ok(());
        }
        let changed = serde_json::from_slice(&raw)
            .map_err(anyhow::Error::from)
            .and_then(items);
        match changed {
            Ok(new) => {
                let before = self.items.len();
                let after = new.len();
                if self.last_good.is_none() {
                    self.last_good = Some(self.items.clone());
                    settings::save(&self.dir.join(".state/rollback.json"), &self.items)?;
                }
                self.items = new;
                event(
                    json!({"type":"context_edit","before":before,"after":after,"when":"before the call"}),
                );
                std::mem::swap(&mut raw, &mut self.saved);
            }
            Err(e) => {
                eprintln!("Ignored invalid transcript edit: {e}");
                self.persist()?
            }
        }
        Ok(())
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
