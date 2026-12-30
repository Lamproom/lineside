//! Optional client for Signal Box (`credential-broker`)'s keyed-digest
//! secret-matching socket. Speaks broker's `v1` `digest_key` / `match_digests`
//! protocol (`key_id`, `fold == "v1"`, `live`, batched at 4096 digests, single
//! retry on `stale_key`). Never logs keys, digests or secret names, and falls
//! back silently to no matches when broker is absent, stopped, too old or
//! has nothing granted. One that says it is live and then does not answer
//! is an error: the shot may show a secret nobody checked for.

use anyhow::{Result, bail};
use lineside_core::ocr::Word;
use lineside_core::paths;
use lineside_core::redact::{self, RedactBox};
use serde_json::json;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REPLY: u64 = 4 * 1024 * 1024;
const FOLD_VERSION: &str = "v1";

enum CallResult {
    Ok(serde_json::Value),
    Err(String),
    Io,
}

fn call(sock: &Path, req: &serde_json::Value) -> CallResult {
    let Ok(mut s) = UnixStream::connect(sock) else {
        return CallResult::Io;
    };
    let _ = s.set_read_timeout(Some(TIMEOUT));
    let _ = s.set_write_timeout(Some(TIMEOUT));
    let Ok(mut line) = serde_json::to_string(req) else {
        return CallResult::Io;
    };
    line.push('\n');
    if s.write_all(line.as_bytes()).is_err() {
        return CallResult::Io;
    }
    let mut reply = String::new();
    if BufReader::new(s.take(MAX_REPLY))
        .read_line(&mut reply)
        .is_err()
    {
        return CallResult::Io;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&reply) else {
        return CallResult::Io;
    };
    if let Some(err) = v.get("error").and_then(serde_json::Value::as_str) {
        return CallResult::Err(err.to_string());
    }
    if !v.get("error").is_none_or(serde_json::Value::is_null) {
        return CallResult::Err("error".into());
    }
    CallResult::Ok(v)
}

struct MatchKey {
    key: Vec<u8>,
    key_id: String,
    min_len: usize,
}

