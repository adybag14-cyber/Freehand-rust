use crate::settings::{self, Config, Provider};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Url, blocking::Client};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const PLAN: &str = "chatgpt.tokens.use.direct";
#[cfg(test)]
mod tests;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn token_string(v: &Value, name: &str) -> Result<String> {
    v[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .with_context(|| format!("missing {name}"))
}
fn random() -> String {
    let mut bytes = Vec::from(*Uuid::new_v4().as_bytes());
    bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}
fn tokens(acct: &mut Value, result: &Value) -> Result<()> {
    let ttl = result["expires_in"].as_u64().context("missing expiry")?;
    acct["access_token"] = json!(token_string(result, "access_token")?);
    acct["refresh_token"] = json!(token_string(result, "refresh_token")?);
    acct["expires_at"] = json!(now().saturating_add(ttl));
    if let Some(scopes) = result["scope"].as_str() {
        let scopes = scopes.split_whitespace().collect::<Vec<_>>();
        acct["plan_usage"] = json!(scopes.contains(&PLAN));
        acct["scopes"] = json!(scopes);
    }
    acct["token_type"] = result
        .get("token_type")
        .cloned()
        .unwrap_or_else(|| "Bearer".into());
    if let Some(id) = result["id_token"].as_str() {
        acct["id_token"] = id.into();
    }
    acct["saved_at"] = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
        .into();
    Ok(())
}
fn client() -> Result<Client> {
    Ok(Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()?)
}
fn issuer() -> Result<String> {
    let base = std::env::var("FREEHAND_AUTH_BASE")
        .unwrap_or_else(|_| ISSUER.into())
        .trim_end_matches('/')
        .to_owned();
    if base == ISSUER {
        return Ok(base);
    }
    let url = Url::parse(&base)?;
    ensure!(
        std::env::var_os("FREEHAND_HOME").is_some()
            && matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some_and(|h| h
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()))
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "custom test issuer requires a loopback address and an explicit Freehand home"
    );
    Ok(base)
}
fn exchange(fields: &[(&str, &str)]) -> Result<Value> {
    Ok(client()?
        .post(format!("{}/api/accounts/oauth/token", issuer()?))
        .form(fields)
        .send()?
        .error_for_status()?
        .json()?)
}
pub fn login(home: &Path, port: u16, no_browser: bool, new_account: bool) -> Result<()> {
    login_flow(
        home,
        port,
        new_account,
        |url| {
            eprintln!("Continue with ChatGPT in your browser:\n{url}");
            if !no_browser {
                let _ = webbrowser::open(url.as_str());
            }
        },
        exchange,
    )
}
fn login_flow(
    home: &Path,
    port: u16,
    new_account: bool,
    open: impl FnOnce(&Url),
    redeem: impl FnOnce(&[(&str, &str)]) -> Result<Value>,
) -> Result<()> {
    let (host, existing) = {
        let _guard = settings::lock(home, "auth.lock", true)?;
        let file = home.join("host_id");
        let host = if file.try_exists()? {
            fs::read_to_string(file)?.trim().to_owned()
        } else {
            let id = format!("urn:uuid:{}", Uuid::new_v4());
            settings::write(&file, id.as_bytes())?;
            id
        };
        let data = settings::optional(&home.join("auth.json"))?;
        (
            host,
            if new_account {
                Value::Null
            } else {
                active(&data).cloned().unwrap_or(Value::Null)
            },
        )
    };
    let listener =
        TcpListener::bind(("127.0.0.1", port)).or_else(|_| TcpListener::bind(("127.0.0.1", 0)))?;
    listener.set_nonblocking(true)?;
    let redirect = format!("http://{}/auth/callback", listener.local_addr()?);
    let (state, nonce, verifier) = (random(), random(), random());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let issuer = issuer()?;
    ensure!(
        existing.is_null() || existing["issuer"].as_str().unwrap_or(ISSUER) == issuer,
        "account belongs to another issuer"
    );
    let mut url = Url::parse(&format!("{issuer}/api/accounts/authorize"))?;
    let client_id = existing["client_id"]
        .as_str()
        .unwrap_or("dynamic_agent_client");
    url.query_pairs_mut().extend_pairs([
        ("client_id", client_id),
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        (
            "scope",
            "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
        ),
        ("resource", RESOURCE),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("ext_agent_host_id", &host),
    ]);
    if let Some(email) = existing["email"].as_str() {
        url.query_pairs_mut().append_pair("login_hint", email);
    }
    if existing.is_null() {
        url.query_pairs_mut()
            .append_pair("agent_name_hint", "Freehand Rust");
    }
    open(&url);
    let started = Instant::now();
    let fields = loop {
        ensure!(
            started.elapsed() < Duration::from_secs(600),
            "timed out waiting for sign-in"
        );
        let mut stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(75));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        use std::io::Read;
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut line = String::new();
        if BufReader::new((&stream).take(16384))
            .read_line(&mut line)
            .is_err()
        {
            continue;
        }
        let mut words = line.split_whitespace();
        let method = words.next();
        let target = words.next().unwrap_or("");
        let parsed = Url::parse(&format!("http://127.0.0.1{target}"));
        let Ok(callback) = parsed else { continue };
        let q: HashMap<String, String> = callback.query_pairs().into_owned().collect();
        let valid = method == Some("GET")
            && callback.path() == "/auth/callback"
            && q.get("state") == Some(&state);
        let status = if valid { "200 OK" } else { "400 Bad Request" };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: text/plain\r\n\r\nReturn to the Freehand terminal."
        );
        if valid {
            break q;
        }
    };
    ensure!(!fields.contains_key("error"), "sign-in was declined");
    let issued = fields
        .get("client_id")
        .map(String::as_str)
        .unwrap_or(client_id);
    ensure!(
        issued != "dynamic_agent_client" && (existing.is_null() || issued == client_id),
        "invalid issued client ID"
    );
    let code = fields.get("code").context("callback is missing code")?;
    let token = redeem(&[
        ("grant_type", "authorization_code"),
        ("client_id", issued),
        ("code", code),
        ("code_verifier", &verifier),
        ("redirect_uri", &redirect),
        ("resource", RESOURCE),
    ])?;
    // The ID token is received directly from the issuer over authenticated TLS (OIDC Core 3.1.3.7).
    let id = token_string(&token, "id_token")?;
    let payload = id.split('.').nth(1).context("malformed ID token")?;
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?;
    let audience = &claims["aud"];
    ensure!(
        claims["iss"] == issuer
            && (audience == issued
                || audience
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == issued)))
            && claims["nonce"] == nonce
            && claims["exp"]
                .as_f64()
                .is_some_and(|exp| exp.is_finite() && exp >= now().saturating_sub(60) as f64),
        "invalid ID token claims"
    );
    let sub = token_string(&claims, "sub")?;
    ensure!(
        existing.is_null() || existing["subject"] == sub,
        "account differs from previous registration"
    );
    let mut acct = json!({"subject":sub,"client_id":issued,"issuer":issuer,"email":claims["email"],"ext_agent_host_id":host});
    tokens(&mut acct, &token)?;
    let _guard = settings::lock(home, "auth.lock", true)?;
    let path = home.join("auth.json");
    let mut data = settings::optional(&path)?;
    data["accounts"][&sub] = acct;
    data["active"] = json!(sub);
    settings::save(&path, &data)?;
    let a = &data["accounts"][&sub];
    println!(
        "Signed in with ChatGPT as {}.",
        a["email"].as_str().unwrap_or(&sub)
    );
    if a["plan_usage"] != true {
        return Err(crate::CommandExit(1,"Plan usage was not granted. Run `freehand login` again and allow it, or use an API key.".into()).into());
    }
    Ok(())
}
fn active(data: &Value) -> Option<&Value> {
    data["active"]
        .as_str()
        .and_then(|s| data["accounts"].get(s))
}

