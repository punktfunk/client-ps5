//! The console's implementations, assembled into one [`Platform`].

mod audio;
mod klog;
mod lifecycle;
mod pads;
mod videodec2;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use pf_console_app::core::caps::VideoCaps;
use pf_console_app::core::media::VideoSink;
use pf_console_app::logger::launch_param;
use pf_console_app::platform::{DeviceInfo, Platform, Storage, StreamSpec, VideoDecoders};
use pf_ps5_sys::videoout;
use pf_ps5_vk::refresh::Switch;
use pf_ps5_vk::{GpuDevice, Presenter, PyroLane, Target, VideoSlot};
use punktfunk_core::quic::Codec;

use crate::decode_cost;
pub use videodec2::{loaded as videodec2_loaded, Session, Setup};

/// Title-local writable storage; present when `param.json` sets `downloadDataSize`.
const DOWNLOAD0: &str = "/download0";
/// Where a payload launch (ELF loader, no title sandbox) keeps its files instead.
const PAYLOAD_DIR: &str = "/data/punktfunk-ps5";

/// The pins this build was made from, for the log and the About screen.
const MESA_PIN: &str = match option_env!("PF_MESA_PIN") {
    Some(p) => p,
    None => "unpinned",
};

struct Dir(PathBuf);

impl Storage for Dir {
    fn data_dir(&self) -> &Path {
        &self.0
    }
}

fn storage() -> Dir {
    if Path::new(DOWNLOAD0).is_dir() {
        Dir(PathBuf::from(DOWNLOAD0))
    } else {
        let _ = std::fs::create_dir_all(PAYLOAD_DIR);
        Dir(PathBuf::from(PAYLOAD_DIR))
    }
}

/// The statically linked RADV as an `ash::Entry`: no loader on the console.
fn entry() -> ash::Entry {
    unsafe extern "system" fn gipa(
        instance: ash::vk::Instance,
        name: *const std::ffi::c_char,
    ) -> ash::vk::PFN_vkVoidFunction {
        use ash::vk::Handle as _;
        // SAFETY: forwards Vulkan's own contract: `name` is NUL-terminated, `instance` null or live.
        unsafe { pf_ps5_sys::vk::vk_icdGetInstanceProcAddr(instance.as_raw() as *mut _, name) }
    }
    // SAFETY: `gipa` resolves every global and instance command, as a loader would.
    unsafe {
        ash::Entry::from_static_fn(ash::StaticFn {
            get_instance_proc_addr: gipa,
        })
    }
}

/// The highest pixel rate Videodec2 decodes as H.264: 4K60. It takes one picture at a time, 13.5 ms
/// of 16.7 at 4K60 and 9-17 ms of 8.3 at 4K120, where the queue it leaves behind is flushed every
/// 2 s and read as congestion down to 2 Mbps (`docs/NOTES.md`).
const H264_MAX_PIXELS_PER_SECOND: u64 = 3840 * 2160 * 60;

/// `PyroWave` on the GPU, H.264/HEVC through `Videodec2`.
struct Ps5Video {
    pyro: PyroLane,
    vd2: videodec2::Vd2Lane,
    /// What [`display_hdr`] read at launch.
    hdr: bool,
}

impl VideoDecoders for Ps5Video {
    fn caps(&self) -> VideoCaps {
        VideoCaps {
            pyrowave: self.pyro.available(),
            hdr: self.hdr,
            ..VideoCaps::PS5
        }
    }

    fn open(&self, spec: &StreamSpec) -> Result<Box<dyn VideoSink>> {
        match spec.codec {
            Codec::PyroWave => self.pyro.open(spec),
            // Videodec2 has no AV1: it refuses the stream with its own error.
            Codec::H264 | Codec::H265 | Codec::Av1 => {
                let workers = launch_override("decoder_workers", decode_cost::parse_workers);
                self.vd2.open(spec, workers.unwrap_or(decode_cost::WORKERS))
            }
        }
    }

