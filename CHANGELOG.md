# 更新记录

格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [SemVer](https://semver.org/)。规则见 [协作指南](CONTRIBUTING.md#版本与发版)。尚未发布过任何版本。

## Unreleased

### 新增

- macOS 媒体键与控制中心“正在播放”（尚未真机验收）。
- macOS 菜单栏图标：当前曲目、播放/暂停、切歌、显示窗口、退出。
- 没有窗口时，应用菜单仍可播放/暂停和切歌。
- 统一的动效入口与按钮状态，重做主播放键。

### 移除

- 播放倍速。旧存档里的 `speed` 字段会被忽略。
