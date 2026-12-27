//! libSceAudioOut: a port at 48 kHz, written one grain at a time; `sceAudioOutOutput` blocks
//! for the grain.

use core::ffi::c_void;

pub const PORT_MAIN: i32 = 0;
/// A pad's speaker: mono, opened for the user who holds the pad.
pub const PORT_PAD_SPEAKER: i32 = 4;
/// A pad's voice coils: stereo, left and right actuator, opened for the user who holds the pad.
pub const PORT_VIBRATION: i32 = 10;
pub const FORMAT_S16_MONO: u32 = 0;
pub const FORMAT_S16_STEREO: u32 = 1;
pub const FORMAT_S16_8CH: u32 = 2;
pub const FORMAT_FLOAT_STEREO: u32 = 4;
/// Grain lengths the port accepts: multiples of 256 up to 2048.
pub const GRAIN_FRAMES: u32 = 256;
pub const ERROR_ALREADY_INIT: i32 = 0x8026_000e_u32 as i32;

/// A microphone port for a title's own use, beside the voice chat's.
pub const PORT_IN_GENERAL: i32 = 1;

/// What `sceAudioOutGetPortState` says of a port.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SceAudioOutPortState {
    /// Where the port plays, in bits: 1 the main output, 4 the pad's speaker, 0x40 headphones.
    pub output: u16,
    pub channels: u8,
    _reserved: u8,
    /// A pad speaker's volume, 0 to 127; -1 on any other port.
    pub volume: i16,
    pub reroutes: u16,
    _flags: [u64; 3],
}

const _: () = assert!(size_of::<SceAudioOutPortState>() == 32);

extern "C" {
    pub fn sceAudioOutInit() -> i32;
    /// Returns a handle ≥ 1, or a negative error.
    pub fn sceAudioOutOpen(user_id: i32, port_type: i32, index: i32, length: u32, rate: u32, format: u32) -> i32;
    /// `buf` null drains the queued grain.
    pub fn sceAudioOutOutput(handle: i32, buf: *const c_void) -> i32;
    pub fn sceAudioOutClose(handle: i32) -> i32;
    pub fn sceAudioOutGetPortState(handle: i32, state: *mut SceAudioOutPortState) -> i32;
}

extern "C" {
    pub fn sceAudioInInit() -> i32;
    /// A handle, or a negative error.
    pub fn sceAudioInOpen(user_id: i32, port_type: i32, index: i32, length: u32, rate: u32, format: u32) -> i32;
    /// Blocks for one grain of the microphone and writes it to `buf`.
    pub fn sceAudioInInput(handle: i32, buf: *mut c_void) -> i32;
    /// Why the port hears nothing, in bits: 1 no microphone, 4 the user muted it.
    pub fn sceAudioInGetSilentState(handle: i32) -> i32;
    pub fn sceAudioInClose(handle: i32) -> i32;
}
