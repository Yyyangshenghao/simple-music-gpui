//! 汽水账号：抖音开放平台车机扫码授权（OAuth 扫码 → access_code → P-256 票据签名），
//! 协议移植自旧版 Simple Music 依赖的 qishui-music-api（sayqz，MIT）。
//! 会话独立于听歌音源，保存在数据目录下仅本人可读的文件，重启后恢复并向平台核验。
mod modes;
pub(crate) use modes::{ListeningMode, listening_modes, preference_modes};
mod playlists;
mod search;
pub(crate) use playlists::{PlaylistDetailCursor, PlaylistDetailPage, PlaylistItem, PlaylistPage};
pub(crate) use search::{guest_search, search_songs};

use super::{
    QrStatus, Value, client,
    login::nickname,
    read_json,
    vault::{FileVault, Vault},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const UA: &str = "LunaOpenSDK/1.0.10";
const PREFIX: &str = "/api/luna/v1/platform";
const CLIENT_KEY: &str = "aw4bbxfujo741d09";
const FORMAT: &str = "simple-music-gpui-qishui-session";
const MAX_FIELD: usize = 16 * 1024;
const QR_LIFETIME: Duration = Duration::from_secs(300);
const RENEW_BEFORE_MS: u64 = 3_600_000;
// 平台明确表示凭据失效的错误码，只有这些才退出账号。
const AUTH_CODES: [i64; 4] = [28001003, 28001007, 28001008, 10007];
const COMMON: [(&str, &str); 18] = [
    ("aid", "765213"),
    ("app_id", "765213"),
    ("app_name", "byte_autoservice_lite"),
    ("version_code", "100010"),
    ("version_name", "1.0.10"),
    ("channel", "bydSong"),
    ("sdk_aid", "753999"),
    ("caller_name", "luna_open_sdk"),
    ("sdk_version_code", "100000100"),
    ("sdk_version_name", "0.0.1"),
    ("sdk_channel", "Test"),
    ("vehicle_type", "BYD"),
    ("device_brand", "BYD"),
    ("device_type", "BYD"),
    ("device_platform", "android"),
    ("resolution", "1920x1080"),
    ("os_version", "13"),
    ("ac", "wifi"),
];
// app_identity 为 md5("com.luna.music.car")。
const QR_PARAMS: [(&str, &str); 13] = [
    ("aid", "1128"),
    ("client_key", CLIENT_KEY),
    (
        "scope",
        "user_info,luna.openapi.platform.interaction,luna.openapi.platform.me_tab,luna.commerce.openapi_platform.vip_info",
    ),
    ("state", ""),
    ("next", ""),
    ("jump_type", "native"),
    ("optional_scope_check", ""),
    ("optional_scope_uncheck", ""),
    (
        "customize_params",
        r#"{"source":"pc_auth","not_skip_confirm":"true"}"#,
    ),
    ("source_from", "native"),
    ("device_platform", "android"),
    ("app_identity", "82a0737a3f8d93d9958c8a7938bbc365"),
    ("signature", "cf9024ea72d9c71813238b13ea107a3d"),
];

#[derive(Clone, Debug, PartialEq)]
struct Credential {
    device_id: String,
    user_id: String,
    nickname: String,
    ticket: String,
    // P-256 私钥标量（十六进制），只用于给本账号的请求签名。
    guard_key: String,
    guard_cert: String,
    guard_ts_sign: String,
    access_code: String,
    open_id: String,
    expires_at: u64,
}

#[derive(Default)]
struct State {
    epoch: u64,
    device_id: String,
    // 本次运行已读过保存的文件（启动恢复或首次扫码时），之后不再用文件覆盖内存状态。
    loaded: bool,
    credential: Option<Credential>,
    notice: Option<String>,
}

enum Op {
    Save(Vec<u8>),
    Flush(mpsc::SyncSender<()>),
}

// 写盘在专用线程串行执行：入队在状态锁内，顺序与账号版本一致；界面线程和状态锁都不等磁盘。
struct Store {
    file: FileVault,
    sender: mpsc::Sender<Op>,
    failure: Arc<Mutex<Option<String>>>,
}

#[derive(Default)]
pub struct QishuiAccount {
    radio: Mutex<modes::RadioState>,
    read_token: Mutex<Option<GuestToken>>,
    state: Mutex<State>,
    store: OnceLock<Store>,
}

pub struct QishuiQr {
    pub url: String,
    token: String,
    deadline: Instant,
    epoch: u64,
    device_id: String,
    cancelled: AtomicBool,
}

#[derive(Debug, PartialEq)]
enum Failure {
    // 网络、HTTP 状态或响应无法解析：保留会话，稍后再试。
    Network(String),
    // 平台给出错误码；auth 为 true 表示凭据被明确拒绝。
    Rejected { auth: bool, code: i64 },
}

impl Failure {
    fn message(&self, stage: &str) -> String {
        match self {
            Self::Network(reason) => format!("汽水音乐{stage}失败：{reason}"),
            Self::Rejected { code, .. } => format!("汽水音乐{stage}被拒绝（{code}）"),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_millis() as u64)
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0; N];
    getrandom::getrandom(&mut bytes).map_err(|_| "无法生成随机数")?;
    Ok(bytes)
}

fn new_device_id() -> Result<String, String> {
    let value =
        u64::from_be_bytes(random()?) % 9_000_000_000_000_000_000 + 1_000_000_000_000_000_000;
    Ok(value.to_string())
}

fn params(device_id: &str) -> Vec<(&'static str, String)> {
    let nonce = random::<2>().map_or(0, u16::from_be_bytes);
    let mut values: Vec<_> = COMMON
        .iter()
        .map(|(key, value)| (*key, (*value).to_string()))
        .collect();
    values.extend([
        ("device_id", device_id.to_string()),
        ("did", device_id.to_string()),
        ("iid", device_id.to_string()),
        ("vehicle_id", format!("qishui-{device_id}")),
        ("_timestamp", (now_ms() / 1000).to_string()),
        ("_nonce", nonce.to_string()),
    ]);
    values
}

/// 平台业务错误码：err_no 或 data.error_code 非 0 即失败。
fn checked(value: Value) -> Result<Value, Failure> {
    if !value.is_object() {
        return Err(Failure::Network("响应格式无效".into()));
    }
    let code = |field: &Value| {
        field
            .as_i64()
            .or_else(|| field.as_str().and_then(|text| text.parse().ok()))
    };
    let code = code(&value["err_no"])
        .or_else(|| code(&value["data"]["error_code"]))
        .unwrap_or(0);
    if code != 0 {
        return Err(Failure::Rejected {
            auth: AUTH_CODES.contains(&code),
            code,
        });
    }
    Ok(value)
}

fn send(
    request: reqwest::blocking::RequestBuilder,
) -> Result<reqwest::blocking::Response, Failure> {
    request
        .header("User-Agent", UA)
        .send()
        .map_err(|_| Failure::Network("请求失败或超时".into()))
}

fn json(response: reqwest::blocking::Response) -> Result<Value, Failure> {
    checked(read_json(response).map_err(Failure::Network)?)
}

/// 接口有时把结果包在 data 里，有时直接放在顶层。
fn payload(value: &Value) -> &Value {
    if value["data"].is_object() {
        &value["data"]
    } else {
        value
    }
}

fn field(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    (!text.is_empty() && text.len() <= MAX_FIELD && !text.chars().any(char::is_control))
        .then_some(text)
}

fn expiry(raw: &Value, now: u64) -> Result<u64, String> {
    let value = raw
        .as_f64()
        .or_else(|| raw.as_str().and_then(|text| text.parse().ok()))
        .unwrap_or(0.0);
    let expires = if value > 1e12 {
        value as u64
    } else if value > 1e9 {
        (value * 1000.0) as u64
    } else if value > 0.0 {
        now + (value * 1000.0) as u64
    } else {
        now + 6 * RENEW_BEFORE_MS
    };
    (expires > now)
        .then_some(expires)
        .ok_or("汽水音乐返回的授权已过期".into())
}

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let mut out = vec![tag];
    match body.len() {
        len @ 0..128 => out.push(len as u8),
        len @ 128..256 => out.extend([0x81, len as u8]),
        len => out.extend([0x82, (len >> 8) as u8, len as u8]),
    }
    out.extend(body);
    out
}

