//! A launch on its way to a stream: the connect thread, what it dialled, and the plan for
//! leaving the title afterwards.

use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result};
use punktfunk_core::client::PqPin;
use punktfunk_core::config::{CompositorPref, Mode};
use punktfunk_core::quic::v2::hello::ScreenWish;

use crate::core::model::{ConnectTarget, GamepadType, Persisted};
use crate::core::settings::ConsoleSettings;
use crate::services::power::ExitPlan;
use crate::services::store::console::ConsoleStore;
use crate::services::store::{self, shared};
use crate::session::{self, Media};
use crate::ui::service::Service;

/// A connect in flight. Dropping it cancels the attempt and winds a landed session down off the
/// calling thread.
pub(super) struct PendingConnect {
    handle: Option<std::thread::JoinHandle<Result<session::Connected>>>,
    attempt: Arc<session::ConnectAttempt>,
}

impl PendingConnect {
    pub(super) fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(std::thread::JoinHandle::is_finished)
    }

    /// The connect's end, and what its dial changed of the host's ML-DSA-87 pin, which the
    /// caller keeps whatever the end.
    pub(super) fn join(mut self) -> (std::thread::Result<Result<session::Connected>>, Option<PqPin>) {
        let ended = self.handle.take().expect("pending connect handle").join();
        (ended, self.attempt.pq_pin())
    }
}

impl Drop for PendingConnect {
    fn drop(&mut self) {
        let Some(handle) = self.handle.take() else { return };
        self.attempt.cancel();
        let joiner = std::thread::spawn(move || {
            if let Ok(Ok(connected)) = handle.join() {
                super::teardown(connected);
            }
        });
        let mut abandoned = ABANDONED.lock().unwrap_or_else(PoisonError::into_inner);
        abandoned.retain(|j| !j.is_finished());
        abandoned.push(joiner);
    }
}

/// Joiners left by dropped connects. Only the exit waits on them: the host refuses a power
/// action while a session it holds for us is still live.
static ABANDONED: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

pub(super) fn await_abandoned() {
    let abandoned = std::mem::take(&mut *ABANDONED.lock().unwrap_or_else(PoisonError::into_inner));
    for joiner in abandoned {
        let _ = joiner.join();
    }
}

/// A launch handed from the menu to the stream loop.
pub(super) struct ConnectOutcome {
    pub connected: Result<session::Connected>,
    /// What was dialled, so a lost link can be dialled again.
    pub target: ConnectTarget,
    pub settings: store::Settings,
}

/// The mode to ask for: the document's explicit pick, or the console's own output where it
/// says "Native" (`0`). A Native rate is the output's exact one, 119.88 Hz say; a picked rate
/// is whole hertz. The host refuses a 0×0 request.
pub(super) fn stream_mode(settings: &store::Settings, native: Mode) -> Mode {
    let explicit = !settings.match_window && settings.width != 0 && settings.height != 0;
    let native_rate = settings.refresh_hz == 0;
    let whole = Mode {
        width: if explicit { settings.width } else { native.width },
        height: if explicit { settings.height } else { native.height },
        refresh_hz: if native_rate {
            native.refresh_hz
        } else {
            settings.refresh_hz
        },
        refresh_mhz: 0,
    };
    if native_rate {
        whole.stating(native.refresh_mhz)
    } else {
        whole
    }
}

