//! What only the PS5 title has: its version and pins, its notices, and the [`Title`] the shared
//! run loop (`pf_console_app::run`) reads. The binaries build a `Platform` with [`title`] in it.
#![forbid(unsafe_code)]

use pf_console_app::platform::Title;

// The saved files a released title left, read by the shared store. Kept beside its fixtures.
#[cfg(test)]
#[path = "services/store/stored_data.rs"]
mod stored_data;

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
pub fn app_facts(
    dir: std::path::PathBuf,
    caps: pf_console_app::core::caps::VideoCaps,
) -> pf_console_app::services::paths::AppFacts {
    pf_console_app::services::paths::AppFacts {
        dir,
        version: VERSION,
        caps,
        defaults: pf_client_core::trust::Settings::default(),
    }
}

/// The third-party notices `build.rs` writes, deflated, for the Licences screen.
const NOTICES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/notices.deflate"));

/// Automatic bitrate's ceiling in Mbit/s. It binds every codec, so it sits above Automatic
/// `PyroWave`'s floor (0.5 bit/pixel, 497.7 Mbit/s at 4K120): below it core clamps each `PyroWave`
/// session to the floor. On a gigabit link the host's queue delays frames once about 780 Mbit/s
/// are on the wire (video plus 20 % FEC); 650 of video is about 750 there. HEVC and H.264 stop
/// sooner, at the decoder's headroom.
const ABR_MAX_MBPS: u32 = 650;

/// The startup link probe's burst: the connection test's proven-safe target.
const ABR_PROBE_KBPS: u32 = 320_000;

/// The folder the title is installed to, where FTP reaches `launch.json` and the test-run files.
pub const INSTALL_DIR: &str = "/app0";

/// The PS5's facts for the shared run loop. The console and the dev box build the same ones.
pub fn title() -> Title {
    use punktfunk_core::input::gamepad::{BTN_A, BTN_B, BTN_X, BTN_Y};
    Title {
        app: "punktfunk-ps5",
        version: VERSION,
        build: build_id(),
        shell: pf_console_ui::Platform::Ps5,
        shortcuts: pf_client_core::shortcuts::Client::Ps5,
        name: "PlayStation 5",
        label: "",
        install_dir: Some(INSTALL_DIR.into()),
        notices: NOTICES,
        // A DualSense's labels sit where the wire's do: Cross confirms, Circle backs.
        face: [BTN_A, BTN_B, BTN_X, BTN_Y],
        // The pad in hand comes first on the dial.
        own_pads: &[pf_console_app::core::model::GamepadType::DualSense],
        abr_max_mbps: Some(ABR_MAX_MBPS),
        abr_probe_kbps: Some(ABR_PROBE_KBPS),
    }
}