fn signing_key(hex: &str) -> Result<SigningKey, String> {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| {
            hex.get(at..at + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        })
        .collect::<Option<_>>()
        .filter(|bytes: &Vec<u8>| bytes.len() == 32)
        .ok_or("保存的汽水签名密钥无效")?;
    SigningKey::from_slice(&bytes).map_err(|_| "保存的汽水签名密钥无效".into())
}

fn key_hex(key: &SigningKey) -> String {
    key.to_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn sign_der(key: &SigningKey, message: &[u8]) -> Vec<u8> {
    let signature: Signature = key.sign(message);
    signature.to_der().as_bytes().to_vec()
}

/// 为本次授权生成新的 P-256 密钥和 PKCS#10 证书请求（Base64 后的 PEM）。
fn new_guard() -> Result<(SigningKey, String), String> {
    let key = loop {
        if let Ok(key) = SigningKey::from_slice(&random::<32>()?) {
            break key;
        }
    };
    let point = key.verifying_key().to_encoded_point(false);
    // SubjectPublicKeyInfo：id-ecPublicKey + prime256v1，后接未压缩公钥。
    let algorithm = der(
        0x30,
        &[
            &der(0x06, &[&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]]),
            &der(0x06, &[&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]]),
        ],
    );
    let spki = der(0x30, &[&algorithm, &der(0x03, &[&[0], point.as_bytes()])]);
    let names: Vec<Vec<u8>> = [(3u8, "bd-ticket-guard"), (11, ""), (10, "")]
        .iter()
        .map(|(id, value)| {
            der(
                0x31,
                &[&der(
                    0x30,
                    &[
                        &der(0x06, &[&[0x55, 4, *id]]),
                        &der(0x0c, &[value.as_bytes()]),
                    ],
                )],
            )
        })
        .collect();
    let subject = der(0x30, &names.iter().map(Vec::as_slice).collect::<Vec<_>>());
    let info = der(
        0x30,
        &[&der(0x02, &[&[0]]), &subject, &spki, &der(0xa0, &[])],
    );
    let ecdsa_sha256 = der(
        0x30,
        &[&der(
            0x06,
            &[&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]],
        )],
    );
    let request = der(
        0x30,
        &[
            &info,
            &ecdsa_sha256,
            &der(0x03, &[&[0], &sign_der(&key, &info)]),
        ],
    );
    let body = B64.encode(request);
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(64)
        .map(|line| std::str::from_utf8(line).unwrap_or_default())
        .collect();
    let pem = format!(
        "-----BEGIN CERTIFICATE REQUEST-----\n{}\n-----END CERTIFICATE REQUEST-----\n",
        lines.join("\n")
    );
    Ok((key, B64.encode(pem)))
}

