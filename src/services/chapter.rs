use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;

use crate::crypto::{html_to_text, CryptoStore};
use crate::models::ChapterData;
use crate::services::{find_balanced_json_object, WebClient};

#[derive(Clone)]
pub struct ChapterService {
    web: WebClient,
    crypto: Arc<CryptoStore>,
    http: reqwest::Client,
    cache_dir: PathBuf,
    device_serial: String,
    enable_adb: bool,
    signer_url: Option<String>,
}

impl ChapterService {
    pub fn new(web: WebClient, crypto: Arc<CryptoStore>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent("com.dragon.read/7.2.9.32")
            .timeout(Duration::from_secs(30))
            .gzip(true)
            .build()?;
        Ok(Self {
            web,
            crypto,
            http,
            cache_dir: PathBuf::from(
                std::env::var("FQ_CHAPTER_CACHE").unwrap_or_else(|_| "data/chapters/decoded_json".into()),
            ),
            device_serial: std::env::var("FQ_ADB_SERIAL").unwrap_or_else(|_| "127.0.0.1:16384".into()),
            enable_adb: std::env::var("FQ_ENABLE_ADB")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            signer_url: std::env::var("FQ_SIGNER_URL").ok().filter(|s| !s.is_empty()),
        })
    }

    pub async fn get_chapter(&self, book_id: &str, item_id: &str, include_html: bool) -> Result<ChapterData> {
        validate_path_id(item_id)?;
        if let Some(data) = self.load_local_cache(book_id, item_id, include_html)? {
            return Ok(data);
        }
        if self.signer_url.is_some() {
            match self.fetch_app_full(book_id, item_id, include_html).await {
                Ok(v) => return Ok(v),
                Err(e) => tracing::warn!("app full failed: {e:#}"),
            }
        }
        if self.enable_adb {
            match self.fetch_adb(book_id, item_id, include_html).await {
                Ok(v) => return Ok(v),
                Err(e) => tracing::warn!("adb chapter failed: {e:#}"),
            }
        }

        let (bid, book_name, title, next, pre, content_html, font_id, font_decoded) =
            self.web.chapter_ssr(item_id).await?;
        let html = content_html.unwrap_or_default();
        let text = if html.contains('<') { html_to_text(&html) } else { html.clone() };
        let bid = if bid.is_empty() { book_id.to_string() } else { bid };
        if font_decoded || !crate::fontmap::looks_obfuscated(&text) {
            let _ = self.save_plaintext_cache(&bid, &book_name, item_id, &title, &text);
        }
        let source = if font_decoded {
            format!("web_ssr+font:{}", font_id.unwrap_or_else(|| "unknown".into()))
        } else {
            "web_ssr".into()
        };
        Ok(ChapterData {
            book_id: bid, book_name, item_id: item_id.to_string(), title, content: text,
            content_html: include_html.then_some(html), next_item_id: next, pre_item_id: pre,
            word_number: None, source,
        })
    }

    fn plaintext_dir() -> PathBuf {
        PathBuf::from(std::env::var("FQ_PLAINTEXT_DIR").unwrap_or_else(|_| "data/chapters/plaintext".into()))
    }

    fn save_plaintext_cache(&self, book_id: &str, book_name: &str, item_id: &str, title: &str, text: &str) -> Result<()> {
        let dir = Self::plaintext_dir();
        std::fs::create_dir_all(&dir)?;
        let clean = |s: &str| s.replace(['\r', '\n'], " ");
        let body = format!("{}\n{}\n{}\n{}\n{text}", clean(book_name), clean(title), clean(book_id), clean(item_id));
        std::fs::write(dir.join(format!("{item_id}.txt")), body)?;
        Ok(())
    }

