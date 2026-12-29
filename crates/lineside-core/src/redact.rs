//! Outgoing secret redaction: OCR-resilient token-shape detection (including
//! split and line-wrapped tokens), confusable folding matching broker `v1`,
//! keyed HMAC-SHA256 digests for optional Signal Box (`broker`) matching,
//! content-addressed cache tags, and solid-box painting over the outgoing copy
//! of a shot.
//!
//! Nothing here talks to a socket or modifies the kept shot on the shelf.

use crate::frame::Image;
use crate::ocr::Word;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

/// A rectangle in shot pixel coordinates to fill solid on outgoing copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RedactBox {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Solid fill color used for redaction boxes (blur is reversible on short text).
pub const FILL: (u8, u8, u8) = (0, 0, 0);
/// Margin added on every side of a detected word box so glyph edges stay covered.
pub const PAD: u32 = 3;
/// Default minimum folded secret length sent to `broker` (matches broker's `MatchMinLen`).
pub const MIN_BROKER_LEN: usize = 8;
/// Hard floor matching broker's `redact.MinLen`.
pub const FLOOR_BROKER_LEN: usize = 6;
/// Maximum digests sent per `match_digests` request (matches broker's `MaxMatchDigests`).
pub const MAX_BROKER_BATCH: usize = 4096;

const H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Pure-Rust SHA-256 (FIPS 180-4), avoiding an extra crate dependency.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = H0;
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).next_multiple_of(64));
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.as_chunks::<64>().0 {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Pure-Rust HMAC-SHA256 (RFC 2104 / RFC 4231).
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha256(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    let mut outer = [0u8; 96];
    for i in 0..64 {
        inner.push(k_block[i] ^ 0x36);
        outer[i] = k_block[i] ^ 0x5c;
    }
    inner.extend_from_slice(msg);
    let inner_hash = sha256(&inner);
    outer[64..].copy_from_slice(&inner_hash);
    sha256(&outer)
}

/// Lowercase hex encoding.
pub fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 0xf) as usize] as char);
    }
    out
}

/// Hex decoding; returns `None` on odd length or non-hex bytes.
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let nib = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(b.len() / 2);
    for pair in b.as_chunks::<2>().0 {
        out.push((nib(pair[0])? << 4) | nib(pair[1])?);
    }
    Some(out)
}

/// Short content-addressed tag for `(mtime_ms, boxes)` so cached redacted
/// files can never be mistaken for an older set of boxes or an edited shot.
pub fn boxes_tag(mtime_ms: u64, boxes: &[RedactBox]) -> String {
    let mut buf = Vec::with_capacity(8 + boxes.len() * 16);
    buf.extend_from_slice(&mtime_ms.to_be_bytes());
    let sorted: BTreeSet<RedactBox> = boxes.iter().copied().collect();
    for b in sorted {
        buf.extend_from_slice(&b.x.to_be_bytes());
        buf.extend_from_slice(&b.y.to_be_bytes());
        buf.extend_from_slice(&b.w.to_be_bytes());
        buf.extend_from_slice(&b.h.to_be_bytes());
    }
    hex_encode(&sha256(&buf))[..16].to_string()
}

/// Broker `v1` single-pass left-to-right ASCII confusable folding:
/// `O` -> `0`, `I`/`l`/`|` -> `1`, and `rn` -> `m`. Matches
/// `credential-broker/internal/keyring/match.go` `FoldMatch`.
pub fn fold_confusables(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'O' => out.push(b'0'),
            b'I' | b'l' | b'|' => out.push(b'1'),
            b'r' if bytes.get(i + 1) == Some(&b'n') => {
                out.push(b'm');
                i += 1;
            }
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn is_edge_trim(c: char) -> bool {
    matches!(
        c,
        '.' | ','
            | ';'
            | ':'
            | '!'
            | '?'
            | '\''
            | '"'
            | '`'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '<'
            | '>'
            | '|'
            | '\\'
            | '$'
            | '~'
    )
}

fn is_split_delim(c: char) -> bool {
    matches!(
        c,
        '=' | ':'
            | '@'
            | '&'
            | '?'
            | ','
            | ';'
            | '\''
            | '"'
            | '`'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '<'
            | '>'
            | '|'
            | '\\'
            | '$'
    )
}

fn push_unique<'a>(out: &mut Vec<&'a str>, s: &'a str) {
    if !s.is_empty() && !out.contains(&s) {
        out.push(s);
    }
}

/// Extracts candidate token slices from an OCR word (preserving the full RHS
/// after the first `=` so trailing base64 padding remains intact).
pub fn candidates(word: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let trimmed = word.trim_matches(is_edge_trim);
    push_unique(&mut out, trimmed);
    if let Some((_, rhs)) = trimmed.split_once('=') {
        push_unique(&mut out, rhs.trim_matches(is_edge_trim));
    }
    for part in trimmed.split(is_split_delim) {
        push_unique(&mut out, part.trim_matches(is_edge_trim));
    }
    out
}

fn is_tok_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '|')
}

fn mostly_ok(tail: &str, ok: impl Fn(char) -> bool, pct_num: usize, pct_den: usize) -> bool {
    let total = tail.chars().count();
    if total == 0 {
        return false;
    }
    let good = tail.chars().filter(|&c| ok(c)).count();
    good * pct_den >= total * pct_num
}

/// Checks if a prefix (matching `pat`) starts at a non-alphanumeric boundary
/// inside `s`, returning candidate tails after it (uncut, delimiter-cut, and
/// pipe-cut so OCR glitches like `|` or `)` inside a token still match while
/// trailing columns like `TOKEN|col` also match).
fn find_prefix_tail(s: &str, match_prefix: impl Fn(&str) -> Option<usize>) -> Vec<&str> {
    let mut out = Vec::new();
    let mut prev: Option<char> = None;
    for (idx, ch) in s.char_indices() {
        let boundary = prev.is_none_or(|p| !p.is_ascii_alphanumeric());
        if boundary && let Some(plen) = match_prefix(&s[idx..]) {
            let uncut = s[idx + plen..]
                .trim_end_matches(is_edge_trim)
                .split_whitespace()
                .next()
                .unwrap_or("");
            push_unique(&mut out, uncut);
            let cut = uncut
                .split(['\\', '"', '\'', ')', ']', '}', '>', ','])
                .next()
                .unwrap_or("");
            push_unique(&mut out, cut);
            let pipe_cut = uncut.split('|').next().unwrap_or("");
            push_unique(&mut out, pipe_cut);
        }
        prev = Some(ch);
    }
    out
}

fn match_gh_short(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    if b.len() >= 4
        && b[0] == b'g'
        && b[1] == b'h'
        && matches!(b[2], b'p' | b'o' | b'u' | b's' | b'r')
        && b[3] == b'_'
    {
        Some(4)
    } else {
        None
    }
}

fn match_github_pat(s: &str) -> Option<usize> {
    s.starts_with("github_pat_").then_some(11)
}

fn match_glpat(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    if b.len() >= 6 && b[0] == b'g' && matches!(b[1], b'l' | b'1' | b'I') && &b[2..6] == b"pat-" {
        Some(6)
    } else {
        None
    }
}

fn match_sk_ant(s: &str) -> Option<usize> {
    s.starts_with("sk-ant-").then_some(7)
}

fn match_sk_generic(s: &str) -> Option<usize> {
    if s.starts_with("sk_live_") || s.starts_with("sk_test_") {
        Some(8)
    } else if s.starts_with("sk-") {
        Some(3)
    } else {
        None
    }
}

fn match_xox(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let offset = if b.len() >= 6
        && matches!(b[0], b'x' | b'X')
        && matches!(b[1], b'x' | b'X')
        && matches!(b[2], b'o' | b'0')
    {
        1
    } else {
        0
    };
    let rest = &b[offset..];
    if rest.len() >= 5
        && matches!(rest[0], b'x' | b'X')
        && matches!(rest[1], b'o' | b'0')
        && matches!(rest[2], b'x' | b'X')
        && matches!(rest[3], b'b' | b'p' | b'a' | b'r' | b's')
    {
        if rest[4] == b'-' {
            return Some(offset + 5);
        }
        if rest.len() >= 6 && rest[4].is_ascii_lowercase() && rest[5] == b'-' {
            return Some(offset + 6);
        }
    }
    None
}

fn match_aws_key(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    if b.len() >= 4
        && b[0] == b'A'
        && matches!(b[1], b'K' | b'S')
        && matches!(b[2], b'I' | b'1' | b'l' | b'|' | b'T')
        && b[3] == b'A'
    {
        Some(4)
    } else {
        None
    }
}

fn match_aiza(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    if b.len() >= 4
        && b[0] == b'A'
        && matches!(b[1], b'I' | b'1' | b'l' | b'|' | b'T')
        && b[2] == b'z'
        && b[3] == b'a'
    {
        Some(4)
    } else {
        None
    }
}

