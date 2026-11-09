//! 按 DESIGN.md 的 Apple 设计语言组织的窗口壳：玻璃导航侧栏、工具栏、稳定内容区、悬浮玻璃播放条
//! 与专注阅读的歌词页。侧栏在 macOS 叠在系统窗口模糊上；播放条与浮层为 Liquid Glass 风格近似
//! （GPUI 不能模糊窗口内的内容），实色降级时换成不透明表面。动效只用于悬停、选择与面板进出，
//! 静止后不请求帧；业务操作仍交给既有协调方法，动画值不参与播放、账号或持久化判断。
use crate::artwork::ArtworkSize;
use crate::*;

const TOOLBAR_HEIGHT: f32 = 52.0;
/// 歌单磁贴高度：封面在左、文字在右，长标题不撑高网格。
pub(crate) const TILE_HEIGHT: f32 = 72.0;
const TILE_MIN: f32 = 236.0;
const TILE_GAP: f32 = 12.0;
pub(crate) const CONTENT_MAX: f32 = 1240.0;

/// 我的库歌单架：一次读完当前平台账号的全部歌单（至多 2000 项），歌单/收藏两页按 `subscribed` 分开展示。
pub(crate) struct LibraryShelf {
    source: OnlineSource,
    epoch: u64,
    loading: bool,
    playlists: Vec<providers::UserPlaylist>,
    error: Option<String>,
    limited: bool,
}

#[cfg(test)]
impl LibraryShelf {
    pub(crate) fn loaded(
        source: OnlineSource,
        epoch: u64,
        playlists: Vec<providers::UserPlaylist>,
    ) -> Self {
        Self {
            source,
            epoch,
            loading: false,
            playlists,
            error: None,
            limited: false,
        }
    }

    pub(crate) fn loading(&self) -> bool {
        self.loading
    }
}

/// 卡片按钮去掉组件自带的瞬时底色，悬停与按压由卡片自己的蒙层表达。
fn bare_card(id: impl Into<ElementId>, cx: &App) -> Button {
    Button::new(id)
        .custom(ButtonCustomVariant::new(cx))
        .group("card")
        .p_0()
}

/// 按宽度计算一行磁贴的列数与宽度。
fn tile_columns(inner: f32) -> (usize, f32) {
    let columns = ((inner + TILE_GAP) / (TILE_MIN + TILE_GAP))
        .floor()
        .clamp(1.0, 5.0) as usize;
    let width = (inner - TILE_GAP * (columns - 1) as f32) / columns as f32;
    (columns, width)
}

fn deck_width(width: f32) -> f32 {
    if width < 1200.0 { 272.0 } else { 300.0 }
}

fn content_gutter(width: f32) -> f32 {
    (width * 0.03).clamp(20.0, 36.0)
}

/// 页面大标题与说明行。
pub(crate) fn page_title(
    title: impl Into<SharedString>,
    subtitle: Option<String>,
    p: &ui::Palette,
) -> Div {
    v_flex()
        .min_w_0()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(26.0))
                .line_height(relative(1.2))
                .font_weight(FontWeight::BOLD)
                .text_color(p.text)
                .truncate()
                .child(title.into()),
        )
        .when_some(subtitle, |column, subtitle| {
            column.child(
                div()
                    .text_size(px(13.0))
                    .text_color(p.secondary)
                    .truncate()
                    .child(subtitle),
            )
        })
}

