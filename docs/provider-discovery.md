# 平台推荐发现与适配边界

记录日期：2026-10-30。维护者已在本次会话确认基本听歌可以闭环；该确认不自动覆盖所有平台、异常路径和性能。当前目标转为网易云的推荐内容，并为未来 QQ、酷狗、汽水等平台留下编译期适配边界。

## 当前实现

`src/providers/discovery.rs` 声明 `DiscoveryAdapter`、`DiscoverySurface` 与 `DiscoveryContent`；`Providers` 通过平台注册表提供发现入口和加载方法。界面读取适配器的入口描述，没有按“网易雷达/QQ雷达”写死按钮分支。当前仅注册网易适配器，QQ 的发现能力返回空列表；未注册酷狗/汽水，也没有伪造它们的账号或歌曲实体。

| 网易入口 | 返回类型 | 处理方式 |
|---|---|---|
| 每日推荐 | 歌曲集合 `Tracks` | 展示曲目，复用播放全部、加入队列和单曲操作；没有虚构歌单 ID |
| 私人雷达 | 平台歌单引用 `Playlist` | 引用网易动态歌单 3136952023，再用现有详情和整单分页读取器打开 |
| 推荐歌单 | 歌单摘要集合 `Playlists` | 展示名称、创建者和数量，点击按该实体来源打开真实歌单 |
| 网易云榜单 | 歌单摘要集合 `Playlists` | 游客读取榜单目录，首页大封面预览，点击复用歌单详情与整单分页 |
| 新歌速递 | 歌曲集合 `Tracks` | 游客读取全部地区新歌，首页预览前 6 首；点击播放该位置并以本次新歌快照续播，查看全部复用已显示列表 |

推荐歌单摘要独立于“我的歌单”的创建/收藏类型，不通过 `subscribed=false` 冒充用户创建。曲目逐项映射，保留上游重复位置。当前日推上限 1000 首、推荐歌单上限 100 项，超限明确报错；未知格式、缺字段、拒绝响应不是合法空列表。

每日推荐、私人雷达和推荐歌单要求登录；新增榜单与新歌速递不要求登录，公共内容请求始终使用空凭据。请求发起前捕获平台与账号 epoch，适配器先核验同一凭据的账号资料，再请求个人内容；请求之间及返回后核对账号版本，界面还核对平台、请求序号。网络失败不自动清除登录，不读取或记录原始凭据。没有跨账号缓存，也不保存雷达的固定 ID 所对应的个人曲目副本。

浏览推荐不会替换正在播放的队列；只有用户明确播放才使用现有播放流程。每日推荐/推荐列表可再次点击入口重新获取；旧平台或旧账号的回执不能覆盖新页面。

## 探索首页的分区更新

推荐歌单、日推、私人雷达、榜单和新歌按顺序读取，各自完成后提交。游客只读取榜单与新歌，不发个人内容请求；游客可刷新，也可从分区的「查看全部」进入或重试。未登录时首页隐藏个人内容占位，保留登录入口。雷达晚到或失败时，前面已显示的内容仍可打开。首页预留两行推荐歌单及公共内容的预览高度，避免请求完成时推移下方卡片。榜单按可用宽度展示 2～6 张封面，新歌按宽度采用一列或两列紧凑曲目行，复用既有悬停/按压反馈及减少动态降级，不增加常驻动画。推荐歌单在提交前排除已单列的私人雷达。

点击「刷新」时保留已有卡片和滚动位置。同一账号下，新的替换内容在离开并重新进入首页时应用，缺失分区可先补上。切换平台或账号时清空首页快照，逐个回执核对页面、平台、账号版本和批次。详情和播放操作沿用现有入口。[检查记录](checks/2026-11-10-sonora-adoption.md)

## 2026-11-11 内容扩展检查

