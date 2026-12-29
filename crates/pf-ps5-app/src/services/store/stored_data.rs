//! The files a player's console holds: `settings.json` and the four identity PEMs.
//!
//! `fixtures/settings.json` is what a v0.2.0 title wrote and never changes.
//! `fixtures/saved.json` is the same document as a save writes it now.
//! `fixtures/test-keys-never-real/` holds keys made once for these tests; no device ever used them. The process has one app folder,
//! installed here, so each test takes the folder alone.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use pf_client_core::presets::StreamPreset;
use pf_client_core::profiles::ProfilePick;
use pf_client_core::settings::PadPrefs;

use punktfunk_core::client::PqPin;

use crate::VERSION;
use pf_console_app::core::caps::VideoCaps;
use pf_console_app::core::model::KnownHost;
use pf_console_app::services::store::*;

const V020: &str = include_str!("fixtures/settings.json");
const V020_WITH_ADDED_ADDRESSES: &str = include_str!("fixtures/settings-with-added-addresses.json");
const SAVED: &str = include_str!("fixtures/saved.json");
const SAVED_WITH_ADDED_ADDRESSES: &str = include_str!("fixtures/saved-with-added-addresses.json");

/// The identity files by name: P-256 certificate and key, then ML-DSA-87 certificate and key.
const PEMS: [(&str, &str); 4] = [
    (
        "client-cert.pem",
        include_str!("fixtures/test-keys-never-real/client-cert.pem"),
    ),
    (
        "client-key.pem",
        include_str!("fixtures/test-keys-never-real/client-key.pem"),
    ),
    (
        "client-mldsa87-cert.pem",
        include_str!("fixtures/test-keys-never-real/client-mldsa87-cert.pem"),
    ),
    (
        "client-mldsa87-key.pem",
        include_str!("fixtures/test-keys-never-real/client-mldsa87-key.pem"),
    ),
];

const HOST_ID: &str = "6f1c2d3e-4a5b-4c6d-8e7f-a1b2c3d4e5f6";
const PROFILE_ID: &str = "3b9d8c7a-1e2f-4a3b-9c4d-5e6f7a8b9c0d";

/// The app folder, empty, held by one test at a time and emptied when the test ends.
struct Folder {
    dir: &'static Path,
    _alone: MutexGuard<'static, ()>,
}

fn folder() -> Folder {
    static ALONE: Mutex<()> = Mutex::new(());
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("pf-ps5-stored-data-{}", std::process::id()));
        pf_console_app::services::paths::install(crate::app_facts(dir.clone(), VideoCaps::PS5));
        dir
    });
    assert_eq!(app_dir(), *dir, "another test installed the app folder first");
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    Folder { dir, _alone: alone }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.dir);
    }
}

impl Folder {
    fn put(&self, name: &str, contents: &str) {
        std::fs::write(self.dir.join(name), contents).unwrap();
    }

    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(name)).unwrap()
    }

    /// The files in the folder, bar the lock files the identity store keeps beside its keys.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.ends_with(".lock"))
            .collect();
        names.sort();
        names
    }
}

/// The document at `path` and whether the file could be read: the store's reader, which the
/// shared store keeps private.
fn read(path: &Path) -> (Option<Persisted>, bool) {
    match std::fs::read(path) {
        Ok(bytes) => (serde_json::from_slice(&bytes).ok(), true),
        Err(_) => (None, false),
    }
}

fn bytes(seed: u8) -> [u8; 32] {
    std::array::from_fn(|i| seed.wrapping_add(i as u8 * 7))
}

