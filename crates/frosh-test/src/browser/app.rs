use std::future::Future;
use std::time::Duration;

use frosh_server::App;
use rand::rngs::StdRng;
use url::Url;

use super::http::{BASE_ORIGIN, HttpDriver, resolve_url};
use super::page::TestPage;
use super::realtime::{TestEventSource, TestWebSocket};
use crate::clock::{TestClock, Timer};
use crate::dom::{NodeId, TestDocument};
use crate::islands::TestIslandRegistry;
use crate::scheduler::{Task, TestExecutor, TestScheduler};

/// Top-level headless test context, modeled on GPUI's `TestAppContext`.
///
/// Injected automatically into `#[frosh::test]` functions taking
/// `&TestAppContext` or `&mut TestAppContext`.
// [spec:frosh:req:testing.browser]
#[derive(Clone)]
pub struct TestAppContext {
    scheduler: TestScheduler,
}

impl Default for TestAppContext {
    fn default() -> Self {
        Self::new()
    }
}

impl TestAppContext {
    pub fn new() -> Self {
        Self {
            scheduler: TestScheduler::new(0),
        }
    }

    pub fn with_seed(seed: u64) -> Self {
        Self {
            scheduler: TestScheduler::new(seed),
        }
    }

    pub fn from_scheduler(scheduler: TestScheduler) -> Self {
        Self { scheduler }
    }

    pub fn seed(&self) -> u64 {
        self.scheduler.seed()
    }

    pub fn scheduler(&self) -> &TestScheduler {
        &self.scheduler
    }

    pub fn executor(&self) -> TestExecutor {
        self.scheduler.executor()
    }

    pub fn clock(&self) -> &TestClock {
        self.scheduler.clock()
    }

    pub fn rng(&self) -> StdRng {
        self.scheduler.rng()
    }

    pub fn run_until_parked(&self) {
        self.scheduler.run_until_parked();
    }

    pub fn advance_clock(&self, duration: Duration) {
        self.scheduler.advance_clock(duration);
    }

    pub fn allow_parking(&self) {
        self.scheduler.allow_parking();
    }

    pub fn forbid_parking(&self) {
        self.scheduler.forbid_parking();
    }

    pub fn timer(&self, duration: Duration) -> Timer {
        self.scheduler.timer(duration)
    }

    pub fn spawn_local<F, R>(&self, future: F) -> Task<R>
    where
        F: Future<Output = R> + 'static,
        R: 'static,
    {
        self.scheduler.spawn_local(future)
    }

    pub fn background_spawn<F, R>(&self, future: F) -> Task<R>
    where
        F: Future<Output = R> + Send + 'static,
        R: Send + 'static,
    {
        self.scheduler.background_spawn(future)
    }

    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.scheduler.block_on(future)
    }

    /// Mounts a Frosh [`App<S>`] without islands into a headless [`TestApp`].
    pub fn mount_app<S: Clone + Send + Sync + 'static>(
        &self,
        app: App<S>,
    ) -> Result<TestApp, String> {
        TestApp::with_scheduler(app, TestIslandRegistry::new(), self.scheduler.clone())
    }

    /// Mounts a Frosh [`App<S>`] together with a [`TestIslandRegistry`].
    pub fn mount_app_with_islands<S: Clone + Send + Sync + 'static>(
        &self,
        app: App<S>,
        islands: TestIslandRegistry,
    ) -> Result<TestApp, String> {
        TestApp::with_scheduler(app, islands, self.scheduler.clone())
    }

    /// Opens a standalone HTML document with native island hydration (no HTTP app).
    pub fn open_html(&self, html: &str, islands: TestIslandRegistry) -> Result<TestPage, String> {
        TestPage::from_html(html, islands, self.scheduler.clone())
    }
}

/// A mounted Frosh application ready to open headless [`TestPage`] browser sessions.
// [spec:frosh:req:testing.browser]
#[derive(Clone)]
pub struct TestApp {
    driver: HttpDriver,
    islands: TestIslandRegistry,
    scheduler: TestScheduler,
}

