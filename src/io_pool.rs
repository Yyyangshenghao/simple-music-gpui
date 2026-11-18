//! 平台网络请求专用的有界线程池。请求是阻塞 IO，放在 GPUI 后台执行器上会占住它的线程
//! （Linux/Windows 为按核数固定的线程池），本地存档、登录文件与导入任务随之排队。
//! 已开始的请求无法中途打断；等待方放弃时立即释放排队中的请求和唤醒句柄。
use std::{
    any::Any,
    collections::VecDeque,
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    pin::Pin,
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll, Waker},
};

// 封面最多并发 4 个，其余线程留给搜索、歌词等用户操作。
#[cfg(not(test))]
const THREADS: usize = 8;
const MAX_QUEUED: usize = 32;
pub(crate) const BUSY: &str = "网络请求过多，请稍后重试";

type Job = Box<dyn FnOnce() + Send>;

struct Slot<T> {
    result: Option<Result<T, Box<dyn Any + Send>>>,
    waker: Option<Waker>,
    abandoned: bool,
}

/// 等待线程池中的一次请求；丢弃即放弃结果。
pub struct IoTask<T> {
    slot: Option<Arc<Mutex<Slot<T>>>>,
    queued: Option<(Weak<Queue>, u64)>,
}

impl<T> Future for IoTask<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let Some(slot) = &self.slot else {
            return Poll::Pending;
        };
        let result = {
            let mut slot = slot.lock().unwrap();
            let result = slot.result.take();
            if result.is_none() {
                slot.waker = Some(cx.waker().clone());
            }
            result
        };
        match result {
            Some(Ok(value)) => Poll::Ready(value),
            // 与原先在后台执行器上运行一致：请求内部的崩溃交给等待方。
            Some(Err(panic)) => resume_unwind(panic),
            None => Poll::Pending,
        }
    }
}

impl<T> Drop for IoTask<T> {
    fn drop(&mut self) {
        let Some(slot) = &self.slot else { return };
        let abandoned = {
            let mut slot = slot.lock().unwrap();
            slot.abandoned = true;
            (slot.result.take(), slot.waker.take())
        };
        drop(abandoned);
        if let Some((queue, id)) = self.queued.take()
            && let Some(queue) = queue.upgrade()
        {
            let job = {
                let mut state = queue.state.lock().unwrap();
                state
                    .jobs
                    .iter()
                    .position(|(queued_id, _)| *queued_id == id)
                    .and_then(|index| state.jobs.remove(index))
            };
            drop(job);
        }
    }
}

#[derive(Default)]
struct QueueState {
    jobs: VecDeque<(u64, Job)>,
    closed: bool,
}

#[derive(Default)]
struct Queue {
    state: Mutex<QueueState>,
    ready: Condvar,
}

impl Queue {
    fn next(&self) -> Option<Job> {
        let state = self.state.lock().unwrap();
        let mut state = self
            .ready
            .wait_while(state, |state| state.jobs.is_empty() && !state.closed)
            .unwrap();
        state.jobs.pop_front().map(|(_, job)| job)
    }

    fn push(&self, id: u64, job: Job) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.jobs.len() == MAX_QUEUED {
            return false;
        }
        state.jobs.push_back((id, job));
        self.ready.notify_one();
        true
    }
}

struct Pool {
    queue: Arc<Queue>,
    next_id: AtomicU64,
}

impl Pool {
    fn new(threads: usize) -> Self {
        let queue = Arc::new(Queue::default());
        for index in 0..threads {
            let queue = queue.clone();
            std::thread::Builder::new()
                .name(format!("music-io-{index}"))
                .spawn(move || {
                    while let Some(job) = queue.next() {
                        job();
                    }
                })
                .expect("无法创建网络工作线程");
        }
        Self {
            queue,
            next_id: AtomicU64::new(0),
        }
    }

    fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
        rejected: impl FnOnce() -> T,
    ) -> IoTask<T> {
        let slot = Arc::new(Mutex::new(Slot {
            result: None,
            waker: None,
            abandoned: false,
        }));
        let shared = slot.clone();
        let job: Job = Box::new(move || {
            if shared.lock().unwrap().abandoned {
                return;
            }
            let result = catch_unwind(AssertUnwindSafe(job));
            let waker = {
                let mut slot = shared.lock().unwrap();
                if slot.abandoned {
                    return;
                }
                slot.result = Some(result);
                slot.waker.take()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        });
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let queued = if self.queue.push(id, job) {
            Some((Arc::downgrade(&self.queue), id))
        } else {
            let result = rejected();
            slot.lock().unwrap().result = Some(Ok(result));
            None
        };
        IoTask {
            slot: Some(slot),
            queued,
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.queue.state.lock().unwrap().closed = true;
        self.queue.ready.notify_all();
    }
}

/// 网络请求拥堵时也走调用方正常的错误回执，避免把界面线程阻塞在入队上。
pub fn run<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> IoTask<Result<T, String>> {
    run_or(job, || Err(BUSY.into()))
}

#[cfg(not(test))]
pub fn run_or<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
    rejected: impl FnOnce() -> T,
) -> IoTask<T> {
    static POOL: std::sync::OnceLock<Pool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| Pool::new(THREADS)).run(job, rejected)
}

