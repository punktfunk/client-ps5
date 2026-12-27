//! libSceKeyboard: up to four keyboards a user, USB or Bluetooth, each read as the keys it holds.

use core::ffi::c_void;

/// Ports a user's keyboards open on. A Bluetooth keyboard need not be on the first.
pub const PORTS: usize = 4;
/// The most records one read hands over.
pub const RECORDS: usize = 16;

/// What a keyboard held from `timestamp_us` on.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SceKeyboardData {
    pub timestamp_us: u64,
    /// The system has the keyboard: its own menu, or a dialog.
    pub intercepted: u8,
    pub reserved0: [u8; 7],
    pub connected: u8,
    pub reserved1: [u8; 3],
    /// How many of `keys` count.
    pub length: i32,
    pub leds: u32,
    /// The boot report's modifier bits: usage 0xE0 in bit 0, up to 0xE7 in bit 7.
    pub modifiers: u32,
    /// HID keyboard usages.
    pub keys: [u16; 16],
    pub reserved2: [u8; 32],
}

extern "C" {
    pub fn sceKeyboardInit() -> i32;
    /// `param` is eight zero bytes. Returns a handle, or a negative error.
    pub fn sceKeyboardOpen(user_id: i32, port_type: i32, index: i32, param: *const c_void) -> i32;
    /// Fills up to `count` records, oldest first, and returns how many: 0 where nothing changed.
    pub fn sceKeyboardRead(handle: i32, records: *mut SceKeyboardData, count: i32) -> i32;
    pub fn sceKeyboardClose(handle: i32) -> i32;
}
