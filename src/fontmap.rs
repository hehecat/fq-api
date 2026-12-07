use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

const BMP_PUA_START: u32 = 0xE000;
const BMP_PUA_END: u32 = 0xF8FF;
const BMP_PUA_LEN: usize = (BMP_PUA_END - BMP_PUA_START + 1) as usize;

fn default_map_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        std::env::var("FQ_FONT_MAP_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("font_maps"))
    })
}

#[derive(Debug, Clone, Default)]
pub struct ZhalInfo {
    pub family: String,
    pub font_id: String,
}

impl ZhalInfo {
    pub fn parse(header: &str) -> Option<Self> {
        let (mut family, mut font_id) = (String::new(), String::new());
        for part in header.split(';').map(str::trim) {
            if let Some(v) = part.strip_prefix("k=") {
                family = v.to_string();
            } else if let Some(v) = part.strip_prefix("f=") {
                font_id = v.to_string();
            }
        }
        (!font_id.is_empty()).then_some(Self { family, font_id })
    }
}

#[derive(Debug)]
pub struct FontTable {
    bmp: Box<[char; BMP_PUA_LEN]>,
    extra: HashMap<u32, char>,
}

impl FontTable {
    pub fn from_map(map: &HashMap<u32, char>) -> Self {
        let mut bmp = Box::new(['\0'; BMP_PUA_LEN]);
        let mut extra = HashMap::new();
        for (&cp, &ch) in map {
            let fixed = fix_common_confusable(ch);
            if (BMP_PUA_START..=BMP_PUA_END).contains(&cp) {
                bmp[(cp - BMP_PUA_START) as usize] = fixed;
            } else {
                extra.insert(cp, fixed);
            }
        }
        Self { bmp, extra }
    }

    #[inline]
    fn get(&self, u: u32) -> Option<char> {
        if (BMP_PUA_START..=BMP_PUA_END).contains(&u) {
            let c = self.bmp[(u - BMP_PUA_START) as usize];
            (c != '\0').then_some(c)
        } else if !self.extra.is_empty() {
            self.extra.get(&u).copied()
        } else {
            None
        }
    }
}

#[derive(Debug, Deserialize)]
struct MapFile {
    map: HashMap<String, String>,
}

#[derive(Debug, Default)]
pub struct FontMapStore {
    cache: RwLock<HashMap<String, Arc<FontTable>>>,
    map_dir: PathBuf,
}

impl FontMapStore {
    pub fn new() -> Self {
        Self::with_dir(default_map_dir().clone())
    }

    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self { cache: RwLock::new(HashMap::new()), map_dir: dir.into() }
    }

    pub fn map_dir(&self) -> &Path {
        &self.map_dir
    }

    pub fn load_font(&self, font_id: &str) -> Result<Arc<FontTable>> {
        if let Some(m) = self.cache.read().unwrap().get(font_id) {
            return Ok(Arc::clone(m));
        }
        let path = self.map_dir.join(format!("{font_id}.json"));
        let table = Arc::new(
            load_map_file(&path).with_context(|| format!("load font map {}", path.display()))?,
        );
        self.cache.write().unwrap().insert(font_id.to_string(), Arc::clone(&table));
        Ok(table)
    }

    pub fn decode_with(&self, font_id: &str, text: &str) -> Result<String> {
        let table = self.load_font(font_id)?;
        Ok(decode_text(text, &table))
    }

    pub fn decode_optional(&self, zhal: Option<&ZhalInfo>, text: &str) -> (String, bool) {
        if !looks_obfuscated(text) {
            return (text.to_string(), false);
        }
        let Some(z) = zhal else {
            return (text.to_string(), false);
        };
        match self.load_font(&z.font_id) {
            Ok(table) => decode_text_flagged(text, &table),
            Err(e) => {
                tracing::warn!("font map {} missing: {e:#}", z.font_id);
                (text.to_string(), false)
            }
        }
    }
}

fn load_map_file(path: &Path) -> Result<FontTable> {
    let raw = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mf: MapFile = serde_json::from_str(&raw)?;
    let mut map = HashMap::with_capacity(mf.map.len());
    for (k, v) in mf.map {
        let cp = if let Some(hex) = k.strip_prefix("0x").or_else(|| k.strip_prefix("0X")) {
            u32::from_str_radix(hex, 16)?
        } else {
            k.parse().map_err(|_| anyhow!("bad pua key in map: {k}"))?
        };
        let ch = v.chars().next().ok_or_else(|| anyhow!("empty char for {k}"))?;
        map.insert(cp, ch);
    }
    if map.is_empty() {
        bail!("empty font map {}", path.display());
    }
    Ok(FontTable::from_map(&map))
}

pub fn decode_text(text: &str, table: &FontTable) -> String {
    decode_text_flagged(text, table).0
}

pub fn decode_text_flagged(text: &str, table: &FontTable) -> (String, bool) {
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    for c in text.chars() {
        if let Some(rep) = table.get(c as u32) {
            out.push(rep);
            changed |= rep != c;
        } else {
            out.push(c);
        }
    }
    (out, changed)
}

fn fix_common_confusable(c: char) -> char {
    match c {
        '＿' | 'ￚ' | 'ー' | '─' | '㆒' | '㇐' => '一',
        '來' => '来',
        '冋' | '囙' => '回',
        '壐' => '重',
        '玍' => '主',
        '図' => '因',
        '圖' => '图',
        '叉' => '又',
        '夬' => '夫',
        '㆔' => '三',
        '𠂤' => '自',
        '都' => '都',
        '囯' | '㘡' => '国',
        _ => c,
    }
}

#[inline]
pub fn looks_obfuscated(s: &str) -> bool {
    if !s.bytes().any(|b| b >= 0xEE) {
        return false;
    }
    s.chars().any(|c| {
        let u = c as u32;
        (BMP_PUA_START..=BMP_PUA_END).contains(&u) || (0xF0000..=0xFFFFD).contains(&u)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_zhal() {
        let z = ZhalInfo::parse(
            "k=DNMrHsV173Pd4pgy;f=c207f68a84deae3;d1=lf6-awef.bytetos.com;d2=lf3-awef.bytetos.com",
        )
        .unwrap();
        assert_eq!(z.font_id, "c207f68a84deae3");
        assert_eq!(z.family, "DNMrHsV173Pd4pgy");
    }

    #[test]
    fn decode_sample() {
        let dir = PathBuf::from("font_maps");
        if !dir.join("c207f68a84deae3.json").exists() {
            return;
        }
        let store = FontMapStore::with_dir(dir);
        let s = store.decode_with("c207f68a84deae3", "\u{e4d5}\u{e520}\u{e474}戏\u{e460}").unwrap();
        assert_eq!(s, "我不是戏神");
    }
}
