//! 请求侧各类敏感模式识别器（密钥、邮箱、电话、身份证、IP/MAC、正则、词表与用户名路径）。

use std::net::{Ipv4Addr, Ipv6Addr};

use regex::Regex;

use super::{Hit, Kind};

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_tok(b: u8) -> bool {
    is_word(b) || b == b'-'
}

fn is_upper_digit(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

/// 服务商密钥前缀：前缀、尾部最短 / 最长长度、尾部字符类。
type Rule = (&'static str, usize, usize, fn(u8) -> bool);

const PREFIXED: &[Rule] = &[
    ("sk-", 20, usize::MAX, is_tok), // OpenAI、Anthropic sk-ant-、OpenRouter、DeepSeek 等
    ("ghp_", 30, usize::MAX, is_word),
    ("gho_", 30, usize::MAX, is_word),
    ("ghu_", 30, usize::MAX, is_word),
    ("ghs_", 30, usize::MAX, is_word),
    ("ghr_", 30, usize::MAX, is_word),
    ("github_pat_", 22, usize::MAX, is_word),
    ("glpat-", 20, usize::MAX, is_tok),
    ("xoxb-", 10, usize::MAX, is_tok),
    ("xoxp-", 10, usize::MAX, is_tok),
    ("xoxa-", 10, usize::MAX, is_tok),
    ("xoxr-", 10, usize::MAX, is_tok),
    ("xoxs-", 10, usize::MAX, is_tok),
    ("hf_", 30, usize::MAX, is_word),
    ("AIza", 35, 35, is_tok),
    ("AKIA", 16, 16, is_upper_digit),
    ("ASIA", 16, 16, is_upper_digit),
];

pub(super) fn secrets(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let at_start = i == 0 || !is_tok(b[i - 1]);
        if !at_start
            || !matches!(
                b[i],
                b's' | b'g' | b'x' | b'h' | b'A' | b'e' | b'b' | b'B' | b'a'
            )
        {
            i += 1;
            continue;
        }
        let found = prefixed(b, i)
            .or_else(|| jwt(b, i))
            .map(|end| (i, end))
            .or_else(|| bearer(b, i))
            .or_else(|| aws_secret(b, i));
        match found {
            Some((start, end)) => {
                out.push(Hit {
                    start,
                    end,
                    kind: Kind::Secret,
                });
                i = end;
            }
            None => i += 1,
        }
    }
}

fn run(b: &[u8], from: usize, class: impl Fn(u8) -> bool) -> usize {
    b[from.min(b.len())..]
        .iter()
        .take_while(|c| class(**c))
        .count()
}

fn prefixed(b: &[u8], i: usize) -> Option<usize> {
    PREFIXED.iter().find_map(|(p, min, max, class)| {
        if !b[i..].starts_with(p.as_bytes()) {
            return None;
        }
        let start = i + p.len();
        let end = start + run(b, start, class);
        let n = end - start;
        (n >= *min && n <= *max && !b.get(end).is_some_and(|c| is_tok(*c))).then_some(end)
    })
}

/// `eyJ….eyJ….…` 三段式 JWT。
fn jwt(b: &[u8], i: usize) -> Option<usize> {
    let mut p = i;
    for seg in 0..3 {
        if seg < 2 && !b[p..].starts_with(b"eyJ") {
            return None;
        }
        let n = run(b, p, is_tok);
        if n < 10 {
            return None;
        }
        p += n;
        if seg < 2 {
            if b.get(p) != Some(&b'.') {
                return None;
            }
            p += 1;
        }
    }
    // 后面紧跟 `.xxx` 说明是更长的点分串，不当 JWT；句末的点可以
    let more = b.get(p) == Some(&b'.') && b.get(p + 1).is_some_and(|c| is_tok(*c));
    (!more).then_some(p)
}

/// `Bearer <token>`：只换令牌本身。
fn bearer(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if !b.get(i..i + 6)?.eq_ignore_ascii_case(b"bearer") {
        return None;
    }
    let sp = run(b, i + 6, |c| c == b' ' || c == b'\t');
    let start = i + 6 + sp;
    let n = run(b, start, |c| {
        c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
    });
    (sp > 0 && n >= 16).then_some((start, start + n))
}

/// `aws_secret_access_key = <40 位>`（大小写不限，允许引号、冒号与 JSON 转义）。
fn aws_secret(b: &[u8], i: usize) -> Option<(usize, usize)> {
    const NAME: &[u8] = b"aws_secret_access_key";
    if !b.get(i..i + NAME.len())?.eq_ignore_ascii_case(NAME) {
        return None;
    }
    let gap = run(b, i + NAME.len(), |c| {
        matches!(c, b' ' | b'\t' | b'"' | b'\'' | b'=' | b':' | b'\\')
    });
    let start = i + NAME.len() + gap;
    let n = run(b, start, |c| {
        c.is_ascii_alphanumeric() || c == b'/' || c == b'+'
    });
    (gap > 0 && n == 40).then_some((start, start + n))
}

pub(super) fn ipv4(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0 || !(is_word(b[i - 1]) || b[i - 1] == b'.');
        if !boundary || !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let n = run(b, i, |c| c.is_ascii_digit() || c == b'.');
        let raw_end = i + n;
        let end = if b[raw_end - 1] == b'.' {
            raw_end - 1
        } else {
            raw_end
        };
        let next_ok = !b.get(raw_end).is_some_and(|c| is_word(*c));
        if next_ok
            && let Ok(ip) = s[i..end].parse::<Ipv4Addr>()
            && !ip.is_loopback()
            && !ip.is_unspecified()
        {
            out.push(Hit {
                start: i,
                end,
                kind: Kind::Ip,
            });
        }
        i = raw_end;
    }
}

