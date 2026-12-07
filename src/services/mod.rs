mod chapter;
mod comments;
mod web;

pub use chapter::ChapterService;
pub use comments::{
    collect_images, normalize_comment, normalize_reply, parse_stats_response, CommentService,
};
pub use web::{clamp_search_size, extract_initial_state, WebClient};

use serde_json::Value;

pub(crate) fn json_str(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(|x| {
            x.as_str()
                .map(str::to_string)
                .or_else(|| x.as_i64().map(|n| n.to_string()))
                .or_else(|| x.as_u64().map(|n| n.to_string()))
                .or_else(|| x.as_f64().map(|n| n.to_string()))
                .or_else(|| x.as_bool().map(|b| b.to_string()))
        })
        .unwrap_or_default()
}

pub(crate) fn json_opt_str(v: &Value, k: &str) -> Option<String> {
    let s = json_str(v, k);
    (!s.is_empty()).then_some(s)
}

pub(crate) fn json_i64(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(|x| {
        x.as_i64()
            .or_else(|| x.as_f64().map(|f| f as i64))
            .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
    })
}

pub(crate) fn find_balanced_json_object(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let begin = bytes.iter().position(|&b| b == b'{')?;
    let mut depth = 0i32;
    let mut i = begin;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[begin..=i]);
                }
            }
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        break;
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}
