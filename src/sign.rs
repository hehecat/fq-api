//! 番茄 App 协议签名与设备身份（commentapi / reading 通用）。
//!
//! 签名链路与公开分析一致：`X-Khronos` + `X-Ladon` + `X-Helios` + `X-Argus`。
//! 设备身份由 `log.snssdk.com` 的
//! `device_register` 接口匿名注册，拿到 `device_id` / `install_id` 后复用。
//!
//! 设备文件默认 `data/device.json`，可用 `FQ_DEVICE_FILE` 覆盖。
//!
//! 协议与算法参考（MIT）：waylon1662/fanqie-reader 的 `fq_sign_reference.py`
//! （其注释说明移植自公开的 fanqie.koplugin `reading/sign.lua`）。

use aes::Aes128;
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use cbc::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
use md5::{Digest as Md5Digest, Md5};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sm3::Sm3;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

type Aes128CbcEnc = cbc::Encryptor<Aes128>;

pub const HOST_COMMENT: &str = "api5-normal-sinfonlinec.fqnovel.com";
const REGISTER_HOST: &str = "log.snssdk.com";
const REGISTER_PATH: &str = "/service/2/device_register/";

const AID: i64 = 1967;
const LADON_AID: i64 = 3019;
const LICENSE_ID: i64 = 1_611_921_764;
const SDK_VERSION_STR: &str = "v04.04.05-ov-android";
const SDK_VERSION: i64 = 134_744_640;
const SIGN_KEY_HEX: &str = "ac1adaae95a7af94a5114ab3b3a97dd80050aa0a39314c40528caec95256c28c";
const INNER_SALT: [u8; 4] = [0xf2, 0x81, 0x61, 0x6f];

// ---------------------------------------------------------------------------
// 设备身份
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub device_id: String,
    pub install_id: String,
    #[serde(default)]
    pub cdid: String,
    #[serde(default)]
    pub openudid: String,
    #[serde(default)]
    pub clientudid: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    #[serde(default = "default_version_code")]
    pub version_code: String,
    #[serde(default = "default_version_name")]
    pub version_name: String,
    #[serde(default = "default_device_type")]
    pub device_type: String,
    #[serde(default = "default_device_brand")]
    pub device_brand: String,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_os_api")]
    pub os_api: String,
    #[serde(default = "default_os_version")]
    pub os_version: String,
    #[serde(default = "default_resolution")]
    pub resolution: String,
    #[serde(default = "default_dpi")]
    pub dpi: String,
    #[serde(default = "default_host_abi")]
    pub host_abi: String,
    #[serde(default = "default_rom")]
    pub rom_version: String,
}

fn default_channel() -> String {
    "43536163a".into()
}
fn default_version_code() -> String {
    "73733".into()
}
fn default_version_name() -> String {
    "7.3.7.33".into()
}
fn default_device_type() -> String {
    "P30".into()
}
fn default_device_brand() -> String {
    "HUAWEI".into()
}
fn default_language() -> String {
    "zh".into()
}
fn default_os_api() -> String {
    "31".into()
}
fn default_os_version() -> String {
    "12".into()
}
fn default_resolution() -> String {
    "1280*720".into()
}
fn default_dpi() -> String {
    "240".into()
}
fn default_host_abi() -> String {
    "arm64-v8a".into()
}
fn default_rom() -> String {
    "S643.217451.03386707".into()
}

impl Device {
    fn local_profile() -> Self {
        Self {
            device_id: String::new(),
            install_id: String::new(),
            cdid: uuid_v4(),
            openudid: random_hex(8),
            clientudid: uuid_v4(),
            channel: default_channel(),
            version_code: default_version_code(),
            version_name: default_version_name(),
            device_type: default_device_type(),
            device_brand: default_device_brand(),
            language: default_language(),
            os_api: default_os_api(),
            os_version: default_os_version(),
            resolution: default_resolution(),
            dpi: default_dpi(),
            host_abi: default_host_abi(),
            rom_version: default_rom(),
        }
    }
}