/// One paired host with every field set, one profile, and non-default settings.
fn document() -> Persisted {
    let mut host = KnownHost {
        shared: pf_client_core::trust::KnownHost {
            name: "Desk".into(),
            addr: "192.168.1.20".into(),
            port: 47_989,
            last_used: Some(1_765_400_000),
            mac: vec!["aa:bb:cc:dd:ee:01".into()],
            os: "windows".into(),
            mgmt_port: Some(47_991),
            clipboard_sync: true,
            keep_addr: true,
            preset_id: Some(PROFILE_ID.into()),
            pinned_presets: vec![PROFILE_ID.into()],
            id: Some(HOST_ID.into()),
            prev_addrs: vec!["192.168.1.18".into(), "100.64.0.7".into()],
            profile: Some(ProfilePick {
                id: "seat-2".into(),
                display_name: "Kid".into(),
                avatar: Some("/api/v1/profiles/seat-2/avatar".into()),
                remember: true,
            }),
            advert_name: "DESK-PC".into(),
            ..Default::default()
        },
        wol_auto: true,
        exit_action: ExitAction::Sleep,
    };
    host.set_fingerprint(bytes(0x10));
    host.set_pq(Some(PqPin::Confirmed(bytes(0x80))));
    host.bind_game_preset("steam:570", Some(PROFILE_ID));

    let mut profile = StreamPreset::new("Couch");
    profile.id = PROFILE_ID.into();
    profile.accent = Some("#7c5cff".into());
    profile.overrides.bitrate_kbps = Some(40_000);
    profile.overrides.codec = Some("hevc".into());
    profile.overrides.present_priority = Some("smooth".into());
    profile.overrides.smooth_buffer = Some(2);

    let mut settings = pf_console_app::core::settings::default_document();
    settings.width = 2560;
    settings.height = 1440;
    settings.refresh_hz = 120;
    settings.bitrate_kbps = 65_000;
    settings.pyrowave_bpp = 1.5;
    settings.render_scale = 1.25;
    settings.video_fit = "crop".into();
    settings.set_gamepad_type(GamepadType::DualSense);
    settings.gamepad_forwarding = false;
    settings.touch_mode = "pointer".into();
    settings.inhibit_shortcuts = false;
    settings.mic_enabled = true;
    settings.audio_channels = 6;
    settings.audio_format = "lossless48".into();
    settings.speaker_device = "Headset".into();
    settings.mic_device = "Headset mic".into();
    settings.set_codec_pref(CodecPref::PyroWave);
    settings.hdr_enabled = false;
    settings.ten_bit_sdr = true;
    settings.present_priority = "smooth".into();
    settings.smooth_buffer = 3;
    settings.vsync = false;
    settings.advanced_stats = true;
    settings.stats_scale_pct = 125;
    settings.exit_hint = false;
    settings.keep_awake = false;
    settings.show_advanced = true;
    settings.reduce_motion = true;
    settings.library_sort = "title".into();
    settings.library_view = "shelf".into();
    settings.library_sections = "desktops,-recent,games".into();
    settings.start_in = "library".into();
    settings.default_host = Some(HOST_ID.into());
    settings.auto_wake = false;
    settings.invert_scroll = true;
    settings.pad_rumble = false;
    settings.pad_haptics = false;
    settings.pad_speaker = "off".into();
    settings.pads.insert(
        "054c:0ce6:DualSense Wireless Controller".into(),
        PadPrefs {
            speaker_volume: Some(40),
        },
    );

    Persisted {
        settings,
        known_hosts: vec![host],
        version: Some("0.2.0".into()),
        profiles: vec![profile],
        ..Persisted::default()
    }
}

/// [`document`] with two addresses the player gave its host.
fn document_with_added_addresses() -> Persisted {
    let mut state = document();
    state.known_hosts[0].add_addr("desk.example.net", 47_989);
    state.known_hosts[0].add_addr("100.64.0.9", 47_990);
    state
}

/// A fixture's text as a build stamps it on load: only the version line moves.
fn stamped(fixture: &str) -> String {
    let stamp = format!("\"version\": \"{VERSION}\"");
    let stamped = fixture.replacen("\"version\": \"0.2.0\"", &stamp, 1);
    assert!(stamped.contains(&stamp), "the fixture carries a version line");
    stamped
}

/// The writer's bytes, key for key.
#[test]
fn a_saved_document_keeps_its_bytes() {
    let folder = folder();
    save(&document()).unwrap();
    assert_eq!(folder.text("settings.json"), SAVED);
    assert_eq!(folder.names(), ["settings.json"], "nothing else is left beside it");
}

/// An address the player gave comes after the earlier ones and reads back.
#[test]
fn added_addresses_are_saved_and_read_back() {
    let folder = folder();
    save(&document_with_added_addresses()).unwrap();
    assert_eq!(folder.text("settings.json"), SAVED_WITH_ADDED_ADDRESSES);

    let (state, readable) = read(&folder.dir.join("settings.json"));
    assert!(readable);
    let host = &state.unwrap().known_hosts[0];
    assert_eq!(host.prev_addrs, ["192.168.1.18", "100.64.0.7"]);
    assert!(host.is_added("desk.example.net", 47_989));
    assert!(host.is_added("100.64.0.9", 47_990));
    assert_eq!(host.added_addrs.len(), 2);
}

