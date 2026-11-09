# 2026-11-01 导航与搜索信息架构调整

维护者指出顶栏“探索 / 搜索 / 歌单 / 收藏”混在同一层：歌单和收藏都属于“我的”，探索是推荐，搜索是目的明确的操作。要求以 Apple HIG 的原则（不是照搬 Apple Music）重新组织。

## 依据（Apple HIG，2026-11-01 读取）

- [Sidebars](https://developer.apple.com/design/human-interface-guidelines/sidebars)：侧栏占用大量横纵空间，空间有限时更紧凑的控件可能更好；层级一般不超过两级。
- [Search fields](https://developer.apple.com/design/human-interface-guidelines/search-fields)：macOS 常见做法是把搜索框放在工具栏尾部；可在搜索开始前展示最近搜索、输入时给出建议；结果优先最相关的内容。

当前窗口左侧已是常驻听歌台（272–300pt），最小窗口 960pt。再加导航侧栏会让内容区不足 500pt，因此一级导航保留在工具栏，只做分层。

## 改了什么

| 区域 | 之前 | 现在 | 源码 |
|---|---|---|---|
| 一级导航 | 六项并列：探索、搜索、歌单、收藏、最近、本地 | 两段：为你推荐、资料库；“资料库”回到上次停留的分类（默认我的歌单） | `src/interface.rs`、`src/main.rs` |
| 资料库 | 各分类各自一页标题 | 统一标题“资料库”，页头二级分段：我的歌单、收藏歌单、最近播放、本地音乐 | `src/interface.rs` |
| 搜索入口 | 一级分段 + 页内搜索框 | 工具栏尾部搜索框，⌘F 聚焦；获得焦点即进入搜索页，Esc 清空，页内不再重复输入框 | `src/interface.rs`、`src/search_page.rs`、`src/main.rs` |
| 搜索空状态 | 只有平台热搜 | 最近搜索（点击重搜、悬停 × 单条移除、“清除”全部）+ 热门搜索 | `src/search_page.rs` |
| 存档 | — | v1 存档新增可选 `searches`（去重、最多 20 条）；缺失或损坏只清空搜索历史 | `src/storage.rs`、`src/library_state.rs`、`src/persistence.rs`、`src/playback.rs` |

独立复核未发现高、中严重度问题；其指出的“经后退或导入进入分类时不记住停留分类”已改为在 `select_filter` 统一同步并补回归。主视图新增根焦点：没有输入框聚焦时 ⌘F 仍可派发；离开搜索页的那一帧把焦点交还主视图，以便再次点击搜索框能重新进入搜索页。播放、队列、账号与请求隔离逻辑未改。

## 检查

- `cargo fmt --check`：通过。
- `DEVELOPER_DIR=/Library/Developer/CommandLineTools cargo test --locked`：138 通过、5 项联网测试默认忽略、0 失败。新增最近搜索存档往返/旧存档/损坏、去重与上限回归；更新导航、资料库分段、搜索页（点击搜索框进入、离开后再次进入、⌘F、最近搜索重搜与清除）界面回归。
- `DEVELOPER_DIR=/Library/Developer/CommandLineTools cargo clippy --locked --all-targets -- -D warnings`：通过。

## 未验收

- 没有真实窗口截图或录屏：本轮未获得窗口访问授权。工具栏在 960pt 下的实际排布、搜索框聚焦样式、最近搜索词条悬停效果仅有源码与自动测试。
- 输入时联想建议未实现（平台联想接口未接入）；搜索仍按 Enter 提交，未做边输入边搜索。
- 搜索结果仍只有歌曲，没有按歌手/歌单分类。