fn device_file() -> PathBuf {
    PathBuf::from(std::env::var("FQ_DEVICE_FILE").unwrap_or_else(|_| "data/device.json".into()))
}

fn load_device_from_disk() -> Option<Device> {
    let path = device_file();
    if !path.exists() {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let dev: Device = serde_json::from_str(&text).ok()?;
    if dev.device_id.is_empty() || dev.install_id.is_empty() {
        return None;
    }
    Some(dev)
}

fn save_device_to_disk(dev: &Device) -> Result<()> {
    let path = device_file();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, serde_json::to_vec_pretty(dev)?)?;
    Ok(())
}

/// 设备身份管理器：首次调用时注册，之后复用磁盘缓存。
#[derive(Clone)]
pub struct DeviceManager {
    http: reqwest::Client,
    inner: Arc<Mutex<Option<Device>>>,
}

impl DeviceManager {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            inner: Arc::new(Mutex::new(load_device_from_disk())),
        }
    }

    pub async fn get(&self) -> Result<Device> {
        let mut guard = self.inner.lock().await;
        if let Some(dev) = guard.as_ref() {
            return Ok(dev.clone());
        }
        let dev = self.register().await?;
        save_device_to_disk(&dev)?;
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
            dev.channel,
            dev.version_code,
            dev.version_name,
            dev.device_type,
            dev.device_brand,
            dev.language,
            dev.os_api,
            dev.os_version,
            dev.openudid,
            dev.version_code,
            dev.resolution,
            dev.dpi,
            dev.version_code,
            now,
            dev.cdid
        );
        let body = serde_json::json!({
            "magic_tag": "ss_app_log",
            "header": {
                "display_name": "番茄小说",
                "update_version_code": dev.version_code.parse::<i64>().unwrap_or(73733),
                "manifest_version_code": dev.version_code.parse::<i64>().unwrap_or(73733),
                "aid": AID,
                "channel": dev.channel,
                "package": "com.dragon.read",
                "app_version": dev.version_name,
                "version_code": dev.version_code.parse::<i64>().unwrap_or(73733),
                "sdk_version": "3.7.2.cn",
                "os": "Android",
                "os_version": dev.os_version,
                "os_api": dev.os_api.parse::<i64>().unwrap_or(31),
                "device_model": dev.device_type,
                "device_brand": dev.device_brand,
                "device_manufacturer": dev.device_brand,
                "cpu_abi": dev.host_abi,
                "density_dpi": dev.dpi.parse::<i64>().unwrap_or(240),
                "resolution": dev.resolution.replace('*', "x"),
                "language": dev.language,
                "timezone": 8,
                "access": "wifi",
                "not_request_sender": 0,
                "rom_version": dev.rom_version,
                "cdid": dev.cdid,
                "openudid": dev.openudid,
                "clientudid": dev.clientudid,
                "region": "CN",
                "tz_name": "Asia/Shanghai",
                "tz_offset": 28800,
                "sim_region": "cn",
                "req_id": uuid_v4(),
                "apk_first_install_time": now - 86_400_000,
                "is_system_app": 0,
                "sdk_flavor": "china"
            },
            "_gen_time": now
        });
        let ua = format!(
            "com.dragon.read/{} (Linux; U; Android {}; zh_CN; {}; Build/{};tt-ok/3.12.13.4-tiktok)",
            dev.version_code, dev.os_version, dev.device_type, dev.rom_version
        );
        let url = format!("https://{REGISTER_HOST}{REGISTER_PATH}?{qs}");
        let resp = self
            .http
            .post(&url)
            .header("Content-Type", "application/json; charset=utf-8")
            .header("User-Agent", ua)
            .header("Accept-Encoding", "identity")
            .json(&body)
            .send()
            .await
            .context("device_register request")?
            .error_for_status()
            .context("device_register status")?;
        let v: serde_json::Value = resp.json().await.context("device_register json")?;
        let pick = |keys: &[&str]| -> String {
            for k in keys {
                match v.get(*k) {
                    Some(serde_json::Value::String(s)) if !s.is_empty() => return s.clone(),
                    Some(serde_json::Value::Number(n)) => return n.to_string(),
                    _ => {}
                }
            }
            String::new()
        };
        dev.device_id = pick(&["device_id_str", "device_id"]);
        dev.install_id = pick(&["install_id_str", "install_id"]);
        if dev.device_id.is_empty() || dev.install_id.is_empty() {
            bail!("device_register 未返回 device_id: {}", v);
        }
        Ok(dev)
    }
}

