//! Pad samples into what the loops act on: wire input for the host, menu events or input-test
//! readings for the console, the dial's own presses, and the shortcuts. Pure: samples in,
//! events out.
//!
//! Each pad runs a shortcut [`Engine`] first; only what it forwards reaches the host or the
//! open dial. The defaults are `Client::Ps5`'s: the touchpad click stands in for Create.
//! The console keeps Create and PS, so Touchpad + L3 / R3 are Select and Guide ([`CHORDS`]).

use std::time::{Duration, Instant};

use pf_client_core::menu_nav::{MenuEvent, MenuNav, MenuSample};
use pf_client_core::overlay_actions::{OverlayConfig, RingPlatform, SlotId};
use pf_client_core::ring::RingCommand;
use pf_client_core::shortcuts::{resolve, Action, Binding, Client, Device, Engine, Event, Out, Phase};
use pf_console_ui::PadTestState;
use punktfunk_core::input::{gamepad, key_vk, InputEvent, InputKind};

use crate::core::dial::{PadDial, PadRoute};
use crate::core::model::GamepadType;
use pf_console_app::platform::{PadKind, PadSample};

/// Slots the console reports: one per signed-in user.
pub const SLOTS: usize = 4;

/// Every button bit a `DualSense` reports, for releases.
const BUTTONS: [u32; 18] = [
    gamepad::BTN_A,
    gamepad::BTN_B,
    gamepad::BTN_X,
    gamepad::BTN_Y,
    gamepad::BTN_BACK,
    gamepad::BTN_GUIDE,
    gamepad::BTN_START,
    gamepad::BTN_LS_CLICK,
    gamepad::BTN_RS_CLICK,
    gamepad::BTN_LB,
    gamepad::BTN_RB,
    gamepad::BTN_DPAD_UP,
    gamepad::BTN_DPAD_DOWN,
    gamepad::BTN_DPAD_LEFT,
    gamepad::BTN_DPAD_RIGHT,
    gamepad::BTN_TOUCHPAD,
    gamepad::BTN_MISC1,
    gamepad::BTN_PADDLE1,
];

/// The touchpad click held with one more button: that button's stand-in for a console-owned one.
/// Touchpad + L3 is Select, Touchpad + R3 is Guide.
const CHORDS: [(u32, u32); 2] = [
    (gamepad::BTN_LS_CLICK, gamepad::BTN_BACK),
    (gamepad::BTN_RS_CLICK, gamepad::BTN_GUIDE),
];

/// What one step produced besides wire input.
#[derive(Clone, Debug, PartialEq)]
pub enum Routed {
    /// A shortcut on this pad opened or closed the dial, or the dial's Back closed it.
    ToggleDial(u8),
    /// A press the open dial takes.
    Dial(MenuEvent),
    /// A shortcut ran one of the dial's commands.
    Command(RingCommand),
}

/// The ring blob's key combinations: id, then the keys as VKs.
type Keys = [(String, Vec<u8>)];

struct Slot {
    last: PadSample,
    /// Chord buttons that stay off the pad until they lift: letting go of L3 first must not
    /// turn the held touchpad into a click.
    swallowed: u32,
    dial: PadDial,
    shortcuts: Engine,
}

/// Per-slot state across samples.
pub struct PadRouter {
    slots: [Option<Slot>; SLOTS],
    /// What each pad's engine starts from.
    bindings: Vec<Binding>,
    keys: Vec<(String, Vec<u8>)>,
}

impl PadRouter {
    /// `shortcuts` and `overlay_actions` are the settings blobs; an empty one is the defaults.
    /// Keeps the bindings this console acts on: the dial, the commands [`command`] maps, and
    /// the ring's key combinations.
    pub fn new(shortcuts: &str, overlay_actions: &str) -> Self {
        let keys: Vec<(String, Vec<u8>)> = OverlayConfig::parse(overlay_actions, RingPlatform::Desktop)
            .shortcuts
            .into_iter()
            .filter_map(|s| {
                let vks: Option<Vec<u8>> = s.keys.iter().map(|k| key_vk(k)).collect();
                vks.filter(|v| !v.is_empty()).map(|v| (s.id, v))
            })
            .collect();
        let bindings = resolve(shortcuts, Client::Ps5, false, "")
            .bindings
            .into_iter()
            .filter(|b| match &b.action {
                Action::Ring => true,
                Action::Slot(SlotId::Shortcut(id)) => keys.iter().any(|(k, _)| k == id),
                Action::Slot(slot) => command(slot).is_some(),
                Action::Unknown(_) => false,
            })
            .collect();
        Self {
            slots: Default::default(),
            bindings,
            keys,
        }
    }