/// 账号请求的票据签名头：对 ticket、路径和时间戳签名。
fn guard_headers(
    credential: &Credential,
    path: &str,
) -> Result<Vec<(&'static str, String)>, String> {
    let key = signing_key(&credential.guard_key)?;
    let timestamp = now_ms() / 1000;
    let content = format!(
        "ticket={}&path={PREFIX}{path}&timestamp={timestamp}",
        credential.ticket
    );
    let data = json!({
        "ts_sign": credential.guard_ts_sign,
        "req_content": "ticket,path,timestamp",
        "req_sign": B64.encode(sign_der(&key, content.as_bytes())),
        "timestamp": timestamp,
    });
    Ok(vec![
        ("access-token", credential.ticket.clone()),
        ("bd-ticket-guard-version", "1".into()),
        ("bd-ticket-guard-client-cert", credential.guard_cert.clone()),
        ("bd-ticket-guard-client-data", B64.encode(data.to_string())),
    ])
}

/// 解析 bd-ticket-guard-server-data：返回 ticket、ts_sign 与客户端证书。
fn read_guard(raw: &str) -> Option<(String, String, String)> {
    if raw.is_empty() || raw.len() > 65536 {
        return None;
    }
    let data: Value = serde_json::from_slice(&B64.decode(raw).ok()?).ok()?;
    let ticket = field(&data["ticket"])?;
    let ts_sign = field(&data["ts_sign"])?;
    // PEM 证书本身带换行，不能按普通字段过滤控制字符。
    let cert = data["client_cert"]
        .as_str()
        .filter(|cert| !cert.is_empty() && cert.len() <= MAX_FIELD)?
        .to_string();
    let cert = if cert.contains("-----BEGIN") {
        B64.encode(cert)
    } else {
        cert
    };
    Some((ticket, ts_sign, cert))
}

/// access_code 换取票据；首次授权带证书请求，续期沿用已签发的证书。
fn ticket(
    access: &Value,
    key: &SigningKey,
    proof: (&'static str, &str),
    device_id: &str,
    fallback_open_id: &str,
) -> Result<Credential, Failure> {
    let invalid = |reason: &str| Failure::Network(reason.into());
    let access_code = field(&access["access_code"]).ok_or_else(|| invalid("未返回授权码"))?;
    let open_id = field(&access["open_id"])
        .or_else(|| field(&access["open_uid"]))
        .unwrap_or_else(|| fallback_open_id.to_string());
    let expires_at =
        expiry(&access["expires_time"], now_ms()).map_err(|_| invalid("授权已过期"))?;
    let response = send(
        client()
            .map_err(Failure::Network)?
            .post("https://open-client.douyin.com/passport/open/get_access_ticket/")
            .query(&[
                ("aid", "1128"),
                ("client_key", CLIENT_KEY),
                ("device_platform", "android"),
            ])
            .header("bd-ticket-guard-version", "1")
            .header(proof.0, proof.1)
            .form(&[
                ("access_code", access_code.as_str()),
                ("open_id", open_id.as_str()),
            ]),
    )?;
    let guard = response
        .headers()
        .get("bd-ticket-guard-server-data")
        .and_then(|value| value.to_str().ok())
        .and_then(read_guard);
    // 平台错误码（含凭据失效）原样保留，续期时据此决定是否退出。
    json(response)?;
    let (ticket, guard_ts_sign, guard_cert) = guard.ok_or_else(|| invalid("未返回账号票据"))?;
    Ok(Credential {
        device_id: device_id.into(),
        user_id: String::new(),
        nickname: String::new(),
        ticket,
        guard_key: key_hex(key),
        guard_cert,
        guard_ts_sign,
        access_code,
        open_id,
        expires_at,
    })
}

/// 用账号票据读取资料，返回账号 ID 与昵称。
fn account(credential: &Credential) -> Result<(String, String), Failure> {
    let path = "/me/info/";
    let headers = guard_headers(credential, path).map_err(Failure::Network)?;
    let mut common = serde_json::Map::new();
    if !credential.user_id.is_empty() {
        common.insert("user_id".into(), credential.user_id.clone().into());
    }
    let mut request = client()
        .map_err(Failure::Network)?
        .post(format!("https://open.douyin.com{PREFIX}{path}"))
        .query(&params(&credential.device_id))
        .json(&json!({"common_params": common}));
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let value = json(send(request)?)?;
    let user = &value["data"]["my_info"];
    let id = field(&user["id"]).ok_or(Failure::Network("未返回账号资料".into()))?;
    let name = nickname(&user["nickname"]).unwrap_or_else(|| "汽水用户".into());
    Ok((id, name))
}

/// 游客公开读取（搜索等车机曲库接口）：匿名 client_token，不带账号票据、Cookie 或用户 ID。
/// 设备标识只在本进程内随机生成，与账号会话文件里的设备标识无关；令牌按平台给出的有效期复用。
struct GuestToken {
    device_id: String,
    token: Option<(String, Instant)>,
}

fn guest() -> &'static Mutex<Option<GuestToken>> {
    static GUEST: OnceLock<Mutex<Option<GuestToken>>> = OnceLock::new();
    GUEST.get_or_init(|| Mutex::new(None))
}

