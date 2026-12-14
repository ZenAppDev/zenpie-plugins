//! 四大入站协议（Anthropic / OpenAI Chat / OpenAI Responses / Gemini）上下文遍历器。

use serde_json::Value;

use super::helpers::{
    content_has_user_utterance, parse_maybe_json_str, summarize_tool_result_content, user_says,
};
use super::{BreakdownBuilder, IMAGE_TOKENS, raw_json_tokens, tokens_of};

impl BreakdownBuilder {
    pub(super) fn parse_anthropic(&mut self, req: &Value) {
        match req.get("system") {
            Some(Value::String(s)) => self.add_system_text(s, "prompt"),
            Some(Value::Array(blocks)) => {
                for b in blocks {
                    if let Some(s) = b.as_str() {
                        self.add_system_text(s, "prompt");
                    } else if let Some(t) = b.get("text").and_then(Value::as_str) {
                        self.add_system_text(t, "prompt");
                    }
                }
            }
            _ => {}
        }
        if let Some(tools) = req.get("tools").and_then(Value::as_array) {
            for t in tools {
                let name = t
                    .get("name")
                    .or_else(|| t.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                self.add_tool_def(name, t);
            }
        }
        if let Some(messages) = req.get("messages").and_then(Value::as_array) {
            for msg in messages {
                let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
                match role {
                    "system" | "developer" => self.walk_system_content(msg.get("content")),
                    "user" => {
                        let has_tool_result = msg
                            .get("content")
                            .and_then(Value::as_array)
                            .is_some_and(|arr| {
                                arr.iter().any(|b| {
                                    b.get("type").and_then(Value::as_str) == Some("tool_result")
                                })
                            });
                        if !has_tool_result && content_has_user_utterance(msg.get("content")) {
                            self.new_turn();
                        }
                        self.walk_anthropic_content(role, msg.get("content"));
                    }
                    _ => self.walk_anthropic_content(role, msg.get("content")),
                }
            }
        }
    }

    fn walk_anthropic_content(&mut self, role: &str, content: Option<&Value>) {
        match content {
            Some(Value::String(s)) => {
                if role == "user" {
                    self.add_user_text(s);
                } else {
                    let pc = self.text_piece(role, "", s);
                    self.add_chat(tokens_of(s), pc);
                }
            }
            Some(Value::Array(blocks)) => {
                for b in blocks {
                    let ty = b.get("type").and_then(Value::as_str).unwrap_or("text");
                    match ty {
                        "text" => {
                            if let Some(t) = b.get("text").and_then(Value::as_str) {
                                if role == "user" {
                                    self.add_user_text(t);
                                } else {
                                    let pc = self.text_piece(role, "", t);
                                    self.add_chat(tokens_of(t), pc);
                                }
                            }
                        }
                        "thinking" => {
                            if let Some(t) = b.get("thinking").and_then(Value::as_str) {
                                let pc = self.text_piece("thinking", "", t);
                                self.add_chat(tokens_of(t), pc);
                            }
                        }
                        "redacted_thinking" => {
                            let bytes = b.get("data").and_then(Value::as_str).map_or(0, str::len);
                            let pc = self.sealed_piece(bytes as u64);
                            self.add_chat((bytes as u64).div_ceil(4).max(1), pc);
                        }
                        "tool_use" | "server_tool_use" => {
                            let id = b.get("id").and_then(Value::as_str).unwrap_or("");
                            let name = b.get("name").and_then(Value::as_str).unwrap_or("tool");
                            let input = b.get("input");
                            self.record_tool_call(id, name, input);
                            let toks = tokens_of(name) + input.map_or(0, raw_json_tokens);
                            let pc = input.and_then(|v| self.json_piece("call", name, v));
                            self.add_chat(toks, pc);
                        }
                        "tool_result" => {
                            let id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
                            let (toks, text, images) =
                                summarize_tool_result_content(b.get("content"));
                            if toks > 0 {
                                self.add_tool_result(id, "", toks, &text);
                            }
                            for _ in 0..images {
                                self.add("files", "image", "image", IMAGE_TOKENS, None);
                            }
                        }
                        "image" => self.add("files", "image", "image", IMAGE_TOKENS, None),
                        "document" => {
                            let toks = raw_json_tokens(b).clamp(1, IMAGE_TOKENS * 4);
                            self.add("files", "document", "document", toks, None);
                        }
                        _ => {
                            let toks = raw_json_tokens(b);
                            let pc = self.json_piece(role, "", b);
                            self.add_chat(toks, pc);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn parse_openai_chat(&mut self, req: &Value) {
        if let Some(tools) = req.get("tools").and_then(Value::as_array) {
            for t in tools {
                let name = t
                    .pointer("/function/name")
                    .or_else(|| t.pointer("/custom/name"))
                    .or_else(|| t.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                self.add_tool_def(name, t);
            }
        }
        if let Some(messages) = req.get("messages").and_then(Value::as_array) {
            for msg in messages {
                let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
                match role {
                    "system" | "developer" => self.walk_system_content(msg.get("content")),
                    "user" => {
                        if content_has_user_utterance(msg.get("content")) {
                            self.new_turn();
                        }
                        self.walk_openai_content("user", msg.get("content"));
                    }
                    "tool" | "function" => {
                        let id = msg
                            .get("tool_call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let fname = msg.get("name").and_then(Value::as_str).unwrap_or("");
                        let (toks, text, images) =
                            summarize_tool_result_content(msg.get("content"));
                        if toks > 0 {
                            self.add_tool_result(id, fname, toks, &text);
                        }
                        for _ in 0..images {
                            self.add("files", "image", "image", IMAGE_TOKENS, None);
                        }
                    }
                    _ => {
                        if let Some(r) = msg
                            .get("reasoning_content")
                            .or_else(|| msg.get("reasoning"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            let pc = self.text_piece("thinking", "", r);
                            self.add_chat(tokens_of(r), pc);
                        }
                        self.walk_openai_content(role, msg.get("content"));
                        if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
                            for tc in tcs {
                                let id = tc.get("id").and_then(Value::as_str).unwrap_or("");
                                let name = tc
                                    .pointer("/function/name")
                                    .or_else(|| tc.pointer("/custom/name"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool");
                                let raw_args = tc
                                    .pointer("/function/arguments")
                                    .or_else(|| tc.pointer("/custom/input"));
                                let parsed_args = raw_args.and_then(parse_maybe_json_str);
                                self.record_tool_call(id, name, parsed_args.as_ref().or(raw_args));
                                let toks = tokens_of(name)
                                    + raw_args.map_or(0, |a| {
                                        a.as_str().map_or_else(|| raw_json_tokens(a), tokens_of)
                                    });
                                let pc = raw_args.and_then(|a| {
                                    a.as_str()
                                        .and_then(|s| self.text_piece("call", name, s))
                                        .or_else(|| self.json_piece("call", name, a))
                                });
                                self.add_chat(toks, pc);
                            }
                        }
                    }
                }
            }
        }
    }

    pub(super) fn parse_openai_responses(&mut self, req: &Value) {
        if req
            .get("previous_response_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            self.held = true;
        }
        if let Some(instr) = req.get("instructions").and_then(Value::as_str) {
            self.add_system_text(instr, "prompt");
        }
        if let Some(tools) = req.get("tools").and_then(Value::as_array) {
            for t in tools {
                let name = t
                    .get("name")
                    .or_else(|| t.pointer("/function/name"))
                    .or_else(|| t.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                self.add_tool_def(name, t);
            }
        }
        if req.get("messages").is_some() && req.get("input").is_none() {
            self.parse_openai_chat(req);
            return;
        }
        match req.get("input") {
            Some(Value::String(s)) => {
                if !s.trim().is_empty() {
                    self.new_turn();
                    self.add_user_text(s);
                }
            }
            Some(Value::Array(items)) => {
                for item in items {
                    let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                    match ty {
                        "function_call" | "custom_tool_call" => {
                            let id = item
                                .get("call_id")
                                .or_else(|| item.get("id"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let name = item.get("name").and_then(Value::as_str).unwrap_or("tool");
                            let raw_args = item.get("arguments").or_else(|| item.get("input"));
                            let parsed_args = raw_args.and_then(parse_maybe_json_str);
                            self.record_tool_call(id, name, parsed_args.as_ref().or(raw_args));
                            let toks = tokens_of(name)
                                + raw_args.map_or(0, |a| {
                                    a.as_str().map_or_else(|| raw_json_tokens(a), tokens_of)
                                });
                            let pc = raw_args.and_then(|a| {
                                a.as_str()
                                    .and_then(|s| self.text_piece("call", name, s))
                                    .or_else(|| self.json_piece("call", name, a))
                            });
                            self.add_chat(toks, pc);
                        }
                        "function_call_output" | "custom_tool_call_output" => {
                            let id = item.get("call_id").and_then(Value::as_str).unwrap_or("");
                            let (toks, text, images) =
                                summarize_tool_result_content(item.get("output"));
                            if toks > 0 {
                                self.add_tool_result(id, "", toks, &text);
                            }
                            for _ in 0..images {
                                self.add("files", "image", "image", IMAGE_TOKENS, None);
                            }
                        }
                        "reasoning" => {
                            if let Some(enc) = item
                                .get("encrypted_content")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                let pc = self.sealed_piece(enc.len() as u64);
                                self.add_chat((enc.len() as u64).div_ceil(4), pc);
                            }
                            if let Some(summary) = item.get("summary").and_then(Value::as_array) {
                                for s in summary {
                                    if let Some(t) = s.get("text").and_then(Value::as_str) {
                                        let pc = self.text_piece("thinking", "", t);
                                        self.add_chat(tokens_of(t), pc);
                                    }
                                }
                            }
                        }
                        _ => {
                            let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                            match role {
                                "system" | "developer" => {
                                    self.walk_system_content(item.get("content"));
                                }
                                "user" => {
                                    if content_has_user_utterance(item.get("content")) {
                                        self.new_turn();
                                    }
                                    self.walk_openai_content("user", item.get("content"));
                                }
                                _ => self.walk_openai_content(role, item.get("content")),
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn parse_gemini(&mut self, req: &Value) {
        if let Some(parts) = req
            .pointer("/systemInstruction/parts")
            .or_else(|| req.pointer("/system_instruction/parts"))
            .and_then(Value::as_array)
        {
            for p in parts {
                if let Some(t) = p.get("text").and_then(Value::as_str) {
                    self.add_system_text(t, "prompt");
                }
            }
        }
        if let Some(tools) = req.get("tools").and_then(Value::as_array) {
            for entry in tools {
                if let Some(decls) = entry
                    .get("functionDeclarations")
                    .or_else(|| entry.get("function_declarations"))
                    .and_then(Value::as_array)
                {
                    for d in decls {
                        let name = d.get("name").and_then(Value::as_str).unwrap_or("tool");
                        self.add_tool_def(name, d);
                    }
                } else if let Some(obj) = entry.as_object() {
                    for (k, v) in obj {
                        self.add_tool_def(k, v);
                    }
                }
            }
        }
        if let Some(contents) = req.get("contents").and_then(Value::as_array) {
            for item in contents {
                let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                let Some(parts) = item.get("parts").and_then(Value::as_array) else {
                    continue;
                };
                let is_user = role == "user";
                let has_fn_resp = parts.iter().any(|p| {
                    p.get("functionResponse")
                        .or_else(|| p.get("function_response"))
                        .is_some()
                });
                if is_user
                    && !has_fn_resp
                    && parts
                        .iter()
                        .any(|p| p.get("text").and_then(Value::as_str).is_some_and(user_says))
                {
                    self.new_turn();
                }
                for part in parts {
                    if let Some(t) = part.get("text").and_then(Value::as_str) {
                        let is_thought = part.get("thought").and_then(Value::as_bool) == Some(true);
                        if is_thought {
                            let pc = self.text_piece("thinking", "", t);
                            self.add_chat(tokens_of(t), pc);
                        } else if is_user {
                            self.add_user_text(t);
                        } else {
                            let pc = self.text_piece("assistant", "", t);
                            self.add_chat(tokens_of(t), pc);
                        }
                    } else if let Some(fc) = part
                        .get("functionCall")
                        .or_else(|| part.get("function_call"))
                    {
                        let name = fc.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let id = fc.get("id").and_then(Value::as_str).unwrap_or(name);
                        let args = fc.get("args");
                        self.record_tool_call(id, name, args);
                        let toks = tokens_of(name) + args.map_or(0, raw_json_tokens);
                        let pc = args.and_then(|a| self.json_piece("call", name, a));
                        self.add_chat(toks, pc);
                    } else if let Some(fr) = part
                        .get("functionResponse")
                        .or_else(|| part.get("function_response"))
                    {
                        let name = fr.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let id = fr.get("id").and_then(Value::as_str).unwrap_or(name);
                        let resp_val = fr.get("response").unwrap_or(fr);
                        let toks = raw_json_tokens(resp_val);
                        let text = serde_json::to_string_pretty(resp_val).unwrap_or_default();
                        self.add_tool_result(id, name, toks, &text);
                    } else if part
                        .get("inlineData")
                        .or_else(|| part.get("inline_data"))
                        .is_some()
                        || part
                            .get("fileData")
                            .or_else(|| part.get("file_data"))
                            .is_some()
                    {
                        self.add("files", "image", "image", IMAGE_TOKENS, None);
                    }
                }
            }
        }
    }

    fn walk_system_content(&mut self, content: Option<&Value>) {
        match content {
            Some(Value::String(s)) => self.add_system_text(s, "prompt"),
            Some(Value::Array(parts)) => {
                for p in parts {
                    if let Some(t) = p.get("text").and_then(Value::as_str) {
                        self.add_system_text(t, "prompt");
                    }
                }
            }
            _ => {}
        }
    }

    fn walk_openai_content(&mut self, role: &str, content: Option<&Value>) {
        match content {
            Some(Value::String(s)) => {
                if role == "user" {
                    self.add_user_text(s);
                } else {
                    let pc = self.text_piece(role, "", s);
                    self.add_chat(tokens_of(s), pc);
                }
            }
            Some(Value::Array(parts)) => {
                for p in parts {
                    let ty = p.get("type").and_then(Value::as_str).unwrap_or("text");
                    match ty {
                        "text" | "input_text" | "output_text" => {
                            if let Some(t) = p.get("text").and_then(Value::as_str) {
                                if role == "user" {
                                    self.add_user_text(t);
                                } else {
                                    let pc = self.text_piece(role, "", t);
                                    self.add_chat(tokens_of(t), pc);
                                }
                            }
                        }
                        "image_url" | "input_image" | "image" => {
                            self.add("files", "image", "image", IMAGE_TOKENS, None);
                        }
                        "file" | "input_file" | "document" => {
                            let toks = raw_json_tokens(p).clamp(1, IMAGE_TOKENS * 4);
                            self.add("files", "document", "document", toks, None);
                        }
                        _ => {
                            let toks = raw_json_tokens(p);
                            let pc = self.json_piece(role, "", p);
                            self.add_chat(toks, pc);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
