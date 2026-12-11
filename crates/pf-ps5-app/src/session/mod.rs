//! A stream: the handshake and the decoder and audio route built for it, all `pf-console-app`'s.
//! The PS5 supplies the decoder and the audio port through its platform; this module only
//! names what the run loop uses.
pub use pf_console_app::session::haptics;
pub use pf_console_app::session::probe;
pub use pf_console_app::session::{connect, ConnectAttempt, ConnectParams, Connected, InputSender, Media, StreamStats};
