use serde_json::json;

use super::*;

fn sample_plugin_item(plugin: &str, name: &str, desc: &str, mode: LoadMode) -> CatalogItem {
    CatalogItem {
        id: format!("tool:{plugin}::{name}"),
        name: name.to_string(),
        description: desc.to_string(),
        load_mode: mode,
        placeholder: false,
        plugin_id: Some(plugin.to_string()),
        peer_id: None,
        group_label: None,
        keywords: Vec::new(),
    }
}

fn sample_placeholder_item(server_id: &str, label: &str) -> CatalogItem {
    CatalogItem {
        id: format!("{server_id}::*"),
        name: server_id.to_string(),
        description: label.to_string(),
        load_mode: LoadMode::Dynamic,
        placeholder: true,
        plugin_id: None,
        peer_id: None,
        group_label: None,
        keywords: Vec::new(),
    }
}

#[test]
fn initialize_instructions_and_find_tools_expose_dynamic_media_and_servers() {
    let entries = vec![
        sample_plugin_item(
            "tools-media-gen",
            "generate_image",
            "Generate an image from a text prompt, or edit/combine reference_images, using an image model configured in ZenPie.",
            LoadMode::Dynamic,
        ),
        sample_plugin_item(
            "tools-media-gen",
            "generate_video",
            "Generate a short video from a text prompt using a video model configured in ZenPie.",
            LoadMode::Dynamic,
        ),
        sample_plugin_item(
            "tools-web-search",
            "web_search",
            "Search the web and return ranked results.",
            LoadMode::Dynamic,
        ),
        sample_placeholder_item("mcp-github-mcp-server", "GitHub"),
    ];

    let instr = build_initialize_instructions(&entries).expect("instructions");
    let first_line = instr.lines().next().expect("first line");
    assert!(
        first_line.chars().count() <= HUB_LINE_MAX_CHARS,
        "opening summary line must fit Pi's 250-char budget: len={}",
        first_line.chars().count()
    );
    assert!(instr.chars().count() <= INSTRUCTIONS_MAX_CHARS);
    assert!(first_line.contains("generate_image"), "{first_line}");
    assert!(instr.contains("zenpie_find_tools"), "{instr}");
    assert!(instr.contains("GitHub"), "{instr}");
    assert!(instr.contains("- media-gen:"), "{instr}");
    assert!(instr.contains("- web-search:"), "{instr}");

    let meta = build_meta_tools(&entries);
    assert_eq!(meta.len(), 2);
    let find_desc = meta[0]["description"].as_str().expect("find desc");
    assert!(find_desc.chars().count() <= FIND_TOOLS_DESC_MAX_CHARS);
    assert!(find_desc.contains("generate_image"), "{find_desc}");
    assert!(find_desc.contains("generate_video"), "{find_desc}");
    assert!(find_desc.contains("web_search"), "{find_desc}");
    assert!(find_desc.contains("GitHub"), "{find_desc}");
}

#[test]
fn bilingual_and_stemmed_find_tools_ranking_handles_image_queries_and_rejects_unrelated() {
    let img_desc = "Generate an image from a text prompt, or edit/combine reference_images, using an image model configured in ZenPie.";
    let vid_desc =
        "Generate a short video from a text prompt using a video model configured in ZenPie.";
    let res_desc =
        "Wait for a pending image or video job returned by generate_image or generate_video.";

    for q in [
        "image",
        "image generation",
        "generate images",
        "text to image",
        "生图",
        "图片生成",
        "帮我画图",
        "联网搜索",
    ] {
        let target_name = if q == "联网搜索" {
            "web_search"
        } else {
            "generate_image"
        };
        let target_desc = if q == "联网搜索" {
            "Search the web and return ranked results."
        } else {
            img_desc
        };
        assert!(
            score_find_tools_query(q, target_name, target_desc).is_some(),
            "query `{q}` must match {target_name}"
        );
    }

    let img_score = score_find_tools_query("image generation", "generate_image", img_desc)
        .expect("image score");
    let res_score =
        score_find_tools_query("image generation", "generation_result", res_desc).unwrap_or(0);
    let vid_score =
        score_find_tools_query("image generation", "generate_video", vid_desc).unwrap_or(0);
    assert!(
        img_score > res_score && img_score > vid_score,
        "generate_image ({img_score}) should outrank generation_result ({res_score}) and generate_video ({vid_score})"
    );
    assert!(score_find_tools_query("database sql migration", "generate_image", img_desc).is_none());
}

