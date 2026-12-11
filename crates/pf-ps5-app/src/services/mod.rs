pub mod art;
pub use pf_console_app::services::atomic;
pub use pf_console_app::services::budget;
pub use pf_console_app::services::discovery;
pub use pf_console_app::services::join;
pub mod library;
pub mod logs;
pub use pf_console_app::services::paths;
pub mod pinned_tls;
pub mod power;
pub mod screens;
pub use pf_console_app::services::store;
pub use pf_console_app::services::wol;
// The saved files a released title left, read by the shared store. Kept beside its fixtures.
#[cfg(test)]
#[path = "store/stored_data.rs"]
mod stored_data;
