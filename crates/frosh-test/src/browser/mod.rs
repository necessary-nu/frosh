//! Full-stack headless browser (`TestAppContext`, `TestApp`, `TestPage`)
//! driving Frosh `App<S>` portlessly with cookies, forms, `<Partial>` swaps,
//! `f-client-nav`, and navigation history.

pub mod app;
pub mod cookies;
mod forms;
pub mod http;
pub mod page;
mod page_nav;
pub mod partials;
pub mod realtime;
pub mod streaming;
#[cfg(test)]
mod tests;

pub use app::{ElementHandle, TestApp, TestAppContext};
pub use cookies::{Cookie, CookieJar};
pub use http::RecordedRequest;
pub use page::TestPage;
pub use realtime::{SseEvent, TestEventSource, TestWebSocket, TestWsMessage};