pub(super) fn ipv6(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0 || !(is_word(b[i - 1]) || matches!(b[i - 1], b'.' | b':'));
        if !boundary || !(b[i].is_ascii_hexdigit() || b[i] == b':') {
            i += 1;
            continue;
        }
        let n = run(b, i, |c| c.is_ascii_hexdigit() || c == b':' || c == b'.');
        let raw_end = i + n;
        let mut end = raw_end;
        // 句末的单个 '.' 或 ':' 不算地址（结尾的 "::" 是合法写法）
        if b[end - 1] == b'.' || (b[end - 1] == b':' && (n < 2 || b[end - 2] != b':')) {
            end -= 1;
        }
        let cand = &s[i..end];
        let colons = cand.bytes().filter(|c| *c == b':').count();
        let hex = cand.bytes().filter(u8::is_ascii_hexdigit).count();
        let next_ok = !b.get(raw_end).is_some_and(|c| is_word(*c));
        if next_ok
            && colons >= 2
            && hex >= 4
            && let Ok(ip) = cand.parse::<Ipv6Addr>()
            && !ip.is_loopback()
            && !ip.is_unspecified()
            && !ip
                .to_ipv4_mapped()
                .is_some_and(|m| m.is_loopback() || m.is_unspecified())
        {
            out.push(Hit {
                start: i,
                end,
                kind: Kind::Ip,
            });
        }
        i = raw_end;
    }
}

/// `i` 前一位是 JSON 文本里的 `\n` `\t` `\r` 转义（工具参数这类 JSON 字符串里会出现），算作分隔。
fn after_escape(b: &[u8], i: usize) -> bool {
    i >= 2 && b[i - 2] == b'\\' && matches!(b[i - 1], b'n' | b't' | b'r')
}

