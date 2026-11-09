# 迁移清单与行为边界

状态：原仓库事实梳理与迁移建议，2026-10-29。原项目 `dev/2.6.1` / `bdeabf5`，包版本 `2.6.0`。路径均相对相邻的 `../Mineradio-Next` 仓库，不表示这些文件已经复制到新项目。

逐项功能与开发顺序见 [功能迁移执行清单](feature-migration-checklist.md)。本文继续负责旧实现事实、数据格式和不可破坏的迁移边界。

## 从行为迁移

保留用户任务、领域规则、错误语义和可测试样例；不搬运 Electron 进程结构、React 页面、Zustand store 和 WebAudio 图。原测试可作为输入/输出与故障场景依据，Rust 中按新接口验证，不能机械翻译实现细节。

| 领域 | 原仓库事实入口 | 新项目应继承的内容 |
|---|---|---|
| 领域/平台能力 | `src/types/domain.ts`、`src/providers/types.ts`、`src/providers/*-provider.ts` | 来源、字符串化身份、能力差异、实体来源路由；本地不是在线 Provider |
| 播放/队列 | `src/stores/player.ts`、`src/stores/playlist.ts`、`src/lib/playback-resolver.ts`、`docs/playback-system.md` | 解析顺序、候选失败、实际播放来源、队列与随机语义、过期请求防护 |
| 独立后台 | `src/playback-host.ts`、`src/lib/playback-host-runtime.ts`、`electron/modules/playback-host.ts`、`docs/playback-host.md` | UI 生命周期不影响播放、后台唯一运行时、状态恢复；不迁移独立 Chromium 播放进程 |
| 网易云 | `server/lib/netease-client.ts`、`server/routes/netease.ts` | 必要接口、字段映射、权限与 Cookie 状态；Node SDK 需要替换/重新适配 |
| QQ | `server/lib/qq-client.ts`、`server/lib/qq-web-request.ts`、`server/routes/qq-music.ts` | MID/数字 ID、签名与登录字段、音质和歌词降级、合法重复曲目与分页边界 |
| Apple Music | `src/providers/apple-music-provider.ts`、`electron/modules/apple-music-web-session.ts`、`server/lib/apple-music.ts` | 独立授权与受保护播放、订阅限制；不能直接复用 Electron/浏览器签名与会话 |
| 本地库 | `server/lib/local-library.ts`、`server/routes/local-music.ts` | 用户文件夹授权、索引 ID、标签/封面/LRC、错误扫描不清库、串行提交 |
| 自动缓存/离线/下载 | `server/lib/audio-cache.ts`、`src/stores/offline-cache.ts`、`server/lib/song-downloads.ts` | 完整文件判定、Range、容量与保留、导出与副本分离、清理不越界 |
| 歌词 | `src/lib/lyrics*`、`src/stores/lyrics.ts`、`server/routes/*lyrics*` | 本地优先、普通时间轴、偏移/翻译、来源选择、失效请求隔离；复杂演出不迁移 |
| 歌单与账号写入 | `src/stores/app-playlists.ts`、`server/routes/*playlist-management.ts` | 应用歌单不自动写回；平台修改必须核实本人权限和当前账号，部分成功不能报全成功 |
| 历史/有效收听 | `src/lib/listening-clock.ts`、`src/stores/recent.ts`、`server/lib/qq-playback-report.ts`、`server/routes/netease.ts`、`server/routes/qq-music.ts` | 本机历史与平台统计分开；按实际来源/账号/有效时间记录，不承诺平台累计值立即更新 |
| 安全/系统 | `server/lib/security.ts`、`src/types/ipc.ts`、`electron/modules/*` | 上游/文件访问边界、系统控制行为与退出语义；不直接搬 IPC/preload |

上述带 `*` 的入口是检索模式，不是精确文件名；开始对应模块时用 `rg --files` 定位。原项目的日期方案与旧发行说明不替代现行源码。

## 不能在重写中丢掉的规则