fn mask_id(s: &str) -> String {
    if s.len() <= 6 {
        return "***".into();
    }
    format!("{}***{}", &s[..3], &s[s.len() - 3..])
}

// ---------------------------------------------------------------------------
// 公共 query / headers
// ---------------------------------------------------------------------------

pub fn build_common_query(dev: &Device, ts_ms: i64) -> Vec<(String, String)> {
    vec![
        ("iid".into(), dev.install_id.clone()),
        ("device_id".into(), dev.device_id.clone()),
        ("ac".into(), "wifi".into()),
        ("channel".into(), dev.channel.clone()),
        ("aid".into(), AID.to_string()),
        ("app_name".into(), "novelapp".into()),
        ("version_code".into(), dev.version_code.clone()),
        ("version_name".into(), dev.version_name.clone()),
        ("device_platform".into(), "android".into()),
        ("os".into(), "android".into()),
        ("ssmix".into(), "a".into()),
        ("device_type".into(), dev.device_type.clone()),
        ("device_brand".into(), dev.device_brand.clone()),
        ("language".into(), dev.language.clone()),
        ("os_api".into(), dev.os_api.clone()),
        ("os_version".into(), dev.os_version.clone()),
        ("manifest_version_code".into(), dev.version_code.clone()),
        ("resolution".into(), dev.resolution.clone()),
        ("dpi".into(), dev.dpi.clone()),
        ("update_version_code".into(), dev.version_code.clone()),
        ("_rticket".into(), ts_ms.to_string()),
        ("host_abi".into(), dev.host_abi.clone()),
        ("cdid".into(), dev.cdid.clone()),
        ("openudid".into(), dev.openudid.clone()),
    ]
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
        (
            "Accept".into(),
            "application/json; charset=utf-8,application/x-protobuf".into(),
        ),
        ("Accept-Encoding".into(), "identity".into()),
        ("sdk-version".into(), "2".into()),
        ("passport-sdk-version".into(), "50564".into()),
        ("lc".into(), "101".into()),
        ("x-tt-store-region".into(), "cn-zj".into()),
        ("x-tt-store-region-src".into(), "did".into()),
        ("x-vc-bdturing-sdk-version".into(), "3.7.2.cn".into()),
        ("x-xs-from-web".into(), "0".into()),
        ("X-Ss-Req-Ticket".into(), ts_ms.to_string()),
        (
            "x-reading-request".into(),
            format!("{ts_ms}-{}", random_hex(4)),
        ),
        (
            "Cookie".into(),
            format!(
                "store-region=cn-zj; store-region-src=did; install_id={}",
                dev.install_id
            ),
        ),
    ]
}

// ---------------------------------------------------------------------------
// 四神签名
// ---------------------------------------------------------------------------

const SIMON_Z: u64 = 0x3DC9_4C3A_046D_678B;

fn hmac_md5_bin(data: &[u8]) -> Vec<u8> {
    let mut h = Md5::new();
    h.update(data);
    h.finalize().to_vec()
}

fn md5_hex(data: &[u8]) -> String {
    hex::encode(hmac_md5_bin(data))
}

fn sm3_digest(data: &[u8]) -> Vec<u8> {
    let mut h = Sm3::new();
    h.update(data);
    h.finalize().to_vec()
}

