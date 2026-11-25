//! 公开 CDN 封面的有界内存缓存；网络、磁盘、解码与缩图在网络线程池（`io_pool`）运行，不占界面线程。
//! 内存按显示档位分别缓存解码结果；原图另存于有界磁盘缓存（`artwork_disk`），淘汰后重新解码不必再联网。
//! 缓存直接持有解码后的 `RenderImage`：淘汰或释放时用 `drop_image` 同时回收各窗口图集纹理，
//! 只移除 GPUI 资产缓存不会释放已上传的纹理。
use crate::artwork_disk::DiskCache;
use gpui_kit::{Context, ImageFormat, RenderImage};
use reqwest::{Url, blocking::Client, header, redirect::Policy};
use std::{
    collections::HashMap,
    io::{Cursor, Read},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

const MAX_CONCURRENT: usize = 4;
const MAX_ENTRIES: usize = 256;
const MAX_DECODED_BYTES: usize = 32 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_IMAGE_SIDE: u32 = 2048;
const MAX_IMAGE_PIXELS: u64 = 4 * 1024 * 1024;
const MAX_ATTEMPTS: u8 = 2;
const RETRY_DELAY: Duration = Duration::from_secs(30);

/// 解码档位：按显示边长（逻辑点，按 2 倍像素密度）选择，小图不再占用 512px 的像素预算。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtworkSize {
    Small,
    Medium,
    Large,
    /// 歌词页背景：缩成小图后高斯模糊，拉伸铺满时由纹理插值补足平滑度。
    Backdrop,
}

impl ArtworkSize {
    pub fn for_edge(edge: f32) -> Self {
        if edge <= 64.0 {
            Self::Small
        } else if edge <= 160.0 {
            Self::Medium
        } else {
            Self::Large
        }
    }

    fn side(self) -> u32 {
        match self {
            Self::Small => 128,
            Self::Medium => 320,
            Self::Large => 512,
            Self::Backdrop => BACKDROP_SIDE,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Backdrop => "blur",
            _ => "",
        }
    }
}

/// 模糊背景的输出边长与模糊半径：尺寸小、只在换歌时算一次，显示时零额外帧。
const BACKDROP_SIDE: u32 = 96;
const BACKDROP_SIGMA: f32 = 7.0;

struct Entry {
    state: State,
    touched: u64,
}

enum State {
    Loading { attempts: u8 },
    Ready(CachedImage),
    Failed { attempts: u8, retry_after: Instant },
}

struct CachedImage {
    image: Arc<RenderImage>,
    decoded_bytes: usize,
    /// 模糊背景的平均色（0xRRGGBB），供歌词浮层取与背景同一色调；其他档位为空。
    tone: Option<u32>,
}

pub struct ArtworkCache {
    entries: HashMap<String, Entry>,
    decoded_bytes: usize,
    active: usize,
    clock: u64,
}

