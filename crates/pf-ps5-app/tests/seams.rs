//! The whole title driven end to end on the fakes, with the PS5's own [`Title`]. The seams' own
//! contract is `pf-console-app`'s `tests/seams.rs`.

use std::sync::Arc;

use pf_console_app::platform::fake::{FakeAudio, FakeDisplay, FakeLifecycle, FakePads, FakeStorage, FakeVideo};
use pf_console_app::platform::{Platform, Storage};

/// The title on fakes: a menu test run draws the console, captures it, writes the verdict and
/// leaves through the one exit.
#[test]
fn a_menu_test_run_leaves_a_bundle_and_exits() {
    let storage = FakeStorage::temp("menu-run");
    std::fs::write(storage.data_dir().join("test-run.json"), r#"{"scenario":"menu"}"#).unwrap();
    let dir = storage.data_dir().to_path_buf();
    let title = std::thread::spawn(move || {
        pf_console_app::run(Platform {
            display: Box::new(FakeDisplay::new(640, 360)),
            video: Arc::new(FakeVideo::default()),
            audio: Arc::new(FakeAudio::default()),
            pads: Box::new(FakePads::default()),
            storage: Arc::new(storage),
            lifecycle: Box::new(FakeLifecycle::default()),
            log: None,
            device: pf_console_app::platform::DeviceInfo {
                platform: "fake",
                ..Default::default()
            },
            title: pf_ps5_app::title(),
        })
    });
    let exit = title.join().expect_err("the title only leaves through Lifecycle::exit");
    assert_eq!(exit.downcast_ref::<&str>(), Some(&"title exited"));
    assert!(!dir.join("test-run.json").exists(), "the scenario is consumed");
    let verdict_root = dir.join("verdict");
    let bundle = std::fs::read_dir(&verdict_root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let verdict: serde_json::Value =
        serde_json::from_slice(&std::fs::read(bundle.join("verdict.json")).unwrap()).unwrap();
    assert_eq!(verdict["ok"], true, "{verdict}");
    assert!(bundle.join("frame-menu.png").exists());
    assert!(bundle.join("environment.json").exists());
}