fn pkcs7_pad(data: &[u8], block: usize) -> Vec<u8> {
    let pad = block - (data.len() % block);
    let mut out = data.to_vec();
    out.extend(vec![pad as u8; pad]);
    out
}

fn aes_cbc_encrypt(data: &[u8], key: &[u8], iv: &[u8]) -> Result<Vec<u8>> {
    let cipher = Aes128CbcEnc::new_from_slices(key, iv).map_err(|e| anyhow!("aes init: {e}"))?;
    Ok(cipher.encrypt_padded_vec_mut::<Pkcs7>(data))
}

fn ror64(v: u64, n: u32) -> u64 {
    v.rotate_right(n & 63)
}
fn rol64(v: u64, n: u32) -> u64 {
    v.rotate_left(n & 63)
}

// ----- Ladon -----

fn build_ladon_hash_table(md5hex_ascii: &str) -> [u8; 288] {
    let mut buf = [0u8; 288];
    let bytes = md5hex_ascii.as_bytes();
    let n = bytes.len().min(32);
    buf[..n].copy_from_slice(&bytes[..n]);
    let load = |b: &[u8; 288], off: usize| -> u64 {
        let mut v = 0u64;
        for i in 0..8 {
            v |= (b[off + i] as u64) << (i * 8);
        }
        v
    };
    let temp: Vec<u64> = (0..4).map(|i| load(&buf, i * 8)).collect();
    let mut b0 = temp[0];
    let mut b8 = temp[1];
    let mut queue = vec![temp[2], temp[3]];
    for i in 0..0x22usize {
        let x9 = b0;
        let mut x8 = ror64(b8, 8);
        x8 = x8.wrapping_add(x9);
        x8 ^= i as u64;
        queue.push(x8);
        x8 ^= ror64(x9, 61);
        let le = x8.to_le_bytes();
        for j in 0..8 {
            buf[(i + 1) * 8 + j] = le[j];
        }
        b0 = x8;
        b8 = queue.remove(0);
    }
    buf
}

fn encrypt_ladon_block(table: &[u8; 288], block: &[u8]) -> [u8; 16] {
    let mut data0 = u64::from_le_bytes(block[0..8].try_into().unwrap());
    let mut data1 = u64::from_le_bytes(block[8..16].try_into().unwrap());
    for i in 0..0x22usize {
        let mut h = 0u64;
        for j in 0..8 {
            h |= (table[i * 8 + j] as u64) << (j * 8);
        }
        data1 = h ^ data0.wrapping_add(ror64(data1, 8));
        data0 = data1 ^ ror64(data0, 0x3D);
    }
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&data0.to_le_bytes());
    out[8..].copy_from_slice(&data1.to_le_bytes());
    out
}

pub fn encrypt_ladon(khronos: i64, random4: &[u8; 4]) -> String {
    let data = format!("{khronos}-{LICENSE_ID}-{LADON_AID}");
    let mut keygen = random4.to_vec();
    keygen.extend_from_slice(AID.to_string().as_bytes());
    let table = build_ladon_hash_table(&md5_hex(&keygen));
    let padded = pkcs7_pad(data.as_bytes(), 16);
    let mut out = random4.to_vec();
    for chunk in padded.chunks(16) {
        out.extend_from_slice(&encrypt_ladon_block(&table, chunk));
    }
    B64.encode(out)
}

// ----- Simon / Argus -----

fn simon_key_expansion(key32: &[u8]) -> [u64; 72] {
    let mut key = [0u64; 72];
    for i in 0..4 {
        key[i] = u64::from_le_bytes(key32[i * 8..i * 8 + 8].try_into().unwrap());
    }
    for i in 4..72 {
        let mut tmp = ror64(key[i - 1], 3) ^ key[i - 3];
        tmp ^= ror64(tmp, 1);
        let bit = (SIMON_Z >> ((i - 4) % 62)) & 1;
        key[i] = (!key[i - 4]) ^ tmp ^ bit ^ 3;
    }
    key
}

