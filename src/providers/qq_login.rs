//! QQ 音乐扫码登录，协议移植自原 Simple Music 的 `server/lib/qq-qr-login.ts`（GPL-3.0-only）。
//! 手机 QQ：ptlogin2 取码 → 轮询 → check_sig → graph.qq.com 授权 → QQConnectLogin 换音乐票据；
//! 微信：open.weixin.qq.com 取 uuid → 长轮询 → music.login 换票据。均为 y.qq.com 官网同款公开流程。
//! 产出与网页登录同形态的 Cookie，绑定发起时的账号版本后提交并保存。
use super::{
    OnlineSource, Providers, QrStatus, Value, client, json,
    login::{Guard, nickname},
    milliseconds, normalize_cookie, qq_request, qr_modules,
};
use reqwest::{Url, blocking::Response};
use std::{
    collections::BTreeMap,
    io::Read,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
const QQ_APP_ID: &str = "716027609";
const QQ_3RD_AID: &str = "100497308";
const WX_APP_ID: &str = "wx48db31d50e334801";
const PTLOGIN_REFERER: &str = "https://xui.ptlogin2.qq.com/";
const MAX_TEXT: u64 = 256 * 1024;
// 微信状态接口在状态不变时挂起；到时放弃并按“等待中”处理，不占住请求线程。
const WX_POLL: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QqMethod {
    Qq,
    Wechat,
}

impl QqMethod {
    pub fn scanner(self) -> &'static str {
        match self {
            Self::Qq => "手机 QQ",
            Self::Wechat => "微信",
        }
    }
}

pub struct QqQr {
    method: QqMethod,
    // 手机 QQ 为 qrsig，微信为 uuid。
    key: String,
    /// 二维码模块矩阵（边长、行优先），界面直接绘制。
    pub matrix: (usize, Vec<bool>),
    // 微信长轮询要带上一次的状态，否则会立刻重复返回“已扫码”。
    scanned: AtomicBool,
    guard: Guard,
}

type Jar = BTreeMap<String, String>;

/// QQ 系 hash33：ptqrtoken 用 seed 0，g_tk 用 seed 5381。
fn hash33(text: &str, seed: u32) -> u32 {
    text.bytes().fold(seed, |hash, byte| {
        (hash << 5).wrapping_add(hash).wrapping_add(byte as u32)
    }) & 0x7fff_ffff
}

// 只收非空值：ptlogin 会用空值的 Set-Cookie 清除字段。
fn collect_cookies(response: &Response, jar: &mut Jar) {
    for raw in response.headers().get_all(reqwest::header::SET_COOKIE) {
        let Some(pair) = raw.to_str().ok().and_then(|raw| raw.split(';').next()) else {
            continue;
        };
        if let Some((name, value)) = pair.split_once('=') {
            let (name, value) = (name.trim(), value.trim());
            if !name.is_empty() && !value.is_empty() {
                jar.insert(name.into(), value.into());
            }
        }
    }
}

fn cookie_header(jar: &Jar) -> String {
    jar.iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn read_bytes(response: Response, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    response
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "QQ 登录响应读取失败".to_string())?;
    if bytes.len() as u64 > limit {
        return Err("QQ 登录响应超出限制".into());
    }
    Ok(bytes)
}

fn read_text(response: Response) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&read_bytes(response, MAX_TEXT)?).into_owned())
}

fn failed(_: reqwest::Error) -> String {
    "QQ 登录请求失败或超时，请检查网络".into()
}

fn token(text: &str, extra: &[u8], range: std::ops::RangeInclusive<usize>) -> bool {
    range.contains(&text.len())
        && text
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
}

/// 解析 `ptuiCB('0','0','https://…','0','登录成功！','昵称')` 的各个单引号参数。
fn ptui_args(body: &str) -> Vec<String> {
    let Some(start) = body.find("ptuiCB(") else {
        return Vec::new();
    };
    let mut args = Vec::new();
    let mut chars = body[start + 7..].chars();
    while let Some(c) = chars.next() {
        match c {
            ')' => break,
            '\'' => {
                let mut arg = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => arg.extend(chars.next()),
                        '\'' => break,
                        c => arg.push(c),
                    }
                }
                args.push(arg);
            }
            _ => {}
        }
    }
    args
}

