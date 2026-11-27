# 资源说明

## Demo 试听片段

`morning.wav`、`tide.wav`、`night.wav` 为本项目生成的原创合成音频，各 16 秒、22050Hz、单声道 PCM16，用于验证解码、真实输出、进度与自然结束。不是商业歌曲、录音素材或真实歌手作品。

音频通过正弦音、固定音阶、短包络与首尾淡入淡出合成，不依赖外部音频服务。样例随程序嵌入，未导入用户文件时也能直接试听。

## 控件与平台标识

`tray.ico` 是本项目绘制的渐变音符图标，嵌入 Windows 程序供系统托盘使用。

`glyphs/play.svg`、`pause.svg`、`forward.svg`、`backward.svg` 为本项目 2026-10-31 新画的实心播放控制图形。当前界面只嵌入这四个图形、`interface/heart.svg`、`interface/heart-filled.svg`、四个 `interface/library-*.svg`（2026-11-19 起用于流体玻璃资料库分段）与两个平台标识；以下其余 `interface/` 文件及 `ambient.svg` 已不再嵌入，保留待清理，来源说明照旧。

控件图标来自 GPUI Kit 随附的 Lucide 图标；`src/ui.rs` 使用官方 `icon_assets!` 按需嵌入额外图标，并回退默认控件资源。

`interface/play.svg`、`pause.svg`、`previous.svg`、`next.svg`、`mode-repeat.svg`、`mode-repeat-one.svg`、`mode-shuffle.svg`、`volume-high.svg`、`volume-low.svg`、`volume-mute.svg`、`mini-player.svg`、`lyrics.svg`、`add-square.svg`、`accompaniment.svg`、`queue.svg`、`more.svg`、`chevron-up.svg` 的路径取自相邻原项目 `src/components/Player/` 下的 `PlayerBar.tsx`、`TrackInfo.tsx`、`QueuePanel.tsx`、`MoreMenu.tsx` 与 `AccompanimentButton.tsx`（GPL-3.0-only），随程序嵌入；原版没有“顺序播放”模式，`mode-sequential.svg` 为本项目新画。`interface/heart.svg`、`heart-filled.svg` 的心形路径取自相邻原项目 `src/components/ui/HeartIcon.tsx`（GPL-3.0-only，与本项目许可证一致），分为描边与实心两份。

`interface/library-playlists.svg`、`library-collected.svg`、`library-recent.svg`、`library-local.svg`、`row-play.svg`、`caret.svg`、`refresh.svg` 的路径取自相邻原项目 `src/pages/LibraryTabIcons.tsx`、`LibraryShelf.tsx`、`TrackRow.tsx` 与 `LibraryPage.tsx`（GPL-3.0-only）。

`branding/netease.svg`、`branding/qq.svg` 的矢量路径移植自相邻原项目 [`src/components/ui/brand-logos.tsx`](../../Mineradio-Next/src/components/ui/brand-logos.tsx)，用于识别当前音源。原注分别记录：网易云音乐来自 Simple Icons（CC0）；QQ 音乐来自 Wikipedia `File:QQ_Music2023.svg`（2023 版双色标识）。`branding/kugou.png`、`branding/qishui.png` 原样复制自相邻原项目 `src/assets/brand/`，原注记录为 App Store 中国区官方上架图标（256×256 方图，界面裁成圆形），用于标识歌词来源及相应的平台入口。此处按来源分别记录，不将 QQ 或全部第三方品牌统一声明为 CC0；项目整体 GPL-3.0-only 声明不替代各标识的来源说明。

## 静态氛围背景与在线封面

`interface/ambient.svg` 是本轮参照原版界面样式新写的静态渐变背景，随应用嵌入，无网络请求或图片生成工具参与，不包含实时流体、动画或 backdrop blur。

在线曲目、歌单和推荐封面来自当前平台响应的公开 CDN 地址，通过 `src/artwork.rs` 的独立无 Cookie 客户端和有界内存缓存按需读取；没有把在线封面打包成项目原创素材，没有迁移旧项目用户数据。请求边界、缓存预算和未验收范围见 [高保真复刻记录](../docs/checks/2026-10-30-ui-fidelity.md)。

## 切歌动态图形（2026-11-12）

`src/motion.rs` 的双三角几何、镜像和 420ms 推进轨迹参考相邻 Simple Music `Mineradio-Next/src/components/Player/PlayerBar.tsx`、`PlayerBar.module.css` 与 `PlayerControl.module.css`（GPL-3.0-only），改用 GPUI 路径绘制，无新增图片依赖；旧 `glyphs/forward.svg`、`backward.svg` 仍保留嵌入，听歌台切歌按钮已不再使用。
