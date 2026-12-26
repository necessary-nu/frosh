use std::any::Any;
use std::backtrace::Backtrace;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fmt::Write as _;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::Duration;

use parking_lot::Mutex;
use rand::rngs::StdRng;
use rand::{Rng as _, SeedableRng as _};

use crate::clock::{TestClock, Timer, TimerEntry, YieldNow};

const PENDING_TRACES_VAR: &str = "PENDING_TRACES";

fn pending_traces_from_env() -> bool {
    env::var(PENDING_TRACES_VAR)
        .ok()
        .is_some_and(|val| matches!(val.as_str(), "1" | "true" | "TRUE"))
}

enum TaskOutcome<R> {
    Pending(Option<Waker>),
    Ready(Option<R>),
    Panicked(Option<Box<dyn Any + Send + 'static>>),
}

struct TaskRecord {
    name: String,
    spawn_trace: Option<Backtrace>,
    cancelled: Arc<AtomicBool>,
    queued: Arc<AtomicBool>,
    completed: Arc<AtomicBool>,
}

type BoxSendFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
type BoxLocalFuture = Pin<Box<dyn Future<Output = ()> + 'static>>;

struct SharedState {
    next_id: AtomicU64,
    ready: Vec<u64>,
    records: BTreeMap<u64, TaskRecord>,
    bg_futures: HashMap<u64, Mutex<Option<BoxSendFuture>>>,
    timers: BTreeMap<(Duration, u64), Arc<TimerEntry>>,
    allow_parking: bool,
    capture_pending_traces: bool,
    unparked: bool,
    thread: Thread,
}

impl SharedState {
    fn new(capture_pending_traces: bool) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            ready: Vec::new(),
            records: BTreeMap::new(),
            bg_futures: HashMap::new(),
            timers: BTreeMap::new(),
            allow_parking: false,
            capture_pending_traces,
            unparked: false,
            thread: thread::current(),
        }
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn enqueue(&mut self, id: u64) {
        if let Some(rec) = self.records.get(&id)
            && !rec.completed.load(Ordering::Acquire)
            && !rec.cancelled.load(Ordering::Acquire)
            && !rec.queued.swap(true, Ordering::AcqRel)
        {
            self.ready.push(id);
            self.unparked = true;
            self.thread.unpark();
        }
    }

    fn remove_task(&mut self, id: u64) {
        self.records.remove(&id);
        self.bg_futures.remove(&id);
        self.ready.retain(|&queued| queued != id);
    }

    fn pending_report(&self) -> Option<String> {
        let mut pending: Vec<(&u64, &TaskRecord)> = self
            .records
            .iter()
            .filter(|(_, rec)| {
                !rec.completed.load(Ordering::Acquire) && !rec.cancelled.load(Ordering::Acquire)
            })
            .collect();
        if pending.is_empty() {
            return None;
        }
        pending.sort_by_key(|(id, _)| **id);

        let mut report = String::from("Parking forbidden: unfinished pending task(s):\n");
        for (id, rec) in pending {
            let _ = writeln!(report, "  - task #{id}: {}", rec.name);
            if let Some(trace) = &rec.spawn_trace {
                let _ = writeln!(report, "{trace}");
            }
        }
        if !self.capture_pending_traces {
            let _ = write!(
                report,
                "Re-run with {PENDING_TRACES_VAR}=1 to capture spawn backtraces."
            );
        }
        Some(report)
    }
}

struct TaskWaker {
    id: u64,
    state: Arc<Mutex<SharedState>>,
}

impl Wake for TaskWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.state.lock().enqueue(self.id);
    }
}

struct RootWaker {
    awoken: Arc<AtomicBool>,
    state: Arc<Mutex<SharedState>>,
}

impl Wake for RootWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.awoken.store(true, Ordering::Release);
        let mut guard = self.state.lock();
        guard.unparked = true;
        guard.thread.unpark();
    }
}

/// Handle to a task spawned on [`TestScheduler`] or [`TestExecutor`].
///
/// Dropping a `Task` cancels it unless [`Task::detach`] was called.
pub struct Task<R> {
    id: u64,
    outcome: Arc<Mutex<TaskOutcome<R>>>,
    cancelled: Arc<AtomicBool>,
    detached: bool,
    state: Arc<Mutex<SharedState>>,
}

