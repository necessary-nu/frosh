//! Native headless testing engine for Frosh applications and islands.

pub mod browser;
pub mod clock;
pub mod dom;
pub mod islands;
pub mod scheduler;
pub mod seeds;

pub use browser::{
    Cookie, CookieJar, ElementHandle, RecordedRequest, TestApp, TestAppContext, TestPage,
};
pub use clock::{TestClock, Timer};
pub use dom::{NodeId, TestDocument};
pub use islands::{IslandRuntime, TestIslandRegistry};
pub use rand::rngs::StdRng;
pub use scheduler::{Task, TestExecutor, TestScheduler};
pub use seeds::calculate_seeds;
