# 2026-11-18 搜索歌单、专辑与歌手（含分页与歌手专辑）

## 范围

- `src/providers/search.rs`：新增 `SearchKind`（歌曲/歌单/专辑/歌手）与 `SearchCard`；`Providers::search_cards` 用游客请求取第一页 30 条（网易 `cloudsearch/pc` type 1000/10/100，QQ `DoSearchForQQMusicDesktop` search_type 3/2/1），按来源校验 ID（网易数字 ID、QQ 歌单数字 dissid、专辑/歌手 MID 只含字母数字），封面走 `normalize_cover_url` 白名单；同一 ID 去重，同名不同 ID 保留。
- `Providers::open_artist`：歌手详情只读热门歌曲（网易 `/api/artist/{id}` 的 `hotSongs`，QQ `musichall.song_list_server.GetSingerSongList` 前 50 首），以 `PlaylistPage` 形状返回，复用详情视图、播放全部与加入队列；QQ 歌手名取与 MID 相符的署名。
- `src/providers.rs`：QQ 搜索的 2001 重试抽成 `qq_search`，单曲与卡片搜索共用。`src/library.rs`：QQ 封面白名单加入平台自有的 `music-file.y.qq.com`（QQ 歌单搜索约 13% 的封面在此域名）。
- `src/search_page.rs`：结果状态泛化为 `Results<T>`，按平台 × 分类分别保留，各有请求序号与账号 epoch；页头下方加“歌曲/歌单/专辑/歌手”分段（只在有关键词时出现）；非歌曲分类用现有封面卡网格、卡片骨架、失败重试与空状态，“播放全部/加入队列”只在歌曲分类出现。
- 点卡片：歌单走既有歌单读取（逐页读取整单），专辑走既有 `open_album`，歌手走 `open_artist`；都先压入返回历史，返回后回到搜索页且分类、结果保留。`interface.rs` 把专辑打开流程泛化为 `open_remote_collection`，专辑与歌手共用。

## 检查（macOS，`DEVELOPER_DIR=/Library/Developer/CommandLineTools`）

| 命令 | 结果 |
|---|---|
| `cargo fmt --check` | 通过 |
| `cargo test --locked` | 226 通过，14 忽略（联网用例） |
| `cargo clippy --locked --all-targets -- -D warnings` | 通过 |
| `cargo test --locked live_search_cards -- --ignored` | 通过：两平台歌单、专辑、歌手均有结果；网易专辑 13 首、歌手热门 50 首；QQ 专辑 13 首、歌手热门 50 首 |

新增用例：两平台卡片映射（非法 ID、空标题、外站封面、重复 ID）、歌手页标题与未识别歌曲计数、按平台 × 分类保留结果与迟到回执丢弃、界面上切到专辑分类显示卡片骨架、点卡片进入详情并返回搜索页。

## 同日第二轮：分页与歌手专辑

- 卡片搜索分页：`search_cards` 增加页码（每页 30 条，最多 10 页）。网易按 `offset` 与结果总数判断下一页，QQ 按 `meta.nextpage`；不足一页不声明下一页。网格底部“加载更多”，按 ID 去重追加；翻页失败只在页脚提示并可重试同一页，已显示结果保留；重新搜索后旧页回执丢弃；到上限时说明。
- 歌手专辑：`artist_albums`（网易 `/api/artist/albums/{id}` 的 `hotAlbums` 与 `more`，QQ `music.musichallAlbum.AlbumListServer.GetAlbumList` 的 `albumList` 与 `total`），每页 30 张、最多 1000 张；卡片副标题为发行年份（QQ 另带专辑类型），QQ 的 `totalNum` 常为 0，不当曲目数。
- 歌手详情页头下方加“热门歌曲 / 专辑”分段；第一次切到专辑才读取，专辑网格同样支持加载更多与重试；回执绑定歌手、来源与账号 epoch。
- 返回历史改为记录当时打开的平台详情（`Detail`：歌单、专辑、歌手及歌手当时所在分区）。后退/前进时先恢复页面与分类，再重新打开该详情（重新联网读取），所以“歌手 → 专辑 → 后退”回到歌手的专辑分区，前进回到专辑。资料库、推荐页里打开的歌单与推荐内容仍按原方式返回。

| 命令 | 结果 |
|---|---|
| `cargo fmt --check` | 通过 |
| `cargo test --locked` | 229 通过，14 忽略 |
| `cargo clippy --locked --all-targets -- -D warnings` | 通过 |
| `cargo test --locked live_search_cards -- --ignored` | 通过：两平台歌单/专辑第二页与第一页不同；QQ 歌手只返回 11 位、正确不声明下一页；网易歌手专辑 30 + 19 张、QQ 30 + 13 张，末页 `more=false` |

独立复核（只读）提出 5 条，逐条核实均成立，已修复：
- 重开同一歌手详情后，旧实例的专辑回执会因序号重新从 0 计而被新实例接收（跳页或整表替换）→ `ArtistAlbums` 加每次打开唯一的 `token`，回执按它过滤。
- 歌手详情打开期间账号变化，专辑分区卡在“没有专辑”且重试无效 → 读取前发现 epoch 变化即从第一页按新账号重读；回执遇到账号变化显示“账号会话已变化，请重试”。
- 歌单架或推荐读取未返回时从搜索打开歌单（或后退到歌单历史），`load_playlist` 被 `user_playlists_loading`/`discovery_loading` 挡住而得到空详情 → `select_filter` 一并复位这两个标志（它们的回执本就先复位再核对序号）。
- 歌手专辑读完 300 张以上时误显示搜索的“最多 300 条”说明 → 页脚上限改为参数，歌手专辑不显示该说明。
- 网易专辑年份按 UTC 换算，北京时间元旦发行的显示为前一年 → 按北京时间换算并加用例。

修复后 `cargo fmt --check`、`cargo test --locked`（229 通过）、`cargo clippy --locked --all-targets -- -D warnings` 均通过。

新增用例：翻页去重追加、翻页中重复发起被拒、翻页失败保留结果并重试同一页、重新搜索后丢弃旧页；歌手专辑解析与年份换算；界面上切到专辑分区才读取、加载更多、进入专辑后后退回到专辑分区、前进回到专辑。

## 未验收

- 真实窗口外观：应用窗口位于其他全屏桌面，只取到旧帧；分段、卡片网格、页脚与歌手分区的观感、深浅外观与最小窗口未核对。
- 单曲搜索仍只有前 30 首，没有分页（执行清单 43、44）。
- 后退重开详情会重新联网读取，不恢复滚动位置；从资料库歌单架、推荐页打开的内容尚未接入详情历史（执行清单 54）。
- 歌手资料（简介、头像大图）未做。
- 登录账号下的搜索结果、私密歌单与会员专辑的可播状态。
