use crate::{
    auth, services,
    settings::{self, Config, Provider},
    shell,
};
use anyhow::Result;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub fn command_path(name: &str) -> Option<PathBuf> {
    let name = Path::new(name);
    if name.components().count() > 1 {
        return name.is_file().then(|| name.into());
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).find_map(|p| {
        let candidate = p.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = candidate.with_extension("exe");
            if exe.is_file() {
                return Some(exe);
            }
        }
        None
    })
}
pub fn command_text(cmd: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(cmd).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
fn acct(data: &Value) -> Option<&Value> {
    data["active"]
        .as_str()
        .and_then(|id| data["accounts"].get(id))
        .filter(|a| a["refresh_token"].as_str().is_some_and(|t| !t.is_empty()))
}
fn proxy_display(value: &str) -> String {
    let Some((prefix, server)) = value.rsplit_once('@') else {
        return value.into();
    };
    let scheme = prefix
        .split_once("://")
        .filter(|(scheme, _)| {
            scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        })
        .map_or("", |(scheme, _)| &prefix[..scheme.len() + 3]);
    format!("{scheme}***@{server}")
}
fn env_key(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|s| !s.is_empty())
}
fn copilot_ready(home: &Path) -> bool {
    cfg!(feature = "copilot-sdk")
        && (settings::optional(&home.join("copilot-status.json"))
            .ok()
            .is_some_and(|v| v["authenticated"] == true)
            || ["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"]
                .iter()
                .any(|s| env_key(s)))
}
pub fn status(home: &Path) -> Result<bool> {
    let data = settings::optional(&home.join("auth.json"))?;
    let signed = acct(&data);
    if let Some(a) = signed {
        println!(
            "Signed in with ChatGPT as {}",
            a["email"].as_str().or(a["subject"].as_str()).unwrap_or("")
        );
        if a["plan_usage"] == true {
            println!("Using ChatGPT plan · Manage usage: https://chatgpt.com/settings/usage");
        } else {
            println!(
                "Plan usage is not enabled for this sign-in; run \u{60}freehand login\u{60} again and allow it."
            );
        }
        let remaining = a["expires_at"].as_f64().unwrap_or_default() - auth::now() as f64;
        let detail = if remaining > 0. {
            format!("valid for {} min", (remaining / 60.) as u64)
        } else {
            "expired".into()
        };
        println!("Access token: {detail} (refreshed automatically)");
    } else {
        println!("Not signed in with ChatGPT (\u{60}freehand login\u{60}).");
    }
    let keys: BTreeSet<_> = services::SERVICES
        .as_object()
        .unwrap()
        .values()
        .filter_map(|v| v["api_key_env"].as_str())
        .chain(
            data["api_keys"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.keys().map(String::as_str)),
        )
        .collect();
    let mut active = false;
    for key in keys {
        let source = if env_key(key) {
            "environment"
        } else if data["api_keys"][key].is_string() {
            "saved"
        } else {
            continue;
        };
        println!("API key {key}: {source}");
        active = true;
    }
    if !active {
        println!(
            "No API keys (\u{60}freehand login openai\u{60}, \u{60}freehand login anthropic\u{60}, or the environment)."
        );
    }
    let copilot = copilot_ready(home);
    if copilot {
        println!("GitHub Copilot: configured (official runtime verifies credentials when used).");
    }
    let cfg = settings::optional(&home.join("config.json"))?;
    println!(
        "Provider of new sessions: {}{}",
        cfg["provider"].as_str().unwrap_or("openai-responses"),
        if cfg["gateway"]["api_base"].is_string() {
            " (through the gateway in config.json)"
        } else {
            ""
        }
    );
    println!("Credentials: {}", home.join("auth.json").display());
    Ok(active || signed.is_some() || copilot)
}
pub(crate) fn tree_bytes(p: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(p) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return 0;
        }
    }
    if meta.is_dir() {
        return fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| tree_bytes(&e.path()))
            .sum();
    }
    if meta.is_file() { meta.len() } else { 0 }
}
pub(crate) fn size(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    let mut f = n as f64;
    for unit in ["KB", "MB", "GB"] {
        f /= 1024.;
        if f < 1024. || unit == "GB" {
            return format!("{f:.1} {unit}");
        }
    }
    unreachable!()
}
pub fn doctor(home: &Path, cfg: &Config) -> Result<bool> {
    let mut ok = true;
    let mut row = |passed: Option<bool>, label: &str, detail: String| {
        let symbol = match passed {
            Some(true) => "✓",
            None => "!",
            Some(false) => {
                ok = false;
                "✗"
            }
        };
        println!("  {symbol} {label:<16} {detail}");
    };
    println!(
        "Freehand {} doctor ({}, Rust)",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    );
    let git = command_text("git", &["--version"]);
    row(
        git.as_ref().map(|_| true),
        "git",
        git.unwrap_or_else(|| "not found (/undo snapshots disabled)".into()),
    );
    let bash = shell::bash();
    let path = command_path(&bash.to_string_lossy());
    row(
        Some(path.is_some()),
        "shell",
        path.map(|p| p.display().to_string())
            .unwrap_or_else(|| "bash not found".into()),
    );
    let credentials = credentials_ready(home, cfg)?;
    row(
        Some(credentials),
        "credentials",
        if credentials {
            "configured"
        } else {
            "not configured — run \u{60}freehand login\u{60} or set an API key"
        }
        .into(),
    );
    for name in ["auth.json", "web.json"] {
        let p = home.join(name);
        if !p.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&p)?.permissions().mode() & 0o777;
            row(Some(mode & 0o077 == 0), name, format!("mode 0o{mode:o}"));
        }
        #[cfg(windows)]
        row(None, name, "uses Windows ACLs".into());
    }
    let proxies: Vec<_> = ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY", "NO_PROXY"]
        .into_iter()
        .filter_map(|key| {
            let value = std::env::var(key).ok()?;
            (!value.is_empty()).then(|| format!("{key}={}", proxy_display(&value)))
        })
        .collect();
    row(
        Some(true),
        "proxy",
        if proxies.is_empty() {
            "none".into()
        } else {
            proxies.join(", ")
        },
    );
    let clip = if cfg!(target_os = "macos") {
        "osascript".into()
    } else {
        ["wl-paste", "xclip"]
            .iter()
            .find_map(|s| command_path(s))
            .map(|p| p.display().to_string())
            .unwrap_or("none".into())
    };
    row(
        Some(true),
        "tools",
        format!(
            "editor={}, clipboard={clip}, node={}",
            std::env::var("VISUAL")
                .or_else(|_| std::env::var("EDITOR"))
                .unwrap_or("unset".into()),
            if command_path("node").is_some() {
                "yes"
            } else {
                "no"
            }
        ),
    );
    let mut total = 0;
    let mut detail = Vec::new();
    for name in ["sessions", "trace", "snapshots", "trash", "web.log"] {
        let n = tree_bytes(&home.join(name));
        total += n;
        if n > 0 {
            detail.push(format!("{name} {}", size(n)))
        }
    }
    row(
        (total <= 1_000_000_000).then_some(true),
        "disk",
        if detail.is_empty() {
            "0 B (empty)".into()
        } else {
            format!("{} ({})", size(total), detail.join(", "))
        },
    );
    Ok(ok)
}

pub fn credentials_ready(home: &Path, cfg: &Config) -> Result<bool> {
    let data = settings::optional(&home.join("auth.json"))?;
    let credentials = match (cfg.provider, cfg.auth.as_str()) {
        (Provider::Copilot, _) => copilot_ready(home),
        (_, "none") => true,
        (_, "chatgpt") => acct(&data).is_some_and(|a| a["plan_usage"] == true),
        (_, "google") => {
            std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS")
                .map(PathBuf::from)
                .is_some_and(|p| p.is_file())
                || std::env::home_dir().is_some_and(|p| {
                    p.join(".config/gcloud/application_default_credentials.json")
                        .is_file()
                })
        }
        _ => {
            env_key(&cfg.api_key_env)
                || data["api_keys"][&cfg.api_key_env].is_string()
                || (cfg.provider == Provider::OpenaiResponses
                    && acct(&data).is_some_and(|a| a["plan_usage"] == true))
                || cfg.api_base.trim_end_matches('/')
                    != cfg.provider.api_base().trim_end_matches('/')
        }
    };
    Ok(credentials)
}