fn fetch_key(sock: &Path) -> Option<MatchKey> {
    let CallResult::Ok(v) = call(sock, &json!({"op": "digest_key"})) else {
        return None;
    };
    if v.get("live").and_then(serde_json::Value::as_bool) == Some(false) {
        return None;
    }
    if let Some(fold) = v.get("fold").and_then(serde_json::Value::as_str)
        && fold != FOLD_VERSION
    {
        return None;
    }
    let key_hex = v.get("key").and_then(serde_json::Value::as_str)?;
    let key = redact::hex_decode(key_hex)?;
    if key.len() < 16 {
        return None;
    }
    let key_id = v
        .get("key_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let min_len = v
        .get("min_len")
        .and_then(serde_json::Value::as_u64)
        .map(|n| (n as usize).max(redact::FLOOR_BROKER_LEN))
        .unwrap_or(redact::MIN_BROKER_LEN);
    Some(MatchKey {
        key,
        key_id,
        min_len,
    })
}

/// Matches `words` against broker's granted private secrets via `sock`.
pub fn match_words_on(sock: &Path, words: &[Word]) -> Result<Vec<RedactBox>> {
    if words.is_empty() || !sock.exists() {
        return Ok(vec![]);
    }
    let Some(mut mk) = fetch_key(sock) else {
        return Ok(vec![]);
    };
    let mut retried = false;
    loop {
        let (digests, word_map) = redact::broker_digests(words, &mk.key, mk.min_len);
        if digests.is_empty() {
            return Ok(vec![]);
        }
        let mut boxes = BTreeSet::new();
        let mut stale = false;
        let mut offset = 0usize;
        for chunk in digests.chunks(redact::MAX_BROKER_BATCH) {
            let mut req = json!({"op": "match_digests", "digests": chunk});
            if !mk.key_id.is_empty() {
                req["key_id"] = json!(mk.key_id);
            }
            match call(sock, &req) {
                CallResult::Ok(reply) => {
                    if let Some(matches) =
                        reply.get("matches").and_then(serde_json::Value::as_array)
                    {
                        for m in matches {
                            let Some(idx) = m.get("index").and_then(serde_json::Value::as_u64)
                            else {
                                continue;
                            };
                            let Some(word_indices) = word_map.get(offset + idx as usize) else {
                                continue;
                            };
                            for &wi in word_indices {
                                if let Some(w) = words.get(wi)
                                    && w.w > 0
                                    && w.h > 0
                                {
                                    boxes.insert(RedactBox {
                                        x: w.x,
                                        y: w.y,
                                        w: w.w,
                                        h: w.h,
                                    });
                                }
                            }
                        }
                    }
                }
                CallResult::Err(err) if err == "stale_key" && !retried => {
                    stale = true;
                    break;
                }
                CallResult::Err(e) => bail!("Signal Box could not match its secrets: {e}"),
                CallResult::Io => bail!("Signal Box stopped answering"),
            }
            offset += chunk.len();
        }
        if stale {
            retried = true;
            mk = match fetch_key(sock) {
                Some(k) => k,
                // Its last grant ended in between: nothing left to match.
                None => return Ok(vec![]),
            };
            continue;
        }
        return Ok(boxes.into_iter().collect());
    }
}

/// Matches `words` against the configured broker grant-agent socket.
pub fn match_words(words: &[Word]) -> Result<Vec<RedactBox>> {
    match_words_on(&paths::broker_socket(), words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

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

    fn serve_broker(
        sock: &Path,
        key: Vec<u8>,
        secret: &'static str,
        old: bool,
        live: bool,
        fold: &'static str,
        stale_once: bool,
    ) {
        let l = UnixListener::bind(sock).unwrap();
        let rotated = Arc::new(AtomicBool::new(false));
        let key2 = vec![0x77_u8; 32];
        let folded_secret = redact::fold_confusables(secret);
        let want1 = redact::hex_encode(&redact::hmac_sha256(&key, folded_secret.as_bytes()));
        let want2 = redact::hex_encode(&redact::hmac_sha256(&key2, folded_secret.as_bytes()));
        let key1_hex = redact::hex_encode(&key);
        let key2_hex = redact::hex_encode(&key2);
        std::thread::spawn(move || {
            for conn in l.incoming().take(5) {
                let Ok(mut s) = conn else { return };
                let mut line = String::new();
                if BufReader::new(&s).read_line(&mut line).is_err() {
                    return;
                }
                let req: serde_json::Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => return,
                };
                let reply = if old {
                    json!({"error": "unknown op \"digest_key\""})
                } else {
                    match req.get("op").and_then(serde_json::Value::as_str) {
                        Some("digest_key") => {
                            let use_new = rotated.load(Ordering::Relaxed);
                            json!({
                                "key": if use_new { &key2_hex } else { &key1_hex },
                                "key_id": if use_new { "k2" } else { "k1" },
                                "min_len": 8,
                                "fold": fold,
                                "live": live,
                            })
                        }
                        Some("match_digests") => {
                            let kid = req.get("key_id").and_then(serde_json::Value::as_str);
                            if stale_once
                                && kid == Some("k1")
                                && !rotated.swap(true, Ordering::Relaxed)
                            {
                                json!({"error": "stale_key"})
                            } else {
                                let want = if kid == Some("k2") { &want2 } else { &want1 };
                                let mut matches = vec![];
                                if let Some(arr) =
                                    req.get("digests").and_then(serde_json::Value::as_array)
                                {
                                    for (i, d) in arr.iter().enumerate() {
                                        if d.as_str() == Some(want.as_str()) {
                                            matches
                                                .push(json!({"index": i, "names": ["MY_TOKEN"]}));
                                        }
                                    }
                                }
                                json!({"matches": matches})
                            }
                        }
                        _ => json!({"error": "unknown op"}),
                    }
                };
                let _ = writeln!(s, "{reply}");
            }
        });
    }

    #[test]
    fn matches_confusable_secret_retries_stale_key_and_falls_back_cleanly() {
        let dir = std::env::temp_dir().join(format!("lineside-broker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let words = vec![
            word("TOKEN=O1rn_custom", 10, 20, 90, 12, 1),
            word("harmless", 120, 20, 60, 12, 1),
        ];
        let want_box = vec![RedactBox {
            x: 10,
            y: 20,
            w: 90,
            h: 12,
        }];

        // Happy path matching real broker v1 reply shape.
        let ok_sock = dir.join("ok.sock");
        serve_broker(
            &ok_sock,
            vec![0x42; 32],
            "0lm_custom",
            false,
            true,
            "v1",
            false,
        );
        assert_eq!(match_words_on(&ok_sock, &words).unwrap(), want_box);

        // Single retry when broker rotates its key and answers stale_key.
        let stale_sock = dir.join("stale.sock");
        serve_broker(
            &stale_sock,
            vec![0x42; 32],
            "0lm_custom",
            false,
            true,
            "v1",
            true,
        );
        assert_eq!(match_words_on(&stale_sock, &words).unwrap(), want_box);

        // live: false short-circuits without sending digests.
        let empty_sock = dir.join("empty.sock");
        serve_broker(
            &empty_sock,
            vec![0x42; 32],
            "0lm_custom",
            false,
            false,
            "v1",
            false,
        );
        assert!(match_words_on(&empty_sock, &words).unwrap().is_empty());

        // Unknown fold version is ignored safely.
        let fold_sock = dir.join("fold.sock");
        serve_broker(
            &fold_sock,
            vec![0x42; 32],
            "0lm_custom",
            false,
            true,
            "v2",
            false,
        );
        assert!(match_words_on(&fold_sock, &words).unwrap().is_empty());

        // Older broker without digest_key op returns no matches silently.
        let old_sock = dir.join("old.sock");
        serve_broker(
            &old_sock,
            vec![0x42; 32],
            "0lm_custom",
            true,
            true,
            "v1",
            false,
        );
        assert!(match_words_on(&old_sock, &words).unwrap().is_empty());

        // Missing socket returns no matches immediately.
        assert!(
            match_words_on(&dir.join("missing.sock"), &words)
                .unwrap()
                .is_empty()
        );

        // Live, then failing on a later batch: an error, never "no secrets".
        let partial_sock = dir.join("partial.sock");
        let listener = UnixListener::bind(&partial_sock).unwrap();
        let key = vec![0x42_u8; 32];
        let key_hex = redact::hex_encode(&key);
        let want = redact::hex_encode(&redact::hmac_sha256(&key, b"01m_custom"));
        // The server says what it was asked on a channel, never joined: a
        // client that stops short (one batch, not two) fails the test below
        // instead of leaving it in accept() forever. Joined, it once hung a
        // test run on a build machine for 61 hours (2026-12-26).
        let (heard, asked) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut batch_num = 0usize;
            for conn in listener.incoming().take(3) {
                let Ok(mut s) = conn else { return };
                let mut line = String::new();
                if BufReader::new(&s).read_line(&mut line).is_err() {
                    return;
                }
                let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                let op = req.get("op").and_then(serde_json::Value::as_str);
                let _ = heard.send(op.unwrap_or("").to_string());
                let reply = match op {
                    Some("digest_key") => json!({
                        "key": key_hex,
                        "key_id": "k1",
                        "min_len": 8,
                        "fold": "v1",
                        "live": true,
                    }),
                    Some("match_digests") => {
                        batch_num += 1;
                        if batch_num == 1 {
                            let matches: Vec<_> = req["digests"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .enumerate()
                                .filter(|(_, d)| d.as_str() == Some(want.as_str()))
                                .map(|(i, _)| json!({"index": i, "names": ["MY_TOKEN"]}))
                                .collect();
                            json!({"matches": matches})
                        } else {
                            json!({"error": "internal error"})
                        }
                    }
                    _ => json!({"error": "unknown op"}),
                };
                let _ = writeln!(s, "{reply}");
            }
        });
        let mut many_words = vec![word("O1rn_custom", 10, 20, 90, 12, 1)];
        for i in 0..redact::MAX_BROKER_BATCH + 10 {
            many_words.push(Word {
                text: format!("filler_{i:06}"),
                x: 10,
                y: 100 + i as u32 * 50,
                w: 80,
                h: 12,
                block: 1,
                par: 2 + i as u32,
                line: 1,
            });
        }
        assert!(match_words_on(&partial_sock, &many_words).is_err());
        let ops: Vec<String> = (0..3)
            .map_while(|_| asked.recv_timeout(std::time::Duration::from_secs(5)).ok())
            .collect();
        assert_eq!(
            ops,
            ["digest_key", "match_digests", "match_digests"],
            "the second batch is the one that fails"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
