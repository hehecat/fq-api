use aes::Aes128;
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use flate2::read::GzDecoder;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

type Aes128CbcDec = cbc::Decryptor<Aes128>;

#[derive(Default)]
pub struct CryptoStore {
    keys: RwLock<BTreeMap<i64, String>>,
    key_file: PathBuf,
}

impl CryptoStore {
    pub fn new() -> Self {
        let key_file = PathBuf::from(
            std::env::var("FQ_KEY_FILE").unwrap_or_else(|_| "data/crypt_keys.json".into()),
        );
        Self { keys: RwLock::new(BTreeMap::new()), key_file }
    }

    pub fn load_key_from_disk(&self) -> Result<()> {
        if self.key_file.exists() {
            let map: BTreeMap<String, String> =
                serde_json::from_str(&std::fs::read_to_string(&self.key_file)?)?;
            let mut guard = self.keys.write().unwrap();
            for (k, v) in map {
                if let (Ok(ver), Some(valid)) = (k.parse::<i64>(), normalize_hex_key(&v)) {
                    guard.insert(ver, valid);
                }
            }
            tracing::info!("loaded {} keys from {}", guard.len(), self.key_file.display());
        }
        let idx = Path::new("data/chapters/plaintext/index.json");
        if idx.exists() {
            let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(idx)?)?;
            if let (Some(ver), Some(key)) = (
                v.get("key_version").and_then(|x| x.as_i64()),
                v.get("aes_key").and_then(|x| x.as_str()),
            ) {
                self.put_key(ver, key);
            }
        }
        if let (Ok(key), Ok(ver_s)) = (std::env::var("FQ_AES_KEY"), std::env::var("FQ_KEY_VERSION")) {
            if let Ok(ver) = ver_s.parse::<i64>() {
                self.put_key(ver, &key);
            }
        }
        Ok(())
    }

    pub fn put_key(&self, version: i64, hex_key: &str) -> bool {
        let Some(valid) = normalize_hex_key(hex_key) else {
            return false;
        };
        self.keys.write().unwrap().insert(version, valid);
        let _ = self.persist();
        true
    }

    pub fn get_key(&self, version: i64) -> Option<String> {
        self.keys.read().unwrap().get(&version).cloned()
    }

    pub fn any_key(&self) -> Option<(i64, String)> {
        self.keys.read().unwrap().iter().next_back().map(|(k, v)| (*k, v.clone()))
    }

    fn persist(&self) -> Result<()> {
        if let Some(parent) = self.key_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let map: BTreeMap<String, String> = self
            .keys
            .read()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        std::fs::write(&self.key_file, serde_json::to_string_pretty(&map)?)?;
        Ok(())
    }

    pub fn decrypt_chapter_content(&self, content_b64: &str, key_version: i64) -> Result<String> {
        let key_hex = self
            .get_key(key_version)
            .or_else(|| self.any_key().map(|(_, k)| k))
            .ok_or_else(|| anyhow!("no aes key for version {key_version}"))?;
        decrypt_and_decompress(content_b64, &key_hex)
    }
}

pub fn normalize_hex_key(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_uppercase())
    } else {
        None
    }
}

pub fn decrypt_and_decompress(content_b64: &str, key_hex: &str) -> Result<String> {
    let raw = B64.decode(content_b64.trim()).context("b64 content")?;
    if raw.len() < 17 {
        bail!("content too short");
    }
    let (iv, ct) = raw.split_at(16);
    let key = hex::decode(key_hex.trim()).context("hex")?;
    if key.len() != 16 {
        bail!("aes key must be 16 bytes");
    }
    let pt = Aes128CbcDec::new_from_slices(&key, iv)
        .map_err(|e| anyhow!("cipher init: {e}"))?
        .decrypt_padded_vec_mut::<Pkcs7>(ct)
        .map_err(|e| anyhow!("content decrypt: {e}"))?;
    if pt.len() >= 2 && pt[0] == 0x1f && pt[1] == 0x8b {
        let mut out = String::new();
        GzDecoder::new(&pt[..]).read_to_string(&mut out).context("gzip")?;
        return Ok(out);
    }
    Ok(String::from_utf8_lossy(&pt).into_owned())
}

static HTML_DELIM: [bool; 256] = {
    let mut t = [false; 256];
    t[b'<' as usize] = true;
    t[b'&' as usize] = true;
    t[b'\n' as usize] = true;
    t
};

pub fn html_to_text(html: &str) -> String {
    let b = html.as_bytes();
    let len = b.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut nl_run = 0u8;

    macro_rules! push_nl {
        ($n:expr) => {
            if !out.is_empty() {
                for _ in 0..$n {
                    if nl_run < 2 {
                        out.push('\n');
                        nl_run += 1;
                    }
                }
            }
        };
    }

    while i < len {
        match b[i] {
            b'<' => {
                if let Some(rel) = b[i + 1..].iter().position(|&c| c == b'>') {
                    let tag = &b[i + 1..i + 1 + rel];
                    let mut s = 0;
                    while s < tag.len() && tag[s].is_ascii_whitespace() { s += 1; }
                    let mut e = tag.len();
                    while e > s && tag[e - 1].is_ascii_whitespace() { e -= 1; }
                    let t = &tag[s..e];
                    if t.len() == 3 && t[0] == b'/' && (t[1] | 32) == b'h' && t[2] == b'1' {
                        push_nl!(2);
                    } else if (t.len() == 2 && t[0] == b'/' && (t[1] | 32) == b'p')
                        || (t.len() >= 2 && (t[0] | 32) == b'b' && (t[1] | 32) == b'r'
                            && (t.len() == 2 || t[2..].iter().all(|&c| c == b'/' || c.is_ascii_whitespace())))
                    {
                        push_nl!(1);
                    }
                    i += rel + 2;
                    continue;
                }
                nl_run = 0;
                out.push('<');
                i += 1;
            }
            b'&' => {
                let rest = &b[i..];
                if rest.starts_with(b"&nbsp;") {
                    if !out.is_empty() { out.push(' '); nl_run = 0; }
                    i += 6;
                } else if rest.starts_with(b"&lt;") {
                    nl_run = 0; out.push('<'); i += 4;
                } else if rest.starts_with(b"&gt;") {
                    nl_run = 0; out.push('>'); i += 4;
                } else if rest.starts_with(b"&amp;") {
                    nl_run = 0; out.push('&'); i += 5;
                } else if rest.starts_with(b"&#10;") {
                    push_nl!(1); i += 5;
                } else {
                    nl_run = 0; out.push('&'); i += 1;
                }
            }
            b'\n' => { push_nl!(1); i += 1; }
            c => {
                if out.is_empty() && c.is_ascii_whitespace() { i += 1; continue; }
                let start = i;
                i += 1;
                while i < len && !HTML_DELIM[b[i] as usize] { i += 1; }
                nl_run = 0;
                out.push_str(&html[start..i]);
            }
        }
    }
    let trimmed = out.trim_end().len();
    out.truncate(trimmed);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decrypt_sample() {
        let p = Path::new("data/chapters/decoded_json/sample.json");
        if !p.exists() {
            return;
        }
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        let html = decrypt_and_decompress(
            v["content"].as_str().unwrap(),
            "9A1AF690605DDC2F556388A3A6B29744",
        )
        .unwrap();
        assert!(html.contains("第1章") || html.contains("暴雨") || html.contains("article"));
    }
}
