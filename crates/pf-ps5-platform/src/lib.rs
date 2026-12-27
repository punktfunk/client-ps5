//! The console's side of the PS5 client's seams.
//!
//! The pure halves (pad, key and mouse mapping, trigger translation, the decoder's cost) build and
//! test anywhere; everything that calls the console is `cfg(target_vendor = "sie")`. The binary calls [`platform`] once and
//! hands the result to `pf_console_app::run`.

pub mod audio_map;
pub mod decode_cost;
pub mod fonts;
pub mod key_mouse;
pub mod language;
pub mod pad_map;
pub mod triggers;

#[cfg(target_vendor = "sie")]
mod console;

#[cfg(target_vendor = "sie")]
pub use console::{platform, probe_parts, videodec2_loaded, Session, Setup};