/// Every pairing and setting a v0.2.0 title saved comes back.
#[test]
fn a_stored_document_loads_every_field() {
    let folder = folder();
    folder.put("settings.json", V020);
    let state = load();

    assert_eq!(state.version.as_deref(), Some(VERSION), "a load stamps this build");
    let mut expected = document();
    expected.version = Some(VERSION.into());
    // v0.2.0's controller pin, automatic here. No field reads it, so it rides along unknown.
    expected.settings.extra.insert("forward_pad".into(), "".into());
    assert_eq!(state.settings, expected.settings);
    assert_eq!(
        state.settings.ui_scale_pct, 100,
        "a key v0.2.0 never wrote takes its default"
    );
    let s = &state.settings;
    assert_eq!((s.width, s.height, s.refresh_hz), (2560, 1440, 120));
    assert_eq!(s.bitrate_kbps, 65_000);
    assert_eq!(s.codec_pref(), CodecPref::PyroWave);
    assert_eq!(s.gamepad_type(), GamepadType::DualSense);
    assert_eq!((s.present_priority.as_str(), s.smooth_buffer), ("smooth", 3));
    assert_eq!((s.audio_channels, s.audio_format.as_str()), (6, "lossless48"));
    assert_eq!(s.speaker_device, "Headset");
    assert_eq!(
        (s.start_in.as_str(), s.default_host.as_deref()),
        ("library", Some(HOST_ID))
    );
    assert_eq!(
        s.pads["054c:0ce6:DualSense Wireless Controller"].speaker_volume,
        Some(40)
    );

    assert_eq!(state.known_hosts.len(), 1);
    let host = &state.known_hosts[0];
    assert_eq!(
        (host.name.as_str(), host.addr.as_str(), host.port),
        ("Desk", "192.168.1.20", 47_989)
    );
    assert_eq!(host.id.as_deref(), Some(HOST_ID));
    assert_eq!(host.fingerprint(), Some(bytes(0x10)));
    assert!(host.is_paired());
    assert_eq!(host.pq(), Some(PqPin::Confirmed(bytes(0x80))));
    assert_eq!(host.last_used, Some(1_765_400_000));
    assert_eq!(host.prev_addrs, ["192.168.1.18", "100.64.0.7"]);
    assert!(host.added_addrs.is_empty());
    assert_eq!(host.mac, ["aa:bb:cc:dd:ee:01"]);
    assert_eq!((host.os.as_str(), host.mgmt_port), ("windows", Some(47_991)));
    assert!(host.clipboard_sync && host.keep_addr);
    assert_eq!(host.advert_name, "DESK-PC");
    assert_eq!(host.game_profile("steam:570"), Some(PROFILE_ID));
    assert_eq!(host.preset_id.as_deref(), Some(PROFILE_ID));
    assert_eq!(host.pinned_presets, [PROFILE_ID]);
    let pick = host.profile.as_ref().unwrap();
    assert_eq!(
        (pick.id.as_str(), pick.display_name.as_str(), pick.remember),
        ("seat-2", "Kid", true)
    );
    assert!(host.wol_auto);
    assert_eq!(host.exit_action, ExitAction::Sleep);

    assert_eq!(state.profiles.len(), 1);
    let profile = &state.profiles[0];
    assert_eq!((profile.id.as_str(), profile.name.as_str()), (PROFILE_ID, "Couch"));
    assert_eq!(profile.accent.as_deref(), Some("#7c5cff"));
    assert_eq!(profile.overrides.bitrate_kbps, Some(40_000));
    assert_eq!(profile.overrides.codec.as_deref(), Some("hevc"));
    assert_eq!(
        (
            profile.overrides.present_priority.as_deref(),
            profile.overrides.smooth_buffer
        ),
        (Some("smooth"), Some(2))
    );
    assert_eq!(state, expected);
}

/// What is read and saved again is the same file.
#[test]
fn a_document_read_and_saved_again_keeps_its_bytes() {
    let folder = folder();
    for fixture in [SAVED, SAVED_WITH_ADDED_ADDRESSES] {
        folder.put("settings.json", fixture);
        let (state, readable) = read(&folder.dir.join("settings.json"));
        assert!(readable);
        save(&state.unwrap()).unwrap();
        assert_eq!(folder.text("settings.json"), fixture);
    }
}

/// A load that finds another build's version writes this one's, and nothing else moves.
#[test]
fn a_load_stamps_the_version_and_changes_nothing_else() {
    let folder = folder();
    folder.put("settings.json", SAVED);
    let state = load();
    assert_eq!(folder.text("settings.json"), stamped(SAVED));
    save(&state).unwrap();
    assert_eq!(folder.text("settings.json"), stamped(SAVED));
}

/// Saving a v0.2.0 document keeps every key and value it held. It gains the interface
/// size and the menu's sound font.
#[test]
fn a_v0_2_0_document_saves_back_whole() {
    let folder = folder();
    for fixture in [V020, V020_WITH_ADDED_ADDRESSES] {
        folder.put("settings.json", fixture);
        save(&load()).unwrap();
        let written: serde_json::Value = serde_json::from_str(&folder.text("settings.json")).unwrap();
        let mut expected: serde_json::Value = serde_json::from_str(&stamped(fixture)).unwrap();
        expected["settings"]["ui_scale_pct"] = 100.into();
        expected["settings"]["menu_sounds"] = "original".into();
        assert_eq!(written, expected);
    }
}

/// A pair that parses and matches is returned as the files hold it, and the files stay.
#[test]
fn a_usable_identity_is_read_not_rewritten() {
    let folder = folder();
    for (name, pem) in PEMS {
        folder.put(name, pem);
    }
    let (cert, key) = load_or_create_identity().unwrap();
    assert_eq!((cert.as_str(), key.as_str()), (PEMS[0].1, PEMS[1].1));
    let pq = load_or_create_pq_identity().unwrap();
    assert_eq!((pq.0.as_str(), pq.1.as_str()), (PEMS[2].1, PEMS[3].1));

    for (name, pem) in PEMS {
        assert_eq!(folder.text(name), pem, "{name} was rewritten");
    }
    let mut names = PEMS.map(|(name, _)| name.to_string());
    names.sort();
    assert_eq!(folder.names(), names, "no other file is made");
}
