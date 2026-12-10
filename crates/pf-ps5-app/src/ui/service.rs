//! The binary side of the console: the models the shell reads, and the commands it raises back.
//!
//! The shell never touches the network or the disk — it writes a [`ConsoleCmd`] and reads a
//! snapshot. Everything on this side either answers one of those commands or keeps the home
//! carousel's rows current, and all of it runs on the menu thread's tick except the blocking
//! parts, which go to a worker exactly as the desktop's `clients/session/src/console.rs` does.
//!
//! What this client cannot answer it says so about rather than faking: it has no per-host
//! clipboard flag and no platform-native screens, so those commands log and (where the shell
//! is waiting on something) post a notice.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pf_client_core::display_targets::{Pick, Targets};
use pf_client_core::library::GameOverrides;
use pf_client_core::trust::{self, Answered, HostEdit, TypedAdd};
use pf_console_ui::{
    ConsoleCmd, ConsoleHandles, HostAction, HostRow, LibraryGame, LibraryPhase, PairPhase, PairStatus, RequestKey,
    SpeedPhase, Stale, WakeStatus,
};
use punktfunk_core::client::{NativeClient, PairedHost, PqPin};
use punktfunk_core::PunktfunkError;

use crate::core::model::{GameEntry, KnownHost};
use crate::services::discovery::{DiscoveredHost, Discovery};
use crate::services::library::{self, GamesLoaded, LibraryError, DEFAULT_MGMT_PORT};
use crate::services::logs::{upload_to_host, HostTarget};
use crate::services::power::{self, PowerRights};
use crate::services::store::console::ConsoleStore;
use crate::services::store::{self, shared, ExitAction};
use crate::services::{budget, screens, wol};

/// How often every row is re-probed for its presence pip. Ten seconds is the desktop's
/// cadence; this `SoC` probes sequentially on one thread rather than in parallel, so the sweep
/// itself is the slow part, not the interval.
const SWEEP_EVERY: Duration = Duration::from_secs(10);

/// How often [`Service::tick`] does its work. The desktop's service loop runs at this cadence on
/// its own thread; here it shares the render loop, and rebuilding the rows means cloning the
/// document and allocating a `Vec<HostRow>` — sixty times a second on a console, for a
/// list that only changes when mDNS says so. Input is still handled every frame.
const SERVICE_EVERY: Duration = Duration::from_millis(100);

/// How long an advert counts after it was last heard: discovery re-asks at least every
/// `QUERY_MAX`, and a live host answers each time, so three missed answers mean it left.
const ADVERT_FOR: Duration = Duration::from_secs(3 * crate::services::discovery::QUERY_MAX.as_secs());

/// The wake loop's budget and cadence — the desktop's, so a host woken from the console and from a
/// laptop give up at the same moment.
const WAKE_TIMEOUT: Duration = Duration::from_secs(90);
const WAKE_RESEND_EVERY: Duration = Duration::from_secs(6);

/// What a finished pairing ceremony reports. The shell re-reads its rows from the document.
struct PairOutcome {
    /// The `Pair` or `RequestAccess` this answers.
    req: RequestKey,
    name: String,
    addr: String,
    port: u16,
    mgmt_port: Option<u16>,
    mac: Vec<String>,
    os: String,
    result: Result<PairedHost, String>,
}

/// A catalog profile as the shell's chip.
fn chip(p: &pf_client_core::presets::StreamPreset) -> pf_console_ui::PresetChip {
    pf_console_ui::PresetChip {
        id: p.id.clone(),
        name: p.name.clone(),
        accent: p.accent.clone(),
        // Speed test uses this; a pinned profile is the layer its host streams at,
        // so the shell must not write the global default instead.
        bitrate_kbps: p.overrides.bitrate_kbps,
        host_screen: p.overrides.host_screen.clone(),
    }
}

/// One host the sweep will ask about. A struct rather than a tuple because five fields in a
/// row is exactly where positional access stops being readable.
struct SweepTarget {
    key: String,
    /// The record as saved when the sweep began: every address it is asked at.
    host: trust::KnownHost,
    /// Where the host advertises on this network, asked before its saved address.
    advert: Option<(String, u16)>,
    mgmt: u16,
    fingerprint: Option<[u8; 32]>,
    /// The host's ML-DSA-87 pin, which picks the certificates the management calls go out on.
    pq: Option<PqPin>,
    /// Its last screens answer is older than [`screens::REFRESH_FLOOR`].
    screens_due: bool,
}

/// One host's sweep answer: is it up, and (for a paired one) what it lets this console do to it
/// and which screens it offers. `screens` is `None` when this round did not ask.
struct Swept {
    key: String,
    online: bool,
    rights: Option<PowerRights>,
    screens: Option<Option<Targets>>,
    /// The record asked and where it answered, for [`Service::settle_sweep`].
    asked: trust::KnownHost,
    found: Answered,
}

pub(crate) struct Service {
    handles: ConsoleHandles,
    pub(crate) store: Arc<ConsoleStore>,
    identity: (String, String),
    /// `None` if the mDNS daemon would not start — the carousel then shows saved hosts only.
    discovery: Option<Discovery>,
    /// Live adverts, one per `addr:port`, each with when it was last heard.
    discovered: Vec<(DiscoveredHost, Instant)>,
    /// Row key → last probe answer, and what that host offers. Both survive a sweep so a pip
    /// does not blink off while the next round runs.
    reachable: HashMap<String, bool>,
    rights: HashMap<String, PowerRights>,
    /// Row key → when its screens were last asked for, and the answer (`None`: no section).
    screens: HashMap<String, (Instant, Option<Targets>)>,
    /// Rows a pick's worker read back, under the row key.
    picked_tx: Sender<(String, Targets)>,
    picked: Receiver<(String, Targets)>,
    /// ML-DSA-87 pins a speed test's dial changed, under the host's name, for the store.
    pq_kept_tx: Sender<([u8; 32], PqPin)>,
    pq_kept: Receiver<([u8; 32], PqPin)>,
    sweep: Option<Receiver<Swept>>,
    last_sweep: Option<Instant>,
    /// What the sweep in flight asked and found, settled when it ends.
    swept: Vec<(trust::KnownHost, Answered)>,
    /// Typed addresses and the certificate that answered at each, from [`Self::save_host`].
    typed_tx: Sender<(HostEdit, Option<String>)>,
    typed: Receiver<(HostEdit, Option<String>)>,
    /// When [`Self::tick`] last did its work — see [`SERVICE_EVERY`].
    last_tick: Option<Instant>,
    rows_revision: Option<u64>,
    rows_dirty: bool,
    /// The library fetch in flight and the `FetchLibrary` it answers.
    games: Option<(RequestKey, Receiver<GamesLoaded>)>,
    /// The pin of the host whose library loaded last, and what that host set per game id.
    overrides: (String, HashMap<String, GameOverrides>),
    /// Covers as they arrive, encoded — see [`spawn_art`].
    art: Option<ArtReceiver>,
    pair: Option<Receiver<PairOutcome>>,
    /// The waiting `RequestAccess` and the flag a `CancelPair` under its key sets.
    pair_cancel: Option<(RequestKey, Arc<AtomicBool>)>,
    /// Set for the wake worker to see; taking it is how a cancel or a second wake stops it.
    wake_cancel: Option<Arc<AtomicBool>>,
    /// The console's input test is up: the menu loop feeds it the pads instead of menu moves.
    pad_test: bool,
}