fn matches_prefixed(s: &str) -> bool {
    for tail in find_prefix_tail(s, match_gh_short) {
        if tail.chars().count() >= 16 && mostly_ok(tail, is_tok_char, 3, 4) {
            return true;
        }
    }
    for tail in find_prefix_tail(s, match_github_pat) {
        if tail.chars().count() >= 16 && mostly_ok(tail, is_tok_char, 3, 4) {
            return true;
        }
    }
    for tail in find_prefix_tail(s, match_glpat) {
        if tail.chars().count() >= 14 && mostly_ok(tail, is_tok_char, 3, 4) {
            return true;
        }
    }
    for tail in find_prefix_tail(s, match_sk_ant) {
        if tail.chars().count() >= 14 && mostly_ok(tail, is_tok_char, 3, 4) {
            return true;
        }
    }
    for tail in find_prefix_tail(s, match_sk_generic) {
        let len = tail.chars().count();
        if len >= 18 && mostly_ok(tail, is_tok_char, 3, 4) {
            let has_digit = tail.chars().any(|c| c.is_ascii_digit());
            let has_upper = tail.chars().any(|c| c.is_ascii_uppercase());
            let has_lower = tail.chars().any(|c| c.is_ascii_lowercase());
            if has_digit || (has_upper && has_lower) {
                return true;
            }
        }
    }
    for tail in find_prefix_tail(s, match_xox) {
        if tail.chars().count() >= 14 && mostly_ok(tail, is_tok_char, 3, 4) {
            return true;
        }
    }
    for tail in find_prefix_tail(s, match_aws_key) {
        let len = tail.chars().count();
        if (12..=20).contains(&len) {
            let bad = tail
                .chars()
                .filter(|c| !(c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '|'))
                .count();
            if bad <= 2 && bad * 5 <= len {
                return true;
            }
        }
    }
    for tail in find_prefix_tail(s, match_aiza) {
        if tail.chars().count() >= 20 && mostly_ok(tail, is_tok_char, 3, 4) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy)]
enum TokenCarry {
    Prefixed { remaining: usize, exact: bool },
    Jwt { dots: usize, remaining: usize },
    Hex { remaining: usize },
    Base64 { remaining: usize },
}

fn ends_with_hard_stop(s: &str) -> bool {
    s.ends_with(['"', '\'', ',', ';'])
}

fn match_prefixed_full_tail(slice: &str) -> Option<(usize, usize, bool)> {
    match_github_pat(slice)
        .map(|plen| (plen, 82usize, true))
        .or_else(|| match_sk_ant(slice).map(|plen| (plen, 104usize, false)))
        .or_else(|| match_glpat(slice).map(|plen| (plen, 26usize, false)))
        .or_else(|| match_gh_short(slice).map(|plen| (plen, 36usize, true)))
        .or_else(|| match_xox(slice).map(|plen| (plen, 64usize, false)))
        .or_else(|| match_aiza(slice).map(|plen| (plen, 35usize, true)))
        .or_else(|| match_aws_key(slice).map(|plen| (plen, 16usize, true)))
        .or_else(|| {
            match_sk_generic(slice).map(|plen| {
                let full = if slice.starts_with("sk-proj-") {
                    160
                } else {
                    100
                };
                (plen, full, false)
            })
        })
}

fn has_known_prefix(s: &str) -> bool {
    let mut prev: Option<char> = None;
    for (idx, ch) in s.char_indices() {
        let boundary = prev.is_none_or(|p| !p.is_ascii_alphanumeric());
        if boundary && match_prefixed_full_tail(&s[idx..]).is_some() {
            return true;
        }
        prev = Some(ch);
    }
    false
}

fn has_jwt_start(s: &str) -> bool {
    if s.contains('/') || s.contains(char::is_whitespace) {
        return false;
    }
    let mut prev: Option<char> = None;
    for (idx, ch) in s.char_indices() {
        let boundary = prev.is_none_or(|p| !p.is_ascii_alphanumeric());
        if boundary && s[idx..].starts_with("eyJ") {
            return true;
        }
        prev = Some(ch);
    }
    false
}

fn starts_new_secret_token(word: &str, active: Option<TokenCarry>) -> bool {
    has_known_prefix(word)
        || (has_jwt_start(word) && !matches!(active, Some(TokenCarry::Jwt { .. })))
}

