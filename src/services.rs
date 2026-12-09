use crate::{auth, settings};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, sync::LazyLock};
pub static SERVICES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../assets/services.json")).expect("bundled service presets")
});
#[derive(clap::Args)]
pub struct Login {
    #[arg(default_value = "chatgpt")]
    pub service: String,
    #[arg(long)]
    pub key_env: Option<String>,
    #[arg(long)]
    pub default: bool,
    #[arg(long)]
    pub region: Option<String>,
    #[arg(long)]
    pub deployment: Option<String>,
    #[arg(long)]
    pub resource: Option<String>,
    #[arg(long)]
    pub project: Option<String>,
    #[arg(long, default_value_t = 1455)]
    pub port: u16,
    #[arg(long)]
    pub no_browser: bool,
    #[arg(long)]
    pub new_account: bool,
    #[arg(long)]
    pub allow_plaintext: bool,
}
fn region(s: &str) -> bool {
    let words: Vec<_> = s.split('-').collect();
    words.len() >= 3
        && words[0].len() == 2
        && words[..words.len() - 1]
            .iter()
            .all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_lowercase()))
        && (1..=2).contains(&words.last().unwrap().len())
        && words.last().unwrap().bytes().all(|b| b.is_ascii_digit())
}
fn valid_part(k: &str, v: &str) -> bool {
    let lower = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if k == "region" {
        return region(v);
    }
    let len = if k == "project" { 6..=30 } else { 1..=64 };
    len.contains(&v.len())
        && v.bytes().all(|b| lower(b) || b == b'-')
        && lower(v.as_bytes()[0])
        && lower(*v.as_bytes().last().unwrap())
        && (k != "project" || v.as_bytes()[0].is_ascii_lowercase())
}
impl Login {
    pub fn preset(&self) -> Result<Value> {
        let template = SERVICES
            .get(&self.service)
            .with_context(|| format!("unknown service: {}", self.service))?;
        let mut out = json!({"provider":template["provider"]});
        for k in ["api_key_env", "model", "auth"] {
            if let Some(v) = template.get(k) {
                out[k] = v.clone()
            }
        }
        if let Some(base) = template["api_base"].as_str() {
            let mut base = base.to_owned();
            for (k, arg) in [
                ("region", &self.region),
                ("resource", &self.resource),
                ("project", &self.project),
            ] {
                let slot = format!("{{{k}}}");
                if !base.contains(&slot) {
                    continue;
                }
                let from_env = if k == "region" {
                    std::env::var("AWS_REGION")
                        .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
                        .ok()
                } else if k == "project" {
                    std::env::var("GOOGLE_CLOUD_PROJECT").ok()
                } else {
                    None
                };
                let v = arg
                    .as_deref()
                    .or(from_env.as_deref())
                    .or(template[k].as_str())
                    .with_context(|| format!("pass --{k}"))?;
                ensure!(valid_part(k, v), "invalid {k}");
                base = base.replace(&slot, v);
            }
            out["api_base"] = json!(base);
        }
        if let Some(model) = &self.deployment {
            ensure!(
                template["deployment"] == true,
                "deployment applies to Azure services"
            );
            out["model"] = json!(model);
        }
        Ok(out)
    }
    pub fn run(&self, home: &Path) -> Result<()> {
        if let Some(key) = &self.key_env {
            auth::key(home, key, false)?;
            println!(
                "Saved in {} (only your account can read it). It is used when {key} is not set in the environment.",
                home.join("auth.json").display()
            );
            println!("Name it in the settings that use it: \"api_key_env\": \"{key}\".");
            return Ok(());
        }
        if self.service == "chatgpt" {
            auth::login(home, self.port, self.no_browser, self.new_account)?;
            if self.default {
                set_default(
                    home,
                    json!({"provider":"openai-responses","auth":"chatgpt"}),
                )?
            }
            return Ok(());
        }
        if self.service == "copilot" {
            let allow = self.allow_plaintext
                || (std::io::IsTerminal::is_terminal(&std::io::stdin())
                    && crate::confirm(
                        "Allow the isolated Copilot runtime to store this sign-in in a file if requested?",
                    )?);
            let info = crate::copilot::invoke(
                home,
                json!({"op":"login","allow_plaintext":allow}),
                |_| {},
            )?;
            settings::save(&home.join("copilot-status.json"), &info)?;
            return set_default(home, json!({"provider":"copilot","model":"auto"}));
        }
        let preset = self.preset()?;
        if preset["auth"] == "google" {
            return set_default(home, preset);
        }
        let key = preset["api_key_env"]
            .as_str()
            .context("service has no API key configuration")?;
        let state = settings::optional(&home.join("auth.json"))?;
        let other = state["active"].is_string()
            || state["api_keys"].as_object().is_some_and(|m| !m.is_empty())
            || SERVICES
                .as_object()
                .unwrap()
                .values()
                .filter_map(|v| v["api_key_env"].as_str())
                .any(|k| std::env::var_os(k).is_some());
        auth::key(home, key, false)?;
        println!(
            "Saved in {} (only your account can read it). It is used when {key} is not set in the environment.",
            home.join("auth.json").display()
        );
        if self.default || !other {
            set_default(home, preset)?
        }
        Ok(())
    }
}
pub fn set_default(home: &Path, preset: Value) -> Result<()> {
    let _guard = settings::lock(home, "config.lock", true)?;
    let path = home.join("config.json");
    let mut cfg = settings::optional(&path)?;
    let map = cfg.as_object_mut().unwrap();
    for k in [
        "model",
        "api_base",
        "auth",
        "api_key_env",
        "request_extra",
        "context_window",
        "max_output_tokens",
        "model_options",
        "service_tier",
    ] {
        map.remove(k);
    }
    map.extend(preset.as_object().unwrap().clone());
    settings::save(&path, &cfg)
}
pub fn logout(home: &Path, service: &str, key: Option<&str>) -> Result<()> {
    if let Some(k) = key {
        return remove_key(home, k, k);
    }
    if service == "copilot" {
        let info = crate::copilot::invoke(home, json!({"op":"logout"}), |_| {})?;
        return settings::save(&home.join("copilot-status.json"), &info);
    }
    if service == "chatgpt" {
        return auth::logout(home);
    }
    let k = SERVICES[service]["api_key_env"]
        .as_str()
        .context("unknown key service")?;
    remove_key(
        home,
        k,
        SERVICES[service]["label"].as_str().unwrap_or(service),
    )
}
fn remove_key(home: &Path, key: &str, label: &str) -> Result<()> {
    if auth::key(home, key, true)? {
        println!("Removed the saved {label} API key.");
    } else {
        println!("No {label} API key is saved.");
    }
    Ok(())
}