    /// Diffs one batch against the last. `dial_open` is whether the dial is up now; `kind` is
    /// the pad kind the session asked for (`Auto` mirrors the pad). Wire events land in `wire`.
    pub fn step(
        &mut self,
        batch: &[PadSample],
        now: Instant,
        dial_open: bool,
        kind: GamepadType,
        wire: &mut Vec<InputEvent>,
        routed: &mut Vec<Routed>,
    ) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            let pad = index as u8;
            let Some(sample) = batch.iter().find(|s| usize::from(s.slot) == index) else {
                if let Some(gone) = slot.take() {
                    gone.release(&self.keys, wire);
                    wire.push(remove_event(pad));
                }
                continue;
            };
            let state = slot.get_or_insert_with(|| {
                wire.extend(arrival_event(resolve_kind(kind, sample.kind), pad));
                Slot {
                    last: PadSample {
                        slot: sample.slot,
                        kind: sample.kind,
                        ..PadSample::default()
                    },
                    swallowed: 0,
                    dial: PadDial::default(),
                    shortcuts: Engine::new(&self.bindings, Device::Pad),
                }
            });
            diff(state, sample, now, dial_open, &self.keys, wire, routed);
        }
    }

    /// The dial opened: release what the host still holds from every pad, the left stick too.
    pub fn dial_opened(&mut self, wire: &mut Vec<InputEvent>) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if let Some(slot) = slot {
                let sent = slot.dial.opened();
                for bit in BUTTONS.into_iter().filter(|b| sent & b != 0) {
                    wire.push(bit_event(bit, false, index as u8));
                }
                for (axis, value) in [(gamepad::AXIS_LS_X, slot.last.lx), (gamepad::AXIS_LS_Y, slot.last.ly)] {
                    if value != 0 {
                        wire.push(axis_event(axis, 0, index as u8));
                    }
                }
            }
        }
    }

    /// The dial closed: a button still down on a pad stays the dial's until it lifts, and the
    /// host's left stick is centred, so the next sample sends a held one.
    pub fn dial_closed(&mut self) {
        for slot in self.slots.iter_mut().flatten() {
            slot.dial.closed(slot.last.buttons);
            (slot.last.lx, slot.last.ly) = (0, 0);
        }
    }

    /// Lets go of everything the host holds and forgets the pads, so the next step re-declares
    /// them. For focus loss and every way out of a stream.
    pub fn release_all(&mut self, wire: &mut Vec<InputEvent>) {
        for slot in &mut self.slots {
            if let Some(gone) = slot.take() {
                gone.release(&self.keys, wire);
            }
        }
    }
}

impl Slot {
    /// The engine's outputs: forwarded edges to the open dial or the host, lifts as releases,
    /// fired shortcuts to the loops or the host's keyboard.
    fn apply(
        &mut self,
        out: Vec<Out>,
        dial_open: bool,
        keys: &Keys,
        wire: &mut Vec<InputEvent>,
        routed: &mut Vec<Routed>,
    ) {
        for o in out {
            match o {
                Out::Forward(bit, down) => self.route(bit, down, dial_open, wire, routed),
                Out::Lift(bits) => {
                    for bit in bits {
                        self.route(bit, false, dial_open, wire, routed);
                    }
                }
                Out::Fire(Action::Ring, _) => routed.push(Routed::ToggleDial(self.last.slot)),
                Out::Fire(Action::Slot(SlotId::Shortcut(id)), phase) => {
                    if let Some((_, vks)) = keys.iter().find(|(k, _)| *k == id) {
                        key_events(vks, phase, wire);
                    }
                }
                Out::Fire(Action::Slot(slot), Phase::Once) => routed.extend(command(&slot).map(Routed::Command)),
                Out::Fire(..) => {}
            }
        }
    }

    /// One edge the engine let through: the open dial takes it, else the host. The dial also
    /// drops a release whose press it took, so the host never sees half a press.
    fn route(&mut self, bit: u32, down: bool, dial_open: bool, wire: &mut Vec<InputEvent>, routed: &mut Vec<Routed>) {
        match self.dial.button(bit, down, dial_open) {
            PadRoute::Forward => wire.push(bit_event(bit, down, self.last.slot)),
            PadRoute::Drop => {}
            PadRoute::Menu(MenuEvent::Back) => routed.push(Routed::ToggleDial(self.last.slot)),
            PadRoute::Menu(ev) => routed.push(Routed::Dial(ev)),
        }
    }