impl ArtworkCache {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            decoded_bytes: 0,
            active: 0,
            clock: 0,
        }
    }

    pub fn install(cx: &mut Context<Self>) -> Self {
        cx.on_release(|cache, cx| {
            for entry in cache.entries.values() {
                if let State::Ready(cached) = &entry.state {
                    cx.drop_image(cached.image.clone(), None);
                }
            }
        })
        .detach();
        Self::new()
    }

    // 只由可见控件请求；满并发时由已有请求完成后的通知带动下一次渲染。
    /// 已载入的模糊背景的平均色；只读缓存，不发起请求（歌词背景渲染时已请求）。
    pub fn backdrop_tone(&self, raw: &str) -> Option<u32> {
        let url = artwork_url(raw)?;
        let size = ArtworkSize::Backdrop;
        let key = format!("{}{}:{url}", size.side(), size.key());
        match &self.entries.get(&key)?.state {
            State::Ready(cached) => cached.tone,
            _ => None,
        }
    }

    pub fn get(
        &mut self,
        raw: &str,
        size: ArtworkSize,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let url = artwork_url(raw)?;
        let side = size.side();
        let key = format!("{side}{}:{url}", size.key());
        if let Some(Entry {
            state: State::Ready(cached),
            touched,
        }) = self.entries.get_mut(&key)
        {
            self.clock = self.clock.saturating_add(1);
            *touched = self.clock;
            return Some(cached.image.clone());
        }
        if !self.begin_request(&key, cx) {
            return None;
        }
        let task = crate::io_pool::run_or(move || load(DiskCache::global(), url, size), || Err(()));
        cx.spawn(async move |cache, cx| {
            let result = task.await;
            cache
                .update(cx, |cache, cx| cache.finish(key, result, cx))
                .ok();
        })
        .detach();
        None
    }

    fn begin_request(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        self.clock = self.clock.saturating_add(1);
        let attempts = if let Some(entry) = self.entries.get_mut(key) {
            entry.touched = self.clock;
            match &entry.state {
                State::Ready(_) | State::Loading { .. } => return false,
                State::Failed {
                    attempts,
                    retry_after,
                } => {
                    if *attempts >= MAX_ATTEMPTS || Instant::now() < *retry_after {
                        return false;
                    }
                    attempts + 1
                }
            }
        } else {
            1
        };
        if self.active >= MAX_CONCURRENT {
            return false;
        }
        let evicted = self.make_room(0, !self.entries.contains_key(key));
        release_images(evicted, cx);
        if self.entries.len() >= MAX_ENTRIES && !self.entries.contains_key(key) {
            return false;
        }
        self.entries.insert(
            key.to_owned(),
            Entry {
                state: State::Loading { attempts },
                touched: self.clock,
            },
        );
        self.active += 1;
        true
    }

    fn finish(&mut self, key: String, result: Result<CachedImage, ()>, cx: &mut Context<Self>) {
        self.active -= 1;
        let Some(Entry {
            state: State::Loading { attempts },
            touched,
        }) = self.entries.remove(&key)
        else {
            return;
        };
        let state = match result {
            Ok(cached) => {
                let evicted = self.make_room(cached.decoded_bytes, true);
                release_images(evicted, cx);
                self.decoded_bytes += cached.decoded_bytes;
                State::Ready(cached)
            }
            Err(()) => State::Failed {
                attempts,
                retry_after: Instant::now() + RETRY_DELAY,
            },
        };
        self.entries.insert(key, Entry { state, touched });
        // 失败不会建立计时重试循环；仅后续可见渲染在冷却结束后允许再试一次。
        cx.notify();
    }

    fn make_room(
        &mut self,
        additional_decoded_bytes: usize,
        reserve_entry: bool,
    ) -> Vec<Arc<RenderImage>> {
        let mut evicted = Vec::new();
        while self.entries.len() > MAX_ENTRIES - usize::from(reserve_entry)
            || self.decoded_bytes + additional_decoded_bytes > MAX_DECODED_BYTES
        {
            let Some(key) = self
                .entries
                .iter()
                .filter(|(_, entry)| match entry.state {
                    State::Loading { .. } => false,
                    // 短期失败不被新 URL 挤掉，避免可见项超过容量时反复失败、通知、重试。
                    State::Failed { retry_after, .. } => Instant::now() >= retry_after,
                    State::Ready(_) => true,
                })
                .min_by_key(|(_, entry)| entry.touched)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(Entry {
                state: State::Ready(cached),
                ..
            }) = self.entries.remove(&key)
            {
                self.decoded_bytes -= cached.decoded_bytes;
                evicted.push(cached.image);
            }
        }
        evicted
    }
}

// `get` 在窗口渲染中调用，此时当前窗口已从应用窗口表借出，立即 `drop_image` 会漏掉它的图集纹理；
// 延后到本轮更新结束、窗口归还后再回收。
fn release_images(images: Vec<Arc<RenderImage>>, cx: &mut Context<ArtworkCache>) {
    if images.is_empty() {
        return;
    }
    cx.defer(move |cx| {
        for image in images {
            cx.drop_image(image, None);
        }
    });
}

/// 汽水图床域名形如 `p3-luna.douyinpic.com`。
pub(crate) fn qishui_image_host(host: &str) -> bool {
    host.strip_suffix("-luna.douyinpic.com")
        .and_then(|prefix| prefix.strip_prefix('p'))
        .is_some_and(|digits| {
            (1..=2).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
        })
}

pub(crate) fn qishui_cover_url(raw: &str) -> Option<String> {
    let url = artwork_url(raw)?;
    qishui_image_host(url.host_str()?).then(|| url.into())
}