/// 解析 `window.wx_errcode=405;window.wx_code='…';`。
fn wx_state(body: &str) -> (u32, String) {
    let after = |marker: &str| body.find(marker).map(|at| &body[at + marker.len()..]);
    let code = after("wx_errcode=")
        .map(|rest| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(0);
    let wx_code = after("wx_code='")
        .and_then(|rest| rest.split('\'').next())
        .unwrap_or_default();
    (code, wx_code.into())
}

fn uuid() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| "无法生成随机标识")?;
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// 把平台返回的二维码 PNG 还原成模块矩阵：界面按统一样式自行绘制，不显示平台图片。
/// 还原后核对三个定位图形与时序线，不符即拒绝，不会显示一张扫不出的码。
fn sample_qr(png: &[u8]) -> Result<(usize, Vec<bool>), String> {
    let invalid = || "无法识别 QQ 返回的二维码，请改用微信扫码".to_string();
    // 解码前就限制尺寸，声明超大画布的图片不分配内存。
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1024);
    limits.max_image_height = Some(1024);
    reader.limits(limits);
    let image = reader.decode().map_err(|_| invalid())?.to_luma8();
    let (width, height) = image.dimensions();
    let dark = |x: u32, y: u32| image.get_pixel(x, y).0[0] < 128;
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    for y in 0..height {
        for x in 0..width {
            if dark(x, y) {
                left = left.min(x);
                right = right.max(x);
                top = top.min(y);
                bottom = bottom.max(y);
            }
        }
    }
    if left > right || right - left != bottom - top {
        return Err(invalid());
    }
    let side = right - left + 1;
    // 左上定位图形的顶边是连续 7 个深色模块。
    let run = (left..=right).take_while(|x| dark(*x, top)).count() as u32;
    let unit = run / 7;
    if unit == 0 || !run.is_multiple_of(7) || side % unit != 0 {
        return Err(invalid());
    }
    let n = (side / unit) as usize;
    if !(21..=177).contains(&n) || !(n - 17).is_multiple_of(4) {
        return Err(invalid());
    }
    let modules: Vec<bool> = (0..n * n)
        .map(|index| {
            let (row, column) = ((index / n) as u32, (index % n) as u32);
            dark(left + column * unit + unit / 2, top + row * unit + unit / 2)
        })
        .collect();
    let finder = |row: usize, column: usize| {
        (0..49).all(|index| {
            let (y, x) = (index / 7, index % 7);
            let ring = y == 0 || y == 6 || x == 0 || x == 6;
            let core = (2..=4).contains(&y) && (2..=4).contains(&x);
            modules[(row + y) * n + column + x] == (ring || core)
        })
    };
    let timing = (8..n - 8).all(|i| modules[6 * n + i] == (i % 2 == 0));
    if !(finder(0, 0) && finder(0, n - 7) && finder(n - 7, 0) && timing) {
        return Err(invalid());
    }
    Ok((n, modules))
}

fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.trim().into(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

/// 票据 → 与网页端相同的 Cookie：QQ 登录 login_type=1 + uin；微信登录 login_type=2 + wxuin（o 前缀）。
fn credential_cookie(
    credential: &Value,
    method: QqMethod,
    now_secs: u64,
) -> Result<String, String> {
    // 微信账号的 musicid 超过 2^53，优先用字符串版 str_musicid。
    let uin = Some(text(&credential["str_musicid"]))
        .filter(|uin| !uin.is_empty())
        .unwrap_or_else(|| text(&credential["musicid"]));
    let key = text(&credential["musickey"]);
    let field = |name: &str| text(&credential[name]);
    let mut jar: Vec<(&str, String)> = match method {
        QqMethod::Wechat => vec![
            ("login_type", "2".into()),
            ("wxuin", format!("o{uin:0>10}")),
            ("uin", uin),
            ("qm_keyst", key.clone()),
            ("qqmusic_key", key),
            ("wxopenid", field("openid")),
            ("wxunionid", field("unionid")),
            ("wxrefresh_token", field("refresh_token")),
        ],
        QqMethod::Qq => vec![
            ("login_type", "1".into()),
            ("uin", uin),
            ("qm_keyst", key.clone()),
            ("qqmusic_key", key),
            ("psrf_qqopenid", field("openid")),
            ("psrf_qqrefresh_token", field("refresh_token")),
        ],
    };
    if !field("refresh_key").is_empty() {
        jar.push(("psrf_musickey_createtime", now_secs.to_string()));
    }
    let raw = jar
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ");
    normalize_cookie(OnlineSource::Qq, &raw)
        .map_err(|_| "已授权，但 QQ 音乐未返回完整登录票据，请重新扫码".into())
}

fn music_login(method: &str, module: &str, param: Value, login_type: u8) -> Result<Value, String> {
    let payload = json!({
        "comm": {"g_tk": 5381, "platform": "yqq", "ct": 24, "cv": 0, "tmeLoginType": login_type},
        "req": {"module": module, "method": method, "param": param},
    });
    let value = qq_request(&payload, "")?;
    let data = &value["req"]["data"];
    if value["req"]["code"].as_i64() != Some(0)
        || text(&data["musickey"]).is_empty()
        || (text(&data["musicid"]).is_empty() && text(&data["str_musicid"]).is_empty())
    {
        return Err(format!(
            "已授权，但 QQ 音乐拒绝换取票据（{}），请重新扫码",
            value["req"]["code"].as_i64().unwrap_or(-1)
        ));
    }
    Ok(data.clone())
}

enum Step {
    Status(QrStatus),
    // 票据与平台返回的昵称候选。
    Authorized(Value, Option<String>),
}

fn start_qq() -> Result<(String, (usize, Vec<bool>)), String> {
    let random = format!("0.{}", milliseconds() % 10_000_000_000_000_000);
    let response = client()?
        .get("https://ssl.ptlogin2.qq.com/ptqrshow")
        .query(&[
            ("appid", QQ_APP_ID),
            ("e", "2"),
            ("l", "M"),
            ("s", "3"),
            ("d", "72"),
            ("v", "4"),
            ("t", &random),
            ("daid", "383"),
            ("pt_3rd_aid", QQ_3RD_AID),
        ])
        .header("User-Agent", UA)
        .header("Referer", PTLOGIN_REFERER)
        .send()
        .map_err(failed)?;
    let mut jar = Jar::new();
    collect_cookies(&response, &mut jar);
    let qrsig = jar
        .remove("qrsig")
        .filter(|sig| response.status().is_success() && token(sig, b"_*-", 8..=128))
        .ok_or("QQ 未返回有效的二维码标识，请稍后重试")?;
    let matrix = sample_qr(&read_bytes(response, MAX_TEXT)?)?;
    Ok((qrsig, matrix))
}

fn start_wechat() -> Result<(String, (usize, Vec<bool>)), String> {
    let response = client()?
        .get("https://open.weixin.qq.com/connect/qrconnect")
        .query(&[
            ("appid", WX_APP_ID),
            (
                "redirect_uri",
                "https://y.qq.com/portal/wx_redirect.html?login_type=2&surl=https://y.qq.com/",
            ),
            ("response_type", "code"),
            ("scope", "snsapi_login"),
            ("state", "STATE"),
        ])
        .header("User-Agent", UA)
        .send()
        .map_err(failed)?;
    let page = read_text(response)?;
    let marker = "connect/qrcode/";
    let uuid: String = page
        .find(marker)
        .map(|at| &page[at + marker.len()..])
        .unwrap_or_default()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if !token(&uuid, b"_-", 8..=64) {
        return Err("微信未返回有效的二维码标识，请稍后重试".into());
    }
    // 微信登录码的内容就是这个确认链接，本地编码成二维码，不加载平台图片。
    let matrix = qr_modules(&format!(
        "https://open.weixin.qq.com/connect/confirm?uuid={uuid}"
    ))?;
    Ok((uuid, matrix))
}

fn poll_qq(qrsig: &str) -> Result<Step, String> {
    let action = format!("0-0-{}", milliseconds());
    let response = client()?
        .get("https://ssl.ptlogin2.qq.com/ptqrlogin")
        .query(&[
            ("u1", "https://graph.qq.com/oauth2.0/login_jump"),
            ("ptqrtoken", &hash33(qrsig, 0).to_string()),
            ("ptredirect", "0"),
            ("h", "1"),
            ("t", "1"),
            ("g", "1"),
            ("from_ui", "1"),
            ("ptlang", "2052"),
            ("action", &action),
            ("js_ver", "20102616"),
            ("js_type", "1"),
            ("pt_uistyle", "40"),
            ("aid", QQ_APP_ID),
            ("daid", "383"),
            ("pt_3rd_aid", QQ_3RD_AID),
            ("has_onekey", "1"),
        ])
        .header("User-Agent", UA)
        .header("Referer", PTLOGIN_REFERER)
        .header("Cookie", format!("qrsig={qrsig}"))
        .send()
        .map_err(failed)?;
    let mut jar = Jar::from([("qrsig".to_string(), qrsig.to_string())]);
    collect_cookies(&response, &mut jar);
    let args = ptui_args(&read_text(response)?);
    match args.first().map(String::as_str) {
        Some("0") => {}
        Some("65") => return Ok(Step::Status(QrStatus::Expired)),
        Some("67") => return Ok(Step::Status(QrStatus::Scanned(None))),
        _ => return Ok(Step::Status(QrStatus::Waiting)),
    }
    let unverified = || "已授权，但 QQ 登录校验未通过，请重新扫码".to_string();
    // check_sig 跳转地址由 ptlogin 返回，只认 QQ 自己的 https 域名。
    let jump = args
        .get(2)
        .and_then(|jump| Url::parse(jump).ok())
        .filter(|jump| {
            jump.scheme() == "https"
                && jump
                    .host_str()
                    .is_some_and(|host| host == "qq.com" || host.ends_with(".qq.com"))
        })
        .ok_or_else(unverified)?;
    let signed = client()?
        .get(jump)
        .header("User-Agent", UA)
        .header("Referer", PTLOGIN_REFERER)
        .header("Cookie", cookie_header(&jar))
        .send()
        .map_err(failed)?;
    collect_cookies(&signed, &mut jar);
    let pskey = jar.get("p_skey").cloned().ok_or_else(unverified)?;
    let authorized = client()?
        .post("https://graph.qq.com/oauth2.0/authorize")
        .header("User-Agent", UA)
        .header("Referer", PTLOGIN_REFERER)
        .header("Cookie", cookie_header(&jar))
        .form(&[
            ("response_type", "code"),
            ("client_id", QQ_3RD_AID),
            (
                "redirect_uri",
                "https://y.qq.com/portal/wx_redirect.html?login_type=1&surl=https://y.qq.com/",
            ),
            ("scope", "get_user_info,get_app_friends"),
            ("state", "state"),
            ("switch", ""),
            ("from_ptlogin", "1"),
            ("src", "1"),
            ("update_auth", "1"),
            ("openapi", "1010_1030"),
            ("g_tk", &hash33(&pskey, 5381).to_string()),
            ("auth_time", &milliseconds().to_string()),
            ("ui", &uuid()?),
        ])
        .send()
        .map_err(failed)?;
    let code = authorized
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|location| location.to_str().ok())
        .and_then(|location| Url::parse(location).ok())
        .and_then(|location| {
            location
                .query_pairs()
                .find(|(name, _)| name == "code")
                .map(|(_, code)| code.into_owned())
        })
        .filter(|code| token(code, b"_-", 1..=256))
        .ok_or_else(unverified)?;
    let credential = music_login(
        "QQLogin",
        "QQConnectLogin.LoginServer",
        json!({"code": code}),
        2,
    )?;
    Ok(Step::Authorized(credential, args.get(5).cloned()))
}

