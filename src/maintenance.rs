use crate::{auth, session, settings};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

fn children(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.try_exists()? {
        return Ok(vec![]);
    }
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || linked(&meta) {
        return Ok(vec![]);
    }
    let mut paths = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}
fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}
fn old(p: &Path, cutoff: u64) -> bool {
    fs::symlink_metadata(p)
        .and_then(|s| s.modified())
        .is_ok_and(|t| seconds(t) < cutoff)
}
fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}
fn cutoff(days: f64) -> Result<u64> {
    ensure!(
        days.is_finite() && days >= 0.,
        "days must be finite and non-negative"
    );
    Ok(auth::now().saturating_sub((days * 86400.) as u64))
}
pub fn gc(home: &Path, days: f64, dry: bool) -> Result<()> {
    let cutoff = cutoff(days)?;
    let mut known = HashSet::new();
    let mut freed = 0;
    let mut actions = 0;
    let mut clean = |p: &Path, reason: &str| -> Result<()> {
        let m = fs::symlink_metadata(p)?;
        if linked(&m) {
            return Ok(());
        }
        let bytes = crate::diagnostics::tree_bytes(p);
        if !dry {
            if m.is_dir() {
                fs::remove_dir_all(p)?
            } else {
                fs::remove_file(p)?
            }
        }
        freed += bytes;
        actions += 1;
        let label = p.strip_prefix(home)?.to_string_lossy().replace('\\', "/");
        println!(
            "  {} {label}{reason} ({})",
            if dry { "would remove" } else { "removed" },
            crate::diagnostics::size(bytes)
        );
        Ok(())
    };
    for p in children(&home.join("trash"))? {
        let m = fs::symlink_metadata(&p)?;
        if linked(&m) {
            continue;
        }
        let marker = p.join(".trashed-at");
        if old(if marker.is_file() { &marker } else { &p }, cutoff) {
            clean(&p, "")?;
        } else {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if let Some((head, suffix)) = name.rsplit_once('-')
                && suffix.len() == 10
                && suffix.bytes().all(|b| b.is_ascii_digit())
            {
                known.insert(head.to_owned());
            }
            known.insert(name);
        }
    }
    let sessions = children(&home.join("sessions"))?;
    for p in &sessions {
        known.insert(p.file_name().unwrap().to_string_lossy().into_owned());
    }
    for p in children(&home.join("trace"))? {
        if !known.contains(p.file_name().unwrap().to_string_lossy().as_ref()) {
            clean(&p, " (orphaned)")?
        }
    }
    for p in sessions {
        if linked(&fs::symlink_metadata(&p)?) || !p.is_dir() {
            continue;
        }
        let meta = p.join(".state/meta.json");
        if !old(if meta.is_file() { &meta } else { &p }, cutoff) {
            continue;
        }
        let Ok(_lock) = settings::lock(&p, "session.lock", false) else {
            continue;
        };
        let Ok(_other) = settings::lock(&p.join(".state"), "session.lock", false) else {
            continue;
        };
        if meta.is_file() && !old(&meta, cutoff) {
            continue;
        }
        let log = p.join("log");
        for f in children(&log)? {
            let outputs = f.is_dir()
                && f.file_name().is_some_and(|n| n == "outputs")
                && !children(&f)?.is_empty();
            let legacy = f.is_file()
                && f.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("bash-"));
            if outputs || legacy {
                clean(&f, "")?
            }
        }
    }
    for p in children(&home.join("snapshots"))? {
        if linked(&fs::symlink_metadata(&p)?) || !p.is_dir() {
            continue;
        }
        if old(&p, cutoff)
            && let Ok(w) = fs::read_to_string(p.join("workdir"))
            && !Path::new(w.trim()).try_exists()?
        {
            clean(&p, " (missing workdir)")?;
        }
    }
    for p in children(home)? {
        if p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("web.log."))
            && p.is_file()
        {
            clean(&p, "")?
        }
    }
    if actions == 0 {
        println!("Nothing to clean (threshold: {days} days).");
    } else {
        println!(
            "{} {}.",
            if dry { "Would free" } else { "Freed" },
            crate::diagnostics::size(freed)
        );
    }

    Ok(())
}