fn is_local(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_domain(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')
}

/// 邮箱（含 git 作者行 `Name <email>` 与 noreply 地址）。
pub(super) fn emails(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    for (at, _) in s.match_indices('@') {
        let mut start = at - b[..at].iter().rev().take_while(|c| is_local(**c)).count();
        if start < at && after_escape(b, start + 1) {
            start += 1;
        }
        while start < at && matches!(b[start], b'.' | b'+' | b'-') {
            start += 1;
        }
        let mut end = at + 1 + run(b, at + 1, is_domain);
        while end > at + 1 && matches!(b[end - 1], b'.' | b'-') {
            end -= 1;
        }
        let labels: Vec<&str> = s[at + 1..end].split('.').collect();
        let tld = labels.last().copied().unwrap_or_default();
        let valid = start < at
            && labels.len() >= 2
            && labels
                .iter()
                .all(|l| !l.is_empty() && !l.starts_with('-') && !l.ends_with('-'))
            && tld.len() >= 2
            && tld.bytes().all(|c| c.is_ascii_alphabetic());
        // `icon@2x.png` 这类倍图文件名
        let retina = labels[0].len() >= 2
            && labels[0].ends_with('x')
            && labels[0][..labels[0].len() - 1]
                .bytes()
                .all(|c| c.is_ascii_digit());
        // scp 式 `git@github.com:org/repo.git`
        let scp =
            b.get(end) == Some(&b':') && b.get(end + 1).is_some_and(|c| !c.is_ascii_whitespace());
        if valid && !retina && !scp {
            out.push(Hit {
                start,
                end,
                kind: Kind::Email,
            });
        }
    }
}

/// 电话号码的左边界：前面不能是字母、数字、小数点、`+`、`/`，也不能是贴着字母数字的 `-`。
fn phone_left_ok(b: &[u8], i: usize) -> bool {
    if i == 0 || after_escape(b, i) {
        return true;
    }
    match b[i - 1] {
        p if is_word(p) || matches!(p, b'.' | b'+' | b'/') => false,
        b'-' => !(i >= 2 && b[i - 2].is_ascii_alphanumeric()),
        _ => true,
    }
}

/// 电话号码的右边界：后面不能是字母数字，也不能是接着数字的 `.` `-` `/` `:`（小数、版本号、时间）。
fn phone_right_ok(b: &[u8], end: usize) -> bool {
    match b.get(end) {
        None => true,
        Some(c) if is_word(*c) => false,
        Some(b'.' | b'-' | b'/' | b':') => !b.get(end + 1).is_some_and(u8::is_ascii_digit),
        _ => true,
    }
}

/// 大陆手机号 `1[3-9]` 开头 11 位，第 3、7 位后可各有一个空格或横线；返回结束位置。
fn cn_mobile(b: &[u8], i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'1') || !b.get(i + 1).is_some_and(|c| (b'3'..=b'9').contains(c)) {
        return None;
    }
    let (mut p, mut n) = (i, 0);
    while n < 11 {
        match b.get(p) {
            Some(c) if c.is_ascii_digit() => n += 1,
            Some(b' ' | b'-') if (n == 3 || n == 7) && b[p - 1].is_ascii_digit() => {}
            _ => return None,
        }
        p += 1;
    }
    Some(p)
}

/// 可选 `+86` / `86` 前缀（后面可有一个空格或横线）加大陆手机号。
fn cn_phone(b: &[u8], i: usize) -> Option<usize> {
    let prefixed = [&b"+86"[..], b"86"].iter().find_map(|pre| {
        let mut q = i + pre.len();
        if !b[i..].starts_with(pre) {
            return None;
        }
        if matches!(b.get(q), Some(b' ' | b'-')) {
            q += 1;
        }
        cn_mobile(b, q)
    });
    prefixed.or_else(|| cn_mobile(b, i))
}

/// `+` 国家码开头的国际号码：数字段之间可有一个空格、横线或括号，合计 10–15 位数字。
fn intl_phone(b: &[u8], i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'+') || !b.get(i + 1).is_some_and(|c| (b'1'..=b'9').contains(c)) {
        return None;
    }
    let (mut p, mut end, mut digits, mut seps, mut open) = (i + 1, i + 1, 0usize, 0, false);
    while let Some(&c) = b.get(p) {
        match c {
            b'0'..=b'9' => {
                digits += 1;
                seps = 0;
                end = p + 1;
            }
            b' ' | b'-' if seps == 0 || (seps == 1 && b[p - 1] == b')') => seps += 1,
            b'(' if !open && (seps == 0 || b[p - 1] == b' ') => {
                open = true;
                seps += 1;
            }
            b')' if open && b[p - 1].is_ascii_digit() => {
                open = false;
                seps += 1;
            }
            _ => break,
        }
        p += 1;
    }
    let count = |c: u8| b[i..end].iter().filter(|x| **x == c).count();
    let balanced = count(b'(') == count(b')');
    ((10..=15).contains(&digits) && balanced).then_some(end)
}

