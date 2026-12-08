use super::*;
use std::{net::TcpListener, thread};
use tokio_tungstenite::tungstenite::accept;
#[test]
fn accepted_steer_is_inserted_once_and_usage_spans_the_chain() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut ws = accept(s).unwrap();
        let create: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(create["type"], "response.create");
        assert!(create.get("stream").is_none());
        let created = |id: &str| {
            Message::Text(
                json!({"type":"response.created","response":{"id":id}})
                    .to_string()
                    .into(),
            )
        };
        let completed = |text: &str| {
            Message::Text(json!({"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":9,"output_tokens":1},"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}]}}).to_string().into())
        };
        ws.send(created("first")).unwrap();
        let steer: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(steer["previous_response_id"], "first");
        assert_eq!(steer["input"], "new instruction");
        ws.send(Message::Text(
            json!({"type":"response.steer.accepted"}).to_string().into(),
        ))
        .unwrap();
        ws.send(completed("early")).unwrap();
        ws.send(created("second")).unwrap();
        ws.send(completed("final")).unwrap();
        let _ = ws.read();
    });
    let input = Input::default();
    input.submit("new instruction".into());
    let v = request(
        &format!("http://{addr}/v1/responses"),
        None,
        "test",
        &json!({"model":"fixture","stream":true}),
        &input,
        4000,
        &mut |_| {},
    )
    .unwrap();
    assert!(input.pending().is_empty());
    assert_eq!(v["output"].as_array().unwrap().len(), 3);
    assert_eq!(v["output"][1]["role"], "user");
    assert_eq!(v["usage"]["input_tokens"], 18);
    worker.join().unwrap();
}
