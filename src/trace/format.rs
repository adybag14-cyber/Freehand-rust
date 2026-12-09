use serde_json::Value;
use std::fmt::Write;

/// Python's json.dumps spelling, used as a byte contract by Freehand trace SHA-256s.
pub fn json(v: &Value, compact: bool) -> String {
    encode(v, compact, !compact)
}
pub fn encode(v: &Value, compact: bool, ascii: bool) -> String {
    fn string(s: &str, out: &mut String, ascii: bool) {
        let quoted = serde_json::to_string(s).expect("string serialization");
        if !ascii {
            out.push_str(&quoted);
            return;
        }
        for c in quoted.chars() {
            if c as u32 >= 127 {
                for u in c.encode_utf16(&mut [0; 2]) {
                    write!(out, "\\u{u:04x}").unwrap();
                }
            } else {
                out.push(c)
            }
        }
    }
    fn emit(v: &Value, out: &mut String, compact: bool, ascii: bool) {
        match v {
            Value::String(s) => string(s, out, ascii),
            Value::Object(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push_str(if compact { "," } else { ", " })
                    }
                    string(k, out, ascii);
                    out.push_str(if compact { ":" } else { ": " });
                    emit(v, out, compact, ascii);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push_str(if compact { "," } else { ", " })
                    }
                    emit(v, out, compact, ascii)
                }
                out.push(']');
            }
            Value::Number(n) if n.is_f64() => {
                let x = n.as_f64().unwrap();
                let sci = format!("{x:e}");
                let (mantissa, power) = sci.split_once('e').unwrap();
                let exponent: i32 = power.parse().unwrap();
                if !(-4..16).contains(&exponent) {
                    write!(out, "{mantissa}e{exponent:+03}").unwrap();
                } else {
                    let fixed = x.to_string();
                    out.push_str(&fixed);
                    if !fixed.contains('.') {
                        out.push_str(".0");
                    }
                }
            }
            _ => out.push_str(&v.to_string()),
        }
    }
    let mut result = String::new();
    emit(v, &mut result, compact, ascii);
    result
}
