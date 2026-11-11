# 开发指南

本文件记录当前工程的开发入口和实现约定。产品取舍见 [PRODUCT.md](../PRODUCT.md)，协作流程见 [CONTRIBUTING.md](../CONTRIBUTING.md)，代理约束见 [AGENTS.md](../AGENTS.md)。目标架构与当前实现分别描述，不能用规划替代源码现状。

## 当前基线

| 项目 | 当前配置 |
|---|---|
| 工程 | 单个 Rust binary package，入口 `src/main.rs`，无 Node/Electron 开发服务 |
| 工具链 | `rust-toolchain.toml` 固定 Rust 1.99.1，包含 rustfmt、Clippy |
| 语言 | Edition 2024，`Cargo.toml` 声明最低 Rust 1.99 |
| 界面 | GPUI Kit 0.8.1，配套 GPUI 快照由锁文件确定 |
| 音频 | Rodio 0.23.0，仅开启播放与所需格式 |
| 网络 | Reqwest 0.13.5 blocking 客户端，放在后台调用 |
| 封面缩图 | `image = 0.25.10`，显式启用 JPEG/PNG/WebP；沿用已锁定的传递依赖版本，没有升级其他依赖 |
| 系统集成 | 仅 macOS：`objc2-media-player = 0.3.2`；`objc2` 系列与 GPUI 依赖树版本一致 |
| 依赖 | 直接依赖固定版本，提交依赖变更时同时维护 `Cargo.lock` |
| 运行环境 | 本机在 Apple Silicon macOS 开展过本地 Demo 验证；开发 `.app` 声明 macOS 15.0 起，其他平台尚未验收 |

当前已完成代码检查、独立复核及公开歌单联网读取/歌词/音频解码，最新结果见 [歌单检查](checks/2026-10-29-playlist-playback.md)。真实账号、声音和原生窗口生命周期尚未联调。早期本地 Demo 的历史记录见 [demo.md](demo.md)，不能替代本次或未来的新代码检查。

## 开始开发

先阅读根目录 README、产品范围、界面原则和协作约束，再按任务阅读对应模块文档。确认工作目录是 `simple-music-gpui`，不要在相邻的 `Mineradio-Next` 中误改旧实现或存档。

环境需要 rustup、对应平台的开发工具和图形桌面；macOS 需要可用的 Command Line Tools。依赖与工具链首次使用可能需要下载。版本以工程配置为准，不顺手升级 GPUI、Rodio 或系统默认工具链。

允许构建与运行后，在项目根执行：

```zsh
./scripts/run-demo.sh
```

仅生成当前开发应用、不启动时使用 `./scripts/run-demo.sh --build-only`。需要对比优化后的运行表现时加 `--release`（可与 `--build-only` 同用），产物在 `target/release/Simple Music GPUI Demo.app`；默认仍为未优化的调试构建。

脚本先执行 `cargo build --locked`（`--release` 时加 `--release`）。macOS 下将二进制包装到 `target/<debug|release>/Simple Music GPUI Demo.app` 并打开；其他系统直接执行调试二进制，但该路径尚未验收。macOS 已有 Command Line Tools 且未指定 `DEVELOPER_DIR` 时，脚本只为当前进程选择它，不修改系统 Xcode 设置。

更新代码后先退出旧实例，再重新启动；脚本不会主动结束旧进程。该 `.app` 是开发运行包装，没有正式签名、安装或自动更新流程。

## 当前目录与职责

