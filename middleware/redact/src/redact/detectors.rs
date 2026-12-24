use std::net::{Ipv4Addr, Ipv6Addr};

use regex::Regex;

use super::{Hit, Kind};

const F_SECRET: u8 = 1 << 0;
const F_EMAIL: u8 = 1 << 1;
const F_PHONE: u8 = 1 << 2;
const F_IDCARD: u8 = 1 << 3;
const F_DOT: u8 = 1 << 4;
const F_COLON: u8 = 1 << 5;
const F_DASH: u8 = 1 << 6;
const F_OTHER: u8 = 1 << 7;

const DISPATCH: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut d = b'0';
    while d <= b'9' {
        t[d as usize] |= F_IDCARD;
        d += 1;
    }
    t[b'1' as usize] |= F_PHONE;
    t[b'8' as usize] |= F_PHONE;
    t[b'+' as usize] |= F_PHONE;
    t[b'@' as usize] |= F_EMAIL;
    t[b'.' as usize] |= F_DOT;
    t[b':' as usize] |= F_COLON;
    t[b'-' as usize] |= F_DASH;
    t[b'{' as usize] |= F_OTHER;
    t[b'/' as usize] |= F_OTHER;
    t[b'\\' as usize] |= F_OTHER;
    t[b's' as usize] |= F_SECRET;
    t[b'g' as usize] |= F_SECRET;
    t[b'x' as usize] |= F_SECRET;
    t[b'h' as usize] |= F_SECRET;
    t[b'A' as usize] |= F_SECRET;
    t[b'e' as usize] |= F_SECRET;
    t[b'b' as usize] |= F_SECRET;
    t[b'B' as usize] |= F_SECRET;
    t[b'a' as usize] |= F_SECRET;
    t
};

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

fn run(b: &[u8], from: usize, class: impl Fn(u8) -> bool) -> usize {
    b[from.min(b.len())..]
        .iter()
        .take_while(|c| class(**c))
        .count()
}

fn secret_second_byte_ok(b0: u8, b1: u8) -> bool {
    match b0 {
        b's' => b1 == b'k',
        b'g' => matches!(b1, b'h' | b'i' | b'l'),
        b'x' => b1 == b'o',
        b'h' => b1 == b'f',
        b'A' => matches!(b1, b'I' | b'K' | b'S' | b'w' | b'W'),
        b'e' => b1 == b'y',
        b'b' | b'B' => matches!(b1, b'e' | b'E'),
        b'a' => matches!(b1, b'w' | b'W'),
        _ => false,
    }
}