/// 区块标题，右侧可放“查看全部”等次级操作。
pub(crate) fn section_header(title: &'static str, action: Option<Button>, p: &ui::Palette) -> Div {
    h_flex()
        .w_full()
        .h(px(32.0))
        .justify_between()
        .child(
            div()
                .text_size(px(18.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(title),
        )
        .children(action)
}

/// 就近说明：图标加文字，不只靠颜色传达。
pub(crate) fn notice(text: impl Into<SharedString>, p: &ui::Palette) -> Div {
    h_flex()
        .w_full()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .bg(p.fill)
        .text_size(px(12.0))
        .text_color(p.text)
        .child(
            Icon::new(IconName::Info)
                .size(px(14.0))
                .text_color(p.secondary),
        )
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// 空、未登录与失败状态的居中说明，附带真实可用的恢复入口。
pub(crate) fn empty_state(
    icon: &'static str,
    headline: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    action: Option<Button>,
    p: &ui::Palette,
) -> Div {
    v_flex()
        .w_full()
        .py(px(40.0))
        .px(px(16.0))
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .child(ui::glyph(icon, 30.0).text_color(p.tertiary))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(headline.into()),
        )
        .child(
            div()
                .max_w(px(420.0))
                .text_size(px(12.0))
                .text_center()
                .text_color(p.secondary)
                .child(hint.into()),
        )
        .children(action.map(|action| div().mt(px(8.0)).child(action)))
}

// 播放岛时间按 mm:ss 补零显示。
fn clock(time: Duration) -> String {
    let total = time.as_secs();
    format!("{:02}:{:02}", total / 60, total % 60)
}

/// 列表序号：悬停时序号淡出、播放三角淡入，两者叠放在同一格内，列宽不变。
pub(crate) fn hover_index(
    label: String,
    key: (&'static str, usize),
    hovered: bool,
    p: &ui::Palette,
) -> AnyElement {
    let (name, index) = key;
    let p = *p;
    let spring = |part: &str| {
        (
            ElementId::NamedInteger(format!("{name}-{part}").into(), index as u64),
            ui::hover_fade(hovered),
        )
    };
    let (number_key, number_spring) = spring("number");
    let (glyph_key, glyph_spring) = spring("glyph");
    div()
        .relative()
        .w(px(18.0))
        .h(px(16.0))
        .flex_shrink_0()
        .child(
            div()
                .absolute()
                .right_0()
                .text_size(px(11.0))
                .text_color(p.tertiary)
                .child(label)
                .with_spring(number_key, number_spring, |number, hover| {
                    number.opacity(1.0 - hover.clamp(0.0, 1.0))
                }),
        )
        .child(
            div()
                .absolute()
                .right_0()
                .top_0()
                .size(px(16.0))
                .flex()
                .items_center()
                .justify_center()
                .child(ui::glyph("glyphs/play.svg", 11.0).text_color(p.text))
                .with_spring(glyph_key, glyph_spring, |glyph, hover| {
                    glyph.opacity(hover.clamp(0.0, 1.0))
                }),
        )
        .into_any_element()
}

fn source_color(source: OnlineSource) -> u32 {
    if source == OnlineSource::Netease {
        ui::NETEASE
    } else {
        ui::QQ
    }
}

fn source_logo(source: OnlineSource) -> &'static str {
    if source == OnlineSource::Netease {
        "branding/netease.svg"
    } else {
        "branding/qq.svg"
    }
}

fn source_filter(source: OnlineSource) -> Filter {
    match source {
        OnlineSource::Netease => Filter::Netease,
        OnlineSource::Qq => Filter::Qq,
    }
}

impl MusicDemo {
    pub(crate) fn push_history(&mut self) {
        self.navigation_back.push((self.page, self.filter));
        if self.navigation_back.len() > 32 {
            self.navigation_back.remove(0);
        }
        self.navigation_forward.clear();
    }

    /// 一级导航“为你推荐”：回到当前平台的推荐首页。
    fn open_explore(&mut self, cx: &mut Context<Self>) {
        if self.page == Page::Explore && self.home && !self.account_open {
            return;
        }
        self.push_history();
        let filter = source_filter(self.selected_source().unwrap_or(self.library_source));
        self.select_filter(filter, cx);
    }

    /// 一级导航“资料库”：回到上次停留的资料库分类，默认是我的歌单。
    fn open_library(&mut self, cx: &mut Context<Self>) {
        let section = self.library_origin().unwrap_or(self.library_section);
        self.open_section(section, cx);
    }

    /// 资料库二级分类。
    fn open_section(&mut self, filter: Filter, cx: &mut Context<Self>) {
        if self.page == Page::Library && self.filter == filter && !self.account_open {
            return;
        }
        self.push_history();
        self.select_filter(filter, cx);
        self.library_sort_open = false;
    }

    pub(crate) fn go_history(&mut self, forward: bool, cx: &mut Context<Self>) {
        // 从探索首页进入的歌单/搜索结果，后退先回到首页。
        if !forward && self.page == Page::Explore && !self.home {
            let filter = self.filter;
            self.select_filter(filter, cx);
            return;
        }
        let route = if forward {
            self.navigation_forward.pop()
        } else {
            self.navigation_back.pop()
        };
        if let Some((page, filter)) = route {
            let current = (self.page, self.filter);
            if forward {
                self.navigation_back.push(current);
            } else {
                self.navigation_forward.push(current);
            }
            self.select_filter(filter, cx);
            self.page = page;
            self.home = page == Page::Explore;
            cx.notify();
        }
    }

    /// 侧栏中应标为选中的资料库分类；从歌单架打开的歌单详情仍归属原分类。
    fn library_origin(&self) -> Option<Filter> {
        if self.page != Page::Library {
            return None;
        }
        if self.selected_source().is_none() {
            return Some(self.filter);
        }
        self.navigation_back
            .last()
            .map(|(_, filter)| *filter)
            .filter(|filter| matches!(filter, Filter::Playlists | Filter::Collected))
    }

    /// 切换浏览来源：探索页换平台首页；歌单/收藏页只换读取的平台，不改变当前播放来源。
    fn switch_source(&mut self, source: OnlineSource, cx: &mut Context<Self>) {
        // 搜索页切换平台只换显示的结果分栏；该平台没有当前关键词的结果时由渲染补搜。
        if self.page == Page::Search {
            if self.search_page.source != source {
                self.search_page.source = source;
                self.library_source = source;
                cx.notify();
            }
            return;
        }
        if self.page == Page::Library
            && matches!(self.filter, Filter::Playlists | Filter::Collected)
        {
            if self.library_source != source {
                self.library_source = source;
                cx.notify();
            }
            return;
        }
        let filter = source_filter(source);
        if self.filter == filter && self.home && !self.account_open {
            return;
        }
        self.select_filter(filter, cx);
    }

    pub(crate) fn toggle_lyrics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lyrics_open = !self.lyrics_open;
        // 浮层不跟着换页：听歌台和歌词页各有一个“更多”，留着会盖住另一页的控件。
        self.close_menus();
        self.queue_clear_confirm = false;
        self.lyrics_settings_open = false;
        // 歌词页没有工具栏，焦点留在搜索框上时快捷键就派发不到主视图了。
        window.focus(&self.focus, cx);
        if self.lyrics_open {
            self.queue_open = false;
            // 重新打开总是从当前句开始跟随。
            self.lyrics_browsing = false;
            // 没有歌词时允许重新读取刚添加的本地 LRC。
            if self.lyrics.is_empty() {
                self.lyrics_loaded = false;
            }
            self.request_lyrics(window, cx);
            self.sync_lyrics();
        } else {
            self.lyrics_sequence += 1;
        }
        cx.notify();
    }

    pub(crate) fn toggle_queue(&mut self, cx: &mut Context<Self>) {
        self.queue_open = !self.queue_open;
        self.queue_clear_confirm = false;
        if self.queue_open
            && let Some(index) = self.playback_state.current
        {
            self.queue_scroll.scroll_to_item(index, ScrollStrategy::Top);
        }
        cx.notify();
    }

    pub(crate) fn toggle_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_source().is_none() {
            let filter = source_filter(self.library_source);
            self.push_history();
            self.select_filter(filter, cx);
        }
        self.cancel_qishui_qr();
        self.account_open = !self.account_open;
        self.user_playlists_open = false;
        // 关闭时 Cookie 输入框随面板消失，焦点不能留在它上面。
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(crate) fn ensure_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Explore || !self.home {
            return;
        }
        let Some(source) = self.selected_source() else {
            return;
        };
        let epoch = self.providers.epoch(source);
        if self.home_key == Some((source, epoch)) {
            return;
        }
        if let Some(cancel) = self.home_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.home_key = Some((source, epoch));
        self.home_loading = false;
        self.home_recommendations.clear();
        self.home_playlists.clear();
        self.home_daily.clear();
        self.home_radar = None;
        self.home_error = None;
        if !self.providers.has_cookie(source) {
            return;
        }
        self.home_loading = true;
        let cancel = Arc::new(AtomicBool::new(false));
        self.home_cancel = Some(cancel.clone());
        let background_cancel = cancel.clone();
        let providers = self.providers.clone();
        let task = io_pool::run(move || {
            if background_cancel.load(Ordering::Relaxed) {
                return None;
            }
            let playlists = providers.user_playlists(source, epoch);
            if background_cancel.load(Ordering::Relaxed) {
                return None;
            }
            let discovery = !providers.discovery_surfaces(source).is_empty();
            let recommendations = if discovery {
                providers.load_discovery(source, "playlists", epoch)
            } else {
                Ok(DiscoveryContent::Playlists(Vec::new()))
            };
            if background_cancel.load(Ordering::Relaxed) {
                return None;
            }
            let daily = if discovery {
                providers.load_discovery(source, "daily", epoch)
            } else {
                Ok(DiscoveryContent::Playlists(Vec::new()))
            };
            if background_cancel.load(Ordering::Relaxed) {
                return None;
            }
            let radar = if discovery {
                providers
                    .load_discovery(source, "radar", epoch)
                    .ok()
                    .and_then(|content| {
                        if background_cancel.load(Ordering::Relaxed) {
                            return None;
                        }
                        let DiscoveryContent::Playlist(reference) = content else {
                            return None;
                        };
                        providers
                            .open_playlist(source, &reference.id, epoch)
                            .ok()
                            .map(|page| (reference, page))
                    })
            } else {
                None
            };
            Some((playlists, recommendations, daily, radar))
        });
        cx.spawn_in(window, async move |view, cx| {
            let Some((playlists, recommendations, daily, radar)) = task.await else {
                return;
            };
            view.update_in(cx, |this, _, cx| {
                // 平台或账号已切换时丢弃旧回执。
                if cancel.load(Ordering::Relaxed)
                    || this.home_key != Some((source, epoch))
                    || !this.providers.is_current(source, epoch)
                {
                    return;
                }
                this.home_loading = false;
                match playlists {
                    Ok(page) => this.home_playlists = page.playlists,
                    Err(error) => this.home_error = Some(error),
                }
                match recommendations {
                    Ok(DiscoveryContent::Playlists(items)) => this.home_recommendations = items,
                    Err(error) => this.home_error = Some(error),
                    _ => {}
                }
                if let Ok(DiscoveryContent::Tracks { tracks, .. }) = daily {
                    this.home_daily = tracks;
                }
                if let Some((reference, page)) = radar {
                    // 雷达已有独立入口，推荐歌单不重复展示它。
                    this.home_recommendations
                        .retain(|item| item.id != reference.id);
                    this.home_radar = Some(page);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn cover(
        &self,
        url: Option<&str>,
        color: u32,
        edge: f32,
        radius: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .size(px(edge))
            .flex_shrink_0()
            .child(self.cover_fill(
                url,
                ArtworkSize::for_edge(edge),
                color,
                edge * 0.38,
                radius,
                cx,
            ))
            .into_any_element()
    }

    /// 铺满父元素的封面；缺失或读取失败时显示带曲目色调的占位。
    fn cover_fill(
        &self,
        url: Option<&str>,
        size: ArtworkSize,
        color: u32,
        icon: f32,
        radius: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let image = url.and_then(|url| {
            self.artwork
                .update(cx, |cache, cx| cache.get(url, size, cx))
        });
        div()
            .size_full()
            .rounded(px(radius))
            .overflow_hidden()
            .child(if let Some(image) = image {
                img(image)
                    .size_full()
                    .rounded(px(radius))
                    .object_fit(ObjectFit::Cover)
                    .into_any_element()
            } else {
                v_flex()
                    .size_full()
                    .rounded(px(radius))
                    .bg(p.fill)
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .size_full()
                            .rounded(px(radius))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(Hsla::from(rgb(color)).opacity(0.16))
                            .child(ui::glyph("icons/music.svg", icon).text_color(p.tertiary)),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }

    /// 记录悬停卡片、行或侧栏项；移出时只清除自己，避免与相邻项的移入事件互相覆盖。
    pub(crate) fn hover_listener(
        &self,
        key: (&'static str, usize),
        cx: &mut Context<Self>,
    ) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        cx.listener(move |this, hovered: &bool, _, cx| {
            let next = if *hovered {
                Some(key)
            } else if this.home_hover == Some(key) {
                None
            } else {
                return;
            };
            if this.home_hover != next {
                this.home_hover = next;
                cx.notify();
            }
        })
    }

    /// 悬停淡变的蒙层，叠在卡片或行上；按下时立即加深。
    fn veil(
        &self,
        key: (&'static str, usize),
        radius: f32,
        color: Hsla,
        pressed: Hsla,
    ) -> impl IntoElement {
        let (name, index) = key;
        let hovered = self.home_hover == Some(key);
        div()
            .id(ElementId::NamedInteger(
                format!("{name}-press").into(),
                index as u64,
            ))
            .absolute()
            .inset_0()
            .rounded(px(radius))
            .group_active("card", move |style| style.bg(pressed))
            .with_spring(
                ElementId::NamedInteger(format!("{name}-veil").into(), index as u64),
                ui::hover_fade(hovered),
                move |veil, hover| veil.bg(color.opacity(hover.clamp(0.0, 1.0))),
            )
    }

    /// 顶部玻璃分段导航：只区分“为你推荐”和“资料库”两个一级区域，指示器滑到当前区域；
    /// 搜索由工具栏尾部的搜索框进入，处于搜索页时两段都不选中。
    fn nav_bar(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        // 最小窗口宽度下收窄分段，避免与搜索框、平台和账号控件挤出工具栏。
        let item_width = if compact { 72.0 } else { 84.0 };
        let items: [(&'static str, &'static str, Page); 2] = [
            ("explore", "为你推荐", Page::Explore),
            ("library", "资料库", Page::Library),
        ];
        let selected = items
            .iter()
            .position(|(_, _, page)| *page == self.page && !self.account_open);
        let indicator = div()
            .absolute()
            .top(px(2.0))
            .bottom(px(2.0))
            .w(px(item_width))
            .rounded(px(8.0))
            .bg(if p.dark {
                rgba(0xffffff24).into()
            } else {
                p.content
            })
            .shadow(vec![
                BoxShadow::new(px(0.0), px(1.0), p.shadow.opacity(0.5)).blur_radius(px(3.0)),
            ])
            .when(selected.is_none(), |indicator| indicator.opacity(0.0))
            .with_spring(
                "nav-indicator",
                SpringAnimation::new(SpringConfig::new(520.0, 46.0, 1.0))
                    .to(selected.unwrap_or(0) as f32 * item_width),
                |indicator, left| indicator.left(px(2.0 + left)),
            );
        let mut buttons = Vec::new();
        for (index, (id, label, page)) in items.into_iter().enumerate() {
            let active = selected == Some(index);
            buttons.push(
                Button::new(id)
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .hover(if active {
                                gpui_kit::transparent_black()
                            } else {
                                p.hover
                            })
                            .active(p.pressed),
                    )
                    .group("nav-item")
                    .w(px(item_width))
                    .h(px(28.0))
                    .rounded(px(8.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if active { p.text } else { p.secondary })
                            .group_hover("nav-item", move |label| label.text_color(p.text))
                            .child(label),
                    )
                    .accessibility_label(label)
                    .toggled(active)
                    .on_click(cx.listener(move |this, _, _, cx| match page {
                        Page::Explore => this.open_explore(cx),
                        _ => this.open_library(cx),
                    })),
            );
        }
        ui::glass(h_flex().relative().p(px(2.0)), &p, 10.0)
            .child(indicator)
            .children(buttons)
            .into_any_element()
    }

    /// 资料库内的二级分段：创建的歌单、收藏的歌单、最近播放与本地音乐同属“我的”。
    fn library_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let items: [(&'static str, &'static str, Filter); 4] = [
            ("playlists", "我的歌单", Filter::Playlists),
            ("collected", "收藏歌单", Filter::Collected),
            ("recent", "最近播放", Filter::Recent),
            ("local", "本地音乐", Filter::Local),
        ];
        let origin = self.library_origin();
        h_flex()
            .gap(px(4.0))
            .children(items.into_iter().map(|(id, label, filter)| {
                let active = origin == Some(filter);
                Button::new(id)
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .color(if active {
                                p.fill
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .hover(if active { p.fill } else { p.hover })
                            .active(p.pressed),
                    )
                    .group("library-tab")
                    .h(px(28.0))
                    .px(px(12.0))
                    .rounded_full()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if active { p.text } else { p.secondary })
                            .group_hover("library-tab", move |label| label.text_color(p.text))
                            .child(label),
                    )
                    .accessibility_label(label)
                    .toggled(active)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_section(filter, cx)))
            }))
            .into_any_element()
    }

    /// 平台分段控件：只在探索、搜索与歌单/收藏页出现；窄窗只显示平台标识。
    fn source_picker(&self, compact: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let library = self.page == Page::Library
            && matches!(self.filter, Filter::Playlists | Filter::Collected);
        if !library && self.page == Page::Library {
            return None;
        }
        let p = ui::palette(cx);
        let current = if self.page == Page::Search {
            self.search_page.source
        } else if library {
            self.library_source
        } else {
            self.selected_source().unwrap_or(self.library_source)
        };
        let item = if compact { 34.0 } else { 80.0 };
        let index = if current == OnlineSource::Netease {
            0.0
        } else {
            1.0
        };
        let indicator = div()
            .absolute()
            .top(px(2.0))
            .bottom(px(2.0))
            .w(px(item))
            .rounded(px(6.0))
            .bg(if p.dark {
                rgba(0xffffff24).into()
            } else {
                p.content
            })
            .shadow(vec![
                BoxShadow::new(px(0.0), px(1.0), p.shadow.opacity(0.5)).blur_radius(px(3.0)),
            ])
            .with_spring(
                "source-indicator",
                SpringAnimation::new(SpringConfig::new(520.0, 46.0, 1.0)).to(index * item),
                |indicator, left| indicator.left(px(2.0 + left)),
            );
        Some(
            h_flex()
                .relative()
                .p(px(2.0))
                .rounded(px(8.0))
                .bg(p.hover)
                .child(indicator)
                .children(
                    [("netease", OnlineSource::Netease), ("qq", OnlineSource::Qq)]
                        .into_iter()
                        .map(|(id, source)| {
                            let selected = source == current;
                            Button::new(id)
                                .custom(
                                    ButtonCustomVariant::new(cx)
                                        .hover(if selected {
                                            gpui_kit::transparent_black()
                                        } else {
                                            p.hover
                                        })
                                        .active(p.pressed),
                                )
                                .group("source-item")
                                .w(px(item))
                                .h(px(26.0))
                                .rounded(px(6.0))
                                .child(
                                    h_flex()
                                        .gap(px(6.0))
                                        .child(img(source_logo(source)).size(px(13.0)))
                                        .when(!compact, |row| {
                                            row.child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(if selected {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .text_color(if selected {
                                                        p.text
                                                    } else {
                                                        p.secondary
                                                    })
                                                    .group_hover("source-item", move |label| {
                                                        label.text_color(p.text)
                                                    })
                                                    .child(if source == OnlineSource::Netease {
                                                        "网易云"
                                                    } else {
                                                        "QQ"
                                                    }),
                                            )
                                        }),
                                )
                                .accessibility_label(source.label())
                                .when(compact, |button| button.tooltip(source.label()))
                                .toggled(selected)
                                .on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.switch_source(source, cx)
                                    }),
                                )
                        }),
                )
                .into_any_element(),
        )
    }

    fn toolbar(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let compact = width < 820.0;
        let can_back =
            !self.navigation_back.is_empty() || (self.page == Page::Explore && !self.home);
        let source = self.selected_source().unwrap_or(self.library_source);
        let signed_in = self.providers.has_cookie(source);
        h_flex()
            .id("toolbar")
            .h(px(TOOLBAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .px(px(14.0))
            .gap(px(8.0))
            .child(
                h_flex()
                    .child(
                        ui::icon_button("back", "icons/chevron-left.svg", 18.0, 30.0, false, cx)
                            .disabled(!can_back)
                            .accessibility_label("后退")
                            .tooltip("后退")
                            .on_click(cx.listener(|this, _, _, cx| this.go_history(false, cx))),
                    )
                    .child(
                        ui::icon_button(
                            "forward",
                            "icons/chevron-right.svg",
                            18.0,
                            30.0,
                            false,
                            cx,
                        )
                        .disabled(self.navigation_forward.is_empty())
                        .accessibility_label("前进")
                        .tooltip("前进")
                        .on_click(cx.listener(|this, _, _, cx| this.go_history(true, cx))),
                    ),
            )
            .child(self.nav_bar(compact, cx))
            .child(div().flex_1())
            .child(self.toolbar_search(compact, cx))
            .children(self.source_picker(compact, cx))
            .child(
                ui::icon_button(
                    "account",
                    "icons/circle-user.svg",
                    18.0,
                    30.0,
                    self.account_open,
                    cx,
                )
                .relative()
                // 登录状态用圆点与文字说明双重表达，不只靠颜色。
                .child(
                    div()
                        .absolute()
                        .right(px(4.0))
                        .bottom(px(4.0))
                        .size(px(8.0))
                        .rounded_full()
                        .border_1()
                        .border_color(p.content)
                        .bg(if signed_in {
                            rgb(0x30c060).into()
                        } else {
                            p.tertiary
                        }),
                )
                .accessibility_label(format!(
                    "{}账号，{}",
                    source.label(),
                    if signed_in { "已登录" } else { "未登录" }
                ))
                .tooltip(format!(
                    "{} · {}",
                    source.label(),
                    if signed_in {
                        "已登录"
                    } else {
                        "未登录，点击登录"
                    }
                ))
                .toggled(self.account_open)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_account(window, cx))),
            )
            .into_any_element()
    }

    /// 工具栏尾部的搜索框：获得焦点即进入搜索页（空状态为最近搜索与热搜），Enter 提交，
    /// Esc 清空。搜索是目的明确的操作，不与推荐、资料库并列成一级分段。
    fn toolbar_search(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let active = self.page == Page::Search && !self.account_open;
        div()
            .w(px(if compact { 168.0 } else { 232.0 }))
            .flex_shrink_0()
            .child(
                Input::new(&self.search)
                    .id("search")
                    .h(px(30.0))
                    .rounded(px(8.0))
                    .border_color(if active { p.accent } else { p.separator })
                    .bg(p.fill)
                    .text_size(px(13.0))
                    .prefix(
                        Icon::new(IconName::Search)
                            .size(px(14.0))
                            .text_color(if active { p.text } else { p.secondary }),
                    )
                    .cleanable(true),
            )
            .into_any_element()
    }

    pub(crate) fn source_badge(&self, source: OnlineSource, cx: &App) -> AnyElement {
        let p = ui::palette(cx);
        h_flex()
            .gap(px(5.0))
            .h(px(22.0))
            .pl(px(6.0))
            .pr(px(9.0))
            .rounded(px(6.0))
            .bg(p.fill)
            .child(img(source_logo(source)).size(px(12.0)))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.secondary)
                    .child(source.label()),
            )
            .into_any_element()
    }

    /// 歌单磁贴：小封面在左、两行标题与说明在右；悬停底色淡入，按下加深，网格不因悬停重排。
    fn playlist_tile(
        &self,
        key: (&'static str, usize),
        cover: Option<&str>,
        title: SharedString,
        subtitle: String,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Button {
        let p = ui::palette(cx);
        bare_card(key, cx)
            .relative()
            .flex_shrink_0()
            .w(px(width))
            .h(px(TILE_HEIGHT))
            .rounded(px(12.0))
            .on_hover(self.hover_listener(key, cx))
            .child(self.veil(key, 12.0, p.hover, p.pressed))
            .child(
                h_flex()
                    .size_full()
                    .px(px(8.0))
                    .gap(px(12.0))
                    .child(
                        div()
                            .relative()
                            .size(px(56.0))
                            .flex_shrink_0()
                            .child(self.cover(cover, 0x8e8e93, 56.0, 8.0, cx))
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(p.separator),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .items_start()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .w_full()
                                    .whitespace_normal()
                                    .text_left()
                                    .text_size(px(13.0))
                                    .line_height(px(17.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text)
                                    .line_clamp(2)
                                    .child(title.clone()),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .text_left()
                                    .text_size(px(12.0))
                                    .text_color(p.secondary)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    )
                    .child(self.open_chevron(key, 14.0, cx)),
            )
            .accessibility_label(title)
    }

    /// 可打开项右侧的箭头：静止时弱化，悬停时提亮并向右轻移 2px，命中区与布局不变。
    fn open_chevron(&self, key: (&'static str, usize), size: f32, cx: &App) -> AnyElement {
        let p = ui::palette(cx);
        let (name, index) = key;
        let hovered = self.home_hover == Some(key);
        div()
            .w(px(size + 4.0))
            .flex_shrink_0()
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(px(size))
                    .text_color(p.tertiary),
            )
            .with_spring(
                ElementId::NamedInteger(format!("{name}-chevron").into(), index as u64),
                ui::hover_fade(hovered),
                move |chevron, hover| {
                    let hover = hover.clamp(0.0, 1.0);
                    chevron.pl(px(2.0 * hover)).opacity(0.45 + 0.55 * hover)
                },
            )
            .into_any_element()
    }

    /// 每日推荐、私人雷达：左侧三张封面错落叠放，右侧标题与数量。
    fn today_card(&self, index: usize, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.selected_source().unwrap_or(OnlineSource::Netease);
        let (id, title, hint, icon) = if index == 0 {
            (
                "daily",
                "每日推荐",
                "每天 6:00 更新",
                "icons/calendar-days.svg",
            )
        } else {
            ("radar", "私人雷达", "根据你的口味", "icons/radio.svg")
        };
        let tracks: &[Track] = if index == 0 {
            &self.home_daily
        } else {
            self.home_radar
                .as_ref()
                .map_or(&[], |page| page.tracks.as_slice())
        };
        let count = if index == 1 {
            self.home_radar
                .as_ref()
                .and_then(|page| page.total)
                .map(|count| format!("{count} 首 · {hint}"))
        } else {
            (!tracks.is_empty()).then(|| format!("{} 首 · {hint}", tracks.len()))
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let (day, _) = ui::local_day_hour(now);
        let key = ("discovery", index);
        let hovered = self.home_hover == Some(key);
        // 预留展开后的宽度，悬停只移动封面，不推动右侧文字。
        let mut mosaic = div()
            .relative()
            .w(px(52.0 + 30.0 * 2.0))
            .h(px(52.0))
            .flex_shrink_0();
        for slot in (0..3).rev() {
            let track = tracks.get(slot);
            mosaic = mosaic.child(
                div()
                    .absolute()
                    .top_0()
                    .size(px(52.0))
                    .rounded(px(9.0))
                    .border_2()
                    .border_color(p.fill)
                    .shadow(vec![
                        BoxShadow::new(px(2.0), px(0.0), p.shadow.opacity(0.4))
                            .blur_radius(px(6.0)),
                    ])
                    .child(self.cover(
                        track.and_then(|track| track.cover_url.as_deref()),
                        track.map_or(if index == 0 { 0xff8a4c } else { 0x6e7cff }, |track| {
                            track.color
                        }),
                        48.0,
                        7.0,
                        cx,
                    ))
                    .with_spring(
                        ElementId::NamedInteger("discovery-fan".into(), (index * 3 + slot) as u64),
                        ui::hover_fade(hovered),
                        move |cover, hover| {
                            cover.left(px(slot as f32 * (24.0 + 6.0 * hover.clamp(0.0, 1.0))))
                        },
                    ),
            );
        }
        bare_card(key, cx)
            .relative()
            .flex_shrink_0()
            .w(px(width))
            .h(px(84.0))
            .rounded(px(14.0))
            .bg(p.fill)
            .on_hover(self.hover_listener(key, cx))
            .child(self.veil(key, 14.0, p.hover, p.pressed))
            .child(
                h_flex()
                    .size_full()
                    .px(px(16.0))
                    .gap(px(16.0))
                    .child(mosaic)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .items_start()
                            .gap(px(3.0))
                            .child(
                                h_flex()
                                    .gap(px(6.0))
                                    .child(ui::glyph(icon, 14.0).text_color(p.accent))
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text)
                                            .child(title),
                                    )
                                    .when(index == 0, |row| {
                                        row.child(
                                            div()
                                                .px(px(6.0))
                                                .rounded(px(5.0))
                                                .bg(p.accent.opacity(0.16))
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.accent)
                                                .child(format!("{day} 日")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(p.secondary)
                                    .truncate()
                                    .child(count.unwrap_or_else(|| hint.into())),
                            ),
                    )
                    .child(self.open_chevron(key, 16.0, cx)),
            )
            .accessibility_label(title)
            .on_click(
                cx.listener(move |this, _, window, cx| this.load_discovery(source, id, window, cx)),
            )
            .into_any_element()
    }

    fn home_view(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.selected_source().unwrap_or(OnlineSource::Netease);
        let signed_in = self.providers.has_cookie(source);
        let discovery = !self.providers.discovery_surfaces(source).is_empty();
        let gutter = content_gutter(width);
        let inner = (width - gutter * 2.0).min(CONTENT_MAX);
        let (columns, tile_width) = tile_columns(inner);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let (_, hour) = ui::local_day_hour(now);
        let subtitle = if self.home_loading {
            format!("{} · 正在读取{}…", ui::greeting(hour), source.label())
        } else {
            format!("{} · 来自{}", ui::greeting(hour), source.label())
        };
        let placeholder = |text: &'static str| {
            div()
                .w_full()
                .py(px(18.0))
                .text_size(px(12.0))
                .text_color(p.secondary)
                .child(text)
                .into_any_element()
        };
        let grid = |tiles: Vec<Button>| {
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(TILE_GAP))
                .children(tiles)
                .into_any_element()
        };
        let mut sections = Vec::new();
        if !signed_in {
            sections.push(
                h_flex()
                    .w_full()
                    .gap(px(14.0))
                    .p(px(16.0))
                    .rounded(px(14.0))
                    .border_1()
                    .border_color(p.separator)
                    .child(
                        div()
                            .size(px(36.0))
                            .flex_shrink_0()
                            .p(px(8.0))
                            .rounded(px(10.0))
                            .bg(Hsla::from(rgb(source_color(source))).opacity(0.16))
                            .child(img(source_logo(source)).size_full()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child(format!("登录{}", source.label())),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(p.secondary)
                                    .child(if discovery {
                                        "登录后获取每日推荐、私人雷达和你的歌单；未登录仍可搜索与播放本地音乐。"
                                    } else {
                                        "登录后查看你的歌单；未登录仍可搜索与播放本地音乐。"
                                    }),
                            ),
                    )
                    .child(
                        ui::push_button("home-login", "登录", true, cx).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.account_open = true;
                                cx.notify();
                            },
                        )),
                    )
                    .into_any_element(),
            );
        }
        if let Some(error) = &self.home_error {
            sections.push(
                notice(format!("部分推荐暂时无法读取：{error}"), &p)
                    .child(
                        ui::push_button("home-retry", "重试", false, cx)
                            .h(px(26.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.home_key = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        if discovery {
            let card_width = (inner - TILE_GAP) / 2.0;
            sections.push(
                h_flex()
                    .w_full()
                    .gap(px(TILE_GAP))
                    .child(self.today_card(0, card_width, cx))
                    .child(self.today_card(1, card_width, cx))
                    .into_any_element(),
            );
            let all = ui::push_button("home-all-recommend", "全部", false, cx)
                .h(px(26.0))
                .disabled(self.home_recommendations.is_empty())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.load_discovery(source, "playlists", window, cx)
                }));
            let body = if self.home_recommendations.is_empty() {
                placeholder(if self.home_loading {
                    "正在获取推荐歌单…"
                } else if signed_in {
                    "暂时没有推荐歌单"
                } else {
                    "登录后显示为你推荐的歌单"
                })
            } else {
                let mut tiles = Vec::new();
                // 推荐只预览两行，完整列表从“全部”进入。
                for (index, item) in self
                    .home_recommendations
                    .iter()
                    .take(columns * 2)
                    .enumerate()
                {
                    let playlist = item.clone();
                    // 部分推荐歌单（如雷达类）接口返回 0 首，不展示这个误导性的数字。
                    let subtitle = match (
                        item.count.filter(|count| *count > 0),
                        item.creator.is_empty(),
                    ) {
                        (Some(count), true) => format!("{count} 首"),
                        (Some(count), false) => format!("{count} 首 · {}", item.creator),
                        (None, true) => "平台推荐".into(),
                        (None, false) => item.creator.clone(),
                    };
                    tiles.push(
                        self.playlist_tile(
                            ("recommend", index),
                            item.cover_url.as_deref(),
                            item.title.clone().into(),
                            subtitle,
                            tile_width,
                            cx,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_discovery_playlist(playlist.clone(), window, cx)
                            },
                        )),
                    );
                }
                grid(tiles)
            };
            sections.push(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(section_header("为你推荐的歌单", Some(all), &p))
                    .child(body)
                    .into_any_element(),
            );
        }
        let all_playlists = ui::push_button("home-all-playlists", "全部", false, cx)
            .h(px(26.0))
            .disabled(!signed_in)
            .on_click(cx.listener(|this, _, window, cx| {
                this.home = false;
                this.load_user_playlists(false, window, cx);
            }));
        let playlists = if self.home_playlists.is_empty() {
            placeholder(if self.home_loading {
                "正在读取我的歌单…"
            } else if signed_in {
                "暂时没有读取到歌单"
            } else {
                "登录后查看你的歌单"
            })
        } else {
            let mut tiles = Vec::new();
            // 首页只预览前 12 张，完整列表从“全部”进入。
            for (index, item) in self.home_playlists.iter().take(12).enumerate() {
                let id = item.id.clone();
                tiles.push(
                    self.playlist_tile(
                        ("home-playlist", index),
                        item.cover_url.as_deref(),
                        item.title.clone().into(),
                        item.count.map_or("—".into(), |count| format!("{count} 首")),
                        tile_width,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.playlist_input
                            .update(cx, |input, cx| input.set_value(id.clone(), window, cx));
                        this.load_playlist(false, window, cx);
                    })),
                );
            }
            grid(tiles)
        };
        sections.push(
            v_flex()
                .w_full()
                .gap(px(8.0))
                .child(section_header("我的歌单", Some(all_playlists), &p))
                .child(playlists)
                .into_any_element(),
        );
        h_flex()
            .id("explore-scroll")
            .size_full()
            .overflow_y_scroll()
            .items_start()
            .justify_center()
            .px(px(gutter))
            .child(
                v_flex()
                    .w(px(inner))
                    .flex_shrink_0()
                    .pt(px(6.0))
                    .pb(px(28.0))
                    .gap(px(22.0))
                    .child(page_title("今日", Some(subtitle), &p))
                    .children(sections)
                    // 切换平台时内容短暂淡入，不移动布局。
                    .with_animation(
                        ElementId::Name(format!("home-source-{source:?}").into()),
                        Animation::new(ui::MENU_IN).with_easing(ease_out_quint()),
                        |panel, progress| panel.opacity(0.4 + 0.6 * progress),
                    ),
            )
            .into_any_element()
    }

    /// 本地音乐排序：下拉按钮，选项浮层锚定在按钮下方；Esc 或外部点击关闭。
    fn library_sort(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let open = self.library_sort_open;
        div()
            .id("library-sort-control")
            .relative()
            .child(
                ui::push_button("library-sort", self.track_sort.label(), false, cx)
                    .icon(Icon::new(IconName::ChevronDown).size(px(13.0)))
                    .accessibility_label("曲库排序")
                    .tooltip("排序方式")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.library_sort_open = !this.library_sort_open;
                        window.focus(&this.focus, cx);
                        cx.notify();
                    })),
            )
            .when(open, |menu| {
                menu.child(
                    deferred(
                        ui::popover(
                            v_flex()
                                .id("library-sort-menu")
                                .occlude()
                                .absolute()
                                .top(px(36.0))
                                .right_0()
                                .min_w(px(140.0))
                                .p(px(4.0))
                                .gap(px(2.0)),
                            &p,
                        )
                        .children(
                            [TrackSort::Added, TrackSort::Title, TrackSort::Artist]
                                .into_iter()
                                .enumerate()
                                .map(|(index, sort)| {
                                    let selected = self.track_sort == sort;
                                    Button::new(("library-sort-option", index))
                                        .custom(
                                            ButtonCustomVariant::new(cx)
                                                .hover(p.hover)
                                                .foreground(p.text)
                                                .active(p.pressed),
                                        )
                                        .w_full()
                                        .h(px(26.0))
                                        .justify_start()
                                        .px(px(8.0))
                                        .rounded(px(6.0))
                                        .child(
                                            h_flex()
                                                .gap(px(6.0))
                                                .child(div().w(px(14.0)).when(selected, |mark| {
                                                    mark.child(
                                                        Icon::new(IconName::Check).size(px(13.0)),
                                                    )
                                                }))
                                                .child(
                                                    div().text_size(px(13.0)).child(sort.label()),
                                                ),
                                        )
                                        .toggled(selected)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.track_sort = sort;
                                            this.library_sort_open = false;
                                            cx.notify();
                                        }))
                                }),
                        )
                        .with_animation(
                            "library-sort-in",
                            Animation::new(ui::MENU_IN).with_easing(ease_out_quint()),
                            |menu, progress| menu.opacity(progress).top(px(30.0 + 6.0 * progress)),
                        ),
                    )
                    .with_priority(2),
                )
            })
            .into_any_element()
    }

    /// 进入我的库歌单/收藏页时按平台与账号 epoch 读取；已缓存或未登录时不发请求。
    pub(crate) fn ensure_library_shelf(&mut self, cx: &mut Context<Self>) {
        if self.page != Page::Library
            || !matches!(self.filter, Filter::Playlists | Filter::Collected)
        {
            return;
        }
        let source = self.library_source;
        let epoch = self.providers.epoch(source);
        if self
            .library_shelf
            .as_ref()
            .is_some_and(|shelf| shelf.source == source && shelf.epoch == epoch)
            || !self.providers.has_cookie(source)
        {
            return;
        }
        self.load_library_shelf(cx);
    }

    /// 读取全部账号歌单分页；刷新时保留已有卡片，旧请求由取消标记与平台/epoch 双重丢弃。
    fn load_library_shelf(&mut self, cx: &mut Context<Self>) {
        let source = self.library_source;
        let epoch = self.providers.epoch(source);
        if let Some(cancel) = self.library_shelf_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        let previous = self
            .library_shelf
            .take()
            .filter(|shelf| shelf.source == source && shelf.epoch == epoch)
            .map(|shelf| shelf.playlists)
            .unwrap_or_default();
        self.library_shelf = Some(LibraryShelf {
            source,
            epoch,
            loading: true,
            playlists: previous,
            error: None,
            limited: false,
        });
        let cancel = Arc::new(AtomicBool::new(false));
        self.library_shelf_cancel = Some(cancel.clone());
        let background_cancel = cancel.clone();
        let providers = self.providers.clone();
        let task = io_pool::run(move || {
            let mut page = providers.user_playlists(source, epoch)?;
            let mut playlists = std::mem::take(&mut page.playlists);
            let mut limited = page.limited;
            let mut error = None;
            let mut next = page.next.take();
            while let Some(cursor) = next.take() {
                if background_cancel.load(Ordering::Relaxed) {
                    break;
                }
                match providers.next_user_playlist_page(cursor) {
                    Ok(page) => {
                        for playlist in page.playlists {
                            if !playlists.iter().any(|item| item.id == playlist.id) {
                                playlists.push(playlist);
                            }
                        }
                        limited = page.limited;
                        next = page.next;
                    }
                    Err(message) => error = Some(message),
                }
            }
            Ok::<_, String>((playlists, limited, error))
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                if cancel.load(Ordering::Relaxed) || !this.providers.is_current(source, epoch) {
                    return;
                }
                let Some(shelf) = this
                    .library_shelf
                    .as_mut()
                    .filter(|shelf| shelf.source == source && shelf.epoch == epoch)
                else {
                    return;
                };
                shelf.loading = false;
                match result {
                    Ok((playlists, limited, error)) => {
                        shelf.playlists = playlists;
                        shelf.limited = limited;
                        shelf.error = error;
                    }
                    Err(error) => shelf.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// 从我的库打开歌单：歌单详情仍挂在我的库下，后退回到原分类。
    fn open_library_playlist(
        &mut self,
        source: OnlineSource,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_history();
        self.select_filter(source_filter(source), cx);
        self.page = Page::Library;
        self.home = false;
        self.playlist_input
            .update(cx, |input, cx| input.set_value(id, window, cx));
        self.load_playlist(false, window, cx);
    }

    /// 歌单/收藏页：自动填充的卡片网格、读取骨架或说明。
    fn library_shelf_view(&self, inner: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.library_source;
        let collected = self.filter == Filter::Collected;
        let signed_in = self.providers.has_cookie(source);
        let shelf = self
            .library_shelf
            .as_ref()
            .filter(|shelf| shelf.source == source && shelf.epoch == self.providers.epoch(source));
        let loading = shelf.is_some_and(|shelf| shelf.loading);
        let items = shelf
            .map(|shelf| {
                shelf
                    .playlists
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| item.subscribed == collected)
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let (columns, tile_width) = tile_columns(inner);
        let body = if !signed_in {
            empty_state(
                "icons/circle-user.svg",
                format!("登录{}后查看你的歌单", source.label()),
                "登录只影响平台歌单与推荐；本地音乐和正在播放的内容不受影响。",
                Some(
                    ui::push_button("library-login", "去登录", true, cx).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.push_history();
                            this.select_filter(source_filter(source), cx);
                            this.account_open = true;
                            cx.notify();
                        },
                    )),
                ),
                &p,
            )
            .into_any_element()
        } else if items.is_empty() && loading {
            // 读取骨架：仅在读取期间呼吸，结束即停止；减少动态时为静态。
            h_flex()
                .flex_wrap()
                .gap(px(TILE_GAP))
                .children((0..(columns * 2).min(8)).map(|index| {
                    h_flex()
                        .w(px(tile_width))
                        .h(px(TILE_HEIGHT))
                        .px(px(8.0))
                        .gap(px(12.0))
                        .child(div().size(px(56.0)).rounded(px(8.0)).bg(p.fill))
                        .child(
                            v_flex()
                                .flex_1()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(relative(0.8))
                                        .h(px(12.0))
                                        .rounded(px(4.0))
                                        .bg(p.fill),
                                )
                                .child(
                                    div()
                                        .w(relative(0.4))
                                        .h(px(10.0))
                                        .rounded(px(4.0))
                                        .bg(p.fill),
                                ),
                        )
                        .with_animation(
                            ("library-skeleton", index),
                            Animation::new(Duration::from_millis(1400)).repeat(),
                            |block, progress| {
                                block.opacity(1.0 - 0.4 * (std::f32::consts::PI * progress).sin())
                            },
                        )
                }))
                .into_any_element()
        } else if items.is_empty() {
            match shelf.and_then(|shelf| shelf.error.clone()) {
                Some(error) => empty_state(
                    "icons/triangle-alert.svg",
                    "这个平台暂时无法加载",
                    error,
                    Some(
                        ui::push_button("library-retry", "重试", false, cx)
                            .on_click(cx.listener(|this, _, _, cx| this.load_library_shelf(cx))),
                    ),
                    &p,
                )
                .into_any_element(),
                None => empty_state(
                    if collected {
                        "icons/bookmark.svg"
                    } else {
                        "icons/list-music.svg"
                    },
                    if collected {
                        "还没有收藏的歌单"
                    } else {
                        "这个平台暂时没有你创建的歌单"
                    },
                    "也可以在探索页打开推荐歌单，或用歌单链接直接读取。",
                    None,
                    &p,
                )
                .into_any_element(),
            }
        } else {
            let rows = items.len().div_ceil(columns);
            let items = Rc::new(items);
            uniform_list(
                "library-shelf-grid",
                rows,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    let source = this.library_source;
                    range
                        .map(|row| {
                            let mut cards = Vec::new();
                            for index in items.iter().skip(row * columns).take(columns) {
                                let Some(item) = this
                                    .library_shelf
                                    .as_ref()
                                    .and_then(|shelf| shelf.playlists.get(*index))
                                else {
                                    continue;
                                };
                                let id = item.id.clone();
                                let cover = item.cover_url.clone();
                                let title = item.title.clone();
                                let subtitle =
                                    item.count.map_or("—".into(), |count| format!("{count} 首"));
                                cards.push(
                                    this.playlist_tile(
                                        ("library-playlist", *index),
                                        cover.as_deref(),
                                        title.into(),
                                        subtitle,
                                        tile_width,
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.open_library_playlist(
                                                source,
                                                id.clone(),
                                                window,
                                                cx,
                                            )
                                        },
                                    )),
                                );
                            }
                            h_flex()
                                .h(px(TILE_HEIGHT + TILE_GAP))
                                .gap(px(TILE_GAP))
                                .items_start()
                                .children(cards)
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1()
            .h_full()
            .into_any_element()
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(body)
            .when(shelf.is_some_and(|shelf| shelf.limited), |view| {
                view.child(notice("已到 2000 项读取上限，其余歌单可用链接打开", &p).mt(px(8.0)))
            })
            .into_any_element()
    }

    /// 资料库页：歌单/收藏为卡片网格，最近播放与本地音乐为曲目列表。
    fn library_view(&self, gutter: f32, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let shelf = matches!(self.filter, Filter::Playlists | Filter::Collected);
        let visible = self.visible_tracks(cx);
        let count = visible.len();
        let recent = self.filter == Filter::Recent;
        let total = if recent {
            self.recent.len()
        } else {
            self.tracks
                .iter()
                .filter(|track| matches!(track.input, AudioInput::File(_)))
                .count()
        };
        let summary = format!("{total} 首");
        let notices = self
            .message
            .clone()
            .or_else(|| self.playback_state.snapshot.error.clone())
            .into_iter()
            .chain(
                self.persistence
                    .as_ref()
                    .and_then(|state| state.read(cx).notice.clone()),
            )
            .map(|text| notice(text, &p))
            .collect::<Vec<_>>();
        let inner = (width - gutter * 2.0).min(CONTENT_MAX);
        let subtitle = match self.filter {
            Filter::Playlists => format!("{}账号创建的歌单", self.library_source.label()),
            Filter::Collected => format!("{}账号收藏的歌单", self.library_source.label()),
            Filter::Recent => format!("最近播放 · {summary}"),
            _ => format!("本机索引的音乐 · {summary}"),
        };
        let signed_in = self.providers.has_cookie(self.library_source);
        let loading = self.library_shelf.as_ref().is_some_and(|shelf| {
            shelf.loading
                && shelf.source == self.library_source
                && shelf.epoch == self.providers.epoch(self.library_source)
        });
        let actions = if shelf {
            h_flex()
                .when(signed_in, |row| {
                    row.child(
                        ui::icon_button(
                            "library-refresh",
                            "icons/refresh-cw.svg",
                            15.0,
                            30.0,
                            false,
                            cx,
                        )
                        .accessibility_label(if loading { "正在刷新" } else { "刷新" })
                        .tooltip(if loading { "正在刷新" } else { "刷新" })
                        .disabled(loading)
                        .on_click(cx.listener(|this, _, _, cx| this.load_library_shelf(cx))),
                    )
                })
                .into_any_element()
        } else if recent {
            ui::push_button("clear-recent", "清空记录", false, cx)
                .tooltip("只清空本机播放记录，不影响曲库与队列")
                .disabled(total == 0)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.library
                        .update(cx, |library, cx| library.clear_recent(cx));
                    this.recent = this.library.read(cx).recent().clone();
                    cx.notify();
                }))
                .into_any_element()
        } else {
            h_flex()
                .flex_wrap()
                .justify_end()
                .gap(px(8.0))
                .child(
                    ui::push_button("play-all", "播放全部", true, cx)
                        .icon(Icon::new(IconName::Play).size(px(13.0)))
                        .disabled(count == 0)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(index) = this.visible_tracks(cx).first().copied() {
                                this.play_track(index, window, cx);
                            }
                        })),
                )
                .child(
                    ui::push_button("enqueue-all", "加入队列", false, cx)
                        .icon(Icon::new(IconName::Plus).size(px(13.0)))
                        .disabled(count == 0)
                        .on_click(cx.listener(|this, _, window, cx| {
                            let tracks = this
                                .visible_tracks(cx)
                                .iter()
                                .map(|index| this.displayed_tracks()[*index].clone())
                                .collect();
                            let result = this
                                .playback
                                .update(cx, |core, cx| core.enqueue(tracks, false, cx));
                            this.acknowledge(result, window, cx);
                        })),
                )
                .child(self.library_sort(cx))
                .child(
                    ui::push_button("import-folder", "添加文件夹", false, cx)
                        .icon(Icon::new(IconName::FolderOpen).size(px(13.0)))
                        .disabled(self.importing)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.import_kind(true, window, cx)),
                        ),
                )
                .child(if self.importing {
                    ui::push_button("cancel-import", "停止导入", false, cx)
                        .loading(true)
                        .tooltip("正在选择或扫描音乐；已有曲库仍可播放")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(cancel) = &this.import_cancel {
                                cancel.store(true, Ordering::Relaxed);
                            }
                            this.message =
                                Some("正在停止导入；文件选择器如仍打开，请关闭它".into());
                            cx.notify();
                        }))
                } else {
                    ui::push_button("import", "添加音乐", false, cx)
                        .icon(Icon::new(IconName::Plus).size(px(13.0)))
                        .on_click(cx.listener(|this, _, window, cx| this.import(window, cx)))
                })
                .into_any_element()
        };
        let body = if shelf {
            self.library_shelf_view(inner, cx)
        } else if count == 0 {
            let (icon, headline, hint) = if recent {
                (
                    "icons/clock-3.svg",
                    "还没有播放记录",
                    "在探索页或本地音乐中播放歌曲后，会记录在这里。",
                )
            } else {
                (
                    "icons/hard-drive.svg",
                    "还没有导入本地音乐",
                    "选择音乐文件夹建立本机索引；移出记录不会删除原文件。",
                )
            };
            empty_state(icon, headline, hint, None, &p).into_any_element()
        } else {
            v_flex()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.column_header(false, cx))
                .child(
                    uniform_list(
                        "tracks",
                        count,
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .map(|row| this.track_row(visible[row], row, cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.tracks_scroll)
                    .flex_1()
                    .h_full(),
                )
                .children(self.locate_button(self.current_row(cx), cx))
                .into_any_element()
        };
        let filter_id = match self.filter {
            Filter::Recent => "recent",
            Filter::Local => "local",
            Filter::Playlists => "playlists",
            Filter::Collected => "collected",
            _ => "library",
        };
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .justify_center()
            .px(px(gutter))
            .child(
                v_flex()
                    .w(px(inner))
                    .min_w_0()
                    .h_full()
                    .pt(px(6.0))
                    .gap(px(14.0))
                    .child(page_title("资料库", Some(subtitle), &p))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .justify_between()
                            .gap(px(12.0))
                            .child(self.library_tabs(cx))
                            .child(actions),
                    )
                    .children(notices)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(body)
                            .with_animation(
                                ElementId::Name(format!("library-tab-{filter_id}").into()),
                                Animation::new(ui::MENU_IN).with_easing(ease_out_quint()),
                                |content, progress| content.opacity(0.4 + 0.6 * progress),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// 曲目列表表头：与行内对齐的列名与分隔线。
    pub(crate) fn column_header(&self, playlists: bool, cx: &App) -> AnyElement {
        let p = ui::palette(cx);
        v_flex()
            .w_full()
            .flex_shrink_0()
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(12.0))
                    .gap(px(12.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.secondary)
                    .child(div().w(px(24.0)).text_right().child("#"))
                    .child(
                        div()
                            .flex_1()
                            .child(if playlists { "歌单" } else { "标题" }),
                    )
                    .when(!playlists, |row| {
                        row.child(div().w(px(44.0)).text_right().child("时长"))
                    }),
            )
            .child(div().h(px(1.0)).bg(p.separator))
            .into_any_element()
    }

    // 歌曲、歌单、搜索结果与账号页共用的列表页。
    fn list_view(
        &self,
        gutter: f32,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.selected_source().is_none() {
            return self.library_view(gutter, width, cx);
        }
        let p = ui::palette(cx);
        let visible = self.visible_tracks(cx);
        let count = visible.len();
        let source = self.selected_source();
        let inner = (width - gutter * 2.0).min(CONTENT_MAX);
        let default_title = match self.filter {
            Filter::Netease => "网易云音乐",
            Filter::Qq => "QQ 音乐",
            _ => "音乐",
        };
        // 首次读取歌单时还没有详情，不能沿用上一页的标题和说明。
        let opening = self.playlist_loading && self.playlist.is_none();
        let title = if self.account_open {
            "音源与账号".to_string()
        } else if opening {
            "正在打开歌单".to_string()
        } else if self.user_playlists_open {
            "我的歌单".to_string()
        } else {
            self.playlist.as_ref().map_or_else(
                || {
                    self.discovery_title
                        .clone()
                        .unwrap_or_else(|| default_title.to_string())
                },
                |page| page.title.clone(),
            )
        };
        let subtitle = if self.account_open || opening {
            None
        } else if let Some(items) = &self.discovery_items {
            Some(format!("{} 张推荐歌单", items.len()))
        } else if self.user_playlists_open {
            Some(format!(
                "{} 张歌单",
                self.user_playlists
                    .as_ref()
                    .map_or(0, |page| page.playlists.len())
            ))
        } else if self.discovery_title.is_some() {
            Some(format!("{count} 首 · 来自{}", default_title))
        } else {
            None
        };
        let message = self
            .message
            .clone()
            .or_else(|| self.playback_state.snapshot.error.clone());
        let storage_notice = self
            .persistence
            .as_ref()
            .and_then(|state| state.read(cx).notice.clone());
        let detail = self
            .playlist
            .as_ref()
            .filter(|_| !self.user_playlists_open && !self.account_open);
        let mut track_actions = (!self.user_playlists_open && !self.account_open && count > 0)
            .then(|| {
                h_flex()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(
                        ui::push_button(
                            "play-all",
                            if self.playlist_incomplete() {
                                "播放已读取的歌曲"
                            } else {
                                "播放全部"
                            },
                            true,
                            cx,
                        )
                        .icon(Icon::new(IconName::Play).size(px(13.0)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(index) = this.visible_tracks(cx).first().copied() {
                                this.play_track(index, window, cx);
                            }
                        })),
                    )
                    .child(
                        ui::push_button("enqueue-all", "加入队列", false, cx)
                            .icon(Icon::new(IconName::Plus).size(px(13.0)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let tracks = this
                                    .visible_tracks(cx)
                                    .iter()
                                    .map(|index| this.displayed_tracks()[*index].clone())
                                    .collect();
                                let result = this
                                    .playback
                                    .update(cx, |core, cx| core.enqueue(tracks, false, cx));
                                this.acknowledge(result, window, cx);
                            })),
                    )
                    .when(self.playlist_loading, |view| {
                        view.child(
                            ui::push_button("cancel-playlist", "停止读取", false, cx)
                                .loading(true)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_sequence += 1;
                                    this.message = Some(
                                        "已停止后续分页，保留已读取歌曲；当前请求结束后可继续读取"
                                            .into(),
                                    );
                                    cx.notify();
                                })),
                        )
                    })
                    .into_any_element()
            });
        let header =
            if let Some(page) = detail {
                // 歌单详情：大封面、标题、来源和作者，操作贴齐信息区底部；矮窗口限制封面高度。
                let edge = (width * 0.2)
                    .clamp(132.0, 220.0)
                    .min((height * 0.26).max(120.0));
                let compact = inner <= 680.0 || height < 700.0;
                v_flex()
                    .flex_shrink_0()
                    .child(
                        h_flex()
                            .items_end()
                            .gap(px(if compact { 16.0 } else { 24.0 }))
                            .child(
                                div()
                                    .rounded(px(12.0))
                                    .shadow(vec![
                                        BoxShadow::new(px(0.0), px(8.0), p.shadow)
                                            .blur_radius(px(24.0))
                                            .spread_radius(px(-8.0)),
                                    ])
                                    .child(self.cover(
                                        page.cover_url.as_deref(),
                                        0x8e8e93,
                                        edge,
                                        12.0,
                                        cx,
                                    )),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(6.0))
                                    // 来源标签贴内容宽度，不拉伸成整行底条。
                                    .child(h_flex().children(
                                        source.map(|source| self.source_badge(source, cx)),
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(if compact { 22.0 } else { 28.0 }))
                                            .line_height(relative(1.2))
                                            .font_weight(FontWeight::BOLD)
                                            .line_clamp(2)
                                            .child(title),
                                    )
                                    .when(!page.creator.is_empty(), |view| {
                                        view.child(
                                            div()
                                                .text_size(px(13.0))
                                                .text_color(p.secondary)
                                                .truncate()
                                                .child(page.creator.clone()),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(p.secondary)
                                            .child(format!("已显示 {count} 首")),
                                    )
                                    .when_some(track_actions.take(), |view, actions| {
                                        view.child(div().mt(px(6.0)).child(actions))
                                    }),
                            ),
                    )
                    .into_any_element()
            } else {
                page_title(title, subtitle, &p)
                    .flex_shrink_0()
                    .into_any_element()
            };
        let body = if let Some(source) = source.filter(|_| self.account_open) {
            div()
                .id("account-scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(self.account_panel(source, cx))
                .into_any_element()
        } else {
            let list = if self.discovery_items.is_some() {
                self.discovery_list(cx)
            } else if self.user_playlists_open {
                self.user_playlist_list(cx)
            } else if count == 0 {
                let (icon, headline, hint) = if self.discovery_loading {
                    ("icons/loader.svg", "正在获取推荐内容…", "")
                } else if self.playlist_loading {
                    ("icons/loader.svg", "正在读取歌单…", "")
                } else if self.playlist.is_some() {
                    (
                        "icons/list-music.svg",
                        "当前没有可显示的曲目",
                        "缺失详情会单独计数；有后续分页时可继续加载",
                    )
                } else if self.discovery_title.is_some() {
                    (
                        "icons/compass.svg",
                        "当前没有可显示的推荐内容",
                        "可返回探索页重新进入，或检查账号状态",
                    )
                } else {
                    (
                        "icons/compass.svg",
                        "当前没有可显示的内容",
                        "可返回探索页重新进入，或到搜索页查找歌曲",
                    )
                };
                empty_state(icon, headline, hint, None, &p).into_any_element()
            } else {
                uniform_list(
                    "tracks",
                    count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|row| this.track_row(visible[row], row, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.tracks_scroll)
                .flex_1()
                .h_full()
                .into_any_element()
            };
            let locate = self.locate_button(self.current_row(cx), cx);
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .gap(px(10.0))
                .when_some(track_actions.take(), |view, actions| view.child(actions))
                .when(
                    count > 0 || self.discovery_items.is_some() || self.user_playlists_open,
                    |view| {
                        view.child(self.column_header(
                            self.user_playlists_open || self.discovery_items.is_some(),
                            cx,
                        ))
                    },
                )
                .child(
                    v_flex()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(list)
                        .children(locate),
                )
                .when(
                    !self.user_playlists_open && self.playlist.is_some(),
                    |view| view.child(self.playlist_footer(cx)),
                )
                .into_any_element()
        };
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .justify_center()
            .px(px(gutter))
            .child(
                v_flex()
                    .w(px(inner))
                    .min_w_0()
                    .h_full()
                    .pt(px(6.0))
                    .gap(px(14.0))
                    .child(header)
                    .when(self.importing, |view| {
                        view.child(
                            notice("正在选择或扫描音乐；已有曲库仍可播放", &p).child(
                                ui::push_button("cancel-import", "停止导入", false, cx)
                                    .h(px(26.0))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(cancel) = &this.import_cancel {
                                            cancel.store(true, Ordering::Relaxed);
                                        }
                                        this.message = Some(
                                            "正在停止导入；文件选择器如仍打开，请关闭它".into(),
                                        );
                                        cx.notify();
                                    })),
                            ),
                        )
                    })
                    .when_some(message, |view, message| view.child(notice(message, &p)))
                    .when_some(storage_notice, |view, message| {
                        view.child(notice(message, &p))
                    })
                    .child(body),
            )
            .into_any_element()
    }

    /// “更多”按钮与锚定在它上方的菜单；菜单延后绘制，浮在相邻内容之上。
    fn more_control(&self, hit: f32, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("more-control")
            .test_support()
            .relative()
            .child(
                ui::icon_button(
                    "more-player",
                    "icons/ellipsis.svg",
                    16.0,
                    hit,
                    self.more_open,
                    cx,
                )
                .accessibility_label("更多播放选项")
                .tooltip("更多播放选项")
                .toggled(self.more_open)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.more_open = !this.more_open;
                    // 按钮不夺焦点；交还主视图，Esc 才是关菜单而不是清空搜索框。
                    window.focus(&this.focus, cx);
                    cx.notify();
                })),
            )
            .when(self.more_open, |control| {
                control.child(
                    deferred(
                        div()
                            .absolute()
                            .right_0()
                            .bottom(px(hit + 6.0))
                            .child(self.player_menu(cx)),
                    )
                    .with_priority(2),
                )
            })
            .into_any_element()
    }

    /// 收起队列时的“接下来播放”预览：当前项之后的若干首，单击即播放该队列位置。
    fn up_next(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let queue = self.playback_state.queue.clone();
        let session = self.playback_state.session;
        let start = self.playback_state.current.map_or(0, |current| current + 1);
        if start >= queue.len() {
            return div()
                .flex_1()
                .pt(px(6.0))
                .text_size(px(12.0))
                .text_color(p.secondary)
                .child(if queue.is_empty() {
                    "从右侧列表选择歌曲，或点“加入队列”"
                } else {
                    "这是队列中的最后一首"
                })
                .into_any_element();
        }
        let mut rows = Vec::new();
        for index in start..queue.len().min(start + 12) {
            let track = &queue[index];
            let play_queue = queue.clone();
            let key = ("upnext", index);
            let hovered = self.home_hover == Some(key);
            rows.push(
                h_flex()
                    .id(key)
                    .relative()
                    .h(px(46.0))
                    .flex_shrink_0()
                    .w_full()
                    .px(px(8.0))
                    .gap(px(10.0))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .active(move |row| row.bg(p.pressed))
                    .on_hover(self.hover_listener(key, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_queue(
                            QueueAction::Play,
                            index,
                            play_queue.clone(),
                            session,
                            window,
                            cx,
                        )
                    }))
                    .child(self.veil(key, 8.0, p.hover, p.pressed))
                    // 序号悬停换成播放三角，与曲目行同一语法：点这一行就播放它。
                    .child(hover_index(
                        (index - start + 1).to_string(),
                        key,
                        hovered,
                        &p,
                    ))
                    .child(self.cover(track.cover_url.as_deref(), track.color, 32.0, 5.0, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(p.text)
                                    .truncate()
                                    .child(track.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.secondary)
                                    .truncate()
                                    .child(track.artist.clone()),
                            ),
                    ),
            );
        }
        v_flex()
            .id("up-next")
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .children(rows)
            .into_any_element()
    }

    /// 听歌台：常驻左侧的玻璃功能层，当前曲、播放控制、音量与队列放在一起。
    /// 收起队列时封面大、只预览接下来几首；展开队列时封面收成一行，队列可编辑与拖动排序。
    fn deck(&self, width: f32, height: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let track = self.current_track();
        let loading = self.playback_state.loading();
        let expanded = self.queue_open;
        let inner = width - 32.0;
        let edge = if expanded {
            48.0
        } else {
            inner.min((height * 0.34).max(120.0))
        };
        let radius = if expanded { 8.0 } else { 14.0 };
        let white: Hsla = rgb(0xffffff).into();
        let cover_key = ("deck-cover", 0);
        let hovered = self.home_hover == Some(cover_key);
        let cover = Button::new("cover-lyrics")
            .custom(ButtonCustomVariant::new(cx))
            .group("card")
            .relative()
            .p_0()
            .size(px(edge))
            .flex_shrink_0()
            .rounded(px(radius))
            .when(!expanded, |cover| {
                cover.shadow(vec![
                    BoxShadow::new(px(0.0), px(10.0), p.shadow)
                        .blur_radius(px(26.0))
                        .spread_radius(px(-10.0)),
                ])
            })
            .on_hover(self.hover_listener(cover_key, cx))
            .child(self.cover(
                track.and_then(|track| track.cover_url.as_deref()),
                track.map_or(0x8e8e93, |track| track.color),
                edge,
                radius,
                cx,
            ))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(radius))
                    .border_1()
                    .border_color(p.separator),
            )
            .when(track.is_some(), |cover| {
                cover.child(
                    v_flex()
                        .absolute()
                        .inset_0()
                        .rounded(px(radius))
                        .items_center()
                        .justify_center()
                        .gap(px(4.0))
                        .bg(p.scrim)
                        .child(ui::glyph("icons/mic-vocal.svg", 18.0).text_color(white))
                        .when(!expanded, |hint| {
                            hint.child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(white)
                                    .child("展开歌词"),
                            )
                        })
                        .with_spring("deck-cover-hint", ui::hover_fade(hovered), |hint, hover| {
                            hint.opacity(hover.clamp(0.0, 1.0))
                        }),
                )
            })
            // 悬停已有“展开歌词”提示，不再叠加 tooltip（同一按钮不能同时注册两种悬停）。
            .accessibility_label("展开歌词")
            .disabled(track.is_none())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_lyrics(window, cx)));
        let title = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(px(if expanded { 13.0 } else { 16.0 }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if track.is_some() { p.text } else { p.secondary })
                    .truncate()
                    .child(
                        track
                            .map_or("未在播放", |track| track.title.as_str())
                            .to_string(),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.secondary)
                    .truncate()
                    .child(if loading {
                        "正在打开音频…".to_string()
                    } else {
                        track.map_or_else(
                            || "选择一首歌开始".to_string(),
                            |track| format!("{} · {}", track.artist, track.source_label()),
                        )
                    }),
            );
        let actions = h_flex().flex_shrink_0().when(track.is_some(), |row| {
            row.child(self.heart_button(cx)).child(
                div()
                    .id("collect-control")
                    .relative()
                    .child(self.collect_button(cx))
                    .when(self.collect_open(), |control| {
                        control.child(
                            deferred(
                                div()
                                    .absolute()
                                    .left(px(-8.0))
                                    .top(px(34.0))
                                    .child(self.collect_menu(cx)),
                            )
                            .with_priority(2),
                        )
                    }),
            )
        });
        let now_playing = if expanded {
            h_flex()
                .w_full()
                .gap(px(10.0))
                .child(cover)
                .child(title)
                .child(actions)
                .into_any_element()
        } else {
            v_flex()
                .w_full()
                .gap(px(14.0))
                .items_center()
                .child(cover)
                .child(h_flex().w_full().gap(px(6.0)).child(title).child(actions))
                .into_any_element()
        };
        let volume = self.playback_state.volume;
        let volume_icon = if volume <= 0.0 {
            "icons/volume-x.svg"
        } else if volume < 0.5 {
            "icons/volume-1.svg"
        } else {
            "icons/volume-2.svg"
        };
        let volume_key = ("volume-zone", 0);
        let volume_hovered = self.home_hover == Some(volume_key);
        let utility = h_flex()
            .w_full()
            .gap(px(4.0))
            .child(
                h_flex()
                    .id("volume-zone")
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.0))
                    .on_hover(self.hover_listener(volume_key, cx))
                    .on_scroll(cx.listener(Self::wheel_volume))
                    .child(
                        ui::swap_icon_button(
                            "mute",
                            volume_icon,
                            16.0,
                            30.0,
                            false,
                            None,
                            ui::Swap::Fade(ElementId::Name(volume_icon.into())),
                            cx,
                        )
                        .accessibility_label(if volume > 0.0 {
                            "静音"
                        } else {
                            "恢复音量"
                        })
                        .tooltip(format!("音量 {}%", (volume * 100.0).round() as u32))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let result = this.playback.update(cx, |core, cx| core.toggle_mute(cx));
                            this.acknowledge(result, window, cx);
                        })),
                    )
                    .child(div().flex_1().min_w_0().child(ui::slider(
                        &self.volume,
                        false,
                        false,
                        "音量",
                        "volume",
                        cx,
                    )))
                    // 悬停音量区时淡入百分比，滚轮或拖动时直接读数；固定列宽，数字变化不挤动滑块。
                    .child(
                        div()
                            .w(px(30.0))
                            .flex_shrink_0()
                            .text_size(px(11.0))
                            .text_right()
                            .text_color(p.secondary)
                            .child(format!("{}%", (volume * 100.0).round() as u32))
                            .with_spring(
                                "volume-readout",
                                ui::hover_fade(volume_hovered),
                                |readout, hover| readout.opacity(hover.clamp(0.0, 1.0)),
                            ),
                    ),
            )
            .child(div().w(px(4.0)))
            .child(
                ui::icon_button(
                    "toggle-lyrics",
                    "icons/mic-vocal.svg",
                    16.0,
                    30.0,
                    self.lyrics_open,
                    cx,
                )
                .accessibility_label("展开歌词")
                .tooltip("歌词")
                .toggled(self.lyrics_open)
                .disabled(track.is_none())
                .on_click(cx.listener(|this, _, window, cx| this.toggle_lyrics(window, cx))),
            )
            .child(self.more_control(30.0, cx));
        let count = self.playback_state.queue.len();
        let queue_header = if expanded && self.queue_clear_confirm {
            // 破坏性动作写明范围；点外部、Esc 或收起队列都算取消。
            let queue = self.playback_state.queue.clone();
            let session = self.playback_state.session;
            h_flex()
                .id("clear-queue-prompt")
                .w_full()
                .h(px(28.0))
                .gap(px(6.0))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.queue_clear_confirm = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.0))
                        .text_color(p.text)
                        .truncate()
                        .child(format!("清空 {count} 首并停止？")),
                )
                .child(
                    ui::push_button("clear-queue-cancel", "取消", false, cx)
                        .h(px(26.0))
                        .px(px(10.0))
                        .text_size(px(12.0))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.queue_clear_confirm = false;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("clear-queue-confirm")
                        .custom(
                            ButtonCustomVariant::new(cx)
                                .color(p.error)
                                .foreground(rgb(0xffffff).into())
                                .hover(p.error.opacity(0.86))
                                .active(p.error.opacity(0.7)),
                        )
                        .bg(p.error)
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(8.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .label("清空")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.queue_clear_confirm = false;
                            this.edit_queue(
                                QueueAction::Clear,
                                0,
                                queue.clone(),
                                session,
                                window,
                                cx,
                            )
                        })),
                )
        } else {
            h_flex()
                .id("queue-header")
                .w_full()
                .gap(px(2.0))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child(if expanded {
                                    "播放队列"
                                } else {
                                    "接下来播放"
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(p.secondary)
                                .child(format!("{count} 首")),
                        ),
                )
                .when(expanded, |row| {
                    row.child(
                        ui::icon_button(
                            "queue-locate",
                            "icons/locate-fixed.svg",
                            14.0,
                            28.0,
                            false,
                            cx,
                        )
                        .accessibility_label("定位到当前播放")
                        .tooltip(shortcuts::hint("定位到当前播放", "L"))
                        .disabled(self.playback_state.current.is_none())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.locate_current(window, cx)),
                        ),
                    )
                    .child(
                        ui::icon_button("clear-queue", "icons/list-x.svg", 15.0, 28.0, false, cx)
                            .accessibility_label("清空队列并停止")
                            .tooltip("清空队列并停止…")
                            .disabled(count == 0)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.queue_clear_confirm = true;
                                window.focus(&this.focus, cx);
                                cx.notify();
                            })),
                    )
                })
                .child(
                    ui::swap_icon_button(
                        "toggle-queue",
                        if expanded {
                            "icons/chevron-down.svg"
                        } else {
                            "icons/list-music.svg"
                        },
                        15.0,
                        28.0,
                        expanded,
                        None,
                        ui::Swap::Fade(ElementId::NamedInteger(
                            "queue-toggle-glyph".into(),
                            expanded as u64,
                        )),
                        cx,
                    )
                    .accessibility_label(format!(
                        "{}播放队列，{count} 首",
                        if expanded { "收起" } else { "展开" }
                    ))
                    .tooltip(if expanded {
                        "收起队列"
                    } else {
                        "展开队列与排序"
                    })
                    .toggled(expanded)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_queue(cx))),
                )
        };
        v_flex()
            .id("deck")
            .test_support()
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .bg(p.deck)
            .border_r_1()
            .border_color(p.separator)
            // 顶部留给系统交通灯与窗口拖动。
            .pt(px(TOOLBAR_HEIGHT))
            .px(px(16.0))
            .pb(px(12.0))
            .gap(px(12.0))
            .child(div().w_full().child(now_playing).with_animation(
                ElementId::Name(format!("deck-now-{expanded}").into()),
                Animation::new(ui::PANEL_IN).with_easing(ease_out_quint()),
                |block, progress| block.opacity(progress),
            ))
            .child(self.progress_line(cx))
            .child(self.transport_controls(false, cx))
            .child(utility)
            .child(div().h(px(1.0)).w_full().flex_shrink_0().bg(p.separator))
            .child(queue_header)
            .child(if expanded {
                self.queue_panel(cx)
            } else {
                self.up_next(cx)
            })
            .into_any_element()
    }

    pub(crate) fn shell(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let viewport = window.viewport_size();
        let (width, height) = (f32::from(viewport.width), f32::from(viewport.height));
        let deck = deck_width(width);
        let main_width = width - deck;
        let home = self.page == Page::Explore
            && self.home
            && !self.account_open
            && self.selected_source().is_some();
        let gutter = content_gutter(main_width);
        let page_key = format!(
            "page-{:?}-{}-{}",
            self.page as u8, self.filter as u8, home as u8
        );
        let notice = self.bar_notice(cx).map(|notice| {
            h_flex()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(20.0))
                .justify_center()
                .child(notice)
        });
        let body = if self.lyrics_open {
            // 歌词页由听歌台向右展开占满窗口；收起后重新投影最新状态，播放核心不受影响。
            self.lyrics_stage(width, height, cx)
        } else {
            let content = if self.page == Page::Search && !self.account_open {
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .pb(px(16.0))
                    .child(self.search_view(gutter, main_width, cx))
                    .into_any_element()
            } else if home {
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .child(self.home_view(main_width, cx))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .pb(px(16.0))
                    .child(self.list_view(gutter, main_width, height, cx))
                    .into_any_element()
            };
            let main = v_flex()
                .id("main")
                .flex_1()
                .min_w_0()
                .h_full()
                .relative()
                .bg(p.content)
                .child(self.toolbar(main_width, cx))
                .child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(content)
                        .with_animation(
                            ElementId::Name(page_key.into()),
                            Animation::new(ui::MENU_IN).with_easing(ease_out_quint()),
                            |content, progress| content.opacity(0.5 + 0.5 * progress),
                        ),
                );
            h_flex()
                .size_full()
                .child(self.deck(deck, height, cx))
                .child(main)
                .into_any_element()
        };
        let root = h_flex()
            .size_full()
            .relative()
            .text_color(p.text)
            .font_family(".AppleSystemUIFont")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                if this.lyrics_open {
                    this.toggle_lyrics(window, cx);
                }
                this.open_search_page(window, cx)
            }))
            // macOS 由系统窗口模糊透出听歌台；实色降级或其他平台由这里提供不透明底。
            .when(p.solid || !cfg!(target_os = "macos"), |root| {
                root.bg(p.deck)
            })
            .child(body)
            .children(notice)
            .children(self.menu_scrim(cx));
        self.with_shortcuts(root, cx).into_any_element()
    }

    fn playback_position(&self, cx: &App) -> Duration {
        if self.playback_state.loading() {
            return Duration::ZERO;
        }
        if self.dragging && self.drag_session == Some(self.playback_state.session) {
            return self
                .playback_state
                .snapshot
                .duration
                .and_then(|duration| {
                    position_at_percent(duration, self.progress.read(cx).value().end())
                })
                .unwrap_or(self.playback_state.snapshot.position);
        }
        self.playback_state.snapshot.position
    }

    // 播放条与歌词页共用：模式、上一首、主播放、下一首；右侧等宽占位让主播放对齐进度条中线。
    fn transport_controls(&self, large: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let loading = self.playback_state.loading();
        let playing = self.playback_state.snapshot.playing && !loading;
        let mode = self.playback_state.mode;
        // 默认顺序/列表循环弱化，随机与单曲循环以强调色表示开启。
        let (mode_icon, lit) = match mode {
            playback::PlaybackMode::Sequential => ("icons/list-end.svg", false),
            playback::PlaybackMode::RepeatAll => ("icons/repeat.svg", false),
            playback::PlaybackMode::RepeatOne => ("icons/repeat-1.svg", true),
            playback::PlaybackMode::Shuffle => ("icons/shuffle.svg", true),
        };
        let play_label = if loading {
            "加载中"
        } else if self.playback_state.snapshot.load_failed {
            "重试播放"
        } else if playing {
            "暂停"
        } else {
            "播放"
        };
        let (play_edge, skip, hit) = if large {
            (44.0, 22.0, 36.0)
        } else {
            (40.0, 18.0, 32.0)
        };
        h_flex()
            .gap(px(if large { 18.0 } else { 10.0 }))
            .justify_center()
            .child(
                ui::swap_icon_button(
                    "playback-mode",
                    mode_icon,
                    15.0,
                    hit,
                    lit,
                    None,
                    ui::Swap::Fade(ElementId::Name(format!("mode-{large}-{mode_icon}").into())),
                    cx,
                )
                .accessibility_label(format!("播放模式：{}", mode.label()))
                .tooltip(format!("{} · 点击切换播放模式", mode.label()))
                .on_click(cx.listener(|this, _, _, cx| {
                    let mode = this.playback_state.mode.next();
                    this.playback.update(cx, |core, cx| core.set_mode(mode, cx));
                })),
            )
            .child(
                ui::icon_button("previous", "glyphs/backward.svg", skip, hit, false, cx)
                    .accessibility_label("上一首")
                    .tooltip(shortcuts::hint("上一首", "←"))
                    .on_click(cx.listener(|this, _, window, cx| this.skip(false, window, cx))),
            )
            .child(
                // 主播放：功能层上的实心圆钮，按下立即加深并轻缩约 4%（外框固定，不推动相邻按钮）；
                // 图标跟随核心播放状态，替换时交叉淡入。
                div()
                    .id(if large {
                        "play-pause-press-stage"
                    } else {
                        "play-pause-press"
                    })
                    .size(px(play_edge))
                    .flex_shrink_0()
                    .when(!loading, |press| {
                        press.active(|press| press.p(px(play_edge * 0.02)))
                    })
                    .child(
                        Button::new("play-pause")
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .color(p.text)
                                    .foreground(p.content)
                                    .hover(p.text.opacity(0.86))
                                    .active(p.text.opacity(0.7)),
                            )
                            .bg(p.text)
                            .p_0()
                            .size_full()
                            .rounded_full()
                            .shadow(vec![
                                BoxShadow::new(px(0.0), px(2.0), p.shadow.opacity(0.6))
                                    .blur_radius(px(8.0))
                                    .spread_radius(px(-2.0)),
                            ])
                            .child(ui::swap_glyph(
                                ui::glyph(
                                    if playing {
                                        "glyphs/pause.svg"
                                    } else {
                                        "glyphs/play.svg"
                                    },
                                    play_edge * 0.48,
                                )
                                .text_color(p.content)
                                // 播放三角视觉重心偏左，向右微移。
                                .when(!playing, |glyph| glyph.ml(px(2.0))),
                                ui::Swap::Fade(ElementId::Name(
                                    format!("play-glyph-{large}-{playing}").into(),
                                )),
                            ))
                            .loading(loading)
                            .disabled(loading)
                            .accessibility_label(play_label)
                            .tooltip(if loading {
                                "正在打开音频…".to_string()
                            } else {
                                format!("{play_label} · 空格")
                            })
                            .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
                    ),
            )
            .child(
                ui::icon_button("next", "glyphs/forward.svg", skip, hit, false, cx)
                    .accessibility_label("下一首")
                    .tooltip(shortcuts::hint("下一首", "→"))
                    .on_click(cx.listener(|this, _, window, cx| this.skip(true, window, cx))),
            )
            .child(div().size(px(hit)).flex_shrink_0())
            .into_any_element()
    }

    // 时间弱化，悬停进度条时提亮；拖动中当前时间高亮，提示松手跳到这里。未知时长禁用 seek。
    fn progress_line(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let loading = self.playback_state.loading();
        let scrubbing = self.dragging && self.drag_session == Some(self.playback_state.session);
        let time = |text: String, lit: bool| {
            div()
                .w(px(40.0))
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_color(if lit { p.text } else { p.secondary })
                .group_hover("progress-line", move |time| time.text_color(p.text))
                .text_center()
                .child(text)
        };
        h_flex()
            .id("progress-line")
            .group("progress-line")
            .w_full()
            .gap(px(8.0))
            .child(time(clock(self.playback_position(cx)), scrubbing))
            .child(div().flex_1().min_w_0().child(ui::slider(
                &self.progress,
                loading || self.playback_state.snapshot.duration.is_none(),
                scrubbing,
                "播放进度",
                "progress",
                cx,
            )))
            .child(time(
                if loading {
                    "—".into()
                } else {
                    self.playback_state
                        .snapshot
                        .duration
                        .map(clock)
                        .unwrap_or_else(|| "—".into())
                },
                false,
            ))
            .into_any_element()
    }

    // 滚轮每格 5%，触控板按像素细调。
    fn wheel_volume(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let step = match event.delta {
            ScrollDelta::Lines(lines) => lines.y.signum() * 0.05,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / 400.0,
        };
        if step == 0.0 {
            return;
        }
        cx.stop_propagation();
        self.set_volume(self.playback_state.volume + step, window, cx);
    }

    /// “更多”菜单：倍速一眼可见、一次选中，不用循环点击；点外部或 Esc 关闭。
    fn player_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let current = self.playback_state.speed;
        let speeds = [0.5_f32, 0.75, 1.0, 1.25, 1.5, 2.0]
            .into_iter()
            .enumerate()
            .map(|(index, speed)| {
                let selected = (speed - current).abs() < 0.001;
                Button::new(("playback-speed", index))
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .color(if selected {
                                p.selection
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .foreground(if selected { p.accent } else { p.text })
                            .hover(if selected { p.selection } else { p.hover })
                            .active(p.pressed),
                    )
                    .when(selected, |chip| chip.bg(p.selection))
                    .flex_1()
                    .min_w_0()
                    .px_0()
                    .h(px(26.0))
                    .rounded(px(6.0))
                    .text_size(px(12.0))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .label(format!("{speed}"))
                    .accessibility_label(format!("{speed} 倍速"))
                    .toggled(selected)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let result = this.playback.update(cx, |core, cx| core.speed(speed, cx));
                        this.acknowledge(result, window, cx);
                    }))
            })
            .collect::<Vec<_>>();
        ui::popover(
            v_flex()
                .id("player-menu")
                .occlude()
                .w(px(240.0))
                .p(px(6.0))
                .gap(px(4.0)),
            &p,
        )
        .child(
            h_flex()
                .px(px(6.0))
                .pt(px(2.0))
                .justify_between()
                .text_size(px(11.0))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.secondary)
                        .child("倍速"),
                )
                .child(div().text_color(p.tertiary).child("会改变音高")),
        )
        .child(h_flex().gap(px(2.0)).children(speeds))
        .child(div().mx(px(6.0)).my(px(2.0)).h(px(1.0)).bg(p.separator))
        .child(
            Button::new("stop-playback")
                .custom(
                    ButtonCustomVariant::new(cx)
                        .foreground(p.text)
                        .hover(p.hover)
                        .active(p.pressed),
                )
                .w_full()
                .h(px(30.0))
                .px(px(6.0))
                .rounded(px(6.0))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.0))
                        .text_size(px(13.0))
                        .child(Icon::new(IconName::Square).size(px(12.0)))
                        .child("停止播放"),
                )
                .accessibility_label("停止播放")
                .tooltip("停止播放或取消加载，保留队列")
                .disabled(self.playback_state.current.is_none())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.more_open = false;
                    this.stop(window, cx);
                })),
        )
        .with_animation(
            "player-menu-in",
            Animation::new(ui::MENU_IN).with_easing(ease_out_quint()),
            |menu, progress| menu.opacity(progress).mt(px(6.0 * (1.0 - progress))),
        )
        .into_any_element()
    }

    /// 专注阅读的歌词页：左侧封面与播放控制，右侧普通歌词；关闭不影响播放核心。
    fn lyrics_stage(&self, width: f32, height: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let track = self.current_track();
        // 矮窗口先为曲目信息和实际播放控件留出空间，再决定封面尺寸。
        let edge = (height * 0.44)
            .min(width * 0.27)
            .min(height - 340.0)
            .clamp(132.0, 400.0);
        let left_padding = (width * 0.05).clamp(32.0, 120.0);
        let gap = (width * 0.04).clamp(28.0, 88.0);
        let cover_column = ((width - left_padding * 2.0) * 0.42 - gap).max(edge);
        let title = track
            .map_or("未在播放", |track| track.title.as_str())
            .to_string();
        let artist = track.map_or("—", |track| track.artist.as_str()).to_string();
        let tint: Hsla = rgb(track.map_or(0x8e8e93, |track| track.color)).into();
        // 歌词页遮挡了根元素的鼠标事件，这里同样在点击后交还焦点。
        self.returns_focus_on_click(v_flex(), cx)
            .id("lyrics-stage")
            .test_support()
            .occlude()
            .size_full()
            .bg(p.content)
            // 曲目色调只做低饱和静态晕染，不重定义交互强调色。
            .child(div().absolute().inset_0().bg(linear_gradient(
                160.0,
                linear_color_stop(tint.opacity(if p.dark { 0.22 } else { 0.14 }), 0.0),
                linear_color_stop(tint.opacity(0.0), 0.7),
            )))
            .child(
                h_flex()
                    .w_full()
                    .h(px(64.0))
                    .flex_shrink_0()
                    .pl(px(84.0))
                    .pr(px(20.0))
                    .pt(px(6.0))
                    .justify_between()
                    .child(
                        ui::icon_button(
                            "hide-lyrics",
                            "icons/chevron-down.svg",
                            18.0,
                            34.0,
                            false,
                            cx,
                        )
                        .accessibility_label("收起歌词")
                        .tooltip("收起歌词")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.toggle_lyrics(window, cx)),
                        ),
                    )
                    .child(
                        ui::icon_button(
                            "lyrics-settings",
                            "icons/settings-2.svg",
                            16.0,
                            34.0,
                            self.lyrics_settings_open,
                            cx,
                        )
                        .accessibility_label("歌词设置")
                        .tooltip("歌词设置：偏移、翻译与音译")
                        .toggled(self.lyrics_settings_open)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.lyrics_settings_open = !this.lyrics_settings_open;
                            cx.notify();
                        })),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .gap(px(gap))
                    .pl(px(left_padding))
                    .pr(px(left_padding * 0.6))
                    .child(
                        v_flex()
                            .w(px(cover_column))
                            .flex_shrink_0()
                            .h_full()
                            .min_h_0()
                            .justify_center()
                            .items_center()
                            .gap(px(14.0))
                            .child(
                                div()
                                    .id("stage-cover")
                                    .test_support()
                                    .size(px(edge))
                                    .flex_shrink_0()
                                    .rounded(px(12.0))
                                    .shadow(vec![
                                        BoxShadow::new(px(0.0), px(16.0), p.shadow)
                                            .blur_radius(px(40.0))
                                            .spread_radius(px(-12.0)),
                                    ])
                                    .child(self.cover(
                                        track.and_then(|track| track.cover_url.as_deref()),
                                        track.map_or(0x8e8e93, |track| track.color),
                                        edge,
                                        12.0,
                                        cx,
                                    )),
                            )
                            // 歌名与进度条和封面同宽，左右边缘对齐。
                            .child(
                                v_flex()
                                    .w(px(edge))
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .w_full()
                                            .text_size(px((width * 0.016)
                                                .min(height * 0.032)
                                                .clamp(18.0, 26.0)))
                                            .font_weight(FontWeight::BOLD)
                                            .truncate()
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .text_color(p.secondary)
                                            .truncate()
                                            .child(artist),
                                    ),
                            )
                            .child(div().w(px(edge)).child(self.progress_line(cx)))
                            .child(self.transport_controls(true, cx))
                            .child(
                                h_flex()
                                    .gap(px(8.0))
                                    .child(
                                        ui::icon_button(
                                            "stage-queue",
                                            "icons/list-music.svg",
                                            16.0,
                                            32.0,
                                            false,
                                            cx,
                                        )
                                        .accessibility_label("收起歌词并展开播放队列")
                                        .tooltip("播放队列")
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.lyrics_open = false;
                                                this.lyrics_sequence += 1;
                                                this.queue_open = true;
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(self.more_control(32.0, cx)),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("now-playing-panel")
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .min_h_0()
                            .pb(px(28.0))
                            .child(self.lyrics_panel(cx)),
                    ),
            )
            .child(div().h(px(40.0)).flex_shrink_0())
            .with_animation(
                "lyrics-in",
                Animation::new(ui::PANEL_IN).with_easing(ease_out_quint()),
                // 从听歌台所在的左侧展开，方向与空间关系一致。
                |stage, progress| stage.opacity(progress).ml(px(-32.0 * (1.0 - progress))),
            )
            .into_any_element()
    }
}
