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

type Rule = (&'static str, usize, usize, fn(u8) -> bool);

const PREFIXED: &[Rule] = &[
    ("sk-", 20, usize::MAX, is_tok),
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

fn odd_backslashes_before(b: &[u8], pos: usize) -> bool {
    let mut n = 0usize;
    let mut k = pos;
    while k > 0 && b[k - 1] == b'\\' {
        n += 1;
        k -= 1;
    }
    n % 2 == 1
}

fn in_json_quoted_span(b: &[u8], slash_pos: usize) -> bool {
    let floor = slash_pos.saturating_sub(4096);
    let mut k = slash_pos;
    while k > floor {
        k -= 1;
        if matches!(b[k], b'\n' | b'\r') {
            return false;
        }
        if b[k] == b'"' && !odd_backslashes_before(b, k) {
            if k + 3 < b.len()
                && b[k + 1].is_ascii_alphabetic()
                && b[k + 2] == b':'
                && b[k + 3] == b'\\'
                && b.get(k + 4) != Some(&b'\\')
            {
                return false;
            }
            let mut p = k;
            while p > 0 && matches!(b[p - 1], b' ' | b'\t') {
                p -= 1;
            }
            return p > 0 && matches!(b[p - 1], b':' | b'[' | b',' | b'{');
        }
    }
    false
}

fn after_json_escape(b: &[u8], i: usize, json_str: bool) -> bool {
    i >= 2
        && matches!(b[i - 1], b'n' | b't' | b'r')
        && odd_backslashes_before(b, i - 1)
        && (json_str || in_json_quoted_span(b, i - 2))
}

pub(super) fn secrets(s: &str, json_str: bool, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let at_start = i == 0 || !is_tok(b[i - 1]) || after_json_escape(b, i, json_str);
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
        if n < *min || n > *max || b.get(end).is_some_and(|c| class(*c) || is_word(*c)) {
            return None;
        }
        if *p == "sk-"
            && !b[start..end]
                .iter()
                .any(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
        {
            return None;
        }
        Some(end)
    })
}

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
    let more = b.get(p) == Some(&b'.') && b.get(p + 1).is_some_and(|c| is_tok(*c));
    (!more).then_some(p)
}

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

