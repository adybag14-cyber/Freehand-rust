use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    #[default]
    OpenaiResponses,
    OpenaiChat,
    Copilot,
    Anthropic,
}
impl Provider {
    pub fn api_base(self) -> &'static str {
        match self {
            Self::Anthropic => "https://api.anthropic.com",
            _ => "https://api.openai.com/v1",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Anthropic => "ANTHROPIC_API_KEY",
            _ => "OPENAI_API_KEY",
        }
    }
    pub fn model(self) -> &'static str {
        match self {
            Self::Anthropic => "claude-opus-5-5",
            Self::OpenaiChat => "",
            Self::Copilot => "auto",
            _ => "gpt-6.1-sol",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub provider: Provider,
    pub model: String,
    pub api_base: String,
    pub api_key_env: String,
    pub auth: String,
    pub gateway: Value,
    pub accounts: Value,
    pub reasoning_effort: Option<String>,
    pub service_tier: Option<String>,
    pub request_extra: Value,
    pub bash_timeout_s: u64,
    pub tool_output_max_chars: usize,
    pub max_turns: u64,
    pub max_cost_usd: Option<f64>,
    pub max_output_tokens: Option<u64>,
    pub pricing_per_token: Value,
    pub shell_environment_policy: Value,
    pub stream: bool,
    pub status_line: bool,
    pub mid_turn_steering: Value,
    pub compaction: Value,
    pub context_window: Option<u64>,
    pub progress_updates: Option<bool>,
    pub request_max_retries: u32,
    pub stream_max_retries: u32,
    pub unbounded_connection_retries: bool,
    pub retry_budget_s: Option<f64>,
    pub stream_idle_timeout_ms: u64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            provider: Provider::default(),
            model: String::new(),
            api_base: String::new(),
            api_key_env: String::new(),
            auth: "auto".into(),
            gateway: Value::Null,
            accounts: Value::Null,
            reasoning_effort: Some("high".into()),
            service_tier: None,
            request_extra: Value::Null,
            bash_timeout_s: 120,
            tool_output_max_chars: 40000,
            max_turns: 1000,
            max_cost_usd: None,
            max_output_tokens: None,
            pricing_per_token: Value::Null,
            shell_environment_policy: Value::Null,
            stream: true,
            status_line: true,
            mid_turn_steering: json!("auto"),
            compaction: Value::Null,
            context_window: None,
            progress_updates: None,
            request_max_retries: 4,
            stream_max_retries: 5,
            unbounded_connection_retries: true,
            retry_budget_s: None,
            stream_idle_timeout_ms: 300000,
        }
    }
}
impl Config {
    pub fn from_value(mut v: Value) -> Result<Self> {
        let defaults = serde_json::to_value(Self::default())?;
        let obj = v
            .as_object_mut()
            .context("configuration must be a JSON object")?;
        obj.retain(|key, value| !value.is_null() || defaults[key].is_null());
        Ok(serde_json::from_value(v)?)
    }
    pub fn resolve(&mut self) -> Result<()> {
        if self.api_base.is_empty() {
            self.api_base = self.provider.api_base().into();
        }
        if self.api_key_env.is_empty() {
            self.api_key_env = self.provider.key().into();
        }
        if self.model.is_empty() {
            self.model = self.provider.model().into();
        }
        ensure!(
            !self.model.is_empty(),
            "choose a gateway model with --model"
        );
        ensure!(
            matches!(
                self.auth.as_str(),
                "auto" | "api_key" | "none" | "chatgpt" | "google"
            ),
            "unsupported auth setting"
        );
        let url = reqwest::Url::parse(&self.api_base)?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && url.query().is_none(),
            "expected an HTTP(S) API base without credentials, query or fragment"
        );
        ensure!(
            self.bash_timeout_s > 0 && self.stream_idle_timeout_ms > 0,
            "timeouts must be positive"
        );
        ensure!(
            self.request_max_retries <= 100,
            "request_max_retries must be 0 through 100"
        );
        Ok(())
    }
}
pub fn home() -> Result<PathBuf> {
    let path = std::env::var_os("FREEHAND_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::home_dir().map(|p| {
                let upstream = p.join(".freehand");
                let legacy = p.join(".freehand-rust");
                if !upstream.exists() && legacy.is_dir() {
                    legacy
                } else {
                    upstream
                }
            })
        })
        .context("cannot locate home directory")?;
    Ok(std::path::absolute(path)?)
}
pub fn read(path: &Path) -> Result<Value> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("invalid JSON in {}", path.display()))
}
pub fn optional(path: &Path) -> Result<Value> {
    if !path.try_exists()? {
        return Ok(json!({}));
    }
    let value = read(path)?;
    ensure!(
        value.is_object(),
        "{} must contain a JSON object",
        path.display()
    );
    Ok(value)
}
pub fn write(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().context("path has no parent")?;
    fs::create_dir_all(dir)?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}
pub fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut data = serde_json::to_vec_pretty(value)?;
    data.push(b'\n');
    write(path, &data)
}
#[derive(Debug)]
pub struct Busy(pub PathBuf);
impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is busy", self.0.display())
    }
}
impl std::error::Error for Busy {}
pub fn lock(dir: &Path, name: &str, wait: bool) -> Result<fs::File> {
    fs::create_dir_all(dir)?;
    lock_existing_dir(dir, name, wait)
}
pub fn lock_existing_dir(dir: &Path, name: &str, wait: bool) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(name))?;
    if wait {
        fs2::FileExt::lock_exclusive(&file)?;
    } else if let Err(e) = fs2::FileExt::try_lock_exclusive(&file) {
        if e.kind() == std::io::ErrorKind::WouldBlock || e.raw_os_error() == Some(33) {
            return Err(Busy(dir.into()).into());
        }
        return Err(e.into());
    }
    Ok(file)
}
