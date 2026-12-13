//! 命令行（`claude mcp add`、`curl -H`）与裸 URL 粘贴解析与脱敏。

use std::collections::BTreeSet;

use crate::is_valid_env_name;
use crate::net::clean_text;
use crate::registry::safe_header;

use super::{
    ParsedSecret, ParsedServer, SCRUBBED_PLACEHOLDER, scrub_url_secrets, validate_mcp_endpoint_url,
    validate_stdio_args, validate_stdio_command,
};

fn parse_header_assignment(raw_header: &str) -> Option<ParsedSecret> {
    let (hname, hval) = raw_header.split_once(':')?;
    let name_clean = hname.trim().to_string();
    let val_clean = hval.trim();
    let lower = name_clean.to_ascii_lowercase();
    if matches!(lower.as_str(), "content-type" | "accept" | "user-agent")
        || !safe_header(&lower)
        || val_clean.is_empty()
        || val_clean == SCRUBBED_PLACEHOLDER
    {
        return None;
    }
    let (bearer, value) = if lower == "authorization" {
        if let Some(rest) = val_clean
            .strip_prefix("Bearer ")
            .or_else(|| val_clean.strip_prefix("bearer "))
        {
            (true, rest.trim().to_string())
        } else {
            (false, val_clean.to_string())
        }
    } else {
        (false, val_clean.to_string())
    };
    if value.is_empty() || value == SCRUBBED_PLACEHOLDER {
        return None;
    }
    Some(ParsedSecret {
        kind: "header",
        name: name_clean,
        bearer,
        value,
    })
}

