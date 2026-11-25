# Sonora 实施与验证记录

2026-11-10，`dev`，基线提交 `955f89e`。[实施计划](../sonora-adoption.md)

## 1. 探索页分区更新

沿用有界网络线程池与现有请求顺序，账号歌单、推荐歌单、每日推荐及私人雷达分别提交。刷新时保留当前卡片，新内容在重新进入时应用。页内点击与网络回执绑定平台及账号版本，回执另核对批次。雷达 ID 在推荐分区显示前排除，雷达回执不会重排卡片。

GPUI 回归注入延迟和失败回执，验证雷达尚未返回时推荐已经可见、其后失败不移位、打开日推时有播放入口且可入队、刷新和浏览保持原队列、离页重进后应用更新、退出登录和过期批次清除或拒绝旧内容。独立复核补查了空日推重试与离页竞态。真实账号下的推荐刷新仍待验收。

## 2. 渐进解码实验

MacBook Pro，Apple M5，32 GB，macOS 27.0.1（26A434）。Rust 1.99.1 调试构建，Rodio 0.23.0，公开歌单的游客可播放曲目，两个测试线程分别测网易和 QQ。联网按现有地址解析、CDN 校验和整曲缓冲链路取得样本，临时文件由测试持有。随后每路按 64 KiB / 50 ms（1.25 MiB/s）重放至匿名文件，对比等待整曲与预缓冲 128 KiB 后开始解码，记录启动限速重放到首个非静音采样。两路使用同一个读取器和解码器，样本总数及采样指纹一致。

| 来源、曲目、音质 | 公网整曲缓冲及校验单次 | 采样数 | 整曲缓冲 P50 / P95 | 渐进 P50 / P95 |
|---|---:|---:|---:|---:|
| 网易云 · Hong Kong (feat. 王菲季候风) · exhigh，8,682,101 B | 198 ms | 19,138,824 | 6661 / 6661 ms | 111 / 111 ms |
| QQ · 溯 (Reverse)feat. 马吟吟 · 128k MP3，3,073,951 B | 213 ms | 16,936,752 | 2361 / 2361 ms | 111 / 112 ms |

两首均为 44.1 kHz、双声道、非试听。每路每条件 5 次，P95 用最近秩。限速原始值，单位为 ms。

| 来源 | 整曲缓冲 | 渐进 |
|---|---|---|
| 网易云 | 6661, 6661, 6661, 6661, 6661 | 111, 111, 111, 111, 111 |
| QQ | 2359, 2361, 2361, 2361, 2361 | 111, 112, 111, 111, 102 |

```zsh
DEVELOPER_DIR=/Library/Developer/CommandLineTools cargo test --locked live_progressive_audio_probe -- --ignored --nocapture
```

2026-11-19 生产链路改为边下边播后复测（同机、调试构建、公开歌单游客曲目）：`buffer_audio` 从发起到首个采样可解码，QQ「溯」128k MP3 为 128 ms，网易「海屿你」exhigh（11,839,725 B，48 kHz）为 186 ms；限速重放对照网易整曲 9052–9056 ms、渐进 101–106 ms，QQ 整曲 2353–2358 ms、渐进 102–106 ms，采样一致。单次公网样本，不代表 P95；应用内点击到出声尚未测量。