impl Service {
    pub(crate) fn new(handles: ConsoleHandles, store: Arc<ConsoleStore>, identity: (String, String)) -> Self {
        // A host can leave without passing through this service — a reset or torn
        // `settings.json`, an address changed elsewhere — so its covers are reconciled on every
        // bring-up, not only when a host is forgotten here.
        store.with(|s| crate::services::art::reconcile_host_caches(&s.known_hosts));
        let (picked_tx, picked) = std::sync::mpsc::channel();
        let (pq_kept_tx, pq_kept) = std::sync::mpsc::channel();
        let (typed_tx, typed) = std::sync::mpsc::channel();
        Self {
            handles,
            store,
            identity,
            discovery: Discovery::start(),
            discovered: Vec::new(),
            reachable: HashMap::new(),
            rights: HashMap::new(),
            screens: HashMap::new(),
            picked_tx,
            picked,
            pq_kept_tx,
            pq_kept,
            sweep: None,
            last_sweep: None,
            swept: Vec::new(),
            typed_tx,
            typed,
            last_tick: None,
            rows_revision: None,
            rows_dirty: true,
            games: None,
            overrides: (String::new(), HashMap::new()),
            art: None,
            pair: None,
            pair_cancel: None,
            wake_cancel: None,
            pad_test: false,
        }
    }

    /// Whether the console's input test is on; see [`ConsoleCmd::PadTest`].
    pub(crate) fn pad_test(&self) -> bool {
        self.pad_test
    }

    /// One menu tick: fold in whatever the background answered, start a sweep if one is due,
    /// serve the shell's commands, and publish the rows.
    pub(crate) fn tick(&mut self) {
        // Commands are the one thing that must not wait for the cadence: they are a button
        // press, and the shell shows nothing until one is served.
        for cmd in self.handles.bus.drain() {
            self.rows_dirty = true;
            self.handle(cmd);
        }
        // Served commands' edits show this tick, not the next service one.
        if self.last_tick.is_none_or(|t| t.elapsed() >= SERVICE_EVERY) {
            self.last_tick = Some(Instant::now());
            self.service();
        }
        self.publish_rows();
    }

    /// The background's answers, on the service cadence: adverts, sweeps, games, art, pairing,
    /// the rows a screen pick read back, and the ML-DSA-87 pins a speed test's dial changed.
    fn service(&mut self) {
        if let Some(discovery) = &mut self.discovery {
            for host in discovery.poll() {
                self.rows_dirty = true;
                self.store.edit(|state| {
                    let mut changed = false;
                    for h in state.known_hosts.iter_mut().filter(|h| same_host(h, &host)) {
                        changed |= learn_advert(h, &host);
                    }
                    changed
                });
                self.discovered
                    .retain(|(d, _)| !(d.addr == host.addr && d.port == host.port));
                self.discovered.push((host, Instant::now()));
            }
        }
        let heard = self.discovered.len();
        self.discovered.retain(|(_, at)| at.elapsed() < ADVERT_FOR);
        self.rows_dirty |= self.discovered.len() != heard;
        self.drain_sweep();
        self.drain_typed();
        self.drain_games();
        self.drain_art();
        self.drain_pair();
        for (key, rows) in self.picked.try_iter() {
            self.screens.insert(key, (Instant::now(), Some(rows)));
            self.rows_dirty = true;
        }
        self.keep_pq_pins();
        if self.last_sweep.is_none_or(|t| t.elapsed() >= SWEEP_EVERY) {
            self.start_sweep();
        }
    }

    /// The adverts heard within [`ADVERT_FOR`].
    fn adverts(&self) -> impl Iterator<Item = &DiscoveredHost> {
        self.discovered.iter().map(|(d, _)| d)
    }

    /// Hands the shell fresh rows when an input changed: the document (its revision, bumped by
    /// every store edit) or this service's own state (`rows_dirty`).
    fn publish_rows(&mut self) {
        let revision = self.store.revision();
        if self.rows_dirty || self.rows_revision != Some(revision) {
            self.handles.console.set_hosts(self.rows());
            self.rows_revision = Some(revision);
            self.rows_dirty = false;
        }
    }

    /// Stop everything this service started. The wake worker is the only one that would
    /// outlive the menu — the rest end when their receiver drops with `self`.
    pub(crate) fn stop(&mut self) {
        if let Some(cancel) = self.wake_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        self.keep_pq_pins();
    }

    /// Save the ML-DSA-87 pins the speed tests sent back.
    fn keep_pq_pins(&mut self) {
        for (name, pin) in self.pq_kept.try_iter() {
            self.store
                .edit(|state| store::set_pq_pin(&mut state.known_hosts, name, Some(pin)));
        }
    }

    // ---- the models the shell reads ---------------------------------------------------

    /// The home carousel: saved hosts in the order they were added, which the shell sorts by
    /// the player's pick, each followed by its pinned profile cards, then discovered ones. A
    /// pinned card shares its host's live state; its key rides the profile id behind a NUL, as
    /// the desktop's does.
    // Inputs: persisted hosts/profiles, adverts, reachability, rights, screens.
    // Store revision and rows_dirty gate updates; game arrivals affect no row fields.
    fn rows(&self) -> Vec<HostRow> {
        let state = self.store.snapshot();
        let catalog = pf_client_core::presets::PresetsFile {
            version: pf_client_core::presets::PRESETS_VERSION,
            presets: state.profiles.clone(),
        };
        let hosts: Vec<(HostRow, Vec<HostRow>)> = state
            .known_hosts
            .iter()
            .map(|h| {
                let mut row = self.saved_row(h);
                row.bound_preset = h.preset_id.as_deref().and_then(|id| catalog.find_by_id(id)).map(chip);
                let pins = h
                    .resolved_pins(&catalog)
                    .into_iter()
                    .map(|p| HostRow {
                        key: format!("{}\0{}", row.key, p.id),
                        pin: Some(chip(p)),
                        bound_preset: None,
                        ..row.clone()
                    })
                    .collect();
                (row, pins)
            })
            .collect();
        let mut saved: Vec<HostRow> = hosts
            .into_iter()
            .flat_map(|(row, pins)| std::iter::once(row).chain(pins))
            .collect();
        let mut extra: Vec<HostRow> = self
            .adverts()
            .filter(|d| !state.known_hosts.iter().any(|h| same_host(h, d)))
            .map(discovered_row)
            .collect();
        extra.sort_by(|a, b| a.name.cmp(&b.name));
        saved.extend(extra);
        saved
    }

    /// The row of the paired host named `name`: where the menu re-enters after its stream.
    pub(crate) fn row_named(&self, name: [u8; 32]) -> Option<HostRow> {
        let state = self.store.snapshot();
        let known = &state.known_hosts[store::named(&state.known_hosts, name)?];
        known.is_paired().then(|| self.saved_row(known))
    }

    /// The row of the paired host at `i` in the document: where Start in opens.
    pub(crate) fn saved_row_at(&self, i: usize) -> Option<HostRow> {
        let state = self.store.snapshot();
        let known = state.known_hosts.get(i)?;
        known.is_paired().then(|| self.saved_row(known))
    }

    /// The row for a paired host by address, for a scripted run. `port` `None` takes the first.
    pub(crate) fn row_for(&self, addr: &str, port: Option<u16>) -> Option<HostRow> {
        let state = self.store.snapshot();
        let known = state
            .known_hosts
            .iter()
            .find(|h| h.addr == addr && port.is_none_or(|p| h.port == p) && h.is_paired())?;
        Some(self.saved_row(known))
    }