| 路径 | 当前职责 |
|---|---|
| `src/main.rs` | GPUI 窗口、页面状态、核心状态投影及视图请求协调 |
| `src/interface.rs` | 左侧听歌台（当前曲、控制、队列）、顶部玻璃分段导航与平台切换、探索/资料库/列表页及歌词页；调用既有业务协调入口 |
| `src/ui.rs` | 深浅语义色与实色降级、外观与辅助偏好同步、玻璃/浮层表面、按钮与细轨滑块和 `Assets`；按需嵌入扩展图标、播放图形与品牌 SVG，并回退默认控件资源 |
| `src/artwork.rs` | 公开 CDN 封面的后台请求、解码缩图、有界缓存及窗口图集纹理释放；与账号请求客户端分离 |
| `src/artwork_disk.rs` | 封面原图的有界磁盘缓存（独立缓存目录，按最近使用修剪，只删除本模块命名的文件） |
| `src/domain.rs` | 在线身份类型、来源、元数据时长和进度百分比转换 |
| `src/playback.rs` | 应用级服务、播放队列、当前会话、自动走序及非窗口状态订阅 |
| `src/library.rs` | 曲目、本地文件导入、内置片段、搜索与时间显示，按来源规范化可选封面 URL |
| `src/library_state.rs` | 应用级导入清单与本机喜欢，参与会话存档 |
| `src/audio.rs` | 唯一音频命令线程、有界命令、载入/停止/暂停/seek/音量、状态快照 |
| `src/providers.rs` | Cookie 会话、搜索、网易协议、播放候选、音频地址边界与匿名临时缓冲 |
| `src/search_page.rs` | 搜索页状态与视图：各平台独立结果、热搜，结果只在本次运行内保留 |
| `src/providers/search.rs` | 网易/QQ 热搜词，游客请求 |
| `src/providers/discovery.rs` | 按能力注册的推荐发现适配器，网易日推/雷达/推荐歌单及公共榜单/新歌；账号与请求版本隔离 |
| `src/providers/qishui.rs` | 汽水音乐抖音车机扫码授权、票据签名、账号核验与本地会话文件 |
| `src/providers/account.rs` | 当前账号创建/收藏歌单、收藏专辑只读发现与会话绑定分页 |
| `src/providers/catalog.rs` | 网易/QQ 只读歌单和专辑详情、歌单链接 ID 解析与分页游标 |
| `src/lyrics/mod.rs` | 歌词入口：本曲来源 → 同录音自动匹配 → 手动候选；全部游客请求，支持代次取消 |
| `src/lyrics/parse.rs` | LRC/KRC/YRC/QRC 解析、首尾署名与占位句清理、翻译/音译单调对齐、当前句与时长核对 |
| `src/lyrics/matching.rs` | 同录音评分：版本标记、标题主体、艺人别名、时长分档与分级搜索词 |
| `src/lyrics/sources.rs` | 网易云、QQ、酷狗（签名请求与 KRC 解密）、汽水四个来源的游客搜索与取词 |
| `src/lyrics/qrc.rs` | QQ 云端 QRC 变体三重 DES 有界解密与解压，MIT 移植来源见本地许可 |
| `src/lyrics/text.rs` | QQ 文本解码与本地同名 LRC 读取 |
| `src/motion.rs` | 全部动效的唯一入口：时长、曲线、弹簧参数与动画写法；源码扫描测试禁止动画代码出现在其他文件 |
| `src/control.rs` | 统一按钮外壳 `Control`：状态层与前景同步淡变、按下加深、禁用/等待无反馈，基色由 variant 保持；保存构建期局部主题，方法名沿用组件库 `Button` |
| `src/shortcuts.rs` | 快捷键绑定、macOS 菜单栏、空格与点击后的焦点归还、Esc 逐层返回、定位当前播放 |
| `src/transport.rs` | 窗口外的播放入口（媒体键、菜单栏图标、无窗口时的菜单共用）；判定何时把状态推给系统 |
| `src/system_media.rs` | 仅 macOS：媒体键与控制中心“正在播放”、菜单栏图标；只做原生对象翻译，业务走 `transport` |
| `src/perf.rs` | 应用内性能浮层：应用级开关、每窗口帧耗时统计、本进程 CPU 与内存采样 |
| `assets/` | 原创合成试听音频、静态氛围 SVG、平台品牌 SVG 及分别记录的资源来源 |
| `scripts/run-demo.sh` | 本地开发构建与启动 |
| `licenses/` | 移植算法等第三方来源的许可文本 |

当前队列、播放协调与运行内曲库已移到应用级服务，`MusicDemo` 订阅投影；`storage.rs`/`persistence.rs` 已写 v1 会话存档（见核心状态契约），已补基础队列编辑及拖动重排，真实鼠标流程待验收。macOS 源码已支持关闭后由 Dock 重开，其他平台暂保留关闭最后窗口退出；所有新生命周期行为仍待实测。具体见 [核心状态契约](core-state.md)，不要把源码边界写成已验收保证。

## 主要数据流