/// Starts the connect on its own thread.
pub(super) fn spawn(
    media: &Media,
    identity: (String, String),
    target: ConnectTarget,
    settings: store::Settings,
    native: Mode,
) -> Result<PendingConnect> {
    let attempt = Arc::new(session::ConnectAttempt::default());
    let worker_attempt = attempt.clone();
    let media = media.clone();
    std::thread::Builder::new()
        .name("pf-connect".into())
        .spawn(move || {
            let mut mode = stream_mode(&settings, native);
            if let Some(o) = &target.overrides {
                let max = punktfunk_core::render_scale::max_dimension(&settings.codec);
                mode = punktfunk_core::game_overrides::fit(mode, native, o, max);
            }
            tracing::info!("requesting {}x{}@{}", mode.width, mode.height, mode.refresh_hz);
            session::connect(
                &session::ConnectParams {
                    host: target.host,
                    port: target.port,
                    mode,
                    bitrate_kbps: settings.bitrate_kbps,
                    pyrowave_bpp_x100: settings.pyrowave_bpp_x100(),
                    hdr_enabled: settings.hdr_enabled,
                    ten_bit_sdr: settings.ten_bit_sdr,
                    audio_channels: settings.audio_channels,
                    identity,
                    pin: Some(target.fingerprint),
                    pq: target.pq,
                    offer_pq: target.saved,
                    launch: target.launch,
                    profile: target.profile,
                    timeout: crate::services::budget::CONNECT,
                    codec: settings.codec_pref(),
                    compositor: CompositorPref::from_name(&settings.compositor).unwrap_or(CompositorPref::Auto),
                    gamepad_type: settings.gamepad_type(),
                    // Pad-only: the host draws the cursor.
                    cursor_capture: true,
                    // Bit 0 is haptics, and they follow the pad: the settings' haptics row is
                    // not offered on a console whose every pad has coils. The pad's speaker
                    // has no port here.
                    pad_audio_caps: u8::from(media.audio.haptics()),
                    present_priority: pf_console_app::session::timeline::queued_present_priority(&settings),
                    screen_wish: ScreenWish::parse(&settings.host_screen),
                },
                &media,
                &worker_attempt,
            )
        })
        .map(|handle| PendingConnect {
            handle: Some(handle),
            attempt,
        })
        .context("spawn connect thread")
}

/// What the console committed to launch.
pub(super) struct Launch {
    pub addr: String,
    pub port: u16,
    pub fp_hex: String,
    pub launch: Option<String>,
    pub preset: Option<String>,
    pub profile: Option<String>,
    /// What the host set for the game, from the library it was picked in.
    pub overrides: Option<pf_client_core::library::GameOverrides>,
}

/// A connect in flight with what it dialled and the session settings.
pub(super) type Started = (PendingConnect, ConnectTarget, store::Settings);

/// Resolves a launch against the document and starts its connect.
pub(super) fn start(
    store: &Arc<ConsoleStore>,
    media: &Media,
    identity: &(String, String),
    want: &Launch,
    native: Mode,
    overlay: Option<&pf_client_core::presets::SettingsOverlay>,
) -> Result<Started> {
    let state = store.snapshot();
    let target = target_of(&state, want)?;
    let mut settings = shared::launch_settings(
        &state,
        &want.fp_hex,
        &want.addr,
        want.port,
        want.launch.as_deref(),
        want.preset.as_deref(),
    );
    if let Some(overlay) = overlay {
        settings = overlay.apply(&settings);
        settings.clamp_to_caps();
        tracing::info!(
            "test run: settings for this run codec={} bitrate_kbps={} {}x{}@{} pyrowave_bpp={} hdr={}",
            settings.codec,
            settings.bitrate_kbps,
            settings.width,
            settings.height,
            settings.refresh_hz,
            settings.pyrowave_bpp,
            settings.hdr_enabled,
        );
    }
    if let Some(o) = &target.overrides {
        settings.apply_game_overrides(o);
    }
    // "Automatic" mirrors the pad in hand, which on this console is a DualSense.
    if settings.gamepad_type() == GamepadType::Auto {
        settings.set_gamepad_type(GamepadType::DualSense);
    }
    let handle = spawn(media, identity.clone(), target.clone(), settings.clone(), native)?;
    Ok((handle, target, settings))
}

