//! 网易云扫码登录：unikey → 本地二维码 → 轮询授权；结果绑定发起时的账号版本，核验资料后才提交。
//! `Guard` 与 `commit_login` 由各平台扫码共用。
use super::{OnlineSource, Providers, Value, json, netease, netease_raw, normalize_cookie};
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_NICKNAME: usize = 64;
// 只保留登录所需字段，避免无关 Set-Cookie 格式不合规时把成功授权判为失败。
const LOGIN_COOKIES: [&str; 5] = ["MUSIC_U", "__csrf", "MUSIC_A_T", "MUSIC_R_T", "NMTID"];

pub struct QrLogin {
    key: String,
    pub url: String,
    pub(super) guard: Guard,
}

/// 一次扫码的提交凭证：记录发起时的账号版本；取消与提交都在会话锁内修改，二者顺序确定。
pub(super) struct Guard {
    pub(super) epoch: u64,
    cancelled: AtomicBool,
    committed: AtomicBool,
}

impl Guard {
    pub(super) fn new(epoch: u64) -> Self {
        Self {
            epoch,
            cancelled: AtomicBool::new(false),
            committed: AtomicBool::new(false),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum QrStatus {
    Waiting,
    Scanned(Option<String>),
    Expired,
    LoggedIn { nickname: String, epoch: u64 },
}

#[derive(Debug, PartialEq)]
enum Step {
    Status(QrStatus),
    Authorized(String),
}

pub(super) fn nickname(value: &Value) -> Option<String> {
    let text: String = value
        .as_str()?
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NICKNAME)
        .collect();
    (!text.is_empty()).then_some(text)
}

fn interpret(value: &Value, cookies: &[String]) -> Result<Step, String> {
    let code = value["code"].as_i64().unwrap_or(-1);
    Ok(Step::Status(match code {
        800 => QrStatus::Expired,
        801 => QrStatus::Waiting,
        802 => QrStatus::Scanned(nickname(&value["nickname"])),
        803 => {
            let cookies: Vec<&str> = cookies
                .iter()
                .map(String::as_str)
                .filter(|pair| {
                    pair.split_once('=')
                        .is_some_and(|(name, _)| LOGIN_COOKIES.contains(&name.trim()))
                })
                .collect();
            return normalize_cookie(OnlineSource::Netease, &cookies.join("; "))
                .map(Step::Authorized)
                .map_err(|_| "已授权，但网易云未返回登录凭据，请重新扫码".into());
        }
        8821 => return Err("网易云要求安全验证，请稍后重试或改用 Cookie 导入".into()),
        _ => return Err(format!("扫码状态异常（{code}），请重新获取二维码")),
    }))
}

impl Providers {
    pub fn netease_qr_start(&self) -> Result<QrLogin, String> {
        let epoch = self.epoch(OnlineSource::Netease);
        let value = netease("/api/login/qrcode/unikey", json!({"type": 3}), "")?;
        let key = value["unikey"]
            .as_str()
            .filter(|key| {
                !key.is_empty()
                    && key.len() <= 128
                    && key
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            })
            .ok_or("网易云未返回有效的二维码标识")?
            .to_string();
        Ok(QrLogin {
            url: format!("https://music.163.com/login?codekey={key}"),
            key,
            guard: Guard::new(epoch),
        })
    }

    /// 取消扫码；返回 true 表示取消前授权已提交，界面需按账号变化处理。
    pub fn netease_qr_cancel(&self, login: &QrLogin) -> bool {
        self.cancel_login(&login.guard)
    }

    pub(super) fn cancel_login(&self, guard: &Guard) -> bool {
        let _sessions = self.sessions.lock().unwrap();
        guard.cancelled.store(true, Ordering::SeqCst);
        guard.committed.load(Ordering::SeqCst)
    }

    pub fn netease_qr_poll(&self, login: &QrLogin) -> Result<QrStatus, String> {
        let stale = || "账号会话已变化，本次扫码已取消".to_string();
        if !self.is_current(OnlineSource::Netease, login.guard.epoch) {
            return Err(stale());
        }
        let (value, cookies) = netease_raw(
            "/api/login/qrcode/client/login",
            json!({"key": login.key, "type": 3}),
            "",
        )?;
        let cookie = match interpret(&value, &cookies)? {
            Step::Status(status) => return Ok(status),
            Step::Authorized(cookie) => cookie,
        };
        if !self.is_current(OnlineSource::Netease, login.guard.epoch) {
            return Err(stale());
        }
        let account = netease("/api/nuser/account/get", json!({}), &cookie)
            .map_err(|_| "已授权，但账号资料核验失败，请重新扫码")?;
        let name = nickname(&account["profile"]["nickname"])
            .ok_or("已授权，但网易云未返回账号资料，请重新扫码")?;
        let epoch = self.commit_login(OnlineSource::Netease, &login.guard, cookie, name.clone())?;
        Ok(QrStatus::LoggedIn {
            nickname: name,
            epoch,
        })
    }

    // 只有扫码未取消、发起后账号未被导入/清除时才提交，否则丢弃这次授权。
    pub(super) fn commit_login(
        &self,
        source: OnlineSource,
        guard: &Guard,
        cookie: String,
        nickname: String,
    ) -> Result<u64, String> {
        let mut sessions = self.sessions.lock().unwrap();
        if guard.cancelled.load(Ordering::SeqCst) {
            return Err("扫码已取消，本次授权已丢弃".into());
        }
        let session = &mut sessions[source.index()];
        if session.epoch != guard.epoch {
            return Err("账号会话已变化，本次扫码结果已丢弃".into());
        }
        session.epoch += 1;
        self.vault_send(
            source,
            super::vault::Op::Save(super::vault::encode(source, &cookie, &nickname)),
        );
        session.cookie = cookie;
        session.nickname = Some(nickname);
        guard.committed.store(true, Ordering::SeqCst);
        Ok(session.epoch)
    }
}

/// 生成二维码模块矩阵（行优先，true 为深色），供界面直接绘制。
pub fn qr_modules(text: &str) -> Result<(usize, Vec<bool>), String> {
    let code = qrcode::QrCode::new(text.as_bytes()).map_err(|_| "无法生成二维码")?;
    let width = code.width();
    let modules = code
        .to_colors()
        .into_iter()
        .map(|color| color == qrcode::Color::Dark)
        .collect();
    Ok((width, modules))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn status_codes_map_and_authorization_requires_music_u() {
        assert_eq!(
            interpret(&json!({"code": 801}), &[]),
            Ok(Step::Status(QrStatus::Waiting))
        );
        assert_eq!(
            interpret(&json!({"code": 800}), &[]),
            Ok(Step::Status(QrStatus::Expired))
        );
        assert_eq!(
            interpret(&json!({"code": 802, "nickname": " 听歌\u{7}的人 "}), &[]),
            Ok(Step::Status(QrStatus::Scanned(Some("听歌的人".into()))))
        );
        assert!(interpret(&json!({"code": 803}), &["NMTID=abc".into()]).is_err());
        assert_eq!(
            interpret(
                &json!({"code": 803}),
                &[
                    "MUSIC_U=token".into(),
                    "__csrf=c".into(),
                    "MUSIC_R_T=".into(),
                    "bad.name=x y".into()
                ]
            ),
            Ok(Step::Authorized("MUSIC_U=token; __csrf=c".into()))
        );
        assert!(interpret(&json!({"code": 8821}), &[]).is_err());
        assert!(interpret(&json!({}), &[]).is_err());
    }

    pub(in crate::providers) fn tests_login(providers: &Providers) -> QrLogin {
        login(providers)
    }

    fn login(providers: &Providers) -> QrLogin {
        QrLogin {
            key: "k".into(),
            url: String::new(),
            guard: Guard::new(providers.epoch(OnlineSource::Netease)),
        }
    }

    #[test]
    fn stale_or_cancelled_login_is_discarded_and_new_cookie_clears_nickname() {
        let providers = Providers::default();
        let stale = login(&providers);
        providers.clear_cookie(OnlineSource::Netease);
        assert!(
            providers
                .commit_login(
                    OnlineSource::Netease,
                    &stale.guard,
                    "MUSIC_U=a".into(),
                    "旧".into()
                )
                .is_err()
        );
        let cancelled = login(&providers);
        assert!(!providers.netease_qr_cancel(&cancelled));
        assert!(
            providers
                .commit_login(
                    OnlineSource::Netease,
                    &cancelled.guard,
                    "MUSIC_U=a".into(),
                    "旧".into()
                )
                .is_err()
        );
        assert!(
            providers
                .account_label(OnlineSource::Netease)
                .contains("游客")
        );
        let fresh = login(&providers);
        let epoch = providers
            .commit_login(
                OnlineSource::Netease,
                &fresh.guard,
                "MUSIC_U=a".into(),
                "新用户".into(),
            )
            .unwrap();
        assert!(providers.is_current(OnlineSource::Netease, epoch));
        assert!(providers.netease_qr_cancel(&fresh));
        assert!(
            providers
                .account_label(OnlineSource::Netease)
                .contains("新用户")
        );
        providers
            .set_cookie(OnlineSource::Netease, "MUSIC_U=b")
            .unwrap();
        assert!(
            !providers
                .account_label(OnlineSource::Netease)
                .contains("新用户")
        );
    }

    #[test]
    fn qr_matrix_is_square_with_finder_corner() {
        let (width, modules) = qr_modules("https://music.163.com/login?codekey=abc-123").unwrap();
        assert_eq!(modules.len(), width * width);
        assert!(modules[0] && modules[6] && !modules[width + 1]);
    }

    #[test]
    #[ignore = "访问网易云公开扫码接口"]
    fn live_netease_qr_key_and_waiting_status() {
        let providers = Providers::default();
        let login = providers.netease_qr_start().unwrap();
        assert!(
            login
                .url
                .starts_with("https://music.163.com/login?codekey=")
        );
        assert_eq!(providers.netease_qr_poll(&login), Ok(QrStatus::Waiting));
    }
}