#[derive(Default)]
struct Totals {
    calls: u64,
    input: u64,
    cache: u64,
    output: u64,
    sessions: BTreeSet<PathBuf>,
    cost: f64,
    unpriced: bool,
}
fn events(path: &Path, mut visit: impl FnMut(Value)) -> Result<()> {
    for line in BufReader::new(fs::File::open(path)?).lines() {
        if let Ok(v) = serde_json::from_str(&line?) {
            visit(v)
        }
    }
    Ok(())
}
fn logs(dir: &Path, cutoff: u64, prefix: &str, out: &mut Vec<PathBuf>) -> Result<()> {
    for p in children(dir)? {
        let m = fs::symlink_metadata(&p)?;
        if linked(&m) {
            continue;
        }
        if m.is_dir() {
            logs(&p, cutoff, prefix, out)?
        } else if p.extension().is_some_and(|e| e == "jsonl")
            && p.file_name().unwrap().to_string_lossy().starts_with(prefix)
            && !old(&p, cutoff)
        {
            out.push(p)
        }
    }
    Ok(())
}
fn num(v: &Value) -> u64 {
    v.as_u64().unwrap_or_default()
}
pub fn stats(home: &Path, days: f64, by_model: bool) -> Result<()> {
    let cutoff = cutoff(days)?;
    let mut totals = BTreeMap::<String, Totals>::new();
    let group = |tool: &str, model: &str| {
        if by_model {
            format!("{tool} · {model}")
        } else {
            tool.to_owned()
        }
    };
    for e in session::entries(home)? {
        if seconds(e.updated) < cutoff {
            continue;
        }
        let cfg = settings::read(&e.dir.join("config.json"))?;
        let v = settings::optional(&e.dir.join(".state/meta.json"))?;
        let g = totals
            .entry(group("Freehand", cfg["model"].as_str().unwrap_or("?")))
            .or_default();
        g.calls += v["model_calls"].as_u64().unwrap_or_else(|| num(&v["turn"]));
        g.input += num(&v["input_tokens"]);
        g.cache += num(&v["cached_tokens"]);
        g.output += num(&v["output_tokens"]);
        g.sessions.insert(e.dir);
        if let Some(cost) = v["cost_usd"].as_f64() {
            g.unpriced |= v["cost_known"] == false;
            g.cost += cost
        } else {
            g.unpriced = true
        }
    }
    let home_dir = std::env::home_dir().unwrap_or_else(|| home.to_owned());
    let mut files = vec![];
    logs(
        &home_dir.join(".codex/sessions"),
        cutoff,
        "rollout-",
        &mut files,
    )?;
    for p in files.drain(..) {
        let mut model = String::from("?");
        let mut u = Value::Null;
        let mut calls = 0;
        events(&p, |v| {
            let ev = &v["payload"];
            if v["type"] == "turn_context"
                && let Some(m) = ev["model"].as_str()
            {
                model = m.into()
            }
            if ev["type"] == "token_count" && ev["info"]["total_token_usage"].is_object() {
                calls += 1;
                u = ev["info"]["total_token_usage"].clone()
            }
        })?;
        if u.is_null() {
            continue;
        }
        let g = totals.entry(group("Codex", &model)).or_default();
        g.calls += calls;
        g.sessions.insert(p);
        add(
            g,
            &model,
            num(&u["input_tokens"]),
            num(&u["cached_input_tokens"]),
            num(&u["cache_write_input_tokens"]),
            num(&u["output_tokens"]),
        );
    }
    logs(&home_dir.join(".claude/projects"), cutoff, "", &mut files)?;
    for p in files {
        let mut seen = HashSet::new();
        events(&p, |v| {
            let m = &v["message"];
            let u = &m["usage"];
            if v["type"] != "assistant" || !u.is_object() {
                return;
            }
            if !seen.insert((m["id"].to_string(), v["requestId"].to_string())) {
                return;
            }
            let model = m["model"].as_str().unwrap_or("?");
            let g = totals.entry(group("Claude Code", model)).or_default();
            g.sessions.insert(p.clone());
            g.calls += 1;
            let cache = num(&u["cache_read_input_tokens"]);
            let write = num(&u["cache_creation_input_tokens"]);
            add(
                g,
                model,
                num(&u["input_tokens"]) + cache + write,
                cache,
                write,
                num(&u["output_tokens"]),
            );
        })?;
    }
    println!(
        "Token use in the last {days} days (Freehand sessions; Codex and Claude Code from their local logs)"
    );
    let width = totals
        .keys()
        .map(|s| s.chars().count())
        .max()
        .unwrap_or(0)
        .max(8);
    println!(
        "{:width$}  sessions   calls     input  cached    output  est. cost at API prices",
        ""
    );
    if totals.is_empty() {
        println!("Nothing recorded in this period.")
    }
    let mut groups: Vec<_> = totals.into_iter().collect();
    groups.sort_by_key(|(_, g)| std::cmp::Reverse(g.input));
    for (name, g) in groups {
        let cached = if g.input > 0 {
            format!("{:.0}%", 100. * g.cache as f64 / g.input as f64)
        } else {
            "-".into()
        };
        println!(
            "{name:width$}  {:>8}  {:>6}  {:>7.2}M  {cached:>6}  {:>7.3}M  ${:.2}{}",
            g.sessions.len(),
            g.calls,
            g.input as f64 / 1e6,
            g.output as f64 / 1e6,
            g.cost,
            if g.unpriced { " + unpriced" } else { "" }
        );
    }
    Ok(())
}
fn add(g: &mut Totals, model: &str, input: u64, cache: u64, write: u64, output: u64) {
    let mut meter = session::Meter {
        cost_usd: Some(0.),
        ..Default::default()
    };
    let c = settings::Config {
        model: model.into(),
        ..Default::default()
    };
    meter.account(&c,&json!({"input_tokens":input,"input_tokens_details":{"cached_tokens":cache,"cache_write_tokens":write},"output_tokens":output}));
    g.input += input;
    g.cache += cache;
    g.output += output;
    if let Some(cost) = meter.cost_usd {
        g.cost += cost
    } else {
        g.unpriced = true
    }
}