impl TestApp {
    pub fn new<S: Clone + Send + Sync + 'static>(app: App<S>) -> Result<Self, String> {
        Self::with_scheduler(app, TestIslandRegistry::new(), TestScheduler::new(0))
    }

    pub fn with_islands<S: Clone + Send + Sync + 'static>(
        app: App<S>,
        islands: TestIslandRegistry,
    ) -> Result<Self, String> {
        Self::with_scheduler(app, islands, TestScheduler::new(0))
    }

    pub fn with_scheduler<S: Clone + Send + Sync + 'static>(
        app: App<S>,
        islands: TestIslandRegistry,
        scheduler: TestScheduler,
    ) -> Result<Self, String> {
        let driver = HttpDriver::new(app.into_endpoint())?;
        Ok(Self {
            driver,
            islands,
            scheduler,
        })
    }

    pub fn scheduler(&self) -> &TestScheduler {
        &self.scheduler
    }

    /// Opens a fresh browser session with its own cookies, history, and signals,
    /// and navigates to `path`, waiting for any streamed suspense boundaries to
    /// resolve.
    pub fn open(&self, path: &str) -> Result<TestPage, String> {
        let mut page = self.new_page();
        page.goto(path)?;
        Ok(page)
    }

    /// Opens a fresh browser session on `path` and stops as soon as the initial
    /// streaming SSR shell arrives so tests can inspect fallbacks and interact
    /// with shell islands before stepping through suspense chunks.
    // [spec:frosh:req:testing.streaming]
    pub fn open_streaming(&self, path: &str) -> Result<TestPage, String> {
        let mut page = self.new_page();
        page.goto_streaming(path)?;
        Ok(page)
    }

    /// Creates a fresh blank browser session attached to this app.
    pub fn new_page(&self) -> TestPage {
        let base = Url::parse(BASE_ORIGIN)
            .unwrap_or_else(|_| unreachable!("BASE_ORIGIN is a static valid URL"));
        TestPage::new(
            Some(self.driver.clone()),
            self.islands.clone(),
            self.scheduler.clone(),
            base,
        )
    }

    /// Opens a portless in-memory WebSocket connection to `path`.
    // [spec:frosh:req:testing.realtime-and-files]
    pub fn connect_ws(&self, path: &str) -> Result<TestWebSocket, String> {
        let base = Url::parse(BASE_ORIGIN)
            .unwrap_or_else(|_| unreachable!("BASE_ORIGIN is a static valid URL"));
        let url = resolve_url(&base, path)?;
        TestWebSocket::connect(&self.driver, &url, &[], &[], None, None)
    }

    /// Opens a portless in-memory WebSocket connection to `path` with optional
    /// subprotocols and custom request headers.
    pub fn connect_ws_with(
        &self,
        path: &str,
        protocols: &[&str],
        headers: &[(&str, &str)],
    ) -> Result<TestWebSocket, String> {
        let base = Url::parse(BASE_ORIGIN)
            .unwrap_or_else(|_| unreachable!("BASE_ORIGIN is a static valid URL"));
        let url = resolve_url(&base, path)?;
        TestWebSocket::connect(&self.driver, &url, protocols, headers, None, None)
    }

    /// Opens a portless in-memory Server-Sent Events stream at `path`.
    // [spec:frosh:req:testing.realtime-and-files]
    pub fn connect_sse(&self, path: &str) -> Result<TestEventSource, String> {
        let base = Url::parse(BASE_ORIGIN)
            .unwrap_or_else(|_| unreachable!("BASE_ORIGIN is a static valid URL"));
        let url = resolve_url(&base, path)?;
        TestEventSource::connect(&self.driver, url, &[], None, None)
    }

    /// Opens a portless in-memory Server-Sent Events stream at `path` with
    /// optional request headers.
    pub fn connect_sse_with(
        &self,
        path: &str,
        headers: &[(&str, &str)],
    ) -> Result<TestEventSource, String> {
        let base = Url::parse(BASE_ORIGIN)
            .unwrap_or_else(|_| unreachable!("BASE_ORIGIN is a static valid URL"));
        let url = resolve_url(&base, path)?;
        TestEventSource::connect(&self.driver, url, headers, None, None)
    }
}

/// Lightweight handle to a queried DOM element inside a [`TestPage`].
#[derive(Clone)]
pub struct ElementHandle {
    doc: TestDocument,
    node_id: NodeId,
}

impl ElementHandle {
    pub(crate) fn new(doc: TestDocument, node_id: NodeId) -> Self {
        Self { doc, node_id }
    }

    pub fn id(&self) -> NodeId {
        self.node_id
    }

    pub fn tag(&self) -> String {
        self.doc.tag_name(self.node_id).unwrap_or_default()
    }

    pub fn text(&self) -> String {
        self.doc.text_content(self.node_id)
    }

    pub fn attr(&self, name: &str) -> Option<String> {
        self.doc.attr(self.node_id, name)
    }

    pub fn value(&self) -> String {
        self.doc.value(self.node_id)
    }

    pub fn is_checked(&self) -> bool {
        self.doc.is_checked(self.node_id)
    }

    pub fn inner_html(&self) -> String {
        self.doc.inner_html(self.node_id)
    }

    pub fn outer_html(&self) -> String {
        self.doc.outer_html(self.node_id)
    }

    pub fn matches(&self, selector: &str) -> Result<bool, String> {
        self.doc.matches(self.node_id, selector)
    }
}