fn secret_at(b: &[u8], i: usize, json_str: bool) -> Option<(usize, usize)> {
    let b1 = *b.get(i + 1)?;
    if !secret_second_byte_ok(b[i], b1) {
        return None;
    }
    let at_start = i == 0 || !is_tok(b[i - 1]) || after_json_escape(b, i, json_str);
    if !at_start {
        return None;
    }
    match b[i] {
        b'e' => jwt(b, i).map(|end| (i, end)),
        b'b' | b'B' => bearer(b, i),
        b'a' => aws_secret(b, i),
        b'A' if matches!(b1, b'w' | b'W') => aws_secret(b, i),
        _ => prefixed(b, i).map(|end| (i, end)),
    }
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

fn ipv4_at_dot(s: &str, b: &[u8], dot: usize, json_str: bool, out: &mut Vec<Hit>) -> usize {
    if dot == 0 || !b[dot - 1].is_ascii_digit() || !b.get(dot + 1).is_some_and(u8::is_ascii_digit) {
        return dot;
    }
    let mut start = dot - 1;
    while start > 0 && b[start - 1].is_ascii_digit() {
        start -= 1;
    }
    let boundary = start == 0
        || !(is_word(b[start - 1]) || b[start - 1] == b'.')
        || after_json_escape(b, start, json_str);
    if !boundary {
        return dot;
    }
    let mut p = start;
    let mut dots = 0usize;
    while p < b.len() {
        let c = b[p];
        if c.is_ascii_digit() {
            p += 1;
        } else if c == b'.' {
            dots += 1;
            p += 1;
        } else {
            break;
        }
    }
    let raw_end = p;
    let (end, eff_dots) = if b[raw_end - 1] == b'.' {
        (raw_end - 1, dots - 1)
    } else {
        (raw_end, dots)
    };
    let next_ok = !b.get(raw_end).is_some_and(|c| is_word(*c));
    if next_ok
        && eff_dots == 3
        && (7..=15).contains(&(end - start))
        && let Ok(ip) = s[start..end].parse::<Ipv4Addr>()
        && !ip.is_loopback()
        && !ip.is_unspecified()
    {
        out.push(Hit {
            start,
            end,
            kind: Kind::Ip,
        });
    }
    raw_end
}

fn ipv6_at_colon(s: &str, b: &[u8], colon: usize, json_str: bool, out: &mut Vec<Hit>) -> usize {
    let mut start = colon;
    while start > 0 && b[start - 1].is_ascii_hexdigit() {
        start -= 1;
    }
    let boundary = start == 0
        || !(is_word(b[start - 1]) || matches!(b[start - 1], b'.' | b':'))
        || after_json_escape(b, start, json_str);
    if !boundary {
        return colon;
    }
    let mut p = start;
    let mut colons = 0usize;
    let mut hex = 0usize;
    while p < b.len() {
        let c = b[p];
        if c.is_ascii_hexdigit() {
            hex += 1;
            p += 1;
        } else if c == b':' {
            colons += 1;
            p += 1;
        } else if c == b'.' {
            p += 1;
        } else {
            break;
        }
    }
    let raw_end = p;
    let n = raw_end - start;
    let mut end = raw_end;
    if b[end - 1] == b'.' || (b[end - 1] == b':' && (n < 2 || b[end - 2] != b':')) {
        if b[end - 1] == b':' {
            colons -= 1;
        }
        end -= 1;
    }
    let next_ok = !b.get(raw_end).is_some_and(|c| is_word(*c));
    if next_ok
        && colons >= 2
        && hex >= 4
        && let Ok(ip) = s[start..end].parse::<Ipv6Addr>()
        && !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip
            .to_ipv4_mapped()
            .is_some_and(|m| m.is_loopback() || m.is_unspecified())
    {
        out.push(Hit {
            start,
            end,
            kind: Kind::Ip,
        });
    }
    raw_end
}

fn is_local(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_domain(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')
}

fn email_at(s: &str, b: &[u8], at: usize, json_str: bool, out: &mut Vec<Hit>) {
    let mut start = at - b[..at].iter().rev().take_while(|c| is_local(**c)).count();
    if start < at && after_json_escape(b, start + 1, json_str) {
        start += 1;
    }
    while start < at && matches!(b[start], b'.' | b'+' | b'-') {
        start += 1;
    }
    if start >= at {
        return;
    }
    let mut end = at + 1 + run(b, at + 1, is_domain);
    while end > at + 1 && matches!(b[end - 1], b'.' | b'-') {
        end -= 1;
    }
    let domain = &s[at + 1..end];
    let mut label_count = 0usize;
    let mut first_label = "";
    let mut last_label = "";
    for label in domain.split('.') {
        if label.is_empty() || label.starts_with('-') || label.ends_with('-') {
            return;
        }
        if label_count == 0 {
            first_label = label;
        }
        last_label = label;
        label_count += 1;
    }
    if label_count < 2
        || last_label.len() < 2
        || !last_label.bytes().all(|c| c.is_ascii_alphabetic())
    {
        return;
    }
    let retina = first_label.len() >= 2
        && first_label.ends_with('x')
        && first_label[..first_label.len() - 1]
            .bytes()
            .all(|c| c.is_ascii_digit());
    if retina {
        return;
    }
    let scp = b.get(end) == Some(&b':')
        && b.get(end + 1..).is_some_and(|rest| {
            rest.iter()
                .take_while(|c| {
                    !c.is_ascii_whitespace() && !matches!(c, b'"' | b'\'' | b'>' | b')')
                })
                .any(|c| *c == b'/')
        });
    if !scp {
        out.push(Hit {
            start,
            end,
            kind: Kind::Email,
        });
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

fn phone_at(b: &[u8], i: usize, json_str: bool) -> Option<usize> {
    let b1 = *b.get(i + 1)?;
    let prefix_ok = match b[i] {
        b'+' => (b'1'..=b'9').contains(&b1),
        b'1' => (b'3'..=b'9').contains(&b1),
        b'8' => b1 == b'6',
        _ => false,
    };
    if !prefix_ok || !phone_left_ok(b, i, json_str) {
        return None;
    }
    cn_phone(b, i)
        .or_else(|| intl_phone(b, i, json_str))
        .filter(|end| phone_right_ok(b, *end))
}

fn id_card_at(b: &[u8], i: usize, json_str: bool, out: &mut Vec<Hit>) -> usize {
    const W: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const CHECK: &[u8; 11] = b"10X98765432";
    if i + 18 > b.len() || !b[i + 16].is_ascii_digit() {
        return i;
    }
    let left = i == 0 || !is_word(b[i - 1]) || after_json_escape(b, i, json_str);
    if !left {
        return i;
    }
    let n = run(b, i, |c| c.is_ascii_digit());
    if n > 18 || !(n == 18 || (n == 17 && matches!(b[i + 17], b'X' | b'x'))) {
        return i + n.max(1);
    }
    let end = i + 18;
    let last = b[end - 1].to_ascii_uppercase();
    let mut sum = 0u32;
    for (k, &w) in W.iter().enumerate() {
        sum += u32::from(b[i + k] - b'0') * w;
    }
    let num = |p: usize, len: usize| {
        b[p..p + len]
            .iter()
            .fold(0, |a, c| a * 10 + u32::from(c - b'0'))
    };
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
    end
}

fn mac_at_sep(b: &[u8], sep_pos: usize, json_str: bool, out: &mut Vec<Hit>) -> Option<usize> {
    if sep_pos < 2 || sep_pos + 15 > b.len() {
        return None;
    }
    let sep = b[sep_pos];
    if b[sep_pos + 3] != sep
        || b[sep_pos + 6] != sep
        || b[sep_pos + 9] != sep
        || b[sep_pos + 12] != sep
    {
        return None;
    }
    let i = sep_pos - 2;
    for g in 0..6 {
        let p = i + g * 3;
        if !b[p].is_ascii_hexdigit() || !b[p + 1].is_ascii_hexdigit() {
            return None;
        }
    }
    let chained = |c: Option<&u8>| c.is_some_and(|c| c.is_ascii_hexdigit() || *c == sep);
    let end = i + 17;
    let left = i == 0
        || !(is_word(b[i - 1])
            || (matches!(b[i - 1], b':' | b'-' | b'.') && i >= 2 && chained(b.get(i - 2))))
        || after_json_escape(b, i, json_str);
    if !left {
        return None;
    }
    let right = match b.get(end) {
        None => true,
        Some(c) if is_word(*c) => false,
        Some(b':' | b'-' | b'.') => !chained(b.get(end + 1)),
        _ => true,
    };
    if !right {
        return None;
    }
    let mut all_zero = true;
    let mut all_ff = true;
    for g in 0..6 {
        let p = i + g * 3;
        for &c in &b[p..p + 2] {
            all_zero &= c == b'0';
            all_ff &= c.eq_ignore_ascii_case(&b'f');
        }
    }
    if all_zero || all_ff {
        return None;
    }
    out.push(Hit {
        start: i,
        end,
        kind: Kind::Mac,
    });
    Some(end)
}

pub(super) fn scan_builtin(
    s: &str,
    json_str: bool,
    enabled_mask: u16,
    scan_home_users: bool,
    out: &mut Vec<Hit>,
) -> bool {
    let on = |k: Kind| (enabled_mask & (1u16 << (k as u8))) != 0;
    let on_secret = on(Kind::Secret);
    let on_email = on(Kind::Email);
    let on_phone = on(Kind::Phone);
    let on_idcard = on(Kind::IdCard);
    let on_ip = on(Kind::Ip);
    let on_mac = on(Kind::Mac);

    let mut active = F_OTHER;
    if on_secret {
        active |= F_SECRET;
    }
    if on_email {
        active |= F_EMAIL;
    }
    if on_phone {
        active |= F_PHONE;
    }
    if on_idcard {
        active |= F_IDCARD;
    }
    if on_ip {
        active |= F_DOT | F_COLON;
    }
    if on_mac {
        active |= F_COLON | F_DASH;
    }

    let b = s.as_bytes();
    let mut has_open_brace2 = false;
    let mut secret_until = 0usize;
    let mut phone_until = 0usize;
    let mut id_until = 0usize;
    let mut ipv4_until = 0usize;
    let mut ipv6_until = 0usize;
    let mut mac_until = 0usize;

    for i in 0..b.len() {
        let flags = DISPATCH[b[i] as usize] & active;
        if flags == 0 {
            continue;
        }
        if (flags & F_OTHER) != 0 {
            if b[i] == b'{' {
                if b.get(i + 1) == Some(&b'{') {
                    has_open_brace2 = true;
                }
            } else if scan_home_users
                && let Some((start, end)) = home_user_at_sep(s, b, i, json_str)
            {
                out.push(Hit {
                    start,
                    end,
                    kind: Kind::Username,
                });
            }
            continue;
        }
        if (flags & F_SECRET) != 0
            && i >= secret_until
            && let Some((start, end)) = secret_at(b, i, json_str)
        {
            out.push(Hit {
                start,
                end,
                kind: Kind::Secret,
            });
            secret_until = end;
        }
        if (flags & F_EMAIL) != 0 {
            email_at(s, b, i, json_str, out);
        }
        if (flags & F_PHONE) != 0
            && i >= phone_until
            && let Some(end) = phone_at(b, i, json_str)
        {
            out.push(Hit {
                start: i,
                end,
                kind: Kind::Phone,
            });
            phone_until = end;
        }
        if (flags & F_IDCARD) != 0 && i >= id_until {
            let next = id_card_at(b, i, json_str, out);
            if next > id_until {
                id_until = next;
            }
        }
        if (flags & F_DOT) != 0 && i >= ipv4_until {
            let next = ipv4_at_dot(s, b, i, json_str, out);
            if next > ipv4_until {
                ipv4_until = next;
            }
        }
        if (flags & F_COLON) != 0 {
            if on_ip && i >= ipv6_until {
                let next = ipv6_at_colon(s, b, i, json_str, out);
                if next > ipv6_until {
                    ipv6_until = next;
                }
            }
            if on_mac
                && i >= 2
                && i - 2 >= mac_until
                && let Some(end) = mac_at_sep(b, i, json_str, out)
            {
                mac_until = end;
            }
        }
        if (flags & F_DASH) != 0
            && i >= 2
            && i - 2 >= mac_until
            && let Some(end) = mac_at_sep(b, i, json_str, out)
        {
            mac_until = end;
        }
    }
    has_open_brace2
}

pub(super) fn pattern_hits(s: &str, re: &Regex, out: &mut Vec<Hit>) {
    if re.captures_len() == 1 {
        for m in re.find_iter(s) {
            if m.as_str().chars().nth(2).is_some() {
                out.push(Hit {
                    start: m.start(),
                    end: m.end(),
                    kind: Kind::CustomPattern,
                });
            }
        }
    } else {
        for m in re.captures_iter(s).filter_map(|c| c.get(1)) {
            if m.as_str().chars().nth(2).is_some() {
                out.push(Hit {
                    start: m.start(),
                    end: m.end(),
                    kind: Kind::CustomPattern,
                });
            }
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
    if s.len() < term.len() || term.is_empty() {
        return;
    }
    let tb = term.as_bytes();
    let ascii_start = tb[0].is_ascii();
    let ascii_end = tb[tb.len() - 1].is_ascii();
    let inner = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || (host && c == b'-');
    let b = s.as_bytes();
    for (start, _) in s.match_indices(term) {
        let end = start + term.len();
        let before = !ascii_start
            || start == 0
            || !inner(b[start - 1])
            || after_json_escape(b, start, json_str);
        let after = !ascii_end || b.get(end).is_none_or(|&c| !inner(c));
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

pub(super) fn has_path_sep(b: &[u8]) -> bool {
    b.iter().any(|&c| c == b'/' || c == b'\\')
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

fn home_user_at_sep(s: &str, b: &[u8], p: usize, json_str: bool) -> Option<(usize, usize)> {
    let i = p + 1;
    let rest = b.get(i..)?;
    let (root_len, is_home, is_upper_users, lower_drive_only) = if rest.starts_with(b"Users") {
        (5, false, true, false)
    } else if rest.starts_with(b"users") {
        (5, false, false, true)
    } else if rest.starts_with(b"home") {
        (4, true, false, false)
    } else {
        return None;
    };
    let is_name = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-');
    let mut sep_start = p;
    while sep_start > 0 && is_sep(b[sep_start - 1]) && p - (sep_start - 1) < 4 {
        sep_start -= 1;
    }
    let rooted = sep_start == 0
        || !(is_name(b[sep_start - 1]) || b[sep_start - 1] == b'~')
        || after_json_escape(b, sep_start, json_str);
    let win_drive = sep_start >= 2
        && b[sep_start - 1] == b':'
        && b[sep_start - 2].is_ascii_alphabetic()
        && (sep_start == 2
            || !is_name(b[sep_start - 3])
            || after_json_escape(b, sep_start - 2, json_str));
    let wsl = sep_start >= 6
        && b[sep_start - 6..sep_start - 1].eq_ignore_ascii_case(b"/mnt/")
        && b[sep_start - 1].is_ascii_alphabetic();
    let msys = sep_start >= 2
        && is_sep(b[sep_start - 2])
        && b[sep_start - 1].is_ascii_alphabetic()
        && (sep_start == 2
            || !(is_name(b[sep_start - 3]) || is_sep(b[sep_start - 3]))
            || after_json_escape(b, sep_start - 2, json_str));
    let has_drive = win_drive || wsl || msys;
    if lower_drive_only {
        if !has_drive {
            return None;
        }
    } else if !rooted && !(is_upper_users && (wsl || msys)) {
        return None;
    }
    let after = i + root_len;
    let seps = run(b, after, is_sep);
    if seps == 0 || seps > 4 {
        return None;
    }
    let start = after + seps;
    let mut end = start + run(b, start, is_name);
    while end > start && b[end - 1] == b'.' {
        end -= 1;
    }
    if is_home && is_web_home_route(b, sep_start, end) {
        return None;
    }
    let name = &s[start..end];
    if !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && !NOT_USERS.iter().any(|u| u.eq_ignore_ascii_case(name))
    {
        Some((start, end))
    } else {
        None
    }
}

#[cfg(test)]
pub(super) fn home_user_spans(s: &str) -> Vec<(usize, usize)> {
    home_user_spans_in(s, false)
}

pub(super) fn home_user_spans_in(s: &str, json_str: bool) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    for (p, &c) in b.iter().enumerate() {
        if is_sep(c)
            && let Some(span) = home_user_at_sep(s, b, p, json_str)
            && !out.contains(&span)
        {
            out.push(span);
        }
    }
    out
}