    fn saved_row(&self, h: &KnownHost) -> HostRow {
        let key = shared::known_host_key(h);
        let advert = self.adverts().find(|d| same_host(h, d));
        let online = advert.is_some() || self.reachable.get(&key).copied().unwrap_or(false);
        HostRow {
            // The store record's own id, which is what the shell's default host names.
            id: h.id.clone(),
            name: if h.name.is_empty() {
                h.addr.clone()
            } else {
                h.name.clone()
            },
            addr: h.addr.clone(),
            port: h.port,
            fp_hex: h.fp_hex.clone(),
            paired: h.is_paired(),
            saved: true,
            online,
            // The live advert first, then what was saved from an earlier one: reading only the
            // advert is how a host on a moved management port loses its library the moment
            // mDNS goes quiet.
            mgmt_port: advert
                .and_then(|d| d.mgmt_port)
                .or(h.mgmt_port)
                .unwrap_or(DEFAULT_MGMT_PORT),
            can_wake: !online && !h.mac.is_empty(),
            // OK on a sleeping host wakes it only while Auto-wake is on.
            auto_wake_off: !self.store.with(|s| s.settings.auto_wake),
            // This client has no per-host clipboard flag; see `ConsoleCmd::SetClipboard`.
            clipboard_sync: false,
            keep_addr: h.keep_addr,
            addrs: h.addr_rows(),
            last_used: h.last_used,
            os: advert
                .filter(|d| !d.os.is_empty())
                .map_or_else(|| h.os.clone(), |d| d.os.clone()),
            actions: self.rights.get(&key).copied().map(power_rows).unwrap_or_default(),
            pin: None,
            bound_preset: None,
            // Title id → profile id, straight off the record: the bind screen only compares
            // these against the catalog it was handed, and a dangling one resolves to nothing
            // there exactly as it does at launch.
            game_presets: h.game_presets.clone(),
            profile: h.profile.clone(),
            running: String::new(),
            // The host's last answer for this device. Only a paired host can be asked.
            screens: self
                .screens
                .get(&key)
                .filter(|_| h.is_paired())
                .and_then(|(_, t)| t.clone()),
            // No host runs on this console, so every row streams.
            local: false,
            key,
        }
    }

    // ---- the command bus ---------------------------------------------------------------

    fn handle(&mut self, cmd: ConsoleCmd) {
        match cmd {
            ConsoleCmd::FetchLibrary {
                addr,
                port,
                mgmt,
                fp_hex,
                req,
            } => self.fetch_library(&addr, port, mgmt, &fp_hex, req),
            ConsoleCmd::Pair {
                addr,
                port,
                pin,
                device_name,
                req,
            } => self.start_pair(addr, port, req, move |addr, port, id| {
                // Gated on somebody walking to their PC, so the long host budget.
                NativeClient::pair(
                    addr,
                    port,
                    (&id.0, &id.1),
                    pq_offer(),
                    &pin,
                    &device_name,
                    budget::HOST_WAIT,
                )
                .map_err(|e| crate::core::errors::pair_message(&e))
            }),
            // The host parks this console until its operator approves it or a `CancelPair` under
            // `req` withdraws it, held to the advertised fingerprint. Never streams. The console
            // offers a request only for a row with one.
            ConsoleCmd::RequestAccess {
                addr,
                port,
                fp_hex,
                device_name,
                req,
            } => {
                let pin = shared::parse_fp(&fp_hex);
                let cancel = Arc::new(AtomicBool::new(false));
                self.pair_cancel = Some((req.clone(), cancel.clone()));
                self.start_pair(addr, port, req, move |addr, port, id| {
                    let Some(pin) = pin else {
                        let e = PunktfunkError::InvalidArg("fingerprint");
                        return Err(crate::core::errors::access_message(&e));
                    };
                    NativeClient::request_access(
                        addr,
                        port,
                        (&id.0, &id.1),
                        pq_offer(),
                        pin,
                        &device_name,
                        budget::HOST_WAIT,
                        Some(cancel),
                    )
                    .map_err(|e| crate::core::errors::access_message(&e))
                });
            }
            // The Pair screen closed as it sent this, so the failure the withdrawal ends in
            // lands on no screen.
            ConsoleCmd::CancelPair { req } => {
                if let Some((_, cancel)) = self.pair_cancel.take_if(|(r, _)| *r == req) {
                    cancel.store(true, Ordering::SeqCst);
                }
            }
            ConsoleCmd::SendLogs {
                addr,
                mgmt,
                fp_hex,
                host_name,
            } => self.send_logs(addr, mgmt, &fp_hex, host_name),
            ConsoleCmd::HostAction {
                addr,
                mgmt,
                fp_hex,
                host_name,
                action_id,
                label,
            } => self.host_action(addr, mgmt, &fp_hex, host_name, action_id, label),
            ConsoleCmd::SaveHost { name, addr, port } => self.save_host(name, addr, port),
            ConsoleCmd::UpdateHost { key, name, addr, port } => self.update_host(&key, name, addr, port),
            ConsoleCmd::AddHostAddress { key, addr, port } => self.edit_addresses(&key, |h| h.give_addr(&addr, port)),
            ConsoleCmd::RemoveHostAddress { key, addr, port } => {
                self.edit_addresses(&key, |h| h.remove_addr(&addr, port))
            }
            ConsoleCmd::UseHostAddress { key, addr, port } => self.edit_addresses(&key, |h| h.move_to(&addr, port)),
            ConsoleCmd::ForgetHost { key } => self.forget_host(&key),
            ConsoleCmd::Wake { key, then_connect, req } => self.start_wake(&key, then_connect, req),
            // The shell closed the card as it sent this; clearing the slot here would close the
            // card of a `Wake` queued behind it.
            ConsoleCmd::CancelWake => self.stop(),
            ConsoleCmd::Probe => self.start_sweep(),
            ConsoleCmd::SpeedTest {
                key,
                addr,
                port,
                fp_hex,
                host_name,
            } => self.speed_test(key, addr, port, &fp_hex, host_name),
            // The pad grants and rumble tests are Android's `InputDevice` API.
            ConsoleCmd::PadAction { action, .. } => tracing::info!("console: no pad action {action} on this console"),
            ConsoleCmd::UnpairHost { key } => self.unpair_host(&key),
            ConsoleCmd::SavePreset { id, name, overrides } => self.save_preset(id, name, overrides),
            ConsoleCmd::DeletePreset { id } => self.delete_preset(&id),
            // The notices `build.rs` writes beside the crate, compiled in deflated: the ipk ships
            // no copy.
            ConsoleCmd::LoadLicenses => {
                const NOTICES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/notices.deflate"));
                let text = miniz_oxide::inflate::decompress_to_vec(NOTICES).map_or_else(
                    |e| format!("notices unavailable: {e:?}"),
                    |bytes| {
                        String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
                    },
                );
                self.handles.console.set_licenses(vec![pf_console_ui::LicenseSection {
                    heading: pf_l10n::client::about_third_party_heading().into(),
                    text,
                }]);
            }
            // Bind (or clear) one title's profile — the shell's "Profile" row on a
            // cover. The host half of the key is what addresses the record; the catalog itself
            // is only ever written by the per-game screen, so an id naming nothing is refused
            // rather than stored.
            ConsoleCmd::BindPreset {
                key,
                game: Some(game),
                preset_id: profile_id,
            } => self.bind_game_preset(&key, &game, profile_id.as_deref()),
            // The host's own default binding (`KnownHost::profile_id`); `None` clears it.
            ConsoleCmd::BindPreset {
                key,
                game: None,
                preset_id: profile_id,
            } => self.bind_host_profile(&key, profile_id),
            // Presentation only: which profiles ride as cards behind the host's tile.
            ConsoleCmd::SetPin { key, preset_id, pin } => self.set_pin(&key, preset_id, pin),
            ConsoleCmd::PadTest { on } => self.pad_test = on,
            ConsoleCmd::SetScreen {
                addr,
                mgmt,
                fp_hex,
                screen,
                topology,
                label,
            } => self.set_screen(addr, mgmt, fp_hex, Pick { screen, topology }, label),
            // Nothing to do: no status client (Resume badges stay off), no clipboard, no prompt
            // here, no title is endable or installable (`to_model`), the profile picker is off
            // (`ConsoleOptions::profiles`) so nothing is hidden, the PS5's card offers no Keep
            // address row, and no row is `local`.
            ConsoleCmd::RefreshRunning { .. }
            | ConsoleCmd::SetClipboard { .. }
            | ConsoleCmd::PromptAnswer { .. }
            | ConsoleCmd::EndGame { .. }
            | ConsoleCmd::Install { .. }
            | ConsoleCmd::FetchProfiles { .. }
            | ConsoleCmd::FetchAvatar { .. }
            | ConsoleCmd::WakeProfile { .. }
            | ConsoleCmd::SetProfile { .. }
            | ConsoleCmd::SetHidden { .. }
            | ConsoleCmd::FetchHidden { .. }
            | ConsoleCmd::SetKeepAddress { .. }
            | ConsoleCmd::LaunchLocal { .. } => {}
        }
    }