fn b64url_segment_ok(p: &str) -> bool {
    if p.is_empty() {
        return true;
    }
    let len = p.chars().count();
    let bad = p
        .chars()
        .filter(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=')))
        .count();
    bad * 10 <= len
}

fn b64url_sig_ok(p: &str) -> bool {
    if p.is_empty() {
        return true;
    }
    let len = p.chars().count();
    let bad = p
        .chars()
        .filter(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=')))
        .count();
    bad <= 1 || bad * 10 <= len
}

fn is_incomplete_secret_head(s: &str) -> bool {
    let mut prev: Option<char> = None;
    for (idx, ch) in s.char_indices() {
        let boundary = prev.is_none_or(|p| !p.is_ascii_alphanumeric());
        if boundary
            && let Some((plen, _)) = match_prefixed_full_tail(&s[idx..]).map(|(p, f, _)| (p, f))
        {
            let tail = s[idx + plen..]
                .trim_end_matches(is_edge_trim)
                .split_whitespace()
                .next()
                .unwrap_or("");
            if tail.is_empty() || mostly_ok(tail, is_tok_char, 3, 4) {
                return true;
            }
        }
        prev = Some(ch);
    }
    if !s.contains('/') && !s.contains(char::is_whitespace) {
        let mut prev: Option<char> = None;
        for (idx, ch) in s.char_indices() {
            let boundary = prev.is_none_or(|p| !p.is_ascii_alphanumeric());
            if boundary && s[idx..].starts_with("eyJ") {
                let tok = s[idx..].trim_end_matches(is_edge_trim);
                if tok.chars().count() >= 8 && tok.split('.').all(b64url_segment_ok) {
                    return true;
                }
            }
            prev = Some(ch);
        }
    }
    let cand = s
        .split_once('=')
        .map_or(s, |(_, rhs)| rhs)
        .trim_matches(is_edge_trim);
    let len = cand.chars().count();
    if len >= 8 {
        let head_word = Word {
            text: cand.to_string(),
            x: 0,
            y: 0,
            w: 1,
            h: 1,
            block: 0,
            par: 0,
            line: 0,
        };
        if looks_like_hex_continuation(&head_word) {
            return true;
        }
        let has_digit = cand.chars().any(|c| c.is_ascii_digit());
        let has_upper = cand.chars().any(|c| c.is_ascii_uppercase());
        let has_lower = cand.chars().any(|c| c.is_ascii_lowercase());
        if looks_like_base64_continuation(&head_word) && (has_digit || (has_upper && has_lower)) {
            return true;
        }
    }
    false
}

/// Computes continuation state from an active secret span so wrapped and split
/// tokens stay boxed across multiple words and lines.
fn token_carry_from(text: &str) -> Option<TokenCarry> {
    let mut last_prefixed: Option<(usize, usize, bool, &str)> = None;
    let mut prev: Option<char> = None;
    for (idx, ch) in text.char_indices() {
        let boundary = prev.is_none_or(|p| !p.is_ascii_alphanumeric());
        if boundary && let Some((plen, full_tail, exact)) = match_prefixed_full_tail(&text[idx..]) {
            let tail = text[idx + plen..]
                .trim_end_matches(is_edge_trim)
                .split_whitespace()
                .next()
                .unwrap_or("");
            last_prefixed = Some((idx, full_tail, exact, tail));
        }
        prev = Some(ch);
    }
    if let Some((_, full_tail, exact, tail)) = last_prefixed {
        let tail_len = tail.chars().count();
        if tail_len < full_tail {
            return Some(TokenCarry::Prefixed {
                remaining: full_tail - tail_len,
                exact,
            });
        }
        return None;
    }

    let mut prev: Option<char> = None;
    for (idx, ch) in text.char_indices() {
        let boundary = prev.is_none_or(|p| !p.is_ascii_alphanumeric());
        if boundary && text[idx..].starts_with("eyJ") {
            let tok = text[idx..]
                .trim_end_matches(is_edge_trim)
                .split_whitespace()
                .next()
                .unwrap_or("");
            if !tok.contains('/') {
                let parts: Vec<&str> = tok.split('.').collect();
                let parts_ok = match parts.as_slice() {
                    [h, p, sig] => {
                        b64url_segment_ok(h) && b64url_segment_ok(p) && b64url_sig_ok(sig)
                    }
                    _ => parts.iter().all(|p| b64url_segment_ok(p)),
                };
                if parts_ok {
                    let dots = parts.len().saturating_sub(1);
                    if dots < 2 {
                        return Some(TokenCarry::Jwt {
                            dots,
                            remaining: 512,
                        });
                    }
                    if dots == 2 {
                        let sig_len = parts[2].chars().count();
                        if sig_len < 700 {
                            return Some(TokenCarry::Jwt {
                                dots: 2,
                                remaining: 700 - sig_len,
                            });
                        }
                    }
                }
            }
        }
        prev = Some(ch);
    }

    for cand in candidates(text) {
        if is_long_hex(cand) {
            let len = cand.chars().count();
            if len < 128 {
                return Some(TokenCarry::Hex {
                    remaining: 128 - len,
                });
            }
        }
        if is_long_base64(cand) {
            let len = cand.chars().count();
            if len < 128 && !cand.ends_with('=') {
                return Some(TokenCarry::Base64 {
                    remaining: 128 - len,
                });
            }
        }
    }
    None
}

fn starts_with_jwt_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3
        && b[0] == b'e'
        && b[1] == b'y'
        && matches!(b[2], b'J' | b'j' | b'd' | b'I' | b'l' | b']')
}

fn is_jwt(s: &str) -> bool {
    if !s.starts_with("eyJ") || s.contains('/') || s.contains(char::is_whitespace) {
        return false;
    }
    let parts: Vec<&str> = s.split('.').collect();
    let b64url_ok = |p: &str| {
        let len = p.chars().count();
        if len == 0 {
            return false;
        }
        let bad = p
            .chars()
            .filter(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=')))
            .count();
        bad * 10 <= len
    };
    match parts.as_slice() {
        [h, p] => {
            s.chars().count() >= 32
                && h.chars().count() >= 10
                && p.chars().count() >= 10
                && starts_with_jwt_prefix(p)
                && b64url_ok(h)
                && b64url_ok(p)
        }
        [h, p, sig] => {
            h.chars().count() >= 10
                && p.chars().count() >= 10
                && sig.chars().count() >= 8
                && b64url_ok(h)
                && b64url_ok(p)
                && b64url_sig_ok(sig)
        }
        _ => false,
    }
}

fn is_long_hex(s: &str) -> bool {
    let total = s.chars().count();
    if total < 32
        || s.contains('/')
        || s.contains('-')
        || s.contains('.')
        || s.contains(':')
        || s.contains('_')
        || s.contains('=')
        || s.contains(char::is_whitespace)
    {
        return false;
    }
    let mut bad = 0usize;
    let mut has_digit = false;
    let mut has_alpha = false;
    let mut seen = [false; 128];
    let mut distinct = 0usize;
    for c in s.chars() {
        if c.is_ascii_hexdigit() {
            if c.is_ascii_digit() {
                has_digit = true;
            } else {
                has_alpha = true;
            }
            let lo = c.to_ascii_lowercase() as usize;
            if !seen[lo] {
                seen[lo] = true;
                distinct += 1;
            }
        } else {
            bad += 1;
            if bad > 6 {
                return false;
            }
        }
    }
    has_digit && has_alpha && distinct >= 8 && bad * 7 <= total
}

const UNIX_PATH_PREFIXES: &[&str] = &[
    "/dev/", "/usr/", "/etc/", "/var/", "/home/", "/mnt/", "/tmp/", "/opt/", "/proc/", "/sys/",
    "/bin/", "/lib/", "/run/",
];

fn is_uuid(s: &str) -> bool {
    let check = |cand: &str| {
        let b = cand.as_bytes();
        b.len() == 36
            && b[8] == b'-'
            && b[13] == b'-'
            && b[18] == b'-'
            && b[23] == b'-'
            && b.iter().enumerate().all(|(i, &c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    true
                } else {
                    c.is_ascii_hexdigit()
                }
            })
    };
    let trimmed = s.trim_matches(is_edge_trim);
    check(trimmed)
        || trimmed
            .split_once('=')
            .is_some_and(|(_, rhs)| check(rhs.trim_matches(is_edge_trim)))
}

fn is_long_base64(s: &str) -> bool {
    let trimmed = match s.strip_suffix("==") {
        Some(t) => t,
        None => s.strip_suffix('=').unwrap_or(s),
    };
    let total = trimmed.chars().count();
    if total < 32 {
        return false;
    }
    let has_pad = trimmed.len() != s.len();
    if (!has_pad && UNIX_PATH_PREFIXES.iter().any(|p| trimmed.starts_with(p)))
        || trimmed.starts_with("--")
        || trimmed.starts_with("__")
        || trimmed.contains("://")
        || trimmed.contains("---")
        || trimmed.contains("___")
        || trimmed.contains(':')
        || trimmed.contains('=')
        || trimmed.contains(char::is_whitespace)
    {
        return false;
    }
    let mut bad = 0usize;
    let mut good_len = 0usize;
    let mut slashes = 0usize;
    let mut seps = 0usize;
    let mut has_upper = false;
    let mut has_lower = false;
    let mut has_digit = false;
    let mut has_plus_slash = false;
    let mut counts = [0u32; 128];
    let mut distinct = 0usize;
    let mut transitions = 0usize;
    let mut prev_cls = 0u8;
    for ch in trimmed.chars() {
        if matches!(ch, '.' | '\\' | '(' | '<' | '>' | ',') {
            return false;
        }
        let valid = ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '-' | '_');
        if !valid {
            bad += 1;
            if bad > 3 {
                return false;
            }
            continue;
        }
        if ch == '/' {
            slashes += 1;
        } else if ch == '-' || ch == '_' {
            seps += 1;
        }
        let cls = if ch.is_ascii_uppercase() {
            has_upper = true;
            1
        } else if ch.is_ascii_lowercase() {
            has_lower = true;
            2
        } else if ch.is_ascii_digit() {
            has_digit = true;
            3
        } else {
            if ch == '+' || ch == '/' {
                has_plus_slash = true;
            }
            4
        };
        if good_len > 0 && cls != prev_cls {
            transitions += 1;
        }
        prev_cls = cls;
        let idx = ch as usize;
        if counts[idx] == 0 {
            distinct += 1;
        }
        counts[idx] += 1;
        good_len += 1;
    }
    if (trimmed.starts_with('/') || trimmed.ends_with('/'))
        && !(has_digit && has_upper && has_lower)
    {
        return false;
    }
    if bad * 10 > total || good_len < 29 || slashes > total / 10 || seps > total / 8 {
        return false;
    }
    let classes = has_upper as u8 + has_lower as u8 + has_digit as u8 + has_plus_slash as u8;
    let class_ok = classes >= 3 || (has_pad && has_upper && has_lower && has_plus_slash);
    if !class_ok || distinct < 12 || transitions < 5 {
        return false;
    }
    let len = good_len as f64;
    let entropy: f64 = counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / len;
            -p * p.log2()
        })
        .sum();
    entropy >= 3.6
}

/// True when an OCR word (or joined token span) contains a known secret token
/// shape.
pub fn looks_like_secret(word: &str) -> bool {
    if matches_prefixed(word) {
        return true;
    }
    for cand in candidates(word) {
        if is_jwt(cand) || is_long_hex(cand) || is_long_base64(cand) {
            return true;
        }
        if matches_prefixed(cand) {
            return true;
        }
        for seg in cand.split('/') {
            if matches_prefixed(seg) {
                return true;
            }
        }
    }
    false
}

fn same_line(a: &Word, b: &Word) -> bool {
    if a.line > 0 || b.line > 0 {
        a.block == b.block && a.par == b.par && a.line == b.line
    } else {
        let ay1 = a.y.saturating_add(a.h);
        let by1 = b.y.saturating_add(b.h);
        a.y < by1 && b.y < ay1
    }
}

fn small_gap(a: &Word, b: &Word) -> bool {
    let max_h = a.h.max(b.h);
    let a_end = a.x.saturating_add(a.w);
    let gap = b.x.saturating_sub(a_end);
    gap <= max_h
}

fn next_line_close(a: &Word, b: &Word) -> bool {
    if same_line(a, b) {
        return false;
    }
    if (a.line > 0 || b.line > 0) && a.block == b.block && a.par == b.par && b.line == a.line + 1 {
        return true;
    }
    let a_bottom = a.y.saturating_add(a.h);
    let vgap = b.y.saturating_sub(a_bottom);
    vgap <= a.h.saturating_mul(2).max(16)
}

fn looks_like_continuation(w: &Word) -> bool {
    let t = w.text.trim_matches(is_edge_trim);
    if t.is_empty()
        || t.contains(' ')
        || t.contains(':')
        || t.contains("://")
        || t.trim_end_matches('=').contains('=')
    {
        return false;
    }
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    let has_upper = t.chars().any(|c| c.is_ascii_uppercase());
    let has_lower = t.chars().any(|c| c.is_ascii_lowercase());
    if t.starts_with("--") && !has_digit && !has_upper {
        return false;
    }
    let non_title_mixed = has_lower && t.chars().skip(1).any(|c| c.is_ascii_uppercase());
    let has_sym = t.contains('_') || t.contains('-') || t.contains('+') || t.contains('/');
    let len = t.chars().count();
    (has_digit || non_title_mixed || (has_sym && len >= 4) || len >= 16)
        && mostly_ok(
            t,
            |c| is_tok_char(c) || matches!(c, '.' | '+' | '/' | '='),
            3,
            4,
        )
}

