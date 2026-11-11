//! 平台网络请求专用的有界线程池。请求是阻塞 IO，放在 GPUI 后台执行器上会占住它的线程
//! （Linux/Windows 为按核数固定的线程池），本地存档、登录文件与导入任务随之排队。
//! 已开始的请求无法中途打断；等待方放弃后，尚未开始的请求直接跳过。
use std::{
    any::Any,
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    pin::Pin,
    sync::{Arc, Mutex, mpsc},
    task::{Context, Poll, Waker},
};

// 封面最多并发 4 个，其余线程留给搜索、歌词等用户操作。
#[cfg(not(test))]
const THREADS: usize = 8;

type Job = Box<dyn FnOnce() + Send>;

struct Slot<T> {
    result: Option<Result<T, Box<dyn Any + Send>>>,
    waker: Option<Waker>,
    abandoned: bool,
}

/// 等待线程池中的一次请求；丢弃即放弃结果。
pub struct IoTask<T> {
    slot: Option<Arc<Mutex<Slot<T>>>>,
}

impl<T> Future for IoTask<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let Some(slot) = &self.slot else {
            return Poll::Pending;
        };
        let mut slot = slot.lock().unwrap();
        match slot.result.take() {
            Some(Ok(value)) => Poll::Ready(value),
            // 与原先在后台执行器上运行一致：请求内部的崩溃交给等待方。
            Some(Err(panic)) => resume_unwind(panic),
            None => {
                slot.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

impl<T> Drop for IoTask<T> {
    fn drop(&mut self) {
        if let Some(slot) = &self.slot
            && let Ok(mut slot) = slot.lock()
        {
            slot.abandoned = true;
        }
    }
}

struct Pool {
    jobs: mpsc::Sender<Job>,
}

impl Pool {
    fn new(threads: usize) -> Self {
        let (jobs, receiver) = mpsc::channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        for index in 0..threads {
            let receiver = receiver.clone();
            std::thread::Builder::new()
                .name(format!("music-io-{index}"))
                .spawn(move || {
                    loop {
                        let job = receiver.lock().unwrap().recv();
                        match job {
                            Ok(job) => job(),
                            Err(_) => break,
                        }
                    }
                })
                .expect("无法创建网络工作线程");
        }
        Self { jobs }
    }

    fn run<T: Send + 'static>(&self, job: impl FnOnce() -> T + Send + 'static) -> IoTask<T> {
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
            let mut slot = shared.lock().unwrap();
            slot.result = Some(result);
            if let Some(waker) = slot.waker.take() {
                waker.wake();
            }
        });
        // 工作线程常驻，发送只会在进程退出时失败；那时没有等待方需要结果。
        let _ = self.jobs.send(job);
        IoTask { slot: Some(slot) }
    }
}

/// 在网络线程池中执行阻塞请求。
#[cfg(not(test))]
pub fn run<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> IoTask<T> {
    static POOL: std::sync::OnceLock<Pool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| Pool::new(THREADS)).run(job)
}

/// 默认测试不联网：请求不执行，等待方保持未完成，界面用例直接注入回执。
#[cfg(test)]
pub fn run<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> IoTask<T> {
    drop(job);
    IoTask { slot: None }
}

#[cfg(test)]
mod tests {
    use super::Pool;
    use std::{
        future::Future,
        pin::pin,
        sync::{
            Arc, Barrier,
            atomic::{AtomicUsize, Ordering},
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
                pool.run(move || {
                    if index < 2 {
                        gate.wait();
                    }
                    index
                })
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
        let busy = pool.run({
            let gate = gate.clone();
            move || gate.wait()
        });
        let ran = Arc::new(AtomicUsize::new(0));
        let abandoned = pool.run({
            let ran = ran.clone();
            move || ran.fetch_add(1, Ordering::SeqCst)
        });
        drop(abandoned);
        gate.wait();
        block_on(busy);
        let panicked = pool.run(|| -> usize { panic!("请求崩溃") });
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| block_on(panicked)));
        assert!(caught.is_err());
        assert_eq!(block_on(pool.run(|| 7)), 7, "崩溃后线程仍可用");
        assert_eq!(ran.load(Ordering::SeqCst), 0, "放弃的请求不执行");
    }
}
