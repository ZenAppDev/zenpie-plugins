use std::collections::BTreeSet;

use zenpie_plugins_kit::tokenize_shell_like;

use crate::is_valid_env_name;
use crate::net::clean_text;
use crate::registry::safe_header;

use super::{
    ParsedSecret, ParsedServer, SCRUBBED_PLACEHOLDER, scrub_url_secrets, validate_mcp_endpoint_url,
    validate_stdio_args, validate_stdio_command,
};

pub(super) fn is_benign_header(lower: &str) -> bool {
    matches!(lower, "content-type" | "accept" | "user-agent")
}

pub(super) fn strip_bearer_prefix(raw: &str) -> Option<&str> {
    let mut s = raw.trim();
    let mut stripped = false;
    while s.len() >= 7 && s[..7].eq_ignore_ascii_case("bearer ") {
        s = s[7..].trim_start();
        stripped = true;
    }
    stripped.then_some(s)
}

pub(super) fn is_env_placeholder(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() > 3
        && trimmed.starts_with("${")
        && trimmed.ends_with('}')
        && is_valid_env_name(&trimmed[2..trimmed.len() - 1])
}

fn parse_header_assignment(raw_header: &str) -> Option<(ParsedSecret, bool)> {
    let (hname, hval) = raw_header.split_once(':')?;
    let name_clean = hname.trim().to_string();
    let val_clean = hval.trim();
    let lower = name_clean.to_ascii_lowercase();
    if is_benign_header(&lower)
        || !safe_header(&lower)
        || val_clean.is_empty()
        || val_clean == SCRUBBED_PLACEHOLDER
    {
        return None;
    }
    let (bearer, raw_val) = if lower == "authorization" {
        if let Some(rest) = strip_bearer_prefix(val_clean) {
            (true, rest)
        } else {
            (false, val_clean)
        }
    } else {
        (false, val_clean)
    };
    if raw_val.is_empty() || raw_val == SCRUBBED_PLACEHOLDER {
        return None;
    }
    let is_placeholder = is_env_placeholder(raw_val);
    let value = if is_placeholder {
        String::new()
    } else {
        raw_val.to_string()
    };
    Some((
        ParsedSecret {
            kind: "header",
            name: name_clean,
            bearer,
            value,
        },
        !is_placeholder,
    ))
}

fn valid_gh_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_github_url_or_slug(raw: &str) -> bool {
    let trimmed = raw.trim().trim_end_matches('/').trim_end_matches(".git");
    if let Some(rest) = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("https://www.github.com/"))
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("http://www.github.com/"))
        .or_else(|| trimmed.strip_prefix("github.com/"))
        .or_else(|| trimmed.strip_prefix("www.github.com/"))
    {
        let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        return segs.len() >= 2 && valid_gh_segment(segs[0]) && valid_gh_segment(segs[1]);
    }
    if !trimmed.chars().any(char::is_whitespace)
        && let Some((owner, rest)) = trimmed.split_once('/')
    {
        let repo = rest.split_once('@').map_or(rest, |(r, _)| r);
        return !repo.contains('/') && valid_gh_segment(owner) && valid_gh_segment(repo);
    }
    false
}

pub(super) fn looks_like_github_skill_repo(raw: &str) -> bool {
    let trimmed = raw.trim();
    if is_github_url_or_slug(trimmed) {
        return true;
    }
    let tokens = tokenize_shell_like(trimmed);
    let Some(first) = tokens.first() else {
        return false;
    };
    let launcher = matches!(
        first.to_ascii_lowercase().as_str(),
        "npx" | "pnpx" | "pnpm" | "bunx" | "yarn" | "npm" | "skills" | "zenpie"
    );
    if !launcher {
        return false;
    }
    let has_skills_cmd = tokens.windows(2).any(|w| {
        w[0].eq_ignore_ascii_case("skills")
            && (w[1].eq_ignore_ascii_case("add") || w[1].eq_ignore_ascii_case("install"))
    });
    has_skills_cmd && tokens.iter().any(|tok| is_github_url_or_slug(tok))
}