/// 取（必要时换取）游客令牌；`stale` 为刚被平台拒绝的令牌，只丢弃仍是它的缓存，不误删并发换来的新令牌。
fn device_token(
    cache: &Mutex<Option<GuestToken>>,
    device: Option<&str>,
    stale: Option<&str>,
) -> Result<(String, String), Failure> {
    let mut slot = cache.lock().unwrap_or_else(|poison| poison.into_inner());
    if slot
        .as_ref()
        .is_none_or(|entry| device.is_some_and(|id| id != entry.device_id))
    {
        *slot = Some(GuestToken {
            device_id: match device {
                Some(id) => id.to_owned(),
                None => new_device_id().map_err(Failure::Network)?,
            },
            token: None,
        });
    }
    let state = slot.as_mut().expect("刚写入");
    if let Some((token, _)) = &state.token
        && stale == Some(token.as_str())
    {
        state.token = None;
    }
    if let Some((token, until)) = &state.token
        && Instant::now() < *until
    {
        return Ok((state.device_id.clone(), token.clone()));
    }
    let mut query = params(&state.device_id);
    query.push(("trigger_type", "cold_start".into()));
    let value = json(send(
        client()
            .map_err(Failure::Network)?
            .get(format!("https://open.qishui.com{PREFIX}/client/token/get/"))
            .query(&query),
    )?)?;
    let token =
        field(&payload(&value)["client_token"]).ok_or(Failure::Network("未返回游客令牌".into()))?;
    // 平台给的是绝对秒数；缺失或异常时只用 10 分钟，并提前 1 分钟换新。
    let now = now_ms() / 1000;
    let left = payload(&value)["expires_time"]
        .as_u64()
        .filter(|expires| *expires > now)
        .map_or(600, |expires| (expires - now).min(86_400));
    let until = Instant::now() + Duration::from_secs(left.saturating_sub(60).max(30));
    state.token = Some((token.clone(), until));
    Ok((state.device_id.clone(), token))
}

/// 以游客身份调用只读的车机接口，返回 `data`。令牌过期（28001008）时换新重试一次。
pub(crate) fn guest_read(path: &str, body: Value) -> Result<Value, String> {
    token_read(path, body, guest(), None, None, "游客读取", || true)
}

fn token_read(
    path: &str,
    mut body: Value,
    cache: &Mutex<Option<GuestToken>>,
    device: Option<&str>,
    user: Option<&str>,
    stage: &str,
    current: impl Fn() -> bool,
) -> Result<Value, String> {
    body["common_params"] = user.map_or_else(|| json!({}), |id| json!({"user_id":id}));
    let mut stale: Option<String> = None;
    for attempt in 0..2 {
        let (device_id, token) =
            device_token(cache, device, stale.as_deref()).map_err(|error| error.message(stage))?;
        if !current() {
            return Err("汽水音乐账号已变化，请重新读取".into());
        }
        let result = send(
            client()
                .map_err(|error| Failure::Network(error).message(stage))?
                .post(format!("https://open.douyin.com{PREFIX}{path}"))
                .query(&params(&device_id))
                .header("access-token", token.as_str())
                .json(&body),
        )
        .and_then(json);
        match result {
            Ok(value) if value["data"].is_object() => return Ok(value["data"].clone()),
            Ok(_) => return Err(Failure::Network("未返回数据".into()).message(stage)),
            Err(Failure::Rejected { code: 28001008, .. }) if attempt == 0 => stale = Some(token),
            Err(error) => return Err(error.message(stage)),
        }
    }
    Err(Failure::Network("游客令牌失效".into()).message(stage))
}

/// 汽水图片由图床前缀、对象路径和缩图模板拼成；只接受汽水自己的 douyinpic 图床与安全字符，
/// 拼出的地址不带查询参数，仍需通过封面缓存的地址校验。
pub(crate) fn qishui_cover(image: &Value) -> Option<String> {
    let (base, uri, template) = qishui_image_parts(image)?;
    let template = template.unwrap_or("tplv-b829550vbb");
    Some(format!("{base}{uri}~{template}-resize:300:300.jpg"))
}

