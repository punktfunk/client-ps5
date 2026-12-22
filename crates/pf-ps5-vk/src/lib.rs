//! The PS5 client's Vulkan plane: one device for the title's life, shared by the presenter, the
//! UI layer (Skia) and the decode lanes.
//!
//! `unsafe` is allowed here and in `pf-ps5-sys` only; every block carries its proof. The crate
//! builds where `pf-client-video` does (Linux, and the PS5 with the upstream target change),
//! [`refresh`] anywhere.

#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub mod device;
#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub mod output;
#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub mod picture;
#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub mod pipelines;
#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub mod presenter;
#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub mod pyro;
pub mod refresh;
#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub mod ui;
#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub mod util;

#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub use device::{GpuDevice, Target};
#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub use picture::{Picture, Planes, VideoSlot};
#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub use presenter::Presenter;
#[cfg(any(target_os = "linux", target_vendor = "sie"))]
pub use pyro::PyroLane;
