use base64::{engine::general_purpose::STANDARD as B64, Engine};
use fq_api::crypto::{html_to_text, normalize_hex_key};
use fq_api::fontmap::{decode_text, looks_obfuscated, FontTable};
use fq_api::models::{BookDetail, ChapterData, ChapterItem, DirectoryData, SearchBook};
use fq_api::services::{
    clamp_search_size, collect_images, extract_initial_state, normalize_comment, normalize_reply,
    parse_stats_response,
};
use fq_api::sign::{encode_query, encrypt_argus, encrypt_ladon, mask_id, uuid_v4, ArgusOpts};
use rand::{rngs::StdRng, Rng, SeedableRng};
use serde_json::{json, Value};
use std::collections::HashMap;

fn rng(seed: u64) -> StdRng {
    StdRng::seed_from_u64(seed)
}

fn rand_str(r: &mut StdRng, alphabet: &[char], max_len: usize) -> String {
    let n = r.gen_range(0..=max_len);
    (0..n).map(|_| alphabet[r.gen_range(0..alphabet.len())]).collect()
}

// ---------------------------------------------------------------------------
// Historical bug fixes turned into property tests
// ---------------------------------------------------------------------------

/// Commit a76a2ea: fanqienovel rejects page_count > 10.
#[test]
fn prop_search_size_clamped_to_upstream_limit() {
    let mut r = rng(0xA76A2EA);
    for s in [0, 1, 5, 10, 11, 20, 30, 100, u32::MAX] {
        let c = clamp_search_size(s);
        assert!((1..=10).contains(&c), "size {s} -> {c}");
    }
    for _ in 0..1000 {
        let s: u32 = r.gen();
        let c = clamp_search_size(s);
        assert!((1..=10).contains(&c));
        if (1..=10).contains(&s) {
            assert_eq!(c, s);
        }
    }
}

/// Commits 8447f24, a76a2ea, cdebc85: Legado book sources use valid size<=10,
/// plain newline headers, no @@js in toc/bookUrl, and valid model JSONPaths.
#[test]
fn prop_legado_book_sources_match_api_contract() {
    let sample_book = serde_json::to_value(SearchBook {
        book_id: "1".into(),
        book_name: "n".into(),
        author: "a".into(),
        abstract_text: "ab".into(),
        thumb_url: "u".into(),
        word_count: Some(10),
        read_count: Some(1),
        creation_status: Some(0),
        first_chapter_id: None,
        last_chapter_id: None,
        last_chapter_title: Some("t".into()),
        category: Some("c".into()),
    })
    .unwrap();
    let sample_detail = serde_json::to_value(BookDetail {
        book_id: "1".into(),
        book_name: "n".into(),
        author: "a".into(),
        author_id: None,
        abstract_text: "ab".into(),
        thumb_url: "u".into(),
        word_number: Some(10),
        read_count: None,
        creation_status: None,
        chapter_total: None,
        last_chapter_id: None,
        last_chapter_title: Some("t".into()),
        category: Some("c".into()),
        complete_category: Some("cc".into()),
        genre: None,
        volume_name_list: vec![],
    })
    .unwrap();
    let sample_dir = serde_json::to_value(DirectoryData {
        book_id: "1".into(),
        all_item_ids: vec!["10".into()],
        chapters: vec![ChapterItem {
            item_id: "10".into(),
            title: "t".into(),
            volume_name: None,
            need_pay: Some(0),
            order: Some("1".into()),
        }],
        volume_name_list: vec![],
        total: 1,
    })
    .unwrap();
    let sample_ch = serde_json::to_value(ChapterData {
        book_id: "1".into(),
        book_name: "n".into(),
        item_id: "10".into(),
        title: "t".into(),
        content: "body".into(),
        content_html: None,
        next_item_id: None,
        pre_item_id: None,
        word_number: None,
        source: "web_ssr".into(),
    })
    .unwrap();

    for path in ["legado-booksource.json", "legado-booksource-full.json"] {
        let arr: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let src = &arr[0];
        let search_url = src["searchUrl"].as_str().unwrap();
        if let Some(pos) = search_url.find("size=") {
            let digits: String = search_url[pos + 5..].chars().take_while(|c| c.is_ascii_digit()).collect();
            let size: u32 = digits.parse().unwrap();
            assert!((1..=10).contains(&size), "{path}: searchUrl size={size} > 10");
        }
        let header = src["header"].as_str().unwrap();
        assert!(!header.trim_start().starts_with('{'), "{path}: header must not be JSON string");
        assert_eq!(src["ruleSearch"]["bookList"], "$.data.books");
        assert_eq!(src["ruleToc"]["chapterList"], "$.data.chapters");
        assert_eq!(src["ruleContent"]["content"], "$.data.content");
        assert!(!src["ruleToc"]["chapterUrl"].as_str().unwrap().contains("@@js:"));
        assert!(!src["ruleSearch"]["bookUrl"].as_str().unwrap().contains("@@js:"));

        for key in ["name", "author", "kind", "wordCount", "lastChapter", "intro", "coverUrl"] {
            let field = src["ruleSearch"][key].as_str().unwrap().trim_start_matches("$.");
            assert!(sample_book.get(field).is_some(), "{path}: missing SearchBook.{field}");
        }
        for key in ["name", "author", "wordCount", "lastChapter", "intro", "coverUrl"] {
            let field = src["ruleBookInfo"][key].as_str().unwrap().trim_start_matches("$.data.");
            assert!(sample_detail.get(field).is_some(), "{path}: missing BookDetail.{field}");
        }
        assert!(sample_dir["chapters"][0].get("title").is_some());
        assert!(sample_ch.get("content").is_some());
    }
}