1. 原 `Track.duration` 是毫秒，player 的进度/时长及逐行歌词时间是秒；导入要显式转换。未知时长保持未知，不硬填 0 冒充真实值。
2. ID 按来源区分，QQ MID/数字 ID 分开；跨来源同 ID 不合并，队列中重复歌曲保留各自位置。
3. 浏览筛选不改变播放优先级；聚合搜索一个来源失败不清空其他结果。实体读取、喜欢与写操作按实体来源执行。
4. 网易/QQ 可先用已保存的离线音频，再解析有限的同源/跨源候选；实际音频成功载入后才确认播放来源。不同版本的歌曲保守匹配，不无条件替换。
5. Apple 不参与网易/QQ 音频兜底、普通下载和离线缓存；本地按索引 ID 读取，不送回在线代理。歌词补位与音频替换是两项独立能力。
6. 快速切歌、重新搜索、切账号、禁用来源后旧响应不得覆盖新状态；旧账号写入不能因延迟而改到新账号。
7. 歌词请求失败不阻断音频；前后 seek、偏移、同时间歌词和无歌词都有确定行为。
8. 中段 Range/截断下载不能成为完整缓存；磁盘写满、取消和网络中断必须释放资源。只清理本应用管理的文件。
9. 移除本地文件夹不删除原音乐；取消离线保留不删除下载导出文件；自动清缓存不删除主动保留的离线内容。
10. 重启恢复暂停状态；未完成下载等待用户继续，不能启动即重复下载或批量写平台数据。平台收听上报完成也不等于等级或累计时长已更新。
11. 分别记录 `online` / `offline` / `local` / `musickit` 传输方式。本机最近播放与平台统计独立：网易/QQ 仅累计真实在线播放；离线/本地/MusicKit 不进入网易/QQ 上报，不能只凭离线曲目的实际来源误报在线收听。

## 数据迁移建议

新项目使用独立应用标识和数据目录，与 Electron 版并行。旧数据只读，不共享数据库或缓存写锁，不自动接管旧更新通道。没有独立且验证过的数据导出契约前，不直接读取并改写 Chromium 的 localStorage 数据库。

| 数据 | 建议处理 |
|---|---|
| 应用歌单、顺序、最近播放 | 优先迁移；设计带 schema 的导出/导入包，保留来源、稳定 ID、曲目元数据及未知字段处理记录 |
| 播放队列、当前项和位置 | 可导入为暂停态，过滤过期 URL；坏条目列入报告，不让一个坏条目中止整包有效内容 |
| 本地库 | 迁移文件夹引用，取得所需文件权限后重新索引；旧本地曲目引用按可验证路径/身份建立映射，无法定位的条目标缺失，不静默丢弃 |
| 通用设置 | 只迁移仍有等价行为的项，如音量/主题/音质/来源偏好；丢弃 3D、壁纸与动画参数并写明 |
| 账号凭据 | 首版默认重新登录，不批量搬 Cookie/token；凭据不进入普通导入包和日志 |
| 离线清单与音频 | 作为单独迁移能力：校验来源、文件完整性与身份，复制到新管理目录再登记；空间不足则保持旧副本不变 |
| 已导出的下载文件 | 不移动、不重命名、不删除；用户可作为普通本地音乐导入 |
| 未完成任务 | 不自动恢复旧调度器；可展示待重新添加清单，避免未知状态重放 |

现有数据分散于多个存储分区和 userData 文件；不是复制一个 `settings.json` 就能完整迁移。播放存档目前为 `simplemusic-playback` schema 2，应用歌单为 `simplemusic-app-playlists` version 1，最近播放为 `simplemusic-recent-plays`；独立播放宿主迁移未移动应用歌单，核对入口为 `src/lib/playback-host-storage.ts`。本地索引 `local-library.json` 的曲目 ID 来自原路径 SHA1，重建索引时需映射旧身份。离线索引与 `song-downloads.json`、平台 Cookie 文件及 Electron 网页会话也分别存储。

导出工具如果需要修改旧仓库，作为后续独立范围处理，本轮没有改动旧项目。开始实现时重新核对 schema 和键名，不能把本次快照当成长期不变的格式。

导入流程：校验格式与版本 → 展示数量、冲突和缺失项预览 → 用户选择 → 新目录备份/事务导入 → 数量与抽样播放复核 → 报告成功、跳过及失败。重复导入不得重复堆积同一数据集；歌单内合法的重复位置不能因此被全局去重。

迁移失败回滚新数据，不回写旧目录；旧版仍可独立运行。到原生常规播放验证完成前，不宣布替代旧版，也不要求用户卸载旧版。

## 验证样例

- 离线/本地/网易/QQ 混合队列；同曲重复；跨来源相同 ID；空/超长歌单；QQ 缺部分元数据与分页结束。
- 连续快速切歌、seek 与切账号；解析晚到、歌词晚到、平台禁用；网络超时、媒体失败、登录失效。
- 缓存完整与部分 Range、损坏音频、写满磁盘、取消下载、路径含中文、文件消失与文件夹暂时无权限。
- 数据包未知版本、部分条目损坏、重复导入、迁移中断、旧本地身份映射失败；失败后旧版数据保持原样。
- 实际播放实体与请求实体不同时，喜欢、历史、歌词与平台有效收听的归属各自符合产品规则。
- 同一网易/QQ 曲目分别以在线流和离线副本播放：两者可记录本机历史，只有在线传输在原账号上下文累计并上报；切换传输方式后不能延续错误统计。

播放命令/事件、Provider 契约、文件存储操作和导入事务是主要自动验证接口；真实授权、音频设备、DRM 和后台系统行为必须实测。