    fn lane_name(&self, codec: Codec) -> &'static str {
        match codec {
            Codec::PyroWave => "PyroWave (GPU)",
            Codec::H264 | Codec::H265 | Codec::Av1 => "Videodec2",
        }
    }

    /// Videodec2 spreads a picture's slices across its workers, so more of them cost less time
    /// per KB. The trait names no mode: a 1080p stream is asked for the same count as a 4K one.
    fn slices(&self) -> u8 {
        launch_override("decoder_slices", decode_cost::parse_slices).unwrap_or(decode_cost::SLICES)
    }

    fn max_pixel_rate(&self, codec: Codec) -> Option<u64> {
        match codec {
            Codec::H264 => Some(H264_MAX_PIXELS_PER_SECOND),
            Codec::H265 | Codec::Av1 | Codec::PyroWave => None,
        }
    }
}

/// A value a test run puts into `launch.json` (`scripts/deploy.py`) to compare decoder
/// configurations on one build. A player's launch has none.
fn launch_override<T>(key: &str, parse: fn(&str) -> Option<T>) -> Option<T> {
    let text = launch_param(key)?;
    let value = parse(text);
    if value.is_none() {
        tracing::warn!("launch.json: {key} {text:?} is out of range, ignored");
    }
    value
}

/// Narrows this thread, and so every thread it starts from here on, off three of the cores
/// Videodec2's workers run on: sharing all of them makes every picture slower. The workers' mask
/// is wider ([`decode_cost::WORKERS`]), and that core is shared, because a `PyroWave` session has
/// no workers and needs it, and a session's threads start before its codec is known. Runs before
/// logging exists, so it reports to the kernel log.
fn keep_off_decoder_cpus() {
    use pf_ps5_sys::kernel::{set_thread_affinity, thread_affinity};
    use std::io::Write as _;
    let decoder = pf_ps5_sys::videodec2::DEFAULT_AFFINITY;
    let line = match thread_affinity() {
        Ok(mask) if mask & !decoder == 0 => format!("CPUs {mask:#x} are all the decoder's; left as they are"),
        Ok(mask) => match set_thread_affinity(mask & !decoder) {
            Ok(()) => format!(
                "CPUs {:#x}, off the decoder's {decoder:#x} (was {mask:#x})",
                mask & !decoder
            ),
            Err(errno) => format!("CPUs {mask:#x} kept: narrowing them failed (errno {errno})"),
        },
        Err(errno) => format!("CPU mask unreadable (errno {errno})"),
    };
    let _ = writeln!(klog::Klog::default(), "punktfunk-ps5: threads: {line}");
}

/// Whether the display shows HDR10, so a session asks the host for PQ only then. Read once a
/// launch, before Mesa's WSI takes the output: an HDR setting changed while the title runs applies
/// on the next launch. An unreadable capability keeps HDR on; the presenter still falls back to
/// SDR when the output refuses HDR10.
fn display_hdr() -> bool {
    use std::io::Write as _;
    use videoout::{device_capability, CAPABILITY_BT2020_PQ};
    let (hdr, line) = match device_capability() {
        Ok((word, size)) => {
            let hdr = word & CAPABILITY_BT2020_PQ != 0;
            (
                hdr,
                format!(
                    "capability {word:#x} ({size} B), HDR10 {}",
                    if hdr { "on" } else { "off" }
                ),
            )
        }
        Err(code) => (
            true,
            format!("capability unreadable: {}; HDR10 kept on", pf_ps5_sys::sce_error(code)),
        ),
    };
    let _ = writeln!(klog::Klog::default(), "punktfunk-ps5: display: {line}");
    hdr
}

