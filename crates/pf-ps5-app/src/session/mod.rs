//! Connects to a punktfunk host and drives the media pipeline.
//!
//! Video runs on its own thread: `pf-console-app`'s pump feeds its `VideoStage`, written against
//! `core::media`'s `VideoSink`, which the platform's decode lanes implement. Audio decodes on a
//! second thread into `audio_out`'s ring, which a third drains into the console's port.
//!
//! Split by phase: `connect` runs the handshake, and `pipeline` builds the decode path and opens
//! each decoder. The speed test is `pf-console-app`'s `probe`.
pub mod audio;
pub mod audio_out;
mod connect;
pub mod haptics;
mod pipeline;
pub use pf_console_app::session::probe;
use pf_console_app::session::{pump, stage};

pub use connect::{connect, ConnectAttempt, ConnectParams, Connected, InputSender};
pub use pf_console_app::session::StreamStats;
pub use pipeline::Media;