/// 默认测试不联网：请求不执行，等待方保持未完成，界面用例直接注入回执。
#[cfg(test)]
pub fn run_or<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
    _rejected: impl FnOnce() -> T,
) -> IoTask<T> {
    drop(job);
    IoTask {
        slot: None,
        queued: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_QUEUED, Pool};
    use std::{
        future::Future,
        pin::pin,
        sync::{
            Arc, Barrier,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        task::{Context, Poll, Wake, Waker},
        thread::Thread,
        time::Duration,
    };

    struct Unpark(Thread);

    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    fn unexpected_rejection<T>() -> T {
        panic!("测试请求不应被拒绝")
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let mut context = Context::from_waker(&waker);
        let mut future = pin!(future);
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
                return value;
            }
            std::thread::park_timeout(Duration::from_millis(50));
        }
    }

    #[test]
    fn jobs_beyond_the_thread_count_queue_and_all_finish() {
        let pool = Pool::new(2);
        // 前两个请求占住全部线程，后续请求排队，放行后全部完成。
        let gate = Arc::new(Barrier::new(3));
        let tasks: Vec<_> = (0..6)
            .map(|index| {
                let gate = gate.clone();
                pool.run(
                    move || {
                        if index < 2 {
                            gate.wait();
                        }
                        index
                    },
                    unexpected_rejection,
                )
            })
            .collect();
        gate.wait();
        let results: Vec<_> = tasks.into_iter().map(block_on).collect();
        assert_eq!(results, (0..6).collect::<Vec<_>>());
    }

    #[test]
    fn abandoned_jobs_are_skipped_and_panics_reach_the_waiter() {
        let pool = Pool::new(1);
        let gate = Arc::new(Barrier::new(2));
        let busy = pool.run(
            {
                let gate = gate.clone();
                move || gate.wait()
            },
            unexpected_rejection,
        );
        let ran = Arc::new(AtomicUsize::new(0));
        let abandoned = pool.run(
            {
                let ran = ran.clone();
                move || ran.fetch_add(1, Ordering::SeqCst)
            },
            unexpected_rejection,
        );
        drop(abandoned);
        gate.wait();
        block_on(busy);
        let panicked = pool.run(|| -> usize { panic!("请求崩溃") }, unexpected_rejection);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| block_on(panicked)));
        assert!(caught.is_err());
        assert_eq!(
            block_on(pool.run(|| 7, unexpected_rejection)),
            7,
            "崩溃后线程仍可用"
        );
        assert_eq!(ran.load(Ordering::SeqCst), 0, "放弃的请求不执行");
    }

    #[test]
    fn saturated_pool_rejects_excess_work_and_cancellation_releases_captures() {
        let pool = Pool::new(1);
        let (started, worker_started) = mpsc::channel();
        let (release, worker_wait) = mpsc::channel();
        let busy = pool.run(
            move || {
                started.send(()).unwrap();
                let _ = worker_wait.recv();
            },
            unexpected_rejection,
        );
        worker_started.recv_timeout(Duration::from_secs(2)).unwrap();

        let payload = Arc::new(vec![0_u8; 1024]);
        let mut queued: Vec<_> = (0..MAX_QUEUED)
            .map(|index| {
                let retained = payload.clone();
                pool.run(move || (index, retained), unexpected_rejection)
            })
            .collect();
        assert_eq!(Arc::strong_count(&payload), MAX_QUEUED + 1);

        let excess = payload.clone();
        assert_eq!(
            block_on(pool.run(move || Ok(excess), || Err("busy"))),
            Err("busy")
        );
        assert_eq!(Arc::strong_count(&payload), MAX_QUEUED + 1);

        let mut cancelled = queued.pop().unwrap();
        let waiter = Arc::new(Unpark(std::thread::current()));
        let waker = Waker::from(waiter.clone());
        let mut context = Context::from_waker(&waker);
        assert!(
            std::pin::Pin::new(&mut cancelled)
                .poll(&mut context)
                .is_pending()
        );
        assert_eq!(Arc::strong_count(&waiter), 3);
        drop(cancelled);
        assert_eq!(Arc::strong_count(&payload), MAX_QUEUED);
        assert_eq!(Arc::strong_count(&waiter), 2);
        let replacement = pool.run(|| MAX_QUEUED, unexpected_rejection);

        release.send(()).unwrap();
        block_on(busy);
        for (index, task) in queued.into_iter().enumerate() {
            assert_eq!(block_on(task).0, index);
        }
        assert_eq!(block_on(replacement), MAX_QUEUED);
        assert_eq!(Arc::strong_count(&payload), 1);
    }
}