/// What `want` dials: the saved record's name and ML-DSA-87 pin, else the name the row carries.
fn target_of(state: &Persisted, want: &Launch) -> Result<ConnectTarget> {
    let known = shared::resolve(&state.known_hosts, &want.fp_hex, &want.addr, want.port).map(|i| &state.known_hosts[i]);
    let fingerprint = known
        .and_then(crate::core::model::KnownHost::fingerprint)
        .or_else(|| shared::parse_fp(&want.fp_hex))
        .context("that host isn't paired with this console yet")?;
    Ok(ConnectTarget {
        host: want.addr.clone(),
        port: want.port,
        fingerprint,
        pq: known.and_then(|h| h.pq()),
        saved: state.named(&fingerprint).is_some(),
        launch: want.launch.clone(),
        profile: want.profile.clone(),
        overrides: want.overrides.clone(),
    })
}

/// What to do on the way out to `host`, the one streamed last: only a host that answered its
/// last reachability check, since a host already down costs the whole budget. The plan names the
/// host; its certificates are read when it runs, so a pin a later dial kept is used.
pub(super) fn exit_plan(service: &Service, identity: &(String, String), host: Option<[u8; 32]>) -> Option<ExitPlan> {
    let state = service.store.snapshot();
    let known = state.named(&host?)?;
    known.exit_action.action_id()?;
    if !service.is_online(known) {
        tracing::debug!("exit action skipped: {} was not reachable", known.addr);
        return None;
    }
    Some(ExitPlan {
        addr: known.addr.clone(),
        mgmt_port: known.mgmt_port.unwrap_or(crate::services::library::DEFAULT_MGMT_PORT),
        identity: identity.clone(),
        name: known.fingerprint()?,
        action: known.exit_action,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A launch dials the saved record's name with the ML-DSA-87 pin it holds. A row with
    /// another pin at that address is another host: a dual-boot box's other system.
    #[test]
    fn a_target_carries_the_records_pin() {
        let mut state = Persisted::default();
        let mut host = crate::core::model::KnownHost::default();
        (host.addr, host.port) = ("10.0.0.2".into(), 9777);
        host.set_fingerprint([1; 32]);
        host.set_pq(Some(PqPin::Confirmed([2; 32])));
        state.known_hosts.push(host);
        let want = |addr: &str, fp: [u8; 32]| Launch {
            addr: addr.into(),
            port: 9777,
            fp_hex: shared::hex(fp),
            launch: None,
            preset: None,
            profile: None,
            overrides: None,
        };
        let target = target_of(&state, &want("10.0.0.7", [1; 32])).unwrap();
        assert_eq!(
            (target.fingerprint, target.pq, target.saved),
            ([1; 32], Some(PqPin::Confirmed([2; 32])), true),
            "found by its pin, wherever the row says it is"
        );
        let sibling = target_of(&state, &want("10.0.0.2", [3; 32])).unwrap();
        assert_eq!((sibling.fingerprint, sibling.pq, sibling.saved), ([3; 32], None, false));
    }

    /// "Native" (0) dials the console's output; an explicit pick dials itself.
    #[test]
    fn a_native_mode_dials_the_output() {
        let output = Mode {
            width: 3840,
            height: 2160,
            refresh_hz: 120,
            refresh_mhz: 0,
        };
        let mut s = store::Settings::default();
        assert_eq!(stream_mode(&s, output), output);
        s.width = 1920;
        s.height = 1080;
        s.refresh_hz = 60;
        assert_eq!(
            stream_mode(&s, output),
            Mode {
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                refresh_mhz: 0,
            }
        );
    }

    /// A 119.88 Hz output is asked for as that under Native, at any size; a picked rate is whole.
    #[test]
    fn a_native_rate_is_the_outputs_exact_one() {
        let output = Mode::exact(3840, 2160, 119_880);
        let mut s = store::Settings::default();
        assert_eq!(stream_mode(&s, output).millihz(), 119_880);
        s.width = 1920;
        s.height = 1080;
        let sized = stream_mode(&s, output);
        assert_eq!((sized.width, sized.refresh_hz, sized.millihz()), (1920, 120, 119_880));
        s.refresh_hz = 60;
        assert_eq!(stream_mode(&s, output).millihz(), 60_000);
    }
}
