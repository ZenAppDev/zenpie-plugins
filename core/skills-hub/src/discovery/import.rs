//! 粘贴导入技能解析（纯函数）：支持 GitHub `owner/repo`、完整仓库 / `/tree/` / `/blob/.../SKILL.md` 链接、
//! `owner/repo@skill` 简写以及 `npx skills add` / `skills add` / `git clone` 等常见 CLI 命令。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use super::github::{Repository, portable_part};

const MAX_RAW_IMPORT_LEN: usize = 2048;

/// 将单行或带 `\` 续行的命令拆分为词元（支持单双引号）。
fn tokenize_command(raw: &str) -> Result<Vec<String>, PluginError> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in raw.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            Some('"') => {
                if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            Some(_) => {}
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                '\\' => escaped = true,
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                c => cur.push(c),
            },
        }
    }
    if quote.is_some() {
        return Err(PluginError::invalid_input("命令中存在未闭合的引号"));
    }
    if escaped {
        cur.push('\\');
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    Ok(tokens)
}

/// 清理词元两端常见的标点与包裹符（如 Markdown 反引号、尖括号或句末逗号）。
fn strip_token_wrappers(token: &str) -> &str {
    token
        .trim()
        .trim_matches(|c: char| matches!(c, '`' | '<' | '>' | ',' | ';'))
}

/// 将可能的 GitHub 链接规范化为 `Repository::parse` 接受的格式。
fn normalize_repo_candidate(raw: &str) -> Result<(String, Option<String>), PluginError> {
    let token = strip_token_wrappers(raw);
    if token.is_empty() {
        return Err(PluginError::invalid_input(
            "请输入 GitHub owner/repo、仓库链接或安装命令",
        ));
    }

    if token.contains("://") {
        let lower = token.to_ascii_lowercase();
        if !lower.starts_with("https://github.com/")
            && !lower.starts_with("https://www.github.com/")
        {
            return Err(PluginError::invalid_input(
                "仅支持 https://github.com/ 仓库链接或 owner/repo 简写",
            ));
        }
    }

    let lower_tok = token.to_ascii_lowercase();
    let normalized_url = if lower_tok.starts_with("https://www.github.com/") {
        format!(
            "https://github.com/{}",
            &token["https://www.github.com/".len()..]
        )
    } else if lower_tok.starts_with("https://github.com/") {
        format!(
            "https://github.com/{}",
            &token["https://github.com/".len()..]
        )
    } else if let Some(rest) = token
        .strip_prefix("github.com/")
        .or_else(|| token.strip_prefix("www.github.com/"))
    {
        format!("https://github.com/{rest}")
    } else {
        token.to_string()
    };

    // 剥离 URL query / fragment
    let without_qf = normalized_url
        .split(['?', '#'])
        .next()
        .unwrap_or(normalized_url.as_str())
        .trim_end_matches('/');

    // 支持粘贴具体 `/blob/<ref>/<subpath>/SKILL.md` 链接：转换为 `/tree/<ref>/<subpath>`
    let candidate = if let Some(after_host) = without_qf.strip_prefix("https://github.com/") {
        let parts: Vec<&str> = after_host.split('/').collect();
        if parts.len() >= 5
            && parts[2] == "blob"
            && parts
                .last()
                .is_some_and(|last| last.eq_ignore_ascii_case("SKILL.md"))
        {
            let dir_parts = &parts[3..parts.len() - 1];
            if dir_parts.is_empty() {
                format!("https://github.com/{}/{}", parts[0], parts[1])
            } else {
                format!(
                    "https://github.com/{}/{}/tree/{}",
                    parts[0],
                    parts[1],
                    dir_parts.join("/")
                )
            }
        } else {
            without_qf.to_string()
        }
    } else {
        without_qf.to_string()
    };

    // 支持 `owner/repo@skill` 简写（不含 URL 协议时）
    let (repo_part, inline_skill) = if !candidate.starts_with("https://") {
        if let Some((left, right)) = candidate.split_once('@') {
            let trimmed_skill = right.trim();
            if trimmed_skill.is_empty() {
                return Err(PluginError::invalid_input("`@` 后缺少技能名"));
            }
            (left.trim(), Some(trimmed_skill.to_string()))
        } else {
            (candidate.as_str(), None)
        }
    } else {
        (candidate.as_str(), None)
    };

    let parsed = Repository::parse(repo_part)?;
    let canonical = if parsed.tree.is_empty() {
        format!("{}/{}", parsed.owner, parsed.repo)
    } else {
        format!(
            "https://github.com/{}/{}/tree/{}",
            parsed.owner,
            parsed.repo,
            parsed.tree.join("/")
        )
    };
    Ok((canonical, inline_skill))
}

