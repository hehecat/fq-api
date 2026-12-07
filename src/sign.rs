use aes::Aes128;
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use cbc::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
use md5::{Digest as Md5Digest, Md5};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sm3::Sm3;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

type Aes128CbcEnc = cbc::Encryptor<Aes128>;

pub const HOST_COMMENT: &str = "api5-normal-sinfonlinec.fqnovel.com";
const REGISTER_URL: &str = "https://log.snssdk.com/service/2/device_register/";
const AID: i64 = 1967;
const LADON_AID: i64 = 3019;
const LICENSE_ID: i64 = 1_611_921_764;
const SDK_VERSION_STR: &str = "v04.04.05-ov-android";
const SDK_VERSION: i64 = 134_744_640;
const SIGN_KEY: [u8; 32] = [
    0xac, 0x1a, 0xda, 0xae, 0x95, 0xa7, 0xaf, 0x94, 0xa5, 0x11, 0x4a, 0xb3, 0xb3, 0xa9, 0x7d,
    0xd8, 0x00, 0x50, 0xaa, 0x0a, 0x39, 0x31, 0x4c, 0x40, 0x52, 0x8c, 0xae, 0xc9, 0x52, 0x56,
    0xc2, 0x8c,
];
const INNER_SALT: [u8; 4] = [0xf2, 0x81, 0x61, 0x6f];
const SIMON_Z: u64 = 0x3DC9_4C3A_046D_678B;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    pub device_id: String,
    pub install_id: String,
    pub cdid: String,
    pub openudid: String,
    pub clientudid: String,
    pub channel: String,
    pub version_code: String,
    pub version_name: String,
    pub device_type: String,
    pub device_brand: String,
    pub language: String,
    pub os_api: String,
    pub os_version: String,
    pub resolution: String,
    pub dpi: String,
    pub host_abi: String,
    pub rom_version: String,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            device_id: String::new(),
            install_id: String::new(),
            cdid: String::new(),
            openudid: String::new(),
            clientudid: String::new(),
            channel: "43536163a".into(),
            version_code: "73733".into(),
            version_name: "7.3.7.33".into(),
            device_type: "P30".into(),
            device_brand: "HUAWEI".into(),
            language: "zh".into(),
            os_api: "31".into(),
            os_version: "12".into(),
            resolution: "1280*720".into(),
            dpi: "240".into(),
            host_abi: "arm64-v8a".into(),
            rom_version: "S643.217451.03386707".into(),
        }
    }
}

impl Device {
    fn local_profile() -> Self {
        Self {
            cdid: uuid_v4(),
            openudid: random_hex(8),
            clientudid: uuid_v4(),
            ..Self::default()
        }
    }
}

fn device_file() -> PathBuf {
    PathBuf::from(std::env::var("FQ_DEVICE_FILE").unwrap_or_else(|_| "data/device.json".into()))
}

fn load_device_from_disk() -> Option<Device> {
    let text = std::fs::read_to_string(device_file()).ok()?;
    let dev: Device = serde_json::from_str(&text).ok()?;
    (!dev.device_id.is_empty() && !dev.install_id.is_empty()).then_some(dev)
}

#[derive(Clone)]
pub struct DeviceManager {
    http: reqwest::Client,
    inner: Arc<Mutex<Option<Device>>>,
}

impl DeviceManager {
    pub fn new(http: reqwest::Client) -> Self {
        Self { http, inner: Arc::new(Mutex::new(load_device_from_disk())) }
    }

