use super::*;

#[test]
fn names_round_trip_and_match_across_catalogs_without_inheriting_other_versions() {
    let io = MemoryIo::default();
    let source = json!({
        "anthropic": {"models": {
            "claude-sonnet-5-5": {"name":"Claude Sonnet 5.5", "limit":{"context":1000000}},
            "claude-haiku-4": {"name":42},
            "claude-opus-4-5": {"name":"Claude Opus 4.5 (latest)"},
            "mistral-large-latest": {"name":"Mistral Large (latest)"}
        }},
        "kiro": {"models": {
            "claude-sonnet-5.5":{"name":"Sonnet 5.5"},
            "inhouse":{"name":"Kiro Internal"}
        }},
        "some-relay": {"models": {
            "myvendor/new-model-3.2":{"name":"MyVendor: New Model 3.2"},
            "wrong/new-model-3.2":{"name":"Other Model"},
            "inhouse":{"name":"Inhouse"},
            "other":{"name":"Common Name"}
        }},
        "another-relay":{"models":{"other":{"name":"Common Name"}}},
        "third-relay":{"models":{"other":{"name":"Unusual Name"}}}
    });
    let parsed =
        parse_models_dev_slice(&serde_json::to_vec(&source).expect("encode")).expect("parse");
    save_catalog_snapshot(&io, &parsed, 100, None).expect("save");
    let req = json!({
        "provider_id":"kiro",
        "models":[
            {"id":"claude-sonnet-5.5"},
            {"id":"claude-sonnet-5.6","capabilities":{"catalog_name":"Stale"}},
            {"id":"claude-sonnet-5.5-preview"},
            {"id":"MYVENDOR/NEW-MODEL-3-2"},
            {"id":"inhouse"},
            {"id":"other"},
            {"id":"claude-haiku-4"},
            {"id":"claude-opus-4.5"},
            {"id":"mistral-large-latest"}
        ]
    });
    let reply = enrich_catalog(&io, &req).expect("enrich");
    let models = &reply["results"][0]["models"];
    assert_eq!(models[0]["id"], "claude-sonnet-5.5");
    assert_eq!(
        models[0]["capabilities"]["catalog_name"],
        "Claude Sonnet 5.5"
    );
    assert_eq!(models[0]["limit"]["context"], 1_000_000);
    assert!(models[1]["capabilities"]["catalog_name"].is_null());
    assert!(models[2]["capabilities"]["catalog_name"].is_null());
    assert_eq!(models[3]["capabilities"]["catalog_name"], "New Model 3.2");
    assert_eq!(models[4]["capabilities"]["catalog_name"], "Kiro Internal");
    assert_eq!(models[5]["capabilities"]["catalog_name"], "Common Name");
    assert!(models[6]["capabilities"]["catalog_name"].is_null());
    assert_eq!(models[7]["capabilities"]["catalog_name"], "Claude Opus 4.5");
    assert_eq!(
        models[8]["capabilities"]["catalog_name"],
        "Mistral Large (latest)"
    );
    let offline = enrich_catalog(&MemoryIo::default(), &req).expect("offline");
    assert!(offline["results"][0]["models"][0]["capabilities"]["catalog_name"].is_null());
}

#[test]
fn old_cache_is_readable_and_refetched_without_the_old_etag() {
    let io = MemoryIo::default();
    io.storage_write(
        "catalog_index_v1",
        br#"{"v":1,"p":{"openai":{"gpt-5":{"l":[8000,2000]}}}}"#,
    )
    .expect("index");
    io.storage_write("catalog_meta_v1", br#"{"schema_version":1,"provider_count":1,"model_count":1,"fetched_at":100,"last_attempt_at":100,"etag":"old"}"#).expect("meta");
    assert!(crate::load_meta(&io).populated());
    assert!(crate::load_catalog(&io).is_some());
    let parsed = parse_models_dev_slice(br#"{"openai":{"models":{"gpt-5":{"name":"GPT-5"}}}}"#)
        .expect("parse");
    io.set_http(Ok(HttpStreamOutcome::Catalog {
        etag: Some("new".into()),
        date_secs: None,
        catalog: parsed,
    }));
    let refreshed =
        refresh_catalog(&io, &json!({"now_unix_secs":101}), &json!({})).expect("refresh");
    assert_eq!(refreshed["refreshed"], true);
    assert_eq!(*io.seen_etags.borrow(), vec![None]);
    assert_eq!(crate::load_meta(&io).etag.as_deref(), Some("new"));
}
