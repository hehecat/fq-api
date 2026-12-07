use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

use crate::fontmap::{decode_text_flagged, looks_obfuscated, FontMapStore, FontTable, ZhalInfo};
use crate::models::{BookDetail, ChapterItem, DirectoryData, SearchBook};
use crate::services::{find_balanced_json_object, json_i64, json_opt_str, json_str};

pub fn clamp_search_size(size: u32) -> u32 {
    size.clamp(1, 10)
}

#[derive(Clone)]
pub struct WebClient {
    http: reqwest::Client,
    fonts: Arc<FontMapStore>,
}

impl WebClient {
    pub fn with_fonts(fonts: Arc<FontMapStore>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36")
            .timeout(Duration::from_secs(25))
            .gzip(true)
            .brotli(true)
            .deflate(true)
            .build()?;
        Ok(Self { http, fonts })
    }

    pub async fn search_books(&self, q: &str, page: u32, size: u32) -> Result<Value> {
        let size = clamp_search_size(size);
        let url = format!(
            "https://fanqienovel.com/api/author/search/search_book/v0?filter=127,127,127,127&page_count={size}&page_index={page}&query_type=0&query_word={}",
            urlencoding::encode(q)
        );
        let resp = self
            .http
            .get(&url)
            .header("Referer", "https://fanqienovel.com/")
            .header("Accept", "application/json")
            .send()
            .await?
            .error_for_status()?;

        let zhal_raw = resp
            .headers()
            .get("x-tt-zhal")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let zhal = zhal_raw.as_deref().and_then(ZhalInfo::parse);

        let v: Value = resp.json().await?;
        if v.get("code").and_then(|c| c.as_i64()).unwrap_or(-1) != 0 {
            bail!("search failed: {v}");
        }
        let mut books: Vec<SearchBook> = v
            .pointer("/data/search_book_data_list")
            .and_then(|x| x.as_array())
            .map(|list| {
                list.iter()
                    .map(|b| SearchBook {
                        book_id: json_str(b, "book_id"),
                        book_name: json_str(b, "book_name"),
                        author: json_str(b, "author"),
                        abstract_text: json_str(b, "book_abstract"),
                        thumb_url: json_str(b, "thumb_url"),
                        word_count: json_i64(b, "word_count").or_else(|| json_i64(b, "word_number")),
                        read_count: json_i64(b, "read_count"),
                        creation_status: json_i64(b, "creation_status"),
                        first_chapter_id: json_opt_str(b, "first_chapter_id"),
                        last_chapter_id: json_opt_str(b, "last_chapter_id"),
                        last_chapter_title: json_opt_str(b, "last_chapter_title"),
                        category: json_opt_str(b, "category"),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut font_decoded = 0usize;
        if let Some(ref z) = zhal {
            if let Ok(table) = self.fonts.load_font(&z.font_id) {
                for book in &mut books {
                    if decode_book_fields(book, &table) {
                        font_decoded += 1;
                    }
                }
            } else {
                tracing::warn!("no font map for id={} (dir={})", z.font_id, self.fonts.map_dir().display());
            }
        }

        let still_obfuscated = books.iter().any(|b| {
            looks_obfuscated(&b.book_name)
                || looks_obfuscated(&b.author)
                || looks_obfuscated(&b.abstract_text)
        });
        if still_obfuscated {
            let details = futures_util::future::join_all(books.iter().map(|b| {
                let id = b.book_id.clone();
                async move { (id.clone(), self.book_detail(&id).await) }
            }))
            .await;
            for (book, (id, det)) in books.iter_mut().zip(details) {
                match det {
                    Ok(d) => merge_detail(book, id, d),
                    Err(e) => tracing::warn!("enrich search book {} failed: {e:#}", book.book_id),
                }
            }
        }

        Ok(serde_json::json!({
            "query": q, "page": page, "size": size, "total": books.len(),
            "books": books, "font_decoded": font_decoded > 0,
            "font_id": zhal.as_ref().map(|z| z.font_id.clone()),
            "zhal": zhal_raw, "enriched": still_obfuscated,
        }))
    }

    pub async fn book_detail(&self, book_id: &str) -> Result<BookDetail> {
        let html = self
            .http
            .get(format!("https://fanqienovel.com/page/{book_id}"))
            .header("Referer", "https://fanqienovel.com/")
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let state = extract_initial_state(&html).context("book page INITIAL_STATE")?;
        let page = state.get("page").unwrap_or(&Value::Null);
        let bid = json_str(page, "bookId");
        Ok(BookDetail {
            book_id: if bid.is_empty() { book_id.to_string() } else { bid },
            book_name: json_str(page, "bookName"),
            author: json_opt_str(page, "author").or_else(|| json_opt_str(page, "authorName")).unwrap_or_default(),
            author_id: json_opt_str(page, "authorId"),
            abstract_text: json_opt_str(page, "abstract").or_else(|| json_opt_str(page, "description")).unwrap_or_default(),
            thumb_url: json_opt_str(page, "thumbUrl").or_else(|| json_opt_str(page, "thumbUri")).unwrap_or_default(),
            word_number: json_i64(page, "wordNumber"),
            read_count: json_i64(page, "readCount"),
            creation_status: json_i64(page, "creationStatus"),
            chapter_total: json_i64(page, "chapterTotal"),
            last_chapter_id: json_opt_str(page, "lastChapterItemId"),
            last_chapter_title: json_opt_str(page, "lastChapterTitle"),
            category: json_opt_str(page, "category"),
            complete_category: json_opt_str(page, "completeCategory"),
            genre: json_opt_str(page, "genre"),
            volume_name_list: str_array(page, "volumeNameList"),
        })
    }

    pub async fn directory(&self, book_id: &str) -> Result<DirectoryData> {
        let v: Value = self
            .http
            .get(format!("https://fanqienovel.com/api/reader/directory/detail?bookId={book_id}"))
            .header("Referer", format!("https://fanqienovel.com/page/{book_id}"))
            .header("Accept", "application/json")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if v.get("code").and_then(|c| c.as_i64()).unwrap_or(-1) != 0 {
            bail!("directory failed: {v}");
        }
        let data = v.get("data").unwrap_or(&Value::Null);
        let all_item_ids = str_array(data, "allItemIds");
        let volume_name_list = str_array(data, "volumeNameList");
        let mut chapters = Vec::new();
        if let Some(vols) = data.get("chapterListWithVolume").and_then(|x| x.as_array()) {
            for arr in vols.iter().filter_map(|v| v.as_array()) {
                for ch in arr {
                    chapters.push(ChapterItem {
                        item_id: json_opt_str(ch, "itemId").or_else(|| json_opt_str(ch, "item_id")).unwrap_or_default(),
                        title: json_str(ch, "title"),
                        volume_name: json_opt_str(ch, "volume_name").or_else(|| json_opt_str(ch, "volumeName")),
                        need_pay: json_i64(ch, "needPay"),
                        order: json_opt_str(ch, "realChapterOrder"),
                    });
                }
            }
        }
        if chapters.is_empty() {
            chapters = all_item_ids
                .iter()
                .enumerate()
                .map(|(i, id)| ChapterItem {
                    item_id: id.clone(),
                    title: format!("第{}章", i + 1),
                    volume_name: None,
                    need_pay: Some(0),
                    order: Some((i + 1).to_string()),
                })
                .collect();
        }
        let total = if !all_item_ids.is_empty() { all_item_ids.len() } else { chapters.len() };
        Ok(DirectoryData { book_id: book_id.to_string(), all_item_ids, chapters, volume_name_list, total })
    }

    pub async fn chapter_ssr(
        &self,
        item_id: &str,
    ) -> Result<(String, String, String, Option<String>, Option<String>, Option<String>, Option<String>, bool)> {
        let html = self
            .http
            .get(format!("https://fanqienovel.com/reader/{item_id}"))
            .header("Referer", "https://fanqienovel.com/")
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let font_id = extract_reader_font_id(&html);
        let state = extract_initial_state(&html).context("reader INITIAL_STATE")?;
        let ch = state.pointer("/reader/chapterData").unwrap_or(&Value::Null);
        let mut content = json_str(ch, "content");
        if content.is_empty() {
            bail!("empty chapter content from SSR");
        }
        let mut font_decoded = false;
        if looks_obfuscated(&content) {
            if let Some(ref fid) = font_id {
                if let Ok(table) = self.fonts.load_font(fid) {
                    content = crate::fontmap::decode_text(&content, &table);
                    font_decoded = !looks_obfuscated(&content);
                } else {
                    tracing::warn!("reader font map missing: {fid} (dir={})", self.fonts.map_dir().display());
                }
            }
        }
        Ok((
            json_str(ch, "bookId"),
            json_str(ch, "bookName"),
            json_str(ch, "title"),
            json_opt_str(ch, "nextItemId"),
            json_opt_str(ch, "preItemId"),
            Some(content),
            font_id,
            font_decoded,
        ))
    }
}

fn decode_book_fields(book: &mut SearchBook, table: &FontTable) -> bool {
    let mut used = false;
    for field in [&mut book.book_name, &mut book.author, &mut book.abstract_text] {
        if looks_obfuscated(field) {
            let (d, u) = decode_text_flagged(field, table);
            *field = d;
            used |= u;
        }
    }
    for opt in [&mut book.category, &mut book.last_chapter_title] {
        if let Some(val) = opt.as_mut() {
            if looks_obfuscated(val) {
                let (d, u) = decode_text_flagged(val, table);
                *val = d;
                used |= u;
            }
        }
    }
    used
}

fn merge_detail(book: &mut SearchBook, id: String, d: BookDetail) {
    if book.book_id.is_empty() { book.book_id = id; }
    if !d.book_name.is_empty() { book.book_name = d.book_name; }
    if !d.author.is_empty() { book.author = d.author; }
    if !d.abstract_text.is_empty() { book.abstract_text = d.abstract_text; }
    if book.thumb_url.is_empty() && !d.thumb_url.is_empty() { book.thumb_url = d.thumb_url; }
    if d.word_number.is_some() { book.word_count = d.word_number; }
    if book.read_count.is_none() { book.read_count = d.read_count; }
    if book.creation_status.is_none() { book.creation_status = d.creation_status; }
    if let Some(t) = d.last_chapter_title.filter(|s| !s.is_empty()) { book.last_chapter_title = Some(t); }
    if let Some(t) = d.last_chapter_id.filter(|s| !s.is_empty()) { book.last_chapter_id = Some(t); }
    if book.category.as_ref().map(|c| looks_obfuscated(c)).unwrap_or(true) {
        if let Some(c) = d.complete_category.or(d.category).filter(|s| !s.is_empty()) {
            book.category = Some(c);
        }
    }
}

fn str_array(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn extract_reader_font_id(html: &str) -> Option<String> {
    const MARK: &str = "awesome-font/c/";
    let mut i = 0;
    while let Some(pos) = html[i..].find(MARK) {
        let start = i + pos + MARK.len();
        let rest = &html[start..];
        let end = rest.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(rest.len());
        if end >= 8 {
            return Some(rest[..end].to_string());
        }
        i = start + end.max(1);
    }
    None
}

pub fn extract_initial_state(html: &str) -> Result<Value> {
    let start = ["window.__INITIAL_STATE__=", "window.__INITIAL_STATE__ ="]
        .into_iter()
        .find_map(|m| html.find(m).map(|i| i + m.len()))
        .ok_or_else(|| anyhow!("INITIAL_STATE not found"))?;
    let rest = html[start..].trim_start();
    if !rest.starts_with('{') {
        bail!("INITIAL_STATE not object");
    }
    let raw = find_balanced_json_object(rest).ok_or_else(|| anyhow!("unbalanced INITIAL_STATE"))?;
    Ok(serde_json::from_str(raw)?)
}
