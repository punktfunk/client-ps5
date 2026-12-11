pub use pf_console_app::core::caps;
pub use pf_console_app::core::dial;
pub use pf_console_app::core::errors;
pub use pf_console_app::core::input;
pub use pf_console_app::core::media;
pub use pf_console_app::core::model;
pub use pf_console_app::core::perf;
pub use pf_console_app::core::settings;

/// The packaged version (`0.1.0+git.abc12345`), threaded in by the Taskfile as `PKG_VERSION`;
/// a bare `cargo build` falls back to the crate version.
pub const VERSION: &str = match option_env!("PKG_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// The build id the About screen and the first log line carry: version plus the pins.
pub fn build_id() -> String {
    format!(
        "{VERSION} core={} mesa={}",
        option_env!("PF_CORE_REV").unwrap_or("dev"),
        option_env!("PF_MESA_PIN").unwrap_or("dev"),
    )
}

/// What this client tells the shared program at startup (`services::paths::install`): its data
/// folder, version and `caps`. A fresh install starts from the shared settings defaults.
pub fn app_facts(dir: std::path::PathBuf, caps: caps::VideoCaps) -> pf_console_app::services::paths::AppFacts {
    pf_console_app::services::paths::AppFacts {
        dir,
        version: VERSION,
        caps,
        defaults: pf_client_core::trust::Settings::default(),
    }
}
