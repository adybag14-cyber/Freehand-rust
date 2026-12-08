use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
};

pub fn invoke(home: &Path, request: Value, mut event: impl FnMut(Value)) -> Result<Value> {
    ensure!(
        cfg!(feature = "copilot-sdk"),
        "rebuild with --features copilot-bundled or copilot-sdk to use GitHub Copilot"
    );
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("__copilot").env("FREEHAND_HOME", home);
    for (k, _) in std::env::vars_os() {
        let k_str = k.to_string_lossy();
        if k_str.starts_with("COPILOT_PROVIDER")
            || matches!(
                k_str.as_ref(),
                "GITHUB_COPILOT_API_TOKEN" | "COPILOT_API_URL"
            )
        {
            command.env_remove(k);
        }
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    {
        let mut input = child.stdin.take().context("missing Copilot helper input")?;
        writeln!(input, "{request}")?;
    }
    let mut result = None;
    let mut failure = None;
    for line in BufReader::new(child.stdout.take().context("missing helper output")?).lines() {
        let line = line?;
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(r) = v.get("result") {
            result = Some(r.clone())
        } else if let Some(e) = v["error"].as_str() {
            failure = Some(e.to_owned())
        } else if let Some(code) = v["login"]["code"].as_str() {
            eprintln!("Visit https://github.com/login/device and enter {code}");
        } else if v["type"].is_string() {
            event(v)
        }
    }
    let status = child.wait()?;
    if let Some(msg) = failure {
        bail!("{msg}")
    }
    ensure!(status.success(), "native Copilot helper failed");
    result.context("Copilot helper returned no result")
}
#[cfg(not(feature = "copilot-sdk"))]
pub fn worker(_: &Path) -> Result<()> {
    bail!("Copilot SDK support is optional")
}
#[cfg(feature = "copilot-sdk")]
pub fn worker(home: &Path) -> Result<()> {
    use std::io::Read;
    let mut data = String::new();
    std::io::stdin()
        .take(64 * 1024 * 1024)
        .read_to_string(&mut data)?;
    let request: Value = serde_json::from_str(&data)?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = rt.block_on(native::handle(home, &request));
    match result {
        Ok(v) => println!("{}", json!({"result":v})),
        Err(e) => println!("{}", json!({"error":e.to_string()})),
    }
    Ok(())
}
pub fn ready_status(home: &Path) -> Result<Value> {
    let info = invoke(home, json!({"op":"status"}), |_| {})?;
    crate::settings::save(&home.join("copilot-status.json"), &info)?;
    Ok(info)
}

#[cfg(feature = "copilot-sdk")]
mod native {
    use super::*;
    use copilot_sdk::{
        Client, ClientMode, ClientOptions, CreateSessionOptions, InProcessRuntimeOptions,
        RuntimeConnection,
    };
    use std::{collections::HashSet, time::Duration};
    fn managed(v: &Value) -> Result<()> {
        let keys = &v["managedKeys"];
        let unmanaged = keys.is_null()
            || keys.as_array().is_some_and(Vec::is_empty)
            || keys.as_object().is_some_and(serde_json::Map::is_empty);
        ensure!(
            v["failClosed"] == false
                && unmanaged
                && [
                    "bypassPermissionsDisabled",
                    "policyHelperFailure",
                    "sandboxEnabledByUndeterminedPolicy"
                ]
                .iter()
                .all(|key| v[*key].is_null() || v[*key] == false),
            "Copilot managed settings require an approved client"
        );
        Ok(())
    }
    async fn status(client: &Client) -> Result<Value> {
        let info = client
            .get_auth_status()
            .await
            .context("could not read Copilot sign-in status")?;
        Ok(json!({"authenticated":info.is_authenticated,"login":info.login}))
    }
    async fn login(client: &Client, allow: bool) -> Result<Value> {
        let flow = client
            .call(
                "account.deviceCodeLogin.begin",
                Some(json!({"host":"https://github.com"})),
            )
            .await
            .context("could not start device sign-in")?;
        let id = flow["flowId"].as_str().context("missing flow ID")?;
        let mut step = flow["step"].clone();
        let result=async {
            let mut consented=false;
            loop {
                let kind=step["kind"].as_str();let outcome=step["result"]["status"].as_str();
                if kind==Some("completed") && outcome==Some("completed"){return status(client).await}
                let mut advance=json!({"flowId":id});
                if outcome==Some("needs-plaintext-consent"){
                    ensure!(allow && !consented,"the runtime needs consent to store a local credential; use --allow-plaintext to approve");
                    advance["allowPlaintext"]=true.into();consented=true;
                }else if kind==Some("device-code"){
                    ensure!(step["verificationUri"].as_str().unwrap_or("").trim_end_matches('/')=="https://github.com/login/device","unexpected verification URI");
                    println!("{}",json!({"login":{"code":step["userCode"]}}));
                }else{ensure!(kind==Some("awaiting"),"device sign-in was declined, expired, or requires account selection");}
                step=client.call("account.deviceCodeLogin.advance",Some(advance)).await.context("device sign-in expired or failed")?;
            }
        }.await;
        if result.is_err() {
            let _ = client
                .call("account.deviceCodeLogin.cancel", Some(json!({"flowId":id})))
                .await;
        }
        result
    }
    fn history(items: &Value) -> Result<Vec<Value>> {
        let mut out = vec![];
        for (i, m) in items
            .as_array()
            .context("invalid transcript")?
            .iter()
            .enumerate()
        {
            let mut text = String::new();
            let mut images = vec![];
            if let Some(s) = m["content"].as_str() {
                text = s.into()
            } else if let Some(parts) = m["content"].as_array() {
                for p in parts {
                    if p["type"] == "text" {
                        text.push_str(p["text"].as_str().unwrap_or(""))
                    } else if p["type"] == "image_url" {
                        let u = p["image_url"]["url"].as_str().context("invalid image")?;
                        let (mime, data) = u
                            .strip_prefix("data:")
                            .and_then(|s| s.split_once(";base64,"))
                            .context("Copilot accepts inline images")?;
                        images.push(json!({"type":"blob","mimeType":mime,"data":data,"displayName":"image"}));
                    }
                }
            }
            match m["role"].as_str(){
                Some("user")=>out.push(json!({"type":"user.message","data":{"content":text,"attachments":images}})),
                Some("assistant")=>{
                    let calls=m["tool_calls"].as_array().into_iter().flatten().map(|c|Ok(json!({"toolCallId":c["id"],"name":c["function"]["name"],"arguments":serde_json::from_str::<Value>(c["function"]["arguments"].as_str().unwrap_or("{}"))?}))).collect::<Result<Vec<Value>>>()?;
                    out.push(json!({"type":"assistant.message","data":{"messageId":format!("freehand-{i}"),"content":text,"toolRequests":calls}}));
                    for c in calls{out.push(json!({"type":"tool.execution_start","data":{"toolCallId":c["toolCallId"],"toolName":c["name"],"arguments":c["arguments"]}}))}
                }
                Some("tool")=>out.push(json!({"type":"tool.execution_complete","data":{"toolCallId":m["tool_call_id"],"success":true,"result":{"content":text}}})),
                _=>bail!("invalid Copilot transcript role")
            }
        }
        Ok(out)
    }
    async fn turn(client: &Client, r: &Value) -> Result<Value> {
        let mut opts = CreateSessionOptions::default();
        opts.model = Some(r["model"].as_str().context("missing model")?.into());
        opts.system_message = Some(serde_json::from_value(
            json!({"mode":"replace","content":r["prompt"]}),
        )?);
        opts.enable_config_discovery = Some(false);
        opts.instructions.skip_custom_instructions = Some(true);
        opts.hooks.enable_repository_hooks = Some(false);
        opts.hooks.enable_host_hooks = Some(false);
        opts.skills.enabled = Some(false);
        opts.state.infinite_sessions = Some(serde_json::from_value(json!({"enabled":false}))?);
        opts.state.memory = Some(serde_json::from_value(json!({"enabled":false}))?);
        opts.state.enable_cross_session_store = Some(false);
        opts.state.skip_embedding_retrieval = Some(true);
        opts.execution.max_tool_turns = Some(1);
        opts.execution.autopilot = Some(serde_json::from_value(
            json!({"continuationEnabled":false,"maxContinues":0}),
        )?);
        opts.github.fetch_managed_settings = Some(true);
        opts.events.streaming = Some(true);
        if let Some(e) = r["effort"].as_str()
            && client
                .list_models()
                .await
                .context("could not list Copilot models")?
                .iter()
                .any(|m| {
                    m.id == r["model"].as_str().unwrap_or("")
                        && serde_json::to_value(m).ok().is_some_and(|v| {
                            v["capabilities"]["supports"]["reasoningEffort"] == true
                        })
                })
        {
            opts.inference.reasoning_effort = Some(e.into());
        }
        let mut tools = Vec::new();
        let mut allowed = Vec::new();
        for t in r["tools"].as_array().into_iter().flatten() {
            ensure!(t["name"] == "bash", "unexpected model tool");
            tools.push(serde_json::from_value(json!({"name":"bash","description":t["description"],"parameters":t["parameters"],"defer":"never","overridesBuiltInTool":true}))?);
            allowed.push("custom:bash".to_owned());
        }
        opts.tools.definitions = Some(tools);
        opts.tools.available_tools = Some(allowed);
        let prepared = client
            .prepare_session(opts)
            .context("could not configure isolated Copilot session")?;
        let mut events = prepared.subscribe();
        let session = prepared
            .start()
            .await
            .context("could not open Copilot session")?;
        let id = session.id().clone();
        let result=async{
            let policy=||client.call("session.managedSettings.get",Some(json!({"sessionId":id.to_string()})));
            managed(&policy().await.context("Copilot managed settings unavailable")?)?;
            session.rpc().history().import_conversation(serde_json::from_value(json!({"events":history(&r["items"])?}))?).await.context("Copilot rejected the imported transcript")?;
            session.rpc().send_messages(serde_json::from_value(json!({"messages":[],"maxToolTurns":1}))?).await.context("could not start Copilot model turn")?;
            let mut text=String::new();let mut usage=Value::Null;let mut calls=vec![];let mut seen=HashSet::new();let mut active=false;
            let mut last=false;let mut reason=String::from("stop");
            loop {
                let e=events.recv().await.context("Copilot event stream closed")?;let d=&e.data;
                if e.agent_id.is_some() || d["agentId"].is_string(){continue}
                if e.event_type=="session.managed_settings_resolved"{managed(d)?}
                if e.event_type=="assistant.turn_start"{active=true}
                if !active && e.event_type!="session.error"{continue}
                match e.event_type.as_str(){
                    "assistant.message_delta"|"assistant.reasoning_delta"=>println!("{}",json!({"type":if e.event_type=="assistant.message_delta"{"text"}else{"reasoning"},"delta":d["deltaContent"]})),
                    "assistant.message"=>{
                        text.push_str(d["content"].as_str().unwrap_or(""));
                        last=d["chunkIndex"].as_u64().unwrap_or(0)+1>=d["chunkCount"].as_u64().unwrap_or(1);
                        for c in d["toolRequests"].as_array().into_iter().flatten(){
                            if seen.insert(c["toolCallId"].to_string()){calls.push(json!({"id":c["toolCallId"],"type":"function","function":{"name":c["name"],"arguments":c["arguments"].to_string()}}))}
                        }
                    }
                    "assistant.usage"=>{
                        ensure!(d["contentFilterTriggered"]!=true && d["finishReason"]!="content_filter","Copilot content filter ended the request");
                        usage=json!({"prompt_tokens":d["inputTokens"],"completion_tokens":d["outputTokens"],"prompt_tokens_details":{"cached_tokens":d["cacheReadTokens"]}});
                        reason=d["finishReason"].as_str().unwrap_or("stop").into();
                    }
                    "session.idle"=>break,"session.error"=>bail!("Copilot could not complete this model turn"),_=>{}
                }
                if last && !usage.is_null(){break}
            }
            managed(&policy().await.context("Copilot managed settings unavailable")?)?;
            ensure!(last,"Copilot returned no complete assistant message");
            let mut msg=json!({"role":"assistant","content":text});if !calls.is_empty(){msg["tool_calls"]=json!(calls)}
            Ok(json!({"choices":[{"message":msg,"finish_reason":if reason=="max_tokens"{"length"}else{&reason}}],"usage":usage}))
        }.await;
        let _ = session.abort().await;
        drop(session);
        let _ = client.delete_session(&id).await;
        result
    }
    pub async fn handle(home: &Path, r: &Value) -> Result<Value> {
        let mut runtime = InProcessRuntimeOptions::default();
        runtime.owned.base_directory = Some(home.join("copilot-sdk"));
        runtime.runtime_library_path = std::env::var_os("FREEHAND_COPILOT_LIBRARY").map(Into::into);
        let opts = ClientOptions::new(ClientMode::Empty)
            .with_runtime(RuntimeConnection::InProcess(runtime));
        let client=Client::start(opts).await.map_err(|_|anyhow::anyhow!("could not start the pinned native Copilot runtime; check FREEHAND_COPILOT_LIBRARY or install the bundled build"))?;
        let future = async {
            match r["op"].as_str() {
                Some("status") => status(&client).await,
                Some("runtime-health") => {
                    client
                        .get_status()
                        .await
                        .context("native runtime handshake failed")?;
                    Ok(json!({"ready":true}))
                }
                Some("login") => login(&client, r["allow_plaintext"] == true).await,
                Some("logout") => {
                    client
                        .call("account.logoutCurrent", None)
                        .await
                        .context("Copilot logout failed")?;
                    status(&client).await
                }
                Some("models") => {
                    let list = client
                        .list_models()
                        .await
                        .context("could not list Copilot models")?;
                    Ok(json!(list.into_iter().map(|v| v.id).collect::<Vec<_>>()))
                }
                Some("call") => turn(&client, r).await,
                _ => bail!("invalid Copilot operation"),
            }
        };
        let res = tokio::time::timeout(Duration::from_secs(600), future)
            .await
            .context("Copilot operation timed out");
        let _ = client.stop().await;
        res?
    }
}
