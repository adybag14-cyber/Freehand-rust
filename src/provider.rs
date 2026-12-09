use crate::{
    auth,
    settings::{Config, Provider},
};
use anyhow::{Context, Result, ensure};
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::{io::BufReader, path::Path, time::Duration};

mod retry;
pub mod worker;
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub args: Value,
}
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Reply {
    #[serde(default)]
    pub refusal: Option<String>,
    pub incomplete: bool,
    pub items: Vec<Value>,
    pub calls: Vec<Call>,
    pub text: String,
    pub usage: Value,
}
impl Provider {
    pub fn assistant(self, text: &str) -> Value {
        match self {
            Self::OpenaiResponses => {
                json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]})
            }
            Self::Anthropic => json!({"role":"assistant","content":[{"type":"text","text":text}]}),
            _ => json!({"role":"assistant","content":text}),
        }
    }
    pub fn message(self, text: &str, note: bool) -> Value {
        match self {
            Self::OpenaiResponses => {
                json!({"type":"message","role":if note {"developer"} else {"user"},
                "content":[{"type":"input_text","text":text}]})
            }
            Self::OpenaiChat | Self::Copilot => json!({"role":"user","content":text}),
            Self::Anthropic => json!({"role":"user","content":[{"type":"text","text":text}]}),
        }
    }
    pub fn results(self, outputs: &[(String, String)]) -> Vec<Value> {
        match self {
            Self::OpenaiResponses => outputs
                .iter()
                .map(|(id, text)| json!({"type":"function_call_output","call_id":id,"output":text}))
                .collect(),
            Self::OpenaiChat | Self::Copilot => outputs
                .iter()
                .map(|(id, text)| json!({"role":"tool","tool_call_id":id,"content":text}))
                .collect(),
            Self::Anthropic => vec![
                json!({"role":"user","content":outputs.iter().map(|(id,text)|json!({"type":"tool_result","tool_use_id":id,"content":text})).collect::<Vec<_>>()}),
            ],
        }
    }
    pub fn image_part(self) -> &'static str {
        match self {
            Self::OpenaiResponses => "an input_image part",
            Self::OpenaiChat | Self::Copilot => "an image_url part",
            Self::Anthropic => "an image block",
        }
    }
}
pub fn client(config: &Config) -> Result<Client> {
    Ok(Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("freehand-rust/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_millis(config.stream_idle_timeout_ms))
        .build()?)
}
pub fn append_note(items: &mut Vec<Value>, cfg: &Config, text: &str) {
    let model = cfg
        .model
        .find("claude-")
        .map(|i| &cfg.model[i..])
        .unwrap_or(&cfg.model);
    let prefixes = [
        "claude-opus-5",
        "claude-opus-4-8",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-fable-5",
        "claude-mythos",
    ];
    let newer = [
        "claude-opus-",
        "claude-sonnet-",
        "claude-haiku-",
        "claude-fable-",
    ]
    .iter()
    .any(|prefix| model.starts_with(prefix))
        && model
            .split('-')
            .nth(2)
            .and_then(|s| s.parse::<u32>().ok())
            .is_some_and(|n| n >= 6);
    if cfg.provider == Provider::Anthropic
        && (prefixes.iter().any(|p| model.starts_with(p)) || newer)
        && let Some(last) = items.last_mut()
    {
        if last["role"] == "system" && last["content"].is_string() {
            last["content"] = format!("{}\n{text}", last["content"].as_str().unwrap()).into();
            return;
        }
        if last["role"] == "user" {
            items.push(json!({"role":"system","content":text}));
            return;
        }
    }
    items.push(cfg.provider.message(text, true));
}
fn tool() -> Value {
    let mut t: Value =
        serde_json::from_str(include_str!("../assets/bash-tool.json")).expect("bundled schema");
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .ok()
        .or_else(|| crate::diagnostics::command_text("id", &["-un"]))
        .unwrap_or_else(|| "the current user".into());
    t["description"] = json!(t["description"].as_str().unwrap().replace("{user}", &user));
    t
}
fn wire(config: &Config, prompt: &str, items: &[Value], id: &str, plan: bool) -> (String, Value) {
    let stream = config.stream || plan;
    let t = tool();
    let (route, mut body) = match config.provider {
        Provider::OpenaiResponses => {
            let input: Vec<_> = items
                .iter()
                .filter(|it| it["type"] != "reasoning" || it["encrypted_content"].is_string())
                .cloned()
                .map(|mut it| {
                    if let Some(m) = it.as_object_mut() {
                        m.remove("id");
                    }
                    it
                })
                .collect();
            let mut b = json!({"model":config.model,"instructions":prompt,"input":input,"tools":[t],
                "store":false,"include":["reasoning.encrypted_content"],"stream":stream,"parallel_tool_calls":true,"prompt_cache_key":id});
            if let Some(effort) = &config.reasoning_effort {
                b["reasoning"] = json!({"effort":effort});
            }
            if let Some(tier) = &config.service_tier {
                b["service_tier"] = json!(tier);
            }
            if let Some(n) = config.max_output_tokens.filter(|_| !plan) {
                b["max_output_tokens"] = json!(n);
            }
            ("responses", b)
        }
        Provider::OpenaiChat | Provider::Copilot => {
            let mut msgs = vec![json!({"role":"system","content":prompt})];
            msgs.extend_from_slice(items);
            let mut f = t;
            f.as_object_mut().unwrap().remove("type");
            let mut b = json!({"model":config.model,"messages":msgs,"tools":[{"type":"function","function":f}],"stream":stream});
            if let Some(n) = config.max_output_tokens {
                b["max_tokens"] = json!(n);
            }
            if stream {
                b["stream_options"] = json!({"include_usage":true});
            }
            ("chat/completions", b)
        }
        Provider::Anthropic => {
            let tool = json!({"name":"bash","description":t["description"],"input_schema":t["parameters"],"eager_input_streaming":true});
            let route = if config.api_base.trim_end_matches('/').ends_with("/v1") {
                "messages"
            } else {
                "v1/messages"
            };
            (
                route,
                json!({"model":config.model,"max_tokens":config.max_output_tokens.unwrap_or(16384),
                "system":prompt,"messages":items,"tools":[tool],"stream":stream}),
            )
        }
    };
    body["model"] = json!(config.deployment());
    if config.provider == Provider::OpenaiChat {
        body.as_object_mut()
            .unwrap()
            .extend(crate::effort::chat(config).as_object().unwrap().clone());
    }
    if config.provider == Provider::Anthropic {
        if let Some(messages) = body["messages"].as_array_mut() {
            for i in 0..messages.len() {
                if messages[i]["role"] == "system"
                    && messages
                        .get(i + 1)
                        .is_some_and(|m| m["role"] != "assistant")
                {
                    messages[i]["role"] = "user".into();
                }
            }
        }
        let old = [
            "claude-haiku-4-5",
            "claude-sonnet-4-5",
            "claude-opus-4-5",
            "claude-opus-4-1",
            "claude-opus-4-0",
            "claude-3",
        ]
        .iter()
        .any(|id| config.model.contains(id));
        body["max_tokens"] =
            json!(
                config
                    .max_output_tokens
                    .unwrap_or(if old { 64000 } else { 128000 })
            );
        if !old {
            let effort = config.reasoning_effort.as_deref().unwrap_or("medium");
            body["thinking"] = json!({"type":if effort=="none"{"disabled"}else{"adaptive"}});
            if effort != "none" {
                body["output_config"] = json!({"effort":effort});
            }
        }
    }
    if config.provider == Provider::OpenaiChat
        && let Some(extra) = config.request_extra.as_object()
    {
        for (k, v) in extra {
            if !matches!(k.as_str(), "model" | "messages" | "tools" | "stream") {
                body[k] = v.clone();
            }
        }
    }
    if config.provider == Provider::Anthropic && config.auth == "google" {
        let mut url = reqwest::Url::parse(&config.api_base).expect("validated endpoint");
        let model = format!("{}:rawPredict", config.model);
        url.path_segments_mut()
            .expect("HTTP URL")
            .pop_if_empty()
            .extend(["publishers", "anthropic", "models", model.as_str()]);
        body.as_object_mut().unwrap().remove("model");
        body["anthropic_version"] = json!("vertex-2023-10-16");
        return (url.to_string(), body);
    }
    (
        format!("{}/{route}", config.api_base.trim_end_matches('/')),
        body,
    )
}
fn mark_cache_points(messages: &mut [Value], ends: &[usize]) {
    if messages.len() < 2 {
        return;
    }
    let used = messages
        .iter()
        .flat_map(|m| m["content"].as_array())
        .flatten()
        .filter(|b| b.get("cache_control").is_some())
        .count();
    let mut points = std::collections::BTreeSet::new();
    for &end in ends.iter().rev() {
        if points.len() >= 3usize.saturating_sub(used) {
            break;
        }
        let Some(start) = end.checked_sub(1) else {
            continue;
        };
        for index in (0..=start.min(messages.len() - 2)).rev() {
            let message = &messages[index];
            let Some(b) = message["content"].as_array().and_then(|v| v.last()) else {
                continue;
            };
            if matches!(message["role"].as_str(), Some("assistant" | "user"))
                && b.is_object()
                && b.get("cache_control").is_none()
                && !matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking"))
                && !(b["type"] == "text" && b["text"].as_str().is_none_or(str::is_empty))
            {
                points.insert(index);
                break;
            }
        }
    }
    for i in points {
        messages[i]["content"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["cache_control"] = json!({"type":"ephemeral"});
    }
}
fn authorize(req: RequestBuilder, config: &Config, key: Option<&str>) -> RequestBuilder {
    if config.provider == Provider::Anthropic && config.auth != "google" {
        let req = req.header("anthropic-version", "2023-06-01");
        return if let Some(key) = key {
            req.header("x-api-key", key)
        } else {
            req
        };
    }
    if let Some(key) = key {
        req.bearer_auth(key)
    } else {
        req
    }
}
fn parts(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn call(id: &Value, name: &Value, args: &Value) -> Result<Call> {
    let id = id
        .as_str()
        .filter(|s| !s.is_empty())
        .context("tool call missing ID")?
        .to_owned();
    let args = match args.as_str() {
        Some(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        None => args.clone(),
    };
    Ok(Call {
        id,
        name: name.as_str().unwrap_or_default().to_owned(),
        args,
    })
}
fn plain(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_owned();
    }
    parts(v)
        .iter()
        .filter_map(|p| p["text"].as_str().or(p["refusal"].as_str()))
        .collect()
}
fn parse(provider: Provider, v: Value) -> Result<Reply> {
    let refusal = v.get("refusal").is_some_and(|v| !v.is_null())
        || v["stop_reason"] == "refusal"
        || v["choices"][0]["finish_reason"] == "content_filter"
        || v["choices"][0]["message"]["refusal"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        || v["output"].as_array().into_iter().flatten().any(|item| {
            item["type"] == "message"
                && item["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|p| p["type"] == "refusal")
        });
    let mut r = Reply {
        refusal:refusal.then(||{
            let category=v["stop_details"]["category"].as_str().or(v["refusal"]["category"].as_str()).filter(|s|!s.is_empty()).map(|s|format!(" ({s})")).unwrap_or_default();
            format!("the model's safety classifier declined this turn{category}; nothing from that response was kept or run")
        }),
        incomplete: v["status"] == "incomplete"
            || v["choices"][0]["finish_reason"] == "length"
            || v["stop_reason"] == "max_tokens",
        items: Vec::new(),
        calls: Vec::new(),
        text: String::new(),
        usage: v["usage"].clone(),
    };
    if r.refusal.is_some() {
        return Ok(r);
    }
    match provider {
        Provider::OpenaiResponses => {
            ensure!(
                v["status"].is_null() || v["status"] == "completed" || v["status"] == "incomplete",
                "provider did not complete the response ({})",
                v["status"]
            );
            for it in v["output"]
                .as_array()
                .context("expected Responses output array")?
            {
                match it["type"].as_str() {
                    Some("message") if it["role"] != "user" => {
                        r.text.push_str(&plain(&it["content"]))
                    }
                    Some("function_call") => {
                        r.calls
                            .push(call(&it["call_id"], &it["name"], &it["arguments"])?)
                    }
                    Some("reasoning") if !it["encrypted_content"].is_string() => continue,
                    _ => {}
                }
                let mut saved = it.clone();
                if matches!(
                    saved["type"].as_str(),
                    Some("message" | "function_call" | "reasoning")
                ) && let Some(obj) = saved.as_object_mut()
                {
                    obj.remove("status");
                }
                r.items.push(saved);
            }
        }
        Provider::OpenaiChat | Provider::Copilot => {
            let choice = &v["choices"][0];
            ensure!(
                choice["finish_reason"] != "content_filter",
                "incomplete Chat Completions reply"
            );
            let msg = choice.get("message").context("missing assistant message")?;
            r.text = plain(&msg["content"]);
            for item in parts(&msg["tool_calls"]) {
                let f = &item["function"];
                r.calls
                    .push(call(&item["id"], &f["name"], &f["arguments"])?);
            }
            r.items.push(msg.clone());
        }
        Provider::Anthropic => {
            ensure!(
                v["type"] == "message" && v["stop_reason"] != "refusal",
                "incomplete Anthropic reply"
            );
            let blocks = v["content"]
                .as_array()
                .context("missing Anthropic content")?;
            for b in blocks {
                match b["type"].as_str() {
                    Some("tool_use") => r.calls.push(call(&b["id"], &b["name"], &b["input"])?),
                    Some("text") => r.text.push_str(b["text"].as_str().unwrap_or_default()),
                    _ => {}
                }
            }
            r.items.push(json!({"role":"assistant","content":blocks}));
        }
    }
    Ok(r)
}
#[derive(Debug)]
pub struct HttpFailure(pub u16);
impl std::fmt::Display for HttpFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "provider returned HTTP {}", self.0)
    }
}
impl std::error::Error for HttpFailure {}

pub struct Endpoint<'a> {
    pub live: Option<&'a crate::live::Input>,
    pub http: &'a Client,
    pub home: &'a Path,
    pub config: &'a Config,
    pub id: &'a str,
    pub ends: std::cell::RefCell<Vec<usize>>,
}
impl Endpoint<'_> {
    pub fn request(
        &self,
        prompt: &str,
        items: &[Value],
        mut event: impl FnMut(Value),
    ) -> Result<Reply> {
        let reply = self.with_tools(prompt, items, true, &mut event)?;
        if self.config.provider == Provider::Anthropic {
            let mut ends = self.ends.borrow_mut();
            if ends.len() == 3 {
                ends.remove(0);
            }
            ends.push(items.len());
        }
        Ok(reply)
    }
    pub fn with_tools(
        &self,
        prompt: &str,
        items: &[Value],
        tools: bool,
        mut event: &mut dyn FnMut(Value),
    ) -> Result<Reply> {
        let c = self.config;
        if self.live.is_some()
            && !(tools && c.provider == Provider::OpenaiResponses && crate::socket::enabled(c))
        {
            return worker::invoke(self, prompt, items, tools, event);
        }
        if c.provider == Provider::Copilot {
            let request = json!({"op":"call","prompt":prompt,"model":c.model,"items":items,"effort":c.reasoning_effort,"tools":if tools{vec![tool()]}else{vec![]}});
            let reply = crate::copilot::invoke(self.home, request, &mut event)?;
            return parse(Provider::Copilot, reply);
        }
        let (mut key, plan) = auth::credential(self.home, c)?;
        let affinity = if uuid::Uuid::parse_str(self.id).is_ok() {
            self.id.to_owned()
        } else {
            let meta = crate::settings::optional(
                &self
                    .home
                    .join("sessions")
                    .join(self.id)
                    .join(".state/meta.json"),
            )?;
            meta["session_id"]
                .as_str()
                .and_then(|v| uuid::Uuid::parse_str(v).ok())
                .unwrap_or_else(uuid::Uuid::new_v4)
                .to_string()
        };
        let (url, mut body) = wire(c, prompt, items, &affinity, plan);
        if c.provider == Provider::Anthropic {
            body["cache_control"] = json!({"type":"ephemeral"});
            if tools && let Some(messages) = body["messages"].as_array_mut() {
                mark_cache_points(messages, &self.ends.borrow());
            }
        }
        if !tools {
            body.as_object_mut().unwrap().remove("tools");
            body.as_object_mut().unwrap().remove("parallel_tool_calls");
        }
        if let Some(input) = self.live {
            if tools && c.provider == Provider::OpenaiResponses && crate::socket::enabled(c) {
                let record = crate::trace::Attempt::begin(self.home, self.id, &body)?;
                match crate::socket::request(
                    &url,
                    key.as_deref(),
                    &affinity,
                    &body,
                    input,
                    c.stream_idle_timeout_ms,
                    &mut event,
                ) {
                    Ok(value) => {
                        if let Some(t) = record {
                            t.finish(json!({"status":"websocket","response":value}))?;
                        }
                        return parse(c.provider, value);
                    }
                    Err(e) if e.downcast_ref::<crate::socket::Upgrade>().is_some() => {
                        if let Some(t) = record {
                            t.finish(json!({"status":"upgrade unavailable"}))?;
                        }
                        event(
                            json!({"type":"transport_fallback","reason":"WebSocket upgrade unavailable"}),
                        );
                    }
                    Err(e) => return Err(e),
                }
            }
            return worker::invoke(self, prompt, items, tools, event);
        }
        let mut retries = retry::Retries::new(c);
        let mut refreshed = false;
        loop {
            let record = crate::trace::Attempt::begin(self.home, self.id, &body)?;
            let request = authorize(self.http.post(&url), c, key.as_deref())
                .header("session_id", &affinity)
                .header("Content-Type", "application/json")
                .body(crate::trace::format::json(&body, false));
            let result = request.send();
            if let Some(t) = &record {
                match &result {
                    Err(_) => t.finish(json!({"status":"connection error"}))?,
                    Ok(r) if !r.status().is_success() => {
                        t.finish(json!({"status":"HTTP error","code":r.status().as_u16()}))?
                    }
                    _ => {}
                }
            }

            match result {
                Ok(resp) if resp.status().is_success() => {
                    let media = resp
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let sse = media.contains("event-stream")
                        || (body["stream"] == true && !media.contains("json"));
                    let decoded = if sse {
                        crate::streams::read(BufReader::new(resp), c.provider, &mut event)
                    } else {
                        resp.json().map_err(anyhow::Error::from)
                    };
                    let v = match decoded {
                        Ok(v) => v,
                        Err(e)
                            if !e.to_string().contains("provider error")
                                && !e.to_string().contains("provider stream failed") =>
                        {
                            if let Some(t) = record {
                                t.finish(json!({"status":"interrupted stream"}))?
                            }
                            if let Some((n, t)) = retries.stream(None) {
                                retries.wait(n, t, "response interrupted", None, event)?;
                                continue;
                            }
                            return Err(e);
                        }
                        Err(e) => return Err(e),
                    };
                    if let Some(t) = &record {
                        t.finish(json!({"status":"received","response":v}))?;
                    }
                    let reply = parse(c.provider, v)?;
                    return Ok(reply);
                }
                Ok(resp) => {
                    let status = resp.status();
                    let advice = retry::retry_after(resp.headers());
                    let details = resp.json::<Value>().unwrap_or(Value::Null);
                    let code = details["error"]["code"]
                        .as_str()
                        .or(details["error"]["type"].as_str())
                        .unwrap_or("");
                    if status.as_u16() == 401 && plan && !refreshed {
                        key = auth::credential_after(self.home, c, key.as_deref())?.0;
                        refreshed = true;
                        continue;
                    }
                    if status.is_server_error()
                        && let Some((n, t)) = retries.request(false, advice)
                    {
                        retries.wait(n, t, "HTTP error", Some(status.as_u16()), event)?;
                        continue;
                    }
                    if status.as_u16() == 429
                        && ![
                            "insufficient_quota",
                            "usage_limit_reached",
                            "billing_hard_limit_reached",
                        ]
                        .contains(&code)
                        && let Some((n, t)) = retries.stream(advice)
                    {
                        retries.wait(n, t, "rate limited", Some(429), event)?;
                        continue;
                    }
                    let mut detail = details["error"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .take(500)
                        .collect::<String>();
                    if let Some(k) = &key {
                        detail = detail.replace(k, "[redacted]");
                    }
                    return Err(anyhow::Error::new(HttpFailure(status.as_u16()))
                        .context(format!("HTTP {status} {code} {detail}")));
                }
                Err(e) if e.is_connect() || e.is_timeout() => {
                    if let Some((n, t)) = retries.request(e.is_connect(), None) {
                        retries.wait(n, t, "connection failed", None, event)?;
                        continue;
                    }
                    return Err(e.into());
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}
pub fn models(home: &Path, c: &Config) -> Result<Vec<String>> {
    Ok(model_details(home, c)?
        .into_iter()
        .map(|(id, _)| id)
        .collect())
}
pub fn model_details(home: &Path, c: &Config) -> Result<Vec<(String, String)>> {
    if c.provider == Provider::Copilot {
        let names: Vec<String> = serde_json::from_value(crate::copilot::invoke(
            home,
            json!({"op":"models"}),
            |_| {},
        )?)?;
        return Ok(names.into_iter().map(|s| (s.clone(), s)).collect());
    }
    let (key, _) = auth::credential(home, c)?;
    let mut base = c.api_base.trim_end_matches('/').to_owned();
    if c.provider == Provider::Anthropic && !base.ends_with("/v1") {
        base.push_str("/v1")
    }
    let v: Value = authorize(client(c)?.get(format!("{base}/models")), c, key.as_deref())
        .send()?
        .error_for_status()?
        .json()?;
    ensure!(
        v["data"].is_array() || v["models"].is_array(),
        "expected model list"
    );
    let mut models = Vec::new();
    for (field, aliases) in [("models", false), ("data", true), ("models", true)] {
        for m in v[field].as_array().into_iter().flatten() {
            if m["visibility"].as_str().unwrap_or("list") != "list" {
                continue;
            }
            let id = m["slug"].as_str().or_else(|| {
                aliases
                    .then(|| {
                        m["id"]
                            .as_str()
                            .or(m["model"].as_str())
                            .or(m["name"].as_str())
                    })
                    .flatten()
            });
            if let Some(id) = id {
                let name = if field == "models" || c.provider == Provider::Anthropic {
                    m["display_name"].as_str().unwrap_or(id)
                } else {
                    id
                };
                models.push((id.to_owned(), name.to_owned()));
            }
        }
        if !models.is_empty() {
            break;
        }
    }
    Ok(models)
}
