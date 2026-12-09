use crate::trace;
use serde_json::{Value, json};
fn stripped(v: &Value, count: &mut usize) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(|v| stripped(v, count)).collect()),
        Value::Object(m)
            if matches!(
                v["type"].as_str(),
                Some("input_image" | "image" | "image_url")
            ) =>
        {
            *count += 1;
            json!({"type":m["type"]})
        }
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), stripped(v, count)))
                .collect(),
        ),
        _ => v.clone(),
    }
}
pub(super) fn size(items: &[Value]) -> (usize, usize) {
    let mut images = 0;
    let stripped = Value::Array(items.iter().map(|v| stripped(v, &mut images)).collect());
    (
        trace::format::encode(&stripped, false, false)
            .chars()
            .count(),
        images,
    )
}

#[derive(PartialEq, Eq)]
enum Atom {
    Text(String),
    Image(String),
    User(Value),
    Other(Value),
}
fn atoms(v: &Value, out: &mut Vec<Atom>) {
    match v {
        Value::String(s) => out.push(Atom::Text(s.into())),
        Value::Array(a) => {
            for v in a {
                atoms(v, out)
            }
        }
        Value::Object(m) => {
            if matches!(
                v["type"].as_str(),
                Some("input_image" | "image_url" | "image")
            ) {
                let s = v["source"]["data"]
                    .as_str()
                    .or(v["source"]["url"].as_str())
                    .or(v["image_url"]["url"].as_str())
                    .or(v["image_url"].as_str())
                    .unwrap_or("");
                out.push(Atom::Image(s.into()));
                return;
            }
            if matches!(
                v["type"].as_str(),
                None | Some("text" | "input_text" | "output_text")
            ) && !m.contains_key("content")
                && let Some(t) = v["text"].as_str()
            {
                out.push(Atom::Text(t.into()));
                return;
            }
            let mut own = v.clone();
            own.as_object_mut().unwrap().remove("content");
            let user = v["role"] == "user" && matches!(v["type"].as_str(), None | Some("message"));
            out.push(if user {
                Atom::User(own)
            } else {
                Atom::Other(own)
            });
            atoms(&v["content"], out);
        }
        Value::Null => {}
        _ => out.push(Atom::Other(v.clone())),
    }
}
pub(super) fn viewed(old: &[Value], new: &[Value]) -> Option<Vec<Value>> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut a = vec![];
    let mut b = vec![];
    for item in old {
        atoms(item, &mut a)
    }
    for item in new {
        atoms(item, &mut b)
    }
    let mut items = vec![];
    let mut prior = a.iter().filter(|t| !matches!(t, Atom::Image(_))).peekable();
    let mut labels = 0;
    for token in &b {
        if let Atom::Image(data) = token {
            if a.iter().any(|v| v == token) {
                continue;
            }
            let b64 = data
                .split_once("base64,")
                .filter(|_| data.starts_with("data:"))
                .map_or(data.as_str(), |(_, s)| s);
            let mut item = json!({"kb":b64.len()*3/4/1024});
            if let Ok(bytes) = STANDARD.decode(&b64.as_bytes()[..b64.len().min(87384)]) {
                let dims = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24 {
                    Some((
                        u32::from_be_bytes(bytes[16..20].try_into().unwrap()),
                        u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
                    ))
                } else if (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"))
                    && bytes.len() >= 10
                {
                    Some((
                        u16::from_le_bytes([bytes[6], bytes[7]]) as u32,
                        u16::from_le_bytes([bytes[8], bytes[9]]) as u32,
                    ))
                } else if bytes.starts_with(&[255, 216, 255]) {
                    let mut i = 2;
                    let mut dims = None;
                    while i + 9 < bytes.len() && bytes[i] == 255 {
                        let m = bytes[i + 1];
                        if (0xc0..=0xcf).contains(&m) && ![0xc4, 0xc8, 0xcc].contains(&m) {
                            dims = Some((
                                u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32,
                                u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32,
                            ));
                            break;
                        }
                        i += 2 + u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
                    }
                    dims
                } else {
                    None
                };
                if let Some((w, h)) = dims {
                    item["w"] = json!(w);
                    item["h"] = json!(h);
                }
            }
            items.push(item);
        } else if prior.peek().is_some_and(|v| *v == token) {
            prior.next();
        } else {
            match token {
                Atom::Text(s) => labels += s.chars().count(),
                Atom::User(_) => {}
                _ => return None,
            }
        }
    }
    (!items.is_empty() && prior.next().is_none() && labels <= 400).then_some(items)
}