fn tokenize_shell_like(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if matches!(ch, '"' | '\'') => quote = Some(ch),
            None if ch == '\\' => match chars.peek().copied() {
                Some('\n') => {
                    chars.next();
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                Some('\r') => {
                    chars.next();
                    if chars.peek().copied() == Some('\n') {
                        chars.next();
                    }
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                Some(next) if next.is_whitespace() || matches!(next, '"' | '\'') => {
                    cur.push(chars.next().unwrap_or(ch));
                }
                _ => cur.push(ch),
            },
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn valid_gh_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(super) fn looks_like_github_skill_repo(raw: &str) -> bool {
    let trimmed = raw.trim().trim_end_matches('/').trim_end_matches(".git");
    if let Some(rest) = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("github.com/"))
    {
        let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        return segs.len() >= 2 && valid_gh_segment(segs[0]) && valid_gh_segment(segs[1]);
    }
    if trimmed.contains("skills ") && trimmed.contains('/') {
        return true;
    }
    if !trimmed.chars().any(char::is_whitespace)
        && let Some((owner, rest)) = trimmed.split_once('/')
    {
        let repo = rest.split_once('@').map_or(rest, |(r, _)| r);
        return !repo.contains('/') && valid_gh_segment(owner) && valid_gh_segment(repo);
    }
    false
}

pub(super) fn parse_claude_mcp_add(
    raw: &str,
) -> Option<Result<(ParsedServer, String, bool), String>> {
    let tokens = tokenize_shell_like(raw.trim());
    if tokens.len() < 4
        || !tokens[0].eq_ignore_ascii_case("claude")
        || !tokens[1].eq_ignore_ascii_case("mcp")
        || !tokens[2].eq_ignore_ascii_case("add")
    {
        return None;
    }

    let mut transport: Option<String> = None;
    let mut env_secrets: Vec<ParsedSecret> = Vec::new();
    let mut seen_env = BTreeSet::new();
    let mut header_secrets: Vec<ParsedSecret> = Vec::new();
    let mut positional: Vec<String> = Vec::new();
    let mut command_tail: Option<Vec<String>> = None;
    let mut scrubbed_tokens = vec!["claude".to_string(), "mcp".to_string(), "add".to_string()];
    let mut had_inline_secrets = false;

    let mut i = 3usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok == "--" {
            scrubbed_tokens.push("--".to_string());
            let tail = tokens[i + 1..].to_vec();
            scrubbed_tokens.extend(tail.iter().cloned());
            command_tail = Some(tail);
            break;
        }
        if matches!(tok, "-t" | "--transport") && i + 1 < tokens.len() {
            transport = Some(tokens[i + 1].to_ascii_lowercase());
            scrubbed_tokens.push(tok.to_string());
            scrubbed_tokens.push(tokens[i + 1].clone());
            i += 2;
            continue;
        }
        if let Some(val) = tok.strip_prefix("--transport=") {
            transport = Some(val.to_ascii_lowercase());
            scrubbed_tokens.push(tok.to_string());
            i += 1;
            continue;
        }
        if matches!(tok, "-s" | "--scope") && i + 1 < tokens.len() {
            scrubbed_tokens.push(tok.to_string());
            scrubbed_tokens.push(tokens[i + 1].clone());
            i += 2;
            continue;
        }
        if tok.starts_with("--scope=") {
            scrubbed_tokens.push(tok.to_string());
            i += 1;
            continue;
        }
        if matches!(tok, "-e" | "--env") && i + 1 < tokens.len() {
            let pair = &tokens[i + 1];
            let Some((k, v)) = pair.split_once('=') else {
                return Some(Err(crate::cat3(
                    "环境变量参数 `",
                    pair,
                    "` 应使用 KEY=VALUE 格式",
                )));
            };
            let key = k.trim();
            if !is_valid_env_name(key) {
                return Some(Err(crate::cat3("环境变量名 `", k, "` 不合法")));
            }
            if !seen_env.insert(key.to_ascii_lowercase()) {
                return Some(Err(crate::cat3("环境变量 `", key, "` 重复声明")));
            }
            if v.is_empty() {
                return Some(Err(crate::cat3("环境变量 `", key, "` 不能为空")));
            }
            scrubbed_tokens.push(tok.to_string());
            scrubbed_tokens.push(crate::cat3(key, "=", SCRUBBED_PLACEHOLDER));
            if v != SCRUBBED_PLACEHOLDER {
                had_inline_secrets = true;
                env_secrets.push(ParsedSecret {
                    kind: "env",
                    name: key.to_string(),
                    bearer: false,
                    value: v.to_string(),
                });
            }
            i += 2;
            continue;
        }
        if matches!(tok, "-H" | "--header") && i + 1 < tokens.len() {
            if let Some(hdr) = parse_header_assignment(&tokens[i + 1]) {
                had_inline_secrets = true;
                scrubbed_tokens.push(tok.to_string());
                scrubbed_tokens.push(crate::cat3(&hdr.name, ": ", SCRUBBED_PLACEHOLDER));
                header_secrets.push(hdr);
            } else {
                scrubbed_tokens.push(tok.to_string());
                scrubbed_tokens.push(tokens[i + 1].clone());
            }
            i += 2;
            continue;
        }
        if tok.starts_with('-') {
            scrubbed_tokens.push(tok.to_string());
            i += 1;
            continue;
        }
        positional.push(tok.to_string());
        scrubbed_tokens.push(tok.to_string());
        i += 1;
    }

    let Some(name) = positional
        .first()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return Some(Err("`claude mcp add` 命令缺少服务名称".into()));
    };
    let id = name.to_ascii_lowercase();
    let label = clean_text(name, 80);

    let is_http = matches!(transport.as_deref(), Some("http" | "sse"))
        || (command_tail.is_none()
            && positional.get(1).is_some_and(|s| {
                let low = s.to_ascii_lowercase();
                low.starts_with("http://") || low.starts_with("https://")
            }));

    if is_http {
        if !env_secrets.is_empty() {
            return Some(Err(
                "HTTP MCPs 不支持 `-e` 环境变量参数，请改用 `-H` 请求头".into(),
            ));
        }
        let Some(raw_url) = positional.get(1) else {
            return Some(Err("`claude mcp add` HTTP 命令缺少端点 URL".into()));
        };
        let (clean_url, mut url_secrets) = scrub_url_secrets(raw_url);
        let clean_url = match validate_mcp_endpoint_url(&clean_url) {
            Ok(u) => u,
            Err(err) => return Some(Err(err)),
        };
        if !url_secrets.is_empty() {
            had_inline_secrets = true;
            header_secrets.append(&mut url_secrets);
        }
        return Some(Ok((
            ParsedServer {
                id,
                label,
                transport: "http",
                url: clean_url.clone(),
                command: String::new(),
                args: Vec::new(),
                secrets: header_secrets,
            },
            clean_url,
            had_inline_secrets,
        )));
    }

    if !header_secrets.is_empty() {
        return Some(Err(
            "stdio MCPs 不支持 `-H` 请求头参数，请改用 `-e` 环境变量".into(),
        ));
    }
    let cmd_and_args = match command_tail {
        Some(tail) => tail,
        None => positional.into_iter().skip(1).collect(),
    };
    let Some(command) = cmd_and_args
        .first()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Some(Err("`claude mcp add` stdio 命令缺少启动命令".into()));
    };
    let command = match validate_stdio_command(&command) {
        Ok(cmd) => cmd,
        Err(err) => return Some(Err(err)),
    };
    let args: Vec<String> = cmd_and_args.into_iter().skip(1).collect();
    if let Err(err) = validate_stdio_args(&command, &args, "`claude mcp add`") {
        return Some(Err(err));
    }
    Some(Ok((
        ParsedServer {
            id,
            label,
            transport: "stdio",
            url: String::new(),
            command,
            args,
            secrets: env_secrets,
        },
        scrubbed_tokens.join(" "),
        had_inline_secrets,
    )))
}

pub(super) fn parse_curl_or_raw_url(raw: &str) -> Option<(String, Vec<ParsedSecret>)> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if (lower.starts_with("https://") || lower.starts_with("http://"))
        && !trimmed.chars().any(char::is_whitespace)
    {
        if looks_like_github_skill_repo(trimmed) {
            return None;
        }
        return Some(scrub_url_secrets(trimmed));
    }
    if !lower.contains("http://") && !lower.contains("https://") {
        return None;
    }
    let tokens = tokenize_shell_like(trimmed);
    let mut url_found: Option<String> = None;
    let mut headers: Vec<ParsedSecret> = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if matches!(tok, "-H" | "--header") && i + 1 < tokens.len() {
            if let Some(hdr) = parse_header_assignment(&tokens[i + 1]) {
                headers.push(hdr);
            }
            i += 2;
            continue;
        }
        if let Some(inline) = tok.strip_prefix("--header=") {
            if let Some(hdr) = parse_header_assignment(inline) {
                headers.push(hdr);
            }
            i += 1;
            continue;
        }
        let tok_low = tok.to_ascii_lowercase();
        if (tok_low.starts_with("https://") || tok_low.starts_with("http://"))
            && !looks_like_github_skill_repo(tok)
        {
            url_found = Some(tok.to_string());
        }
        i += 1;
    }
    let url = url_found?;
    let (clean_url, mut url_secrets) = scrub_url_secrets(&url);
    headers.append(&mut url_secrets);
    Some((clean_url, headers))
}
