use crate::{live::Input, settings::Config, shell};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
#[cfg(test)]
mod tests;
#[derive(Debug)]
pub struct Upgrade;
impl std::fmt::Display for Upgrade {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WebSocket upgrade unavailable")
    }
}
impl std::error::Error for Upgrade {}
pub fn enabled(c: &Config) -> bool {
    if let Some(v) = c.mid_turn_steering.as_bool() {
        return v;
    }
    reqwest::Url::parse(&c.api_base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .as_deref()
        == Some("api.openai.com")
        && c.model.starts_with("gpt-6")
}
pub fn request(
    url: &str,
    key: Option<&str>,
    id: &str,
    body: &Value,
    input: &Input,
    timeout: u64,
    event: &mut impl FnMut(Value),
) -> Result<Value> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async{
        let mut wsurl=reqwest::Url::parse(url)?;let scheme=if wsurl.scheme()=="https"{"wss"}else{"ws"};wsurl.set_scheme(scheme).map_err(|_|Upgrade)?;
        let mut req=wsurl.as_str().into_client_request()?;let headers=req.headers_mut();headers.insert("session_id",id.parse()?);
        if let Some(key)=key{headers.insert("authorization",format!("Bearer {key}").parse()?);}
        let handshake=tokio::time::timeout(Duration::from_secs(8),tokio_tungstenite::connect_async(req)).await;
        let (mut ws,_)=handshake.map_err(|_|Upgrade)?.map_err(|_|Upgrade)?;
        let mut frame=body.clone();let map=frame.as_object_mut().unwrap();map.remove("stream");map.remove("background");frame["type"]="response.create".into();
        ws.send(Message::Text(frame.to_string().into())).await?;
        let mut current:Option<String>=None;let mut attempted=HashSet::new();let mut pending=VecDeque::new();let mut accepted=VecDeque::new();
        let mut consumed=Vec::new();let mut kept=vec![];let mut completed:Option<Value>=None;let mut streamed=BTreeMap::<u64,Value>::new();
        let mut usage=json!({"input_tokens":0,"output_tokens":0,"input_tokens_details":{"cached_tokens":0}});
        let mut active=true;let mut last_data=Instant::now();
        loop{
            ensure!(!shell::INTERRUPTED.load(Ordering::Acquire),"interrupted");
            ensure!(last_data.elapsed()<Duration::from_millis(timeout),"WebSocket idle timeout");
            if let Some(response_id)=&current{
                for (seq,text) in input.pending(){
                    if attempted.insert(seq){
                        let steer=json!({"type":"response.steer","previous_response_id":response_id,"input":text});
                        ws.send(Message::Text(steer.to_string().into())).await?;pending.push_back((seq,text));
                    }
                }
            }
            let Ok(frame)=tokio::time::timeout(Duration::from_millis(45),ws.next()).await else{continue};
            let frame=frame.context("WebSocket closed before completion")??;last_data=Instant::now();
            if frame.is_close(){bail!("WebSocket closed before completion")}
            if !frame.is_text(){continue}
            let v:Value=serde_json::from_str(frame.to_text()?)?;
            match v["type"].as_str(){
                Some("response.created")=>{
                    if current.is_some(){while let Some((seq,text))=accepted.pop_front(){kept.push(json!({"type":"message","role":"user","content":[{"type":"input_text","text":text}]}));consumed.push(seq);}}
                    current=v["response"]["id"].as_str().map(str::to_owned);active=true;streamed.clear();
                }
                Some("response.steer.accepted")=>{if let Some(p)=pending.pop_front(){accepted.push_back(p)}}
                Some("response.steer.failed")=>{pending.pop_front();}
                Some("response.output_text.delta")=>event(json!({"type":"text","delta":v["delta"]})),
                Some("response.reasoning_summary_text.delta")=>event(json!({"type":"reasoning","delta":v["delta"]})),
                Some("response.output_item.done")=>{streamed.insert(v["output_index"].as_u64().unwrap_or(streamed.len() as u64),v["item"].clone());}
                Some("response.completed"|"response.incomplete")=>{
                    let r=&v["response"];if streamed.is_empty(){if let Some(output)=r["output"].as_array(){kept.extend(output.iter().cloned());}}
                    else{kept.extend(std::mem::take(&mut streamed).into_values());}
                    for k in ["input_tokens","output_tokens"]{usage[k]=json!(usage[k].as_u64().unwrap_or(0)+r["usage"][k].as_u64().unwrap_or(0));}
                    let cache=usage["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0)+r["usage"]["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);usage["input_tokens_details"]["cached_tokens"]=json!(cache);
                    active=false;completed=Some(r.clone());
                }
                Some("response.failed"|"error")=>bail!("WebSocket provider error"),_=>{}
            }
            if !active && let Some(reply)=&completed{
                let has_calls=reply["output"].as_array().is_some_and(|it|it.iter().any(|v|v["type"]=="function_call")) || kept.iter().any(|v|v["type"]=="function_call");
                if has_calls || (pending.is_empty() && accepted.is_empty()){
                    let mut r=completed.take().unwrap();r["output"]=json!(kept);r["usage"]=usage;let _=ws.close(None).await;for seq in consumed{input.consumed(seq);}return Ok(r)
                }
            }
        }
    })
}