/// The console's language as a one-tag list, empty when it does not say or says one the table
/// does not know. Reports to the kernel log, since logging does not exist yet.
fn system_languages() -> Vec<String> {
    use pf_ps5_sys::system::{sceSystemServiceParamGetInt, PARAM_ID_LANG};
    use std::io::Write as _;
    let mut code = -1;
    // SAFETY: `code` is a live i32 the call writes through.
    let rc = unsafe { sceSystemServiceParamGetInt(PARAM_ID_LANG, &mut code) };
    let (tags, line) = if rc != 0 {
        (Vec::new(), format!("unreadable: {}", pf_ps5_sys::sce_error(rc)))
    } else if let Some(tag) = crate::language::tag(code) {
        (vec![tag.to_string()], format!("{code} is {tag}"))
    } else {
        (Vec::new(), format!("{code} is not a language this build knows"))
    };
    let _ = writeln!(klog::Klog::default(), "punktfunk-ps5: language: {line}");
    tags
}

/// The console's CJK font files for the kit, by the system language, from the first font
/// directory that exists. Reports to the kernel log, since logging does not exist yet.
fn system_fonts(language: Option<&str>) -> Vec<PathBuf> {
    use std::io::Write as _;
    let dirs = crate::fonts::dirs(pf_ps5_sys::kernel::sandbox_word().as_deref());
    let found = dirs.iter().find(|d| d.is_dir());
    let line = found.map_or_else(|| format!("none of {dirs:?}"), |d| d.display().to_string());
    let _ = writeln!(klog::Klog::default(), "punktfunk-ps5: fonts: {line}");
    found.map(|d| crate::fonts::faces(d, language)).unwrap_or_default()
}

/// The data directory and the kernel log, for the probe. Videodec2 loads first, as in
/// [`bring_up`].
pub fn probe_parts() -> (PathBuf, Box<dyn std::io::Write + Send>) {
    videodec2::warm_up();
    (storage().0, Box::new(klog::Klog::default()))
}

/// Builds the console platform, logging to the kernel log: the app's own log starts later.
pub fn platform() -> Result<Platform> {
    let klog = tracing_subscriber::fmt()
        .with_writer(klog::Klog::default)
        .with_ansi(false)
        .without_time()
        .finish();
    tracing::subscriber::with_default(klog, bring_up)
}

/// Order matters: Videodec2 loads before anything else touches the process (the 13.60 trap),
/// Mesa's environment is set before the instance exists, and the display's HDR capability is
/// read before Mesa's WSI opens the output.
fn bring_up() -> Result<Platform> {
    videodec2::warm_up();
    keep_off_decoder_cpus();
    let dir = storage();
    let cache = dir.0.join("radv-cache");
    let _ = std::fs::create_dir_all(&cache);
    std::env::set_var("MESA_SHADER_CACHE_DIR", &cache);
    let hdr = display_hdr();
    let dev = Arc::new(GpuDevice::new(entry(), Target::Display).context("bring up the GPU")?);
    let slot = Arc::new(VideoSlot::default());
    let refresh = Switch {
        unpeg: videoout::unpeg,
        peg: videoout::peg,
        at_once: videoout::flips_at_once,
    };
    let presenter = Presenter::new(dev.clone(), slot.clone(), Some(refresh)).context("bring up the display")?;
    let languages = system_languages();
    let device = DeviceInfo {
        platform: "ps5",
        model: "PlayStation 5".into(),
        firmware: pf_ps5_sys::kernel::system_version()
            .map_or_else(String::new, |v| format!("{:x}.{:02x}", v >> 24, (v >> 16) & 0xff)),
        gpu: format!("{} (mesa {MESA_PIN})", dev.name),
        ui: presenter.ui(),
        applet_mode: false,
        fonts: system_fonts(languages.first().map(String::as_str)),
        languages,
    };
    Ok(Platform {
        display: Box::new(presenter),
        video: Arc::new(Ps5Video {
            pyro: PyroLane::new(dev.clone(), slot.clone()),
            vd2: videodec2::Vd2Lane::new(dev, slot),
            hdr,
        }),
        audio: Arc::new(audio::Ps5Audio::new()?),
        pads: Box::new(pads::Ps5Pads::new()?),
        storage: Arc::new(dir),
        lifecycle: Box::new(lifecycle::Ps5Lifecycle),
        log: Some(Box::new(klog::Klog::default())),
        device,
        title: pf_ps5_app::title(),
    })
}