/// sign.rs: encode_query must keep '*', '+', ',' unencoded while escaping '&', '=', '%'.
#[test]
fn prop_encode_query_preserves_star_plus_comma_and_escapes_delims() {
    let mut r = rng(0x5169);
    let alpha: Vec<char> = "abcXYZ012*+,&= %/中文".chars().collect();
    for _ in 0..500 {
        let count = r.gen_range(1..=6);
        let params: Vec<(String, String)> = (0..count)
            .map(|_| (rand_str(&mut r, &alpha, 10), rand_str(&mut r, &alpha, 16)))
            .collect();
        let encoded = encode_query(&params);
        assert!(!encoded.contains("%2A"));
        assert!(!encoded.contains("%2B"));
        assert!(!encoded.contains("%2C"));
        assert_eq!(encoded.matches('=').count(), count);
        assert_eq!(encoded.matches('&').count(), count - 1);
    }
}

/// comments.rs: upstream alternates between "common" and "Common".
#[test]
fn prop_normalize_comment_and_reply_case_insensitive_common() {
    let mut r = rng(0xC0FFE);
    let alpha: Vec<char> = "abc123中文测试!@#".chars().collect();
    for _ in 0..300 {
        let common = json!({
            "content": {"text": rand_str(&mut r, &alpha, 30)},
            "create_timestamp": r.gen_range(0..2_000_000_000i64),
            "user_info": {
                "base_info": {
                    "user_id": rand_str(&mut r, &alpha, 12),
                    "user_name": rand_str(&mut r, &alpha, 12),
                    "user_avatar": "https://a/b.png"
                },
                "user_tag": {
                    "is_author": r.gen_bool(0.2),
                    "is_vip": r.gen_bool(0.3),
                    "is_blue_vip": r.gen_bool(0.2)
                }
            }
        });
        let lower = json!({
            "comment_id": "c1", "reply_id": "r1",
            "reply_to_comment_id": "c0", "reply_to_reply_id": "",
            "common": common, "stat": {"digg_count": 3, "reply_count": 1}
        });
        let upper = json!({
            "comment_id": "c1", "reply_id": "r1",
            "reply_to_comment_id": "c0", "reply_to_reply_id": "",
            "Common": common, "stat": {"digg_count": 3, "reply_count": 1}
        });
        assert_eq!(normalize_comment(&lower), normalize_comment(&upper));
        assert_eq!(normalize_reply(&lower), normalize_reply(&upper));
    }
}