fn simon_encrypt(data: &[u8], key32: &[u8]) -> Vec<u8> {
    let rk = simon_key_expansion(key32);
    let mut out = Vec::with_capacity(data.len());
    for block in data.chunks(16) {
        let mut x = u64::from_le_bytes(block[0..8].try_into().unwrap());
        let mut y = u64::from_le_bytes(block[8..16].try_into().unwrap());
        for k in rk.iter() {
            let tmp = y;
            let f = rol64(y, 1) & rol64(y, 8);
            y = x ^ f ^ rol64(y, 2) ^ k;
            x = tmp;
        }
        out.extend_from_slice(&x.to_le_bytes());
        out.extend_from_slice(&y.to_le_bytes());
    }
    out
}

fn derive_inner_key() -> Vec<u8> {
    let sign_key = hex::decode(SIGN_KEY_HEX).unwrap();
    let mut buf = Vec::new();
    buf.extend_from_slice(&sign_key);
    buf.extend_from_slice(&INNER_SALT);
    buf.extend_from_slice(&sign_key);
    sm3_digest(&buf)
}

fn get_body_hash(stub_hex: &str) -> [u8; 6] {
    let raw = if stub_hex.is_empty() {
        vec![0u8; 16]
    } else {
        hex::decode(stub_hex).unwrap_or_else(|_| vec![0u8; 16])
    };
    let h = sm3_digest(&raw);
    let mut out = [0u8; 6];
    out.copy_from_slice(&h[..6]);
    out
}

fn get_query_hash(query: &str) -> [u8; 6] {
    let h = if query.is_empty() {
        sm3_digest(&[0u8; 16])
    } else {
        sm3_digest(query.as_bytes())
    };
    let mut out = [0u8; 6];
    out.copy_from_slice(&h[..6]);
    out
}