fn poll_wechat(uuid: &str, scanned: bool) -> Result<Step, String> {
    let now = milliseconds().to_string();
    let mut query = vec![("uuid", uuid), ("_", now.as_str())];
    if scanned {
        query.push(("last", "404"));
    }
    let response = match client()?
        .get("https://lp.open.weixin.qq.com/connect/l/qrconnect")
        .query(&query)
        .header("User-Agent", UA)
        .header("Referer", "https://open.weixin.qq.com/")
        .timeout(WX_POLL)
        .send()
    {
        Ok(response) => response,
        Err(error) if error.is_timeout() => {
            return Ok(Step::Status(if scanned {
                QrStatus::Scanned(None)
            } else {
                QrStatus::Waiting
            }));
        }
        Err(error) => return Err(failed(error)),
    };
    let (code, wx_code) = wx_state(&read_text(response)?);
    Ok(match code {
        405 if token(&wx_code, b"_-", 1..=256) => Step::Authorized(
            music_login(
                "Login",
                "music.login.LoginServer",
                json!({"code": wx_code, "strAppid": WX_APP_ID}),
                1,
            )?,
            None,
        ),
        404 => Step::Status(QrStatus::Scanned(None)),
        402 | 403 => Step::Status(QrStatus::Expired),
        _ if scanned => Step::Status(QrStatus::Scanned(None)),
        _ => Step::Status(QrStatus::Waiting),
    })
}

