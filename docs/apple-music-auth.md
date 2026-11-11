# Apple Music 登录评估（A01）

记录日期：2026-11-10。本文只做评估，不包含源码，也不代表已接入。对应[执行清单](feature-migration-checklist.md#apple-music独立评估分支)中的 A01。

## 结论

Apple Music 没有扫码登录，旧版的做法也无法直接移植。本轮跳过实现。

## 旧版 Simple Music 的做法

以下内容只读自相邻仓库 `Mineradio-Next`，未作任何修改：

- 授权在应用自己的 Electron `BrowserWindow` 中进行（`electron/modules/apple-music-web-session.ts`）。窗口打开 `music.apple.com`，只在需要授权时显示，授权后隐藏。账号 Cookie 保存在持久分区 `persist:simplemusic-apple-music`。
- 页面内的 MusicKit JS 用开发者令牌初始化（环境变量 `SIMPLEMUSIC_APPLE_MUSIC_DEVELOPER_TOKEN` 或已保存的配置），授权后取得 `musicUserToken` 和 storefront（`server/lib/apple-music-page.ts`）。
- 旧版会记住上次的账号地区，下次直接打开对应地区的登录页，避免按出口 IP 被跳转到其他地区。启动时在后台静默恢复会话；关闭平台时销毁页面，但保留 Cookie。
- 播放同样依赖页面内的 MusicKit 与受保护的音频（DRM）。

## 本项目的约束

- 没有 WebView。常规播放不能以浏览器或常驻网页为基础（见 `AGENTS.md`）。
- Apple 内容不进入网易/QQ 的音频兜底、离线保存和下载链路。

## 可选路线

| 路线 | 做法 | 成本与风险 |
|---|---|---|
| 内嵌 WKWebView 只做授权 | 引入 wry 或直接调用 WKWebView，授权时打开 Apple 官网登录，取得 `media-user-token` 后关闭 | 新增 WebView 依赖与窗口生命周期；需要开发者令牌；授权后播放仍然需要 DRM，这一步不能解决播放 |
| 原生 MusicKit（macOS） | 用系统 MusicKit / `MPMusicPlayerController` 授权和播放 | 需要 Apple 开发者账号、签名与 MusicKit 授权；无法覆盖 Windows |
| 不接入 | 维持现状 | 无成本 |

授权和受保护音频（A02）必须一起评估：单独实现登录没有可用的价值。确定路线前，需要先测量所选方案的进程与内存开销，并记录在[性能说明](performance.md)中。
