use super::*;

#[test]
fn schema_and_validation_agree() {
    let schema = descriptor("browser").unwrap();
    let actions = schema["input_schema"]["properties"]["action"]["enum"]
        .as_array()
        .unwrap();
    assert_eq!(actions.len(), 28);
    assert!(descriptor("browser_click").is_err());
    for bad in [
        json!({}),
        json!({"action":"unknown"}),
        json!({"action":"type","text":"x"}),
        json!({"action":"click","ref":"e4","width":1200}),
        json!({"action":"click","ref":"e4","screenshot":true,"scale":0}),
        json!({"action":"wait"}),
        json!({"action":"wait","seconds":51}),
        json!({"action":"wait","text":"x","timeout":51}),
        json!({"action":"tab_close","tab":""}),
        json!({"action":"tab_select","tab":"t-4"}),
        json!({"action":"tab_close","tab":"123 4"}),
        json!({"action":"screenshot","width":7680,"height":7680}),
        json!({"action":"type","ref":"e1","text":"a","width":4000,"height":3000,"scale":2,"screenshot":true}),
        json!({"action":"screenshot","width":7681}),
        json!({"action":"run","code":""}),
        json!({"action":"click","ref":"e2","modifiers":["js"]}),
        json!({"action":"tabs","gateway":"https://example.com"}),
    ] {
        assert!(validate(&bad).is_err(), "{bad}");
    }
    for valid in [
        json!({"action":"type","text":"","ref":"e4"}),
        json!({"action":"wait","seconds":0.2}),
        json!({"action":"wait","textGone":"正在加载","timeout":50}),
        json!({"action":"tab_select","tab":"T123"}),
        json!({"action":"tab_close","tab":"123"}),
        json!({"action":"click","ref":"e4","screenshot":true,"scale":1.5,"width":390}),
        json!({"action":"run","code":"return args","args":[{"any":"ok"}]}),
    ] {
        validate(&valid).unwrap();
    }
}

#[test]
fn sessions_are_stable_and_namespaced() {
    let ctx = json!({"agent":"claude","caller_key_id":"k1"});
    let a = session_id(&ctx, &Value::Null);
    assert_eq!(a, session_id(&ctx, &json!({"action":"navigate"})));
    assert_ne!(a, session_id(&ctx, &json!({"session":"work"})));
    assert_ne!(
        a,
        session_id(&json!({"agent":"codex","caller_key_id":"k1"}), &Value::Null)
    );
    assert_ne!(
        a,
        session_id(
            &json!({"agent":"claude","caller_key_id":"k2"}),
            &Value::Null
        )
    );
    assert_eq!(port(&json!({})), Ok(PORT));
    assert_eq!(port(&json!({"port":"4627"})), Ok(4627));
    for p in [json!(0), json!(65536), json!("80@evil.test")] {
        assert!(port(&json!({"port":p})).is_err());
    }
}