fn artwork_url(raw: &str) -> Option<Url> {
    if raw.len() > 2048 || raw.chars().any(char::is_control) {
        return None;
    }
    // Url 会规范化显式 :443，这里先拒绝所有端口、凭据与反斜线 authority。
    let authority = raw
        .strip_prefix("https://")?
        .split(['/', '?', '#'])
        .next()?;
    if authority.contains([':', '@', '\\']) {
        return None;
    }
    let mut url = Url::parse(raw).ok()?;
    let host = url.host_str()?;
    let netease = host == "music.126.net" || host.ends_with(".music.126.net");
    if (!netease && !["y.gtimg.cn", "qpic.y.qq.com"].contains(&host) && !qishui_image_host(host))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.path() == "/"
    {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    if netease {
        url.query_pairs_mut().append_pair("param", "512y512");
    }
    Some(url)
}

/// 汽水生成的标准封面可直接向 CDN 请求列表使用的分辨率。
fn qishui_small_url(url: &Url, size: ArtworkSize) -> Option<Url> {
    if size != ArtworkSize::Small || !qishui_image_host(url.host_str()?) {
        return None;
    }
    let path = url.path().strip_suffix("-resize:300:300.jpg")?;
    let mut thumb = url.clone();
    thumb.set_path(&format!("{path}-resize:128:128.jpg"));
    Some(thumb)
}

fn cached_artwork(disk: Option<&DiskCache>, url: &Url, size: ArtworkSize) -> Option<CachedImage> {
    let disk = disk?;
    let bytes = disk.read(url.as_str())?;
    match prepare_sized(&bytes, size) {
        Ok(cached) => Some(cached),
        Err(()) => {
            disk.remove(url.as_str());
            None
        }
    }
}

fn fetch_artwork(disk: Option<&DiskCache>, url: Url, size: ArtworkSize) -> Result<CachedImage, ()> {
    let bytes = download(url.clone())?;
    let cached = prepare_sized(&bytes, size)?;
    if let Some(disk) = disk {
        disk.store(url.as_str(), &bytes);
    }
    Ok(cached)
}

// 先复用磁盘里的标准尺寸，冷缓存的小图直接向 CDN 取缩图。
fn load(disk: Option<&DiskCache>, url: Url, size: ArtworkSize) -> Result<CachedImage, ()> {
    if let Some(cached) = cached_artwork(disk, &url, size) {
        return Ok(cached);
    }
    if let Some(thumb) = qishui_small_url(&url, size) {
        if let Some(cached) = cached_artwork(disk, &thumb, size) {
            return Ok(cached);
        }
        if let Ok(cached) = fetch_artwork(disk, thumb, size) {
            return Ok(cached);
        }
    }
    fetch_artwork(disk, url, size)
}

/// 封面的原始字节，给系统“正在播放”用：与界面共用地址校验和磁盘缓存，不经过界面的解码缓存。
#[cfg(target_os = "macos")]
pub(crate) fn cover_bytes(raw: &str) -> Result<Vec<u8>, ()> {
    let url = artwork_url(raw).ok_or(())?;
    // 校验同 `load`：坏缓存删除后重新下载，下载到的坏数据不进共享缓存。
    const CHECK_SIDE: u32 = 64;
    let disk = DiskCache::global();
    if let Some(disk) = disk
        && let Some(bytes) = disk.read(url.as_str())
    {
        if prepare_image(&bytes, CHECK_SIDE).is_ok() {
            return Ok(bytes);
        }
        disk.remove(url.as_str());
    }
    let bytes = download(url.clone())?;
    prepare_image(&bytes, CHECK_SIDE)?;
    if let Some(disk) = disk {
        disk.store(url.as_str(), &bytes);
    }
    Ok(bytes)
}

fn download(url: Url) -> Result<Vec<u8>, ()> {
    // 与账号客户端分离，没有 Cookie jar、授权头或业务会话。
    static CLIENT: OnceLock<Result<Client, ()>> = OnceLock::new();
    let client = CLIENT
        .get_or_init(|| {
            Client::builder()
                .https_only(true)
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(10))
                .pool_max_idle_per_host(2)
                .build()
                .map_err(|_| ())
        })
        .as_ref()
        .map_err(|_| ())?;
    let response = client
        .get(url)
        .header(header::ACCEPT, "image/jpeg,image/png,image/webp")
        .send()
        .map_err(|_| ())?;
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|size| size > MAX_IMAGE_BYTES as u64)
    {
        return Err(());
    }
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .ok_or(())?;
    if !supported_mime(content_type) {
        return Err(());
    }
    read_limited(response)
}

fn prepare_sized(bytes: &[u8], size: ArtworkSize) -> Result<CachedImage, ()> {
    match size {
        ArtworkSize::Backdrop => prepare_backdrop(bytes),
        _ => prepare_image(bytes, size.side()),
    }
}

/// 歌词背景：先按小档解码，再缩到固定边长并做高斯模糊，略提饱和度让颜色更通透。
fn prepare_backdrop(bytes: &[u8]) -> Result<CachedImage, ()> {
    let decoded = decode_rgba(bytes, ArtworkSize::Small.side())?;
    let small = image::imageops::resize(
        &decoded,
        BACKDROP_SIDE,
        BACKDROP_SIDE,
        image::imageops::FilterType::Triangle,
    );
    let mut pixels = image::imageops::blur(&small, BACKDROP_SIGMA);
    let mut sum = [0u64; 3];
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let [r, g, b, _] = pixel.map(f32::from);
        let luma = 0.299 * r + 0.587 * g + 0.114 * b;
        let boost = |c: f32| (luma + (c - luma) * 1.35).clamp(0.0, 255.0) as u8;
        // GPUI 图集按 BGRA 上传。
        (pixel[0], pixel[1], pixel[2]) = (boost(b), boost(g), boost(r));
        sum[0] += u64::from(pixel[2]);
        sum[1] += u64::from(pixel[1]);
        sum[2] += u64::from(pixel[0]);
    }
    let count = (pixels.len() / 4).max(1) as u64;
    let [r, g, b] = sum.map(|channel| (channel / count) as u32);
    let decoded_bytes = pixels.len();
    Ok(CachedImage {
        image: Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])),
        decoded_bytes,
        tone: Some(r << 16 | g << 8 | b),
    })
}