fn qishui_image_parts(image: &Value) -> Option<(&str, &str, Option<&str>)> {
    let uri = image["uri"].as_str().filter(|uri| {
        (1..=200).contains(&uri.len())
            && !uri.contains("..")
            && uri
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b))
    })?;
    let base = image["urls"].as_array()?.iter().find_map(|url| {
        let url = url.as_str()?;
        let host = url.strip_prefix("https://")?.strip_suffix("/img/")?;
        crate::artwork::qishui_image_host(host).then_some(url)
    })?;
    let template = image["template_prefix"].as_str().filter(|template| {
        template.len() <= 40
            && template.strip_prefix("tplv-").is_some_and(|rest| {
                !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric())
            })
    });
    Some((base, uri, template))
}

/// 搜索批次标识：UUID v4 形状的随机串，同一次搜索的翻页共用。
fn search_id() -> Result<String, String> {
    let mut raw = random::<16>()?;
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    let hex: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

fn encode(device_id: &str, credential: Option<&Credential>) -> Vec<u8> {
    let session = credential.map(|c| {
        json!({
            "user_id": c.user_id, "nickname": c.nickname, "ticket": c.ticket,
            "guard_key": c.guard_key, "guard_cert": c.guard_cert, "guard_ts_sign": c.guard_ts_sign,
            "access_code": c.access_code, "open_id": c.open_id, "expires_at": c.expires_at,
            "device_id": c.device_id,
        })
    });
    json!({"format": FORMAT, "version": 1, "device_id": device_id, "session": session})
        .to_string()
        .into_bytes()
}

fn is_device_id(value: &str) -> bool {
    value.len() == 19 && value.bytes().all(|b| b.is_ascii_digit()) && !value.starts_with('0')
}

fn decode(bytes: &[u8]) -> Option<(String, Option<Credential>)> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    if value["format"].as_str() != Some(FORMAT) || value["version"].as_u64() != Some(1) {
        return None;
    }
    let device_id = value["device_id"]
        .as_str()
        .filter(|id| is_device_id(id))?
        .to_string();
    let s = &value["session"];
    let credential = (|| {
        let credential = Credential {
            device_id: s["device_id"]
                .as_str()
                .filter(|id| is_device_id(id))?
                .into(),
            user_id: field(&s["user_id"])?,
            nickname: nickname(&s["nickname"])?,
            ticket: field(&s["ticket"])?,
            guard_key: field(&s["guard_key"])?,
            guard_cert: field(&s["guard_cert"])?,
            guard_ts_sign: field(&s["guard_ts_sign"])?,
            access_code: field(&s["access_code"])?,
            open_id: s["open_id"].as_str().unwrap_or_default().into(),
            expires_at: s["expires_at"].as_u64()?,
        };
        signing_key(&credential.guard_key).ok()?;
        Some(credential)
    })();
    Some((device_id, credential))
}