    fn load_local_cache(&self, book_id: &str, item_id: &str, include_html: bool) -> Result<Option<ChapterData>> {
        if !include_html {
            let plain = Self::plaintext_dir().join(format!("{item_id}.txt"));
            if plain.exists() {
                let raw = std::fs::read_to_string(&plain)?;
                let mut parts = raw.splitn(5, '\n');
                let book_name = parts.next().unwrap_or("").to_string();
                let title = parts.next().unwrap_or("").to_string();
                let _bid = parts.next();
                let _iid = parts.next();
                let content = parts.next().unwrap_or("").to_string();
                return Ok(Some(ChapterData {
                    book_id: book_id.to_string(), book_name, item_id: item_id.to_string(), title,
                    content, content_html: None, next_item_id: None, pre_item_id: None,
                    word_number: None, source: "plaintext_cache".into(),
                }));
            }
        }
        let p = self.cache_dir.join(format!("{item_id}.json"));
        if !p.exists() {
            return Ok(None);
        }
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p)?)?;
        self.decode_item_json(&v, book_id, item_id, include_html, "local_cache").map(Some)
    }

    fn decode_item_json(&self, v: &Value, book_id: &str, item_id: &str, include_html: bool, source: &str) -> Result<ChapterData> {
        let content_b64 = v.get("content").and_then(|x| x.as_str()).ok_or_else(|| anyhow!("missing content"))?;
        let key_version = v.get("key_version").or_else(|| v.get("keyVersion")).and_then(|x| x.as_i64()).unwrap_or(0);
        let html = self.crypto.decrypt_chapter_content(content_b64, key_version)?;
        let title = v.get("name").or_else(|| v.get("title")).or_else(|| v.get("chapter_title")).and_then(|x| x.as_str()).unwrap_or("").to_string();
        Ok(ChapterData {
            book_id: v.get("book_id").and_then(|x| x.as_str()).unwrap_or(book_id).to_string(),
            book_name: v.get("book_name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            item_id: item_id.to_string(),
            title,
            content: html_to_text(&html),
            content_html: include_html.then_some(html),
            next_item_id: None,
            pre_item_id: None,
            word_number: v.get("word_number").and_then(|x| x.as_i64()),
            source: source.into(),
        })
    }

    async fn fetch_app_full(&self, book_id: &str, item_id: &str, include_html: bool) -> Result<ChapterData> {
        let signer = self.signer_url.as_ref().unwrap();
        let base = std::env::var("FQ_API_BASE").unwrap_or_else(|_| "https://api5-normal-sinfonlineb.fqnovel.com".into());
        let device_id = std::env::var("FQ_DEVICE_ID").unwrap_or_else(|_| "3225306743964489".into());
        let iid = std::env::var("FQ_IID").unwrap_or_else(|_| "3225306743968585".into());
        let cdid = std::env::var("FQ_CDID").unwrap_or_else(|_| "cb827eb9-0fdf-4977-a94f-a8439c9328e3".into());
        let params = [
            ("item_id", item_id), ("book_id", book_id), ("key_register_ts", "0"), ("iid", &iid),
            ("device_id", &device_id), ("ac", "wifi"), ("channel", "vivo_1967_64"), ("aid", "1967"),
            ("app_name", "novelapp"), ("version_code", "72932"), ("version_name", "7.2.9.32"),
            ("device_platform", "android"), ("os", "android"), ("ssmix", "a"), ("device_type", "23117RK66C"),
            ("device_brand", "Redmi"), ("language", "zh"), ("os_api", "35"), ("os_version", "15"),
            ("manifest_version_code", "72932"), ("resolution", "1920*1080"), ("dpi", "280"),
            ("update_version_code", "72932"), ("host_abi", "arm64-v8a"), ("cdid", &cdid),
        ];
        let qs = params.iter().map(|(k, v)| format!("{k}={}", urlencoding::encode(v))).collect::<Vec<_>>().join("&");
        let full_url = format!("{base}/reading/reader/full/v?{qs}");
        let signed: Value = self
            .http
            .post(format!("{}/sign", signer.trim_end_matches('/')))
            .json(&serde_json::json!({
                "url": full_url,
                "headers": {
                    "user-agent": "com.dragon.read/7.2.9.32",
                    "accept": "application/json; charset=utf-8,application/x-protobuf",
                    "x-xs-from-web": "0"
                }
            }))
            .send().await.context("signer request")?
            .error_for_status().context("signer status")?
            .json().await.context("signer json")?;

        let mut req = self.http.get(&full_url)
            .header("User-Agent", "com.dragon.read/7.2.9.32")
            .header("Accept", "application/json; charset=utf-8,application/x-protobuf")
            .header("X-Xs-From-Web", "0");
        if let Some(obj) = signed.as_object() {
            for (k, val) in obj.iter().filter_map(|(k, v)| v.as_str().map(|s| (k, s))) {
                req = req.header(k, val);
            }
        }
        let body: Value = req.send().await?.error_for_status()?.json().await?;
        let data = body.get("data").unwrap_or(&body);
        if data.get("content").and_then(|x| x.as_str()).is_some() {
            return self.decode_item_json(data, book_id, item_id, include_html, "app_full");
        }
        bail!("unexpected full response: {body}")
    }

    async fn fetch_adb(&self, book_id: &str, item_id: &str, include_html: bool) -> Result<ChapterData> {
        let uri = format!("dragon1967://reading?bookId={book_id}&itemId={item_id}");
        let _ = self.adb(&["shell", "am", "start", "-a", "android.intent.action.VIEW", "-d", &uri]).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let remote_dir = format!("/data/data/com.dragon.read/files/0/prefix_public_{book_id}");
        if self.adb(&["shell", "ls", &remote_dir]).await.unwrap_or_default().trim().is_empty() {
            bail!("no adb chapter cache dir");
        }
        let local = PathBuf::from(format!("/tmp/fq_adb_{book_id}"));
        let _ = std::fs::remove_dir_all(&local);
        std::fs::create_dir_all(&local)?;
        let sd = format!("/sdcard/fq_pull_{book_id}");
        let _ = self.adb(&["shell", "cp", "-r", &remote_dir, &sd]).await;
        let _ = self.adb(&["pull", &sd, local.to_str().unwrap()]).await;
        let root = if local.join(format!("fq_pull_{book_id}")).exists() {
            local.join(format!("fq_pull_{book_id}"))
        } else {
            local
        };
        let mut found = None;
        for entry in walkdir_files(&root) {
            if let Ok(bytes) = std::fs::read(&entry) {
                if let Some(v) = extract_json_object(&bytes) {
                    let cid = v.get("chapter_id").or_else(|| v.get("item_id")).and_then(|x| x.as_str()).unwrap_or("");
                    if cid == item_id {
                        let _ = std::fs::create_dir_all(&self.cache_dir);
                        let _ = std::fs::write(self.cache_dir.join(format!("{item_id}.json")), serde_json::to_vec_pretty(&v)?);
                        found = Some(v);
                        break;
                    }
                }
            }
        }
        let v = found.ok_or_else(|| anyhow!("chapter not found in adb cache"))?;
        if let Some(kv) = v.get("key_version").and_then(|x| x.as_i64()) {
            if self.crypto.get_key(kv).is_none() {
                let _ = self.pull_crypt_key_from_device().await;
            }
        }
        self.decode_item_json(&v, book_id, item_id, include_html, "adb_cache")
    }

    async fn pull_crypt_key_from_device(&self) -> Result<()> {
        let _ = self.adb(&["shell", "cp", "/data/data/com.dragon.read/files/mmkv/prefix_public_crypt_key_kv_0", "/sdcard/crypt_key_kv_0"]).await;
        let local = PathBuf::from("/tmp/crypt_key_kv_0");
        let _ = self.adb(&["pull", "/sdcard/crypt_key_kv_0", local.to_str().unwrap()]).await;
        let bytes = std::fs::read(&local).context("crypt key file missing")?;
        for (ver, key) in scan_mmkv_keys(&String::from_utf8_lossy(&bytes)) {
            self.crypto.put_key(ver, &key);
        }
        Ok(())
    }

    async fn adb(&self, args: &[&str]) -> Result<String> {
        let out = Command::new("adb").arg("-s").arg(&self.device_serial).args(args).output().await.context("spawn adb")?;
        if !out.status.success() {
            bail!("adb {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

pub fn validate_path_id(id: &str) -> Result<()> {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") || id.contains('\0') {
        bail!("invalid id: {id}");
    }
    Ok(())
}

fn scan_mmkv_keys(text: &str) -> Vec<(i64, String)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("key_") {
        rest = &rest[pos + 4..];
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 || !rest[digits..].starts_with('!') {
            continue;
        }
        let ver: i64 = rest[..digits].parse().unwrap_or(0);
        let after = rest[digits + 1..].trim_start();
        if ver > 0 && after.len() >= 32 && after.as_bytes()[..32].iter().all(|b| b.is_ascii_hexdigit()) {
            out.push((ver, after[..32].to_string()));
        }
    }
    out
}

fn walkdir_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for p in rd.flatten().map(|e| e.path()) {
                if p.is_dir() { stack.push(p); } else { out.push(p); }
            }
        }
    }
    out
}

fn extract_json_object(bytes: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(bytes);
    let raw = find_balanced_json_object(&text)?;
    serde_json::from_str(raw).ok()
}
