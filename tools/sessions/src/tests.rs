use super::*;

#[test]
fn schema_and_argument_boundaries() {
    for tool in TOOLS {
        let d = descriptor(tool).unwrap();
        assert_eq!(d["name"], tool);
        assert_eq!(d["annotations"]["readOnlyHint"], true);
        assert_eq!(d["input_schema"]["additionalProperties"], false);
    }
    assert!(descriptor("list_files").is_err());
    for agent in ["codex", "claude", "cursor", "opencode", "kimi"] {
        assert!(
            validate(
                "search_sessions",
                &json!({"query":"test","agent":agent,"context":3,"include_tools":true})
            )
            .is_ok()
        );
        let id = format!("{agent}:{}", "a".repeat(32));
        assert!(validate("read_session", &json!({"session":id})).is_ok());
    }
    assert!(
        validate(
            "search_sessions",
            &json!({"query":"布局 \"回归 测试\"","agent":"claude","days":3,"limit":50})
        )
        .is_ok()
    );
    for q in [
        json!({}),
        json!(true),
        json!({"query":" "}),
        json!({"query":"测试","agent":"all"}),
        json!({"query":"x","path":"/"}),
        json!({"query":"x","limit":0}),
        json!({"query":"x","include_tools":"true"}),
        json!({"query":"x","context":4}),
        json!({"query":"a","days":1.5}),
        json!({"query":"a","days":3651}),
        json!({"query":"x","limit":51}),
        json!({"query":"测".repeat(257)}),
    ] {
        assert!(validate("search_sessions", &q).is_err(), "{q}");
    }
    let id = format!("codex:{}", "a".repeat(32));
    for q in [
        json!({"session":id}),
        json!({"session":id,"from":2,"offset":3,"max_chars":256}),
        json!({"session":id,"find":"layout"}),
    ] {
        assert!(validate("read_session", &q).is_ok());
    }
    for q in [
        json!({"session":"../file"}),
        json!({"session":id,"from":-1}),
        json!({"session":id,"max_chars":32001}),
        json!({"session":id,"find":"layout","from":0}),
        json!({"session":id,"caller":"evil"}),
    ] {
        assert!(validate("read_session", &q).is_err(), "{q}");
    }
}

#[test]
fn pairing_is_bound_to_purpose_and_reply() {
    let proof = signature("test", "challenge", b"nonce");
    let msg = json!({"data":"nonce","proof":proof});
    assert_eq!(verified("test", "challenge", &msg), Some("nonce"));
    assert_eq!(verified("test", "query", &msg), None);
    assert_eq!(verified("other", "challenge", &msg), None);
    assert_eq!(
        verified("test", "challenge", &json!({"data":"new","proof":proof})),
        None
    );
}

#[test]
fn only_local_numeric_port_and_named_callers() {
    assert_eq!(port(&json!({})), Ok(3698));
    assert_eq!(port(&json!({"port":"4627"})), Ok(4627));
    for v in [
        json!(80),
        json!("127.0.0.1:9999"),
        json!(65536),
        json!(false),
    ] {
        assert!(port(&json!({"port":v})).is_err());
    }
    assert!(identity(&json!({})).is_err());
    assert!(identity(&json!({"caller_key_id":"k"})).is_err());
    assert!(identity(&json!({"agent":"codex"})).is_err());
    let c = json!({"agent":"claude","caller_key_id":"k"});
    for local in [json!(null), json!("other"), json!(false)] {
        let mut denied = c.clone();
        denied["local_mcp_agent"] = local;
        assert!(identity(&denied).is_err());
    }
    let mut verified = c.clone();
    verified["local_mcp_agent"] = json!("claude");
    assert_eq!(identity(&verified), identity(&c));
    let (agent, hash) = identity(&c).unwrap();
    assert_eq!(agent, "claude");
    assert_eq!(hash.len(), 64);
    assert!(!hash.contains('k'));
}