    /// The pad is going: the host lets go of its buttons and a held key combination, and its
    /// axes centre. Every button the host holds is one the engine forwarded or still owes.
    fn release(mut self, keys: &Keys, wire: &mut Vec<InputEvent>) {
        let out = self.shortcuts.flush();
        self.apply(out, false, keys, wire, &mut Vec::new());
        let last = self.last;
        let axes = [
            (gamepad::AXIS_LS_X, last.lx),
            (gamepad::AXIS_LS_Y, last.ly),
            (gamepad::AXIS_RS_X, last.rx),
            (gamepad::AXIS_RS_Y, last.ry),
            (gamepad::AXIS_LT, i16::from(last.lt)),
            (gamepad::AXIS_RT, i16::from(last.rt)),
        ];
        for (axis, value) in axes {
            if value != 0 {
                wire.push(axis_event(axis, 0, last.slot));
            }
        }
    }
}

/// The dial command a shortcut runs: only those `stream::run_command` acts on.
fn command(slot: &SlotId) -> Option<RingCommand> {
    match slot {
        SlotId::EndStream | SlotId::DisconnectLinger | SlotId::Stats => RingCommand::for_slot(slot),
        _ => None,
    }
}

/// A key combination on the host: every key down in order, up in reverse, or both for a tap.
fn key_events(vks: &[u8], phase: Phase, wire: &mut Vec<InputEvent>) {
    let key = |kind, vk: u8| InputEvent {
        kind,
        _pad: [0; 3],
        code: u32::from(vk),
        x: 0,
        y: 0,
        flags: 0,
    };
    if phase != Phase::Up {
        wire.extend(vks.iter().map(|&vk| key(InputKind::KeyDown, vk)));
    }
    if phase != Phase::Down {
        wire.extend(vks.iter().rev().map(|&vk| key(InputKind::KeyUp, vk)));
    }
}

pub(super) fn resolve_kind(setting: GamepadType, pad: PadKind) -> GamepadType {
    match (setting, pad) {
        (GamepadType::Auto, PadKind::DualSense) => GamepadType::DualSense,
        (GamepadType::Auto, PadKind::DualSenseEdge) => GamepadType::DualSenseEdge,
        (setting, _) => setting,
    }
}

/// A pad's buttons with each [`CHORDS`] pair replaced by the button it stands for. The pair stays
/// out of the result until each of its buttons lifts, so only a first press can reach the host.
fn fold_chords(swallowed: &mut u32, raw: u32) -> u32 {
    *swallowed &= raw;
    let mut stood_for = 0;
    for (partner, bit) in CHORDS {
        let pair = gamepad::BTN_TOUCHPAD | partner;
        if raw & pair == pair {
            *swallowed |= pair;
            stood_for |= bit;
        }
    }
    (raw & !*swallowed) | stood_for
}

/// One pad's sample against its last: the engine's due tick, its button edges, then the axes.
fn diff(
    state: &mut Slot,
    now: &PadSample,
    at: Instant,
    dial_open: bool,
    keys: &Keys,
    wire: &mut Vec<InputEvent>,
    routed: &mut Vec<Routed>,
) {
    let now = &PadSample {
        buttons: fold_chords(&mut state.swallowed, now.buttons),
        ..*now
    };
    let pad = state.last.slot;
    let out = state.shortcuts.tick(at);
    state.apply(out, dial_open, keys, wire, routed);
    let changed = state.last.buttons ^ now.buttons;
    for bit in BUTTONS.into_iter().filter(|b| changed & b != 0) {
        let ev = if now.buttons & bit != 0 {
            Event::Press(bit)
        } else {
            Event::Release(bit)
        };
        let out = state.shortcuts.step(ev, at);
        state.apply(out, dial_open, keys, wire, routed);
    }
    let axes = [
        (gamepad::AXIS_LS_X, state.last.lx, now.lx),
        (gamepad::AXIS_LS_Y, state.last.ly, now.ly),
        (gamepad::AXIS_RS_X, state.last.rx, now.rx),
        (gamepad::AXIS_RS_Y, state.last.ry, now.ry),
    ];
    for (axis, was, is) in axes {
        if was == is {
            continue;
        }
        if axis == gamepad::AXIS_LS_X || axis == gamepad::AXIS_LS_Y {
            // The dial aims with the menu convention, +y down. It follows the stick while closed
            // too, so it opens on where the stick already is.
            let value = if axis == gamepad::AXIS_LS_Y {
                is.saturating_neg()
            } else {
                is
            };
            let aim = state.dial.left_stick(axis == gamepad::AXIS_LS_X, value, dial_open);
            if dial_open {
                routed.extend(aim.map(Routed::Dial));
                continue;
            }
        }
        wire.push(axis_event(axis, i32::from(is), pad));
    }
    for (axis, was, is) in [
        (gamepad::AXIS_LT, state.last.lt, now.lt),
        (gamepad::AXIS_RT, state.last.rt, now.rt),
    ] {
        if was != is {
            wire.push(axis_event(axis, i32::from(is), pad));
        }
    }
    state.last = *now;
}