fn varint(v: u64) -> Vec<u8> {
    let mut v = v & 0xFFFF_FFFF;
    let mut out = Vec::new();
    while v >= 0x80 {
        out.push(((v & 0x7F) as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
    out
}

fn pb_field(idx: u32, wire: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = varint(((idx << 3) | wire) as u64);
    out.extend_from_slice(payload);
    out
}

fn pb_varint(idx: u32, val: u64) -> Vec<u8> {
    pb_field(idx, 0, &varint(val))
}

fn pb_bytes(idx: u32, data: &[u8]) -> Vec<u8> {
    let mut payload = varint(data.len() as u64);
    payload.extend_from_slice(data);
    pb_field(idx, 2, &payload)
}

fn pb_str(idx: u32, s: &str) -> Vec<u8> {
    pb_bytes(idx, s.as_bytes())
}

fn encrypt_enc_pb(data: &[u8], length: usize) -> Vec<u8> {
    let mut d = vec![0u8; length];
    let n = data.len().min(length);
    d[..n].copy_from_slice(&data[..n]);
    let xa = &data[..8];
    for i in 8..length {
        d[i] ^= xa[i % 8];
    }
    d.reverse();
    d
}

pub struct ArgusOpts<'a> {
    pub version_name: &'a str,
    pub device_type: &'a str,
    pub os_version: &'a str,
    pub rand_val: u32,
}

fn build_argus_pb(query: &str, timestamp: i64, device_id: &str, opts: &ArgusOpts) -> Vec<u8> {
    let mut pb = Vec::new();
    pb.extend(pb_varint(1, ((0x2020_0929u32) << 1) as u64));
    pb.extend(pb_varint(2, 2));
    pb.extend(pb_varint(3, opts.rand_val as u64));
    pb.extend(pb_str(4, &AID.to_string()));
    pb.extend(pb_str(5, device_id));
    pb.extend(pb_str(6, &LICENSE_ID.to_string()));
    pb.extend(pb_str(7, opts.version_name));
    pb.extend(pb_str(8, SDK_VERSION_STR));
    pb.extend(pb_varint(9, SDK_VERSION as u64));
    pb.extend(pb_bytes(10, &[0u8; 8]));
    pb.extend(pb_varint(11, 0));
    pb.extend(pb_varint(12, ((timestamp as u32) << 1) as u64));
    pb.extend(pb_bytes(13, &get_body_hash("")));
    pb.extend(pb_bytes(14, &get_query_hash(query)));
    pb.extend(pb_varint(20, 738));
    let mut sub23 = Vec::new();
    sub23.extend(pb_str(1, opts.device_type));
    sub23.extend(pb_str(2, opts.os_version));
    sub23.extend(pb_str(3, "googleplay"));
    sub23.extend(pb_varint(4, 0x4800_0000));
    pb.extend(pb_bytes(23, &sub23));
    pb
}

pub fn encrypt_argus(query: &str, timestamp: i64, device_id: &str, opts: &ArgusOpts) -> String {
    let pb = build_argus_pb(query, timestamp, device_id, opts);
    let padded = pkcs7_pad(&pb, 16);
    let enc_pb = simon_encrypt(&padded, &derive_inner_key());

    let prefix: [u8; 8] = [0xF2, 0xF7, 0xFC, 0xFF, 0xF2, 0xF7, 0xFC, 0xFF];
    let mut un = Vec::with_capacity(8 + enc_pb.len());
    un.extend_from_slice(&prefix);
    un.extend_from_slice(&enc_pb);
    let inner = encrypt_enc_pb(&un, enc_pb.len() + 8);

    let head: [u8; 9] = [0xA6, 0x6E, 0xAD, 0x9F, 0x77, 0x01, 0xD0, 0x0C, 0x18];
    let mut buf = Vec::with_capacity(head.len() + inner.len() + 2);
    buf.extend_from_slice(&head);
    buf.extend_from_slice(&inner);
    buf.extend_from_slice(b"ao");

    let sign_key = hex::decode(SIGN_KEY_HEX).unwrap();
    let aes_key = hmac_md5_bin(&sign_key[..16]);
    let aes_iv = hmac_md5_bin(&sign_key[16..32]);
    let encrypted = aes_cbc_encrypt(&buf, &aes_key, &aes_iv).expect("aes");
    let mut raw = vec![0xF2, 0x81];
    raw.extend_from_slice(&encrypted);
    B64.encode(raw)
}

pub fn sign_headers(
    query: &str,
    device_id: &str,
    opts: &ArgusOpts,
    khronos: i64,
) -> Vec<(String, String)> {
    let mut ladon_rand = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut ladon_rand);
    let mut helios_rand = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut helios_rand);
    vec![
        ("X-Khronos".into(), khronos.to_string()),
        ("X-Ladon".into(), encrypt_ladon(khronos, &ladon_rand)),
        ("X-Helios".into(), encrypt_ladon(khronos, &helios_rand)),
        (
            "X-Argus".into(),
            encrypt_argus(query, khronos, device_id, opts),
        ),
    ]
}

// ---------------------------------------------------------------------------
// 签名请求
// ---------------------------------------------------------------------------

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

pub fn random_hex(n: usize) -> String {
    hex::encode(random_bytes(n))
}