- 源码新增榜单 `/api/toplist`（`list` 数组，上限 200 项）与新歌 `/api/v1/discovery/new/songs`（`areaId=0,total=true`，`data` 数组，上限 1000 首）；沿用类型化身份、封面白名单、重复歌曲位置与不可解析项计数。公共请求前后也核对 epoch，离页/切平台/切账号/刷新批次仍拒绝旧回执。
- 依据为上游一手模块 [toplist.js](https://raw.githubusercontent.com/NeteaseCloudMusicApiEnhanced/api-enhanced/main/module/toplist.js)、[top_song.js](https://raw.githubusercontent.com/NeteaseCloudMusicApiEnhanced/api-enhanced/main/module/top_song.js)，上游 MIT 许可沿用既有来源记录；社区协议不构成网易稳定 API 承诺。
- 通过独立 Python/OpenSSL 探针，按 `providers.rs` 同样的游客 EAPI 路径、参数、加密与请求头联网读取：榜单 `code=200` / 65 项，新歌 `code=200` / 100 首。未读取本机账号，未请求音频。此探针不等同于 Rust 应用已运行通过。
- `cargo fmt --check`、`git diff --check` 通过；完成独立源码复核，已修复卡片 tooltip/hover 监听冲突及多窗口测试误把应用级队列当成新窗口空队列的问题。
- 新增解析、条目上限、游客与登录态均不附带凭据、账号切换迟到结果及公共首页回归用例；首页用例覆盖两种窗口尺寸、列表复用、重复位置及浏览不改队列，并新增显式 ignored EAPI 联网用例。遵守默认不编译约束，本轮未运行 `cargo test`、Clippy 或应用，测试源码尚未执行；真实窗口、鼠标、声音及账号验收仍待进行。

## 后续新增平台

1. 先补该平台的实际身份类型、账号会话和播放/存档边界，再注册其发现适配器。现有 `OnlineSource` 与会话数组仍只覆盖网易/QQ，本次没有声称整个播放器已可直接插入酷狗/汽水。
2. 适配器自行声明入口 ID、标题与登录条件；平台可以有自己的入口名，不必实现“私人雷达”。未实现的能力不向界面暴露空壳。
3. 将平台返回映射为歌曲集合、歌单引用或歌单集合，实体必须保留真实来源。后续若有电台流或游标分页，再扩展对应内容/游标契约；当前不伪装为已实现。
4. 不将网易端点、Cookie 格式、雷达固定 ID 或更新频率放进通用界面/播放核心。没有动态插件加载、常驻服务或额外运行时。

## 接口依据与限制

核对了旧项目的只读行为与当前社区维护的一手模块实现；新 Rust 业务代码按接口语义编写，没有改写相邻旧项目。以下是社区实现，不能视为网易公开稳定的 API 合同：

- [每日推荐模块](https://raw.githubusercontent.com/NeteaseCloudMusicApiEnhanced/api-enhanced/main/module/recommend_songs.js)：`/api/v3/discovery/recommend/songs`。
- [账号推荐歌单模块](https://raw.githubusercontent.com/NeteaseCloudMusicApiEnhanced/api-enhanced/main/module/recommend_resource.js)：`/api/v1/discovery/recommend/resource`。
- [歌单详情模块](https://raw.githubusercontent.com/NeteaseCloudMusicApiEnhanced/api-enhanced/main/module/playlist_detail.js)：`/api/v6/playlist/detail`，复用项目现有读取器。
- [社区动态歌单清单](https://github.com/moeshin/netease-music-dynamic-playlist)：记录私人雷达 ID；没有找到网易官方对固定 ID 按账号个性化的稳定保证。因此个人化内容是否与官方客户端一致，必须由真实账号验收，不承诺每天固定 35 首。
- [上游 MIT 许可证](https://raw.githubusercontent.com/NeteaseCloudMusicApiEnhanced/api-enhanced/main/LICENSE)；项目既有 EAPI 算法来源和本地许可不变，见 `licenses/NeteaseCloudMusicApi-MIT.txt`。

上游日推/resource 模块使用 WEAPI；本项目复用现有 EAPI 传输。游客协议探测确认日推 EAPI 返回 30 首可映射曲目、resource 返回需要登录的状态；不能据此断言已验证真实账号的个人化日推/推荐歌单。

## 本轮检查

- `cargo fmt --check`：通过。
- `DEVELOPER_DIR=/Library/Developer/CommandLineTools cargo test --locked`：91 通过、4 项显式联网测试默认忽略、0 失败。新增推荐映射、合法空/损坏结构、重复位置、登录失效不获取游客推荐、不支持平台、未知入口、账号版本前后隔离，以及界面游客引导/平台切换/迟到结果/不改队列回归。
- `DEVELOPER_DIR=/Library/Developer/CommandLineTools cargo clippy --locked --all-targets -- -D warnings`：通过；既有 `block 0.1.6` 未来 Rust 兼容提示仍在。
- 显式 `cargo test --locked live_netease_discovery_guest -- --ignored --nocapture`：通过，仅固定公开端点、无真实凭据。最初用例假定游客必须被服务拒绝，实际日推返回 200/30 首；已据此纠正探测断言，并在适配器增加账号资料核验，不能把该游客结果标成个人推荐。
- 接口研究由独立协作者完成；模块由另一协作者实现，界面与后续账号防退化由主代理完成。实现协作者一度因额度不可用，由主代理接管后续自查与边界回归；最终由另一独立协作者复核通过，未发现实质问题。复核提出的“内容请求期间切账号”用例已补并通过；成功打开雷达/推荐歌单的真实界面仍待账号验收。
- 已生成更新的 macOS 开发应用；未替用户结束正在运行的实例。

尚未用真实账号验收新增私人雷达/日推/推荐歌单，未对新增入口做原生截图与完整鼠标验证；不将维护者此前确认的基本播放闭环延伸为这些新功能已验收。

## 2026-11-11 资料库归属调整

“为你推荐”不再展示或请求账号歌单。资料库的“我的歌单”显示创建的歌单，“我的收藏”内以“歌单 / 专辑”切换收藏内容；最近播放、本地音乐保持原入口。歌单沿用整单分页，收藏专辑独立按平台与账号 epoch 缓存，按需读取，刷新失败保留已有卡片。专辑详情调用各平台专辑接口，不以歌单 ID 读取；打开详情只浏览，播放全部与加入队列沿用明确操作。

网易/QQ 收藏专辑协议参考相邻 Simple Music 的只读实现；请求核对账号 epoch，专辑列表与曲目设置读取上限。源码新增分类切换、推荐刷新与账号隔离回归用例，默认不编译，尚未执行测试或真实账号、窗口验收；本轮静态检查结果以交付说明为准。
