# 借鉴 Sonora 的实施计划

2026-11-10。已确认将推荐页稳定刷新、在线渐进播放、分层玻璃材质和 Apple Music 可行性验证纳入后续工作。本文记录实施范围与验收门槛。源码参考固定为 [Sonora `ace5ea2`](https://github.com/sonorahq/sonora/tree/ace5ea21771adc2d1b93ab9fc409a44b270e97a3)。

建议先做网易探索页，同时记录网易和 QQ 当前的首播基线。渐进播放先验证一首歌的完整链路，再决定是否增加下一首预取。玻璃先在 macOS 的播放条试验。Apple Music 独立评估，接入排期由验证结果决定。

当前进度见 [Sonora 实施与验证记录](checks/2026-11-10-sonora-adoption.md)。探索页分区更新已实现，渐进解码与分层玻璃已做原型，Apple Music 已核对 SDK 与分发路径。各项真实验收范围见记录。

## 1. 推荐页分区更新

目前探索页依次读取账号歌单、推荐歌单、日推和雷达，最后一起提交到视图。借鉴 Sonora 在页面可见时保留已展示内容的做法，让先到的区块先显示，后续结果填入各自区块。为已有卡片保留顺序和滚动位置，同一账号下会替换可见内容的后台更新留到下次进入页面。先复用现有请求顺序与有界线程池，改动集中在结果提交和区块状态。[本项目探索页](../src/interface.rs) · [Sonora 首页](https://github.com/sonorahq/sonora/blob/ace5ea21771adc2d1b93ab9fc409a44b270e97a3/crates/state/src/home.rs#L233-L274)

验收时让雷达延迟或失败，先返回的推荐仍能浏览、播放和入队。加载过程中悬停或滚动，已显示卡片保持原位。切换来源、退出登录或更换账号时清除旧内容，逐个回执核对来源、账号版本与加载批次。浏览和刷新期间播放队列保持独立。[现有发现契约](provider-discovery.md)

## 2. 在线音频渐进播放

目前在线音频整曲写入匿名临时文件，完整性校验通过后才开始解码。参考 Sonora 的文件缓冲，先用网易与 QQ 的普通可授权音频验证边下载边解码。保留现有候选解析、CDN 校验、会话绑定和容量限制，网络等待留在后台，实时音频回调只消费就绪数据。对需要文件尾部或无法渐进解码的格式，沿用整曲缓冲。[当前缓冲](../src/providers.rs) · [Sonora 流式缓冲](https://github.com/sonorahq/sonora/blob/ace5ea21771adc2d1b93ab9fc409a44b270e97a3/crates/music/src/stream.rs#L1-L36)

验收使用相同曲目、音质、设备和限速条件对比两条路径，记录点击到实际出声的 P50、P95、样本数和播放欠载次数。覆盖已缓冲与未缓冲位置的 seek、慢网断流、快速切歌、退出登录及临时文件回收。单曲方案稳定且首播有实测收益后，再评估最多预取一个实际下一候选，队列、模式或账号变化时取消。[迁移清单 13–14](feature-migration-checklist.md) · [性能测量口径](performance.md)

## 3. 分层玻璃材质

先在现有 GPUI Kit 上比较播放条的半透明底、高光与实色版本，再验证能否用受支持的方式模糊窗口内经过播放条下方的内容。播放条、菜单与小控件各自按文字密度和背景复杂度选择底色与模糊强度。Sonora 的窗口内模糊使用其 GPUI 分支，若原型需要更换依赖，再单独评估维护成本和平台覆盖。[现有设计规范](../DESIGN.md) · [Sonora 玻璃实现](https://github.com/sonorahq/sonora/blob/ace5ea21771adc2d1b93ab9fc409a44b270e97a3/crates/ui/src/glass.rs) · [Sonora 依赖](https://github.com/sonorahq/sonora/blob/ace5ea21771adc2d1b93ab9fc409a44b270e97a3/Cargo.toml#L48-L53)

验收覆盖浅色、深色、亮暗封面、滚动及系统减少透明度，按设计规范检查文字和关键控件对比度。对照当前样式采集帧间隔、CPU 和 GPU 占用，检查静止与窗口隐藏时的重绘。模糊能力缺失或超过现有性能预算时，采用设计规范中的半透明或实色路径。

## 4. Apple Music 独立验证

Sonora 提供了受保护曲目的播放原型，使用登录窗口、网页端接口和本机 Widevine。将这条路径作为 A01–A04 的对照，先在 macOS 验证授权能否恢复、失效后能否重新登录，再用有权限的订阅账号验证整曲播放、暂停、seek、切歌和系统控制。凭据保存在受保护的凭据存储中。[Sonora Apple Music 模块](https://github.com/sonorahq/sonora/blob/ace5ea21771adc2d1b93ab9fc409a44b270e97a3/crates/music/src/apple/mod.rs#L1-L12)

按 macOS 和 Windows 分别记录组件来源、安装和分发条件、额外进程及资源开销。授权、完整播放和分发路径均明确后，再确定平台范围与产品接入。Apple 受保护播放保持独立于网易/QQ 跨源兜底、离线和下载。[Apple Music 评估清单](feature-migration-checklist.md)