/// The pads folded into the one sample the shared menu synthesizer steps: buttons OR'd, the
/// stick from whichever is furthest off centre.
pub fn menu_sample(batch: &[PadSample]) -> MenuSample {
    let mut out = MenuSample::default();
    let mut best = -1i64;
    for s in batch {
        let b = |bit: u32| s.buttons & bit != 0;
        for (o, v) in out.buttons.iter_mut().zip([
            b(gamepad::BTN_A),
            b(gamepad::BTN_B),
            b(gamepad::BTN_X),
            b(gamepad::BTN_Y),
            b(gamepad::BTN_LB),
            b(gamepad::BTN_RB),
        ]) {
            *o |= v;
        }
        for (o, v) in out.dpad.iter_mut().zip([
            b(gamepad::BTN_DPAD_UP),
            b(gamepad::BTN_DPAD_DOWN),
            b(gamepad::BTN_DPAD_LEFT),
            b(gamepad::BTN_DPAD_RIGHT),
        ]) {
            *o |= v;
        }
        let mag = i64::from(s.lx).pow(2) + i64::from(s.ly).pow(2);
        if mag > best {
            best = mag;
            out.lx = s.lx;
            // The synthesizer reads +y as down; the wire's +y is up.
            out.ly = s.ly.saturating_neg();
        }
    }
    out
}

/// The input test's name for each button bit; the console's legend draws them per pad.
const TEST_NAMES: [(u32, &str); 21] = [
    (gamepad::BTN_A, "A"),
    (gamepad::BTN_B, "B"),
    (gamepad::BTN_X, "X"),
    (gamepad::BTN_Y, "Y"),
    (gamepad::BTN_LB, "LB"),
    (gamepad::BTN_RB, "RB"),
    (gamepad::BTN_BACK, "Back"),
    (gamepad::BTN_START, "Start"),
    (gamepad::BTN_GUIDE, "Guide"),
    (gamepad::BTN_LS_CLICK, "LS"),
    (gamepad::BTN_RS_CLICK, "RS"),
    (gamepad::BTN_DPAD_UP, "Up"),
    (gamepad::BTN_DPAD_DOWN, "Down"),
    (gamepad::BTN_DPAD_LEFT, "Left"),
    (gamepad::BTN_DPAD_RIGHT, "Right"),
    (gamepad::BTN_TOUCHPAD, "Touchpad"),
    (gamepad::BTN_MISC1, "Misc"),
    (gamepad::BTN_PADDLE1, "R4"),
    (gamepad::BTN_PADDLE2, "L4"),
    (gamepad::BTN_PADDLE3, "R5"),
    (gamepad::BTN_PADDLE4, "L5"),
];

