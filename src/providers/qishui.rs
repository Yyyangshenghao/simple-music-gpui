//! 汽水账号会话独立于听歌音源，仅在本次进程内有效。
use super::{Session, Value, client, login::nickname, read_json};
use reqwest::Url;
use reqwest::blocking::Response;
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const BASE: &str = "https://api.qishui.com";
const PASSPORT: [(&str, &str); 4] = [
    ("aid", "386088"),
    ("passport_jssdk_version", "2.4.13"),
    ("passport_jssdk_type", "normal"),
    ("is_from_ttaccountsdk", "1"),
];

#[derive(Default)]
pub struct QishuiAccount(Mutex<Session>);

pub struct QishuiQr {
    pub url: String,
    token: String,
    cookie: String,
    deadline: Instant,
    epoch: u64,
    cancelled: AtomicBool,
}

fn cookies(response: &Response) -> impl Iterator<Item = (&str, &str)> {
    response
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .filter_map(|value| value.split(';').next()?.split_once('='))
        .filter(|(_, value)| !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic()))
}

fn profile(value: &Value) -> Option<String> {
    let code = value["status_code"]
        .as_i64()
        .or_else(|| value["status_info"]["status_code"].as_i64());
    if code.is_some_and(|code| code != 0) {
        return None;
    }
    let user = value.get("my_info").or_else(|| value.get("user"))?;
    let id = &user["id"];
    if !id.as_u64().is_some_and(|id| id > 0)
        && !id.as_str().is_some_and(|id| {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && id.contains(|c| c != '0')
        })
    {
        return None;
    }
    nickname(&user["nickname"]).or_else(|| nickname(&user["name"]))
}

impl QishuiAccount {
    pub fn nickname(&self) -> Option<String> {
        self.0.lock().unwrap().nickname.clone()
    }

    pub fn clear(&self) {
        let mut session = self.0.lock().unwrap();
        *session = Session {
            epoch: session.epoch + 1,
            ..Session::default()
        };
    }