fn looks_like_jwt_continuation(w: &Word) -> bool {
    let t = w
        .text
        .trim_start_matches(is_edge_trim)
        .trim_end_matches(|c| is_edge_trim(c) && c != '=');
    if t.is_empty()
        || t.contains(' ')
        || t.contains(':')
        || t.contains('/')
        || t.trim_end_matches('=').contains('=')
    {
        return false;
    }
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    let has_alpha = t.chars().any(|c| c.is_ascii_alphabetic());
    let has_upper = t.chars().any(|c| c.is_ascii_uppercase());
    let has_lower = t.chars().any(|c| c.is_ascii_lowercase());
    if t.starts_with("--") && !has_digit && !has_upper {
        return false;
    }
    let len = t.chars().count();
    if len > 6 && !has_alpha {
        return false;
    }
    let non_title_mixed = has_lower && t.chars().skip(1).any(|c| c.is_ascii_uppercase());
    (has_digit || non_title_mixed || len >= 16)
        && mostly_ok(
            t,
            |c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '=' | '|'),
            7,
            8,
        )
}

fn looks_like_hex_continuation(w: &Word) -> bool {
    let t = w.text.trim_matches(is_edge_trim);
    if t.is_empty()
        || t.contains(' ')
        || t.contains(':')
        || t.contains('/')
        || t.contains('-')
        || t.contains('.')
        || t.contains('_')
        || t.contains('=')
    {
        return false;
    }
    let len = t.chars().count();
    if len < 2 {
        return false;
    }
    let bad = t.chars().filter(|c| !c.is_ascii_hexdigit()).count();
    if bad > 3 || bad * 6 > len {
        return false;
    }
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    has_digit || len >= 12
}

fn looks_like_base64_continuation(w: &Word) -> bool {
    let t = w
        .text
        .trim_start_matches(is_edge_trim)
        .trim_end_matches(|c| is_edge_trim(c) && c != '=');
    if t.is_empty()
        || t.contains(' ')
        || t.contains(':')
        || t.contains('.')
        || t.trim_end_matches('=').contains('=')
        || (!t.ends_with('=') && UNIX_PATH_PREFIXES.iter().any(|p| t.starts_with(p)))
        || t.contains("://")
        || t.contains("---")
        || t.contains("___")
    {
        return false;
    }
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    let has_alpha = t.chars().any(|c| c.is_ascii_alphabetic());
    let has_upper = t.chars().any(|c| c.is_ascii_uppercase());
    let has_lower = t.chars().any(|c| c.is_ascii_lowercase());
    if t.starts_with('/') && !(has_digit && has_upper && has_lower) {
        return false;
    }
    if t.starts_with("--") && !has_digit && !has_upper {
        return false;
    }
    let len = t.chars().count();
    if len > 6 && !has_alpha {
        return false;
    }
    let non_title_mixed = has_lower && t.chars().skip(1).any(|c| c.is_ascii_uppercase());
    (has_digit || non_title_mixed || len >= 16)
        && mostly_ok(
            t,
            |c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '-' | '_' | '=' | '|'),
            7,
            8,
        )
}

fn exact_tail_match(w: &Word, remaining: usize) -> bool {
    let t = w.text.trim_matches(is_edge_trim);
    !t.is_empty()
        && !t.contains(' ')
        && !t.contains(':')
        && !t.contains('=')
        && t.chars().count() == remaining
        && mostly_ok(t, is_tok_char, 3, 4)
}

fn is_short_fragment(w: &Word, carry: TokenCarry) -> bool {
    let t = w.text.trim_matches(is_edge_trim);
    let len = t.chars().count();
    if !(1..=3).contains(&len) || t.contains(' ') || t.contains(':') || t.contains('=') {
        return false;
    }
    match carry {
        TokenCarry::Prefixed { .. } => t.chars().all(is_tok_char),
        TokenCarry::Jwt { .. } => t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '|')),
        TokenCarry::Hex { .. } => t.chars().all(|c| c.is_ascii_hexdigit()),
        TokenCarry::Base64 { .. } => t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '-' | '_' | '=' | '|')),
    }
}

fn carry_accepts(
    carry: TokenCarry,
    prev: &Word,
    prev_line_chars: usize,
    next: &Word,
    on_same_line: bool,
) -> bool {
    if ends_with_hard_stop(&prev.text) {
        return false;
    }
    match carry {
        TokenCarry::Prefixed { remaining, exact } => {
            remaining > 0
                && (looks_like_continuation(next) || (exact && exact_tail_match(next, remaining)))
        }
        TokenCarry::Jwt { dots, remaining } => {
            remaining > 0
                && (on_same_line || dots < 2 || prev_line_chars >= 12 || remaining > 657)
                && (next.text.starts_with('.') || looks_like_jwt_continuation(next))
        }
        TokenCarry::Hex { remaining } => remaining > 0 && looks_like_hex_continuation(next),
        TokenCarry::Base64 { remaining } => remaining > 0 && looks_like_base64_continuation(next),
    }
}

fn short_fragment_bridges(
    words: &[Word],
    hit: &[bool],
    i: usize,
    carry: TokenCarry,
    line_chars: usize,
) -> bool {
    if !is_short_fragment(&words[i], carry)
        || i + 1 >= words.len()
        || words[i + 1].w == 0
        || words[i + 1].h == 0
        || ends_with_hard_stop(&words[i].text)
    {
        return false;
    }
    let next_line_chars = line_chars + words[i].text.chars().count();
    if same_line(&words[i], &words[i + 1]) && small_gap(&words[i], &words[i + 1]) {
        (hit[i + 1] && !starts_new_secret_token(&words[i + 1].text, Some(carry)))
            || carry_accepts(carry, &words[i], next_line_chars, &words[i + 1], true)
    } else if next_line_close(&words[i], &words[i + 1]) {
        (hit[i + 1] && !starts_new_secret_token(&words[i + 1].text, Some(carry)))
            || carry_accepts(carry, &words[i], next_line_chars, &words[i + 1], false)
    } else {
        false
    }
}

fn propagate_carry(words: &[Word], hit: &mut [bool]) {
    let n = words.len();
    let mut span_text = String::new();
    let mut carry: Option<TokenCarry> = None;
    let mut line_chars = 0usize;
    for i in 0..n {
        if words[i].w == 0 || words[i].h == 0 {
            carry = None;
            span_text.clear();
            line_chars = 0;
            continue;
        }
        if i > 0 && hit[i - 1] {
            if same_line(&words[i - 1], &words[i]) {
                if small_gap(&words[i - 1], &words[i]) && !ends_with_hard_stop(&words[i - 1].text) {
                    if hit[i] {
                        if carry.is_some() && !starts_new_secret_token(&words[i].text, carry) {
                            span_text.push_str(&words[i].text);
                            line_chars += words[i].text.chars().count();
                            carry = advance_carry(carry, &span_text, &words[i].text);
                        } else {
                            span_text = words[i].text.clone();
                            line_chars = words[i].text.chars().count();
                            carry = token_carry_from(&span_text);
                        }
                    } else if carry.is_some_and(|c| {
                        carry_accepts(c, &words[i - 1], line_chars, &words[i], true)
                            || short_fragment_bridges(words, hit, i, c, line_chars)
                    }) {
                        hit[i] = true;
                        span_text.push_str(&words[i].text);
                        line_chars += words[i].text.chars().count();
                        carry = advance_carry(carry, &span_text, &words[i].text);
                    } else {
                        carry = None;
                        span_text.clear();
                        line_chars = 0;
                    }
                } else if hit[i] {
                    span_text = words[i].text.clone();
                    line_chars = words[i].text.chars().count();
                    carry = token_carry_from(&span_text);
                } else {
                    carry = None;
                    span_text.clear();
                    line_chars = 0;
                }
            } else if next_line_close(&words[i - 1], &words[i]) {
                let had_backslash = words[i - 1].text.ends_with('\\');
                if hit[i] {
                    if carry.is_some() && !starts_new_secret_token(&words[i].text, carry) {
                        if span_text.ends_with('\\') {
                            span_text.pop();
                        }
                        span_text.push_str(&words[i].text);
                        line_chars = words[i].text.chars().count();
                        carry = advance_carry(carry, &span_text, &words[i].text);
                    } else {
                        span_text = words[i].text.clone();
                        line_chars = words[i].text.chars().count();
                        carry = token_carry_from(&span_text);
                    }
                } else if carry.is_some_and(|c| {
                    carry_accepts(c, &words[i - 1], line_chars, &words[i], false)
                        || short_fragment_bridges(words, hit, i, c, 0)
                }) || (had_backslash && looks_like_continuation(&words[i]))
                {
                    hit[i] = true;
                    if span_text.ends_with('\\') {
                        span_text.pop();
                    }
                    span_text.push_str(&words[i].text);
                    line_chars = words[i].text.chars().count();
                    carry = advance_carry(carry, &span_text, &words[i].text);
                } else {
                    carry = None;
                    span_text.clear();
                    line_chars = 0;
                }
            } else if hit[i] {
                span_text = words[i].text.clone();
                line_chars = words[i].text.chars().count();
                carry = token_carry_from(&span_text);
            } else {
                carry = None;
                span_text.clear();
                line_chars = 0;
            }
        } else if hit[i] {
            span_text = words[i].text.clone();
            line_chars = words[i].text.chars().count();
            carry = token_carry_from(&span_text);
        } else {
            carry = None;
            span_text.clear();
            line_chars = 0;
        }
    }
}