// 只在 load 的后台任务内调用：按头部尺寸先行校验，再解码为 BGRA，大封面缩到档位边长。
fn prepare_image(bytes: &[u8], side: u32) -> Result<CachedImage, ()> {
    let mut pixels = decode_rgba(bytes, side)?;
    // GPUI 图集按 BGRA 上传。
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let decoded_bytes = pixels.len();
    Ok(CachedImage {
        image: Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])),
        decoded_bytes,
        tone: None,
    })
}

fn decode_rgba(bytes: &[u8], side: u32) -> Result<image::RgbaImage, ()> {
    use image::ImageDecoder as _;

    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(());
    }
    let format = match static_format(bytes).ok_or(())? {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Webp => image::ImageFormat::WebP,
        _ => return Err(()),
    };
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_DECODED_BYTES as u64);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| ())?;
    let orientation = decoder.orientation().map_err(|_| ())?;
    let mut decoded = image::DynamicImage::from_decoder(decoder).map_err(|_| ())?;
    decoded.apply_orientation(orientation);
    if decoded.width() > side || decoded.height() > side {
        decoded = decoded.thumbnail(side, side);
    }
    Ok(decoded.into_rgba8())
}

pub(crate) fn read_limited(reader: impl Read) -> Result<Vec<u8>, ()> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(());
    }
    Ok(bytes)
}

// 响应头只需声明为受支持的静态图片；网易 CDN 会把 PNG 标成 image/jpg，实际格式由 static_format 按字节判断。
fn supported_mime(content_type: &str) -> bool {
    content_type.split(';').next().is_some_and(|mime| {
        ["image/jpeg", "image/jpg", "image/png", "image/webp"].contains(&mime.trim())
    })
}

fn static_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.ends_with(&[0xff, 0xd9]) && jpeg_size(bytes).is_some_and(size_allowed) {
        Some(ImageFormat::Jpeg)
    } else if png_size(bytes).is_some() {
        Some(ImageFormat::Png)
    } else if webp_size(bytes).is_some() {
        Some(ImageFormat::Webp)
    } else {
        None
    }
}

fn size_allowed((width, height): (u32, u32)) -> bool {
    width > 0
        && height > 0
        && width <= MAX_IMAGE_SIDE
        && height <= MAX_IMAGE_SIDE
        && u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS
}

fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut offset = 2;
    while bytes.get(offset) == Some(&0xff) {
        while bytes.get(offset) == Some(&0xff) {
            offset += 1;
        }
        let marker = *bytes.get(offset)?;
        offset += 1;
        match marker {
            0xd9 | 0xda => return None,
            0x01 | 0xd0..=0xd8 => continue,
            _ => {}
        }
        let length_bytes = bytes.get(offset..offset + 2)?;
        let length = u16::from_be_bytes(length_bytes.try_into().ok()?) as usize;
        if length < 2 {
            return None;
        }
        let end = offset.checked_add(length)?;
        let segment = bytes.get(offset..end)?;
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            if length < 8 {
                return None;
            }
            let height = u16::from_be_bytes(segment[3..5].try_into().ok()?);
            let width = u16::from_be_bytes(segment[5..7].try_into().ok()?);
            return Some((u32::from(width), u32::from(height)));
        }
        offset = end;
    }
    None
}

fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.get(8..16) != Some(&b"\0\0\0\rIHDR"[..]) {
        return None;
    }
    let dimensions = bytes.get(16..24)?;
    let width = u32::from_be_bytes(dimensions[..4].try_into().unwrap());
    let height = u32::from_be_bytes(dimensions[4..].try_into().unwrap());
    if !size_allowed((width, height)) {
        return None;
    }
    let mut offset = 8;
    while let Some(header) = bytes.get(offset..offset + 8) {
        let length = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let end = offset
            .checked_add(12)
            .and_then(|start| start.checked_add(length))?;
        if end > bytes.len() || &header[4..] == b"acTL" {
            return None;
        }
        if &header[4..] == b"IEND" {
            return (length == 0 && end == bytes.len()).then_some((width, height));
        }
        offset = end;
    }
    None
}

