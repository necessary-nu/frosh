use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use parking_lot::Mutex;

const BASE_UNIX_SECS: i64 = 1_700_000_000;

/// Virtual monotonic clock controlled exclusively by [`super::TestScheduler`].
#[derive(Clone, Debug)]
pub struct TestClock {
    elapsed: Arc<Mutex<Duration>>,
}

impl Default for TestClock {
    fn default() -> Self {
        Self::new()
    }
}

impl TestClock {
    pub fn new() -> Self {
        Self {
            elapsed: Arc::new(Mutex::new(Duration::ZERO)),
        }
    }

    pub fn now(&self) -> Duration {
        *self.elapsed.lock()
    }

    /// Virtual Unix timestamp in seconds, anchored at a deterministic epoch.
    pub fn unix_secs(&self) -> i64 {
        BASE_UNIX_SECS.saturating_add(self.now().as_secs() as i64)
    }

    pub(crate) fn set(&self, target: Duration) {
        let mut guard = self.elapsed.lock();
        if target > *guard {
            *guard = target;
        }
    }
}

pub(crate) struct TimerEntry {
    pub(crate) deadline: Duration,
    pub(crate) waker: Mutex<Option<Waker>>,
    pub(crate) fired: AtomicBool,
}

/// Future returned by [`super::TestExecutor::timer`] and [`super::TestScheduler::timer`].
pub struct Timer {
    pub(crate) entry: Arc<TimerEntry>,
    pub(crate) clock: TestClock,
}

impl Future for Timer {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.entry.fired.load(Ordering::Acquire) || self.clock.now() >= self.entry.deadline {
            self.entry.fired.store(true, Ordering::Release);
            return Poll::Ready(());
        }
        *self.entry.waker.lock() = Some(cx.waker().clone());
        Poll::Pending
    }
}

pub(crate) struct YieldNow {
    pub(crate) yielded: bool,
}

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.yielded {
            Poll::Ready(())
        } else {
            self.yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}