    pub async fn get(&self) -> Result<Device> {
        let mut guard = self.inner.lock().await;
        if let Some(dev) = guard.as_ref() {
            return Ok(dev.clone());
        }
        let dev = self.register().await?;
        let path = device_file();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, serde_json::to_vec_pretty(&dev)?)?;
        tracing::info!(
            "device registered: device_id={} install_id={}",
            mask_id(&dev.device_id),
            mask_id(&dev.install_id)
        );
        *guard = Some(dev.clone());
        Ok(dev)
    }

    async fn register(&self) -> Result<Device> {
        let mut dev = Device::local_profile();
        let now = now_millis();
        let qs = format!(
            "ac=wifi&channel={}&aid=1967&app_name=novelapp&version_code={}&version_name={}\
&device_platform=android&ssmix=a&device_type={}&device_brand={}&language={}\
&os_api={}&os_version={}&openudid={}&manifest_version_code={}&resolution={}&dpi={}\
&update_version_code={}&_rticket={}&cdid={}",
            dev.channel, dev.version_code, dev.version_name, dev.device_type, dev.device_brand,
            dev.language, dev.os_api, dev.os_version, dev.openudid, dev.version_code,
            dev.resolution, dev.dpi, dev.version_code, now, dev.cdid
        );
        let vc = dev.version_code.parse::<i64>().unwrap_or(73733);
        let body = serde_json::json!({
            "magic_tag": "ss_app_log",
            "header": {
                "display_name": "番茄小说", "update_version_code": vc,
                "manifest_version_code": vc, "aid": AID, "channel": dev.channel,
                "package": "com.dragon.read", "app_version": dev.version_name,
                "version_code": vc, "sdk_version": "3.7.2.cn", "os": "Android",
                "os_version": dev.os_version, "os_api": dev.os_api.parse::<i64>().unwrap_or(31),
                "device_model": dev.device_type, "device_brand": dev.device_brand,
                "device_manufacturer": dev.device_brand, "cpu_abi": dev.host_abi,
                "density_dpi": dev.dpi.parse::<i64>().unwrap_or(240),
                "resolution": dev.resolution.replace('*', "x"), "language": dev.language,
                "timezone": 8, "access": "wifi", "not_request_sender": 0,
                "rom_version": dev.rom_version, "cdid": dev.cdid, "openudid": dev.openudid,
                "clientudid": dev.clientudid, "region": "CN", "tz_name": "Asia/Shanghai",
                "tz_offset": 28800, "sim_region": "cn", "req_id": uuid_v4(),
                "apk_first_install_time": now - 86_400_000, "is_system_app": 0, "sdk_flavor": "china"
            },
            "_gen_time": now
        });
        let ua = format!(
            "com.dragon.read/{} (Linux; U; Android {}; zh_CN; {}; Build/{};tt-ok/3.12.13.4-tiktok)",
            dev.version_code, dev.os_version, dev.device_type, dev.rom_version
        );
        let v: serde_json::Value = self
            .http
            .post(format!("{REGISTER_URL}?{qs}"))
            .header("Content-Type", "application/json; charset=utf-8")
            .header("User-Agent", ua)
            .header("Accept-Encoding", "identity")
            .json(&body)
            .send()
            .await
            .context("device_register request")?
            .error_for_status()
            .context("device_register status")?
            .json()
            .await
            .context("device_register json")?;
        let pick = |keys: &[&str]| -> String {
            keys.iter()
                .find_map(|k| match v.get(*k) {
                    Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s.clone()),
                    Some(serde_json::Value::Number(n)) => Some(n.to_string()),
                    _ => None,
                })
                .unwrap_or_default()
        };
        dev.device_id = pick(&["device_id_str", "device_id"]);
        dev.install_id = pick(&["install_id_str", "install_id"]);
        if dev.device_id.is_empty() || dev.install_id.is_empty() {
            bail!("device_register 未返回 device_id: {v}");
        }
        Ok(dev)
    }
}

pub fn mask_id(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 6 {
        return "***".into();
    }
    let head: String = chars[..3].iter().collect();
    let tail: String = chars[chars.len() - 3..].iter().collect();
    format!("{head}***{tail}")
}