fn validate_skill_name(raw: &str) -> Result<String, PluginError> {
    let trimmed = strip_token_wrappers(raw);
    if trimmed.is_empty() || trimmed.len() > 128 || !portable_part(trimmed) {
        return Err(PluginError::invalid_input(format!(
            "技能名 `{raw}` 格式无效"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_rel_segments(raw: &str, label: &str) -> Result<String, PluginError> {
    let cleaned = strip_token_wrappers(raw).trim_matches('/');
    if cleaned.is_empty()
        || cleaned.len() > 256
        || cleaned.contains('\\')
        || !cleaned.split('/').all(portable_part)
    {
        return Err(PluginError::invalid_input(format!(
            "{label} `{raw}` 格式无效"
        )));
    }
    Ok(cleaned.to_string())
}

fn looks_like_cli_prefix(first: &str) -> bool {
    matches!(
        first.to_ascii_lowercase().as_str(),
        "npx" | "pnpx" | "pnpm" | "bunx" | "yarn" | "npm" | "skills" | "zenpie" | "git"
    )
}

pub fn parse_skill_import(raw: &str) -> Result<Value, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PluginError::invalid_input(
            "请输入 GitHub 仓库地址（owner/repo）、链接或安装命令",
        ));
    }
    if trimmed.len() > MAX_RAW_IMPORT_LEN {
        return Err(PluginError::invalid_input("输入内容过长（上限 2048 字符）"));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(PluginError::invalid_input("输入内容包含非法控制字符"));
    }

    let joined = trimmed.replace("\\\r\n", " ").replace("\\\n", " ");
    let line = joined
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .ok_or_else(|| PluginError::invalid_input("未找到可解析的技能仓库地址或命令"))?;

    let tokens = tokenize_command(line)?;
    if tokens.is_empty() {
        return Err(PluginError::invalid_input(
            "未找到可解析的技能仓库地址或命令",
        ));
    }

    if tokens.len() == 1 {
        let (repository, skill) = normalize_repo_candidate(&tokens[0])?;
        let skill = skill.map(|s| validate_skill_name(&s)).transpose()?;
        return Ok(json!({
            "repository": repository,
            "skill": skill,
        }));
    }

    let mut skill_flag: Option<String> = None;
    let mut ref_flag: Option<String> = None;
    let mut path_flag: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let is_cli = looks_like_cli_prefix(&tokens[0]);

    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if let Some(val) = tok
            .strip_prefix("--skill=")
            .or_else(|| tok.strip_prefix("-s="))
        {
            skill_flag = Some(validate_skill_name(val)?);
            i += 1;
            continue;
        }
        if matches!(tok, "--skill" | "-s") {
            let next = tokens
                .get(i + 1)
                .ok_or_else(|| PluginError::invalid_input(format!("参数 `{tok}` 缺少技能名")))?;
            skill_flag = Some(validate_skill_name(next)?);
            i += 2;
            continue;
        }
        if let Some(val) = tok
            .strip_prefix("--branch=")
            .or_else(|| tok.strip_prefix("-b="))
            .or_else(|| tok.strip_prefix("--ref="))
        {
            ref_flag = Some(validate_rel_segments(val, "分支/提交引用")?);
            i += 1;
            continue;
        }
        if matches!(tok, "--branch" | "-b" | "--ref") {
            let next = tokens
                .get(i + 1)
                .ok_or_else(|| PluginError::invalid_input(format!("参数 `{tok}` 缺少引用值")))?;
            ref_flag = Some(validate_rel_segments(next, "分支/提交引用")?);
            i += 2;
            continue;
        }
        if let Some(val) = tok.strip_prefix("--path=") {
            path_flag = Some(validate_rel_segments(val, "技能子目录路径")?);
            i += 1;
            continue;
        }
        if tok == "--path" {
            let next = tokens
                .get(i + 1)
                .ok_or_else(|| PluginError::invalid_input("参数 `--path` 缺少路径"))?;
            path_flag = Some(validate_rel_segments(next, "技能子目录路径")?);
            i += 2;
            continue;
        }
        if matches!(tok, "--agent" | "-a") {
            i += 2;
            continue;
        }
        if tok.starts_with('-') {
            i += 1;
            continue;
        }
        if is_cli
            && matches!(
                tok.to_ascii_lowercase().as_str(),
                "npx"
                    | "pnpx"
                    | "pnpm"
                    | "bunx"
                    | "yarn"
                    | "npm"
                    | "dlx"
                    | "exec"
                    | "skills"
                    | "zenpie"
                    | "add"
                    | "install"
                    | "git"
                    | "clone"
            )
        {
            i += 1;
            continue;
        }
        positional.push(tok.to_string());
        i += 1;
    }

    let mut matched: Option<(String, Option<String>)> = None;
    let mut last_err: Option<PluginError> = None;
    for cand in &positional {
        match normalize_repo_candidate(cand) {
            Ok(pair) => {
                matched = Some(pair);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }

    let (mut repository, inline_skill) = matched.ok_or_else(|| {
        last_err.unwrap_or_else(|| {
            PluginError::invalid_input("未识别到有效的 GitHub 仓库地址（owner/repo 或链接）")
        })
    })?;

    let mut extra_subpath: Option<String> = None;
    if ref_flag.is_some() || path_flag.is_some() {
        let parsed = Repository::parse(&repository)?;
        if !parsed.tree.is_empty() {
            if let Some(sub) = path_flag {
                let combined = format!(
                    "https://github.com/{}/{}/tree/{}/{sub}",
                    parsed.owner,
                    parsed.repo,
                    parsed.tree.join("/")
                );
                let _ = Repository::parse(&combined)?;
                repository = combined;
            }
        } else if let Some(git_ref) = ref_flag {
            let combined = match path_flag {
                Some(sub) => format!(
                    "https://github.com/{}/{}/tree/{git_ref}/{sub}",
                    parsed.owner, parsed.repo
                ),
                None => format!(
                    "https://github.com/{}/{}/tree/{git_ref}",
                    parsed.owner, parsed.repo
                ),
            };
            let _ = Repository::parse(&combined)?;
            repository = combined;
        } else {
            extra_subpath = path_flag;
        }
    }

    let final_skill = match (skill_flag, inline_skill) {
        (Some(s), _) => Some(s),
        (None, Some(s)) => Some(validate_skill_name(&s)?),
        (None, None) => None,
    };

    let mut out = json!({
        "repository": repository,
        "skill": final_skill,
    });
    if let Some(sub) = extra_subpath {
        out["subpath"] = Value::String(sub);
    }
    Ok(out)
}