/// The input test's reading: buttons held on any pad, a trigger past half travel as held, and
/// the axes of the pad pushed furthest, sticks -1..1 with +y down and triggers 0..1.
pub fn pad_test_state(batch: &[PadSample]) -> PadTestState {
    let mut buttons = 0;
    let mut triggers = [false; 2];
    let mut axes = [0.0f32; 6];
    let mut furthest = -1.0;
    for s in batch {
        let stick = |v: i16| (f32::from(v) / 32767.0).clamp(-1.0, 1.0);
        let pad = [
            stick(s.lx),
            -stick(s.ly),
            stick(s.rx),
            -stick(s.ry),
            f32::from(s.lt) / 255.0,
            f32::from(s.rt) / 255.0,
        ];
        buttons |= s.buttons;
        triggers[0] |= pad[4] > 0.5;
        triggers[1] |= pad[5] > 0.5;
        let reach: f32 = pad.iter().map(|v| v * v).sum();
        if reach > furthest {
            furthest = reach;
            axes = pad;
        }
    }
    let mut held: Vec<String> = TEST_NAMES
        .iter()
        .filter(|(bit, _)| buttons & bit != 0)
        .map(|(_, name)| (*name).to_string())
        .collect();
    held.extend(
        ["LT", "RT"]
            .into_iter()
            .zip(triggers)
            .filter(|(_, on)| *on)
            .map(|(name, _)| name.to_string()),
    );
    let axes = ["LX", "LY", "RX", "RY", "LT", "RT"]
        .into_iter()
        .zip(axes)
        .map(|(name, v)| (name.to_string(), v))
        .collect();
    PadTestState { held, axes, pref: None }
}

/// The console's pad input: menu moves, or the input test's readings while it is on.
#[derive(Default)]
pub struct MenuPads {
    nav: MenuNav,
    /// The reading last handed to the test; `Some` exactly while the test runs.
    sent: Option<PadTestState>,
}

impl MenuPads {
    /// One poll. While `testing` no menu event comes out, and a reading that changed comes back
    /// for the console. After the test, what is still held counts as already down, not pressed.
    pub fn poll(
        &mut self,
        batch: &[PadSample],
        now: Instant,
        testing: bool,
        out: &mut Vec<MenuEvent>,
    ) -> Option<PadTestState> {
        if testing {
            let reading = pad_test_state(batch);
            if self.sent.as_ref() == Some(&reading) {
                return None;
            }
            self.sent = Some(reading.clone());
            return Some(reading);
        }
        if self.sent.take().is_some() {
            self.nav.reset();
        }
        self.nav.poll(&menu_sample(batch), now, out);
        None
    }
}

/// A tap of one system button on the host's pad, as edges due from `now`. Quick Access
/// (`MISC1`) goes as Guide held and then A, the chord Steam reads on a pad without the button.
pub fn tap(bit: u32, pad: u8, now: Instant) -> Vec<(Instant, InputEvent)> {
    let press = pf_client_core::shortcuts::TAP_PRESS;
    let edge = |bit, down, after| (now + after, bit_event(bit, down, pad));
    if bit == gamepad::BTN_MISC1 {
        return vec![
            edge(gamepad::BTN_GUIDE, true, Duration::ZERO),
            edge(gamepad::BTN_A, true, press),
            edge(gamepad::BTN_A, false, press * 2),
            edge(gamepad::BTN_GUIDE, false, press * 2),
        ];
    }
    vec![edge(bit, true, Duration::ZERO), edge(bit, false, press)]
}

pub fn bit_event(bit: u32, pressed: bool, pad: u8) -> InputEvent {
    InputEvent {
        kind: InputKind::GamepadButton,
        _pad: [0; 3],
        code: bit,
        x: i32::from(pressed),
        y: 0,
        flags: u32::from(pad),
    }
}

/// Sticks in the wire's range and sign (+y up), triggers 0..=255.
pub fn axis_event(axis: u32, value: i32, pad: u8) -> InputEvent {
    InputEvent {
        kind: InputKind::GamepadAxis,
        _pad: [0; 3],
        code: axis,
        x: value,
        y: 0,
        flags: u32::from(pad),
    }
}

/// Declares pad `pad`'s kind to the host. `None` for `Auto`: the host's own choice is what it means.
pub fn arrival_event(kind: GamepadType, pad: u8) -> Option<InputEvent> {
    let pref = kind.to_core();
    if pref == punktfunk_core::config::GamepadPref::Auto {
        return None;
    }
    Some(InputEvent {
        kind: InputKind::GamepadArrival,
        _pad: [0; 3],
        code: u32::from(pref.to_u8()),
        x: 0,
        y: 0,
        flags: punktfunk_core::input::encode_gamepad_arrival(pad, 0),
    })
}