fn advance_carry(
    prev_carry: Option<TokenCarry>,
    span_text: &str,
    added: &str,
) -> Option<TokenCarry> {
    if let Some(recomputed) = token_carry_from(span_text) {
        return Some(recomputed);
    }
    match prev_carry {
        Some(TokenCarry::Hex { remaining }) => remaining
            .checked_sub(added.chars().count())
            .filter(|&r| r > 0)
            .map(|r| TokenCarry::Hex { remaining: r }),
        Some(TokenCarry::Base64 { remaining }) => {
            if added
                .trim_end_matches(|c| is_edge_trim(c) && c != '=')
                .ends_with('=')
            {
                None
            } else {
                remaining
                    .checked_sub(added.chars().count())
                    .filter(|&r| r > 0)
                    .map(|r| TokenCarry::Base64 { remaining: r })
            }
        }
        _ => None,
    }
}

fn to_box(w: &Word) -> RedactBox {
    RedactBox {
        x: w.x,
        y: w.y,
        w: w.w,
        h: w.h,
    }
}

/// Bounding boxes of every word (including OCR-split same-line spans and
/// multi-line wrapped continuations) matching a secret token shape.
pub fn shape_matches(words: &[Word]) -> Vec<RedactBox> {
    let n = words.len();
    let mut hit = vec![false; n];

    // 1. Single-word hits.
    for (i, w) in words.iter().enumerate() {
        if w.w > 0 && w.h > 0 && looks_like_secret(&w.text) {
            hit[i] = true;
        }
    }

    // 2. Same-line split tokens (2 or 3 adjacent words with a small gap).
    for len in [2usize, 3usize] {
        if n < len {
            continue;
        }
        for i in 0..=n - len {
            if (i..i + len).any(|j| words[j].w == 0 || words[j].h == 0 || is_uuid(&words[j].text))
                || (i..i + len).all(|j| hit[j])
            {
                continue;
            }
            if hit[i]
                || ((i..i + len).any(|j| hit[j]) && !is_incomplete_secret_head(&words[i].text))
            {
                continue;
            }
            let adjacent = (i..i + len - 1).all(|j| {
                same_line(&words[j], &words[j + 1]) && small_gap(&words[j], &words[j + 1])
            });
            if !adjacent {
                continue;
            }
            let joined: String = words[i..i + len].iter().map(|w| w.text.as_str()).collect();
            if looks_like_secret(&joined) {
                for h in &mut hit[i..i + len] {
                    *h = true;
                }
            }
        }
    }

    // 3. Propagate active carries before cross-line pair joining so wrapped
    // tails are claimed before they can pair with following prose (e.g. `Finished`).
    propagate_carry(words, &mut hit);

    // 4. Cross-line 2-word pairs (including an unhit incomplete head before an
    // already-hit middle line such as a 40-column RS256 JWT header line).
    let mut pair_added = false;
    for i in 0..n.saturating_sub(1) {
        let a = &words[i];
        let b = &words[i + 1];
        if a.w == 0
            || a.h == 0
            || b.w == 0
            || b.h == 0
            || !next_line_close(a, b)
            || is_uuid(&a.text)
            || is_uuid(&b.text)
        {
            continue;
        }
        let head = a.text.trim_end_matches('\\');
        if !hit[i] && !hit[i + 1] {
            let b_ok = (has_known_prefix(head)
                && mostly_ok(b.text.trim_matches(is_edge_trim), is_tok_char, 3, 4))
                || b.text.starts_with('.')
                || looks_like_continuation(b);
            if b_ok {
                let joined = format!("{head}{}", b.text);
                if looks_like_secret(&joined) {
                    hit[i] = true;
                    hit[i + 1] = true;
                    pair_added = true;
                }
            }
        } else if !hit[i] && hit[i + 1] && is_incomplete_secret_head(head) {
            let joined = format!("{head}{}", b.text);
            if looks_like_secret(&joined) {
                hit[i] = true;
                pair_added = true;
            }
        }
    }

    if pair_added {
        propagate_carry(words, &mut hit);
    }

    let mut out = BTreeSet::new();
    for (i, &matched) in hit.iter().enumerate() {
        if matched && words[i].w > 0 && words[i].h > 0 {
            out.insert(to_box(&words[i]));
        }
    }
    out.into_iter().collect()
}

/// Reconstructs tidied text from OCR `words`, replacing any word covered by
/// `boxes` or [`shape_matches`] with `[redacted]`.
pub fn mask_words(words: &[Word], boxes: &[RedactBox]) -> String {
    let blocked: BTreeSet<RedactBox> = boxes.iter().copied().chain(shape_matches(words)).collect();
    let mut text = String::new();
    let mut last_par: Option<(u32, u32)> = None;
    let mut last_line: Option<(u32, u32, u32)> = None;
    for w in words {
        let par_key = (w.block, w.par);
        let line_key = (w.block, w.par, w.line);
        if !text.is_empty() {
            if last_par.is_some_and(|p| p != par_key) {
                text.push_str("\n\n");
            } else if last_line.is_some_and(|l| l != line_key) {
                text.push('\n');
            } else {
                text.push(' ');
            }
        }
        last_par = Some(par_key);
        last_line = Some(line_key);
        if w.w > 0 && w.h > 0 && blocked.contains(&to_box(w)) {
            text.push_str("[redacted]");
        } else {
            text.push_str(&w.text);
        }
    }
    crate::ocr::tidy(&text)
}

/// Fallback masker for indexed text rows that lack word bounding boxes.
pub fn mask_text(text: &str) -> String {
    let mut out = String::new();
    for (li, line) in text.lines().enumerate() {
        if li > 0 {
            out.push('\n');
        }
        for (wi, tok) in line.split_whitespace().enumerate() {
            if wi > 0 {
                out.push(' ');
            }
            if looks_like_secret(tok) {
                out.push_str("[redacted]");
            } else {
                out.push_str(tok);
            }
        }
    }
    crate::ocr::tidy(&out)
}

/// Builds deduplicated keyed HMAC-SHA256 digests of confusable-folded raw and
/// split candidate tokens (plus split/wrapped pairs) for optional `broker`
/// matching, without dropping digests past 2048. Callers send the result in
/// batches of [`MAX_BROKER_BATCH`].
pub fn broker_digests(
    words: &[Word],
    key: &[u8],
    min_len: usize,
) -> (Vec<String>, Vec<Vec<usize>>) {
    let floor = min_len.max(FLOOR_BROKER_LEN);
    let mut digests = Vec::new();
    let mut map: Vec<Vec<usize>> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();

    let mut add = |text: &str, idxs: &[usize]| {
        let folded = fold_confusables(text);
        if folded.len() < floor {
            return;
        }
        let digest = hex_encode(&hmac_sha256(key, folded.as_bytes()));
        if let Some(&di) = seen.get(&digest) {
            for &wi in idxs {
                if !map[di].contains(&wi) {
                    map[di].push(wi);
                }
            }
        } else {
            let di = digests.len();
            seen.insert(digest.clone(), di);
            digests.push(digest);
            map.push(idxs.to_vec());
        }
    };

    for (wi, w) in words.iter().enumerate() {
        // Raw word and raw RHS preserve trailing punctuation (e.g. `!`, `.`, `)`).
        add(&w.text, &[wi]);
        if let Some((_, rhs)) = w.text.split_once('=') {
            add(rhs, &[wi]);
        }
        for cand in candidates(&w.text) {
            add(cand, &[wi]);
            for part in cand.split('/') {
                add(part, &[wi]);
            }
        }
    }

    for i in 0..words.len().saturating_sub(1) {
        let a = &words[i];
        let b = &words[i + 1];
        if (same_line(a, b) && small_gap(a, b)) || next_line_close(a, b) {
            let joined = format!("{}{}", a.text.trim_end_matches('\\'), b.text);
            add(&joined, &[i, i + 1]);
            if let Some((_, rhs)) = joined.split_once('=') {
                add(rhs, &[i, i + 1]);
            }
        }
    }

    (digests, map)
}

/// Combines and deduplicates redaction boxes deterministically.
pub fn merge_boxes(existing: &[RedactBox], extra: &[RedactBox]) -> Vec<RedactBox> {
    let mut set = BTreeSet::new();
    for &b in existing.iter().chain(extra.iter()) {
        if b.w > 0 && b.h > 0 {
            set.insert(b);
        }
    }
    set.into_iter().collect()
}