pub fn uuid_v4() -> String {
    let mut b = random_bytes(16);
    b[7] = (b[7] & 0x0f) | 0x40;
    b[9] = (b[9] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// 带四神签名的 commentapi 请求，返回 `data` 字段（已校验 code==0）。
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
    for (k, v) in extra_query {
        params.push(((*k).to_string(), (*v).to_string()));
    }
    let qs = encode_query(&params);

    let mut headers = build_unsigned_headers(dev, ts_ms);
    if body.is_some() {
        headers.push(("Content-Type".into(), "application/json".into()));
    }
    let opts = ArgusOpts {
        version_name: &dev.version_name,
        device_type: &dev.device_type,
        os_version: &dev.os_version,
        rand_val: (rand::random::<u32>() & 0x7fff_ffff),
    };
    headers.extend(sign_headers(&qs, &dev.device_id, &opts, ts_ms / 1000));
    // 注意：commentapi 的 POST 不能带 x-ss-stub（带上会回 110001），
    // X-Argus 的 body hash 也按空 body 计算——与已验证的公开实现一致。

    tracing::debug!("commentapi request: {method} {path}");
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
        bail!("commentapi HTTP {status}: {}", &text[..text.len().min(300)]);
    }
    if text.trim().is_empty() {
        bail!("commentapi 空响应（签名可能失效或被风控）");
    }
    let v: serde_json::Value = serde_json::from_str(&text).context("commentapi json")?;
    let code = v.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
    if code != 0 {
        let msg = v
            .get("message")
            .or_else(|| v.get("msg"))
            .and_then(|m| m.as_str())
            .unwrap_or("");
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
    }

    #[test]
    fn query_encoding_keeps_star_plus_comma() {
        let q = encode_query(&[("resolution".into(), "1280*720".into())]);
        assert_eq!(q, "resolution=1280*720");
    }

    #[test]
    fn sm3_and_derive() {
        assert_eq!(
            hex::encode(sm3_digest(b"")),
            "1ab21d8355cfa17f8e61194831e81a8f22bec8c728fefb747ed035eb5082aa2b"
        );
        assert_eq!(
            hex::encode(derive_inner_key()),
            "fc78e0a9657a0c748ce51559903ccf03510e51d3cff232d71343e88a321c5304"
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
        let padded = pkcs7_pad(&pb, 16);
        let enc = simon_encrypt(&padded, &derive_inner_key());
        assert_eq!(hex::encode(&enc), "a142e0e893c8a002d7c98b583831bb32441644c22454e1c915e30cca446ec8482224f6269d6d20904bb70346a6c8beb8ede3f8c5df5c229b222b8a74e705a25c3f692ba05ab9c9e1d216363353b6b84980ceec8f71568fb228de4b0434a0419d9a34fd4b046bed53f0d1a475479616db73c7247005d4e4edd545aadc1e7d17643ddbd05fc1b86b752694766aaa3eafb3");
        let prefix: [u8; 8] = [0xF2, 0xF7, 0xFC, 0xFF, 0xF2, 0xF7, 0xFC, 0xFF];
        let mut un = prefix.to_vec();
        un.extend_from_slice(&enc);
        let inner = encrypt_enc_pb(&un, enc.len() + 8);
        assert_eq!(hex::encode(&inner), "4c53c958958a63d48a974f33a02c2ccf9beb8aec2356b227121823f78fd8308124ea61b58a582602ac119cf6b401c36862bd57c6fbb729da4d73a18370103972b64441a1cccae1201e354ea85fd79ecda35ef2158b76dcd064deab2d3a04141f47423f54b9ff40b96fdc9a6fd90ad3d0b73499b635f014e7361da3d63db8e1b6cd47c6caa7773e25fd5c3f61171cb553fffcf7f2fffcf7f2");
    }

    #[test]
    fn sign_stable_no_panic() {
        let opts = ArgusOpts {
            version_name: "7.3.7.33",
            device_type: "P30",
            os_version: "12",
            rand_val: 123456789,
        };
        let a = encrypt_argus("iid=1&device_id=2", 1764500000, "2", &opts);
        assert_eq!(
            a,
            "8oH09jiLS6l+kzSlpIAgMqnTdJ2HQQFeBsgN2LMy3/87RqDNHuYraZktW5SE28oXxw62nkQDKU5cgnV5LNDbccjg02WDdrcaM9l04aGcT4rG6+lXO2iOk9f1e/YZoXM7I1RULFttfVMZPvldIGIkkl/yLbegZW+37UWc3tLk+zyIC3Zjb2ZW3OjoxJEiOFOGHbsijzuXu4gNFoy9WoJtfObOzDXd1cOmcO/BXQAgEceCfQ=="
        );
    }
}