    /// Write a Screen row's pick on a worker, then read the host's rows back into the card. Only
    /// a refusal says anything: the pick itself shows once the rows come back.
    fn set_screen(&self, addr: String, mgmt: u16, fp_hex: String, pick: Pick, label: String) {
        // The console offers the section on paired hosts only, so a missing pin is a stale row.
        let Some(name) = shared::parse_fp(&fp_hex) else {
            return;
        };
        let (identity, pin) = self.mgmt_certs(Some(name));
        let p256_cert = self.identity.0.clone();
        let console = self.handles.console.clone();
        let picked = self.picked_tx.clone();
        std::thread::Builder::new()
            .name("pf-console-screen".into())
            .spawn(move || {
                if let Err(e) = screens::set_pick(&addr, mgmt, &p256_cert, (&identity, pin), &pick) {
                    tracing::warn!("console: screen pick {pick:?} refused: {e:?}");
                    console.set_notice(pf_l10n::client::hostcard_action_failed(&label, e));
                }
                // Whatever the answer, the rows may have moved. A miss keeps the old ones up.
                if let Some(rows) = screens::fetch(&addr, mgmt, &identity, pin) {
                    let _ = picked.send((fp_hex, rows));
                }
            })
            .ok();
    }

    /// Point one title at a catalog profile, or clear it. Refuses an id the catalog does not
    /// hold: the record must never name a profile nothing resolves, and the shell can only
    /// offer ids it was handed, so one that misses means the two went out of step.
    fn bind_game_preset(&self, key: &str, game: &str, profile_id: Option<&str>) {
        self.store.edit(|state| {
            if let Some(id) = profile_id {
                if !state.profiles.iter().any(|p| p.id == id) {
                    tracing::warn!(%id, "console: bind to a profile this document does not hold");
                    return false;
                }
            }
            let Some(i) = shared::find_known(&state.known_hosts, key) else {
                tracing::warn!(%key, "console: profile bind for an unknown host");
                return false;
            };
            let host = &mut state.known_hosts[i];
            if host.game_profile(game) == profile_id {
                return false;
            }
            host.bind_game_preset(game, profile_id);
            true
        });
    }

    /// The host's default binding, through the shared edit; the carousel re-reads on a change.
    fn bind_host_profile(&self, key: &str, profile_id: Option<String>) {
        self.store
            .edit(|state| shared::bind_host_profile(state, key, profile_id));
    }

    /// A pinned card on or off, through the shared edit; the carousel re-reads on a change.
    fn set_pin(&self, key: &str, profile_id: String, pin: bool) {
        self.store.edit(|state| shared::set_pin(state, key, profile_id, pin));
    }

    /// Drop both pinned certificates and keep the record: the next connect asks for a PIN
    /// again, and the row's key changes with its fingerprint.
    fn unpair_host(&self, key: &str) {
        self.store.edit(|state| {
            let Some(i) = shared::find_known(&state.known_hosts, key) else {
                tracing::warn!(%key, "console: unpair for an unknown host");
                return false;
            };
            state.known_hosts[i].unpair();
            // An unpaired host opens no library, so it is no default either.
            let id = state.known_hosts[i].id.clone();
            pf_client_core::start::clear_default(&mut state.settings, id.as_deref());
            true
        });
    }

    /// Create or replace one profile in the document; the shell reads its catalog from there.
    fn save_preset(&self, id: String, name: String, overrides: serde_json::Value) {
        let overrides = serde_json::from_value(overrides).unwrap_or_default();
        self.store.edit(|state| {
            match state.profiles.iter_mut().find(|p| p.id == id) {
                Some(p) => {
                    p.name = name;
                    p.overrides = overrides;
                }
                None => {
                    let mut p = pf_client_core::presets::StreamPreset::new(name);
                    p.id = id;
                    p.overrides = overrides;
                    state.profiles.push(p);
                }
            }
            true
        });
    }

    /// Drop one profile through the shared edit; the carousel re-reads on a change.
    fn delete_preset(&self, id: &str) {
        self.store.edit(|state| shared::delete_profile(state, id));
    }

    fn notice(&self, text: String) {
        self.handles.console.set_notice(text);
    }

    /// The identity and pin a management call to the host named `name` goes out with, from the
    /// pin its record holds ([`store::mgmt_certs`]). No name: P-256, unpinned.
    fn mgmt_certs(&self, name: Option<[u8; 32]>) -> ((String, String), Option<[u8; 32]>) {
        let held = name.and_then(|name| self.store.with(|s| store::held_pq(&s.known_hosts, name)));
        let (identity, pin) = store::mgmt_certs(&self.identity, name, held);
        (identity.clone(), pin)
    }

    // ---- library -----------------------------------------------------------------------

    /// What the host named `fp_hex` set for `game`, from its library as this menu loaded it.
    pub(crate) fn game_overrides(&self, fp_hex: &str, game: &str) -> Option<GameOverrides> {
        let (host, games) = &self.overrides;
        if pf_client_core::trust::same_pin(host, fp_hex) != Some(true) {
            return None;
        }
        games.get(game).cloned()
    }

    /// Answers under `req`: the model drops a list or phase for any fetch but the one the shell
    /// is on. A row with no name asks on P-256, unpinned.
    fn fetch_library(&mut self, addr: &str, port: u16, mgmt: u16, fp_hex: &str, req: RequestKey) {
        // `Loading`, and the posters a superseded fetch left go.
        self.handles.library.begin_fetch();
        // Dropping the old receivers cancels them.
        self.art = None;
        let (identity, pin) = self.mgmt_certs(shared::parse_fp(fp_hex));
        let rx = library::load_games_async(addr.to_string(), port, mgmt, identity, pin, budget::REQUEST);
        self.games = Some((req, rx));
    }

    fn drain_games(&mut self) {
        let Some((_, rx)) = &self.games else { return };
        let Ok(loaded) = rx.try_recv() else { return };
        let Some((req, _)) = self.games.take() else { return };
        let games = match loaded.result {
            Ok(games) => games,
            Err(e) => {
                tracing::warn!("console: library fetch failed: {e:?}");
                // Retry only what asking again could answer differently. A rejected certificate
                // does not become acceptable by repeating the question, and neither does an
                // identity this device can't load.
                let can_retry = matches!(
                    e,
                    LibraryError::Unreachable(_) | LibraryError::Timeout(_) | LibraryError::BadReply(_)
                );
                self.handles.library.set_phase(
                    &req,
                    LibraryPhase::Error {
                        title: pf_l10n::client::lib_load_failed().into(),
                        body: e.to_string(),
                        can_retry,
                    },
                );
                return;
            }
        };
        self.note_reachable(&loaded.host, loaded.port, true);
        self.overrides = (
            loaded.fingerprint.map(shared::hex).unwrap_or_default(),
            games
                .iter()
                .filter_map(|g| Some((g.id.clone(), g.overrides.clone()?)))
                .collect(),
        );
        self.handles.library.set_games(&req, to_model(&games));
        self.handles.library.set_stale(Stale::No);
        self.art = Some(spawn_art(
            loaded.host,
            loaded.mgmt_port,
            loaded.port,
            loaded.identity,
            loaded.fingerprint,
            games,
        ));
    }