fn webp_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 20 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let size = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    if size.checked_add(8) != Some(bytes.len()) {
        return None;
    }
    let mut offset = 12;
    let mut image = false;
    let mut dimensions = (0, 0);
    while let Some(header) = bytes.get(offset..offset + 8) {
        let length = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start.checked_add(length)?;
        if end > bytes.len() || [&b"ANIM"[..], &b"ANMF"[..]].contains(&&header[..4]) {
            return None;
        }
        let data = &bytes[start..end];
        match &header[..4] {
            b"VP8X" => {
                if length < 10 || data[0] & 0x02 != 0 {
                    return None;
                }
                let width = u32::from_le_bytes([data[4], data[5], data[6], 0]) + 1;
                let height = u32::from_le_bytes([data[7], data[8], data[9], 0]) + 1;
                if !size_allowed((width, height)) {
                    return None;
                }
                dimensions = (dimensions.0.max(width), dimensions.1.max(height));
            }
            b"VP8 " => {
                if length < 10 || &data[3..6] != b"\x9d\x01\x2a" {
                    return None;
                }
                let width = u16::from_le_bytes([data[6], data[7]]) & 0x3fff;
                let height = u16::from_le_bytes([data[8], data[9]]) & 0x3fff;
                if !size_allowed((u32::from(width), u32::from(height))) {
                    return None;
                }
                dimensions = (
                    dimensions.0.max(u32::from(width)),
                    dimensions.1.max(u32::from(height)),
                );
                image = true;
            }
            b"VP8L" => {
                if length < 5 || data[0] != 0x2f {
                    return None;
                }
                let bits = u32::from_le_bytes(data[1..5].try_into().unwrap());
                if bits >> 29 != 0
                    || !size_allowed(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
                {
                    return None;
                }
                dimensions = (
                    dimensions.0.max((bits & 0x3fff) + 1),
                    dimensions.1.max(((bits >> 14) & 0x3fff) + 1),
                );
                image = true;
            }
            _ => {}
        }
        offset = end + length % 2;
    }
    (image && offset == bytes.len()).then_some(dimensions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{AppContext, TestAppContext};
    use std::io::Cursor;

    fn tiny_image() -> Arc<RenderImage> {
        Arc::new(RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::new(1, 1),
        )]))
    }

    #[test]
    fn only_public_https_cdn_urls_are_accepted_and_thumbnail_queries_are_fixed() {
        assert_eq!(
            artwork_url("https://p1.music.126.net/cover.jpg?param=9000y9000&token=secret#x")
                .unwrap()
                .as_str(),
            "https://p1.music.126.net/cover.jpg?param=512y512"
        );
        assert_eq!(
            artwork_url("https://y.gtimg.cn/music/photo_new/T002R300x300M000abc.jpg?token=x")
                .unwrap()
                .as_str(),
            "https://y.gtimg.cn/music/photo_new/T002R300x300M000abc.jpg"
        );
        assert!(artwork_url("https://qpic.y.qq.com/a.jpg").is_some());
        for raw in [
            "http://p1.music.126.net/a.jpg",
            "//p1.music.126.net/a.jpg",
            "https://localhost/a.jpg",
            "https://127.0.0.1/a.jpg",
            "https://[::1]/a.jpg",
            "https://p1.music.126.net.evil.test/a.jpg",
            "https://evil-music.126.net/a.jpg",
            "https://user:pass@p1.music.126.net/a.jpg",
            "https://p1.music.126.net:443/a.jpg",
            "https://p1.music.126.net:8443/a.jpg",
            "https://p1.music.126.net\\@evil.test/a.jpg",
            "https://p1.music.126.net/",
            "https://p1.music.126.net/\na.jpg",
        ] {
            assert!(artwork_url(raw).is_none(), "{raw:?}");
        }
        assert!(artwork_url(&format!("https://p1.music.126.net/{}", "x".repeat(2048))).is_none());
    }

    #[test]
    fn small_qishui_covers_use_cdn_thumbnails_without_changing_large_requests() {
        let url = artwork_url(
            "https://p3-luna.douyinpic.com/img/tos-cn/song~tplv-b829550vbb-resize:300:300.jpg?unused=1",
        ).unwrap();
        assert_eq!(
            qishui_small_url(&url, ArtworkSize::Small).unwrap().as_str(),
            "https://p3-luna.douyinpic.com/img/tos-cn/song~tplv-b829550vbb-resize:128:128.jpg",
        );
        assert!(qishui_small_url(&url, ArtworkSize::Medium).is_none());
        let mode_icon =
            Url::parse("https://p3-luna.douyinpic.com/img/mode-resize:96:96.image").unwrap();
        assert!(qishui_small_url(&mode_icon, ArtworkSize::Small).is_none());
        let other = Url::parse("https://y.gtimg.cn/music/song-resize:300:300.jpg").unwrap();
        assert!(qishui_small_url(&other, ArtworkSize::Small).is_none());
    }

    #[test]
    fn response_reader_stops_at_the_encoded_byte_limit() {
        assert_eq!(
            read_limited(Cursor::new(vec![1; MAX_IMAGE_BYTES]))
                .unwrap()
                .len(),
            MAX_IMAGE_BYTES
        );
        let mut reader = Cursor::new(vec![1; MAX_IMAGE_BYTES + 100]);
        assert!(read_limited(&mut reader).is_err());
        assert_eq!(reader.position(), MAX_IMAGE_BYTES as u64 + 1);
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
        chunk.extend(kind);
        chunk.extend(data);
        chunk.extend([0; 4]);
        chunk
    }

    fn webp_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut chunk = kind.to_vec();
        chunk.extend((data.len() as u32).to_le_bytes());
        chunk.extend(data);
        if !data.len().is_multiple_of(2) {
            chunk.push(0);
        }
        chunk
    }

    fn webp(chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        body.extend(chunks.iter().flatten());
        let mut result = b"RIFF".to_vec();
        result.extend((body.len() as u32).to_le_bytes());
        result.extend(body);
        result
    }

    // 16×16 的 VP8 关键帧头。
    const VP8_16: [u8; 10] = [0, 0, 0, 0x9d, 0x01, 0x2a, 16, 0, 16, 0];

    #[test]
    fn format_follows_static_bytes_under_image_mime_and_animation_is_rejected() {
        // 带 SOF0（16×16）的最小 JPEG；缺少尺寸段时拒绝。
        let jpeg = [
            0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x10, 0x00, 0x10, 0x01, 0x01, 0x11,
            0x00, 0xff, 0xd9,
        ];
        assert!(static_format(&[0xff, 0xd8, 0xff, 0xe0, 0xff, 0xd9]).is_none());
        assert_eq!(static_format(&jpeg), Some(ImageFormat::Jpeg));
        // 响应头只做“是受支持的静态图片”判断；网易 CDN 实测会把 PNG 封面标成 image/jpg。
        assert!(supported_mime("image/jpeg; charset=binary"));
        assert!(supported_mime("image/jpg"));
        assert!(!supported_mime("image/gif"));
        assert!(!supported_mime("text/html"));
        assert!(static_format(b"GIF89a").is_none());
        assert!(static_format(b"<svg/>").is_none());
        assert!(static_format(b"<html/>").is_none());
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        // 16×16 的 IHDR；校验会拒绝宽高为 0 的图。
        png.extend(png_chunk(
            b"IHDR",
            &[0, 0, 0, 16, 0, 0, 0, 16, 8, 6, 0, 0, 0],
        ));
        let mut animated_png = png.clone();
        png.extend(png_chunk(b"IEND", &[]));
        assert_eq!(static_format(&png), Some(ImageFormat::Png));
        animated_png.extend(png_chunk(b"acTL", &[0; 8]));
        animated_png.extend(png_chunk(b"IEND", &[]));
        assert!(static_format(&animated_png).is_none());
        assert!(static_format(&png[..png.len() - 1]).is_none());
        let still = webp(&[webp_chunk(b"VP8 ", &VP8_16)]);
        assert_eq!(static_format(&still), Some(ImageFormat::Webp));
        let animated = webp(&[
            webp_chunk(b"VP8X", &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            webp_chunk(b"VP8 ", &VP8_16),
        ]);
        assert!(static_format(&animated).is_none());
        let animated = webp(&[webp_chunk(b"ANIM", &[0; 6]), webp_chunk(b"VP8 ", &VP8_16)]);
        assert!(static_format(&animated).is_none());
        assert!(static_format(&still[..still.len() - 1]).is_none());
    }

    #[test]
    fn cache_evicts_oldest_entries_by_count_but_keeps_in_flight() {
        let mut cache = ArtworkCache::new();
        cache.entries.insert(
            "loading".into(),
            Entry {
                state: State::Loading { attempts: 1 },
                touched: 0,
            },
        );
        for index in 0..MAX_ENTRIES - 1 {
            cache.entries.insert(
                index.to_string(),
                Entry {
                    state: State::Failed {
                        attempts: 2,
                        retry_after: Instant::now(),
                    },
                    touched: index as u64 + 1,
                },
            );
        }
        cache.make_room(0, true);
        assert_eq!(cache.entries.len(), MAX_ENTRIES - 1);
        assert!(!cache.entries.contains_key("0"));
        assert!(cache.entries.contains_key("loading"));
    }

    #[gpui_kit::test]
    fn ready_loading_failed_and_full_concurrency_do_not_start_network(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let cache = cx.new(|_| ArtworkCache::new());
            cache.update(cx, |cache, cx| {
                let raw = "https://p1.music.126.net/a.jpg";
                let key = format!("512:{}", artwork_url(raw).unwrap());
                let image = tiny_image();
                cache.entries.insert(
                    key.clone(),
                    Entry {
                        state: State::Ready(CachedImage {
                            image: image.clone(),
                            decoded_bytes: 4,
                            tone: None,
                        }),
                        touched: 0,
                    },
                );
                cache.decoded_bytes = 4;
                assert!(Arc::ptr_eq(
                    &cache.get(raw, ArtworkSize::Large, cx).unwrap(),
                    &image
                ));
                cache.entries.get_mut(&key).unwrap().state = State::Loading { attempts: 1 };
                assert!(cache.get(raw, ArtworkSize::Large, cx).is_none());
                cache.entries.get_mut(&key).unwrap().state = State::Failed {
                    attempts: MAX_ATTEMPTS,
                    retry_after: Instant::now() - Duration::from_secs(1),
                };
                assert!(cache.get(raw, ArtworkSize::Large, cx).is_none());
                cache.entries.get_mut(&key).unwrap().state = State::Failed {
                    attempts: 1,
                    retry_after: Instant::now() + RETRY_DELAY,
                };
                assert!(cache.get(raw, ArtworkSize::Large, cx).is_none());
                cache.active = MAX_CONCURRENT;
                assert!(
                    cache
                        .get("https://p1.music.126.net/b.jpg", ArtworkSize::Large, cx)
                        .is_none()
                );
                assert_eq!(cache.entries.len(), 1);
                assert_eq!(cache.active, MAX_CONCURRENT);
                cache.entries.clear();
                cache.decoded_bytes = 0;
                cache.active = 0;
                for index in 0..MAX_ENTRIES {
                    cache.entries.insert(
                        index.to_string(),
                        Entry {
                            state: State::Failed {
                                attempts: MAX_ATTEMPTS,
                                retry_after: Instant::now() + RETRY_DELAY,
                            },
                            touched: index as u64,
                        },
                    );
                }
                assert!(
                    cache
                        .get("https://p1.music.126.net/c.jpg", ArtworkSize::Large, cx)
                        .is_none()
                );
                assert_eq!(cache.entries.len(), MAX_ENTRIES);
                assert_eq!(cache.active, 0);
            });
        });
    }

    fn sized_png(width: u32, height: u32) -> Vec<u8> {
        let mut ihdr = width.to_be_bytes().to_vec();
        ihdr.extend(height.to_be_bytes());
        ihdr.extend([8, 6, 0, 0, 0]);
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend(png_chunk(b"IHDR", &ihdr));
        png.extend(png_chunk(b"IEND", &[]));
        png
    }

    #[test]
    fn supported_headers_bound_dimensions() {
        let png = sized_png(2048, 2048);
        assert_eq!(png_size(&png), Some((2048, 2048)));
        assert!(static_format(&sized_png(2049, 1)).is_none());
        assert!(static_format(&sized_png(1, 0)).is_none());
        let mut jpeg = vec![
            0xff, 0xd8, 0xff, 0xc0, 0, 0x0b, 8, 0, 16, 0, 16, 1, 1, 0x11, 0, 0xff, 0xd9,
        ];
        assert_eq!(jpeg_size(&jpeg), Some((16, 16)));
        jpeg[9..11].copy_from_slice(&2049_u16.to_be_bytes());
        assert!(static_format(&jpeg).is_none());
        let mut vp8 = VP8_16;
        assert_eq!(
            webp_size(&webp(&[webp_chunk(b"VP8 ", &vp8)])),
            Some((16, 16))
        );
        vp8[6..8].copy_from_slice(&2049_u16.to_le_bytes());
        assert!(static_format(&webp(&[webp_chunk(b"VP8 ", &vp8)])).is_none());
        let large_canvas = webp(&[
            webp_chunk(b"VP8X", &[0, 0, 0, 0, 0, 8, 0, 0, 0, 0]),
            webp_chunk(b"VP8 ", &VP8_16),
        ]);
        assert!(static_format(&large_canvas).is_none());
        let lossless = webp(&[webp_chunk(b"VP8L", &[0x2f, 0, 0, 0, 0])]);
        assert_eq!(webp_size(&lossless), Some((1, 1)));
    }

    fn encoded_png(width: u32, height: u32) -> Vec<u8> {
        let fixture = image::RgbaImage::from_pixel(width, height, image::Rgba([24, 80, 160, 255]));
        let mut output = Cursor::new(Vec::new());
        fixture
            .write_to(&mut output, image::ImageFormat::Png)
            .unwrap();
        output.into_inner()
    }

    #[test]
    fn real_large_image_is_resized_and_small_image_keeps_its_size() {
        let source = encoded_png(2048, 2048);
        assert!(source.len() <= MAX_IMAGE_BYTES);
        let prepared = prepare_image(&source, 512).unwrap();
        let size = prepared.image.size(0);
        assert_eq!((size.width.0, size.height.0), (512, 512));
        assert_eq!(prepared.decoded_bytes, 1024 * 1024);
        // 输入为 RGBA(24, 80, 160)，上传前换成 BGRA。
        assert_eq!(
            &prepared.image.as_bytes(0).unwrap()[..4],
            &[160, 80, 24, 255]
        );
        // 行内小图只解码到小档位，像素预算约为 512px 的 1/16。
        assert_eq!(ArtworkSize::for_edge(56.0), ArtworkSize::Small);
        assert_eq!(ArtworkSize::for_edge(147.0), ArtworkSize::Medium);
        assert_eq!(ArtworkSize::for_edge(300.0), ArtworkSize::Large);
        let prepared = prepare_image(&source, ArtworkSize::Small.side()).unwrap();
        let size = prepared.image.size(0);
        assert_eq!((size.width.0, size.height.0), (128, 128));
        assert_eq!(prepared.decoded_bytes, 128 * 128 * 4);

        let prepared = prepare_image(&encoded_png(16, 8), 512).unwrap();
        let size = prepared.image.size(0);
        assert_eq!((size.width.0, size.height.0), (16, 8));
        assert_eq!(prepared.decoded_bytes, 16 * 8 * 4);
    }

    #[test]
    fn backdrop_is_small_blurred_and_cached_apart_from_cover_sizes() {
        let prepared = prepare_sized(&encoded_png(1024, 512), ArtworkSize::Backdrop).unwrap();
        let size = prepared.image.size(0);
        assert_eq!(
            (size.width.0, size.height.0),
            (BACKDROP_SIDE as i32, BACKDROP_SIDE as i32)
        );
        assert_eq!(
            prepared.decoded_bytes,
            (BACKDROP_SIDE * BACKDROP_SIDE * 4) as usize
        );
        // 纯色图模糊后颜色不变，饱和度提升让蓝色更蓝，并已换成 BGRA。
        let [b, g, r, a] = prepared.image.as_bytes(0).unwrap()[..4] else {
            unreachable!()
        };
        assert_eq!(a, 255);
        assert!(b > 160 && r < 24 && g < 90, "{b} {g} {r}");
        assert_ne!(ArtworkSize::Backdrop.key(), ArtworkSize::Small.key());
    }

    #[gpui_kit::test]
    fn decoded_budget_evicts_lru_and_evicted_images_can_load_again(cx: &mut TestAppContext) {
        let source = encoded_png(512, 512);
        cx.update(|cx| {
            let cache = cx.new(ArtworkCache::install);
            cache.update(cx, |cache, cx| {
                let count = MAX_DECODED_BYTES / (512 * 512 * 4);
                for index in 0..=count {
                    let key = format!(
                        "512:{}",
                        artwork_url(&format!("https://p1.music.126.net/{index}.png")).unwrap()
                    );
                    let cached = prepare_image(&source, 512).unwrap();
                    assert!(cache.begin_request(&key, cx));
                    cache.finish(key, Ok(cached), cx);
                    assert!(cache.decoded_bytes <= MAX_DECODED_BYTES);
                }
                assert_eq!(cache.decoded_bytes, MAX_DECODED_BYTES);
                assert_eq!(cache.entries.len(), count);
                let raw = "https://p1.music.126.net/0.png";
                let key = format!("512:{}", artwork_url(raw).unwrap());
                assert!(!cache.entries.contains_key(&key));
                assert!(cache.begin_request(&key, cx));
                assert!(matches!(
                    cache.entries[&key].state,
                    State::Loading { attempts: 1 }
                ));
                let reloaded = prepare_image(&source, 512).unwrap();
                let image = reloaded.image.clone();
                cache.finish(key, Ok(reloaded), cx);
                assert!(Arc::ptr_eq(
                    &cache.get(raw, ArtworkSize::Large, cx).unwrap(),
                    &image
                ));
                assert_eq!(cache.decoded_bytes, MAX_DECODED_BYTES);
                assert_eq!(cache.active, 0);
            });
        });
    }

    struct Painted(Arc<RenderImage>);

    impl gpui_kit::Render for Painted {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            use gpui_kit::Styled as _;
            gpui_kit::img(self.0.clone()).size(gpui_kit::px(8.0))
        }
    }

    #[gpui_kit::test]
    fn evicted_and_released_images_leave_the_window_atlas(cx: &mut TestAppContext) {
        let image = tiny_image();
        let cache = cx.update(|cx| {
            let cache = cx.new(ArtworkCache::install);
            cache.update(cx, |cache, _| {
                cache.decoded_bytes = 4;
                cache.entries.insert(
                    "image".into(),
                    Entry {
                        state: State::Ready(CachedImage {
                            image: image.clone(),
                            decoded_bytes: 4,
                            tone: None,
                        }),
                        touched: 0,
                    },
                );
            });
            cache
        });
        let window = cx.add_window({
            let image = image.clone();
            move |_, _| Painted(image)
        });
        let handle: gpui_kit::AnyWindowHandle = window.into();
        cx.update_window(handle, |_, window, cx| {
            use gpui_kit::test::TestWindowExt as _;
            window.render_frame(cx);
            assert!(window.has_image_atlas_entry(&image));
        })
        .unwrap();
        cx.update(|_| drop(cache));
        cx.update_window(handle, |_, window, _| {
            assert!(!window.has_image_atlas_entry(&image))
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn eviction_during_window_render_still_leaves_that_window_atlas(cx: &mut TestAppContext) {
        let image = tiny_image();
        let cache = cx.update(|cx| cx.new(ArtworkCache::install));
        let window = cx.add_window({
            let image = image.clone();
            move |_, _| Painted(image)
        });
        let handle: gpui_kit::AnyWindowHandle = window.into();
        cx.update_window(handle, |_, window, cx| {
            use gpui_kit::test::TestWindowExt as _;
            window.render_frame(cx);
            assert!(window.has_image_atlas_entry(&image));
            // 模拟渲染中 `get` 触发的淘汰：此时当前窗口已借出。
            cache.update(cx, |_, cx| release_images(vec![image.clone()], cx));
        })
        .unwrap();
        cx.update_window(handle, |_, window, _| {
            assert!(!window.has_image_atlas_entry(&image))
        })
        .unwrap();
    }
}
