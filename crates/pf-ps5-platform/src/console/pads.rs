//! Pads through `UserService` and `scePad`: one handle per signed-in user, re-scanned once a second.

use std::time::{Duration, Instant};

use pf_console_app::platform::{PadFeedback, PadSample, Pads};
use pf_console_app::services::store::Settings;
use pf_ps5_sys::pad::*;
use pf_ps5_sys::user::*;

const RESCAN: Duration = Duration::from_secs(1);

/// The scePad calls whose last answer each pad remembers.
#[derive(Clone, Copy)]
enum Call {
    LightBar,
    TriggerL2,
    TriggerR2,
    Rumble,
    VibrationMode,
}

const CALL_NAMES: [&str; 5] = ["light bar", "L2 effect", "R2 effect", "rumble", "vibration mode"];

struct Open {
    user: i32,
    handle: i32,
    /// Indexed by [`Call`]: 0, or the code scePad last refused with.
    answers: [i32; CALL_NAMES.len()],
    /// The button word scePad last reported, for the debug log.
    buttons: u32,
}

impl Open {
    /// Logs an answer only when it differs from this pad's last one for the same call.
    fn note(&mut self, slot: usize, call: Call, rc: i32) {
        let rc = rc.min(0);
        if std::mem::replace(&mut self.answers[call as usize], rc) == rc {
            return;
        }
        let name = CALL_NAMES[call as usize];
        if rc == 0 {
            tracing::info!("pad: slot {slot} {name} accepted again");
        } else {
            tracing::warn!("pad: slot {slot} {name} refused: {}", pf_ps5_sys::sce_error(rc));
        }
    }
}

pub struct Ps5Pads {
    slots: [Option<Open>; 4],
    scanned: Option<Instant>,
}

impl Ps5Pads {
    pub fn new() -> anyhow::Result<Self> {
        // SAFETY: plain init calls with no arguments that outlive them.
        unsafe {
            let rc = sceUserServiceInitialize(std::ptr::null());
            if rc != 0 && rc != ERROR_ALREADY_INITIALIZED {
                anyhow::bail!("sceUserServiceInitialize: {}", pf_ps5_sys::sce_error(rc));
            }
            let rc = scePadInit();
            anyhow::ensure!(rc == 0, "scePadInit: {}", pf_ps5_sys::sce_error(rc));
        }
        Ok(Self {
            slots: Default::default(),
            scanned: None,
        })
    }

    /// Opens a pad for every signed-in user and closes those whose user left.
    fn rescan(&mut self) {
        let mut list = SceUserServiceLoginUserIdList::default();
        // SAFETY: `list` is a live 16-byte out-parameter.
        if unsafe { sceUserServiceGetLoginUserIdList(&mut list) } != 0 {
            return;
        }
        for (index, (slot, &user)) in self.slots.iter_mut().zip(list.user_id.iter()).enumerate() {
            match (slot.as_ref(), user) {
                (Some(open), u) if open.user == u => {}
                (Some(open), _) => {
                    // SAFETY: closing a handle this struct opened.
                    unsafe { scePadClose(open.handle) };
                    tracing::info!("pad: user {:#x} left", open.user);
                    *slot = None;
                }
                (None, USER_ID_INVALID) => {}
                (None, u) => {
                    // SAFETY: a signed-in user id, the standard port, no param.
                    let handle = unsafe { scePadOpen(u, PORT_STANDARD, 0, std::ptr::null()) };
                    if handle < 0 {
                        // Right after launch scePadOpen can fail for a while; the next scan retries.
                        tracing::debug!("pad: open for user {u:#x}: {}", pf_ps5_sys::sce_error(handle));
                        continue;
                    }
                    // SAFETY: a handle just opened.
                    let (mode, motion) = unsafe {
                        (
                            scePadSetVibrationMode(handle, VIBRATION_MODE_RUMBLE),
                            scePadSetMotionSensorState(handle, true),
                        )
                    };
                    tracing::info!(
                        "pad: user {u:#x} on handle {handle}, motion sensor {}",
                        pf_ps5_sys::sce_error(motion)
                    );
                    let mut open = Open {
                        user: u,
                        handle,
                        answers: Default::default(),
                        buttons: 0,
                    };
                    open.note(index, Call::VibrationMode, mode);
                    *slot = Some(open);
                }
            }
        }
    }
}