    fn drain_art(&mut self) {
        let Some(rx) = &self.art else { return };
        // A budget keeps one tick short when a whole shelf of covers lands at once.
        let started = Instant::now();
        loop {
            if started.elapsed() >= ART_DRAIN_BUDGET {
                return;
            }
            let Some((id, bytes)) = rx.try_recv() else { return };
            self.handles.library.push_art(id, bytes);
        }
    }

    // ---- pairing -----------------------------------------------------------------------

    /// What a new record learns at `addr:port`: the name of the saved record there that the
    /// advert names (with no advert, an unpinned placeholder's), else the advert's, then the
    /// advert's management port, MACs and OS.
    fn advert_facts(&self, addr: &str, port: u16) -> (String, Option<u16>, Vec<String>, String) {
        let advert = self.adverts().find(|d| d.addr == addr && d.port == port);
        let state = self.store.snapshot();
        let saved = state
            .known_hosts
            .iter()
            .find(|h| h.addr == addr && h.port == port && advert.map_or(h.fp_hex.is_empty(), |d| same_host(h, d)));
        let name = saved
            .map(|h| h.name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| advert.map(|d| d.name.clone()))
            .unwrap_or_else(|| addr.to_string());
        let (mgmt_port, mac, os) = advert.map_or_else(
            || (None, Vec::new(), String::new()),
            |d| (d.mgmt_port, d.mac.clone(), d.os.clone()),
        );
        (name, mgmt_port, mac, os)
    }

    /// Run one pairing on its own thread: `ask` is the PIN ceremony or a request for access.
    /// Reports Busy under `req` now; [`Self::drain_pair`] reports Paired or Failed.
    fn start_pair(
        &mut self,
        addr: String,
        port: u16,
        req: RequestKey,
        ask: impl FnOnce(&str, u16, &(String, String)) -> Result<PairedHost, String> + Send + 'static,
    ) {
        let (name, mgmt_port, mac, os) = self.advert_facts(&addr, port);
        self.handles.console.set_pair(PairStatus {
            req: req.clone(),
            phase: PairPhase::Busy,
        });
        let (tx, rx) = std::sync::mpsc::channel();
        self.pair = Some(rx);
        let identity = self.identity.clone();
        std::thread::Builder::new()
            .name("pf-console-pair".into())
            .spawn(move || {
                let result = ask(&addr, port, &identity);
                // A failed send just means the ceremony was cancelled and nobody is listening.
                let _ = tx.send(PairOutcome {
                    req,
                    name,
                    addr,
                    port,
                    mgmt_port,
                    mac,
                    os,
                    result,
                });
            })
            .ok();
    }

    fn drain_pair(&mut self) {
        let Some(rx) = &self.pair else { return };
        let Ok(outcome) = rx.try_recv() else { return };
        self.pair = None;
        let req = outcome.req.clone();
        let paired = match &outcome.result {
            Ok(paired) => *paired,
            Err(e) => {
                tracing::warn!("console: pairing failed: {e}");
                let phase = PairPhase::Failed(e.clone());
                self.handles.console.set_pair(PairStatus { req, phase });
                return;
            }
        };
        tracing::info!("console: paired with {}:{}", outcome.addr, outcome.port);
        let key = self.remember_paired(outcome, paired);
        let phase = PairPhase::Paired { key };
        self.handles.console.set_pair(PairStatus { req, phase });
    }

    /// Save a host this console just paired with, returning its row key. Every record of the
    /// host keeps the ML-DSA-87 pin the pairing returned, or none: a pairing starts it over.
    fn remember_paired(&mut self, outcome: PairOutcome, paired: PairedHost) -> String {
        let key = shared::host_key(&shared::hex(paired.host), &outcome.addr, outcome.port);
        self.store.edit(|state| {
            // Bindings and collections stay with the record holding this pin, or ride over from
            // a placeholder at the address: `upsert_paired` carries them.
            let mut record = KnownHost {
                shared: pf_client_core::trust::KnownHost {
                    name: outcome.name,
                    addr: outcome.addr,
                    port: outcome.port,
                    mgmt_port: outcome.mgmt_port,
                    mac: outcome.mac,
                    os: outcome.os,
                    ..Default::default()
                },
                ..KnownHost::default()
            };
            record.set_fingerprint(paired.host);
            if let Some(fresh) = store::upsert_paired(&mut state.known_hosts, record) {
                store::seed_new_host_profiles(fresh, &mut state.profiles);
            }
            store::set_pq_pin(&mut state.known_hosts, paired.host, paired.pq);
            true
        });
        // It answered a handshake a moment ago, so the pip should not wait for the next sweep.
        self.last_sweep = None;
        key
    }

    // ---- the host list -----------------------------------------------------------------

    /// Saves a typed address by the shared store's rule (`trust::KnownHosts::add_answering`),
    /// once a worker has asked who answers there: [`Self::drain_typed`] takes the answer. The
    /// handshake proves the answerer holds the certificate it shows, so a saved host that
    /// answers gets the address on its card and pairs no second time.
    fn save_host(&mut self, name: String, addr: String, port: u16) {
        let edit = HostEdit::typed(name, addr, port);
        let tx = self.typed_tx.clone();
        std::thread::Builder::new()
            .name("pf-console-typed".into())
            .spawn(move || {
                let addr = edit.addr.as_deref().unwrap_or_default();
                let port = edit.port.unwrap_or_default();
                let who = NativeClient::probe_identity(addr, port, trust::ADD_PROBE_TIMEOUT);
                let _ = tx.send((edit, who.map(|fp| trust::hex(&fp))));
            })
            .ok();
    }

    fn drain_typed(&mut self) {
        let asked: Vec<_> = self.typed.try_iter().collect();
        for (edit, who) in asked {
            let mut joined = None;
            self.store.edit(|state| {
                let added = store::with_shared(&mut state.known_hosts, FRESH, |known| {
                    known.add_answering(&edit, who.as_deref())
                });
                match added {
                    Ok(TypedAdd::Joined { name, changed }) => {
                        joined = Some(name);
                        changed
                    }
                    Ok(TypedAdd::Saved(_)) => true,
                    Err(e) => {
                        tracing::warn!(error = %e, "console: typed host not saved");
                        false
                    }
                }
            });
            if let Some(name) = joined {
                self.notice(pf_l10n::client::hosts_address_joined(&name));
            }
            self.last_sweep = None;
        }
    }

    fn update_host(&mut self, key: &str, name: String, addr: String, port: u16) {
        let (addr, port) = typed(addr, port);
        let edited = self.store.edit(|state| {
            let Some(i) = shared::find_known(&state.known_hosts, key) else {
                return false;
            };
            // Edited in place rather than removed and re-added: the fingerprint, the learned
            // MAC and every per-game override hang off this record, and re-adding would
            // silently unpair a host somebody only renamed.
            let h = &mut state.known_hosts[i];
            h.name = if name.trim().is_empty() { addr.clone() } else { name };
            // A person's edit: the new address is theirs, in place of the one edited.
            h.apply_edit(&HostEdit {
                addr: Some(addr),
                port: Some(port),
                ..Default::default()
            });
            true
        });
        if edited {
            // The address may have moved, and its covers are keyed by it.
            self.last_sweep = None;
            self.store
                .with(|s| crate::services::art::reconcile_host_caches(&s.known_hosts));
        } else {
            tracing::warn!("console: edit for an unknown host ({key}) — ignoring");
        }
    }

    /// One edit of a saved host's Addresses list, by `f`, which says whether the record changed.
    fn edit_addresses(&mut self, key: &str, f: impl FnOnce(&mut KnownHost) -> bool) {
        let edited = self
            .store
            .edit(|state| shared::find_known(&state.known_hosts, key).is_some_and(|i| f(&mut state.known_hosts[i])));
        if edited {
            // The host may answer at another address now, and its covers are keyed by it.
            self.last_sweep = None;
            self.store
                .with(|s| crate::services::art::reconcile_host_caches(&s.known_hosts));
        }
    }