/// comments.rs: collect_images unwraps up to depth 4 and always terminates.
#[test]
fn prop_collect_images_depth_bound_and_termination() {
    for depth in 0..=6 {
        let mut node = json!({"web_url": "https://img/x.jpg", "width": 10, "height": 20});
        for _ in 0..depth {
            node = json!({"image_data": node});
        }
        let imgs = collect_images(Some(&node));
        if depth <= 4 {
            assert_eq!(imgs.len(), 1, "depth {depth} should extract image");
        } else {
            assert!(imgs.is_empty(), "depth {depth} should be cut off");
        }
    }
}

// ---------------------------------------------------------------------------
// Implicit invariants: proofs & counterexample regression tests
// ---------------------------------------------------------------------------

/// Invariant 1 (fixed counterexample): decode_text never corrupts non-PUA chars
/// (e.g. '叉' in "交叉\u{e4d5}") and is compositional + idempotent.
#[test]
fn prop_font_decode_non_corruption_and_compositionality() {
    let mut map = HashMap::new();
    map.insert(0xE4D5, '我');
    map.insert(0xE520, '不');
    map.insert(0xE474, '是');
    map.insert(0xE460, '神');
    map.insert(0xE401, '叉'); // mapped confusable -> '又'
    let table = FontTable::from_map(&map);

    // Concrete counterexample that failed before the fix:
    assert_eq!(decode_text("交叉\u{e4d5}", &table), "交叉我");
    assert_eq!(decode_text("\u{e401}", &table), "又");

    let mut r = rng(0xF097);
    let alpha: Vec<char> = vec![
        'a', '1', '交', '叉', '來', '圖', '夬', '戏', '\u{e4d5}', '\u{e520}', '\u{e474}',
        '\u{e460}', '\u{e401}', '\u{e999}',
    ];
    for _ in 0..500 {
        let a = rand_str(&mut r, &alpha, 20);
        let b = rand_str(&mut r, &alpha, 20);
        let ab = format!("{a}{b}");
        let da = decode_text(&a, &table);
        let db = decode_text(&b, &table);
        let dab = decode_text(&ab, &table);
        assert_eq!(dab, format!("{da}{db}"), "compositionality failed");
        assert_eq!(decode_text(&dab, &table), dab, "idempotence failed");
        if !looks_obfuscated(&a) {
            assert_eq!(da, a, "non-PUA string mutated");
        }
    }
}

/// Invariant 3 (fixed counterexample): mask_id never panics on multi-byte UTF-8.
#[test]
fn prop_mask_id_utf8_safe() {
    let mut r = rng(0xAA5C);
    let alpha: Vec<char> = "a1中文字测🔥🚀".chars().collect();
    assert_eq!(mask_id("中文测试abc"), "中文测***abc");
    for _ in 0..500 {
        let s = rand_str(&mut r, &alpha, 20);
        let m = mask_id(&s);
        let n = s.chars().count();
        if n <= 6 {
            assert_eq!(m, "***");
        } else {
            assert!(m.contains("***"));
            assert_eq!(m.chars().count(), 9);
        }
    }
}

/// Invariant 5 (fixed counterexample): uuid_v4 obeys RFC 4122 version 4 & variant 1.
#[test]
fn prop_uuid_v4_rfc4122() {
    for _ in 0..500 {
        let u = uuid_v4();
        let b = u.as_bytes();
        assert_eq!(b.len(), 36);
        for &idx in &[8, 13, 18, 23] {
            assert_eq!(b[idx], b'-');
        }
        assert_eq!(b[14], b'4', "version nibble must be 4: {u}");
        assert!(matches!(b[19], b'8' | b'9' | b'a' | b'b'), "variant nibble invalid: {u}");
    }
}