/// Pad `pad` is gone: the host tears its virtual device down.
pub fn remove_event(pad: u8) -> InputEvent {
    InputEvent {
        kind: InputKind::GamepadRemove,
        _pad: [0; 3],
        code: 0,
        x: 0,
        y: 0,
        flags: punktfunk_core::input::encode_gamepad_remove(pad, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pf_client_core::menu_nav::MenuDir;
    use pf_client_core::shortcuts::HOLD;
    use std::time::Duration;

    const TOUCHPAD: u32 = gamepad::BTN_TOUCHPAD;
    /// `Client::Ps5`'s End stream hold.
    const EXIT: u32 = gamepad::BTN_LB | gamepad::BTN_RB | gamepad::BTN_START | TOUCHPAD;

    fn router() -> PadRouter {
        PadRouter::new("", "")
    }

    /// Steam reads Quick Access on a pad without the button as Guide held, then A.
    #[test]
    fn a_quick_access_tap_holds_guide_before_it_presses_a() {
        let now = Instant::now();
        let edges = |bit| -> Vec<(u32, bool, Duration)> {
            tap(bit, 2, now)
                .into_iter()
                .map(|(due, ev)| {
                    assert_eq!(ev.flags, 2, "the tap lands on the pad that asked");
                    (ev.code, ev.x == 1, due - now)
                })
                .collect()
        };
        let press = pf_client_core::shortcuts::TAP_PRESS;
        assert_eq!(
            edges(gamepad::BTN_MISC1),
            [
                (gamepad::BTN_GUIDE, true, Duration::ZERO),
                (gamepad::BTN_A, true, press),
                (gamepad::BTN_A, false, press * 2),
                (gamepad::BTN_GUIDE, false, press * 2),
            ]
        );
        assert_eq!(
            edges(gamepad::BTN_GUIDE),
            [
                (gamepad::BTN_GUIDE, true, Duration::ZERO),
                (gamepad::BTN_GUIDE, false, press)
            ]
        );
    }

    fn pad(buttons: u32) -> PadSample {
        PadSample {
            slot: 0,
            kind: PadKind::DualSense,
            buttons,
            ..PadSample::default()
        }
    }

    fn step(router: &mut PadRouter, batch: &[PadSample], at: Instant, open: bool) -> (Vec<InputEvent>, Vec<Routed>) {
        let (mut wire, mut routed) = (Vec::new(), Vec::new());
        router.step(batch, at, open, GamepadType::Auto, &mut wire, &mut routed);
        (wire, routed)
    }

    #[test]
    fn a_new_pad_arrives_as_a_dualsense_and_presses_go_out_once() {
        let mut r = router();
        let t = Instant::now();
        let (wire, _) = step(&mut r, &[pad(0)], t, false);
        assert_eq!(wire.len(), 1);
        assert_eq!(wire[0].kind, InputKind::GamepadArrival);
        let (wire, _) = step(&mut r, &[pad(gamepad::BTN_A)], t, false);
        assert_eq!(wire, [bit_event(gamepad::BTN_A, true, 0)]);
        let (wire, _) = step(&mut r, &[pad(gamepad::BTN_A)], t, false);
        assert!(wire.is_empty(), "a held button is not re-sent");
    }

    #[test]
    fn a_vanished_pad_releases_then_leaves() {
        let mut r = router();
        let t = Instant::now();
        step(&mut r, &[pad(gamepad::BTN_A)], t, false);
        let (wire, _) = step(&mut r, &[], t, false);
        assert_eq!(wire, [bit_event(gamepad::BTN_A, false, 0), remove_event(0)]);
    }

    #[test]
    fn touchpad_and_cross_open_the_dial_and_cross_never_reaches_the_host() {
        let mut r = router();
        let t = Instant::now();
        step(&mut r, &[pad(0)], t, false);
        let (wire, _) = step(&mut r, &[pad(TOUCHPAD)], t, false);
        assert_eq!(wire, [bit_event(TOUCHPAD, true, 0)]);
        let (wire, routed) = step(&mut r, &[pad(TOUCHPAD | gamepad::BTN_A)], t, false);
        assert_eq!(
            wire,
            [bit_event(TOUCHPAD, false, 0)],
            "the host lets go of the touchpad"
        );
        assert_eq!(routed, [Routed::ToggleDial(0)]);
        let (wire, _) = step(&mut r, &[pad(0)], t, true);
        assert!(wire.is_empty(), "the chord's releases stay local");
    }

    #[test]
    fn touchpad_with_l3_or_r3_is_select_or_guide_and_the_pair_never_lands_after_it() {
        const LS: u32 = gamepad::BTN_LS_CLICK;
        const RS: u32 = gamepad::BTN_RS_CLICK;
        let mut r = router();
        let t = Instant::now();
        step(&mut r, &[pad(0)], t, false);
        let (wire, _) = step(&mut r, &[pad(TOUCHPAD)], t, false);
        assert_eq!(wire, [bit_event(TOUCHPAD, true, 0)], "alone it is the host's click");
        let (wire, _) = step(&mut r, &[pad(TOUCHPAD | LS)], t, false);
        assert_eq!(
            wire,
            [bit_event(gamepad::BTN_BACK, true, 0), bit_event(TOUCHPAD, false, 0)],
            "Select goes down, the host lets go of the touchpad, L3 never goes"
        );
        let (wire, _) = step(&mut r, &[pad(TOUCHPAD)], t, false);
        assert_eq!(
            wire,
            [bit_event(gamepad::BTN_BACK, false, 0)],
            "no click when L3 lifts first"
        );
        let (wire, _) = step(&mut r, &[pad(TOUCHPAD | RS)], t, false);
        assert_eq!(wire, [bit_event(gamepad::BTN_GUIDE, true, 0)]);
        let (wire, _) = step(&mut r, &[pad(RS)], t, false);
        assert_eq!(
            wire,
            [bit_event(gamepad::BTN_GUIDE, false, 0)],
            "no R3 when the touchpad lifts first"
        );
        let (wire, _) = step(&mut r, &[pad(0)], t, false);
        assert!(wire.is_empty(), "the chord's releases stay local");
    }

    #[test]
    fn the_open_dial_takes_presses_and_back_closes_it() {
        let mut r = router();
        let t = Instant::now();
        step(&mut r, &[pad(0)], t, true);
        let (wire, routed) = step(&mut r, &[pad(gamepad::BTN_DPAD_RIGHT)], t, true);
        assert!(wire.is_empty());
        assert_eq!(routed, [Routed::Dial(MenuEvent::Move(MenuDir::Right))]);
        let (wire, routed) = step(&mut r, &[pad(gamepad::BTN_B)], t, true);
        assert!(wire.is_empty());
        assert_eq!(routed, [Routed::ToggleDial(0)]);
    }

    #[test]
    fn the_exit_chord_ends_the_stream_once_after_its_hold() {
        let mut r = router();
        let t = Instant::now();
        let (wire, _) = step(&mut r, &[pad(EXIT)], t, false);
        assert!(
            !wire.contains(&bit_event(TOUCHPAD, true, 0)),
            "the completing press waits"
        );
        let (_, routed) = step(&mut r, &[pad(EXIT)], t + Duration::from_millis(500), false);
        assert!(routed.is_empty());
        let (wire, routed) = step(&mut r, &[pad(EXIT)], t + HOLD, false);
        assert_eq!(routed, [Routed::Command(RingCommand::EndStream)]);
        assert!(
            wire.contains(&bit_event(gamepad::BTN_START, false, 0)),
            "the rest of the chord lifts"
        );
        assert!(!wire.contains(&bit_event(TOUCHPAD, true, 0)));
        let (_, routed) = step(&mut r, &[pad(EXIT)], t + HOLD * 2, false);
        assert!(routed.is_empty(), "re-arms only after a release");
    }

    #[test]
    fn a_key_combination_taps_on_the_host_and_an_action_this_console_lacks_is_game_input() {
        let shortcuts = r#"{"v":1,"bindings":[
            {"on":"pad","keys":["touchpad","y"],"do":"shortcut:s1"},
            {"on":"pad","keys":["touchpad","x"],"do":"mic"}]}"#;
        let ring = r#"{"v":2,"shortcuts":[{"id":"s1","keys":["alt","tab"]}]}"#;
        let mut r = PadRouter::new(shortcuts, ring);
        let t = Instant::now();
        step(&mut r, &[pad(TOUCHPAD)], t, false);
        let key = |kind, name| InputEvent {
            kind,
            _pad: [0; 3],
            code: u32::from(key_vk(name).unwrap()),
            x: 0,
            y: 0,
            flags: 0,
        };
        let (wire, _) = step(&mut r, &[pad(TOUCHPAD | gamepad::BTN_Y)], t, false);
        assert_eq!(
            wire,
            [
                bit_event(TOUCHPAD, false, 0),
                key(InputKind::KeyDown, "alt"),
                key(InputKind::KeyDown, "tab"),
                key(InputKind::KeyUp, "tab"),
                key(InputKind::KeyUp, "alt"),
            ]
        );
        let (wire, routed) = step(&mut r, &[pad(TOUCHPAD | gamepad::BTN_X)], t, false);
        assert_eq!(wire, [bit_event(gamepad::BTN_X, true, 0)], "the console has no mic");
        assert!(routed.is_empty());
    }

    #[test]
    fn release_all_centres_sticks_and_lifts_buttons() {
        let mut r = router();
        let t = Instant::now();
        let held = PadSample {
            lx: 1000,
            rt: 200,
            ..pad(gamepad::BTN_B)
        };
        step(&mut r, &[held], t, false);
        let mut wire = Vec::new();
        r.release_all(&mut wire);
        assert!(wire.contains(&bit_event(gamepad::BTN_B, false, 0)));
        assert!(wire.contains(&axis_event(gamepad::AXIS_LS_X, 0, 0)));
        assert!(wire.contains(&axis_event(gamepad::AXIS_RT, 0, 0)));
    }

    #[test]
    fn the_dial_takes_a_held_left_stick_from_the_host_until_it_closes() {
        let mut r = router();
        let t = Instant::now();
        let held = PadSample { lx: 20_000, ..pad(0) };
        step(&mut r, &[held], t, false);
        let mut wire = Vec::new();
        r.dial_opened(&mut wire);
        assert_eq!(wire, [axis_event(gamepad::AXIS_LS_X, 0, 0)], "the host lets go");
        let (wire, routed) = step(&mut r, &[PadSample { ly: -20_000, ..held }], t, true);
        assert!(wire.is_empty(), "the open dial keeps the stick");
        assert_eq!(routed.len(), 1, "it aims from both axes at once");
        r.dial_closed();
        let (wire, _) = step(&mut r, &[held], t, false);
        assert_eq!(
            wire,
            [axis_event(gamepad::AXIS_LS_X, 20_000, 0)],
            "the host gets it back"
        );
    }

    #[test]
    fn the_menu_sample_flips_y_and_ors_buttons() {
        let a = PadSample {
            ly: 20_000,
            ..pad(gamepad::BTN_A)
        };
        let b = PadSample {
            slot: 1,
            ..pad(gamepad::BTN_DPAD_LEFT)
        };
        let s = menu_sample(&[a, b]);
        assert!(s.buttons[0] && s.dpad[2]);
        assert_eq!(s.ly, -20_000);
    }

    #[test]
    fn the_test_reading_names_buttons_holds_triggers_past_half_and_flips_y() {
        let a = PadSample {
            ly: 32767,
            lt: 128,
            rt: 127,
            ..pad(TOUCHPAD | gamepad::BTN_B)
        };
        let b = PadSample {
            slot: 1,
            rx: 100,
            ..pad(gamepad::BTN_PADDLE4)
        };
        let r = pad_test_state(&[a, b]);
        assert_eq!(r.held, ["B", "Touchpad", "L5", "LT"]);
        let axis = |name: &str| r.axes.iter().find(|(n, _)| n == name).unwrap().1;
        assert_eq!(axis("LY"), -1.0, "the wire's up is the console's -y");
        assert_eq!(axis("RX"), 0.0, "axes come from the pad pushed furthest");
        assert!((axis("LT") - 128.0 / 255.0).abs() < 1e-6);
    }

    #[test]
    fn the_test_takes_the_pads_from_the_menu_until_it_ends() {
        let mut m = MenuPads::default();
        let t = Instant::now();
        let mut out = Vec::new();
        m.poll(&[pad(0)], t, false, &mut out);
        let first = m.poll(&[pad(gamepad::BTN_B)], t, true, &mut out);
        assert_eq!(first.map(|r| r.held), Some(vec!["B".to_string()]));
        assert!(
            m.poll(&[pad(gamepad::BTN_B)], t, true, &mut out).is_none(),
            "an unchanged reading waits"
        );
        assert!(m
            .poll(&[pad(gamepad::BTN_B | gamepad::BTN_DPAD_DOWN)], t, true, &mut out)
            .is_some());
        assert!(out.is_empty(), "no menu event while the test is on");
        assert!(m.poll(&[pad(gamepad::BTN_B)], t, false, &mut out).is_none());
        m.poll(&[pad(0)], t, false, &mut out);
        assert!(out.is_empty(), "the B held to leave is not a Back");
        m.poll(&[pad(gamepad::BTN_A)], t, false, &mut out);
        assert_eq!(out, [MenuEvent::Confirm]);
    }
}
