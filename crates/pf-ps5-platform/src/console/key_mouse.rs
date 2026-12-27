//! Keyboards and mice through libSceKeyboard and libSceMouse, opened for the first signed-in user.

use std::time::{Duration, Instant};

use pf_console_app::platform::KeyMouse;
use pf_ps5_sys::keyboard::{self, sceKeyboardClose, sceKeyboardInit, sceKeyboardOpen, sceKeyboardRead};
use pf_ps5_sys::mouse::{self, sceMouseClose, sceMouseInit, sceMouseOpen, sceMouseRead};
use pf_ps5_sys::sysmodule::{sceSysmoduleLoadModule, KEYBOARD, MOUSE};
use pf_ps5_sys::user::USER_ID_INVALID;

use crate::key_mouse::{Keys, Mouse};

/// How often a port that is not open is tried again.
const RESCAN: Duration = Duration::from_secs(3);

/// Loads a system library, then starts it. The console fills a title's imports from a library while
/// it loads, so an address read before that is null: `imports` and `init` run after the load.
/// `false` leaves the library's devices out for this launch.
fn bring_up(name: &str, module: u32, imports: fn() -> [*const (); 4], init: fn() -> i32) -> bool {
    // SAFETY: a documented module id.
    let mut rc = unsafe { sceSysmoduleLoadModule(module) };
    if rc >= 0 {
        // SAFETY: a live local. Volatile, because to the compiler no function is at address 0 and
        // it would drop the check.
        let addresses = unsafe { core::ptr::read_volatile(&imports()) };
        // An import nobody provides is null, or the one function that ends the process.
        if addresses.iter().any(|address| address.is_null()) || addresses[0] == addresses[1] {
            tracing::info!("{name}: library loaded, imports missing: {addresses:?}");
            return false;
        }
        rc = init();
    }
    tracing::info!("{name}: library {}", pf_ps5_sys::sce_error(rc));
    rc >= 0
}

/// The keyboard library's four calls, by address.
fn keyboard_imports() -> [*const (); 4] {
    [
        sceKeyboardInit as *const (),
        sceKeyboardOpen as *const (),
        sceKeyboardRead as *const (),
        sceKeyboardClose as *const (),
    ]
}

/// The mouse library's four calls, by address.
fn mouse_imports() -> [*const (); 4] {
    [
        sceMouseInit as *const (),
        sceMouseOpen as *const (),
        sceMouseRead as *const (),
        sceMouseClose as *const (),
    ]
}

pub(super) struct KeysAndMice {
    keyboard_library: bool,
    mouse_library: bool,
    /// Whose devices are open.
    user: i32,
    keyboards: [Option<(i32, Keys)>; keyboard::PORTS],
    mouse: Option<(i32, Mouse)>,
    scanned: Option<Instant>,
}

impl KeysAndMice {
    pub(super) fn new() -> Self {
        Self {
            // SAFETY: the loaded library's own init, which takes nothing.
            keyboard_library: bring_up("keyboard", KEYBOARD, keyboard_imports, || unsafe { sceKeyboardInit() }),
            // SAFETY: as above.
            mouse_library: bring_up("mouse", MOUSE, mouse_imports, || unsafe { sceMouseInit() }),
            user: USER_ID_INVALID,
            keyboards: Default::default(),
            mouse: None,
            scanned: None,
        }
    }

    /// Appends what `user`'s keyboards and mice did since the last call.
    pub(super) fn poll(&mut self, user: i32, out: &mut Vec<KeyMouse>) {
        if user != self.user {
            self.close(out);
            self.user = user;
        }
        if user == USER_ID_INVALID {
            return;
        }
        let now = Instant::now();
        if self.scanned.is_none_or(|t| now.duration_since(t) >= RESCAN) {
            self.scanned = Some(now);
            self.open();
        }
        for port in &mut self.keyboards {
            let Some((handle, keys)) = port else { continue };
            let mut records = [keyboard::SceKeyboardData::default(); keyboard::RECORDS];
            // SAFETY: a live handle and `RECORDS` writable records.
            let n = unsafe { sceKeyboardRead(*handle, records.as_mut_ptr(), records.len() as i32) };
            let Ok(n) = usize::try_from(n) else {
                keys.let_go(out);
                // SAFETY: closing a handle this struct opened.
                unsafe { sceKeyboardClose(*handle) };
                tracing::info!("keyboard: handle {handle} ended: {}", pf_ps5_sys::sce_error(n));
                *port = None;
                continue;
            };
            for record in records.iter().take(n) {
                keys.record(record, now, out);
            }
            keys.repeat(now, out);
        }
        if let Some((handle, state)) = &mut self.mouse {
            let mut records = [mouse::SceMouseData::default(); mouse::RECORDS];
            // SAFETY: as above.
            let n = unsafe { sceMouseRead(*handle, records.as_mut_ptr(), records.len() as i32) };
            if let Ok(n) = usize::try_from(n) {
                state.records(&records[..n.min(records.len())], out);
            } else {
                state.let_go(out);
                // SAFETY: closing a handle this struct opened.
                unsafe { sceMouseClose(*handle) };
                tracing::info!("mouse: handle {handle} ended: {}", pf_ps5_sys::sce_error(n));
                self.mouse = None;
            }
        }
    }

    /// Opens what is not open yet.
    fn open(&mut self) {
        let user = self.user;
        for (index, port) in (0i32..).zip(&mut self.keyboards) {
            if !self.keyboard_library || port.is_some() {
                continue;
            }
            let param = 0u64;
            // SAFETY: a signed-in user, and eight zero bytes that outlive the call.
            let handle = unsafe { sceKeyboardOpen(user, 0, index, (&raw const param).cast()) };
            if handle >= 0 {
                tracing::info!("keyboard: port {index} of user {user:#x} on handle {handle}");
                *port = Some((handle, Keys::default()));
            }
        }
        if !self.mouse_library || self.mouse.is_some() {
            return;
        }
        // Every mouse through one handle, or the first where the system refuses that.
        for merged in [1, 0] {
            let param = mouse::SceMouseOpenParam {
                merged,
                ..Default::default()
            };
            // SAFETY: a signed-in user, and a parameter block that outlives the call.
            let handle = unsafe { sceMouseOpen(user, 0, 0, &param) };
            if handle >= 0 {
                tracing::info!("mouse: user {user:#x} on handle {handle}, merged {merged}");
                self.mouse = Some((handle, Mouse::default()));
                return;
            }
        }
    }

    fn close(&mut self, out: &mut Vec<KeyMouse>) {
        for (handle, mut keys) in self.keyboards.iter_mut().filter_map(Option::take) {
            keys.let_go(out);
            // SAFETY: closing a handle this struct opened.
            unsafe { sceKeyboardClose(handle) };
        }
        if let Some((handle, mut mouse)) = self.mouse.take() {
            mouse.let_go(out);
            // SAFETY: as above.
            unsafe { sceMouseClose(handle) };
        }
        self.scanned = None;
    }
}
