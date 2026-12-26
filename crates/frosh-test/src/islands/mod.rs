//! Native Dioxus island hydration engine, host implementations (`HeadHost`,
//! `SlotHost`, `EventHost`), and per-page isolated `SignalHub` execution.

pub mod event_host;
pub mod head_host;
pub mod registry;
pub mod runtime;
pub mod slot_host;
#[cfg(test)]
mod tests;

pub use registry::TestIslandRegistry;
pub use runtime::IslandRuntime;