/// Shifts and clips redaction boxes into `crop`'s coordinate space, dropping
/// boxes that fall completely outside `crop`.
pub fn shift_boxes(boxes: &[RedactBox], crop: &crate::geom::Rect) -> Vec<RedactBox> {
    if crop.is_empty() {
        return vec![];
    }
    let cx0 = i64::from(crop.x);
    let cy0 = i64::from(crop.y);
    let cx1 = i64::from(crop.right());
    let cy1 = i64::from(crop.bottom());
    let mut out = Vec::new();
    for b in boxes {
        let bx0 = i64::from(b.x);
        let by0 = i64::from(b.y);
        let bx1 = bx0 + i64::from(b.w);
        let by1 = by0 + i64::from(b.h);
        let ix0 = bx0.max(cx0);
        let iy0 = by0.max(cy0);
        let ix1 = bx1.min(cx1);
        let iy1 = by1.min(cy1);
        if ix1 > ix0 && iy1 > iy0 {
            out.push(RedactBox {
                x: (ix0 - cx0) as u32,
                y: (iy0 - cy0) as u32,
                w: (ix1 - ix0) as u32,
                h: (iy1 - iy0) as u32,
            });
        }
    }
    out
}

/// Fills every box (expanded by [`PAD`] and clamped to the image) with solid
/// [`FILL`].
pub fn paint(img: &mut Image, boxes: &[RedactBox]) {
    let w = img.width;
    let h = img.height;
    let (fr, fg, fb) = FILL;
    for b in boxes {
        if b.w == 0 || b.h == 0 {
            continue;
        }
        let x0 = b.x.saturating_sub(PAD).min(w);
        let y0 = b.y.saturating_sub(PAD).min(h);
        let x1 = b.x.saturating_add(b.w).saturating_add(PAD).min(w);
        let y1 = b.y.saturating_add(b.h).saturating_add(PAD).min(h);
        for y in y0..y1 {
            let row = (y as usize) * (w as usize) * 3;
            for x in x0..x1 {
                let i = row + (x as usize) * 3;
                img.rgb[i] = fr;
                img.rgb[i + 1] = fg;
                img.rgb[i + 2] = fb;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, x: u32, y: u32, w: u32, h: u32, line: u32) -> Word {
        Word {
            text: text.into(),
            x,
            y,
            w,
            h,
            block: 1,
            par: 1,
            line,
        }
    }

    #[test]
    fn crypto_matches_standard_vectors() {
        assert_eq!(
            hex_encode(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_encode(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex_encode(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex_encode(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(hex_decode("00aF7b").unwrap(), vec![0x00, 0xaf, 0x7b]);
        assert!(hex_decode("abc").is_none());
        assert!(hex_decode("zz").is_none());
    }

    #[test]
    fn confusables_match_broker_v1() {
        assert_eq!(fold_confusables("O1lI|rn"), "01111m");
        assert_eq!(fold_confusables("secret-rn0"), "secret-m0");
        assert_eq!(fold_confusables("plain"), "p1ain");
    }

    #[test]
    fn detects_secret_token_shapes_and_ocr_glitches() {
        for secret in [
            "ghp_1234567890abcdefghijklmnopqrstuvwx12",
            "ghp_1234567890hDpGbéaEuIOoKi12345678",
            "ghp_1234567890hDpGéaEuIBoKi12345678",
            "|ghp_1234567890abcdefghijklmnopqrstuvwx12|",
            "$ghp_1234567890abcdefghijklmnopqrstuvwx12\\",
            "export GH_TOKEN=ghp_1234567890abcdefghijklmnopqrstuvwx12",
            "\"github_pat_11AAABBBCCC0123456789_abcdefghijklmnop\"",
            "glpat-abcdef0123456789_-xy",
            "sk-ant-api03-1234567890abcdefghij",
            "sk-ant-api®3-Vb8K9mNpQrStUvWx1234",
            "sk-proj-1234567890ABCDEFGHIJ",
            concat!("sk_live_", "51AbCdEfGhIjKlMnOpQrStUv"),
            "xoxb-1234567890-1234567890-abcdef",
            "x0xb-1234567890-abcdefghij",
            "Xoxb-1234567890-1234567890-abcdef12",
            "x0xbh-1234567890-1234567890-abcdef12",
            "Xx0xb-1234567890-1234567890-abcdef12",
            "Xxoxb-1234567890-1234567890-abcdef12",
            "xoxp-1234567890-abcdefghij",
            "xoxa-1234567890-abcdefghij",
            "ghp_12345|7890abcdefghij123456",
            "ghp_12345)7890abcdefghij123456",
            "AKIAIOSFODNN7EXAMPLE",
            "AKlAIOSFODNN7EXAMPLE",
            "AKIATOSFODNN7EXAMPLE",
            "AKTAIOSFODNN7EXAMPLE",
            "AKIAIOSF|DNN7EXAMPLE",
            "AKIAIOSFODNN7EXAMPLE|col",
            "AIzaSyDaGmWKa4JsXZ-HjGw7ISLn_3namBGewQe",
            "AlzaSyDaGmWKa4JsXZ-HjGw7ISLn_3namBGewQe",
            "ATzaSyDaGmWKa4JsXZ-HjGw7ISLn_3namBGewQe",
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "9f86d081884c7d65éa2feaa0c55ad%15a3bf4f1b",
            "AWS_SECRET=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "TOKEN=Ab3dEf9hIj2kLm5nOp8qRs1tUv4wXy7z==",
            "TOKEN=438b7hdoZ5pgHNINOX9wjWRFOKTuJ@IZRhBKihF5gAg=",
            "API_KEY=b5tjd6rJ2npqLMUb+11jgdhX6Ixr@WsXLpflQzTTvkEU=",
            "aQfcwDXHCO72sJEp1X3k@4BLKKPY8RwclvzIQrfa",
            "K=jr3AvImm//A9VimHPywfwV4AcFuBJShyVtXUXUU4wys=",
            "zAHs9J0JVquPaBs1234567890AbCdEfGhIjKlMnOpQrStUvWxYz0123456789__HxXABORW",
            "AWS_SECRET_ACCESS_KEY=p8iKan2/lsai73k91NlXVu4MxeHhoUtl0Kbp2Tc/",
            "KEY=/kJzQGKG/4RVm+o3DMbzZETEUBmfncUpV3clzEXvF4Q=",
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.qu2Y%Y8i",
        ] {
            assert!(looks_like_secret(secret), "missed secret: {secret}");
        }
        for benign in [
            "hello",
            "export",
            "crates/lineside-core/src/redact.rs",
            "foo/bar/baz/qux/quux/corge/grault/garply",
            "550e8400-e29b-41d4-a716-446655440000",
            "some_very_long_snake_case_identifier_name_here",
            "some-very-long-kebab-case-identifier-name-here",
            "SomeVeryLongCamelCaseTypeNameInRustCode",
            "0000000000000000000000000000000000000000",
            "1111111111111111111111111111111111111111",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "sk-very-long-lowercase-css-class-name-value",
            "/dev/disk/by-id/nvme-Samsung_SSD_990_PRO_2TB_S6Z2",
            "FindActiveAura<FrostEncrust3D>(vfxParent,",
        ] {
            assert!(!looks_like_secret(benign), "false positive: {benign}");
        }
    }

    #[test]
    fn matches_split_and_wrapped_tokens_without_boxing_next_line_prose() {
        // Same-line split tokens (Noto Sans Mono 13 pt case).
        let split_ant = vec![
            word("sk-ant", 10, 10, 40, 12, 1),
            word("-ap103-Vb8K9mNpQrStUvWx", 52, 10, 150, 12, 1),
        ];
        assert_eq!(shape_matches(&split_ant).len(), 2);

        let split_proj = vec![
            word("sk-proj", 10, 30, 45, 12, 2),
            word("-Qu3Rt7yUiOpAsDfGhJkLz", 57, 30, 150, 12, 2),
        ];
        assert_eq!(shape_matches(&split_proj).len(), 2);

        // Wrapped token where first line alone is too short (<16 tail chars).
        let wrapped_short = vec![
            word("ghp_1234567890", 10, 10, 120, 12, 1),
            word("abcdefghijklmnopqrstuvwx12", 10, 24, 180, 12, 2),
        ];
        assert_eq!(shape_matches(&wrapped_short).len(), 2);

        // Wrapped tail after a 24-char ghp_ prefix on line 1 is also boxed.
        let wrapped_mid = vec![
            word("ghp_1234567890abcdefghij", 10, 10, 180, 12, 1),
            word("klmnopqrstuvwx12", 10, 24, 120, 12, 2),
        ];
        assert_eq!(shape_matches(&wrapped_mid).len(), 2);

        // Complete 36-char ghp_ token followed by ordinary lowercase prose: keep prose.
        let complete_plus_prose = vec![
            word("ghp_1234567890abcdefghijklmnopqrstuv", 10, 10, 240, 12, 1),
            word("hello", 10, 24, 40, 12, 2),
        ];
        assert_eq!(
            shape_matches(&complete_plus_prose),
            vec![RedactBox {
                x: 10,
                y: 10,
                w: 240,
                h: 12
            }]
        );

        // Real-render same-line splits where piece 1 already matched alone.
        for (a, b) in [
            ("ghp_1234567890abcdefghij", "jSUNPjcO1"),
            ("sk-ant-api03-1234567890ab", "Fb7-kQHn-3-yPbTLKGFkrd"),
            ("xoxb-1234567890-1234567890", "EGPZXxj00zW"),
        ] {
            let split = vec![word(a, 10, 10, 180, 12, 1), word(b, 194, 10, 120, 12, 1)];
            assert_eq!(shape_matches(&split).len(), 2, "missed tail {b} after {a}");
        }

        // 3-line wrapped github_pat_ boxes all 3 lines and leaves line 4 prose alone.
        let wrapped_pat = vec![
            word("github_pat_11AAABBBCCC0123456789_abcd", 10, 10, 240, 12, 1),
            word("efghijklmnopqrstuvwxyz01234567", 10, 24, 210, 12, 2),
            word("89012345678901234567890", 10, 38, 170, 12, 3),
            word("hello", 10, 52, 40, 12, 4),
        ];
        assert_eq!(shape_matches(&wrapped_pat).len(), 3);

        // 2-line sk-ant- with >= 48 tail chars on line 1 still boxes line 2.
        let wrapped_ant = vec![
            word(
                "sk-ant-api03-0123456789abcdefghijklmnopqrstuvwxyz0123456789",
                10,
                10,
                320,
                12,
                1,
            ),
            word("ABCDEFGH1234567890ijkl", 10, 24, 150, 12, 2),
        ];
        assert_eq!(shape_matches(&wrapped_ant).len(), 2);

        // 2-line JWT wrapping mid-payload and mid-signature without a leading dot.
        let jwt_mid_payload = vec![
            word(
                "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM",
                10,
                10,
                280,
                12,
                1,
            ),
            word("0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N", 10, 24, 210, 12, 2),
        ];
        assert_eq!(shape_matches(&jwt_mid_payload).len(), 2);

        let jwt_mid_sig = vec![
            word(
                "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3",
                10,
                10,
                360,
                12,
                1,
            ),
            word("jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U", 10, 24, 210, 12, 2),
        ];
        assert_eq!(shape_matches(&jwt_mid_sig).len(), 2);

        // Complete JWT followed by Title-Case word or assignment keeps line 2 unboxed.
        let jwt_plus_done = vec![
            word(
                "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
                10,
                10,
                420,
                12,
                1,
            ),
            word("Done", 10, 24, 36, 12, 2),
            word("FOO=bar", 10, 38, 60, 12, 3),
        ];
        assert_eq!(shape_matches(&jwt_plus_done).len(), 1);

        // R1: 40-col wrapped 93-char github_pat_ whose middle line is a valid
        // long base64 chunk keeps its carry and boxes line 3.
        let pat_40 = vec![
            word(
                "github_pat_11AAABBBCCC0123456789_aBcDeFg",
                10,
                10,
                280,
                12,
                1,
            ),
            word(
                "HiJkLmNoPqRsTuVwXyZ0123456789AbCdEfGhIjK",
                10,
                24,
                280,
                12,
                2,
            ),
            word("Hx6kwXoIIXGvO", 10, 38, 100, 12, 3),
        ];
        assert_eq!(shape_matches(&pat_40).len(), 3);

        // R1: 40-col and 80-col wrapped 164-char sk-proj- ending in wb8D.
        let sk_proj_40 = vec![
            word(
                "sk-proj-AbCdEfGhIjKlMnOpQrStUvWxYz012345",
                10,
                10,
                280,
                12,
                1,
            ),
            word(
                "6789aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789",
                10,
                24,
                280,
                12,
                2,
            ),
            word(
                "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789aBcD",
                10,
                38,
                280,
                12,
                3,
            ),
            word(
                "eFgHiJkLmNoPqRsTuVwXyZ0123456789AbCdEfGh",
                10,
                52,
                280,
                12,
                4,
            ),
            word("wb8D", 10, 66, 36, 12, 5),
        ];
        assert_eq!(shape_matches(&sk_proj_40).len(), 5);

        let sk_proj_80 = vec![
            word(
                "sk-proj-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789",
                10,
                10,
                560,
                12,
                1,
            ),
            word(
                "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789AbCdEfGh",
                10,
                24,
                560,
                12,
                2,
            ),
            word("wb8D", 10, 38, 36, 12, 3),
        ];
        assert_eq!(shape_matches(&sk_proj_80).len(), 3);

        // R1: 40-col RS256 JWT whose line 1 ends with `.eyJ`.
        let jwt_40 = vec![
            word(
                "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJ",
                10,
                10,
                280,
                12,
                1,
            ),
            word(
                "zdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4",
                10,
                24,
                280,
                12,
                2,
            ),
            word(
                "gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJ",
                10,
                38,
                280,
                12,
                3,
            ),
            word(
                "SMMeKKF2QT4fwpMeJf36POk6yJV_adQssw5cABCD",
                10,
                52,
                280,
                12,
                4,
            ),
            word("I6GKFSufrdZS1B", 10, 66, 100, 12, 5),
        ];
        assert_eq!(shape_matches(&jwt_40).len(), 5);

        // R1: 80-col RS256 JWT with OCR split words and `®` glitch.
        let jwt_80_ocr = vec![
            word(
                "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4",
                10,
                10,
                520,
                12,
                1,
            ),
            word("pWLuqIA1id6Vw5DALB5HABB4GiI", 534, 10, 180, 12, 1),
            word(
                "gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c1234",
                10,
                24,
                520,
                12,
                2,
            ),
            word(
                "vJIDCTbyvHNsG9ehBYodgfqre5X1rWi®B26RO8qzj",
                10,
                38,
                300,
                12,
                3,
            ),
            word("I6GKFSufrdZS1B", 314, 38, 100, 12, 3),
        ];
        assert_eq!(shape_matches(&jwt_80_ocr).len(), 5);

        // R2: Wrapped 64-char hex and base64 secrets box line 2.
        let hex_wrap = vec![
            word(
                "SECRET=9f86d081884c7d659a2feaa0c55ad015a3bf4f1b",
                10,
                10,
                320,
                12,
                1,
            ),
            word("2b0b822cd15d6c15b0f00a08", 10, 24, 170, 12, 2),
        ];
        assert_eq!(shape_matches(&hex_wrap).len(), 2);

        let b64_wrap = vec![
            word(
                "AWS_SECRET=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXA",
                10,
                10,
                320,
                12,
                1,
            ),
            word("MPLEKEYab12", 10, 24, 90, 12, 2),
        ];
        assert_eq!(shape_matches(&b64_wrap).len(), 2);

        // R4: Complete tokens do not swallow following git log words, paths or timestamps.
        let git_log = vec![
            word(
                "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
                10,
                10,
                360,
                12,
                1,
            ),
            word("fix-the-thing", 374, 10, 90, 12, 1),
            word("v1.2.3", 468, 10, 42, 12, 1),
            word("2026-12-01", 514, 10, 70, 12, 1),
            word("done", 588, 10, 30, 12, 1),
        ];
        assert_eq!(shape_matches(&git_log).len(), 1);

        let complete_ghp_line = vec![
            word(
                "ghp_1234567890abcdefghijklmnopqrstuvwxyz",
                10,
                10,
                260,
                12,
                1,
            ),
            word("us-east-1", 274, 10, 64, 12, 1),
            word("src/main.rs:42", 342, 10, 96, 12, 1),
        ];
        assert_eq!(shape_matches(&complete_ghp_line).len(), 1);

        let jwt_plus_log = vec![
            word(
                "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
                10,
                10,
                420,
                12,
                1,
            ),
            word("2026-12-26", 10, 24, 70, 12, 2),
            word("12:00:01", 84, 24, 56, 12, 2),
            word("server-start", 144, 24, 80, 12, 2),
            word("src/main.rs", 10, 38, 76, 12, 3),
        ];
        assert_eq!(shape_matches(&jwt_plus_log).len(), 1);

        // F1: Wrapped base64 with an OCR `@` glitch on line 1 still boxes both lines.
        let b64_glitch_wrap = vec![
            word("TOKEN=438b7hdoZ5pgHNINOX9wjWRFOKTuJ@IZ", 10, 10, 280, 12, 1),
            word("RhBKihF5gAg=", 10, 24, 96, 12, 2),
        ];
        assert_eq!(shape_matches(&b64_glitch_wrap).len(), 2);

        // F2: RS256 80-col split line ending with 9-char `_o0i2peJ9` still boxes
        // the next `é`-glitched 80-char line and final chunk.
        let jwt_short_end = vec![
            word(
                "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.wObenSSJTE",
                10,
                10,
                520,
                12,
                1,
            ),
            word("_o0i2peJ9", 534, 10, 72, 12, 1),
            word(
                "yHINmfx2Di_LUJGéaJFob6HDXxnjINXOb8661234567890AbCdEfGhIjKlMnOpQrStUvWxYz0123",
                10,
                24,
                520,
                12,
                2,
            ),
            word("0BGx6-5ypa_so_ZX7p1CQQ", 10, 38, 180, 12, 3),
        ];
        assert_eq!(shape_matches(&jwt_short_end).len(), 4);

        // F2: Split `ey` + `zdWIi...` and `__HxXABORW` signature line stay boxed.
        let jwt_split_ey = vec![
            word("eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.", 10, 10, 280, 12, 1),
            word("ey", 294, 10, 20, 12, 1),
            word(
                "zdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4ifQ.zAHs9J0JVquPaBs123456__HxXABORW",
                318,
                10,
                460,
                12,
                1,
            ),
        ];
        assert_eq!(shape_matches(&jwt_split_ey).len(), 3);

        // F3: Fixed-length shapes accept exact-remaining short tails.
        let aiza_short = vec![
            word("AIzaSyDaGmWKa4JsXZ-HjGw7ISLn_3namB", 10, 10, 240, 12, 1),
            word("ijcpg", 10, 24, 40, 12, 2),
        ];
        assert_eq!(shape_matches(&aiza_short).len(), 2);

        let ghp_short_upper = vec![
            word("ghp_1234567890abcdefghijklmnopqrstuvw", 10, 10, 250, 12, 1),
            word("JAA", 10, 24, 28, 12, 2),
        ];
        assert_eq!(shape_matches(&ghp_short_upper).len(), 2);

        let ghp_short_lower = vec![
            word("ghp_1234567890abcdefghijklmnopqrstuv", 10, 10, 240, 12, 1),
            word("bccc", 10, 24, 34, 12, 2),
        ];
        assert_eq!(shape_matches(&ghp_short_lower).len(), 2);

        // F4: Wrapped hex claims its 30-char tail before pair joining sees `Finished`.
        let hex_plus_finished = vec![
            word("9f86d081884c7d659a2feaa0c55ad015a3", 10, 10, 240, 12, 1),
            word("bf4f1b2b0b822cd15d6c15b0f00a08", 10, 24, 210, 12, 2),
            word("Finished", 10, 38, 60, 12, 3),
        ];
        assert_eq!(shape_matches(&hex_plus_finished).len(), 2);

        // Probe regression: JB Mono 40-col JWT where payload `eyJ` reads as `eyd`.
        let jwt_eyd = vec![
            word(
                "eyJhbGci0iJIUzIINiIsInRScCI6IkpXVCJD.eyd",
                10,
                10,
                280,
                12,
                1,
            ),
            word(
                "I0WxMdWhmVDV5VyJ9.LEC92rFqOwJQrd4PiD9R50",
                10,
                24,
                280,
                12,
                2,
            ),
            word("TIaQKAACRmCQjLroBGnWAY", 10, 38, 170, 12, 3),
        ];
        assert_eq!(shape_matches(&jwt_eyd).len(), 3);

        // Probe regression: JB Mono 40-col hex tail with 3 OCR glitches + `Finished`.
        let hex_glitched_tail = vec![
            word(
                "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b",
                10,
                10,
                280,
                12,
                1,
            ),
            word("f3edb65b3cha716d0583%ebl", 10, 24, 170, 12, 2),
            word("Finished", 10, 38, 60, 12, 3),
        ];
        assert_eq!(shape_matches(&hex_glitched_tail).len(), 2);

        // 64-char hex with 5 OCR glitches still matches.
        assert!(looks_like_secret(
            "9f86h081884%7d659a2leaa0c55hd015a3bf4f1b2b0b822cd15d6c15%0f00a08"
        ));

        // G1: Wrapped base64 tail starting with `/` stays boxed.
        let b64_edge_slash_wrap = vec![
            word("KEY=kJzQGKG/4RVm+o3DMbzZETEUBmfncUpV", 10, 10, 260, 12, 1),
            word("/UjtnSk2/NWdlQ==", 10, 24, 130, 12, 2),
        ];
        assert_eq!(shape_matches(&b64_edge_slash_wrap).len(), 2);

        // G2: Capitalized words adjacent to UUIDs do not box either word.
        let uuid_same_line = vec![
            word("Session", 10, 10, 50, 12, 1),
            word("550e8400-e29b-41d4-a716-446655440000", 64, 10, 260, 12, 1),
            word("opened", 328, 10, 48, 12, 1),
        ];
        assert!(shape_matches(&uuid_same_line).is_empty());

        let uuid_cross_line = vec![
            word("Request", 10, 10, 50, 12, 1),
            word("550e8400-e29b-41d4-a716-446655440000", 10, 24, 260, 12, 2),
        ];
        assert!(shape_matches(&uuid_cross_line).is_empty());

        // G3: Joined code identifier call does not trigger base64.
        let code_join = vec![
            word("foo_bar", 10, 10, 50, 12, 1),
            word("create_user(firstName,lastName,email2)", 10, 24, 260, 12, 2),
        ];
        assert!(shape_matches(&code_join).is_empty());
    }

    #[test]
    fn masks_secret_words_and_text() {
        let broker_word = word("TOKEN=secretvalue", 10, 26, 90, 12, 2);
        let words = vec![
            word(
                "ghp_1234567890abcdefghijklmnopqrstuvwx12",
                10,
                10,
                180,
                12,
                1,
            ),
            broker_word.clone(),
            word("hello", 10, 42, 40, 12, 3),
        ];
        let masked = mask_words(&words, &[to_box(&broker_word)]);
        assert_eq!(masked, "[redacted]\n[redacted]\nhello");

        let fallback = mask_text("export ghp_1234567890abcdefghijklmnopqrstuvwx12\nhello");
        assert_eq!(fallback, "export [redacted]\nhello");
    }

    #[test]
    fn broker_digests_include_raw_punctuation_and_fold_confusables() {
        let words = vec![
            word("KEY=O1rn_secret", 10, 20, 80, 12, 1),
            word("PASS=mysecretpass!", 10, 40, 120, 12, 2),
            word("short", 100, 20, 30, 12, 1),
        ];
        let key = b"per-boot-test-key";
        let (digests, map) = broker_digests(&words, key, 8);
        let want_folded = hex_encode(&hmac_sha256(key, b"01m_secret"));
        let idx = digests
            .iter()
            .position(|d| d == &want_folded)
            .expect("folded RHS");
        assert_eq!(map[idx], vec![0]);

        let want_raw_punct = hex_encode(&hmac_sha256(key, b"mysecretpass!"));
        let idx2 = digests
            .iter()
            .position(|d| d == &want_raw_punct)
            .expect("raw RHS preserving trailing !");
        assert_eq!(map[idx2], vec![1]);

        assert!(
            digests
                .iter()
                .all(|d| d != &hex_encode(&hmac_sha256(key, b"short")))
        );
    }

    #[test]
    fn paint_fills_padded_boxes_solid_black() {
        let mut img = Image {
            width: 20,
            height: 20,
            rgb: vec![128; 20 * 20 * 3],
        };
        paint(
            &mut img,
            &[RedactBox {
                x: 5,
                y: 5,
                w: 4,
                h: 3,
            }],
        );
        assert_eq!(img.pixel(5, 5), Some(FILL));
        assert_eq!(img.pixel(2, 2), Some(FILL));
        assert_eq!(img.pixel(11, 10), Some(FILL));
        assert_eq!(img.pixel(1, 5), Some((128, 128, 128)));
        assert_eq!(img.pixel(12, 5), Some((128, 128, 128)));
        assert_eq!(img.pixel(5, 11), Some((128, 128, 128)));
    }

    #[test]
    fn boxes_tag_tracks_mtime_and_boxes() {
        let a = [RedactBox {
            x: 1,
            y: 2,
            w: 3,
            h: 4,
        }];
        let b = [RedactBox {
            x: 1,
            y: 2,
            w: 5,
            h: 4,
        }];
        assert_eq!(boxes_tag(100, &a).len(), 16);
        assert_ne!(boxes_tag(100, &a), boxes_tag(101, &a));
        assert_ne!(boxes_tag(100, &a), boxes_tag(100, &b));
    }

    #[test]
    fn shift_boxes_shifts_and_clips_across_crops() {
        let box_a = RedactBox {
            x: 10,
            y: 10,
            w: 80,
            h: 20,
        };
        let box_b = RedactBox {
            x: 120,
            y: 40,
            w: 40,
            h: 20,
        };
        let existing = [box_a, box_b];

        // Shift, clip partial overlap, and drop out-of-bounds boxes.
        let crop = crate::geom::Rect::new(100, 50, 50, 40);
        let shifted = shift_boxes(&existing, &crop);
        assert_eq!(
            shifted,
            vec![RedactBox {
                x: 20,
                y: 0,
                w: 30,
                h: 10,
            }]
        );
        assert!(shift_boxes(&existing, &crate::geom::Rect::new(0, 0, 0, 10)).is_empty());
    }
}