pub fn build_common_query(dev: &Device, ts_ms: i64) -> Vec<(String, String)> {
    [
        ("iid", dev.install_id.as_str()), ("device_id", &dev.device_id), ("ac", "wifi"),
        ("channel", &dev.channel), ("aid", "1967"), ("app_name", "novelapp"),
        ("version_code", &dev.version_code), ("version_name", &dev.version_name),
        ("device_platform", "android"), ("os", "android"), ("ssmix", "a"),
        ("device_type", &dev.device_type), ("device_brand", &dev.device_brand),
        ("language", &dev.language), ("os_api", &dev.os_api), ("os_version", &dev.os_version),
        ("manifest_version_code", &dev.version_code), ("resolution", &dev.resolution),
        ("dpi", &dev.dpi), ("update_version_code", &dev.version_code),
        ("host_abi", &dev.host_abi), ("cdid", &dev.cdid), ("openudid", &dev.openudid),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .chain(std::iter::once(("_rticket".into(), ts_ms.to_string())))
    .collect()
}

fn url_encode(s: &str) -> String {
    urlencoding::encode(s)
        .replace("%2A", "*")
        .replace("%2B", "+")
        .replace("%2C", ",")
}

pub fn encode_query(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

pub fn build_unsigned_headers(dev: &Device, ts_ms: i64) -> Vec<(String, String)> {
    let rom = dev.rom_version.split('+').next().unwrap_or("");
    let ua = format!(
        "com.dragon.read.oversea.gp/{} (Linux; U; Android {}; zh_CN; {}; Build/{};tt-ok/3.12.13.4-tiktok)",
        dev.version_code, dev.os_version, dev.device_type, rom
    );
    vec![
        ("User-Agent".into(), ua),
        ("Accept".into(), "application/json; charset=utf-8,application/x-protobuf".into()),
        ("Accept-Encoding".into(), "identity".into()),
        ("sdk-version".into(), "2".into()),
        ("passport-sdk-version".into(), "50564".into()),
        ("lc".into(), "101".into()),
        ("x-tt-store-region".into(), "cn-zj".into()),
        ("x-tt-store-region-src".into(), "did".into()),
        ("x-vc-bdturing-sdk-version".into(), "3.7.2.cn".into()),
        ("x-xs-from-web".into(), "0".into()),
        ("X-Ss-Req-Ticket".into(), ts_ms.to_string()),
        ("x-reading-request".into(), format!("{ts_ms}-{}", random_hex(4))),
        ("Cookie".into(), format!("store-region=cn-zj; store-region-src=did; install_id={}", dev.install_id)),
    ]
}

struct ArgusStatic {
    simon_rk: [u64; 72],
    aes_key: [u8; 16],
    aes_iv: [u8; 16],
    empty_body_hash: [u8; 6],
}

fn argus_static() -> &'static ArgusStatic {
    static CACHE: OnceLock<ArgusStatic> = OnceLock::new();
    CACHE.get_or_init(|| {
        let mut inner_in = [0u8; 68];
        inner_in[..32].copy_from_slice(&SIGN_KEY);
        inner_in[32..36].copy_from_slice(&INNER_SALT);
        inner_in[36..68].copy_from_slice(&SIGN_KEY);
        let inner_key = sm3_32(&inner_in);
        let empty_sm3 = sm3_32(&[0u8; 16]);
        let mut empty_body_hash = [0u8; 6];
        empty_body_hash.copy_from_slice(&empty_sm3[..6]);
        ArgusStatic {
            simon_rk: simon_key_expansion(&inner_key),
            aes_key: Md5::digest(&SIGN_KEY[..16]).into(),
            aes_iv: Md5::digest(&SIGN_KEY[16..32]).into(),
            empty_body_hash,
        }
    })
}

#[inline]
fn sm3_32(data: &[u8]) -> [u8; 32] {
    Sm3::digest(data).into()
}

fn build_ladon_keys(md5_bytes: &[u8; 32]) -> [u64; 34] {
    let mut keys = [0u64; 34];
    let mut b0 = u64::from_le_bytes(md5_bytes[0..8].try_into().unwrap());
    let mut b8 = u64::from_le_bytes(md5_bytes[8..16].try_into().unwrap());
    let mut q = [
        u64::from_le_bytes(md5_bytes[16..24].try_into().unwrap()),
        u64::from_le_bytes(md5_bytes[24..32].try_into().unwrap()),
    ];
    keys[0] = b0;
    for i in 0..0x22usize {
        let x9 = b0;
        let x8 = (b8.rotate_right(8).wrapping_add(x9)) ^ (i as u64);
        let next_b0 = x8 ^ x9.rotate_right(61);
        if i + 1 < 34 {
            keys[i + 1] = next_b0;
        }
        b0 = next_b0;
        b8 = q[0];
        q[0] = q[1];
        q[1] = x8;
    }
    keys
}

pub fn encrypt_ladon(khronos: i64, random4: &[u8; 4]) -> String {
    use std::io::Write;
    let mut keygen = [0u8; 8];
    keygen[..4].copy_from_slice(random4);
    keygen[4..8].copy_from_slice(b"1967");
    let md5_raw = Md5::digest(keygen);
    let mut md5_hex = [0u8; 32];
    hex::encode_to_slice(md5_raw, &mut md5_hex).unwrap();
    let keys = build_ladon_keys(&md5_hex);

    let mut plain = [0u8; 64];
    let mut cur = std::io::Cursor::new(&mut plain[..]);
    write!(cur, "{khronos}-{LICENSE_ID}-{LADON_AID}").unwrap();
    let n = cur.position() as usize;
    let pad = 16 - (n % 16);
    plain[n..n + pad].fill(pad as u8);
    let total = n + pad;

    let mut out = [0u8; 68];
    out[..4].copy_from_slice(random4);
    for (idx, chunk) in plain[..total].as_chunks::<16>().0.iter().enumerate() {
        let mut d0 = u64::from_le_bytes(chunk[0..8].try_into().unwrap());
        let mut d1 = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
        for &h in &keys {
            d1 = h ^ d0.wrapping_add(d1.rotate_right(8));
            d0 = d1 ^ d0.rotate_right(0x3D);
        }
        let off = 4 + idx * 16;
        out[off..off + 8].copy_from_slice(&d0.to_le_bytes());
        out[off + 8..off + 16].copy_from_slice(&d1.to_le_bytes());
    }
    B64.encode(&out[..4 + total])
}

fn simon_key_expansion(key32: &[u8; 32]) -> [u64; 72] {
    let mut key = [0u64; 72];
    for i in 0..4 {
        key[i] = u64::from_le_bytes(key32[i * 8..i * 8 + 8].try_into().unwrap());
    }
    for i in 4..72 {
        let mut tmp = key[i - 1].rotate_right(3) ^ key[i - 3];
        tmp ^= tmp.rotate_right(1);
        let bit = (SIMON_Z >> ((i - 4) % 62)) & 1;
        key[i] = (!key[i - 4]) ^ tmp ^ bit ^ 3;
    }
    key
}

fn simon_encrypt_in_place(buf: &mut [u8], rk: &[u64; 72]) {
    for block in buf.as_chunks_mut::<16>().0 {
        let mut x = u64::from_le_bytes(block[0..8].try_into().unwrap());
        let mut y = u64::from_le_bytes(block[8..16].try_into().unwrap());
        for &k in rk {
            let tmp = y;
            y = x ^ (y.rotate_left(1) & y.rotate_left(8)) ^ y.rotate_left(2) ^ k;
            x = tmp;
        }
        block[0..8].copy_from_slice(&x.to_le_bytes());
        block[8..16].copy_from_slice(&y.to_le_bytes());
    }
}

fn push_varint(out: &mut Vec<u8>, v: u64) {
    let mut v = v & 0xFFFF_FFFF;
    while v >= 0x80 {
        out.push(((v & 0x7F) as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn push_pb_varint(out: &mut Vec<u8>, idx: u32, val: u64) {
    push_varint(out, (idx << 3) as u64);
    push_varint(out, val);
}

fn push_pb_bytes(out: &mut Vec<u8>, idx: u32, data: &[u8]) {
    push_varint(out, ((idx << 3) | 2) as u64);
    push_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

pub struct ArgusOpts<'a> {
    pub version_name: &'a str,
    pub device_type: &'a str,
    pub os_version: &'a str,
    pub rand_val: u32,
}

fn build_argus_pb(query: &str, timestamp: i64, device_id: &str, opts: &ArgusOpts) -> Vec<u8> {
    let st = argus_static();
    let qh = if query.is_empty() {
        st.empty_body_hash
    } else {
        let h = sm3_32(query.as_bytes());
        [h[0], h[1], h[2], h[3], h[4], h[5]]
    };
    let mut pb = Vec::with_capacity(192);
    push_pb_varint(&mut pb, 1, ((0x2020_0929u32) << 1) as u64);
    push_pb_varint(&mut pb, 2, 2);
    push_pb_varint(&mut pb, 3, opts.rand_val as u64);
    push_pb_bytes(&mut pb, 4, b"1967");
    push_pb_bytes(&mut pb, 5, device_id.as_bytes());
    push_pb_bytes(&mut pb, 6, b"1611921764");
    push_pb_bytes(&mut pb, 7, opts.version_name.as_bytes());
    push_pb_bytes(&mut pb, 8, SDK_VERSION_STR.as_bytes());
    push_pb_varint(&mut pb, 9, SDK_VERSION as u64);
    push_pb_bytes(&mut pb, 10, &[0u8; 8]);
    push_pb_varint(&mut pb, 11, 0);
    push_pb_varint(&mut pb, 12, ((timestamp as u32) << 1) as u64);
    push_pb_bytes(&mut pb, 13, &st.empty_body_hash);
    push_pb_bytes(&mut pb, 14, &qh);
    push_pb_varint(&mut pb, 20, 738);
    let mut sub23 = Vec::with_capacity(48);
    push_pb_bytes(&mut sub23, 1, opts.device_type.as_bytes());
    push_pb_bytes(&mut sub23, 2, opts.os_version.as_bytes());
    push_pb_bytes(&mut sub23, 3, b"googleplay");
    push_pb_varint(&mut sub23, 4, 0x4800_0000);
    push_pb_bytes(&mut pb, 23, &sub23);
    pb
}

pub fn encrypt_argus(query: &str, timestamp: i64, device_id: &str, opts: &ArgusOpts) -> String {
    let st = argus_static();
    let mut pb = build_argus_pb(query, timestamp, device_id, opts);
    let pad = 16 - (pb.len() % 16);
    pb.resize(pb.len() + pad, pad as u8);
    simon_encrypt_in_place(&mut pb, &st.simon_rk);

    const PREFIX: [u8; 8] = [0xF2, 0xF7, 0xFC, 0xFF, 0xF2, 0xF7, 0xFC, 0xFF];
    const HEAD: [u8; 9] = [0xA6, 0x6E, 0xAD, 0x9F, 0x77, 0x01, 0xD0, 0x0C, 0x18];
    let inner_len = 8 + pb.len();
    let mut buf = Vec::with_capacity(HEAD.len() + inner_len + 2);
    buf.extend_from_slice(&HEAD);
    buf.extend_from_slice(&PREFIX);
    buf.extend_from_slice(&pb);
    for (i, b) in buf[HEAD.len() + 8..].iter_mut().enumerate() {
        *b ^= PREFIX[i % 8];
    }
    buf[HEAD.len()..HEAD.len() + inner_len].reverse();
    buf.extend_from_slice(b"ao");

    let cipher = Aes128CbcEnc::new_from_slices(&st.aes_key, &st.aes_iv).expect("aes");
    let padded_len = (buf.len() / 16 + 1) * 16;
    if padded_len <= 510 {
        let mut raw = [0u8; 512];
        raw[0] = 0xF2;
        raw[1] = 0x81;
        let enc_len = cipher
            .encrypt_padded_b2b_mut::<Pkcs7>(&buf, &mut raw[2..])
            .expect("aes")
            .len();
        B64.encode(&raw[..2 + enc_len])
    } else {
        let encrypted = cipher.encrypt_padded_vec_mut::<Pkcs7>(&buf);
        let mut raw = Vec::with_capacity(2 + encrypted.len());
        raw.extend_from_slice(&[0xF2, 0x81]);
        raw.extend_from_slice(&encrypted);
        B64.encode(raw)
    }
}

pub fn sign_headers(
    query: &str,
    device_id: &str,
    opts: &ArgusOpts,
    khronos: i64,
) -> Vec<(String, String)> {
    let mut r = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut r);
    vec![
        ("X-Khronos".into(), khronos.to_string()),
        ("X-Ladon".into(), encrypt_ladon(khronos, r[..4].try_into().unwrap())),
        ("X-Helios".into(), encrypt_ladon(khronos, r[4..8].try_into().unwrap())),
        ("X-Argus".into(), encrypt_argus(query, khronos, device_id, opts)),
    ]
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn random_hex(n: usize) -> String {
    let mut buf = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

pub fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

pub async fn signed_json(
    http: &reqwest::Client,
    dev: &Device,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    extra_query: &[(&str, &str)],
) -> Result<serde_json::Value> {
    let ts_ms = now_millis();
    let mut params = build_common_query(dev, ts_ms);
    params.extend(extra_query.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())));
    let qs = encode_query(&params);

    let mut headers = build_unsigned_headers(dev, ts_ms);
    if body.is_some() {
        headers.push(("Content-Type".into(), "application/json".into()));
    }
    let opts = ArgusOpts {
        version_name: &dev.version_name,
        device_type: &dev.device_type,
        os_version: &dev.os_version,
        rand_val: rand::random::<u32>() & 0x7fff_ffff,
    };
    headers.extend(sign_headers(&qs, &dev.device_id, &opts, ts_ms / 1000));

    let url = format!("https://{HOST_COMMENT}{path}?{qs}");
    let mut req = if method.eq_ignore_ascii_case("POST") {
        http.post(&url)
    } else {
        http.get(&url)
    };
    for (k, v) in &headers {
        req = req.header(k, v);
    }
    if let Some(b) = body {
        req = req.body(serde_json::to_vec(b).context("commentapi serialize body")?);
    }
    let resp = req.send().await.context("commentapi request")?;
    let status = resp.status();
    let text = resp.text().await.context("commentapi body")?;
    if !status.is_success() {
        let preview: String = text.chars().take(300).collect();
        bail!("commentapi HTTP {status}: {preview}");
    }
    if text.trim().is_empty() {
        bail!("commentapi 空响应（签名可能失效或被风控）");
    }
    let v: serde_json::Value = serde_json::from_str(&text).context("commentapi json")?;
    let code = v.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
    if code != 0 {
        let msg = v.get("message").or_else(|| v.get("msg")).and_then(|m| m.as_str()).unwrap_or("");
        bail!("commentapi 错误 {code}: {msg}");
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_format() {
        let u = uuid_v4();
        assert_eq!(u.len(), 36);
        assert_eq!(u.as_bytes()[8], b'-');
        assert_eq!(u.as_bytes()[14], b'4');
        assert!(matches!(u.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    }

    #[test]
    fn query_encoding_keeps_star_plus_comma() {
        assert_eq!(
            encode_query(&[("resolution".into(), "1280*720".into())]),
            "resolution=1280*720"
        );
    }

    #[test]
    fn sm3_and_derive() {
        assert_eq!(
            hex::encode(sm3_32(b"")),
            "1ab21d8355cfa17f8e61194831e81a8f22bec8c728fefb747ed035eb5082aa2b"
        );
    }

    #[test]
    fn argus_pb_matches_reference() {
        let opts = ArgusOpts {
            version_name: "7.3.7.33",
            device_type: "P30",
            os_version: "12",
            rand_val: 123456789,
        };
        let pb = build_argus_pb("iid=1&device_id=2", 1764500000, "2", &opts);
        assert_eq!(hex::encode(&pb), "08d2a4808204100218959aef3a2204313936372a0132320a313631313932313736343a08372e332e372e333342147630342e30342e30352d6f762d616e64726f696448c094a04052080000000000000000580060c088e1920d6a06106e34a2b8c77206a045fb668165a001e205ba011b0a03503330120231321a0a676f6f676c65706c617920808080c004");
        let mut enc = pb;
        let pad = 16 - (enc.len() % 16);
        enc.resize(enc.len() + pad, pad as u8);
        simon_encrypt_in_place(&mut enc, &argus_static().simon_rk);
        assert_eq!(hex::encode(&enc), "a142e0e893c8a002d7c98b583831bb32441644c22454e1c915e30cca446ec8482224f6269d6d20904bb70346a6c8beb8ede3f8c5df5c229b222b8a74e705a25c3f692ba05ab9c9e1d216363353b6b84980ceec8f71568fb228de4b0434a0419d9a34fd4b046bed53f0d1a475479616db73c7247005d4e4edd545aadc1e7d17643ddbd05fc1b86b752694766aaa3eafb3");
    }

    #[test]
    fn sign_stable_no_panic() {
        let opts = ArgusOpts {
            version_name: "7.3.7.33",
            device_type: "P30",
            os_version: "12",
            rand_val: 123456789,
        };
        assert_eq!(
            encrypt_argus("iid=1&device_id=2", 1764500000, "2", &opts),
            "8oH09jiLS6l+kzSlpIAgMqnTdJ2HQQFeBsgN2LMy3/87RqDNHuYraZktW5SE28oXxw62nkQDKU5cgnV5LNDbccjg02WDdrcaM9l04aGcT4rG6+lXO2iOk9f1e/YZoXM7I1RULFttfVMZPvldIGIkkl/yLbegZW+37UWc3tLk+zyIC3Zjb2ZW3OjoxJEiOFOGHbsijzuXu4gNFoy9WoJtfObOzDXd1cOmcO/BXQAgEceCfQ=="
        );
    }
}