pub fn key(home: &Path, name: &str, remove: bool) -> Result<bool> {
    let value = if remove {
        None
    } else {
        use std::io::IsTerminal;
        let key = if std::io::stdin().is_terminal() {
            rpassword::prompt_password(format!("Enter {name}: "))?
        } else {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            line
        };
        if key.trim().is_empty() {
            return Err(crate::CommandExit(1, "No key given; nothing was saved.".into()).into());
        }
        Some(key.trim().to_owned())
    };
    let _guard = settings::lock(home, "auth.lock", true)?;
    let path = home.join("auth.json");
    let mut data = settings::optional(&path)?;
    if let Some(key) = value {
        data["api_keys"][name] = json!(key);
    } else if let Some(map) = data["api_keys"].as_object_mut() {
        if map.remove(name).is_none() {
            return Ok(false);
        }
    } else {
        return Ok(false);
    }
    settings::save(&path, &data)?;
    Ok(true)
}
pub fn logout(home: &Path) -> Result<()> {
    let _guard = settings::lock(home, "auth.lock", true)?;
    let path = home.join("auth.json");
    let mut data = settings::optional(&path)?;
    if let Some(id) = data["active"].as_str().map(str::to_owned) {
        let acct = &mut data["accounts"][&id];
        if let Some(refresh) = acct["refresh_token"].as_str() {
            let revoke = (|| -> Result<()> {
                let http = client()?;
                let base = issuer()?;
                ensure!(
                    acct["issuer"].as_str().unwrap_or(ISSUER) == base,
                    "account belongs to another issuer"
                );
                let config: Value = http
                    .get(format!("{base}/.well-known/openid-configuration"))
                    .send()?
                    .error_for_status()?
                    .json()?;
                let url = Url::parse(
                    config["revocation_endpoint"]
                        .as_str()
                        .context("missing revocation endpoint")?,
                )?;
                ensure!(
                    (base == ISSUER
                        && url.scheme() == "https"
                        && url.host_str().is_some_and(|h| h.ends_with(".openai.com")))
                        || (base != ISSUER && url.origin() == Url::parse(&base)?.origin()),
                    "invalid revocation endpoint"
                );
                http.post(url)
                    .form(&[
                        ("token", refresh),
                        (
                            "client_id",
                            acct["client_id"].as_str().context("missing client ID")?,
                        ),
                        ("token_type_hint", "refresh_token"),
                    ])
                    .send()?
                    .error_for_status()?;
                Ok(())
            })();
            if revoke.is_err() {
                eprintln!("Local sign-in cleared. Remote token revocation could not be confirmed.");
            }
        }
        if let Some(map) = acct.as_object_mut() {
            for key in ["access_token", "refresh_token", "id_token", "expires_at"] {
                map.remove(key);
            }
            map.insert("plan_usage".into(), json!(false));
        }
        settings::save(&path, &data)?;
    }
    Ok(())
}
pub fn credential(home: &Path, cfg: &Config) -> Result<(Option<String>, bool)> {
    credential_after(home, cfg, None)
}
pub fn credential_after(
    home: &Path,
    cfg: &Config,
    rejected: Option<&str>,
) -> Result<(Option<String>, bool)> {
    if cfg.provider == Provider::Copilot {
        ensure!(
            crate::copilot::ready_status(home)?["authenticated"] == true,
            "sign in with freehand login copilot"
        );
        return Ok((None, false));
    }
    if cfg.auth == "google" {
        let url = Url::parse(&cfg.api_base)?;
        ensure!(
            url.scheme() == "https"
                && url.host_str() == Some("aiplatform.googleapis.com")
                && url.port().is_none(),
            "Google credentials require a Vertex AI endpoint"
        );
        let credentials = google_cloud_auth::credentials::Builder::default()
            .with_scopes(["https://www.googleapis.com/auth/cloud-platform"])
            .build_access_token_credentials()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let token = runtime.block_on(credentials.access_token())?;
        return Ok((Some(token.token), false));
    }
    if cfg.auth == "none" {
        return Ok((None, false));
    }
    let path = home.join("auth.json");
    let mut data = settings::optional(&path)?;
    let official =
        cfg.provider == Provider::OpenaiResponses && cfg.api_base.trim_end_matches('/') == RESOURCE;
    let use_plan = cfg.auth == "chatgpt"
        || (cfg.auth == "auto"
            && official
            && active(&data).is_some_and(|a| a["plan_usage"] == true));
    if use_plan {
        ensure!(
            official,
            "ChatGPT sign-in is restricted to the OpenAI Responses endpoint"
        );
        let _guard = settings::lock(home, "auth.lock", true)?;
        data = settings::optional(&path)?;
        let id = token_string(&data, "active").context("run freehand login")?;
        let acct = &mut data["accounts"][&id];
        ensure!(
            acct["plan_usage"] == true
                && acct["issuer"].as_str().unwrap_or(ISSUER) == ISSUER
                && issuer()? == ISSUER,
            "an official ChatGPT plan grant is required for the OpenAI endpoint"
        );
        if acct["expires_at"].as_f64().unwrap_or_default() <= (now() + 300) as f64
            || rejected.is_some_and(|key| acct["access_token"] == key)
        {
            let fresh = exchange(&[
                ("grant_type", "refresh_token"),
                ("client_id", &token_string(acct, "client_id")?),
                ("refresh_token", &token_string(acct, "refresh_token")?),
                ("resource", RESOURCE),
            ])?;
            tokens(acct, &fresh)?;
            settings::save(&path, &data)?;
        }
        return Ok((
            Some(token_string(&data["accounts"][&id], "access_token")?),
            true,
        ));
    }
    if let Some(k) = std::env::var(&cfg.api_key_env)
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            data["api_keys"][&cfg.api_key_env]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
    {
        return Ok((Some(k), false));
    }
    if cfg.auth != "chatgpt"
        && (cfg.provider == Provider::OpenaiChat
            || cfg.api_base.trim_end_matches('/') != cfg.provider.api_base().trim_end_matches('/'))
    {
        return Ok((None, false));
    }
    bail!(
        "set {} or use freehand login; use --auth none for a keyless local endpoint",
        cfg.api_key_env
    )
}