impl Pads for Ps5Pads {
    fn poll(&mut self, out: &mut Vec<PadSample>) {
        if self.scanned.is_none_or(|t| t.elapsed() >= RESCAN) {
            self.scanned = Some(Instant::now());
            self.rescan();
        }
        for (i, open) in self.slots.iter_mut().enumerate() {
            let Some(open) = open else { continue };
            let mut data = ScePadData::default();
            // SAFETY: a live handle and a 120-byte out-parameter.
            let rc = unsafe { scePadReadState(open.handle, &mut data) };
            if rc != 0 {
                tracing::debug!("pad: slot {i} read refused: {}", pf_ps5_sys::sce_error(rc));
                continue;
            }
            if std::mem::replace(&mut open.buttons, data.buttons) != data.buttons {
                tracing::debug!("pad: slot {i} buttons {:#010x}", data.buttons);
            }
            if let Some(sample) = crate::pad_map::sample(i as u8, &data) {
                out.push(sample);
            }
        }
    }

    fn feedback(&mut self, slot: u8, feedback: &PadFeedback) {
        let slot = usize::from(slot);
        let Some(open) = self.slots.get_mut(slot).and_then(Option::as_mut) else {
            return;
        };
        let handle = open.handle;
        // SAFETY: a live handle; every parameter is a local that outlives its call.
        unsafe {
            match feedback {
                PadFeedback::Rumble { low, high } => {
                    let p = ScePadVibrationParam {
                        large_motor: crate::pad_map::motor(*low),
                        small_motor: crate::pad_map::motor(*high),
                    };
                    open.note(slot, Call::Rumble, scePadSetVibration(handle, &p));
                }
                PadFeedback::Light { r, g, b } => {
                    // The game's colour first: only a colour scePad refuses is raised.
                    let set = |[r, g, b]: [u8; 3]| {
                        let p = ScePadLightBarParam { r, g, b, reserved: 255 };
                        scePadSetLightBar(handle, &p)
                    };
                    let asked = [*r, *g, *b];
                    let mut rc = set(asked);
                    let raised = crate::pad_map::light(asked);
                    if rc < 0 && raised != asked {
                        // Once a process: the line that proves the floor on this console.
                        static FIRST: std::sync::Once = std::sync::Once::new();
                        FIRST.call_once(|| {
                            let code = pf_ps5_sys::sce_error(rc);
                            tracing::info!("pad: light bar {asked:?} refused: {code}, sent {raised:?}");
                        });
                        rc = set(raised);
                    }
                    open.note(slot, Call::LightBar, rc);
                }
                PadFeedback::Trigger { which, effect } => {
                    if let Some(p) = crate::triggers::param(*which, effect) {
                        let call = if p.trigger_mask == TRIGGER_L2 {
                            Call::TriggerL2
                        } else {
                            Call::TriggerR2
                        };
                        open.note(slot, call, scePadSetTriggerEffect(handle, &p));
                    }
                }
                // A game's Switch rumble report: the host never sends one to a DualSense.
                PadFeedback::Hd(_) => {}
                PadFeedback::Haptics(on) => {
                    // The motors stop before the coils change hands.
                    let still = ScePadVibrationParam::default();
                    open.note(slot, Call::Rumble, scePadSetVibration(handle, &still));
                    let mode = if *on {
                        VIBRATION_MODE_HAPTICS
                    } else {
                        VIBRATION_MODE_RUMBLE
                    };
                    let rc = scePadSetVibrationMode(handle, mode);
                    open.note(slot, Call::VibrationMode, rc);
                }
            }
        }
    }

    /// Puts every pad on its motors. A menu cue plays on the coils, and a pad the console refused
    /// to switch back after it stays silent when a game rumbles.
    fn stream_starts(&mut self, _settings: &Settings) {
        for (slot, open) in self.slots.iter_mut().enumerate() {
            let Some(open) = open else { continue };
            // SAFETY: a live handle.
            let rc = unsafe { scePadSetVibrationMode(open.handle, VIBRATION_MODE_RUMBLE) };
            open.note(slot, Call::VibrationMode, rc);
        }
    }

    fn release_all(&mut self) {
        let reset = crate::triggers::reset();
        let still = ScePadVibrationParam::default();
        for open in self.slots.iter().flatten() {
            // SAFETY: live handles; locals outlive the calls.
            unsafe {
                scePadSetVibration(open.handle, &still);
                // A stream that ended mid-haptics leaves the coils to the motors again.
                scePadSetVibrationMode(open.handle, VIBRATION_MODE_RUMBLE);
                scePadSetTriggerEffect(open.handle, &reset);
                scePadResetLightBar(open.handle);
            }
        }
    }
}
