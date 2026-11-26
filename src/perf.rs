// 应用内性能监控浮层：默认关闭；关闭时不建监视器、不起定时器、不在渲染树中插入节点。
// 帧耗时取主视图 render 开始到浮层末尾节点 paint 的间隔，覆盖构建/布局/绘制，
// 不含 GPU 提交与呈现；CPU 以单个逻辑核为 100%，含音频与后台线程。

use gpui_kit::component::v_flex;
use gpui_kit::{prelude::*, *};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

/// 60Hz 单帧预算。
const FRAME_BUDGET: Duration = Duration::from_micros(16_667);
/// 与性能文档一致，超过 50ms 记为明显停顿。
const STALL: Duration = Duration::from_millis(50);
/// 单个采样周期最多保留的帧耗时，防止异常高刷时无界增长。
const MAX_FRAMES: usize = 1024;

pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// 应用级开关；`SIMPLE_MUSIC_PERF=1` 启动时直接打开。
pub struct Switch(pub bool);

impl Global for Switch {}

impl Switch {
    pub fn from_env() -> Self {
        Self(std::env::var_os("SIMPLE_MUSIC_PERF").is_some_and(|value| value == "1"))
    }
}

pub fn enabled(cx: &App) -> bool {
    cx.try_global::<Switch>().is_some_and(|switch| switch.0)
}

pub fn toggle(cx: &mut App) {
    let next = !enabled(cx);
    cx.set_global(Switch(next));
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub frames_per_sec: Option<f32>,
    pub work_p50: Option<Duration>,
    pub work_p95: Option<Duration>,
    pub work_max: Option<Duration>,
    pub over_budget: usize,
    pub stalls: u64,
    pub cpu_percent: Option<f32>,
    pub memory_bytes: Option<u64>,
}

pub struct Monitor {
    frame_start: Option<Instant>,
    works: Vec<Duration>,
    period_start: Instant,
    stalls: u64,
    cpu: Option<(Instant, Duration)>,
    snapshot: Snapshot,
}

impl Monitor {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            frame_start: None,
            works: Vec::new(),
            period_start: now,
            stalls: 0,
            cpu: cpu_time().map(|cpu| (now, cpu)),
            snapshot: Snapshot {
                memory_bytes: memory_footprint(),
                ..Snapshot::default()
            },
        }
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn begin_frame(&mut self) {
        self.frame_start = Some(Instant::now());
    }

    pub fn end_frame(&mut self) {
        if let Some(start) = self.frame_start.take() {
            self.record(start.elapsed());
        }
    }

    fn record(&mut self, work: Duration) {
        if work > STALL {
            self.stalls += 1;
        }
        if self.works.len() < MAX_FRAMES {
            self.works.push(work);
        }
    }

    /// 结算一个采样周期；返回后开始下一周期。
    pub fn sample(&mut self) {
        let now = Instant::now();
        let cpu = cpu_time();
        let cpu_percent = match (self.cpu, cpu) {
            (Some((then, before)), Some(after)) => {
                cpu_percent(after.saturating_sub(before), now - then)
            }
            _ => None,
        };
        self.cpu = cpu.map(|cpu| (now, cpu));
        self.snapshot = summarize(
            &mut self.works,
            now - self.period_start,
            self.stalls,
            cpu_percent,
            memory_footprint(),
        );
        self.works.clear();
        self.period_start = now;
    }
}

fn summarize(
    works: &mut [Duration],
    elapsed: Duration,
    stalls: u64,
    cpu_percent: Option<f32>,
    memory_bytes: Option<u64>,
) -> Snapshot {
    works.sort_unstable();
    let frames_per_sec = (!elapsed.is_zero()).then(|| works.len() as f32 / elapsed.as_secs_f32());
    Snapshot {
        frames_per_sec,
        work_p50: percentile(works, 50),
        work_p95: percentile(works, 95),
        work_max: works.last().copied(),
        over_budget: works.iter().filter(|work| **work > FRAME_BUDGET).count(),
        stalls,
        cpu_percent,
        memory_bytes,
    }
}

/// 最近秩百分位，输入需已升序。
fn percentile(sorted: &[Duration], percent: usize) -> Option<Duration> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (sorted.len() * percent).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

fn cpu_percent(cpu: Duration, wall: Duration) -> Option<f32> {
    (!wall.is_zero()).then(|| cpu.as_secs_f32() / wall.as_secs_f32() * 100.0)
}

/// 本进程全部线程累计的用户态与内核态 CPU 时间。
#[cfg(unix)]
fn cpu_time() -> Option<Duration> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: getrusage 只写入调用方提供的结构体，返回非 0 表示失败。
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return None;
    }
    let usage = unsafe { usage.assume_init() };
    let micros = |time: libc::timeval| {
        Duration::from_secs(time.tv_sec.max(0) as u64)
            + Duration::from_micros(time.tv_usec.max(0) as u64)
    };
    Some(micros(usage.ru_utime) + micros(usage.ru_stime))
}

#[cfg(not(unix))]
fn cpu_time() -> Option<Duration> {
    None
}

/// macOS 内存主口径 physical footprint；其他平台尚未接入。
#[cfg(target_os = "macos")]
fn memory_footprint() -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: RUSAGE_INFO_V2 对应 rusage_info_v2，内核只写入该结构体。
    let status = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast::<libc::rusage_info_t>(),
        )
    };
    (status == 0).then(|| unsafe { info.assume_init() }.ri_phys_footprint)
}

