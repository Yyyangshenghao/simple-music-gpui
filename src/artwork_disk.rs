//! 封面原图的有界磁盘缓存：只存放于本应用独立缓存目录，文件名为规范化 URL 的 MD5。
//! 读命中时刷新修改时间作为最近使用；超出上限时按修改时间从旧到新删除，只删除本模块命名的文件。
use md5::{Digest, Md5};
use std::{
    fs::{self, File},
    io::Write as _,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime},
};

const MAX_DISK_BYTES: u64 = 256 * 1024 * 1024;
const STALE_TEMPORARY: Duration = Duration::from_secs(60 * 60);

pub struct DiskCache {
    dir: PathBuf,
    max_bytes: u64,
    // 已知占用；首次写入时扫描目录得到，之后随写入累加，修剪时重算。
    total: Mutex<Option<u64>>,
}

impl DiskCache {
    pub fn global() -> Option<&'static Self> {
        static CACHE: OnceLock<Option<DiskCache>> = OnceLock::new();
        CACHE
            .get_or_init(|| {
                // 测试不读写用户缓存目录。
                if cfg!(test) {
                    return None;
                }
                cache_dir().map(|dir| Self::new(dir, MAX_DISK_BYTES))
            })
            .as_ref()
    }

    fn new(dir: PathBuf, max_bytes: u64) -> Self {
        Self {
            dir,
            max_bytes,
            total: Mutex::new(None),
        }
    }

    fn path(&self, url: &str) -> PathBuf {
        let digest = Md5::digest(url.as_bytes());
        let name: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        self.dir.join(name)
    }

    pub fn read(&self, url: &str) -> Option<Vec<u8>> {
        let path = self.path(url);
        // 不跟随符号链接，只读本目录下的普通文件。
        if !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let file = File::options().read(true).write(true).open(&path).ok()?;
        let bytes = crate::artwork::read_limited(&file).ok()?;
        file.set_modified(SystemTime::now()).ok();
        Some(bytes)
    }

    pub fn store(&self, url: &str, bytes: &[u8]) {
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        // 先写临时文件再原子替换，并发写同一张图或中途退出都不会留下半截文件。
        let Ok(mut file) = tempfile::Builder::new()
            .prefix(".tmp")
            .tempfile_in(&self.dir)
        else {
            return;
        };
        if file.write_all(bytes).is_err() || file.persist(self.path(url)).is_err() {
            return;
        }
        let Ok(mut total) = self.total.lock() else {
            return;
        };
        // 首次扫描已包含刚写入的文件，只在已有计数时累加。
        let used = match total.as_mut() {
            Some(used) => {
                *used += bytes.len() as u64;
                used
            }
            None => total.insert(self.scan().iter().map(|entry| entry.2).sum()),
        };
        if *used > self.max_bytes {
            *total = Some(self.trim());
        }
    }

    pub fn remove(&self, url: &str) {
        let path = self.path(url);
        if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
            fs::remove_file(path).ok();
            if let Ok(mut total) = self.total.lock() {
                *total = None;
            }
        }
    }

    /// 本模块写入的缓存文件：32 位小写十六进制文件名的普通文件。
    fn scan(&self) -> Vec<(PathBuf, SystemTime, u64)> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|entry| {
                entry.file_name().to_str().is_some_and(|name| {
                    name.len() == 32
                        && name
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                })
            })
            .filter_map(|entry| {
                let meta = entry.metadata().ok().filter(|meta| meta.is_file())?;
                Some((entry.path(), meta.modified().ok()?, meta.len()))
            })
            .collect()
    }

    fn trim(&self) -> u64 {
        self.remove_stale_temporaries();
        let mut files = self.scan();
        files.sort_by_key(|entry| entry.1);
        let mut used: u64 = files.iter().map(|entry| entry.2).sum();
        // 超限后一次删到上限的 3/4，避免之后每写一张就整目录扫描一次。
        let target = self.max_bytes / 4 * 3;
        for (path, _, len) in files {
            if used <= target {
                break;
            }
            if fs::remove_file(path).is_ok() {
                used -= len;
            }
        }
        used
    }

    // 异常退出可能留下 `.tmp` 前缀的写入半成品；超过一小时未改动的才删，避免碰到正在写的文件。
    fn remove_stale_temporaries(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let cutoff = SystemTime::now() - STALE_TEMPORARY;
        for entry in entries.flatten() {
            let stale = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(".tmp"))
                && entry.metadata().is_ok_and(|meta| {
                    meta.is_file() && meta.modified().is_ok_and(|time| time < cutoff)
                });
            if stale {
                fs::remove_file(entry.path()).ok();
            }
        }
    }
}

fn cache_dir() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("SIMPLE_MUSIC_GPUI_CACHE_DIR") {
        let root = PathBuf::from(root);
        return root.is_absolute().then(|| root.join("artwork"));
    }
    #[cfg(target_os = "macos")]
    let root = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Caches"));
    #[cfg(target_os = "windows")]
    let root = std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("cache"));
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let root = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")));
    root.filter(|root| root.is_absolute())
        .map(|root| root.join("simple-music-gpui").join("artwork"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_bytes_round_trip_and_unknown_urls_miss() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::new(dir.path().join("artwork"), 1024);
        assert!(cache.read("https://p1.music.126.net/a.jpg").is_none());
        cache.store("https://p1.music.126.net/a.jpg", b"cover");
        assert_eq!(
            cache.read("https://p1.music.126.net/a.jpg").as_deref(),
            Some(&b"cover"[..])
        );
        assert!(cache.read("https://p1.music.126.net/b.jpg").is_none());
        cache.remove("https://p1.music.126.net/a.jpg");
        assert!(cache.read("https://p1.music.126.net/a.jpg").is_none());
    }

    #[test]
    fn over_budget_trims_least_recently_used_and_keeps_foreign_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("artwork");
        let cache = DiskCache::new(root.clone(), 400);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("notes.txt"), [0; 500]).unwrap();
        fs::write(root.join(".tmpfresh"), [0; 10]).unwrap();
        fs::write(root.join(".tmpstale"), [0; 10]).unwrap();
        File::options()
            .write(true)
            .open(root.join(".tmpstale"))
            .unwrap()
            .set_modified(SystemTime::now() - STALE_TEMPORARY * 2)
            .unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        for (index, url) in ["a", "b", "c"].iter().enumerate() {
            cache.store(url, &[0; 100]);
            let file = File::options().write(true).open(cache.path(url)).unwrap();
            file.set_modified(old + Duration::from_secs(index as u64))
                .unwrap();
        }
        // 读命中刷新最近使用，最旧的 "b" 先被删。
        assert!(cache.read("a").is_some());
        cache.store("d", &[0; 150]);
        assert!(cache.read("b").is_none());
        assert!(cache.read("a").is_some());
        assert!(cache.read("d").is_some());
        assert!(root.join("notes.txt").exists());
        assert!(root.join(".tmpfresh").exists());
        assert!(!root.join(".tmpstale").exists());
        let used: u64 = cache.scan().iter().map(|entry| entry.2).sum();
        assert!(used <= 300, "{used}");
    }
}
