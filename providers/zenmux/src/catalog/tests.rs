use super::*;

#[test]
fn maps_real_reasoning_efforts_without_faking_non_reasoning_models() {
    let models_body = json!({
        "data": [
            {"id": "anthropic/claude-sonnet-4", "output_modalities": ["text"]},
            {"id": "openai/gpt-5", "output_modalities": ["text"]},
            {"id": "openai/gpt-5.1-codex", "output_modalities": ["text"]},
            {"id": "google/gemini-2.5-pro", "output_modalities": ["text"]},
            {"id": "openai/gpt-4o-mini", "output_modalities": ["text"]},
            {"id": "deepseek/deepseek-v4-flash", "output_modalities": ["text"]},
            {
                "id": "deepseek/deepseek-r1",
                "output_modalities": ["text"],
                "reasoning_efforts": ["low", "high"],
                "default_reasoning_effort": "high"
            }
        ]
    });
    let details_body = json!({
        "data": [
            {
                "slug": "anthropic/claude-sonnet-4",
                "supports_reasoning": 2,
                "output_modalities": ["text"],
                "endpoints": [{"suitable_api": "messages"}]
            },
            {
                "slug": "openai/gpt-5",
                "supports_reasoning": 2,
                "output_modalities": ["text"],
                "endpoints": [{"suitable_api": "responses"}]
            },
            {
                "slug": "openai/gpt-5.1-codex",
                "supports_reasoning": 0,
                "output_modalities": ["text"],
                "endpoints": [{"suitable_api": "responses,chat.completions"}]
            },
            {
                "slug": "google/gemini-2.5-pro",
                "supports_reasoning": 1,
                "output_modalities": ["text"],
                "endpoints": [{"suitable_api": "gemini"}]
            },
            {
                "slug": "openai/gpt-4o-mini",
                "supports_reasoning": 0,
                "output_modalities": ["text"],
                "endpoints": [{"suitable_api": "chat.completions"}]
            },
            {
                "slug": "deepseek/deepseek-v4-flash",
                "supports_reasoning": null,
                "output_modalities": ["text"],
                "endpoints": [{"suitable_api": "chat.completions,messages,responses"}]
            }
        ]
    });

    let out = catalog_models(&models_body, Some(&details_body), &BUILDER, None);
    let by_id = |target: &str| {
        out.iter()
            .find(|m| m["id"] == target)
            .unwrap_or_else(|| panic!("missing {target}"))
    };

    assert_eq!(
        by_id("anthropic/claude-sonnet-4")["capabilities"]["reasoning"],
        json!(true)
    );
    assert!(
        by_id("anthropic/claude-sonnet-4")
            .get("reasoning_efforts")
            .is_none()
    );
    assert_eq!(
        by_id("openai/gpt-5")["capabilities"]["reasoning"],
        json!(true)
    );
    assert!(by_id("openai/gpt-5").get("reasoning_efforts").is_none());
    assert_eq!(
        by_id("openai/gpt-5")["protocols"],
        json!(["openai_responses"])
    );
    assert_eq!(
        by_id("openai/gpt-5")["preferred_protocol"],
        json!("openai_responses")
    );
    assert_eq!(
        by_id("openai/gpt-5.1-codex")["capabilities"]["reasoning"],
        json!(true)
    );
    assert_eq!(
        by_id("deepseek/deepseek-v4-flash")["capabilities"]["reasoning"],
        json!(true)
    );
    assert_eq!(
        by_id("google/gemini-2.5-pro")["capabilities"]["reasoning"],
        json!(true)
    );
    assert!(
        by_id("google/gemini-2.5-pro")
            .get("reasoning_efforts")
            .is_none()
    );
    assert_eq!(
        by_id("openai/gpt-4o-mini")["capabilities"]["reasoning"],
        json!(false)
    );
    assert_eq!(by_id("openai/gpt-4o-mini")["protocols"], json!(["openai"]));
    assert!(
        by_id("openai/gpt-4o-mini")
            .get("reasoning_efforts")
            .is_none()
    );
    assert_eq!(
        by_id("deepseek/deepseek-r1")["reasoning_efforts"],
        json!(["low", "high"])
    );
    assert_eq!(
        by_id("deepseek/deepseek-r1")["default_reasoning_effort"],
        json!("high")
    );
}

#[test]
fn zenmux_web_search_uses_adapters_builtin_tools_not_pricing() {
    let models_body = json!({
        "data": [
            {"id": "anthropic/claude-sonnet-4-6", "output_modalities": ["text"]},
            {"id": "minimax/minimax-m4", "output_modalities": ["text"]},
            {"id": "google/gemini-2.5-pro", "output_modalities": ["text"]}
        ]
    });
    let details_body = json!({
        "data": [
            {
                "slug": "anthropic/claude-sonnet-4-6",
                "output_modalities": ["text"],
                "pricing_web_search": "0.01",
                "endpoints": [{
                    "suitable_api": "messages,responses",
                    "adapters": [
                        {"api": "messages", "builtin_tools": ["web_search"]},
                        {"api": "responses", "builtin_tools": ["responses:web_search"]}
                    ]
                }]
            },
            {
                "slug": "minimax/minimax-m4",
                "output_modalities": ["text"],
                "pricing_web_search": "0.01",
                "endpoints": [{
                    "suitable_api": "messages,chat.completions",
                    "adapters": [
                        {"api": "messages", "builtin_tools": []},
                        {"api": "chat.completions", "builtin_tools": []}
                    ]
                }]
            },
            {
                "slug": "google/gemini-2.5-pro",
                "output_modalities": ["text"],
                "endpoints": [{
                    "suitable_api": "gemini",
                    "adapters": [
                        {"api": "gemini", "builtin_tools": ["gemini:web_search"]}
                    ]
                }]
            }
        ]
    });
    let list = catalog_models(&models_body, Some(&details_body), &PAYG, None);
    let by_id = |id: &str| list.iter().find(|m| m["id"] == id).unwrap();
    assert_eq!(
        by_id("anthropic/claude-sonnet-4-6")["web_search"],
        json!({
            "protocols": ["anthropic", "openai_responses"],
            "with_function_tools": true,
            "quirks": []
        })
    );
    assert_eq!(
        by_id("minimax/minimax-m4")["web_search"],
        json!({
            "protocols": [],
            "with_function_tools": false,
            "quirks": []
        })
    );
    assert_eq!(
        by_id("google/gemini-2.5-pro")["web_search"],
        json!({
            "protocols": ["gemini"],
            "with_function_tools": false,
            "quirks": []
        })
    );
}
