use super::*;
use std::cell::RefCell;
use std::io::Read;

#[test]
fn browser_callback_pkce_and_claims() {
    for valid_nonce in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let captured = RefCell::new(HashMap::<String, String>::new());
        let browser = RefCell::new(None);
        let result = login_flow(
            home.path(),
            0,
            false,
            |url| {
                let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
                let mut cb = Url::parse(&params["redirect_uri"]).unwrap();
                cb.query_pairs_mut().extend_pairs([
                    ("code", "fixture-code"),
                    ("state", &params["state"]),
                    ("client_id", "fixture-client"),
                ]);
                *captured.borrow_mut() = params;
                *browser.borrow_mut() = Some(thread::spawn(move || {
                    let mut sock =
                        std::net::TcpStream::connect(("127.0.0.1", cb.port().unwrap())).unwrap();
                    write!(
                        sock,
                        "GET {}?{} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                        cb.path(),
                        cb.query().unwrap()
                    )
                    .unwrap();
                    let mut reply = String::new();
                    let _ = sock.read_to_string(&mut reply);
                    assert!(reply.starts_with("HTTP/1.1 200"));
                }));
            },
            |form| {
                let params = captured.borrow();
                let fields: HashMap<_, _> = form.iter().copied().collect();
                assert_eq!(
                    params["code_challenge"],
                    URL_SAFE_NO_PAD.encode(Sha256::digest(fields["code_verifier"].as_bytes()))
                );
                assert_eq!(fields["code"], "fixture-code");
                assert_eq!(fields["redirect_uri"], params["redirect_uri"]);
                let claims = json!({"iss":ISSUER,"aud":"fixture-client","sub":"local-test","exp":now()+3600,
                "nonce":if valid_nonce {&params["nonce"]} else {"unrelated"}});
                let payload = URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
                Ok(
                    json!({"id_token":format!("fixture.{payload}.fixture"),"access_token":"example-access","refresh_token":"example-refresh","expires_in":3600,"scope":PLAN}),
                )
            },
        );
        browser.into_inner().unwrap().join().unwrap();
        assert_eq!(result.is_ok(), valid_nonce);
        assert_eq!(home.path().join("auth.json").exists(), valid_nonce);
        if valid_nonce {
            let mut cfg = Config::default();
            cfg.resolve().unwrap();
            assert_eq!(
                credential(home.path(), &cfg).unwrap(),
                (Some("example-access".into()), true)
            );
            cfg.api_base = "http://127.0.0.1/fake".into();
            cfg.auth = "chatgpt".into();
            assert!(credential(home.path(), &cfg).is_err());
        }
    }
}

#[test]
fn a_registration_from_a_loopback_issuer_cannot_authorize_cloud_calls() {
    let state = tempfile::tempdir().unwrap();
    settings::save(&state.path().join("auth.json"),&json!({"active":"user","accounts":{"user":{
        "issuer":"http://127.0.0.1:12000","client_id":"fixture","refresh_token":"fixture","access_token":"fixture","expires_at":now()+3600,"plan_usage":true
    }}})).unwrap();
    let mut cfg = Config {
        auth: "chatgpt".into(),
        ..Default::default()
    };
    cfg.resolve().unwrap();
    assert!(credential(state.path(), &cfg).is_err());
}
