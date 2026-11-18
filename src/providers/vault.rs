//! 网易与 QQ 的扫码会话各自保存于数据目录下的独立文件（0600），不进入 state.json。写入/删除在会话锁内按账号版本入队，由专用线程串行执行，
//! 界面线程不等待磁盘；启动时读取一次，恢复后再由平台核验，网络失败不视为退出。
use super::{OnlineSource, Providers, Value, json, netease_raw, normalize_cookie};
use std::{
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, Sender},
    },
    time::Duration,
};

fn format(source: OnlineSource) -> &'static str {
    match source {
        OnlineSource::Netease => "simple-music-gpui-netease-session",
        OnlineSource::Qq => "simple-music-gpui-qq-session",
    }
}
const MAX_BYTES: usize = 32 * 1024;

pub trait Vault: Send + Sync {
    fn load(&self) -> Result<Option<Vec<u8>>, String>;
    fn save(&self, bytes: &[u8]) -> Result<(), String>;
    fn delete(&self) -> Result<(), String>;
}

/// 数据目录下仅本人可读（0600）的文件，删除该文件即退出登录。
pub struct FileVault(pub std::path::PathBuf);

impl Vault for FileVault {
    fn load(&self) -> Result<Option<Vec<u8>>, String> {
        use std::io::Read;
        let file = match std::fs::File::open(&self.0) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("无法读取保存的登录，本次需重新登录".into()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "无法读取保存的登录，本次需重新登录")?;
        Ok(Some(bytes))
    }

    fn save(&self, bytes: &[u8]) -> Result<(), String> {
        use std::io::Write;
        let failed = || "登录未能保存，重启后需重新登录".to_string();
        let dir = self.0.parent().ok_or_else(failed)?;
        std::fs::create_dir_all(dir).map_err(|_| failed())?;
        // NamedTempFile 在 Unix 上以 0600 创建，替换后保持仅本人可读。
        let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|_| failed())?;
        temp.write_all(bytes)
            .and_then(|_| temp.as_file().sync_all())
            .map_err(|_| failed())?;
        temp.persist(&self.0).map(drop).map_err(|_| failed())
    }

    fn delete(&self) -> Result<(), String> {
        match std::fs::remove_file(&self.0) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(format!(
                "未能删除保存的登录，请手动删除 {}",
                self.0.display()
            )),
        }
    }
}

pub(super) enum Op {
    Save(Vec<u8>),
    Delete,
    Flush(mpsc::SyncSender<()>),
}

pub(super) struct VaultLink {
    vault: Arc<dyn Vault>,
    sender: Sender<Op>,
    // 登录文件写入/删除的最近失败，由后台线程维护；与恢复、核验阶段的提示分开，互不覆盖。
    failure: Arc<Mutex<Option<String>>>,
    note: Mutex<Option<String>>,
}

#[derive(Debug, PartialEq)]
pub enum Restored {
    Valid(String),
    Expired,
}

pub(super) fn encode(source: OnlineSource, cookie: &str, nickname: &str) -> Vec<u8> {
    json!({"format": format(source), "version": 1, "cookie": cookie, "nickname": nickname})
        .to_string()
        .into_bytes()
}

fn decode(source: OnlineSource, bytes: &[u8]) -> Option<(String, String)> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let value: Value = serde_json::from_slice(bytes).ok()?;
    if value["format"].as_str() != Some(format(source)) || value["version"].as_u64() != Some(1) {
        return None;
    }
    let cookie = normalize_cookie(source, value["cookie"].as_str()?).ok()?;
    let nickname = super::login::nickname(&value["nickname"])?;
    Some((cookie, nickname))
}

// 与原项目一致：301/401 视为登录失效；200 时只有 account 与 profile 均为空才判失效，
// 有 account 无 profile 等不明确响应不删除用户的保存。
fn classify(value: &Value) -> Option<Restored> {
    match value["code"].as_i64()? {
        301 | 401 => Some(Restored::Expired),
        200 => match super::login::nickname(&value["profile"]["nickname"]) {
            Some(name) => Some(Restored::Valid(name)),
            None if value["account"].is_null() && value["profile"].is_null() => {
                Some(Restored::Expired)
            }
            None => None,
        },
        _ => None,
    }
}