    pub fn cancel(&self, login: &QishuiQr) {
        let _session = self.0.lock().unwrap();
        login.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn start(&self) -> Result<QishuiQr, String> {
        let epoch = self.0.lock().unwrap().epoch;
        let response = client()?
            .get(format!("{BASE}/passport/web/get_qrcode/"))
            .query(&PASSPORT)
            .query(&[
                ("next", BASE),
                ("need_logo", "false"),
                ("need_short_url", "false"),
                ("is_new_login", "1"),
            ])
            .send()
            .map_err(|_| "汽水音乐二维码请求失败或超时")?;
        let cookie = cookies(&response)
            .filter(|(name, _)| {
                matches!(
                    *name,
                    "passport_csrf_token" | "passport_csrf_token_default" | "reg-store-region"
                )
            })
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        let value = read_json(response)?;
        let data = &value["data"];
        let token = data["token"]
            .as_str()
            .filter(|token| !token.is_empty() && token.len() <= 512)
            .ok_or("汽水音乐未返回二维码标识")?;
        let url = data["qrcode_index_url"]
            .as_str()
            .filter(|url| url.len() <= 512)
            .filter(|url| {
                Url::parse(url).is_ok_and(|url| {
                    url.scheme() == "https"
                        && url.host_str() == Some("bff-pc.qishui.com")
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.port().is_none()
                })
            })
            .ok_or("汽水音乐未返回有效二维码")?;
        let lifetime = data["expire_time"]
            .as_u64()
            .zip(SystemTime::now().duration_since(UNIX_EPOCH).ok())
            .map_or(300, |(expires, now)| {
                expires.saturating_sub(now.as_secs()).min(300)
            });
        if lifetime == 0 {
            return Err("汽水音乐返回的二维码已过期，请重新获取".into());
        }
        Ok(QishuiQr {
            url: url.into(),
            token: token.into(),
            cookie,
            deadline: Instant::now() + Duration::from_secs(lifetime),
            epoch,
            cancelled: AtomicBool::new(false),
        })
    }

    pub fn poll(&self, login: &QishuiQr) -> Result<super::QrStatus, String> {
        use super::QrStatus;
        Self::check(&self.0.lock().unwrap(), login)?;
        if Instant::now() >= login.deadline {
            return Ok(QrStatus::Expired);
        }
        let response = client()?
            .post(format!("{BASE}/passport/web/check_qrconnect/"))
            .query(&PASSPORT)
            .header("Origin", BASE)
            .header("Referer", format!("{BASE}/"))
            .header("Cookie", &login.cookie)
            .form(&[
                ("need_logo", "false"),
                ("need_short_url", "false"),
                ("is_frontier", "true"),
                ("token", &login.token),
                ("is_new_login", "1"),
                ("next", BASE),
            ])
            .send()
            .map_err(|_| "汽水音乐扫码状态请求失败或超时")?;
        let cookie = cookies(&response)
            .filter(|(name, _)| matches!(*name, "sessionid" | "sessionid_ss"))
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        let value = read_json(response)?;
        let data = &value["data"];
        let error_code = data
            .get("error_code")
            .map(|code| code.as_i64().unwrap_or(-1));
        match (error_code, data["status"].as_str()) {
            (Some(2), _) | (None | Some(0), Some("expired")) => return Ok(QrStatus::Expired),
            (Some(7), _) => return Err("汽水音乐限制了本次扫码，请稍后再试".into()),
            (None | Some(0), Some("new")) => return Ok(QrStatus::Waiting),
            (None | Some(0), Some("scanned")) => return Ok(QrStatus::Scanned(None)),
            (None | Some(0), Some("confirmed")) => {}
            _ => return Err("汽水音乐未完成授权，可能需要额外的安全验证".into()),
        }
        if cookie.is_empty() {
            return Err("汽水音乐已确认扫码，但未返回可核验的会话".into());
        }
        Self::check(&self.0.lock().unwrap(), login)?;
        let response = client()?
            .get(format!("{BASE}/luna/pc/me"))
            .query(&[("aid", "386088"), ("app_name", "luna_pc")])
            .header("Cookie", &cookie)
            .send()
            .map_err(|_| "汽水音乐账号核验请求失败或超时")?;
        let name = profile(&read_json(response)?).ok_or("汽水音乐未返回有效的账号资料")?;
        let mut session = self.0.lock().unwrap();
        Self::check(&session, login)?;
        session.epoch += 1;
        session.cookie = cookie;
        session.nickname = Some(name.clone());
        Ok(QrStatus::LoggedIn {
            nickname: name,
            epoch: session.epoch,
        })
    }

    fn check(session: &Session, login: &QishuiQr) -> Result<(), String> {
        if session.epoch != login.epoch || login.cancelled.load(Ordering::Relaxed) {
            return Err("本次汽水音乐扫码已取消".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[ignore = "访问汽水音乐公开取码及轮询接口"]
    fn live_qishui_qr_waiting() {
        let account = QishuiAccount::default();
        let login = account.start().expect("汽水音乐取码");
        assert!(super::super::qr_modules(&login.url).is_ok());
        assert_eq!(account.poll(&login), Ok(super::super::QrStatus::Waiting));
        assert_eq!(account.nickname(), None);
    }

    #[test]
    fn profile_requires_an_account_identity_and_no_error() {
        let user = json!({"id":"123", "nickname":" 汽水 "});
        assert_eq!(profile(&json!({"my_info":user})).as_deref(), Some("汽水"));
        assert_eq!(
            profile(&json!({"status_code":1000016, "my_info":user})),
            None
        );
        assert_eq!(profile(&json!({"my_info":{"nickname":"游客"}})), None);
    }

    #[test]
    fn cancellation_and_clear_reject_stale_authorization() {
        let account = QishuiAccount::default();
        let login = || QishuiQr {
            url: String::new(),
            token: String::new(),
            cookie: String::new(),
            deadline: Instant::now(),
            epoch: 0,
            cancelled: AtomicBool::new(false),
        };
        let cancelled = login();
        account.cancel(&cancelled);
        assert!(QishuiAccount::check(&account.0.lock().unwrap(), &cancelled).is_err());
        account.clear();
        assert!(QishuiAccount::check(&account.0.lock().unwrap(), &login()).is_err());
    }
}