pub(super) fn phones(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !(b[i].is_ascii_digit() || b[i] == b'+') || !phone_left_ok(b, i) {
            i += 1;
            continue;
        }
        match cn_phone(b, i)
            .or_else(|| intl_phone(b, i))
            .filter(|end| phone_right_ok(b, *end))
        {
            Some(end) => {
                out.push(Hit {
                    start: i,
                    end,
                    kind: Kind::Phone,
                });
                i = end;
            }
            None => i += 1,
        }
    }
}

/// 中国大陆居民身份证号（GB 11643）：18 位，第 7–14 位是合法出生日期，末位校验码正确。
pub(super) fn id_cards(s: &str, out: &mut Vec<Hit>) {
    const W: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const CHECK: &[u8; 11] = b"10X98765432";
    let b = s.as_bytes();
    let num = |p: usize, n: usize| {
        b[p..p + n]
            .iter()
            .fold(0, |a, c| a * 10 + u32::from(c - b'0'))
    };
    let mut i = 0;
    while i + 18 <= b.len() {
        let left = i == 0 || after_escape(b, i) || !is_word(b[i - 1]);
        let n = run(b, i, |c| c.is_ascii_digit());
        if !left || !(n == 18 || (n == 17 && matches!(b[i + 17], b'X' | b'x'))) {
            i += 1;
            continue;
        }
        let end = i + 18;
        let last = b[end - 1].to_ascii_uppercase();
        let sum: u32 = (0..17).map(|k| u32::from(b[i + k] - b'0') * W[k]).sum();
        let (y, m, d) = (num(i + 6, 4), num(i + 10, 2), num(i + 12, 2));
        let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
        let days = match m {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => 0,
        };
        if last == CHECK[(sum % 11) as usize]
            && (1900..=2099).contains(&y)
            && (1..=days).contains(&d)
            && !b.get(end).is_some_and(|c| is_word(*c))
        {
            out.push(Hit {
                start: i,
                end,
                kind: Kind::IdCard,
            });
            i = end;
        } else {
            i += 1;
        }
    }
}

/// MAC 地址：6 组两位十六进制，统一用 `:` 或 `-` 分隔；全 0 与广播地址不换。
pub(super) fn macs(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    // 前后紧挨的是更多「十六进制 + 分隔符」时说明是更长的串（IPv6、更多组），不算
    let chained = |sep: u8, c: Option<&u8>| c.is_some_and(|c| c.is_ascii_hexdigit() || *c == sep);
    let mut i = 0;
    while i + 17 <= b.len() {
        let sep = b[i + 2];
        let shape = matches!(sep, b':' | b'-')
            && (0..6).all(|g| {
                let p = i + g * 3;
                b[p].is_ascii_hexdigit()
                    && b[p + 1].is_ascii_hexdigit()
                    && (g == 5 || b[p + 2] == sep)
            });
        let end = i + 17;
        let left = i == 0
            || after_escape(b, i)
            || !(is_word(b[i - 1])
                || (matches!(b[i - 1], b':' | b'-' | b'.')
                    && i >= 2
                    && chained(sep, b.get(i - 2))));
        let right = match b.get(end) {
            None => true,
            Some(c) if is_word(*c) => false,
            Some(b':' | b'-' | b'.') => !chained(sep, b.get(end + 1)),
            _ => true,
        };
        let special = || {
            let hex = b[i..end].iter().filter(|c| **c != sep);
            hex.clone().all(|c| *c == b'0') || hex.clone().all(|c| c.eq_ignore_ascii_case(&b'f'))
        };
        if shape && left && right && !special() {
            out.push(Hit {
                start: i,
                end,
                kind: Kind::Mac,
            });
            i = end;
        } else {
            i += 1;
        }
    }
}

/// 自定义正则：有捕获组时只换第 1 组，否则换整个匹配；短于 3 个字符的跳过。
pub(super) fn pattern_hits(s: &str, re: &Regex, out: &mut Vec<Hit>) {
    let group = usize::from(re.captures_len() > 1);
    for m in re.captures_iter(s).filter_map(|c| c.get(group)) {
        if m.as_str().chars().nth(2).is_some() {
            out.push(Hit {
                start: m.start(),
                end: m.end(),
                kind: Kind::CustomPattern,
            });
        }
    }
}