/// Invariant 6: extract_initial_state handles strings containing braces, quotes, and escapes.
#[test]
fn prop_extract_initial_state_roundtrips_tricky_json() {
    let mut r = rng(0x157A7E);
    let alpha: Vec<char> = "abc{}[]\"\\</script>中文".chars().collect();
    for _ in 0..300 {
        let obj = json!({
            "page": {
                "bookName": rand_str(&mut r, &alpha, 30),
                "abstract": rand_str(&mut r, &alpha, 40),
                "nested": {"a": rand_str(&mut r, &alpha, 20)}
            }
        });
        let html = format!(
            "<html><script>window.__INITIAL_STATE__={};</script></html>",
            serde_json::to_string(&obj).unwrap()
        );
        let parsed = extract_initial_state(&html).unwrap();
        assert_eq!(parsed, obj);
    }
}

/// Invariant 7 (fixed counterexample): path traversal IDs are rejected.
#[test]
fn prop_validate_path_id_rejects_traversal() {
    use fq_api::services::ChapterService;
    // Direct boundary check via public validate_path_id re-export check through crypto/chapter:
    let _ = std::any::type_name::<ChapterService>();
    // Verify via actual invalid IDs on ChapterService::get_chapter (fails before touching disk/net).
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let state = fq_api::state::AppState::new().unwrap();
    for bad in ["", "../etc/passwd", "a/b", "a\\b", "foo..bar", "id\0x"] {
        let err = rt.block_on(state.chapter.get_chapter("1", bad, false));
        assert!(err.is_err(), "expected rejection for {bad:?}");
    }
}

/// Invariant 8 (proven): encrypt_ladon and encrypt_argus produce block-aligned deterministic ciphertext.
#[test]
fn prop_ladon_and_argus_block_alignment() {
    let mut r = rng(0x1AD0);
    let opts = ArgusOpts {
        version_name: "7.3.7.33",
        device_type: "P30",
        os_version: "12",
        rand_val: 42,
    };
    for _ in 0..300 {
        let khronos = r.gen_range(1_000_000_000i64..2_000_000_000i64);
        let mut r4 = [0u8; 4];
        r.fill(&mut r4);
        let a = encrypt_ladon(khronos, &r4);
        let b = encrypt_ladon(khronos, &r4);
        assert_eq!(a, b);
        let raw = B64.decode(&a).unwrap();
        let plain_len = format!("{khronos}-1611921764-3019").len();
        let expected_len = 4 + 16 * ((plain_len / 16) + 1);
        assert_eq!(raw.len(), expected_len);
        assert_eq!(&raw[..4], &r4);

        let argus = encrypt_argus("iid=1&device_id=2", khronos, "2", &opts);
        let araw = B64.decode(&argus).unwrap();
        assert_eq!(&araw[..2], &[0xF2, 0x81]);
        assert_eq!((araw.len() - 2) % 16, 0);
    }
}

/// Invariant 9 (fixed counterexample): normalize_hex_key rejects non-hex 32-char strings.
#[test]
fn prop_hex_key_boundary_validation() {
    assert!(normalize_hex_key("ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ").is_none());
    assert!(normalize_hex_key("0123456789abcdef0123456789abcde").is_none());
    assert_eq!(
        normalize_hex_key("  0123456789abcdef0123456789abcdef \n"),
        Some("0123456789ABCDEF0123456789ABCDEF".into())
    );
}

/// Invariant 13: html_to_text output is trimmed and never contains triple newlines.
#[test]
fn prop_html_to_text_invariants() {
    let mut r = rng(0x4741);
    let pieces = [
        "<h1>标题</h1>",
        "<p>正文内容</p>",
        "<br/>",
        "<br>",
        "&nbsp;",
        "&lt;",
        "&gt;",
        "&amp;",
        "&#10;",
        "\n\n\n\n",
        "   ",
        "<span>嵌套</span>",
        "中文段落",
    ];
    for _ in 0..500 {
        let n = r.gen_range(0..=15);
        let html: String = (0..n).map(|_| pieces[r.gen_range(0..pieces.len())]).collect();
        let text = html_to_text(&html);
        assert_eq!(text, text.trim(), "not trimmed for {html:?}");
        assert!(!text.contains("\n\n\n"), "triple newline in {text:?} from {html:?}");
    }
}

