//! Native headless testing engine for Frosh applications and islands.

pub mod browser;
pub mod clock;
pub mod dom;
pub mod islands;
pub mod runner;
pub mod scheduler;
pub mod seeds;

pub use browser::{
    Cookie, CookieJar, ElementHandle, RecordedRequest, SseEvent, TestApp, TestAppContext,
    TestEventSource, TestPage, TestWebSocket, TestWsMessage,
};
pub use clock::{TestClock, Timer};
pub use dom::{NodeId, TestDocument, TestFile};
pub use islands::{IslandRuntime, TestIslandRegistry};
pub use rand::SeedableRng;
pub use rand::rngs::StdRng;
pub use runner::{assert_test_result, run_test};
pub use scheduler::{Task, TestExecutor, TestScheduler};
pub use seeds::calculate_seeds;
