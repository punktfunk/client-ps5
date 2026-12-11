pub use pf_console_app::services::art;
pub use pf_console_app::services::atomic;
pub use pf_console_app::services::budget;
pub use pf_console_app::services::discovery;
pub use pf_console_app::services::join;
pub use pf_console_app::services::library;
pub mod logs;
pub use pf_console_app::services::paths;
pub use pf_console_app::services::power;
pub use pf_console_app::services::screens;
pub use pf_console_app::services::store;
pub use pf_console_app::services::wol;
// The saved files a released title left, read by the shared store. Kept beside its fixtures.
#[cfg(test)]
#[path = "store/stored_data.rs"]
mod stored_data;