impl Providers {
    /// 启用某平台的凭据保存；重复调用只保留第一次的后端。
    pub fn enable_vault(&self, source: OnlineSource, vault: Arc<dyn Vault>) {
        if self.vaults[source.index()].get().is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel::<Op>();
        let failure = Arc::new(Mutex::new(None));
        let worker = (vault.clone(), failure.clone());
        let started = std::thread::Builder::new()
            .name("credential-vault".into())
            .spawn(move || {
                let (vault, failure) = worker;
                for op in receiver {
                    let result = match op {
                        Op::Save(bytes) => vault.save(&bytes),
                        Op::Delete => vault.delete(),
                        Op::Flush(done) => {
                            let _ = done.send(());
                            continue;
                        }
                    };
                    // 后一次写入成功即覆盖了文件内容，之前的失败不再成立。
                    *failure.lock().unwrap() = result.err();
                }
            });
        if started.is_ok() {
            let _ = self.vaults[source.index()].set(VaultLink {
                vault,
                sender,
                failure,
                note: Mutex::new(None),
            });
        }
    }

    // 调用方持有会话锁，保证入队顺序与账号版本一致；新的账号操作清掉旧提示。
    pub(super) fn vault_send(&self, source: OnlineSource, op: Op) {
        if let Some(link) = self.vaults[source.index()].get() {
            *link.note.lock().unwrap() = None;
            let _ = link.sender.send(op);
        }
    }

    fn vault_note(&self, source: OnlineSource, text: String) {
        if let Some(link) = self.vaults[source.index()].get() {
            *link.note.lock().unwrap() = Some(text);
        }
    }

    pub fn vault_notice(&self, source: OnlineSource) -> Option<String> {
        let link = self.vaults[source.index()].get()?;
        let failure = link.failure.lock().unwrap().clone();
        failure.or_else(|| link.note.lock().unwrap().clone())
    }

    /// 等待已入队的写入完成（退出前调用），超时后放弃等待。
    pub fn vault_flush(&self, timeout: Duration) {
        let deadline = std::time::Instant::now() + timeout;
        // 先全部入队再逐个等待，一个平台写盘慢不占掉另一个的等待时间。
        let waits: Vec<_> = self
            .vaults
            .iter()
            .filter_map(OnceLock::get)
            .filter_map(|link| {
                let (done, wait) = mpsc::sync_channel(1);
                link.sender.send(Op::Flush(done)).ok().map(|_| wait)
            })
            .collect();
        for wait in waits {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let _ = wait.recv_timeout(left);
        }
    }

    /// 阻塞读取保存的登录并恢复会话；启动后若已登录/导入/清除过账号则放弃恢复。返回昵称与恢复后的账号版本。
    pub fn restore_saved(&self, source: OnlineSource) -> Result<Option<(String, u64)>, String> {
        let Some(link) = self.vaults[source.index()].get() else {
            return Ok(None);
        };
        let epoch = self.epoch(source);
        let loaded = link.vault.load().and_then(|bytes| {
            bytes
                .map(|bytes| {
                    decode(source, &bytes).ok_or(format!(
                        "保存的{}登录格式无效，已忽略；请重新扫码",
                        source.label()
                    ))
                })
                .transpose()
        });
        let (cookie, nickname) = match loaded {
            Ok(Some(saved)) => saved,
            Ok(None) => return Ok(None),
            Err(error) => {
                self.vault_note(source, error.clone());
                return Err(error);
            }
        };
        let mut sessions = self.sessions.lock().unwrap();
        let session = &mut sessions[source.index()];
        if session.epoch != epoch {
            return Ok(None);
        }
        session.epoch += 1;
        session.cookie = cookie;
        session.nickname = Some(nickname.clone());
        Ok(Some((nickname, session.epoch)))
    }