公开歌单冒烟和上述对照均通过。缓冲文件测试覆盖读已到达与未到达的字节位置，以及截断唤醒。实验解码在线程上进行，等待字节的读取器不能直接交给 Rodio 的实时混音回调。（以上为 11-10 实验时状态，生产链路已于 11-19 改为渐进。）实际出声时延、欠载、媒体时间 seek、断流恢复、切歌和退出登录的资源回收尚未通过渐进链路验收，预取排在这些门槛之后。[Rodio 0.23.0 解码说明](https://github.com/RustAudio/rodio/blob/v0.23.0/UPGRADE.md)

## 3. 播放区材质原型

本轮设计回到原版 Simple Music 的 [播放键细边](../../../Mineradio-Next/src/components/Player/PlayButtonGlass.tsx) 和 [资料库选中透镜](../../../Mineradio-Next/src/pages/LibraryPage.module.css)。主播放键使用透明圆面，主导航与资料库仅在选中指示器绘制细边，普通图标与滑块使用常规反馈。macOS 深色独立预览窗口已核对首页和播放区，点击资料库和本地音乐验证了两级选中状态。以下记录为早期材质实验。

本节记录使用环境变量启动的历史实验。当前版本由右上角「设置 → 界面风格」选择流体玻璃，材质已移至单个控件，见 [开发指南](../development.md#开始开发)。在 Apple Silicon macOS 27.0.1 的独立深色预览窗口核对了各自成形的播放键、切歌键、音量和进度滑块、导航、搜索框和菜单入口，并验证静音、恢复音量及更多菜单。Windows/Linux 的渲染与 GPU 开销尚未实测。

对照 [liquidImgui 的演示](https://github.com/charlie-x/liquidImgui#preview) 和 [玻璃 shader](https://github.com/charlie-x/liquidImgui/blob/main/examples/example_win32_directx11/src/glass/shaders.h) 后，改为每个控件按窗口坐标采样同一张氛围背景，颜色与材质分开，斜边高光限于控件轮廓。使用上一轮相同的合成封面在 macOS 深色独立窗口复核，控件内背景沿窗口位置变化，主播放键使用半透明圆面和浅色图标，静音与恢复音量读数为 35、0、35。自动测试覆盖取样坐标、滑块拖动和实色降级。当前取样使用应用的封面氛围层，实时桌面背景与逐像素折射只属于参考演示。

macOS 上可用 `SIMPLE_MUSIC_PLAYBACK_GLASS=1` 给左侧播放控制加半透明底、顶部高光及细边，保持原控件位置。默认沿用原样式，系统减少透明度或增强对比度时用实色底。构建后直接运行二进制可指定独立数据目录和外观。

```zsh
./scripts/run-demo.sh --build-only
SIMPLE_MUSIC_GPUI_DATA_DIR="$(mktemp -d)" SIMPLE_MUSIC_PLAYBACK_GLASS=1 \
  SIMPLE_MUSIC_APPEARANCE=light target/debug/simple-music-gpui
```

本机原生窗口对照了原样式、浅色、深色及 `SIMPLE_MUSIC_REDUCE_TRANSPARENCY=1` 实色降级，操作验证覆盖更多菜单展开与 Esc 收起。用底色分别合成纯黑、纯白背景，按相对亮度计算原型的进度文字最低对比度为浅色 12.84:1、深色 11.02:1，启用的滑轨为 3.34:1、3.29:1。实色模式分别为 15.73:1、12.79:1 和 4.09:1、3.82:1。此项为色值校验，真实亮暗封面和滚动覆盖仍待补测。

同一 macOS 调试构建、浅色空队列、前台静止、关闭性能浮层，启动 5 秒后每秒用 `ps` 采样 12 次。原样式 CPU 百分比为 `4.6, 0, 0.6, 0.6, 0, 0, 0, 0, 0, 0, 0, 0`，原型为 `0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0`。这是短时空闲观察，GPU、帧间隔、隐藏窗口和稳定资源预算仍待测。

锁定依赖为 GPUI Kit 0.8.1 和 GPUI Pre 0.3.10，公开样式未提供 Sonora 分支的 `backdrop_blur`。现有 GPUI macOS 窗口背景用 `BehindWindow`。AppKit 另有 `withinWindow`，仍需验证能否采样同一 GPUI 渲染层。当前原型采用半透明底与实色降级，依赖版本保持不变。[AppKit 窗口内混合](https://developer.apple.com/documentation/appkit/nsvisualeffectview/blendingmode-swift.enum/withinwindow) · [Sonora 玻璃源码](https://github.com/sonorahq/sonora/blob/ace5ea21771adc2d1b93ab9fc409a44b270e97a3/crates/ui/src/glass.rs)

2026-11-18 补测：Apple Silicon macOS 27.0.1 上，用独立 AppKit 对照窗口将 `NSGlassEffectView` 放在绘制彩色网格的 `CAMetalLayer` 上方。玻璃内部可见网格颜色的融合，说明系统材质能采样同一窗口里的 Metal 图层。对照窗的前景是独立的 AppKit `contentView`。GPUI 把听歌台的背景和交互控件画进同一 Metal 图层，直接覆盖会把控件也纳入玻璃背景。现阶段原生材质只在对照窗口验证。[Apple AppKit 玻璃用法](https://developer.apple.com/videos/play/wwdc2025/310/)

另用 `SIMPLE_MUSIC_PLAYBACK_GLASS=refract` 启动 Simple Music 独立测试实例，使用预放入隔离缓存的合成封面。深色窗口可见左侧播放区的采样变形，时间与播放控件仍可见，静音与恢复音量读数在 35、0、35 间正确切换。像素测试检查边缘采样偏移和中心颜色。贴图为固定 320 × 128，计入现有有界内存缓存，无逐帧采样和屏幕采集。浅色实际窗口、极亮封面及 GPU 占用未测。

## 4. Apple Music 独立验证

| 验收项 | macOS | Windows |
|---|---|---|
| A01 授权及恢复 | 原生 MusicKit 提供系统授权、订阅能力检查与默认令牌管理，授权提示需 `NSAppleMusicUsageDescription`。本机 SDK 已通过类型检查；签名应用、订阅账户的首次授权、重启恢复及撤销后重登待测。 | MusicKit on the Web 使用应用的开发者令牌与用户授权。已核对官方浏览器路径；宿主内的授权窗口、恢复及失效重登待验证。 |
| A02 受保护播放 | `ApplicationMusicPlayer`（macOS 14 起）的队列、播放、暂停、定位和下一首已通过本机类型检查。实际出声、完整曲目和媒体键待测。 | 浏览器 SDK 提供受保护播放；应用内宿主的整曲、定位和媒体键待测。 |
| A03 安装与资源 | 使用系统 MusicKit 框架可验证原生路径，需用实际应用身份验证开发者配置、签名分发及相关系统服务开销。 | 若走嵌入方案，WebView2 Runtime 由 Microsoft 提供，安装需检测运行时是否存在。还需证明该宿主支持 Apple 的授权和受保护播放，实测渲染及媒体子进程开销。 |
| A04 接入决定 | 先通过 A01–A03 再定接入。 | 独立验收后再决定平台范围。 |

Sonora 对照路径从网页取得授权、用 CDM 播放，macOS 和 Windows 分别寻找本机 `libwidevinecdm.dylib` 和 `widevinecdm.dll`。它可以使用已有浏览器组件或单独下载，分发许可、平台兼容及资源开销均未在本项目验证。Sonora 的账户文件与本项目要求的受保护凭据存储不同，原生 MusicKit 可先验证系统托管授权。Apple 受保护播放维持独立边界。[Sonora CDM 来源](https://github.com/sonorahq/sonora/blob/ace5ea21771adc2d1b93ab9fc409a44b270e97a3/crates/widevine/src/source.rs) · [Apple MusicKit](https://developer.apple.com/musickit/) · [Web 授权](https://js-cdn.music.apple.com/musickit/v3/docs?path=%2Fdocs%2Fuser-authorization--page) · [WebView2 分发](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution)

## 代码检查

格式和 Clippy 检查通过。默认回归 161 项通过、7 项显式联网检查默认忽略。探索页的两个界面用例也在玻璃原型与减少透明度同时开启时通过。另单独执行了两平台公开歌单检查和渐进解码实验。依赖仍有既有的 `block 0.1.6` 未来 Rust 兼容提示。
