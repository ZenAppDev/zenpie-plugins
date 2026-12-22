//! 声明式响应遥测规则表（供宿主 `telemetry.rs` 在原生流式热路径零 Wasm 调用解析 TTFT、实时阶段、Token 与工具调用）。

use serde_json::Value;

const TELEMETRY_SPECS_JSON: &str = r#"{
  "openai_chat": {
    "force_json": false,
    "json_chunk_ttft_markers": [],
    "tools_offered": {
      "array_path": "/tools",
      "nested_array_paths": [],
      "count_non_empty_object_fallback": false
    },
    "ttft_rules": [
      {
        "each_at": ["/choices"],
        "any_non_empty_str": ["/delta/content", "/delta/reasoning_content", "/delta/reasoning", "/delta/reasoning_text"],
        "any_non_empty_array": ["/delta/tool_calls"],
        "any_non_null": ["/delta/function_call"]
      },
      {
        "when": [["/type", ["response.output_text.delta", "response.reasoning_text.delta", "response.reasoning_summary_text.delta", "response.function_call_arguments.delta", "response.custom_tool_call_input.delta", "response.refusal.delta"]]],
        "any_non_empty_str": ["/delta"]
      },
      {
        "when": [["/type", ["response.content_part.added"]]],
        "always": true
      }
    ],
    "phase_rules": {
      "thinking_rules": [
        {
          "each_at": ["/choices"],
          "any_non_empty_str": ["/delta/reasoning_content", "/delta/reasoning", "/delta/reasoning_text"]
        },
        {
          "when": [["/type", ["response.reasoning_text.delta", "response.reasoning_summary_text.delta"]]],
          "any_non_empty_str": ["/delta"]
        },
        {
          "when": [["/type", ["response.output_item.added"]], ["/item/type", ["reasoning"]]],
          "always": true
        }
      ],
      "tool_calling_rules": [
        {
          "each_at": ["/choices"],
          "any_non_empty_array": ["/delta/tool_calls"],
          "any_non_null": ["/delta/function_call"]
        },
        {
          "when": [["/type", ["response.function_call_arguments.delta", "response.custom_tool_call_input.delta"]]],
          "any_non_empty_str": ["/delta"]
        },
        {
          "when": [["/type", ["response.output_item.added"]], ["/item/type", ["function_call", "custom_tool_call", "web_search_call"]]],
          "always": true
        }
      ],
      "answering_rules": [
        {
          "each_at": ["/choices"],
          "any_non_empty_str": ["/delta/content"]
        },
        {
          "when": [["/type", ["response.output_text.delta", "response.refusal.delta"]]],
          "any_non_empty_str": ["/delta"]
        }
      ]
    },
    "reasoning_observed_rules": [
      {
        "each_at": ["/choices"],
        "any_non_empty_str": ["/delta/reasoning_content", "/delta/reasoning", "/delta/reasoning_text", "/message/reasoning_content", "/message/reasoning", "/message/reasoning_text"]
      },
      {
        "when": [["/type", ["response.reasoning_text.delta", "response.reasoning_summary_text.delta"]]],
        "any_non_empty_str": ["/delta"]
      },
      {
        "each_at": ["/output"],
        "item_when": [["/type", ["reasoning"]]],
        "always": true
      },
      {
        "each_at": ["/response/output"],
        "item_when": [["/type", ["reasoning"]]],
        "always": true
      }
    ],
    "model_paths": ["/model", "/response/model"],
    "finish_reason_rules": [
      { "each_at": ["/choices"], "paths": ["/finish_reason"] },
      {
        "when": [["/type", ["response.completed", "response.incomplete", "response.failed"]]],
        "paths": ["/response/incomplete_details/reason", "/response/status"]
      },
      {
        "when": [["/object", ["response"]]],
        "paths": ["/incomplete_details/reason", "/status"],
        "only_if_unset": true
      }
    ],
    "error_message_rules": [
      { "require_pointer": "/error", "paths": ["/error/message", "/error"] },
      { "require_pointer": "/response/error", "paths": ["/response/error/message", "/response/error"] }
    ],
    "usage": {
      "roots": ["/usage", "/response/usage"],
      "merge": "max",
      "input_tokens": ["/prompt_tokens", "/input_tokens"],
      "output_tokens": ["/completion_tokens", "/output_tokens"],
      "reasoning_tokens": ["/completion_tokens_details/reasoning_tokens", "/output_tokens_details/reasoning_tokens", "/reasoning_tokens"],
      "cache_read_tokens": [
        "/prompt_tokens_details/cached_tokens",
        "/prompt_tokens_details/cache_read_tokens",
        "/prompt_tokens_details/cache_read_input_tokens",
        "/input_tokens_details/cached_tokens",
        "/input_tokens_details/cache_read_tokens",
        "/input_tokens_details/cache_read_input_tokens",
        "/prompt_cache_hit_tokens",
        "/cache_read_input_tokens",
        "/cache_read_tokens",
        "/cached_tokens",
        "/num_cached_tokens"
      ],
      "cache_write_tokens": [
        "/prompt_tokens_details/cache_write_tokens",
        "/prompt_tokens_details/cache_creation_tokens",
        "/prompt_tokens_details/cache_creation_input_tokens",
        "/input_tokens_details/cache_write_tokens",
        "/input_tokens_details/cache_creation_tokens",
        "/input_tokens_details/cache_creation_input_tokens",
        "/cache_creation_input_tokens",
        "/cache_write_input_tokens",
        "/cache_write_tokens",
        "/cache_creation_tokens",
        { "sum": ["/cache_creation/ephemeral_5m_input_tokens", "/cache_creation/ephemeral_1h_input_tokens"] }
      ],
      "cache_write_1h_tokens": [
        "/cache_creation/ephemeral_1h_input_tokens",
        "/prompt_tokens_details/cache_write_1h_tokens",
        "/input_tokens_details/cache_write_1h_tokens",
        "/cache_write_1h_tokens"
      ],
      "total_tokens": ["/total_tokens"],
      "input_normalization": "add_cache_if_lt_cache_sum",
      "total_tokens_fallback": false
    },
    "tool_call_rules": [
      {
        "each_at": ["/choices", "/delta/tool_calls"],
        "type_pointer": "/type",
        "kind_map": { "custom": "custom" },
        "default_kind": "function",
        "name_paths": ["/function/name", "/custom/name"],
        "dedup_group": "oai_chat_delta",
        "dedup_paths": ["/index", "/id"],
        "include_outer_pos": true,
        "dedup_fallback_pos": true
      },
      {
        "each_at": ["/choices", "/message/tool_calls"],
        "type_pointer": "/type",
        "kind_map": { "custom": "custom" },
        "default_kind": "function",
        "name_paths": ["/function/name", "/custom/name"],
        "dedup_group": "oai_chat_msg",
        "dedup_paths": ["/id"],
        "include_outer_pos": true,
        "dedup_fallback_pos": true
      },
      {
        "each_at": ["/choices"],
        "object_paths": ["/delta/function_call", "/message/function_call"],
        "default_kind": "function",
        "name_paths": ["/name"],
        "dedup_group": "oai_chat_fn",
        "dedup_paths": [],
        "include_outer_pos": true,
        "dedup_fallback_pos": false
      },
      {
        "when": [["/type", ["response.output_item.added", "response.output_item.done"]]],
        "object_paths": ["/item"],
        "type_pointer": "/type",
        "allowed_types": ["function_call", "custom_tool_call"],
        "kind_map": { "custom_tool_call": "custom" },
        "default_kind": "function",
        "name_paths": ["/name"],
        "dedup_group": "oai_resp",
        "dedup_paths": ["/id"],
        "root_dedup_paths": ["/output_index"],
        "dedup_fallback_pos": true
      },
      {
        "each_at": ["/output"],
        "type_pointer": "/type",
        "allowed_types": ["function_call", "custom_tool_call"],
        "kind_map": { "custom_tool_call": "custom" },
        "default_kind": "function",
        "name_paths": ["/name"],
        "dedup_group": "oai_resp",
        "dedup_paths": ["/id"],
        "dedup_fallback_pos": true
      },
      {
        "each_at": ["/response/output"],
        "type_pointer": "/type",
        "allowed_types": ["function_call", "custom_tool_call"],
        "kind_map": { "custom_tool_call": "custom" },
        "default_kind": "function",
        "name_paths": ["/name"],
        "dedup_group": "oai_resp",
        "dedup_paths": ["/id"],
        "dedup_fallback_pos": true
      }
    ],
    "web_search_rules": [
      {
        "kind": "distinct_items",
        "when": [["/type", ["response.output_item.done"]]],
        "object_path": "/item",
        "item_when": [["/type", ["web_search_call"]]],
        "id_path": "/id",
        "fallback_prefix": "ws"
      },
      {
        "kind": "distinct_items",
        "each_at": ["/output"],
        "item_when": [["/type", ["web_search_call"]]],
        "id_path": "/id",
        "fallback_prefix": "ws_out"
      },
      {
        "kind": "distinct_items",
        "each_at": ["/response/output"],
        "item_when": [["/type", ["web_search_call"]]],
        "id_path": "/id",
        "fallback_prefix": "ws_out"
      }
    ]
  },
  "openai_responses": {
    "force_json": false,
    "json_chunk_ttft_markers": [],
    "tools_offered": {
      "array_path": "/tools",
      "nested_array_paths": [],
      "count_non_empty_object_fallback": false
    },
    "ttft_rules": [
      {
        "when": [["/type", ["response.output_text.delta", "response.reasoning_text.delta", "response.reasoning_summary_text.delta", "response.function_call_arguments.delta", "response.custom_tool_call_input.delta", "response.refusal.delta"]]],
        "any_non_empty_str": ["/delta"]
      },
      {
        "when": [["/type", ["response.content_part.added"]]],
        "always": true
      }
    ],
    "phase_rules": {
      "thinking_rules": [
        {
          "when": [["/type", ["response.reasoning_text.delta", "response.reasoning_summary_text.delta"]]],
          "any_non_empty_str": ["/delta"]
        },
        {
          "when": [["/type", ["response.output_item.added"]], ["/item/type", ["reasoning"]]],
          "always": true
        }
      ],
      "tool_calling_rules": [
        {
          "when": [["/type", ["response.function_call_arguments.delta", "response.custom_tool_call_input.delta"]]],
          "any_non_empty_str": ["/delta"]
        },
        {
          "when": [["/type", ["response.output_item.added"]], ["/item/type", ["function_call", "custom_tool_call", "web_search_call"]]],
          "always": true
        }
      ],
      "answering_rules": [
        {
          "when": [["/type", ["response.output_text.delta", "response.refusal.delta"]]],
          "any_non_empty_str": ["/delta"]
        }
      ]
    },
    "reasoning_observed_rules": [
      {
        "when": [["/type", ["response.reasoning_text.delta", "response.reasoning_summary_text.delta"]]],
        "any_non_empty_str": ["/delta"]
      },
      {
        "each_at": ["/output"],
        "item_when": [["/type", ["reasoning"]]],
        "always": true
      },
      {
        "each_at": ["/response/output"],
        "item_when": [["/type", ["reasoning"]]],
        "always": true
      }
    ],
    "model_paths": ["/response/model", "/model"],
    "finish_reason_rules": [
      {
        "when": [["/type", ["response.completed", "response.incomplete", "response.failed"]]],
        "paths": ["/response/incomplete_details/reason", "/response/status"]
      },
      {
        "when": [["/object", ["response"]]],
        "paths": ["/incomplete_details/reason", "/status"],
        "only_if_unset": true
      }
    ],
    "error_message_rules": [
      { "require_pointer": "/response/error", "paths": ["/response/error/message", "/response/error"] },
      { "require_pointer": "/error", "paths": ["/error/message", "/error"] }
    ],
    "usage": {
      "roots": ["/response/usage", "/usage"],
      "merge": "max",
      "input_tokens": ["/input_tokens", "/prompt_tokens"],
      "output_tokens": ["/output_tokens", "/completion_tokens"],
      "reasoning_tokens": ["/output_tokens_details/reasoning_tokens", "/completion_tokens_details/reasoning_tokens", "/reasoning_tokens"],
      "cache_read_tokens": [
        "/input_tokens_details/cached_tokens",
        "/input_tokens_details/cache_read_tokens",
        "/input_tokens_details/cache_read_input_tokens",
        "/prompt_tokens_details/cached_tokens",
        "/prompt_tokens_details/cache_read_tokens",
        "/prompt_tokens_details/cache_read_input_tokens",
        "/prompt_cache_hit_tokens",
        "/cache_read_input_tokens",
        "/cache_read_tokens",
        "/cached_tokens",
        "/num_cached_tokens"
      ],
      "cache_write_tokens": [
        "/input_tokens_details/cache_write_tokens",
        "/input_tokens_details/cache_creation_tokens",
        "/input_tokens_details/cache_creation_input_tokens",
        "/prompt_tokens_details/cache_write_tokens",
        "/prompt_tokens_details/cache_creation_tokens",
        "/prompt_tokens_details/cache_creation_input_tokens",
        "/cache_creation_input_tokens",
        "/cache_write_input_tokens",
        "/cache_write_tokens",
        "/cache_creation_tokens",
        { "sum": ["/cache_creation/ephemeral_5m_input_tokens", "/cache_creation/ephemeral_1h_input_tokens"] }
      ],
      "cache_write_1h_tokens": [
        "/cache_creation/ephemeral_1h_input_tokens",
        "/input_tokens_details/cache_write_1h_tokens",
        "/prompt_tokens_details/cache_write_1h_tokens",
        "/cache_write_1h_tokens"
      ],
      "total_tokens": ["/total_tokens"],
      "input_normalization": "add_cache_if_lt_cache_sum",
      "total_tokens_fallback": false
    },
    "tool_call_rules": [
      {
        "when": [["/type", ["response.output_item.added", "response.output_item.done"]]],
        "object_paths": ["/item"],
        "type_pointer": "/type",
        "allowed_types": ["function_call", "custom_tool_call"],
        "kind_map": { "custom_tool_call": "custom" },
        "default_kind": "function",
        "name_paths": ["/name"],
        "dedup_group": "oai_resp",
        "dedup_paths": ["/id"],
        "root_dedup_paths": ["/output_index"],
        "dedup_fallback_pos": true
      },
      {
        "each_at": ["/output"],
        "type_pointer": "/type",
        "allowed_types": ["function_call", "custom_tool_call"],
        "kind_map": { "custom_tool_call": "custom" },
        "default_kind": "function",
        "name_paths": ["/name"],
        "dedup_group": "oai_resp",
        "dedup_paths": ["/id"],
        "dedup_fallback_pos": true
      },
      {
        "each_at": ["/response/output"],
        "type_pointer": "/type",
        "allowed_types": ["function_call", "custom_tool_call"],
        "kind_map": { "custom_tool_call": "custom" },
        "default_kind": "function",
        "name_paths": ["/name"],
        "dedup_group": "oai_resp",
        "dedup_paths": ["/id"],
        "dedup_fallback_pos": true
      }
    ],
    "web_search_rules": [
      {
        "kind": "distinct_items",
        "when": [["/type", ["response.output_item.done"]]],
        "object_path": "/item",
        "item_when": [["/type", ["web_search_call"]]],
        "id_path": "/id",
        "fallback_prefix": "ws"
      },
      {
        "kind": "distinct_items",
        "each_at": ["/output"],
        "item_when": [["/type", ["web_search_call"]]],
        "id_path": "/id",
        "fallback_prefix": "ws_out"
      },
      {
        "kind": "distinct_items",
        "each_at": ["/response/output"],
        "item_when": [["/type", ["web_search_call"]]],
        "id_path": "/id",
        "fallback_prefix": "ws_out"
      }
    ]
  },
  "anthropic": {
    "force_json": false,
    "json_chunk_ttft_markers": [],
    "tools_offered": {
      "array_path": "/tools",
      "nested_array_paths": [],
      "count_non_empty_object_fallback": false
    },
    "ttft_rules": [
      {
        "when": [["/type", ["content_block_delta"]]],
        "any_non_empty_str": ["/delta/text", "/delta/thinking", "/delta/partial_json"]
      },
      {
        "when": [["/type", ["content_block_start"]], ["/content_block/type", ["tool_use", "server_tool_use"]]],
        "always": true
      }
    ],
    "phase_rules": {
      "thinking_rules": [
        {
          "when": [["/type", ["content_block_delta"]]],
          "any_non_empty_str": ["/delta/thinking"]
        },
        {
          "when": [["/type", ["content_block_start"]], ["/content_block/type", ["thinking", "redacted_thinking"]]],
          "always": true
        }
      ],
      "tool_calling_rules": [
        {
          "when": [["/type", ["content_block_start"]], ["/content_block/type", ["tool_use", "server_tool_use"]]],
          "always": true
        },
        {
          "when": [["/type", ["content_block_delta"]]],
          "any_non_empty_str": ["/delta/partial_json"]
        }
      ],
      "answering_rules": [
        {
          "when": [["/type", ["content_block_delta"]]],
          "any_non_empty_str": ["/delta/text"]
        },
        {
          "when": [["/type", ["content_block_start"]], ["/content_block/type", ["text"]]],
          "always": true
        }
      ]
    },
    "reasoning_observed_rules": [
      {
        "when": [["/type", ["content_block_delta"]]],
        "any_non_empty_str": ["/delta/thinking"]
      },
      {
        "when": [["/type", ["content_block_start"]], ["/content_block/type", ["thinking", "redacted_thinking"]]],
        "always": true
      },
      {
        "each_at": ["/content"],
        "item_when": [["/type", ["thinking", "redacted_thinking"]]],
        "always": true
      }
    ],
    "model_paths": ["/message/model", "/model"],
    "finish_reason_rules": [
      { "paths": ["/delta/stop_reason", "/message/stop_reason", "/stop_reason"] }
    ],
    "error_message_rules": [
      { "require_pointer": "/error", "paths": ["/error/message", "/error"] }
    ],
    "usage": {
      "roots": ["/message/usage", "/usage"],
      "merge": "max",
      "input_tokens": ["/input_tokens"],
      "output_tokens": ["/output_tokens"],
      "reasoning_tokens": ["/output_tokens_details/thinking_tokens", "/output_tokens_details/reasoning_tokens"],
      "cache_read_tokens": ["/cache_read_input_tokens", "/prompt_tokens_details/cached_tokens", "/cache_read_tokens"],
      "cache_write_tokens": [
        "/cache_creation_input_tokens",
        "/cache_write_input_tokens",
        "/cache_write_tokens",
        { "sum": ["/cache_creation/ephemeral_5m_input_tokens", "/cache_creation/ephemeral_1h_input_tokens"] }
      ],
      "cache_write_1h_tokens": [
        "/cache_creation/ephemeral_1h_input_tokens",
        "/cache_write_1h_tokens"
      ],
      "total_tokens": [],
      "input_normalization": "add_cache",
      "total_tokens_fallback": false
    },
    "tool_call_rules": [
      {
        "when": [["/type", ["content_block_start"]]],
        "object_paths": ["/content_block"],
        "type_pointer": "/type",
        "allowed_types": ["tool_use", "server_tool_use"],
        "kind_map": { "server_tool_use": "server" },
        "default_kind": "function",
        "name_paths": ["/name"],
        "dedup_group": "anth",
        "dedup_paths": ["/id"],
        "root_dedup_paths": ["/index"],
        "dedup_fallback_pos": true
      },
      {
        "each_at": ["/content"],
        "type_pointer": "/type",
        "allowed_types": ["tool_use", "server_tool_use"],
        "kind_map": { "server_tool_use": "server" },
        "default_kind": "function",
        "name_paths": ["/name"],
        "dedup_group": "anth",
        "dedup_paths": ["/id"],
        "dedup_fallback_pos": true
      }
    ],
    "web_search_rules": [
      { "kind": "usage_u64", "usage_pointer": "/server_tool_use/web_search_requests" },
      {
        "kind": "distinct_items",
        "when": [["/type", ["content_block_start"]]],
        "object_path": "/content_block",
        "item_when": [["/type", ["server_tool_use"]], ["/name", ["web_search", "deepseek_web_search"]]],
        "id_path": "/id",
        "fallback_prefix": "anth_ws"
      },
      {
        "kind": "distinct_items",
        "each_at": ["/content"],
        "item_when": [["/type", ["server_tool_use"]], ["/name", ["web_search", "deepseek_web_search"]]],
        "id_path": "/id",
        "fallback_prefix": "anth_ws_body"
      }
    ]
  },
  "gemini": {
    "force_json": false,
    "json_chunk_ttft_markers": ["\"text\"", "\"functionCall\"", "\"function_call\"", "\"inlineData\"", "\"inline_data\""],
    "tools_offered": {
      "array_path": "/tools",
      "nested_array_paths": ["/functionDeclarations", "/function_declarations"],
      "count_non_empty_object_fallback": true
    },
    "ttft_rules": [
      {
        "each_at": ["/candidates", "/content/parts"],
        "any_non_empty_str": ["/text"],
        "any_non_null": ["/functionCall", "/function_call", "/inlineData", "/inline_data"]
      },
      {
        "each_at": ["/response/candidates", "/content/parts"],
        "any_non_empty_str": ["/text"],
        "any_non_null": ["/functionCall", "/function_call", "/inlineData", "/inline_data"]
      }
    ],
    "phase_rules": {
      "thinking_rules": [
        {
          "each_at": ["/candidates", "/content/parts"],
          "any_bool_true": ["/thought"]
        },
        {
          "each_at": ["/response/candidates", "/content/parts"],
          "any_bool_true": ["/thought"]
        }
      ],
      "tool_calling_rules": [
        {
          "each_at": ["/candidates", "/content/parts"],
          "any_non_null": ["/functionCall", "/function_call"]
        },
        {
          "each_at": ["/response/candidates", "/content/parts"],
          "any_non_null": ["/functionCall", "/function_call"]
        }
      ],
      "answering_rules": [
        {
          "each_at": ["/candidates", "/content/parts"],
          "any_bool_not_true": ["/thought"],
          "any_non_empty_str": ["/text"]
        },
        {
          "each_at": ["/response/candidates", "/content/parts"],
          "any_bool_not_true": ["/thought"],
          "any_non_empty_str": ["/text"]
        }
      ]
    },
    "reasoning_observed_rules": [
      {
        "each_at": ["/candidates", "/content/parts"],
        "any_bool_true": ["/thought"]
      },
      {
        "each_at": ["/response/candidates", "/content/parts"],
        "any_bool_true": ["/thought"]
      }
    ],
    "model_paths": ["/modelVersion", "/model_version", "/response/modelVersion", "/response/model_version"],
    "finish_reason_rules": [
      { "each_at": ["/candidates"], "paths": ["/finishReason", "/finish_reason"] },
      { "each_at": ["/response/candidates"], "paths": ["/finishReason", "/finish_reason"] }
    ],
    "error_message_rules": [
      { "require_pointer": "/error", "paths": ["/error/message", "/error"] },
      { "require_pointer": "/response/error", "paths": ["/response/error/message", "/response/error"] }
    ],
    "usage": {
      "roots": ["/usageMetadata", "/usage_metadata", "/response/usageMetadata", "/response/usage_metadata"],
      "merge": "max",
      "input_tokens": ["/promptTokenCount", "/prompt_token_count"],
      "output_tokens": [
        { "sum": ["/candidatesTokenCount", "/thoughtsTokenCount"] },
        { "sum": ["/candidates_token_count", "/thoughts_token_count"] }
      ],
      "reasoning_tokens": ["/thoughtsTokenCount", "/thoughts_token_count"],
      "cache_read_tokens": ["/cachedContentTokenCount", "/cached_content_token_count"],
      "cache_write_tokens": [],
      "cache_write_1h_tokens": [],
      "total_tokens": ["/totalTokenCount", "/total_token_count"],
      "input_normalization": "direct",
      "total_tokens_fallback": false
    },
    "tool_call_rules": [
      {
        "each_at": ["/candidates", "/content/parts"],
        "object_paths": ["/functionCall", "/function_call"],
        "default_kind": "function",
        "name_paths": ["/name"],
        "dedup_group": "gemini",
        "dedup_paths": ["/id"],
        "dedup_fallback_pos": false
      },
      {
        "each_at": ["/response/candidates", "/content/parts"],
        "object_paths": ["/functionCall", "/function_call"],
        "default_kind": "function",
        "name_paths": ["/name"],
        "dedup_group": "gemini",
        "dedup_paths": ["/id"],
        "dedup_fallback_pos": false
      }
    ],
    "web_search_rules": [
      {
        "kind": "grounding_once",
        "each_at": ["/candidates"],
        "object_paths": ["/groundingMetadata", "/grounding_metadata"],
        "query_array_paths": ["/webSearchQueries", "/web_search_queries"],
        "chunk_array_paths": ["/groundingChunks", "/grounding_chunks"]
      },
      {
        "kind": "grounding_once",
        "each_at": ["/response/candidates"],
        "object_paths": ["/groundingMetadata", "/grounding_metadata"],
        "query_array_paths": ["/webSearchQueries", "/web_search_queries"],
        "chunk_array_paths": ["/groundingChunks", "/grounding_chunks"]
      }
    ]
  },
  "rerank": {
    "force_json": true,
    "json_chunk_ttft_markers": [],
    "tools_offered": null,
    "ttft_rules": [],
    "phase_rules": {
      "thinking_rules": [],
      "tool_calling_rules": [],
      "answering_rules": []
    },
    "reasoning_observed_rules": [],
    "model_paths": ["/model"],
    "finish_reason_rules": [],
    "error_message_rules": [
      { "require_pointer": "/error", "paths": ["/error/message", "/error"] },
      { "require_pointer": "/message", "paths": ["/message"] }
    ],
    "usage": {
      "roots": ["/usage", "/response/usage", "/meta/tokens", "/meta/billed_units"],
      "merge": "max",
      "input_tokens": ["/prompt_tokens", "/input_tokens", "/search_units"],
      "output_tokens": ["/completion_tokens", "/output_tokens"],
      "reasoning_tokens": [],
      "cache_read_tokens": [],
      "cache_write_tokens": [],
      "cache_write_1h_tokens": [],
      "total_tokens": ["/total_tokens"],
      "input_normalization": "direct",
      "total_tokens_fallback": true
    },
    "tool_call_rules": [],
    "web_search_rules": []
  }
}"#;

/// 解析并返回供 `capabilities()` 发布的声明式 `telemetry_specs` 映射表。
#[inline(never)]
pub fn telemetry_specs_json() -> Value {
    serde_json::from_str(TELEMETRY_SPECS_JSON).unwrap_or(Value::Null)
}
