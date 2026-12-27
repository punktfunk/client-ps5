//! libScePad: one handle per signed-in user, a 120-byte state sample, motors, light bar and the
//! `DualSense` trigger effects.

use core::ffi::c_void;

pub const PORT_STANDARD: i32 = 0;
/// `scePadSetVibrationMode`: the coils play the vibration port, or the classic two-motor rumble.
pub const VIBRATION_MODE_HAPTICS: i32 = 1;
pub const VIBRATION_MODE_RUMBLE: i32 = 2;

pub const BUTTON_CREATE: u32 = 0x0000_0001;
pub const BUTTON_L3: u32 = 0x0000_0002;
pub const BUTTON_R3: u32 = 0x0000_0004;
pub const BUTTON_OPTIONS: u32 = 0x0000_0008;
pub const BUTTON_UP: u32 = 0x0000_0010;
pub const BUTTON_RIGHT: u32 = 0x0000_0020;
pub const BUTTON_DOWN: u32 = 0x0000_0040;
pub const BUTTON_LEFT: u32 = 0x0000_0080;
pub const BUTTON_L2: u32 = 0x0000_0100;
pub const BUTTON_R2: u32 = 0x0000_0200;
pub const BUTTON_L1: u32 = 0x0000_0400;
pub const BUTTON_R1: u32 = 0x0000_0800;
pub const BUTTON_TRIANGLE: u32 = 0x0000_1000;
pub const BUTTON_CIRCLE: u32 = 0x0000_2000;
pub const BUTTON_CROSS: u32 = 0x0000_4000;
pub const BUTTON_SQUARE: u32 = 0x0000_8000;
pub const BUTTON_PS: u32 = 0x0001_0000;
pub const BUTTON_TOUCHPAD: u32 = 0x0010_0000;
/// The shell owns the pad (home menu, a system dialog): ignore the sample.
pub const BUTTON_INTERCEPTED: u32 = 0x8000_0000;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ScePadTouch {
    pub x: u16,
    pub y: u16,
    pub id: u8,
    pub reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ScePadExtensionUnitData {
    pub id: u32,
    pub reserved: u8,
    pub len: u8,
    pub data: [u8; 10],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ScePadData {
    pub buttons: u32,
    /// Sticks 0..=255, 128 centre, +y down.
    pub left_x: u8,
    pub left_y: u8,
    pub right_x: u8,
    pub right_y: u8,
    pub l2: u8,
    pub r2: u8,
    pub padding: u16,
    pub orientation: [f32; 4],
    pub acceleration: [f32; 3],
    pub angular_velocity: [f32; 3],
    pub touch_count: u8,
    pub touch_reserved: [u8; 3],
    pub touch_reserved2: u32,
    pub touch: [ScePadTouch; 2],
    pub connected: u8,
    pub connected_padding: [u8; 3],
    pub timestamp_us: u64,
    pub ext: ScePadExtensionUnitData,
    pub connected_count: u8,
    pub reserved: [u8; 2],
    pub device_unique_len: u8,
    pub device_unique: [u8; 12],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ScePadVibrationParam {
    pub large_motor: u8,
    pub small_motor: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ScePadLightBarParam {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub reserved: u8,
}

pub const TRIGGER_L2: u8 = 0x01;
pub const TRIGGER_R2: u8 = 0x02;
pub const TRIGGER_MODE_OFF: u32 = 0;
pub const TRIGGER_MODE_FEEDBACK: u32 = 1;
pub const TRIGGER_MODE_WEAPON: u32 = 2;
pub const TRIGGER_MODE_VIBRATION: u32 = 3;
pub const TRIGGER_MODE_MULTI_FEEDBACK: u32 = 4;
pub const TRIGGER_MODE_SLOPE_FEEDBACK: u32 = 5;
pub const TRIGGER_MODE_MULTI_VIBRATION: u32 = 6;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ScePadTriggerEffectCommand {
    pub mode: u32,
    pub padding: [u8; 4],
    pub data: [u8; 48],
}

impl Default for ScePadTriggerEffectCommand {
    fn default() -> Self {
        Self {
            mode: TRIGGER_MODE_OFF,
            padding: [0; 4],
            data: [0; 48],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ScePadTriggerEffectParam {
    pub trigger_mask: u8,
    pub padding: [u8; 7],
    /// `[L2, R2]`.
    pub command: [ScePadTriggerEffectCommand; 2],
}

extern "C" {
    pub fn scePadInit() -> i32;
    pub fn scePadOpen(user_id: i32, port_type: i32, index: i32, param: *const c_void) -> i32;
    pub fn scePadClose(handle: i32) -> i32;
    pub fn scePadReadState(handle: i32, data: *mut ScePadData) -> i32;
    pub fn scePadSetVibrationMode(handle: i32, mode: i32) -> i32;
    pub fn scePadSetVibration(handle: i32, param: *const ScePadVibrationParam) -> i32;
    pub fn scePadSetLightBar(handle: i32, param: *const ScePadLightBarParam) -> i32;
    pub fn scePadResetLightBar(handle: i32) -> i32;
    pub fn scePadSetTriggerEffect(handle: i32, param: *const ScePadTriggerEffectParam) -> i32;
    /// On, the state carries acceleration and angular velocity.
    pub fn scePadSetMotionSensorState(handle: i32, on: bool) -> i32;
    /// Fills up to 16 bytes; the first word is the device's id.
    pub fn scePadGetDeviceId(handle: i32, id: *mut [u32; 4]) -> i32;
    /// Lights the player number, 1 to 4, on the device with that id.
    pub fn scePadSetUserNumber(device_id: u32, number: i32) -> i32;
    /// A raw output report to the pad.
    pub fn scePadOutputReport(handle: i32, report_id: u8, data: *const c_void, len: usize) -> i32;
}

/// The first signed-in user and their pad, opened for a probe.
#[cfg(target_vendor = "sie")]
fn first_pad(log: &mut dyn FnMut(String)) -> Result<(i32, i32), i32> {
    use crate::user::*;
    let mut list = SceUserServiceLoginUserIdList::default();
    // SAFETY: init calls with no arguments that outlive them, and a live 16-byte out-parameter.
    let (user_init, pad_init, listed) = unsafe {
        (
            sceUserServiceInitialize(core::ptr::null()),
            scePadInit(),
            sceUserServiceGetLoginUserIdList(&mut list),
        )
    };
    log(format!(
        "user init {user_init:#010x}, pad init {pad_init:#010x}, users {listed:#010x}"
    ));
    let Some(user) = list.user_id.into_iter().find(|&id| id != USER_ID_INVALID) else {
        return Err(listed);
    };
    // SAFETY: a signed-in user id, the standard port, no parameter block.
    let pad = unsafe { scePadOpen(user, PORT_STANDARD, 0, core::ptr::null()) };
    log(format!("pad for user {user:#x} -> {pad:#010x}"));
    if pad < 0 {
        return Err(pad);
    }
    Ok((user, pad))
}

/// The pad's player lights through the user number: a second each for 1 to 4, then the user's
/// own again. What lit up is the other half of the result.
#[cfg(target_vendor = "sie")]
pub fn player_lights_probe(log: &mut dyn FnMut(String)) -> Result<(), i32> {
    let (user, pad) = first_pad(log)?;
    let (mut id, mut own) = ([0_u32; 4], 0);
    // SAFETY: a live handle and 16 writable bytes; a signed-in user and a live integer.
    let (found, numbered) = unsafe {
        (
            scePadGetDeviceId(pad, &mut id),
            crate::user::sceUserServiceGetUserNumber(user, &mut own),
        )
    };
    log(format!(
        "device id -> {found:#010x}, {id:x?}; user number -> {numbered:#010x}, {own}"
    ));
    if found == 0 {
        for number in (1..=4).chain((numbered == 0).then_some(own)) {
            // SAFETY: plain integers; then a sleep.
            let rc = unsafe {
                let rc = scePadSetUserNumber(id[0], number);
                crate::kernel::sceKernelUsleep(1_000_000);
                rc
            };
            log(format!("player number {number} -> {rc:#010x}"));
        }
    }
    // SAFETY: the pad this function opened, not used again.
    unsafe { scePadClose(pad) };
    Ok(())
}

/// A raw report that lights the outer and middle player lights and the mute button's, in the two
/// forms the call may take, for three seconds each. What lit up is the other half of the result.
#[cfg(target_vendor = "sie")]
pub fn raw_report_probe(log: &mut dyn FnMut(String)) -> Result<(), i32> {
    let (_, pad) = first_pad(log)?;
    // The pad's USB output report: its id, then which lights the report sets, then each light.
    let mut report = [0_u8; 48];
    report[0] = 0x02;
    report[2] = 0x01 | 0x10;
    report[9] = 1;
    report[44] = 0b1_0101;
    for (name, data) in [("payload", &report[1..]), ("whole report", &report[..])] {
        // SAFETY: `data` is live for the call, which reads its length; then a sleep.
        let rc = unsafe {
            let rc = scePadOutputReport(pad, report[0], data.as_ptr().cast(), data.len());
            crate::kernel::sceKernelUsleep(3_000_000);
            rc
        };
        log(format!("raw report, {name} -> {rc:#010x}"));
    }
    // SAFETY: the pad this function opened, not used again.
    unsafe { scePadClose(pad) };
    Ok(())
}

/// What the console says of the microphone while the mute button is pressed: eight seconds with
/// the port open and unread under a blue light bar, then eight reading it under a green one.
/// Every sample read is dropped.
#[cfg(target_vendor = "sie")]
pub fn mute_probe(log: &mut dyn FnMut(String)) -> Result<(), i32> {
    use crate::audio::*;
    use std::time::{Duration, Instant};
    const EACH: Duration = Duration::from_secs(8);
    let (user, pad) = first_pad(log)?;
    // SAFETY: an init with no arguments, then plain integers.
    let (init, port) = unsafe {
        (
            sceAudioInInit(),
            sceAudioInOpen(user, PORT_IN_GENERAL, 0, GRAIN_FRAMES, 48_000, FORMAT_S16_MONO),
        )
    };
    log(format!("audio in init {init:#010x}, port -> {port:#010x}"));
    if port < 0 {
        return Err(port);
    }
    let mut grain = [0_i16; GRAIN_FRAMES as usize];
    for (name, r, g, b) in [("unread", 0, 0, 255), ("read", 0, 255, 0)] {
        let light = ScePadLightBarParam { r, g, b, reserved: 255 };
        // SAFETY: a live handle and a local that outlives the call.
        unsafe { scePadSetLightBar(pad, &light) };
        let (began, mut last) = (Instant::now(), None);
        while began.elapsed() < EACH {
            // SAFETY: a live port; `grain` is one grain of its format; a sleep.
            let state = unsafe {
                if g == 0 {
                    crate::kernel::sceKernelUsleep(20_000);
                } else {
                    sceAudioInInput(port, grain.as_mut_ptr().cast());
                }
                sceAudioInGetSilentState(port)
            };
            if last.replace(state) != Some(state) {
                log(format!("{name}, {} ms: state {state:#x}", began.elapsed().as_millis()));
            }
        }
    }
    // SAFETY: the port and pad this function opened, not used again.
    unsafe {
        scePadResetLightBar(pad);
        sceAudioInClose(port);
        scePadClose(pad);
    }
    Ok(())
}

/// A 160 Hz tone on the first signed-in user's pad: its left coil, then its right, through the
/// vibration port with the pad in haptics mode, then the motors' rumble in rumble mode. Every
/// call's answer goes to `log`; what the hands feel is the other half of the result.
#[cfg(target_vendor = "sie")]
pub fn haptics_probe(log: &mut dyn FnMut(String)) -> Result<(), i32> {
    use crate::audio::*;
    const RATE: u32 = 48_000;
    const TONE_HZ: f32 = 160.0;
    /// Half scale, for 0.6 s a side.
    const LEVEL: f32 = 16_384.0;
    const GRAINS: u32 = RATE * 6 / 10 / GRAIN_FRAMES;

    let (user, pad) = first_pad(log)?;
    // SAFETY: plain calls on the pad just opened; the port's arguments are integers.
    let (mode, audio_init, port) = unsafe {
        (
            scePadSetVibrationMode(pad, VIBRATION_MODE_HAPTICS),
            sceAudioOutInit(),
            sceAudioOutOpen(user, PORT_VIBRATION, 0, GRAIN_FRAMES, RATE, FORMAT_S16_STEREO),
        )
    };
    log(format!(
        "haptics mode -> {mode:#010x}, audio init {audio_init:#010x}, vibration port -> {port:#010x}"
    ));
    if port >= 1 {
        let mut grain = vec![0_i16; GRAIN_FRAMES as usize * 2];
        let mut n = 0_u32;
        for side in 0..2 {
            let mut failed = 0;
            for _ in 0..GRAINS {
                for frame in grain.chunks_exact_mut(2) {
                    let phase = n as f32 * TONE_HZ * core::f32::consts::TAU / RATE as f32;
                    frame[side] = (phase.sin() * LEVEL) as i16;
                    frame[1 - side] = 0;
                    n += 1;
                }
                // SAFETY: one grain at the opened width, live for the call.
                if unsafe { sceAudioOutOutput(port, grain.as_ptr().cast()) } < 0 {
                    failed += 1;
                }
            }
            log(format!(
                "{} coil: {GRAINS} grains, {failed} refused",
                ["left", "right"][side]
            ));
        }
        // SAFETY: draining and closing the port this function opened.
        unsafe {
            sceAudioOutOutput(port, core::ptr::null());
            sceAudioOutClose(port);
        }
    }
    let strong = ScePadVibrationParam {
        large_motor: 160,
        small_motor: 0,
    };
    // SAFETY: plain calls on the pad this function opened, which it closes last.
    unsafe {
        let mode = scePadSetVibrationMode(pad, VIBRATION_MODE_RUMBLE);
        let rumble = scePadSetVibration(pad, &strong);
        log(format!("rumble mode -> {mode:#010x}, rumble -> {rumble:#010x}"));
        crate::kernel::sceKernelUsleep(400_000);
        scePadSetVibration(pad, &ScePadVibrationParam::default());
        scePadClose(pad);
    }
    if port < 1 {
        return Err(port);
    }
    Ok(())
}
