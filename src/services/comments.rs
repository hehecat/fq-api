use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

use crate::services::json_opt_str;
use crate::sign::{signed_json, DeviceManager};

#[derive(Clone)]
pub struct CommentService {
    http: reqwest::Client,
    device: DeviceManager,
    stats_cache: Arc<Mutex<HashMap<String, (Instant, Value)>>>,
}

impl CommentService {
    pub fn new(http: reqwest::Client, device: DeviceManager) -> Self {
        Self { http, device, stats_cache: Arc::new(Mutex::new(HashMap::new())) }
    }

    pub async fn stats(&self, book_id: &str, item_id: &str) -> Result<Value> {
        let cache_key = format!("{book_id}:{item_id}");
        if let Some((ts, v)) = self.stats_cache.lock().await.get(&cache_key) {
            if ts.elapsed() < Duration::from_secs(60) {
                return Ok(v.clone());
            }
        }
        let dev = self.device.get().await?;
        let path = format!("/novel/commentapi/idea/list/{item_id}/v1/");
        let v = match signed_json(&self.http, &dev, "GET", &path, None, &[("compliance_status", "1")]).await {
            Ok(v) => v,
            Err(e) if e.to_string().contains("103001") || e.to_string().contains("1301008") => {
                return Ok(json!({
                    "book_id": book_id, "item_id": item_id, "item_version": "",
                    "total": 0, "paragraph_count": 0, "paragraphs": [],
                }));
            }
            Err(e) => return Err(e),
        };
        let out = parse_stats_response(book_id, item_id, &v);
        let mut cache = self.stats_cache.lock().await;
        if cache.len() > 256 {
            cache.clear();
        }
        cache.insert(cache_key, (Instant::now(), out.clone()));
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list(
        &self,
        book_id: &str,
        item_id: &str,
        para_index: i64,
        count: u32,
        cursor: &str,
        sort: i64,
        item_version: &str,
    ) -> Result<Value> {
        let dev = self.device.get().await?;
        let body = json!({
            "chapter_id": item_id, "comment_source": 2, "comment_type": 1, "group_type": 15,
            "count": count.clamp(1, 50), "sort": sort, "cursor": cursor,
            "business_param": {
                "book_id": book_id,
                "item_version": if item_version.is_empty() { "0" } else { item_version },
                "para_index": para_index,
            },
        });
        let path = format!("/novel/commentapi/comment/list/{item_id}/v1/");
        let v = signed_json(&self.http, &dev, "POST", &path, Some(&body), &[("compliance_status", "1")]).await?;
        let data = v.get("data").unwrap_or(&Value::Null);
        let list = data.get("data_list").and_then(|x| x.as_array())
            .ok_or_else(|| anyhow::anyhow!("段评列表响应缺少 data_list（可能被风控）"))?;
        let comments: Vec<Value> = list.iter().map(|i| normalize_comment(i.get("comment").unwrap_or(i))).collect();
        let info = data.get("common_list_info").unwrap_or(&Value::Null);
        Ok(json!({
            "book_id": book_id, "item_id": item_id, "para_index": para_index, "comments": comments,
            "cursor": info.get("cursor").and_then(|x| x.as_str()).unwrap_or(""),
            "has_more": info.get("has_more").and_then(|x| x.as_bool()).unwrap_or(false),
            "total": info.get("total").and_then(|x| x.as_i64()).unwrap_or(0),
        }))
    }

    pub async fn replies(&self, comment_id: &str, count: u32, cursor: &str) -> Result<Value> {
        let dev = self.device.get().await?;
        let body = json!({
            "comment_id": comment_id, "comment_source": 5, "comment_type": 1,
            "group_type": 15, "count": count.clamp(1, 50), "cursor": cursor,
        });
        let path = format!("/novel/commentapi/reply/list/{comment_id}/v1/");
        let v = signed_json(&self.http, &dev, "POST", &path, Some(&body), &[("compliance_status", "1")]).await?;
        let data = v.get("data").unwrap_or(&Value::Null);
        let list = data.get("reply_list").and_then(|x| x.as_array())
            .ok_or_else(|| anyhow::anyhow!("段评回复响应缺少 reply_list（可能被风控）"))?;
        let replies: Vec<Value> = list.iter().map(normalize_reply).collect();
        let info = data.get("common_list_info").unwrap_or(&Value::Null);
        Ok(json!({
            "comment_id": comment_id, "replies": replies,
            "cursor": info.get("cursor").and_then(|x| x.as_str()).unwrap_or(""),
            "has_more": info.get("has_more").and_then(|x| x.as_bool()).unwrap_or(false),
            "total": info.get("total").and_then(|x| x.as_i64()).unwrap_or(0),
        }))
    }
}

pub fn parse_stats_response(book_id: &str, item_id: &str, v: &Value) -> Value {
    let data = v.get("data").unwrap_or(&Value::Null);
    let mut paragraphs = Vec::new();
    let mut total: i64 = 0;
    if let Some(map) = data.get("data").and_then(|x| x.as_object()) {
        for (k, bucket) in map {
            let Ok(para_index) = k.parse::<i64>() else { continue };
            let count = bucket.get("count").and_then(|x| x.as_i64()).unwrap_or(0);
            if count <= 0 { continue; }
            total = total.saturating_add(count);
            let mut bubble = serde_json::Map::new();
            if let Some(bd) = bucket.get("bubble_data").and_then(|x| x.as_object()) {
                for (ch, info) in bd {
                    if let Some(c) = info.get("count").and_then(|x| x.as_i64()) {
                        bubble.insert(ch.clone(), json!(c));
                    }
                }
            }
            let comment_ids: Vec<&str> = bucket
                .get("infos")
                .and_then(|x| x.as_array())
                .map(|arr| arr.iter().filter_map(|i| i.get("comment_id").and_then(|x| x.as_str())).collect())
                .unwrap_or_default();
            paragraphs.push(json!({
                "para_index": para_index, "count": count,
                "user_count": bucket.get("user_count").and_then(|x| x.as_i64()).unwrap_or(0),
                "is_author_comment": bucket.get("is_author_comment").and_then(|x| x.as_bool()).unwrap_or(false),
                "comment_ids": comment_ids, "bubble_data": bubble,
            }));
        }
    }
    paragraphs.sort_by_key(|x| x.get("para_index").and_then(|v| v.as_i64()).unwrap_or(0));
    json!({
        "book_id": book_id, "item_id": item_id,
        "item_version": data.get("item_version").and_then(|x| x.as_str()).unwrap_or(""),
        "total": total, "paragraph_count": paragraphs.len(), "paragraphs": paragraphs,
    })
}

fn normalize_common_fields(item: &Value) -> serde_json::Map<String, Value> {
    let common = item.get("common").or_else(|| item.get("Common")).unwrap_or(&Value::Null);
    let content = common.get("content").unwrap_or(&Value::Null);
    let user_info = common.get("user_info").unwrap_or(&Value::Null);
    let base = user_info.get("base_info").unwrap_or(user_info);
    let tag = user_info.get("user_tag").unwrap_or(&Value::Null);
    let stat = item.get("stat").unwrap_or(&Value::Null);
    let reply_to = item.get("reply_to_user_info").and_then(|x| x.get("base_info")).unwrap_or(&Value::Null);
    let mut m = serde_json::Map::new();
    m.insert("user_id".into(), json!(json_opt_str(base, "user_id")));
    m.insert("user_name".into(), json!(json_opt_str(base, "user_name")));
    m.insert("avatar".into(), json!(json_opt_str(base, "user_avatar")));
    m.insert("text".into(), json!(json_opt_str(content, "text")));
    m.insert("images".into(), json!(collect_images(content.get("image_data_list"))));
    m.insert("create_time".into(), json!(common.get("create_timestamp").and_then(|x| x.as_i64()).unwrap_or(0)));
    m.insert("digg_count".into(), json!(stat.get("digg_count").and_then(|x| x.as_i64()).unwrap_or(0)));
    m.insert("reply_count".into(), json!(stat.get("reply_count").and_then(|x| x.as_i64()).unwrap_or(0)));
    m.insert("is_author".into(), json!(tag.get("is_author").and_then(|x| x.as_bool()).unwrap_or(false)));
    m.insert("is_vip".into(), json!(
        tag.get("is_vip").and_then(|x| x.as_bool()).unwrap_or(false)
            || tag.get("is_blue_vip").and_then(|x| x.as_bool()).unwrap_or(false)
    ));
    m.insert("titles".into(), json!(titles(tag)));
    m.insert("reply_to_user_name".into(), json!(json_opt_str(reply_to, "user_name")));
    m
}

pub fn normalize_comment(cm: &Value) -> Value {
    let mut m = normalize_common_fields(cm);
    let expand = cm.get("expand").unwrap_or(&Value::Null);
    let pos = expand.get("comment_pos").unwrap_or(&Value::Null);
    m.insert("comment_id".into(), json!(json_opt_str(cm, "comment_id").or_else(|| json_opt_str(cm, "reply_id"))));
    m.insert("para_index".into(), json!(pos.get("start_para_index").and_then(|x| x.as_i64())));
    m.insert("para_end_index".into(), json!(pos.get("end_para_index").and_then(|x| x.as_i64())));
    m.insert("para_src_content".into(), json!(expand.get("para_src_content").and_then(|x| x.as_str())));
    Value::Object(m)
}

pub fn normalize_reply(item: &Value) -> Value {
    let mut m = normalize_common_fields(item);
    m.insert("reply_id".into(), json!(json_opt_str(item, "reply_id")));
    m.insert("comment_id".into(), json!(json_opt_str(item, "reply_to_comment_id")));
    m.insert("parent_reply_id".into(), json!(json_opt_str(item, "reply_to_reply_id")));
    Value::Object(m)
}

fn titles(tag: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = tag.get("user_title_info").and_then(|x| x.as_array()) {
        for t in arr {
            if !t.get("is_vip_title").and_then(|x| x.as_bool()).unwrap_or(false) {
                if let Some(name) = t.get("zh_title").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(name.to_string());
                }
            }
        }
    }
    if let Some(name) = tag.pointer("/sticker/sticker/name").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        out.push(name.to_string());
    }
    out.truncate(3);
    out
}