/// 整词匹配固定值；主机名把 `-` 也当词内字符（`mbp` 不会命中 `mbp-2`）。
pub(super) fn terms(s: &str, term: &str, kind: Kind, host: bool, out: &mut Vec<Hit>) {
    let inner = |c: char| c.is_ascii_alphanumeric() || c == '_' || (host && c == '-');
    for (start, _) in s.match_indices(term) {
        let end = start + term.len();
        let before = s[..start].chars().next_back().is_none_or(|c| !inner(c));
        let after = s[end..].chars().next().is_none_or(|c| !inner(c));
        if before && after {
            out.push(Hit { start, end, kind });
        }
    }
}

/// 家目录根下不是真实用户的目录，以及文档里常见的示例名。
const NOT_USERS: &[&str] = &[
    "Shared", "Public", "Default", "All", "Guest", "user", "username", "yourname", "you", "me",
];

fn is_sep(b: u8) -> bool {
    b == b'/' || b == b'\\'
}

/// 家目录路径（`/Users/<名>`、`/home/<名>`、`C:\Users\<名>`、`c:\users\<名>`、Git Bash `/c/Users/<名>`、WSL `/mnt/c/Users/<名>`）里用户名的字节区间。
pub fn home_user_spans(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let is_name = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-');
    let mut out = Vec::new();
    for (root, lower_drive_only) in [("Users", false), ("users", true), ("home", false)] {
        for (i, _) in s.match_indices(root) {
            let Some(p) = i.checked_sub(1).filter(|p| is_sep(b[*p])) else {
                continue;
            };
            // 可能存在双反斜杠（如 JSON 转义 `C:\\Users\\` 甚至嵌套 JSON `C:\\\\Users\\\\`），退到这一组分隔符起点
            let mut sep_start = p;
            while sep_start > 0 && is_sep(b[sep_start - 1]) && p - (sep_start - 1) < 4 {
                sep_start -= 1;
            }
            // 分隔符前面还是路径段（如 src/home/）说明不是根目录；盘符 `C:\`、WSL `/mnt/c/` 与 Git Bash `/c/` 例外
            let rooted = sep_start == 0 || !(is_name(b[sep_start - 1]) || b[sep_start - 1] == b'~');
            let win_drive = sep_start >= 2
                && b[sep_start - 1] == b':'
                && b[sep_start - 2].is_ascii_alphabetic()
                && (sep_start == 2 || !is_name(b[sep_start - 3]));
            let wsl = sep_start >= 6
                && b[sep_start - 6..sep_start - 1].eq_ignore_ascii_case(b"/mnt/")
                && b[sep_start - 1].is_ascii_alphabetic();
            let msys = sep_start >= 2
                && is_sep(b[sep_start - 2])
                && b[sep_start - 1].is_ascii_alphabetic()
                && (sep_start == 2 || !(is_name(b[sep_start - 3]) || is_sep(b[sep_start - 3])));
            let has_drive = win_drive || wsl || msys;
            if lower_drive_only {
                // 小写 `users` 只在带盘符（如 `c:\users\admin`、`/c/users/admin`、`/mnt/c/users/admin`）时认作家目录，避免误伤 REST `/users/list`
                if !has_drive {
                    continue;
                }
            } else if !rooted && !((root == "Users") && (wsl || msys)) {
                continue;
            }
            let after = i + root.len();
            let seps = run(b, after, is_sep);
            if seps == 0 || seps > 4 {
                continue;
            }
            let start = after + seps;
            let mut end = start + run(b, start, is_name);
            while end > start && b[end - 1] == b'.' {
                end -= 1;
            }
            let name = &s[start..end];
            if !name.is_empty()
                && name.len() <= 64
                && !name.starts_with('.')
                && !NOT_USERS.contains(&name)
                && !out.contains(&(start, end))
            {
                out.push((start, end));
            }
        }
    }
    out
}