impl<R> Task<R> {
    /// Lets the task keep running after the handle is dropped.
    pub fn detach(mut self) {
        self.detached = true;
    }
}

impl<R> Drop for Task<R> {
    fn drop(&mut self) {
        if !self.detached {
            self.cancelled.store(true, Ordering::Release);
            let mut state = self.state.lock();
            state.remove_task(self.id);
        }
    }
}

impl<R> Future for Task<R> {
    type Output = R;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<R> {
        let mut outcome = self.outcome.lock();
        match &mut *outcome {
            TaskOutcome::Ready(val) => match val.take() {
                Some(v) => Poll::Ready(v),
                None => panic!("Task polled after completion"),
            },
            TaskOutcome::Panicked(payload) => match payload.take() {
                Some(p) => resume_unwind(p),
                None => panic!("Task polled after panic"),
            },
            TaskOutcome::Pending(waker) => {
                *waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

/// Deterministic, seed-controlled task scheduler and virtual clock modeled on
/// GPUI's `TestScheduler`.
// [spec:frosh:def:testing.engine]
// [spec:frosh:req:testing.scheduler]
#[derive(Clone)]
pub struct TestScheduler {
    seed: u64,
    clock: TestClock,
    rng: Arc<Mutex<StdRng>>,
    state: Arc<Mutex<SharedState>>,
    local_futures: Rc<RefCell<HashMap<u64, BoxLocalFuture>>>,
}

impl TestScheduler {
    pub fn new(seed: u64) -> Self {
        Self::with_pending_traces(seed, pending_traces_from_env())
    }

    pub fn with_pending_traces(seed: u64, capture_pending_traces: bool) -> Self {
        Self {
            seed,
            clock: TestClock::new(),
            rng: Arc::new(Mutex::new(StdRng::seed_from_u64(seed))),
            state: Arc::new(Mutex::new(SharedState::new(capture_pending_traces))),
            local_futures: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    pub fn clock(&self) -> &TestClock {
        &self.clock
    }

    pub fn now(&self) -> Duration {
        self.clock.now()
    }

    /// Creates a deterministic `StdRng` derived from this scheduler's seed.
    pub fn rng(&self) -> StdRng {
        let derived: u64 = self.rng.lock().random();
        StdRng::seed_from_u64(derived)
    }

    pub fn executor(&self) -> TestExecutor {
        TestExecutor {
            clock: self.clock.clone(),
            state: Arc::clone(&self.state),
        }
    }

    /// Permits parking and unfinished pending work on teardown or `block_on`.
    pub fn allow_parking(&self) {
        self.state.lock().allow_parking = true;
    }

    /// Forbids parking and unfinished pending work (the default).
    pub fn forbid_parking(&self) {
        self.state.lock().allow_parking = false;
    }

    pub fn is_parking_allowed(&self) -> bool {
        self.state.lock().allow_parking
    }

    /// Returns a future that resolves after `duration` of virtual clock time.
    pub fn timer(&self, duration: Duration) -> Timer {
        self.executor().timer(duration)
    }

    /// Yields once to the scheduler so other ready tasks may interleave.
    pub async fn yield_now(&self) {
        YieldNow { yielded: false }.await;
    }

    /// Spawns a `!Send` foreground task on this scheduler.
    pub fn spawn_local<F, R>(&self, future: F) -> Task<R>
    where
        F: Future<Output = R> + 'static,
        R: 'static,
    {
        self.spawn_local_named(std::any::type_name::<F>(), future)
    }

    /// Spawns a labeled `!Send` foreground task on this scheduler.
    pub fn spawn_local_named<F, R>(&self, name: impl Into<String>, future: F) -> Task<R>
    where
        F: Future<Output = R> + 'static,
        R: 'static,
    {
        let outcome = Arc::new(Mutex::new(TaskOutcome::Pending(None)));
        let cancelled = Arc::new(AtomicBool::new(false));
        let queued = Arc::new(AtomicBool::new(true));
        let completed = Arc::new(AtomicBool::new(false));

        let id = {
            let mut state = self.state.lock();
            let id = state.alloc_id();
            let spawn_trace = state.capture_pending_traces.then(Backtrace::force_capture);
            state.records.insert(
                id,
                TaskRecord {
                    name: name.into(),
                    spawn_trace,
                    cancelled: Arc::clone(&cancelled),
                    queued: Arc::clone(&queued),
                    completed: Arc::clone(&completed),
                },
            );
            state.ready.push(id);
            id
        };

        let outcome_ref = Arc::clone(&outcome);
        let completed_ref = Arc::clone(&completed);
        let wrapped: BoxLocalFuture = Box::pin(async move {
            let val = AssertUnwindSafe(future).catch_unwind_poll().await;
            completed_ref.store(true, Ordering::Release);
            let waker = {
                let mut guard = outcome_ref.lock();
                let waker = match &mut *guard {
                    TaskOutcome::Pending(w) => w.take(),
                    _ => None,
                };
                *guard = match val {
                    Ok(v) => TaskOutcome::Ready(Some(v)),
                    Err(p) => TaskOutcome::Panicked(Some(p)),
                };
                waker
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        });

        self.local_futures.borrow_mut().insert(id, wrapped);

        Task {
            id,
            outcome,
            cancelled,
            detached: false,
            state: Arc::clone(&self.state),
        }
    }

    /// Spawns a `Send` background task on this scheduler.
    pub fn background_spawn<F, R>(&self, future: F) -> Task<R>
    where
        F: Future<Output = R> + Send + 'static,
        R: Send + 'static,
    {
        self.executor().spawn(future)
    }

    /// Polls ready tasks in deterministic seed order until none are ready.
    pub fn run_until_parked(&self) {
        while self.step_once() {}
    }

    /// Polls ready tasks until parked, then verifies no unfinished pending tasks
    /// remain when parking is forbidden.
    pub fn run_until_parked_checked(&self) {
        self.run_until_parked();
        self.check_pending_work();
    }

    /// Advances the virtual clock by `duration`, firing all timers along the
    /// way in chronological order and running ready tasks after each firing.
    pub fn advance_clock(&self, duration: Duration) {
        let target = self.clock.now().saturating_add(duration);
        loop {
            let next_deadline = self
                .state
                .lock()
                .timers
                .keys()
                .next()
                .map(|(deadline, _)| *deadline);
            match next_deadline {
                Some(deadline) if deadline <= target => {
                    self.clock.set(deadline);
                    self.fire_timers_up_to(deadline);
                    self.run_until_parked();
                }
                _ => break,
            }
        }
        self.clock.set(target);
        self.run_until_parked();
    }

    /// Drives `future` to completion on this scheduler.
    ///
    /// When parking is forbidden and nothing is ready, automatically advances
    /// virtual time to the next pending timer; if no timer exists, panics with
    /// a `Parking forbidden` diagnostic.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        let awoken = Arc::new(AtomicBool::new(true));
        let root_waker = Waker::from(Arc::new(RootWaker {
            awoken: Arc::clone(&awoken),
            state: Arc::clone(&self.state),
        }));
        let mut future = std::pin::pin!(future);
        let mut cx = Context::from_waker(&root_waker);

        loop {
            if awoken.swap(false, Ordering::AcqRel)
                && let Poll::Ready(output) = future.as_mut().poll(&mut cx)
            {
                return output;
            }

            if self.step_once() {
                continue;
            }

            if awoken.load(Ordering::Acquire) {
                continue;
            }

            let allow_parking = self.state.lock().allow_parking;
            if !allow_parking {
                if self.advance_to_next_timer() {
                    continue;
                }
                let report = self.state.lock().pending_report().unwrap_or_else(|| {
                    format!(
                        "Parking forbidden: root future stalled with no ready tasks or timers. \
                             Re-run with {PENDING_TRACES_VAR}=1 for spawn backtraces."
                    )
                });
                panic!("{report}");
            }

            let was_unparked = {
                let mut state = self.state.lock();
                std::mem::take(&mut state.unparked)
            };
            if !was_unparked {
                thread::park_timeout(Duration::from_millis(2));
            }
        }
    }

    /// Flushes remaining ready work and, when parking is forbidden, fails if
    /// any unfinished tasks remain.
    pub fn end_test(&self) {
        self.run_until_parked();
        self.check_pending_work();
        self.local_futures.borrow_mut().clear();
        let mut state = self.state.lock();
        state.records.clear();
        state.bg_futures.clear();
        state.ready.clear();
        state.timers.clear();
    }

    fn check_pending_work(&self) {
        let state = self.state.lock();
        if !state.allow_parking
            && let Some(report) = state.pending_report()
        {
            drop(state);
            panic!("{report}");
        }
    }

    fn advance_to_next_timer(&self) -> bool {
        let next = self
            .state
            .lock()
            .timers
            .keys()
            .next()
            .map(|(deadline, _)| *deadline);
        let Some(deadline) = next else {
            return false;
        };
        self.clock.set(deadline);
        self.fire_timers_up_to(deadline);
        true
    }

    fn fire_timers_up_to(&self, up_to: Duration) {
        let mut to_wake = Vec::new();
        {
            let mut state = self.state.lock();
            let due: Vec<(Duration, u64)> = state
                .timers
                .keys()
                .take_while(|(deadline, _)| *deadline <= up_to)
                .copied()
                .collect();
            for key in due {
                if let Some(entry) = state.timers.remove(&key) {
                    entry.fired.store(true, Ordering::Release);
                    if let Some(waker) = entry.waker.lock().take() {
                        to_wake.push(waker);
                    }
                }
            }
        }
        for waker in to_wake {
            waker.wake();
        }
    }

    fn step_once(&self) -> bool {
        let task_id = {
            let mut state = self.state.lock();
            if state.ready.is_empty() {
                return false;
            }
            let idx = if state.ready.len() == 1 {
                0
            } else {
                self.rng.lock().random_range(0..state.ready.len())
            };
            let id = state.ready.swap_remove(idx);
            if let Some(rec) = state.records.get(&id) {
                rec.queued.store(false, Ordering::Release);
            }
            id
        };

        let is_cancelled = self
            .state
            .lock()
            .records
            .get(&task_id)
            .is_none_or(|rec| rec.cancelled.load(Ordering::Acquire));
        if is_cancelled {
            self.local_futures.borrow_mut().remove(&task_id);
            self.state.lock().remove_task(task_id);
            return true;
        }

        let waker = Waker::from(Arc::new(TaskWaker {
            id: task_id,
            state: Arc::clone(&self.state),
        }));
        let mut cx = Context::from_waker(&waker);

        let local_fut = self.local_futures.borrow_mut().remove(&task_id);
        if let Some(mut fut) = local_fut {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(()) => {
                    self.state.lock().remove_task(task_id);
                }
                Poll::Pending => {
                    let cancelled = self
                        .state
                        .lock()
                        .records
                        .get(&task_id)
                        .is_none_or(|rec| rec.cancelled.load(Ordering::Acquire));
                    if !cancelled {
                        self.local_futures.borrow_mut().insert(task_id, fut);
                    }
                }
            }
            return true;
        }

        let bg_fut = {
            let state = self.state.lock();
            state
                .bg_futures
                .get(&task_id)
                .and_then(|slot| slot.lock().take())
        };
        if let Some(mut fut) = bg_fut {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(()) => {
                    self.state.lock().remove_task(task_id);
                }
                Poll::Pending => {
                    let state = self.state.lock();
                    if let Some(slot) = state.bg_futures.get(&task_id) {
                        *slot.lock() = Some(fut);
                    }
                }
            }
        }
        true
    }
}

/// `Send + Sync` handle for spawning background tasks and creating virtual
/// timers on a [`TestScheduler`].
#[derive(Clone)]
pub struct TestExecutor {
    clock: TestClock,
    state: Arc<Mutex<SharedState>>,
}

impl TestExecutor {
    pub fn now(&self) -> Duration {
        self.clock.now()
    }

    pub fn clock(&self) -> &TestClock {
        &self.clock
    }

    /// Returns a future that resolves after `duration` of virtual clock time.
    pub fn timer(&self, duration: Duration) -> Timer {
        let deadline = self.clock.now().saturating_add(duration);
        let entry = Arc::new(TimerEntry {
            deadline,
            waker: Mutex::new(None),
            fired: AtomicBool::new(false),
        });
        let mut state = self.state.lock();
        let seq = state.alloc_id();
        state.timers.insert((deadline, seq), Arc::clone(&entry));
        Timer {
            entry,
            clock: self.clock.clone(),
        }
    }

    /// Yields once to the scheduler so other ready tasks may interleave.
    pub async fn yield_now(&self) {
        YieldNow { yielded: false }.await;
    }

    /// Spawns a `Send` background task.
    pub fn spawn<F, R>(&self, future: F) -> Task<R>
    where
        F: Future<Output = R> + Send + 'static,
        R: Send + 'static,
    {
        self.spawn_named(std::any::type_name::<F>(), future)
    }

    /// Spawns a labeled `Send` background task.
    pub fn spawn_named<F, R>(&self, name: impl Into<String>, future: F) -> Task<R>
    where
        F: Future<Output = R> + Send + 'static,
        R: Send + 'static,
    {
        let outcome = Arc::new(Mutex::new(TaskOutcome::Pending(None)));
        let cancelled = Arc::new(AtomicBool::new(false));
        let queued = Arc::new(AtomicBool::new(true));
        let completed = Arc::new(AtomicBool::new(false));

        let outcome_ref = Arc::clone(&outcome);
        let completed_ref = Arc::clone(&completed);
        let wrapped: BoxSendFuture = Box::pin(async move {
            let val = AssertUnwindSafe(future).catch_unwind_poll().await;
            completed_ref.store(true, Ordering::Release);
            let waker = {
                let mut guard = outcome_ref.lock();
                let waker = match &mut *guard {
                    TaskOutcome::Pending(w) => w.take(),
                    _ => None,
                };
                *guard = match val {
                    Ok(v) => TaskOutcome::Ready(Some(v)),
                    Err(p) => TaskOutcome::Panicked(Some(p)),
                };
                waker
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        });

        let id = {
            let mut state = self.state.lock();
            let id = state.alloc_id();
            let spawn_trace = state.capture_pending_traces.then(Backtrace::force_capture);
            state.records.insert(
                id,
                TaskRecord {
                    name: name.into(),
                    spawn_trace,
                    cancelled: Arc::clone(&cancelled),
                    queued: Arc::clone(&queued),
                    completed: Arc::clone(&completed),
                },
            );
            state.bg_futures.insert(id, Mutex::new(Some(wrapped)));
            state.ready.push(id);
            id
        };

        Task {
            id,
            outcome,
            cancelled,
            detached: false,
            state: Arc::clone(&self.state),
        }
    }
}

trait CatchUnwindPoll: Future + Sized {
    fn catch_unwind_poll(self) -> CatchUnwindFuture<Self> {
        CatchUnwindFuture(self)
    }
}

impl<F: Future + std::panic::UnwindSafe> CatchUnwindPoll for F {}

struct CatchUnwindFuture<F>(F);

impl<F: Future + std::panic::UnwindSafe> Future for CatchUnwindFuture<F> {
    type Output = Result<F::Output, Box<dyn Any + Send + 'static>>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let inner = unsafe { self.map_unchecked_mut(|s| &mut s.0) };
        match catch_unwind(AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(Poll::Ready(val)) => Poll::Ready(Ok(val)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(payload) => Poll::Ready(Err(payload)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::future::pending;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::TestScheduler;

    // [spec:frosh:req:testing.scheduler/test]
    #[test]
    fn deterministic_interleaving_and_virtual_clock_timers() -> Result<(), String> {
        struct Report {
            first: Vec<&'static str>,
            second: Vec<&'static str>,
            saw_different_interleaving: bool,
            before_advance: Vec<&'static str>,
            after_3s: Vec<&'static str>,
            after_6s: Vec<&'static str>,
        }

        fn run_with_seed(seed: u64) -> Vec<&'static str> {
            let scheduler = TestScheduler::new(seed);
            let executor = scheduler.executor();
            let log = Arc::new(Mutex::new(Vec::new()));

            let l1 = Arc::clone(&log);
            let e1 = executor.clone();
            let t1 = scheduler.background_spawn(async move {
                l1.lock().unwrap().push("a1");
                e1.yield_now().await;
                l1.lock().unwrap().push("a2");
            });

            let l2 = Arc::clone(&log);
            let e2 = executor.clone();
            let t2 = scheduler.background_spawn(async move {
                l2.lock().unwrap().push("b1");
                e2.yield_now().await;
                l2.lock().unwrap().push("b2");
            });

            let l3 = Arc::clone(&log);
            let t3 = scheduler.spawn_local(async move {
                l3.lock().unwrap().push("local");
            });

            scheduler.run_until_parked();
            scheduler.block_on(async {
                t1.await;
                t2.await;
                t3.await;
            });
            scheduler.end_test();
            log.lock().unwrap().clone()
        }

        fn produce() -> Report {
            let first = run_with_seed(42);
            let second = run_with_seed(42);
            let saw_different_interleaving = (0..32).any(|seed| run_with_seed(seed) != first);

            let scheduler = TestScheduler::new(0);
            let order = Rc::new(RefCell::new(Vec::new()));
            let o1 = Rc::clone(&order);
            let s1 = scheduler.clone();
            scheduler
                .spawn_local(async move {
                    s1.timer(Duration::from_secs(5)).await;
                    o1.borrow_mut().push("5s");
                })
                .detach();
            let o2 = Rc::clone(&order);
            let s2 = scheduler.clone();
            scheduler
                .spawn_local(async move {
                    s2.timer(Duration::from_secs(2)).await;
                    o2.borrow_mut().push("2s");
                })
                .detach();

            scheduler.run_until_parked();
            let before_advance = order.borrow().clone();
            scheduler.advance_clock(Duration::from_secs(3));
            let after_3s = order.borrow().clone();
            scheduler.advance_clock(Duration::from_secs(3));
            let after_6s = order.borrow().clone();
            scheduler.end_test();

            Report {
                first,
                second,
                saw_different_interleaving,
                before_advance,
                after_3s,
                after_6s,
            }
        }

        fn assert_report(
            Report {
                first,
                second,
                saw_different_interleaving,
                before_advance,
                after_3s,
                after_6s,
            }: Report,
        ) -> Result<(), String> {
            if first != second {
                return Err(format!("same seed diverged: {first:?} vs {second:?}"));
            }
            if !saw_different_interleaving {
                return Err("different seeds produced identical interleavings".to_owned());
            }
            if !before_advance.is_empty() {
                return Err(format!("timers fired too early: {before_advance:?}"));
            }
            if after_3s != ["2s"] {
                return Err(format!("expected [\"2s\"], got {after_3s:?}"));
            }
            if after_6s != ["2s", "5s"] {
                return Err(format!("expected [\"2s\", \"5s\"], got {after_6s:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:testing.scheduler/test]
    #[test]
    fn parking_forbidden_reports_task_and_toggles() -> Result<(), String> {
        struct Report {
            panic_message: Option<String>,
            allowed_succeeded: bool,
            reforbid_panicked: bool,
        }

        fn produce() -> Report {
            let scheduler = TestScheduler::with_pending_traces(0, true);
            scheduler
                .spawn_local_named("stuck_worker", pending::<()>())
                .detach();

            let panic_message =
                catch_unwind(AssertUnwindSafe(|| scheduler.run_until_parked_checked()))
                    .err()
                    .map(|payload| {
                        payload
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                            .unwrap_or_default()
                    });

            scheduler.allow_parking();
            let allowed_succeeded = catch_unwind(AssertUnwindSafe(|| {
                scheduler.run_until_parked_checked();
                scheduler.end_test();
            }))
            .is_ok();

            let scheduler2 = TestScheduler::new(0);
            scheduler2.allow_parking();
            scheduler2.forbid_parking();
            scheduler2
                .spawn_local_named("after_forbid", pending::<()>())
                .detach();
            let reforbid_panicked =
                catch_unwind(AssertUnwindSafe(|| scheduler2.end_test())).is_err();

            Report {
                panic_message,
                allowed_succeeded,
                reforbid_panicked,
            }
        }

        fn assert_report(
            Report {
                panic_message,
                allowed_succeeded,
                reforbid_panicked,
            }: Report,
        ) -> Result<(), String> {
            let Some(msg) = panic_message else {
                return Err("expected Parking forbidden panic".to_owned());
            };
            if !msg.contains("Parking forbidden") || !msg.contains("stuck_worker") {
                return Err(format!("diagnostic missing task name: {msg}"));
            }
            if !msg.contains("spawn_local_named") && !msg.contains("parking_forbidden") {
                return Err(format!("diagnostic missing captured backtrace: {msg}"));
            }
            if !allowed_succeeded {
                return Err("allow_parking should have permitted pending work".to_owned());
            }
            if !reforbid_panicked {
                return Err("forbid_parking did not re-enable pending check".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }
}
