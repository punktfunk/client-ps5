//! libSceMouse: a user's mice as one, read as movement since the last record.

/// The most records one read hands over.
pub const RECORDS: usize = 64;
/// The system has the mouse: ignore the record.
pub const BUTTON_INTERCEPTED: u32 = 0x8000_0000;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SceMouseData {
    pub timestamp_us: u64,
    pub connected: u8,
    pub padding: [u8; 3],
    /// Primary, secondary, middle, then the two side buttons, from bit 0.
    pub buttons: u32,
    /// Counts since the last record, +x right and +y down.
    pub x: i32,
    pub y: i32,
    /// Notches since the last record, + away from the user and + right.
    pub wheel: i32,
    pub tilt: i32,
    pub reserved: [u8; 8],
}

/// `merged` 1 reads every mouse through index 0; 0 reads one.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SceMouseOpenParam {
    pub merged: u8,
    pub reserved: [u8; 7],
}

extern "C" {
    pub fn sceMouseInit() -> i32;
    /// Returns a handle, or a negative error.
    pub fn sceMouseOpen(user_id: i32, port_type: i32, index: i32, param: *const SceMouseOpenParam) -> i32;
    /// Fills up to `count` records, oldest first, and returns how many.
    pub fn sceMouseRead(handle: i32, records: *mut SceMouseData, count: i32) -> i32;
    pub fn sceMouseClose(handle: i32) -> i32;
}