- 列表播放：可见结果按当前位置提交给 `PlaybackCore` → `AudioHandle::load` → 音频线程 → 应用级状态回执 → 窗口投影。歌单后台逐页读取整单，播放全部或点击曲目时快照已读取列表；未读完整会标明，后续分页不自动改这份队列，自动下一首不依赖窗口任务。
- 曲目列表在数据、分类或排序变化时更新可见顺序和行文本，歌单分页仅追加新行的缓存。队列展开时准备行文本，收起期间的内容变更只清除旧缓存。虚拟列表绘制可见行时复用这些结果，悬停、封面和播放标记读取当前状态。
- 在线音频：按歌曲来源和当前会话解析有限候选 → 检查 CDN 与每次跳转 → 分块写匿名临时文件 → 完成后交给解码器。当前是整曲缓冲，尚非渐进式网络播放。
- 从封面或播放控件打开歌词时，歌词页从右侧内容区左缘起用 260 ms 向右展开，逐步盖住原页面和顶部工具栏，原页面同步淡出；同一张模糊背景由窗口层铺到听歌台下方，听歌台底色渐变为薄玻璃，过半后经 `ui::with_palette` 换用歌词页的深色语义色。收起时用 200 ms 向左退回原浏览位置。连续开关从当前宽度反向，开启减少动态时直接切换。背景是当前封面经后台缩图、高斯模糊后的放大图（`ArtworkSize::Backdrop`），减少透明度时改用曲目色实色底。自动跟随由 `motion::LyricFollow` 逐帧设置列表偏移：自然推进到下一句用错峰弹簧，跳转、拖动进度或远距离定位改为平滑滚动，手动滚动后停止驱动。左侧听歌台继续可用。歌词以游客身份读取，后台结果按播放会话与歌词代次丢弃过期回执，并复用播放进度。歌词读取失败时继续播放音频。
- 探索首页按平台与账号 epoch 缓存，依次读取推荐歌单、日推、雷达、榜单和新歌；游客跳过个人内容，仅读取公共榜单与新歌，公共请求不附带账号凭据。每个分区独立提交，刷新时已有区块留到下次进入再替换。离页及销毁窗口时取消剩余步骤，回执核对当前页面、平台、账号版本和请求批次。已开始的单次阻塞请求可能继续到返回。
- 封面：曲目/歌单/推荐返回可选 `cover_url` → 来源域名校验、统一 HTTPS 并剔除查询与片段 → 可见控件请求 `ArtworkCache` → 独立无 Cookie 客户端下载、后台校验与缩图 → GPUI 展示；缺失或失败回退音乐图标。网易 CDN 请求只添加固定缩图参数，不沿用业务凭据。
- 本地文件：只索引用户明确选择的文件/文件夹，后台递归扫描及读取可用时长，播放时读取原音频及同名 LRC；曲目引用随会话保存，没有目录配置、增量索引或旧存档导入。

## 修改时遵守的契约

在线身份使用来源对应的类型，QQ MID、数字 ID 与 `media_mid` 分开，不能互相替代。搜索可按身份去重，歌单和队列中的重复位置必须保留。曲目/音频时长为 `Option<Duration>`，位置、歌词时间与 seek 为 `Duration`；网易毫秒、QQ 秒在入口转换，未知时长为 `None`，浮点数仅在接口和 UI 边界使用。详见核心状态契约。

UI 主线程不做阻塞网络或大文件读取。搜索/歌单序号、播放 revision/session、账号 epoch、歌词序号各自处理过期结果；修改其中一条链路时，保留切歌、切账号和迟到回执的边界。取消并不代表阻塞 IO 已立即结束，真实限制见 [在线接入](online-sources.md)。

凭据仅在本进程内存中，不写日志、普通配置或测试夹具；Cookie 导入只代表格式接收，不代表登录/会员权限已验证。平台请求和媒体请求分别保持固定端点、来源域名和重定向约束。歌词或歌单链接里的任意 URL 不能直接变成网络访问授权。

代码沿用 Rust 命名及 rustfmt 排版；新增能力优先落在已有职责模块中。不要为单个功能预建插件体系、无界缓存、常驻服务或额外线程池。接口、界面和数据边界变化同步相关说明，具体对应表见 [文档索引](README.md)。

## 代码检查命令

以下在项目根执行，按风险选择，不因文档列出就默认运行：