#[cfg(not(target_os = "macos"))]
fn memory_footprint() -> Option<u64> {
    None
}

fn build_label() -> &'static str {
    if cfg!(debug_assertions) {
        "调试构建（未优化）"
    } else {
        "发布构建"
    }
}

fn millis(value: Option<Duration>) -> String {
    value.map_or("—".into(), |value| {
        format!("{:.1}", value.as_secs_f64() * 1000.0)
    })
}

fn lines(snapshot: &Snapshot) -> [String; 4] {
    let fps = snapshot
        .frames_per_sec
        .map_or("—".into(), |fps| format!("{fps:.0}"));
    let cpu = snapshot
        .cpu_percent
        .map_or("—".into(), |cpu| format!("{cpu:.1}%"));
    let memory = snapshot.memory_bytes.map_or("—".into(), |bytes| {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    });
    [
        format!("帧 {fps}/s  CPU {cpu}  内存 {memory}"),
        format!(
            "帧耗时 P50 {}  P95 {}  最大 {} ms",
            millis(snapshot.work_p50),
            millis(snapshot.work_p95),
            millis(snapshot.work_max)
        ),
        format!(
            "本秒超 16.7ms {} 帧  累计超 50ms {} 帧",
            snapshot.over_budget, snapshot.stalls
        ),
        "静止时约 1 帧/s 为浮层自身刷新 · ⌘⌥⇧M 关闭".into(),
    ]
}

/// 浮层与帧末标记；标记须作为根节点最后一个子元素，使其 paint 晚于界面主体。
pub fn overlay(monitor: &Rc<RefCell<Monitor>>, palette: &crate::ui::Palette) -> [AnyElement; 2] {
    let [summary, frames, stalls, hint] = lines(monitor.borrow().snapshot());
    let secondary = if palette.frosted {
        palette.secondary
    } else {
        rgb(0xa0a0a6).into()
    };
    let panel = v_flex()
        .absolute()
        .top(px(56.0))
        .right(px(16.0))
        .gap(px(2.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(rgb(0x303033))
        .bg(rgba(0x0c0c0ce6))
        .font_family("Menlo")
        .text_size(px(11.0))
        .text_color(rgb(0xebebeb))
        .when(palette.frosted, |panel| {
            crate::ui::popover(panel, palette).text_color(palette.text)
        })
        .child(div().text_color(secondary).child(build_label()))
        .child(summary)
        .child(frames)
        .child(stalls)
        .child(div().text_color(secondary).child(hint))
        .into_any_element();
    let monitor = monitor.clone();
    let marker = canvas(
        |_, _, _| (),
        move |_, _, _, _| monitor.borrow_mut().end_frame(),
    )
    .absolute()
    .size_0()
    .into_any_element();
    [panel, marker]
}

#[cfg(test)]
mod tests {
    use super::{
        Duration, Monitor, cpu_percent, cpu_time, lines, memory_footprint, percentile, summarize,
    };

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn percentile_uses_nearest_rank() {
        let sorted: Vec<_> = (1..=20).map(ms).collect();
        assert_eq!(percentile(&sorted, 50), Some(ms(10)));
        assert_eq!(percentile(&sorted, 95), Some(ms(19)));
        assert_eq!(percentile(&sorted[..1], 95), Some(ms(1)));
        assert_eq!(percentile(&[], 50), None);
    }

    #[test]
    fn summary_counts_budget_and_rate() {
        let mut works = vec![ms(20), ms(4), ms(60), ms(8)];
        let snapshot = summarize(&mut works, ms(2000), 1, Some(12.5), Some(1));
        assert_eq!(snapshot.frames_per_sec, Some(2.0));
        assert_eq!(snapshot.work_p50, Some(ms(8)));
        assert_eq!(snapshot.work_max, Some(ms(60)));
        assert_eq!(snapshot.over_budget, 2);
        assert_eq!(snapshot.stalls, 1);
    }

    #[test]
    fn idle_period_has_no_frame_statistics() {
        let snapshot = summarize(&mut [], ms(1000), 0, None, None);
        assert_eq!(snapshot.frames_per_sec, Some(0.0));
        assert_eq!(snapshot.work_p95, None);
        assert!(lines(&snapshot)[1].contains('—'));
    }

    #[test]
    fn monitor_records_frames_and_stalls() {
        let mut monitor = Monitor::new();
        monitor.end_frame();
        monitor.record(ms(70));
        monitor.begin_frame();
        monitor.end_frame();
        monitor.sample();
        assert_eq!(monitor.snapshot().stalls, 1);
        assert!(monitor.snapshot().work_max >= Some(ms(70)));
        assert!(monitor.works.is_empty());
    }

    #[test]
    fn cpu_percent_is_per_logical_core() {
        assert_eq!(cpu_percent(ms(500), ms(1000)), Some(50.0));
        assert_eq!(cpu_percent(ms(1500), ms(1000)), Some(150.0));
        assert_eq!(cpu_percent(ms(1), Duration::ZERO), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn process_counters_are_readable() {
        assert!(cpu_time().is_some());
        assert!(memory_footprint().is_some_and(|bytes| bytes > 0));
    }
}
