use crate::{provider, session::Session, settings};
use anyhow::Result;
use serde_json::json;
use std::{io::Write, path::Path, time::Duration};

pub fn finish(home: &Path, s: &Session, task: &str, answer: &str, elapsed: Duration) -> Result<()> {
    let opts = settings::optional(&home.join("config.json"))?;
    if elapsed >= Duration::from_secs(30) && opts["notify"] != "off" {
        let mut bell = true;
        #[cfg(target_os = "macos")]
        if opts["notify"] == "system" {
            bell = !std::process::Command::new("osascript")
                .args([
                    "-e",
                    "display notification \"Turn completed\" with title \"Freehand\"",
                ])
                .status()
                .is_ok_and(|s| s.success());
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = &mut bell;
        }
        if bell {
            eprint!("\x07");
            let _ = std::io::stderr().flush();
        }
    }
    let path = s.dir.join("session.json");
    let mut meta = settings::read(&path)?;
    if meta["title"].is_string() {
        return Ok(());
    }
    let first = task
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(90)
        .collect::<String>();
    meta["title"] = first.clone().into();
    meta["auto_title"] = true.into();
    settings::save(&path, &meta)?;
    if opts["session_titles"] == "off" {
        return Ok(());
    }
    let mut cfg = s.config.clone();
    cfg.reasoning_effort = Some("low".into());
    cfg.max_output_tokens = Some(48);
    cfg.request_max_retries = 0;
    cfg.stream_max_retries = 0;
    cfg.unbounded_connection_retries = false;
    cfg.stream_idle_timeout_ms = 10000;
    let prompt = format!(
        "User: {}\nAssistant: {}",
        task.chars().take(700).collect::<String>(),
        answer.chars().take(1000).collect::<String>()
    );
    let home = home.to_owned();
    std::thread::spawn(move || {
        let _ = (|| -> Result<()> {
            let http = provider::client(&cfg)?;
            let sid = uuid::Uuid::new_v4().to_string();
            let ep = provider::Endpoint {
                ends: Default::default(),
                home: &home,
                id: &sid,
                http: &http,
                config: &cfg,
                live: None,
            };
            let r = ep.with_tools(
                "Give this conversation a short title. Reply only with the title.",
                &[cfg.provider.message(&prompt, false)],
                false,
                &mut |_| {},
            )?;
            let title = r
                .text
                .trim()
                .trim_matches(['"', '*'])
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(90)
                .collect::<String>();
            if title.is_empty() {
                return Ok(());
            }
            let _guard = settings::lock(path.parent().unwrap(), "title.lock", true)?;
            let mut meta = settings::read(&path)?;
            if meta["title"] == first && meta["auto_title"] == true {
                meta["title"] = json!(title);
                settings::save(&path, &meta)?
            }
            Ok(())
        })();
    });
    Ok(())
}