```zsh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

本机 macOS 手动执行 Cargo 构建类命令时，如需使用已有 Command Line Tools，可仅对该命令指定：

```zsh
DEVELOPER_DIR=/Library/Developer/CommandLineTools cargo test --locked
```

需要检查具体模块时可用 `cargo test --locked lyrics`、`cargo test --locked providers::tests` 等名称过滤；这不等于已具备完整用例覆盖。歌单位置/重复项、未完成读取提示、手动切歌等已补回归；默认测试不联网。显式公开平台冒烟命令：`DEVELOPER_DIR=/Library/Developer/CommandLineTools cargo test --locked live_ -- --ignored --nocapture --test-threads=1`，会访问固定平台端点、缓冲至多一首可用音频，不连接扬声器、不读取账号凭据。指定单平台并覆盖公开歌单时可设置 `SIMPLE_MUSIC_TEST_PLAYLIST`。

逻辑检查不能替代真实音频、账号与窗口验收。后续仍需检查两平台实际授权、播放、歌单分页、歌词 seek、迟到回执和失败恢复；UI 检查完整鼠标反馈、中文输入与真实截图。源码变化后重跑对应自动检查，结果注明范围、环境、命令和未覆盖项。

本轮界面复刻与封面边界的专项结果见 [高保真复刻记录](checks/2026-10-30-ui-fidelity.md)。`ArtworkCache` 最多 4 个并发请求、256 项、单图 2MiB、解码后 BGRA 像素 32MiB；后台解码并按显示边长分档缩图（≤64pt 为 128px、≤160pt 为 320px，更大为 512px，同一 URL 各档分别缓存），响应头只需声明为 JPEG/PNG/WebP，实际格式按字节识别。下载的原图另存于磁盘缓存（macOS `~/Library/Caches/simple-music-gpui/artwork`，可用绝对路径 `SIMPLE_MUSIC_GPUI_CACHE_DIR` 覆盖，上限 256MiB，超限按修改时间删到 3/4），内存淘汰或重启后先读磁盘再联网，读到无法解码的文件会删除后重下，修剪时顺带清理超过 1 小时的写入临时文件；测试不读写该目录。缓存直接持有 `RenderImage`，淘汰与实体释放时用 `drop_image` 回收各窗口图集纹理。这些是模块预算，不是应用总 RSS 或已测性能。`cover_url` 为 v1 存档可选字段，缺失仍可读取，不执行旧项目数据迁移。

应用内性能浮层用 ⌘⌥⇧M（其他平台 Ctrl+Alt+Shift+M）开关，或直接运行二进制时以 `SIMPLE_MUSIC_PERF=1` 启动即打开，口径见 [performance.md](performance.md#应用内性能浮层)。资源测量按 [performance.md](performance.md) 单独记录；调试构建的资源数字不能当作发行性能结论。当前无 CI、正式发布流水线或已验收安装包，不能把上述手工命令描述为自动门禁。

## 基础队列与文件夹导入补充

队列编辑与随机走序在 `playback.rs`，模式、随机排列、静音恢复音量由 `storage.rs`/`persistence.rs` 保存；详见核心状态契约。曲库与队列各限制 20000 首以匹配存档读取边界。

`library.rs::import_folders` 只读用户明确选择的文件夹，后台递归，跳过内部符号链接，支持取消，最多枚举 100000 项、添加 10000 个音频引用。取消保留已扫描结果；合并按本地规范路径集合去重，不在主线程逐首遍历全库。原文件不移动、修改或删除。已在后台导入时读取可识别的时长，失败保留未知。本地列表新增定位原文件与移出记录，移出不删原文件或队列；可按添加顺序、歌名、歌手排序，排序仅作用于当前页面。目录配置、完整标签/封面、增量刷新、实时扫描进度仍未实现。检查记录见 [基础功能检查](checks/2026-10-29-basic-controls.md)。

`audio.rs` 在音源进入播放器前跟踪媒体时间，进度与歌词都以它为准。每次载入使用独立时钟，避免旧源回调影响新歌曲。时钟和暂停定位已覆盖无设备输出模拟，真实出声待验收。

网易推荐发现按 `DiscoveryAdapter` 声明可用入口，UI 通过 `Providers::discovery_surfaces/load_discovery` 访问；返回歌曲集合、平台歌单引用或歌单摘要集合，不混用创建/收藏语义。私人雷达和推荐歌单进入现有分页读取器，基本播放核心与存档格式未改变。新增平台仍需补真实身份、账号、播放与存档边界，详见 [平台推荐发现](provider-discovery.md)。