fn parse_env_pair(
    pair: &str,
    seen_env: &mut BTreeSet<String>,
    env_secrets: &mut Vec<ParsedSecret>,
    had_inline_secrets: &mut bool,
) -> Result<String, String> {
    let Some((k, v)) = pair.split_once('=') else {
        return Err(crate::cat3(
            "环境变量参数 `",
            pair,
            "` 应使用 KEY=VALUE 格式",
        ));
    };
    let key = k.trim();
    if !is_valid_env_name(key) {
        return Err(crate::cat3("环境变量名 `", k, "` 不合法"));
    }
    if !seen_env.insert(key.to_ascii_lowercase()) {
        return Err(crate::cat3("环境变量 `", key, "` 重复声明"));
    }
    if v.is_empty() {
        return Err(crate::cat3("环境变量 `", key, "` 不能为空"));
    }
    if v == SCRUBBED_PLACEHOLDER {
        return Ok(crate::cat3(key, "=", SCRUBBED_PLACEHOLDER));
    }
    if is_env_placeholder(v) {
        env_secrets.push(ParsedSecret {
            kind: "env",
            name: key.to_string(),
            bearer: false,
            value: String::new(),
        });
        return Ok(pair.to_string());
    }
    *had_inline_secrets = true;
    env_secrets.push(ParsedSecret {
        kind: "env",
        name: key.to_string(),
        bearer: false,
        value: v.to_string(),
    });
    Ok(crate::cat3(key, "=", SCRUBBED_PLACEHOLDER))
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
            match parse_env_pair(
                &tokens[i + 1],
                &mut seen_env,
                &mut env_secrets,
                &mut had_inline_secrets,
            ) {
                Ok(scrubbed) => {
                    scrubbed_tokens.push(tok.to_string());
                    scrubbed_tokens.push(scrubbed);
                }
                Err(e) => return Some(Err(e)),
            }
            i += 2;
            continue;
        }
        if let Some((flag, pair)) = tok
            .strip_prefix("--env=")
            .map(|p| ("--env=", p))
            .or_else(|| tok.strip_prefix("-e=").map(|p| ("-e=", p)))
        {
            match parse_env_pair(
                pair,
                &mut seen_env,
                &mut env_secrets,
                &mut had_inline_secrets,
            ) {
                Ok(scrubbed) => scrubbed_tokens.push(crate::cat2(flag, &scrubbed)),
                Err(e) => return Some(Err(e)),
            }
            i += 1;
            continue;
        }
        if matches!(tok, "-H" | "--header") && i + 1 < tokens.len() {
            if let Some((hdr, inline)) = parse_header_assignment(&tokens[i + 1]) {
                scrubbed_tokens.push(tok.to_string());
                if inline {
                    had_inline_secrets = true;
                    scrubbed_tokens.push(crate::cat3(&hdr.name, ": ", SCRUBBED_PLACEHOLDER));
                } else {
                    scrubbed_tokens.push(tokens[i + 1].clone());
                }
                header_secrets.push(hdr);
            } else {
                scrubbed_tokens.push(tok.to_string());
                scrubbed_tokens.push(tokens[i + 1].clone());
            }
            i += 2;
            continue;
        }
        if let Some((flag, raw_hdr)) = tok
            .strip_prefix("--header=")
            .map(|h| ("--header=", h))
            .or_else(|| tok.strip_prefix("-H=").map(|h| ("-H=", h)))
        {
            if let Some((hdr, inline)) = parse_header_assignment(raw_hdr) {
                if inline {
                    had_inline_secrets = true;
                    scrubbed_tokens.push(crate::cat4(flag, &hdr.name, ": ", SCRUBBED_PLACEHOLDER));
                } else {
                    scrubbed_tokens.push(tok.to_string());
                }
                header_secrets.push(hdr);
            } else {
                scrubbed_tokens.push(tok.to_string());
            }
            i += 1;
            continue;
        }
        if tok.starts_with('-') {
            scrubbed_tokens.push(tok.to_string());
            i += 1;
            continue;
        }
        let tok_low = tok.to_ascii_lowercase();
        let explicit_http = matches!(transport.as_deref(), Some("http" | "sse"));
        let looks_url = tok_low.starts_with("http://") || tok_low.starts_with("https://");
        if positional.len() == 1 && !explicit_http && !looks_url {
            let tail = tokens[i..].to_vec();
            scrubbed_tokens.extend(tail.iter().cloned());
            command_tail = Some(tail);
            break;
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
            if let Some((hdr, _)) = parse_header_assignment(&tokens[i + 1]) {
                headers.push(hdr);
            }
            i += 2;
            continue;
        }
        if let Some(inline) = tok.strip_prefix("--header=") {
            if let Some((hdr, _)) = parse_header_assignment(inline) {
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