#[test]
fn resolve_callable_entry_and_progressive_actions_work_end_to_end() {
    let entries_json = json!([
        {
            "id": "tool:tools-media-gen::generate_image",
            "name": "generate_image",
            "description": "Generate an image from a text prompt.",
            "load_mode": "dynamic",
            "plugin_tool": {"plugin_id": "tools-media-gen", "tool": "generate_image"}
        },
        {
            "id": "tool:tools-web-search::web_search",
            "name": "web_search",
            "description": "Search the web.",
            "load_mode": "dynamic",
            "plugin_tool": {"plugin_id": "tools-web-search", "tool": "web_search"}
        }
    ]);

    let meta_res = progressive_meta_action(&json!({"entries": entries_json}));
    assert!(meta_res["summary_line"].as_str().unwrap().len() <= 250);
    assert_eq!(meta_res["meta_tools"].as_array().map(Vec::len), Some(2));

    let find_hit = progressive_find_action(&json!({"query": "生图", "entries": entries_json}));
    assert_eq!(find_hit["hits"][0]["name"], "generate_image");
    assert!(find_hit["hint"].is_null());

    let find_zero =
        progressive_find_action(&json!({"query": "nonexistent sql", "entries": entries_json}));
    assert!(find_zero["hits"].as_array().unwrap().is_empty());
    assert_eq!(find_zero["available_catalog"].as_array().unwrap().len(), 2);
    assert!(find_zero["hint"].is_string());

    let resolved_prefixed = progressive_resolve_action(&json!({
        "requested": "mcp__zenpie__generate_image",
        "entries": entries_json
    }));
    assert_eq!(resolved_prefixed["matched"], true);
    assert_eq!(resolved_prefixed["name"], "generate_image");

    let resolved_tool_id = progressive_resolve_action(&json!({
        "requested": "tool:tools-media-gen::generate_image",
        "entries": entries_json
    }));
    assert_eq!(resolved_tool_id["matched"], true);
    assert_eq!(
        resolved_tool_id["id"],
        "tool:tools-media-gen::generate_image"
    );

    let resolved_missing = progressive_resolve_action(&json!({
        "requested": "nonexistent_tool",
        "entries": entries_json
    }));
    assert_eq!(resolved_missing["matched"], false);
}

#[test]
fn tool_groups_normalize_unifies_per_tool_and_bare_legacy_assignments() {
    let settings = json!({
        "assignments": [
            {"id": "tool:tools-web-search::web_search", "enabled": true, "targets": {"mode": "specific", "agents": ["claude"]}},
            {"id": "tool:tools-web-search::fetch", "enabled": false, "targets": {"mode": "specific", "agents": ["codex"]}},
            {"id": "web_search", "enabled": true, "targets": {"mode": "specific", "agents": ["zed"]}},
            {"id": "tool:tools-removed::legacy_tool", "label": "旧工具（插件未启用）", "enabled": true}
        ]
    });
    let reflected = json!([
        {
            "plugin_id": "tools-web-search",
            "plugin_name": "联网搜索",
            "tool_id": "tool:tools-web-search::web_search",
            "name": "web_search",
            "title": "Web Search",
            "description": "Search the web"
        },
        {
            "plugin_id": "tools-web-search",
            "plugin_name": "联网搜索",
            "tool_id": "tool:tools-web-search::fetch",
            "name": "fetch",
            "title": "Web Fetch",
            "description": "Fetch web page"
        }
    ]);
    let res = tool_groups_normalize_action(&json!({
        "settings": settings,
        "reflected_tools": reflected
    }));
    let groups = res["groups"].as_array().expect("groups");
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["id"], "tool:tools-web-search");
    assert_eq!(groups[0]["label"], "联网搜索");
    assert_eq!(groups[0]["assignment"]["enabled"], true);
    assert_eq!(groups[0]["detached"], false);
    assert_eq!(groups[1]["id"], "tool:tools-removed");
    assert_eq!(groups[1]["detached"], true);
    assert_eq!(groups[1]["assignment"]["label"], "旧工具");

    // Upsert prunes legacy per-tool and bare names cleanly
    let upserted = tool_groups_normalize_action(&json!({
        "settings": settings,
        "reflected_tools": reflected,
        "upsert": {
            "id": "tool:tools-web-search",
            "label": "联网搜索与网页抓取（插件未启用）",
            "enabled": true,
            "targets": {"mode": "global"},
            "load_mode": "dynamic"
        }
    }));
    let norm_ids: Vec<&str> = upserted["normalized_assignments"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    assert_eq!(norm_ids, ["tool:tools-web-search", "tool:tools-removed"]);
}