    /// 核验恢复的网易云会话（QQ 没有可靠的失效判定，恢复后以实际请求结果为准）：平台明确未登录时清除并删除保存；请求失败或响应不明确时保留会话并提示。
    pub fn verify_restored(&self, epoch: u64) -> Result<Restored, String> {
        let session = self.session_for(OnlineSource::Netease, epoch)?;
        let outcome = netease_raw("/api/nuser/account/get", json!({}), &session.cookie)
            .map_err(|_| "网易云请求失败".to_string())
            .and_then(|(value, _)| {
                classify(&value)
                    .ok_or_else(|| format!("平台返回 {}", value["code"].as_i64().unwrap_or(-1)))
            });
        let mut sessions = self.sessions.lock().unwrap();
        let current = &mut sessions[OnlineSource::Netease.index()];
        if current.epoch != epoch {
            return Err("账号会话已变化".into());
        }
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(reason) => {
                let error = format!("暂时无法核验网易云登录（{reason}），已保留保存的登录");
                self.vault_note(OnlineSource::Netease, error.clone());
                return Err(error);
            }
        };
        match &outcome {
            Restored::Valid(name) => {
                if current.nickname.as_ref() != Some(name) {
                    current.nickname = Some(name.clone());
                    self.vault_send(
                        OnlineSource::Netease,
                        Op::Save(encode(OnlineSource::Netease, &current.cookie, name)),
                    );
                }
            }
            Restored::Expired => {
                current.epoch += 1;
                current.cookie.clear();
                current.nickname = None;
                self.vault_send(OnlineSource::Netease, Op::Delete);
                self.vault_note(
                    OnlineSource::Netease,
                    "网易云登录已过期，已删除保存的登录，请重新扫码".into(),
                );
            }
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Memory(Mutex<Option<Vec<u8>>>);

    impl Vault for Memory {
        fn load(&self) -> Result<Option<Vec<u8>>, String> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn save(&self, bytes: &[u8]) -> Result<(), String> {
            *self.0.lock().unwrap() = Some(bytes.to_vec());
            Ok(())
        }
        fn delete(&self) -> Result<(), String> {
            *self.0.lock().unwrap() = None;
            Ok(())
        }
    }

    fn providers(memory: &Arc<Memory>) -> Providers {
        let providers = Providers::default();
        providers.enable_vault(OnlineSource::Netease, memory.clone());
        providers
    }

    #[test]
    fn saved_login_restores_and_account_changes_remove_it() {
        let memory = Arc::new(Memory::default());
        *memory.0.lock().unwrap() =
            Some(encode(OnlineSource::Netease, "MUSIC_U=saved", "保存的用户"));
        let first = providers(&memory);
        let (name, epoch) = first.restore_saved(OnlineSource::Netease).unwrap().unwrap();
        assert_eq!(name, "保存的用户");
        assert!(first.is_current(OnlineSource::Netease, epoch));
        assert!(
            first
                .account_label(OnlineSource::Netease)
                .contains("保存的用户")
        );
        first
            .set_cookie(OnlineSource::Netease, "MUSIC_U=imported")
            .unwrap();
        first.vault_flush(Duration::from_secs(1));
        assert!(memory.0.lock().unwrap().is_none());
        assert_eq!(
            providers(&memory).restore_saved(OnlineSource::Netease),
            Ok(None)
        );
    }

    // 读取保存的登录期间用户已扫码/导入/清除：恢复结果必须丢弃。
    struct ChangesDuringLoad(Providers);

    impl Vault for ChangesDuringLoad {
        fn load(&self) -> Result<Option<Vec<u8>>, String> {
            self.0
                .set_cookie(OnlineSource::Netease, "MUSIC_U=newer")
                .unwrap();
            Ok(Some(encode(OnlineSource::Netease, "MUSIC_U=saved", "旧")))
        }
        fn save(&self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn delete(&self) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn restore_is_discarded_when_the_account_changed_while_loading() {
        let providers = Providers::default();
        providers.enable_vault(
            OnlineSource::Netease,
            Arc::new(ChangesDuringLoad(Providers {
                sessions: providers.sessions.clone(),
                ..Providers::default()
            })),
        );
        assert_eq!(providers.restore_saved(OnlineSource::Netease), Ok(None));
        assert!(
            !providers
                .account_label(OnlineSource::Netease)
                .contains("旧")
        );
    }

    #[test]
    fn saved_login_written_on_commit_order_follows_account_changes() {
        let memory = Arc::new(Memory::default());
        let providers = providers(&memory);
        let login = super::super::login::tests::tests_login(&providers);
        providers
            .commit_login(
                OnlineSource::Netease,
                &login.guard,
                "MUSIC_U=fresh".into(),
                "新".into(),
            )
            .unwrap();
        providers.vault_flush(Duration::from_secs(1));
        assert_eq!(
            decode(
                OnlineSource::Netease,
                memory.0.lock().unwrap().as_deref().unwrap()
            ),
            Some(("MUSIC_U=fresh".into(), "新".into()))
        );
        providers.clear_cookie(OnlineSource::Netease);
        providers.vault_flush(Duration::from_secs(1));
        assert!(memory.0.lock().unwrap().is_none());
    }

    #[test]
    fn only_clear_logged_out_responses_count_as_expired() {
        let expired = Some(Restored::Expired);
        assert_eq!(classify(&json!({"code": 301})), expired);
        assert_eq!(classify(&json!({"code": 401})), expired);
        assert_eq!(
            classify(&json!({"code": 200, "account": null, "profile": null})),
            expired
        );
        assert_eq!(
            classify(&json!({"code": 200, "profile": {"nickname": "用户"}})),
            Some(Restored::Valid("用户".into()))
        );
        assert_eq!(
            classify(&json!({"code": 200, "account": {"id": 1}, "profile": null})),
            None
        );
        assert_eq!(classify(&json!({"code": -460})), None);
    }

    #[test]
    fn a_later_successful_write_clears_the_earlier_failure_but_keeps_notes_apart() {
        struct FailOnce(Mutex<bool>);
        impl Vault for FailOnce {
            fn load(&self) -> Result<Option<Vec<u8>>, String> {
                Ok(None)
            }
            fn save(&self, _: &[u8]) -> Result<(), String> {
                Ok(())
            }
            fn delete(&self) -> Result<(), String> {
                let mut failed = self.0.lock().unwrap();
                if *failed {
                    return Ok(());
                }
                *failed = true;
                Err("删除失败".into())
            }
        }
        let providers = Providers::default();
        providers.enable_vault(OnlineSource::Netease, Arc::new(FailOnce(Mutex::new(false))));
        providers.clear_cookie(OnlineSource::Netease);
        providers.vault_flush(Duration::from_secs(1));
        assert_eq!(
            providers.vault_notice(OnlineSource::Netease).as_deref(),
            Some("删除失败")
        );
        providers.vault_note(OnlineSource::Netease, "核验提示".into());
        assert_eq!(
            providers.vault_notice(OnlineSource::Netease).as_deref(),
            Some("删除失败")
        );
        providers.clear_cookie(OnlineSource::Netease);
        providers.vault_flush(Duration::from_secs(1));
        assert_eq!(providers.vault_notice(OnlineSource::Netease), None);
    }

    #[test]
    fn invalid_saved_data_is_rejected_without_logging_in() {
        let memory = Arc::new(Memory::default());
        *memory.0.lock().unwrap() = Some(b"{\"format\":\"other\"}".to_vec());
        let providers = providers(&memory);
        assert!(providers.restore_saved(OnlineSource::Netease).is_err());
        assert!(
            providers
                .account_label(OnlineSource::Netease)
                .contains("游客")
        );
        *memory.0.lock().unwrap() = Some(encode(OnlineSource::Netease, "NMTID=only", "x"));
        assert!(providers.restore_saved(OnlineSource::Netease).is_err());
    }

    #[test]
    fn file_vault_round_trips_with_private_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let vault = FileVault(dir.path().join("sub/session.json"));
        assert_eq!(vault.load().unwrap(), None);
        vault.save(b"first").unwrap();
        vault.save(b"second").unwrap();
        assert_eq!(vault.load().unwrap().as_deref(), Some(&b"second"[..]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&vault.0).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0);
        }
        vault.delete().unwrap();
        vault.delete().unwrap();
        assert_eq!(vault.load().unwrap(), None);
    }
}