pub fn collect_images(v: Option<&Value>) -> Vec<Value> {
    fn walk(v: &Value, out: &mut Vec<Value>, depth: usize) {
        if depth > 4 { return; }
        match v {
            Value::Array(arr) => arr.iter().for_each(|x| walk(x, out, depth + 1)),
            Value::Object(map) => {
                if let Some(inner) = map.get("image_data") {
                    return walk(inner, out, depth + 1);
                }
                let url = map.get("expand_web_url").or_else(|| map.get("web_url"))
                    .or_else(|| map.get("dynamic_url")).and_then(|x| x.as_str());
                if let Some(u) = url.filter(|s| !s.is_empty()) {
                    out.push(json!({
                        "url": u,
                        "width": map.get("width").and_then(|x| x.as_i64()).unwrap_or(0),
                        "height": map.get("height").and_then(|x| x.as_i64()).unwrap_or(0),
                    }));
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Some(v) = v { walk(v, &mut out, 0); }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_comment_fields() {
        let raw = json!({
            "comment_id": "123",
            "common": {
                "content": {
                    "text": "好看",
                    "image_data_list": {"image_data": [{"web_url": "https://img/1.jpg", "width": 100, "height": 50}]}
                },
                "create_timestamp": 1700000000,
                "user_info": {
                    "base_info": {"user_id": "u1", "user_name": "读者", "user_avatar": "https://a"},
                    "user_tag": {"is_author": true, "user_title_info": [{"zh_title": "作家"}]}
                }
            },
            "stat": {"digg_count": 5, "reply_count": 2},
            "expand": {"comment_pos": {"start_para_index": 3, "end_para_index": 4}, "para_src_content": "原文"}
        });
        let v = normalize_comment(&raw);
        assert_eq!(v["comment_id"], "123");
        assert_eq!(v["user_name"], "读者");
        assert_eq!(v["text"], "好看");
        assert_eq!(v["images"][0]["url"], "https://img/1.jpg");
        assert_eq!(v["digg_count"], 5);
        assert_eq!(v["para_index"], 3);
        assert_eq!(v["para_src_content"], "原文");
        assert_eq!(v["titles"][0], "作家");
    }

    #[test]
    fn normalize_reply_uses_capital_common() {
        let raw = json!({
            "reply_id": "r1", "reply_to_comment_id": "c1", "reply_to_reply_id": "",
            "Common": {
                "content": {"text": "回复"}, "create_timestamp": 1700000001,
                "user_info": {"base_info": {"user_id": "u2", "user_name": "回复者"}}
            },
            "stat": {"digg_count": 1}
        });
        let v = normalize_reply(&raw);
        assert_eq!(v["reply_id"], "r1");
        assert_eq!(v["text"], "回复");
        assert_eq!(v["user_name"], "回复者");
    }
}