impl QishuiAccount {
    /// 启用本地保存；重复调用只保留第一次的路径。
    pub fn enable_store(&self, path: PathBuf) {
        if self.store.get().is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel::<Op>();
        let failure = Arc::new(Mutex::new(None));
        let worker = (FileVault(path.clone()), failure.clone());
        let started = std::thread::Builder::new()
            .name("qishui-session".into())
            .spawn(move || {
                let (file, failure) = worker;
                for op in receiver {
                    match op {
                        Op::Save(bytes) => {
                            // 后一次写入成功即覆盖文件内容，之前的失败不再成立。
                            *failure.lock().unwrap() = file
                                .save(&bytes)
                                .err()
                                .map(|_| "汽水音乐登录未能保存到本地，重启后需重新扫码".into());
                        }
                        Op::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            });
        if started.is_ok() {
            let _ = self.store.set(Store {
                file: FileVault(path),
                sender,
                failure,
            });
        }
    }

    /// 等待已入队的写入完成（退出前调用），超时后放弃等待。
    pub fn flush(&self, timeout: Duration) {
        let Some(store) = self.store.get() else {
            return;
        };
        let (done, wait) = mpsc::sync_channel(1);
        if store.sender.send(Op::Flush(done)).is_ok() {
            let _ = wait.recv_timeout(timeout);
        }
    }

    pub fn nickname(&self) -> Option<String> {
        let state = self.state.lock().unwrap();
        state.credential.as_ref().map(|c| c.nickname.clone())
    }

    pub fn notice(&self) -> Option<String> {
        let failure = self
            .store
            .get()
            .and_then(|store| store.failure.lock().unwrap().clone());
        failure.or_else(|| self.state.lock().unwrap().notice.clone())
    }

    // 调用方持有状态锁，只入队不写盘；失败由写盘线程记录并提示，不影响本次运行。
    fn persist(&self, state: &mut State) {
        let Some(store) = self.store.get() else {
            return;
        };
        if state.device_id.is_empty() {
            return;
        }
        let _ = store.sender.send(Op::Save(encode(
            &state.device_id,
            state.credential.as_ref(),
        )));
    }

    fn device_id(state: &mut State) -> Result<String, String> {
        if state.device_id.is_empty() {
            state.device_id = new_device_id()?;
        }
        Ok(state.device_id.clone())
    }

    pub fn clear(&self) {
        let mut state = self.state.lock().unwrap();
        state.epoch += 1;
        state.credential = None;
        state.notice = None;
        self.persist(&mut state);
    }

    pub fn cancel(&self, login: &QishuiQr) {
        let _state = self.state.lock().unwrap();
        login.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn start(&self) -> Result<QishuiQr, String> {
        // 启动恢复尚未完成时先读保存的文件，保证沿用已有设备标识，二维码也不会被随后的恢复作废。
        self.restore();
        let (epoch, device_id) = {
            let mut state = self.state.lock().unwrap();
            (state.epoch, Self::device_id(&mut state)?)
        };
        let response = send(
            client()?
                .get("https://open.douyin.com/oauth/get_qrcode/")
                .query(&QR_PARAMS),
        )
        .map_err(|error| error.message("二维码请求"))?;
        let value = read_json(response)?;
        let data = &value["data"];
        if data["error_code"].as_i64().is_some_and(|code| code != 0) {
            return Err(format!(
                "汽水音乐二维码请求被拒绝（{}）",
                data["error_code"]
            ));
        }
        let token = data["token"]
            .as_str()
            .filter(|token| !token.is_empty() && token.len() <= 512)
            .ok_or("汽水音乐未返回二维码标识")?;
        // 抖音 App 识别的授权链接，本地编码成二维码，不加载平台返回的图片。
        let url = data["qrcode_index_url"]
            .as_str()
            .filter(|url| url.starts_with("aweme://authorizedy?") && url.len() <= 1024)
            .ok_or("汽水音乐未返回有效二维码")?;
        Ok(QishuiQr {
            url: url.into(),
            token: token.into(),
            deadline: Instant::now() + QR_LIFETIME,
            epoch,
            device_id,
            cancelled: AtomicBool::new(false),
        })
    }

    pub fn poll(&self, login: &QishuiQr) -> Result<QrStatus, String> {
        self.check(login)?;
        if Instant::now() >= login.deadline {
            return Ok(QrStatus::Expired);
        }
        let timestamp = now_ms().to_string();
        let response = send(
            client()?
                .get("https://open.douyin.com/oauth/check_qrcode/")
                .query(&QR_PARAMS)
                .query(&[("token", login.token.as_str()), ("timestamp", &timestamp)]),
        )
        .map_err(|error| error.message("扫码状态请求"))?;
        let value = read_json(response)?;
        let data = &value["data"];
        match data["status"].as_str() {
            Some("new") => return Ok(QrStatus::Waiting),
            Some("scanned") => return Ok(QrStatus::Scanned(None)),
            Some("expired") => return Ok(QrStatus::Expired),
            Some("refused") => return Err("已在手机上拒绝授权，请重新获取二维码".into()),
            Some("confirmed") => {}
            _ => return Err("汽水音乐未完成授权，可能需要额外的安全验证".into()),
        }
        let code = field(&data["code"])
            .or_else(|| field(&data["auth_code"]))
            .ok_or("汽水音乐已确认扫码，但未返回授权码")?;
        self.check(login)?;
        let mut query = params(&login.device_id);
        query.push(("auth_code", code));
        let access = send(
            client()?
                .get(format!("https://open.qishui.com{PREFIX}/access/code/get/"))
                .query(&query),
        )
        .and_then(json)
        .map_err(|error| error.message("授权码兑换"))?;
        let (key, csr) = new_guard()?;
        let mut credential = ticket(
            payload(&access),
            &key,
            ("bd-ticket-guard-client-csr", &csr),
            &login.device_id,
            "",
        )
        .map_err(|error| error.message("票据请求"))?;
        let (id, name) = account(&credential).map_err(|error| error.message("账号核验"))?;
        credential.user_id = id;
        credential.nickname = name.clone();
        let mut state = self.state.lock().unwrap();
        Self::check_locked(&state, login)?;
        state.epoch += 1;
        state.credential = Some(credential);
        state.notice = None;
        self.persist(&mut state);
        Ok(QrStatus::LoggedIn {
            nickname: name,
            epoch: state.epoch,
        })
    }

    fn check(&self, login: &QishuiQr) -> Result<(), String> {
        Self::check_locked(&self.state.lock().unwrap(), login)
    }

    fn check_locked(state: &State, login: &QishuiQr) -> Result<(), String> {
        if state.epoch != login.epoch || login.cancelled.load(Ordering::Relaxed) {
            return Err("本次汽水音乐扫码已取消".into());
        }
        Ok(())
    }

    /// 读取保存的登录（阻塞读盘，不持锁）；每次运行只采用一次，之后的调用直接返回 false。返回是否恢复了会话。
    pub fn restore(&self) -> bool {
        let Some(store) = self.store.get() else {
            return false;
        };
        if self.state.lock().unwrap().loaded {
            return false;
        }
        let loaded = store.file.load();
        let mut state = self.state.lock().unwrap();
        if state.loaded {
            return false;
        }
        state.loaded = true;
        let (device_id, credential) = match loaded {
            Ok(Some(bytes)) => match decode(&bytes) {
                Some(saved) => saved,
                None => {
                    state.notice = Some("保存的汽水音乐登录格式无效，已忽略；请重新扫码".into());
                    return false;
                }
            },
            Ok(None) => return false,
            Err(_) => {
                state.notice = Some("无法读取保存的汽水音乐登录，本次需重新扫码".into());
                return false;
            }
        };
        state.device_id = device_id;
        if state.epoch != 0 || state.credential.is_some() || credential.is_none() {
            return false;
        }
        state.epoch += 1;
        state.credential = credential;
        true
    }

    /// 核验恢复的会话，临近过期时先续期；平台明确拒绝才退出，网络失败保留并提示。
    pub fn verify_restored(&self) {
        let (epoch, old) = {
            let state = self.state.lock().unwrap();
            match &state.credential {
                Some(credential) => (state.epoch, credential.clone()),
                None => return,
            }
        };
        let outcome = (|| {
            let mut candidate = old.clone();
            if old.expires_at < now_ms() + RENEW_BEFORE_MS {
                let mut query = params(&old.device_id);
                query.push(("access_code", old.access_code.clone()));
                let access = send(
                    client()
                        .map_err(Failure::Network)?
                        .get(format!(
                            "https://open.qishui.com{PREFIX}/access/code/refresh/"
                        ))
                        .query(&query),
                )
                .and_then(json)?;
                let key = signing_key(&old.guard_key).map_err(Failure::Network)?;
                candidate = ticket(
                    payload(&access),
                    &key,
                    ("bd-ticket-guard-client-cert", &old.guard_cert),
                    &old.device_id,
                    &old.open_id,
                )?;
                candidate.user_id = old.user_id.clone();
            }
            let (id, name) = account(&candidate)?;
            if id != old.user_id {
                return Err(Failure::Rejected {
                    auth: true,
                    code: 0,
                });
            }
            candidate.nickname = name;
            Ok(candidate)
        })();
        let mut state = self.state.lock().unwrap();
        if state.epoch != epoch {
            return;
        }
        match outcome {
            Ok(credential) => {
                if state.credential.as_ref() != Some(&credential) {
                    state.credential = Some(credential);
                    self.persist(&mut state);
                }
            }
            Err(Failure::Rejected { auth: true, .. }) => {
                state.epoch += 1;
                state.credential = None;
                self.persist(&mut state);
                state.notice = Some("汽水音乐登录已失效，已删除保存的登录，请重新扫码".into());
            }
            Err(error) => {
                state.notice = Some(format!(
                    "暂时无法核验汽水音乐登录（{}），已保留保存的登录",
                    error.message("账号核验")
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{VerifyingKey, signature::Verifier};

    impl QishuiAccount {
        pub(crate) fn set_test_account(&self) {
            let mut state = self.state.lock().unwrap();
            state.epoch += 1;
            state.loaded = true;
            state.credential = Some(sample("1234567890123456789"));
        }
    }

    fn sample(device_id: &str) -> Credential {
        Credential {
            device_id: device_id.into(),
            user_id: "42".into(),
            nickname: "汽水".into(),
            ticket: "t".into(),
            guard_key: key_hex(&new_guard().unwrap().0),
            guard_cert: "cert".into(),
            guard_ts_sign: "ts".into(),
            access_code: "code".into(),
            open_id: "open".into(),
            expires_at: 1,
        }
    }

    #[test]
    #[ignore = "访问抖音开放平台公开取码及轮询接口"]
    fn live_qishui_qr_waiting() {
        let account = QishuiAccount::default();
        let login = account.start().expect("汽水音乐取码");
        assert!(super::super::qr_modules(&login.url).is_ok());
        assert_eq!(account.poll(&login), Ok(QrStatus::Waiting));
        assert_eq!(account.nickname(), None);
    }

    #[test]
    fn device_ids_have_nineteen_digits() {
        for _ in 0..32 {
            assert!(is_device_id(&new_device_id().unwrap()));
        }
        assert!(
            params("1234567890123456789")
                .iter()
                .any(|(key, value)| *key == "vehicle_id" && value == "qishui-1234567890123456789")
        );
    }

    #[test]
    fn csr_is_a_self_signed_p256_request() {
        let (key, csr) = new_guard().unwrap();
        let pem = String::from_utf8(B64.decode(csr).unwrap()).unwrap();
        let body: String = pem
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect();
        assert!(pem.starts_with("-----BEGIN CERTIFICATE REQUEST-----\n"));
        let request = B64.decode(body).unwrap();
        // 读出一个 DER 元素：返回（头长度，内容长度）。
        let tlv = |bytes: &[u8]| match bytes[1] {
            len @ 0..=0x7f => (2, len as usize),
            0x81 => (3, bytes[2] as usize),
            _ => (4, (bytes[2] as usize) << 8 | bytes[3] as usize),
        };
        let (head, _) = tlv(&request);
        let body = &request[head..];
        let (info_head, info_len) = tlv(body);
        let info = &body[..info_head + info_len];
        let rest = &body[info.len()..];
        let (algorithm_head, algorithm_len) = tlv(rest);
        let bits = &rest[algorithm_head + algorithm_len..];
        let (bits_head, _) = tlv(bits);
        // BIT STRING 首字节为未用位数 0，其后是 DER 签名。
        let signature = Signature::from_der(&bits[bits_head + 1..]).unwrap();
        VerifyingKey::from(&key).verify(info, &signature).unwrap();
        let subject = String::from_utf8_lossy(info);
        assert!(subject.contains("bd-ticket-guard"));
    }

    #[test]
    fn guard_headers_sign_ticket_path_and_time() {
        let credential = sample("1234567890123456789");
        let headers = guard_headers(&credential, "/me/info/").unwrap();
        let data = &headers
            .iter()
            .find(|(name, _)| *name == "bd-ticket-guard-client-data")
            .unwrap()
            .1;
        let data: Value = serde_json::from_slice(&B64.decode(data).unwrap()).unwrap();
        let content = format!(
            "ticket=t&path={PREFIX}/me/info/&timestamp={}",
            data["timestamp"]
        );
        let signature =
            Signature::from_der(&B64.decode(data["req_sign"].as_str().unwrap()).unwrap()).unwrap();
        let key = signing_key(&credential.guard_key).unwrap();
        VerifyingKey::from(&key)
            .verify(content.as_bytes(), &signature)
            .unwrap();
        assert_eq!(data["ts_sign"], "ts");
    }

    #[test]
    fn server_guard_and_business_codes_are_read() {
        let raw = B64
            .encode(r#"{"ticket":"a","ts_sign":"b","client_cert":"-----BEGIN CERTIFICATE-----x"}"#);
        let (ticket, ts, cert) = read_guard(&raw).unwrap();
        assert_eq!((ticket.as_str(), ts.as_str()), ("a", "b"));
        assert_eq!(B64.decode(cert).unwrap(), b"-----BEGIN CERTIFICATE-----x");
        assert_eq!(read_guard("bad"), None);
        let pem = "-----BEGIN CERTIFICATE-----\nAAAA\nBBBB\n-----END CERTIFICATE-----\n";
        let raw =
            B64.encode(json!({"ticket": "a", "ts_sign": "b", "client_cert": pem}).to_string());
        assert_eq!(
            B64.decode(read_guard(&raw).unwrap().2).unwrap(),
            pem.as_bytes()
        );
        assert_eq!(
            checked(json!({"err_no": 28001008})),
            Err(Failure::Rejected {
                auth: true,
                code: 28001008
            })
        );
        assert_eq!(
            checked(json!({"data": {"error_code": "5"}})),
            Err(Failure::Rejected {
                auth: false,
                code: 5
            })
        );
        assert!(checked(json!({"err_no": 0, "data": {}})).is_ok());
        assert_eq!(expiry(&json!(1_000), 5_000).unwrap(), 1_005_000);
        assert_eq!(
            expiry(&json!(2_000_000_000u64), 0).unwrap(),
            2_000_000_000_000
        );
        assert!(expiry(&json!(1_000_000_000_001u64), 2_000_000_000_000).is_err());
    }

    #[test]
    fn saved_session_round_trips_and_clear_keeps_device_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qishui-session.json");
        let device = "1234567890123456789";
        FileVault(path.clone())
            .save(&encode(device, Some(&sample(device))))
            .unwrap();
        let account = QishuiAccount::default();
        account.enable_store(path.clone());
        assert!(account.restore());
        // 每次运行只采用一次保存的文件，之后（如扫码前的再次读取）不覆盖内存状态。
        assert!(!account.restore());
        assert_eq!(account.nickname().as_deref(), Some("汽水"));
        account.clear();
        account.flush(Duration::from_secs(1));
        assert_eq!(account.nickname(), None);
        let (saved_device, credential) = decode(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((saved_device.as_str(), credential), (device, None));
        // 再次启动：只有设备标识，不恢复会话。
        let next = QishuiAccount::default();
        next.enable_store(path);
        assert!(!next.restore());
        assert_eq!(next.state.lock().unwrap().device_id, device);
        assert_eq!(decode(b"{\"format\":\"other\"}"), None);
    }

    #[test]
    fn cancellation_and_clear_reject_stale_authorization() {
        let account = QishuiAccount::default();
        let login = || QishuiQr {
            url: String::new(),
            token: String::new(),
            deadline: Instant::now(),
            epoch: 0,
            device_id: String::new(),
            cancelled: AtomicBool::new(false),
        };
        let cancelled = login();
        account.cancel(&cancelled);
        assert!(account.check(&cancelled).is_err());
        account.clear();
        assert!(account.check(&login()).is_err());
    }
}