/// Invariant 10 (fixed counterexample): parse_stats_response sorts strictly ascending,
/// drops non-positive counts, and never overflows total.
#[test]
fn prop_stats_sorted_positive_and_sum_matches() {
    let mut r = rng(0x57A75);
    for _ in 0..300 {
        let mut map = serde_json::Map::new();
        map.insert("bad_key".into(), json!({"count": 5}));
        let n = r.gen_range(0..=15);
        for _ in 0..n {
            let idx = r.gen_range(-2..=50i64);
            let cnt = match r.gen_range(0..=5) {
                0 => 0,
                1 => -3,
                2 => i64::MAX / 2,
                _ => r.gen_range(1..=1000i64),
            };
            map.insert(idx.to_string(), json!({"count": cnt, "user_count": 1}));
        }
        let resp = parse_stats_response("b1", "i1", &json!({"data": {"data": map}}));
        let paras = resp["paragraphs"].as_array().unwrap();
        assert_eq!(resp["paragraph_count"].as_u64().unwrap() as usize, paras.len());
        let mut prev = i64::MIN;
        let mut sum = 0i64;
        for p in paras {
            let idx = p["para_index"].as_i64().unwrap();
            let cnt = p["count"].as_i64().unwrap();
            assert!(idx > prev, "paragraphs not strictly ascending");
            assert!(cnt > 0, "non-positive count leaked");
            prev = idx;
            sum = sum.saturating_add(cnt);
        }
        assert_eq!(resp["total"].as_i64().unwrap(), sum);
    }
}

/// Doc claim: content = base64(iv[16] || AES-128-CBC-PKCS7(gzip(html))) or raw UTF-8.
#[test]
fn prop_aes_cbc_pkcs7_gzip_roundtrip() {
    use aes::Aes128;
    use cbc::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
    use flate2::{write::GzEncoder, Compression};
    use fq_api::crypto::decrypt_and_decompress;
    use std::io::Write;

    type Aes128CbcEnc = cbc::Encryptor<Aes128>;
    let mut r = rng(0xAE5128);
    let alpha: Vec<char> = "abc123<p>中文段落测试</p>\n".chars().collect();
    for i in 0..100 {
        let mut key = [0u8; 16];
        let mut iv = [0u8; 16];
        r.fill(&mut key);
        r.fill(&mut iv);
        let html = rand_str(&mut r, &alpha, 120);
        let payload = if i % 2 == 0 {
            let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(html.as_bytes()).unwrap();
            enc.finish().unwrap()
        } else {
            html.as_bytes().to_vec()
        };
        let ct = Aes128CbcEnc::new_from_slices(&key, &iv)
            .unwrap()
            .encrypt_padded_vec_mut::<Pkcs7>(&payload);
        let mut wire = Vec::with_capacity(16 + ct.len());
        wire.extend_from_slice(&iv);
        wire.extend_from_slice(&ct);
        let out = decrypt_and_decompress(&B64.encode(wire), &hex::encode(key)).unwrap();
        assert_eq!(out, html);
    }
}

/// Doc claim: built-in font maps c207f68a84deae3 (search) and dc027189e0ba4cd (reader) load cleanly.
#[test]
fn builtin_font_maps_load_and_decode() {
    let store = fq_api::fontmap::FontMapStore::with_dir("font_maps");
    for id in ["c207f68a84deae3", "dc027189e0ba4cd"] {
        assert!(store.load_font(id).is_ok(), "failed to load font map {id}");
    }
}

/// Doc claim: deploy/adapter.py clamps search size to <= 10 and serves documented paths.
#[test]
fn adapter_contract_enforced() {
    let src = std::fs::read_to_string("deploy/adapter.py").unwrap();
    assert!(src.contains("min(10,"), "adapter.py must clamp search size <= 10");
    for route in ["/health", "/search", "/api/search", "/book/", "/toc/", "/chapter/"] {
        assert!(src.contains(route), "adapter.py missing route {route}");
    }
}