impl Providers {
    pub fn qq_qr_start(&self, method: QqMethod) -> Result<QqQr, String> {
        let epoch = self.epoch(OnlineSource::Qq);
        let (key, matrix) = match method {
            QqMethod::Qq => start_qq()?,
            QqMethod::Wechat => start_wechat()?,
        };
        Ok(QqQr {
            method,
            key,
            matrix,
            scanned: AtomicBool::new(false),
            guard: Guard::new(epoch),
        })
    }

    /// 取消扫码；返回 true 表示取消前授权已提交，界面需按账号变化处理。
    pub fn qq_qr_cancel(&self, login: &QqQr) -> bool {
        self.cancel_login(&login.guard)
    }

    pub fn qq_qr_poll(&self, login: &QqQr) -> Result<QrStatus, String> {
        let stale = || "账号会话已变化，本次扫码已取消".to_string();
        if !self.is_current(OnlineSource::Qq, login.guard.epoch) {
            return Err(stale());
        }
        let step = match login.method {
            QqMethod::Qq => poll_qq(&login.key)?,
            QqMethod::Wechat => poll_wechat(&login.key, login.scanned.load(Ordering::Relaxed))?,
        };
        let (credential, fallback) = match step {
            Step::Status(status) => {
                if matches!(status, QrStatus::Scanned(_)) {
                    login.scanned.store(true, Ordering::Relaxed);
                }
                return Ok(status);
            }
            Step::Authorized(credential, fallback) => (credential, fallback),
        };
        let now = (milliseconds() / 1000) as u64;
        let cookie = credential_cookie(&credential, login.method, now)?;
        let name = nickname(&credential["nick"])
            .or_else(|| fallback.and_then(|name| nickname(&Value::String(name))))
            .unwrap_or_else(|| format!("{}用户", login.method.scanner()));
        let epoch = self.commit_login(OnlineSource::Qq, &login.guard, cookie, name.clone())?;
        Ok(QrStatus::LoggedIn {
            nickname: name,
            epoch,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(matrix: &(usize, Vec<bool>), unit: u32, margin: u32) -> Vec<u8> {
        let n = matrix.0 as u32;
        let side = (n + margin * 2) * unit;
        let image = image::GrayImage::from_fn(side, side, |x, y| {
            let (column, row) = (x / unit, y / unit);
            let inside =
                (margin..margin + n).contains(&column) && (margin..margin + n).contains(&row);
            let dark = inside && matrix.1[((row - margin) * n + column - margin) as usize];
            image::Luma([if dark { 0 } else { 255 }])
        });
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn platform_png_is_restored_to_the_same_matrix_and_junk_is_rejected() {
        let matrix = qr_modules("https://txz.qq.com/p?k=abcDEF123456_-&f=716027609").unwrap();
        assert_eq!(sample_qr(&png(&matrix, 3, 2)).unwrap(), matrix);
        assert_eq!(sample_qr(&png(&matrix, 5, 0)).unwrap(), matrix);
        let mut broken = matrix.clone();
        broken.1[0] = false;
        assert!(sample_qr(&png(&broken, 3, 2)).is_err());
        assert!(sample_qr(&png(&(21, vec![false; 441]), 3, 2)).is_err());
        assert!(sample_qr(b"not a png").is_err());
    }

    #[test]
    fn hash33_and_callbacks_parse_like_the_web_login() {
        assert_eq!(hash33("", 5381), 5381);
        assert_eq!(hash33("a", 0), 97);
        assert_eq!(hash33("ab", 0), 97 * 33 + 98);
        // 溢出按 32 位回绕后再取低 31 位。
        assert!(hash33(&"z".repeat(64), 5381) <= 0x7fff_ffff);
        assert_eq!(
            ptui_args("ptuiCB('66','0','','0','二维码未失效。', '')"),
            ["66", "0", "", "0", "二维码未失效。", ""]
        );
        assert_eq!(
            ptui_args("ptuiCB('0','0','https://a.qq.com/x?y=1','0','ok','it\\'s')")[5],
            "it's"
        );
        assert!(ptui_args("<html>").is_empty());
        assert_eq!(
            wx_state("window.wx_errcode=405;window.wx_code='0a1B_c';"),
            (405, "0a1B_c".into())
        );
        assert_eq!(wx_state("window.wx_errcode=408;window.wx_code='';").0, 408);
        assert_eq!(wx_state("").0, 0);
    }

    #[test]
    fn credentials_become_web_shaped_cookies() {
        let qq = credential_cookie(
            &json!({"musicid": 2471117875u64, "musickey": "Q_H_L_key", "openid": "o", "refresh_token": "r", "refresh_key": "k"}),
            QqMethod::Qq,
            1700000000,
        )
        .unwrap();
        for part in [
            "login_type=1",
            "uin=2471117875",
            "qm_keyst=Q_H_L_key",
            "qqmusic_key=Q_H_L_key",
            "psrf_qqopenid=o",
            "psrf_musickey_createtime=1700000000",
        ] {
            assert!(qq.split("; ").any(|pair| pair == part), "{part}");
        }
        let wechat = credential_cookie(
            &json!({"musicid": 1152921504838289400u64, "str_musicid": "1152921504838289441", "musickey": "W_X_key", "openid": "wo", "unionid": "wu", "refresh_token": "wr"}),
            QqMethod::Wechat,
            0,
        )
        .unwrap();
        for part in [
            "login_type=2",
            "wxuin=o1152921504838289441",
            "uin=1152921504838289441",
            "wxrefresh_token=wr",
        ] {
            assert!(wechat.split("; ").any(|pair| pair == part), "{part}");
        }
        assert!(!wechat.contains("psrf_musickey_createtime"));
        assert!(credential_cookie(&json!({"musicid": 1}), QqMethod::Qq, 0).is_err());
    }

    #[test]
    fn committed_qq_login_is_saved_and_reported() {
        let providers = Providers::default();
        let login = QqQr {
            method: QqMethod::Qq,
            key: "k".into(),
            matrix: (0, Vec::new()),
            scanned: AtomicBool::new(false),
            guard: Guard::new(providers.epoch(OnlineSource::Qq)),
        };
        let epoch = providers
            .commit_login(
                OnlineSource::Qq,
                &login.guard,
                "uin=1; qm_keyst=k".into(),
                "听歌的人".into(),
            )
            .unwrap();
        assert!(providers.is_current(OnlineSource::Qq, epoch));
        assert_eq!(
            providers.nickname(OnlineSource::Qq).as_deref(),
            Some("听歌的人")
        );
        assert!(providers.qq_qr_cancel(&login));
        providers.clear_cookie(OnlineSource::Qq);
        assert_eq!(providers.nickname(OnlineSource::Qq), None);
    }

    #[test]
    #[ignore = "访问 QQ 与微信公开扫码接口"]
    fn live_qq_and_wechat_codes_start_and_wait() {
        let providers = Providers::default();
        for method in [QqMethod::Qq, QqMethod::Wechat] {
            let login = providers.qq_qr_start(method).unwrap();
            assert!(login.matrix.0 >= 21, "{method:?}");
            assert_eq!(
                providers.qq_qr_poll(&login),
                Ok(QrStatus::Waiting),
                "{method:?}"
            );
        }
    }
}