    fn forget_host(&mut self, key: &str) {
        let mut gone: Option<KnownHost> = None;
        self.store.edit(|state| {
            let Some(i) = shared::find_known(&state.known_hosts, key) else {
                return false;
            };
            let removed = state.known_hosts.remove(i);
            // A host the list no longer shows must not stay the default.
            pf_client_core::start::clear_default(&mut state.settings, removed.id.as_deref());
            gone = Some(removed);
            true
        });
        let Some(gone) = gone else {
            tracing::warn!("console: forget for an unknown host ({key}) — ignoring");
            return;
        };
        tracing::info!("console: forgot {} ({}:{})", gone.name, gone.addr, gone.port);
        // Its covers are keyed by host and would otherwise outlive the record. The cache walk
        // runs on the reconcile's own thread, off the render loop.
        self.store
            .with(|s| crate::services::art::reconcile_host_caches(&s.known_hosts));
        // It may still be advertising, in which case it comes straight back as a discovered
        // row — unsaved and unpaired, which is the honest state.
        self.last_sweep = None;
    }

    // ---- reachability, rights, wake ------------------------------------------------------

    fn start_sweep(&mut self) {
        if self.sweep.is_some() {
            return;
        }
        let state = self.store.snapshot();
        let targets: Vec<SweepTarget> = state
            .known_hosts
            .iter()
            .map(|h| {
                let key = shared::known_host_key(h);
                let screens_due = self
                    .screens
                    .get(&key)
                    .is_none_or(|(at, _)| at.elapsed() >= screens::REFRESH_FLOOR);
                let advert = self.adverts().find(|d| same_host(h, d));
                SweepTarget {
                    key,
                    host: h.shared.clone(),
                    advert: advert.map(|d| (d.addr.clone(), d.port)),
                    mgmt: h.mgmt_port.unwrap_or(DEFAULT_MGMT_PORT),
                    fingerprint: h.fingerprint(),
                    pq: h.pq(),
                    screens_due,
                }
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        self.last_sweep = Some(Instant::now());
        let (tx, rx) = std::sync::mpsc::channel();
        self.sweep = Some(rx);
        let p256 = self.identity.clone();
        // One thread for the whole sweep, one host after another: the host count is a
        // handful, and a thread per host would spike this SoC's three cores for a presence
        // dot. A host's own addresses are asked together (`trust::ask_known`), a few at most.
        std::thread::Builder::new()
            .name("pf-console-sweep".into())
            .spawn(move || {
                for t in targets {
                    let advert = |_: &trust::KnownHost| t.advert.clone();
                    let asked = std::slice::from_ref(&t.host);
                    let found = (trust::ask_known(asked, &advert, budget::PROBE).pop()).unwrap_or_default();
                    let online = found.at.is_some();
                    let at = found.at.as_ref().map_or(t.host.addr.as_str(), |(addr, _)| addr);
                    // Only a paired host that answered has anything to say about power or
                    // screens, and only that pairing's own access mask decides it.
                    let asks = online && t.fingerprint.is_some();
                    let (identity, pin) = store::mgmt_certs(&p256, t.fingerprint, t.pq);
                    let rights = asks
                        .then(|| power::probe_rights(at, t.mgmt, identity, pin).ok())
                        .flatten();
                    let screens = (asks && t.screens_due).then(|| screens::fetch(at, t.mgmt, identity, pin));
                    if tx
                        .send(Swept {
                            key: t.key,
                            online,
                            rights,
                            screens,
                            asked: t.host,
                            found,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            })
            .ok();
    }

    /// Writes what the finished sweep found by the shared store's rule
    /// (`trust::KnownHosts::settle`): a host moves to where it answered, and a card typed at
    /// an address a saved host answers folds into that host's card.
    fn settle_sweep(&mut self) {
        let (asked, found): (Vec<_>, Vec<_>) = std::mem::take(&mut self.swept).into_iter().unzip();
        let changed = self
            .store
            .edit(|state| store::with_shared(&mut state.known_hosts, FRESH, |known| known.settle(&asked, &found).1));
        if changed {
            // A card went or a host moved: the pips are for the list as it was.
            self.last_sweep = None;
        }
    }

    fn drain_sweep(&mut self) {
        let Some(rx) = &self.sweep else { return };
        let mut done = false;
        loop {
            match rx.try_recv() {
                Ok(s) => {
                    // A sweep repeats what is already shown far more often than it changes it.
                    if let Some(answer) = s.screens {
                        let old = self.screens.insert(s.key.clone(), (Instant::now(), answer.clone()));
                        self.rows_dirty |= old.map(|(_, t)| t) != Some(answer);
                    }
                    self.swept.push((s.asked, s.found));
                    let was_online = self.reachable.insert(s.key.clone(), s.online);
                    let old_rights = match s.rights {
                        Some(r) => self.rights.insert(s.key, r),
                        None => self.rights.remove(&s.key),
                    };
                    self.rows_dirty |= was_online != Some(s.online) || old_rights != s.rights;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }
        if done {
            self.sweep = None;
            self.settle_sweep();
        }
    }

    /// Whether this host answered its last check. Unknown counts as down: a host that has never
    /// been probed must not cost the exit budget on a connection that cannot complete.
    pub(crate) fn is_online(&self, h: &KnownHost) -> bool {
        self.adverts().any(|d| same_host(h, d))
            || self.reachable.get(&shared::known_host_key(h)).copied().unwrap_or(false)
    }

    /// Record what some other exchange already proved about a host, so the pip never sits
    /// behind evidence the app has in hand.
    fn note_reachable(&mut self, addr: &str, port: u16, online: bool) {
        let state = self.store.snapshot();
        let key = state
            .known_hosts
            .iter()
            .find(|h| h.addr == addr && h.port == port)
            .map_or_else(|| shared::host_key("", addr, port), shared::known_host_key);
        self.rows_dirty |= self.reachable.insert(key, online) != Some(online);
    }

    /// Reports each tick under `req`, onto the card the shell raised as it sent the `Wake`.
    fn start_wake(&mut self, key: &str, then_connect: bool, req: RequestKey) {
        self.stop();
        let Some(row) = self.rows().into_iter().find(|r| r.key == key) else {
            return;
        };
        let state = self.store.snapshot();
        let macs = shared::find_known(&state.known_hosts, key)
            .map(|i| state.known_hosts[i].mac.clone())
            .unwrap_or_default();
        if macs.is_empty() {
            self.notice(pf_l10n::console::console_dial_no_wake_address(&row.name));
            // Nothing to send: end the card the shell opened.
            self.handles.console.set_wake(Some(WakeStatus {
                req,
                key: row.key,
                name: row.name,
                seconds: 0,
                timed_out: true,
                online: false,
                then_connect,
            }));
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.wake_cancel = Some(cancel.clone());
        spawn_wake(self.handles.clone(), row, macs, then_connect, req, cancel);
    }

    fn host_action(&self, addr: String, mgmt: u16, fp_hex: &str, host_name: String, action_id: String, label: String) {
        let (identity, pin) = self.mgmt_certs(shared::parse_fp(fp_hex));
        let console = self.handles.console.clone();
        // A 202 is the last word: the host ends every session and acts a second later, so
        // there is nothing to poll and nothing to undo.
        std::thread::Builder::new()
            .name("pf-console-hostaction".into())
            .spawn(
                move || match power::invoke(&addr, mgmt, &identity, pin, &action_id, budget::REQUEST) {
                    Ok(()) => {
                        tracing::info!("console: {host_name} accepted {action_id}");
                        console.set_notice(pf_l10n::client::hostcard_action_sent_body(&host_name, &label));
                    }
                    Err(e) => {
                        tracing::warn!("console: {host_name} refused {action_id}: {e}");
                        console.set_notice(pf_l10n::client::hostcard_action_failed(&label, e));
                    }
                },
            )
            .ok();
    }

    /// Upload this console's log to one host.
    fn send_logs(&self, addr: String, mgmt: u16, fp_hex: &str, host_name: String) {
        // The shell offers the row on paired hosts only, so a missing pin is a stale row.
        let Some(name) = shared::parse_fp(fp_hex) else {
            return;
        };
        let (identity, pin) = self.mgmt_certs(Some(name));
        let target = HostTarget {
            name: host_name,
            addr,
            mgmt_port: mgmt,
            identity,
            pin,
        };
        let console = self.handles.console.clone();
        std::thread::Builder::new()
            .name("pf-console-sendlogs".into())
            .spawn(move || {
                let (Ok(line) | Err(line)) = upload_to_host(&target);
                console.set_notice(line);
            })
            .ok();
    }

    /// Measure the path to one host and report phases. Shell has already raised takeover. Only a
    /// dial pinned to a saved record offers the ML-DSA-87 identity; the pin the dial changed
    /// comes back for [`Self::service`] to keep there, whatever the measurement does.
    fn speed_test(&self, key: String, addr: String, port: u16, fp_hex: &str, host_name: String) {
        use crate::session::probe::{dial_speed_probe, run_speed_probe};
        use anyhow::Context as _;
        let identity = self.identity.clone();
        let pin = shared::parse_fp(fp_hex);
        let held = pin.and_then(|name| {
            self.store
                .with(|s| store::named(&s.known_hosts, name).map(|i| s.known_hosts[i].pq()))
        });
        let kept = self.pq_kept_tx.clone();
        let console = self.handles.console.clone();
        std::thread::Builder::new()
            .name("pf-console-speedtest".into())
            .spawn(move || {
                // `Measuring` raises the takeover; every poll after it feeds the shell's graph.
                console.advance_speed(&key, SpeedPhase::Measuring);
                let pq = held.map_or(Ok(None), |held| {
                    pf_client_core::trust::pq_trust_of(store::pq_identity(), held)
                });
                let client = pq
                    .context("speed test connect")
                    .and_then(|pq| dial_speed_probe(&addr, port, identity, pin, pq, budget::SPEED_TEST));
                let probe = client.and_then(|client| {
                    if let (Some(name), Some(changed)) = (pin, client.pq_pin) {
                        let _ = kept.send((name, changed));
                    }
                    run_speed_probe(&client, |o| {
                        console.advance_speed(
                            &key,
                            SpeedPhase::Progress {
                                kbps: o.throughput_kbps,
                            },
                        );
                    })
                });
                match probe {
                    Ok(r) => {
                        let kbps = r.outcome.throughput_kbps;
                        tracing::info!(
                            "console: speed test on {host_name} — {kbps} kbps, {:.1}% loss (confirmed={})",
                            r.outcome.loss_pct,
                            r.confirmed,
                        );
                        console.advance_speed(
                            &key,
                            SpeedPhase::Done {
                                throughput_kbps: kbps,
                                wall: false,
                                clean: None,
                                recommended_kbps: crate::core::model::recommended_bitrate_kbps(kbps),
                                findings: Vec::new(),
                            },
                        );
                    }
                    Err(e) => {
                        tracing::warn!("console: speed test on {host_name} failed: {e:#}");
                        let why = crate::core::errors::friendly(&e, pf_l10n::client::speedtest_start_failed());
                        console.advance_speed(&key, SpeedPhase::Failed(why));
                    }
                }
            })
            .ok();
    }
}

/// This device's ML-DSA-87 identity as a pairing offers it, or `None` when it can't be read:
/// the pairing stays on P-256.
fn pq_offer() -> Option<(&'static str, &'static str)> {
    store::pq_identity().map(|pq| (pq.0.as_str(), pq.1.as_str()))
}

/// Whether a saved record and a live advert are the same host. Two known pins settle it,
/// wherever each is: a host saved at its VPN address advertises at its address on this
/// network, and a dual-boot box's two systems share one address. The address decides only
/// when a side has no pin.
fn same_host(h: &KnownHost, d: &DiscoveredHost) -> bool {
    h.names(&d.fp_hex, "")
        .unwrap_or((h.addr.as_str(), h.port) == (d.addr.as_str(), d.port))
}

/// Copies what an advert carries onto the saved record of its host; `true` if anything changed.
/// It teaches a wake MAC but never replaces one: anything on the LAN can claim a host's address.
fn learn_advert(h: &mut KnownHost, d: &DiscoveredHost) -> bool {
    let mut changed = false;
    if h.mac.is_empty() && !d.mac.is_empty() {
        h.mac.clone_from(&d.mac);
        changed = true;
    }
    if !d.os.is_empty() && h.os != d.os {
        h.os.clone_from(&d.os);
        changed = true;
    }
    if d.mgmt_port.is_some_and(|p| p != 0) && h.mgmt_port != d.mgmt_port {
        h.mgmt_port = d.mgmt_port;
        changed = true;
    }
    changed
}

/// The two power rows this client renders, from the rights the host reported.
///
/// Built locally rather than passed through from the host's own `/api/v1/actions`, because
/// `services::power` trims that reply to the two flags it acts on — this client has never
/// rendered a host-named action generically, and inventing labels it did not read would be
/// worse than naming the two it does understand.
fn power_rows(rights: PowerRights) -> Vec<HostAction> {
    [
        (ExitAction::Sleep, pf_l10n::host::host_power_sleep(), false),
        (ExitAction::Shutdown, pf_l10n::host::host_power_shutdown(), true),
    ]
    .into_iter()
    .filter_map(|(action, label, danger)| {
        let id = action.action_id()?;
        rights.allows(action).then(|| HostAction {
            id: id.to_string(),
            label: label.to_string(),
            danger,
            available: true,
            unavailable_reason: String::new(),
        })
    })
    .collect()
}

/// The wake-and-wait loop: re-send the magic packet every 6 s, probe once a second, give up at
/// 90 s. Each tick lands under `req`, so only this wake's card takes it; the shell reads
/// `online`/`timed_out` and acts.
///
/// A cancelled worker writes nothing: the shell closed its card as it sent `CancelWake`, and a
/// fresh `Wake` has a card of its own.
fn spawn_wake(
    handles: ConsoleHandles,
    row: HostRow,
    macs: Vec<String>,
    then_connect: bool,
    req: RequestKey,
    cancel: Arc<AtomicBool>,
) {
    std::thread::Builder::new()
        .name("pf-console-wake".into())
        .spawn(move || {
            let last_ip = row.addr.parse::<Ipv4Addr>().ok();
            let started = Instant::now();
            let mut last_packet: Option<Instant> = None;
            loop {
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                let elapsed = started.elapsed();
                let timed_out = elapsed >= WAKE_TIMEOUT;
                if !timed_out && last_packet.is_none_or(|t| t.elapsed() >= WAKE_RESEND_EVERY) {
                    wol::wake_and_log(&macs, last_ip, &row.name);
                    last_packet = Some(Instant::now());
                }
                let online = punktfunk_core::client::NativeClient::probe(&row.addr, row.port, budget::PROBE);
                // Again after the probe, which blocks for up to `budget::PROBE` — where a cancel
                // against a sleeping host almost always lands.
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                handles.console.set_wake(Some(WakeStatus {
                    req: req.clone(),
                    key: row.key.clone(),
                    name: row.name.clone(),
                    seconds: elapsed.as_secs() as u32,
                    timed_out,
                    online,
                    then_connect,
                }));
                if online || timed_out {
                    // Awake → the shell connects and cancels; timed out → the card waits for
                    // Try Again, which spawns a fresh one. Either way this thread is done.
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .ok();
}

/// Fetch every title's poster in the background and hand the shell its bytes. One agent for
/// the whole run, so the covers cost one mTLS handshake rather than one each.
///
/// The shell decodes on its own worker, only the covers near the cursor, and caps how many it
/// holds. A cover decoded here bypasses that cap, so a large library would sit in memory whole.
///
/// Disk first (`services::art`): leaving a shelf and coming back re-asks for every cover, and over Wi-Fi that was ~10 MB and the whole
/// reason returning to the host list felt slow.
///
/// Held to the pin the library list itself was fetched under: covers come over the same mTLS lane,
/// and an unpinned agent would hand this console's client certificate — and the cover cache and image
/// decoder — to whoever answered at the host's address.
fn spawn_art(
    addr: String,
    mgmt: u16,
    port: u16,
    identity: (String, String),
    pin: Option<[u8; 32]>,
    games: Vec<GameEntry>,
) -> ArtReceiver {
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancelled.clone();
    std::thread::Builder::new()
        .name("pf-console-art".into())
        .spawn(move || {
            let Ok(agent) = library::agent(&identity, pin) else {
                return;
            };
            let mut cache = crate::services::art::CoverCache::new(&addr, port);
            let mut fetch = |game: &GameEntry| {
                cache.cached(&game.id).or_else(|| {
                    // Portrait, then header, then hero.
                    [&game.art.portrait, &game.art.header, &game.art.hero]
                        .into_iter()
                        .flatten()
                        .find_map(|path| match library::fetch_art(&agent, &addr, mgmt, path) {
                            // What the cache kept, not what came over the wire; bytes nothing here
                            // can decode fall through to the next kind of art.
                            Ok(bytes) => cache.store(&game.id, bytes),
                            Err(e) => {
                                tracing::debug!("console: art {path} for {}: {e}", game.id);
                                None
                            }
                        })
                })
            };
            // False once the shelf moved on: its channel closed, or it was cancelled.
            let send =
                |id: String, bytes: Vec<u8>| !worker_cancel.load(Ordering::Relaxed) && tx.send((id, bytes)).is_ok();
            let mut missed = Vec::new();
            for game in games {
                if worker_cancel.load(Ordering::Relaxed) {
                    return;
                }
                match fetch(&game) {
                    Some(bytes) => {
                        if !send(game.id, bytes) {
                            return;
                        }
                    }
                    None => missed.push(game),
                }
            }
            // A cover no candidate answered gets one more pass once the rest are in: a Wi-Fi
            // hiccup must not leave a title blank for the session.
            missed.retain(|g| {
                [&g.art.portrait, &g.art.header, &g.art.hero]
                    .iter()
                    .any(|p| p.is_some())
            });
            if missed.is_empty() {
                return;
            }
            std::thread::sleep(ART_RETRY_AFTER);
            for game in missed {
                if let Some(bytes) = fetch(&game) {
                    if !send(game.id, bytes) {
                        return;
                    }
                }
            }
        })
        .ok();
    ArtReceiver { rx, cancelled }
}

/// The row for a host answering mDNS that this console has not saved.
fn discovered_row(d: &DiscoveredHost) -> HostRow {
    HostRow {
        key: shared::host_key("", &d.addr, d.port),
        // Nothing saved to point at, so the shell hides "Make default host".
        id: None,
        name: d.name.clone(),
        addr: d.addr.clone(),
        port: d.port,
        // The advert's: it is what Request access pins while the host decides.
        fp_hex: d.fp_hex.clone(),
        paired: false,
        saved: false,
        // It is answering mDNS right now, which is the whole of what "online" claims.
        online: true,
        mgmt_port: d.mgmt_port.unwrap_or(DEFAULT_MGMT_PORT),
        can_wake: false,
        auto_wake_off: false,
        clipboard_sync: false,
        keep_addr: false,
        addrs: Vec::new(),
        last_used: None,
        os: d.os.clone(),
        // Unpaired: there is nothing it would let this console do to it.
        actions: Vec::new(),
        pin: None,
        bound_preset: None,
        game_presets: Default::default(),
        profile: None,
        // Needs `/api/v1/status`, which this client does not ask — the same reason
        // `LibraryGame::running` is false here. Empty renders as no line.
        running: String::new(),
        screens: None,
        local: false,
    }
}

/// Max time per tick to adopt art. Half a 60 Hz frame; a burst costs a visible beat, not a stall.
const ART_DRAIN_BUDGET: Duration = Duration::from_millis(8);

/// How long the covers that failed wait before their one retry.
const ART_RETRY_AFTER: Duration = Duration::from_secs(3);

struct ArtReceiver {
    rx: Receiver<(String, Vec<u8>)>,
    cancelled: Arc<AtomicBool>,
}

impl ArtReceiver {
    fn try_recv(&self) -> Option<(String, Vec<u8>)> {
        self.rx.try_recv().ok()
    }
}

impl Drop for ArtReceiver {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// The wire catalog in the shell's terms.
///
/// This client's `GameEntry` is thinner than the desktop's: no launcher role and no platform
/// string, so both are reported as unknown rather than guessed. `store` comes off the id,
/// which is store-qualified by contract (see [`shared::store_of`]).
fn to_model(games: &[GameEntry]) -> Vec<LibraryGame> {
    games
        .iter()
        .map(|g| LibraryGame {
            id: g.id.clone(),
            title: g.title.clone(),
            store: shared::store_of(&g.id).to_string(),
            launcher: false,
            icon: g.icon.clone().unwrap_or_default(),
            platform: None,
            stats: None,
            // Catalog detail the desktop's `GameEntry` carries and this client's does not, so
            // it is reported absent rather than guessed — the same rule as `launcher` above.
            developer: None,
            year: None,
            genres: Vec::new(),
            // Host state, and this client never asks for it — see `ConsoleCmd::RefreshRunning`.
            running: false,
            endable: false,
            // Plugin installs ride on the desktop's catalog; this one lists installed titles.
            install: None,
            overrides: g.overrides.clone(),
        })
        .collect()
}

/// A form's address as the store keeps it: bare, a pasted port in place of the field's.
fn typed(addr: String, port: u16) -> (String, u16) {
    let edit = HostEdit::typed(String::new(), addr, port);
    (edit.addr.unwrap_or_default(), edit.port.unwrap_or(port))
}

/// What a record the shared store makes starts with of this console's own: the defaults.
const FRESH: (bool, ExitAction) = (false, ExitAction::None);

#[cfg(test)]
mod tests {
    /// `base_url` brackets a bare IPv6 itself, and a pasted port is the one to dial.
    #[test]
    fn a_typed_address_is_stored_bare() {
        let typed = |addr: &str| super::typed(addr.into(), 9777);
        assert_eq!(typed(" desk.lan:9800 "), ("desk.lan".into(), 9800));
        assert_eq!(typed("[fd00::1]"), ("fd00::1".into(), 9777));
        assert_eq!(typed("192.168.1.20"), ("192.168.1.20".into(), 9777));
    }

    /// A host saved at its VPN address is the one advertising at home, not a second card.
    /// With no pin on the record, the address decides.
    #[test]
    fn an_advert_is_its_saved_host_by_pin_wherever_it_is() {
        use super::{same_host, DiscoveredHost, KnownHost};
        let pin = "ab".repeat(32);
        let advert = DiscoveredHost {
            name: "Desk".into(),
            addr: "192.168.1.9".into(),
            port: 9777,
            mgmt_port: None,
            mac: Vec::new(),
            os: String::new(),
            fp_hex: pin.clone(),
        };
        let mut saved = KnownHost::default();
        (saved.addr, saved.port, saved.fp_hex) = ("100.64.0.7".into(), 9777, pin);
        assert!(same_host(&saved, &advert));
        saved.fp_hex = "cd".repeat(32);
        saved.addr = "192.168.1.9".into();
        assert!(!same_host(&saved, &advert), "the other system at that address");
        saved.fp_hex.clear();
        assert!(same_host(&saved, &advert));
    }
}