pub(super) fn ipv4(s: &str, json_str: bool, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let boundary =
            i == 0 || after_json_escape(b, i, json_str) || !(is_word(b[i - 1]) || b[i - 1] == b'.');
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

pub(super) fn ipv6(s: &str, json_str: bool, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0
            || after_json_escape(b, i, json_str)
            || !(is_word(b[i - 1]) || matches!(b[i - 1], b'.' | b':'));
        if !boundary || !(b[i].is_ascii_hexdigit() || b[i] == b':') {
            i += 1;
            continue;
        }
        let n = run(b, i, |c| c.is_ascii_hexdigit() || c == b':' || c == b'.');
        let raw_end = i + n;
        let mut end = raw_end;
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

fn is_local(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_domain(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')
}

pub(super) fn emails(s: &str, json_str: bool, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    for (at, _) in s.match_indices('@') {
        let mut start = at - b[..at].iter().rev().take_while(|c| is_local(**c)).count();
        if start < at && after_json_escape(b, start + 1, json_str) {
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
        let retina = labels[0].len() >= 2
            && labels[0].ends_with('x')
            && labels[0][..labels[0].len() - 1]
                .bytes()
                .all(|c| c.is_ascii_digit());
        let scp = b.get(end) == Some(&b':')
            && b.get(end + 1..).is_some_and(|rest| {
                rest.iter()
                    .take_while(|c| {
                        !c.is_ascii_whitespace() && !matches!(c, b'"' | b'\'' | b'>' | b')')
                    })
                    .any(|c| *c == b'/')
            });
        if valid && !retina && !scp {
            out.push(Hit {
                start,
                end,
                kind: Kind::Email,
            });
        }
    }
}

fn phone_left_ok(b: &[u8], i: usize, json_str: bool) -> bool {
    if i == 0 || after_json_escape(b, i, json_str) {
        return true;
    }
    match b[i - 1] {
        p if is_word(p) || matches!(p, b'.' | b'+' | b'/') => false,
        b'-' => !(i >= 2 && b[i - 2].is_ascii_alphanumeric()),
        _ => true,
    }
}

fn phone_right_ok(b: &[u8], end: usize) -> bool {
    match b.get(end) {
        None => true,
        Some(c) if is_word(*c) => false,
        Some(b'.' | b'-' | b'/' | b':') => !b.get(end + 1).is_some_and(u8::is_ascii_digit),
        _ => true,
    }
}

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

fn intl_phone(b: &[u8], i: usize, json_str: bool) -> Option<usize> {
    if b.get(i) != Some(&b'+') || !b.get(i + 1).is_some_and(|c| (b'1'..=b'9').contains(c)) {
        return None;
    }
    let (mut p, mut end, mut digits, mut seps, mut open, mut has_sep) =
        (i + 1, i + 1, 0usize, 0, false, false);
    while let Some(&c) = b.get(p) {
        match c {
            b'0'..=b'9' => {
                digits += 1;
                seps = 0;
                end = p + 1;
            }
            b' ' | b'-' if seps == 0 || (seps == 1 && b[p - 1] == b')') => {
                seps += 1;
                has_sep = true;
            }
            b'(' if !open && (seps == 0 || b[p - 1] == b' ') => {
                open = true;
                seps += 1;
                has_sep = true;
            }
            b')' if open && b[p - 1].is_ascii_digit() => {
                open = false;
                seps += 1;
            }
            _ => break,
        }
        p += 1;
    }
    let at_line_start =
        i == 0 || matches!(b[i - 1], b'\n' | b'\r') || after_json_escape(b, i, json_str);
    if at_line_start && !has_sep {
        return None;
    }
    let count = |c: u8| b[i..end].iter().filter(|x| **x == c).count();
    let balanced = count(b'(') == count(b')');
    ((10..=15).contains(&digits) && balanced).then_some(end)
}

pub(super) fn phones(s: &str, json_str: bool, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !(b[i].is_ascii_digit() || b[i] == b'+') || !phone_left_ok(b, i, json_str) {
            i += 1;
            continue;
        }
        match cn_phone(b, i)
            .or_else(|| intl_phone(b, i, json_str))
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

pub(super) fn id_cards(s: &str, json_str: bool, out: &mut Vec<Hit>) {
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
        let left = i == 0 || after_json_escape(b, i, json_str) || !is_word(b[i - 1]);
        if !left || !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let n = run(b, i, |c| c.is_ascii_digit());
        if n > 18 || !(n == 18 || (n == 17 && matches!(b[i + 17], b'X' | b'x'))) {
            i += n.max(1);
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
        }
        i = end;
    }
}

pub(super) fn macs(s: &str, json_str: bool, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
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
            || after_json_escape(b, i, json_str)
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

pub(super) fn terms(
    s: &str,
    term: &str,
    kind: Kind,
    host: bool,
    json_str: bool,
    out: &mut Vec<Hit>,
) {
    let inner = |c: char| c.is_ascii_alphanumeric() || c == '_' || (host && c == '-');
    let ascii_start = term.chars().next().is_some_and(|c| c.is_ascii());
    let ascii_end = term.chars().next_back().is_some_and(|c| c.is_ascii());
    let b = s.as_bytes();
    for (start, _) in s.match_indices(term) {
        let end = start + term.len();
        let before = !ascii_start
            || start == 0
            || after_json_escape(b, start, json_str)
            || s[..start].chars().next_back().is_none_or(|c| !inner(c));
        let after = !ascii_end || s[end..].chars().next().is_none_or(|c| !inner(c));
        if before && after {
            out.push(Hit { start, end, kind });
        }
    }
}

const NOT_USERS: &[&str] = &[
    "shared",
    "public",
    "default",
    "all",
    "guest",
    "user",
    "username",
    "yourname",
    "you",
    "me",
    "system",
    "developer",
    "assistant",
    "tool",
    "message",
    "text",
    "object",
    "string",
    "index",
    "root",
    "nobody",
    "home",
    "about",
    "login",
    "logout",
    "settings",
    "dashboard",
    "profile",
    "account",
    "api",
    "docs",
    "help",
    "search",
];

fn is_sep(b: u8) -> bool {
    b == b'/' || b == b'\\'
}

fn is_web_home_route(b: &[u8], sep_start: usize, end: usize) -> bool {
    if sep_start == 0 {
        return false;
    }
    let prev = b[sep_start - 1];
    if matches!(prev, b'?' | b'#' | b'=') {
        return true;
    }
    if matches!(prev, b'"' | b'\'' | b'`') {
        if b.get(end) != Some(&b'/') {
            return true;
        }
        if sep_start >= 2 && b[sep_start - 2] == b'=' {
            return true;
        }
    }
    if prev == b' ' {
        let mut p = sep_start - 1;
        while p > 0 && b[p - 1] == b' ' {
            p -= 1;
        }
        let mut w = p;
        while w > 0 && b[w - 1].is_ascii_alphabetic() {
            w -= 1;
        }
        let verb = &b[w..p];
        if matches!(
            verb,
            b"GET" | b"POST" | b"PUT" | b"DELETE" | b"PATCH" | b"HEAD" | b"OPTIONS"
        ) {
            return true;
        }
    }
    false
}

#[cfg(test)]
pub(super) fn home_user_spans(s: &str) -> Vec<(usize, usize)> {
    home_user_spans_in(s, false)
}

pub(super) fn home_user_spans_in(s: &str, json_str: bool) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let is_name = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-');
    let mut out = Vec::new();
    for (root, lower_drive_only) in [("Users", false), ("users", true), ("home", false)] {
        for (i, _) in s.match_indices(root) {
            let Some(p) = i.checked_sub(1).filter(|p| is_sep(b[*p])) else {
                continue;
            };
            let mut sep_start = p;
            while sep_start > 0 && is_sep(b[sep_start - 1]) && p - (sep_start - 1) < 4 {
                sep_start -= 1;
            }
            let rooted = sep_start == 0
                || after_json_escape(b, sep_start, json_str)
                || !(is_name(b[sep_start - 1]) || b[sep_start - 1] == b'~');
            let win_drive = sep_start >= 2
                && b[sep_start - 1] == b':'
                && b[sep_start - 2].is_ascii_alphabetic()
                && (sep_start == 2
                    || after_json_escape(b, sep_start - 2, json_str)
                    || !is_name(b[sep_start - 3]));
            let wsl = sep_start >= 6
                && b[sep_start - 6..sep_start - 1].eq_ignore_ascii_case(b"/mnt/")
                && b[sep_start - 1].is_ascii_alphabetic();
            let msys = sep_start >= 2
                && is_sep(b[sep_start - 2])
                && b[sep_start - 1].is_ascii_alphabetic()
                && (sep_start == 2
                    || after_json_escape(b, sep_start - 2, json_str)
                    || !(is_name(b[sep_start - 3]) || is_sep(b[sep_start - 3])));
            let has_drive = win_drive || wsl || msys;
            if lower_drive_only {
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
            if root == "home" && is_web_home_route(b, sep_start, end) {
                continue;
            }
            let name = &s[start..end];
            if !name.is_empty()
                && name.len() <= 64
                && !name.starts_with('.')
                && !NOT_USERS.iter().any(|u| u.eq_ignore_ascii_case(name))
                && !out.contains(&(start, end))
            {
                out.push((start, end));
            }
        }
    }
    out
}
