//! The Videodec2 lane: H.264 and HEVC decoded by the console into direct memory, copied on the
//! GPU into device-local planes the presenter samples with the two-plane CSC.
//!
//! Plan §3.3 step 2. The decoder's frame slot is imported as a `VkBuffer` through
//! `VK_EXT_external_memory_host` (no repository has imported it as an image), and one buffer to
//! image copy per plane lands the picture. Where the import is refused the slot is copied into a
//! staging buffer first (step 3). The probe's `vd2-import` line says which step a console takes.

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use ash::vk;
use pf_client_video::video_color::ColorDesc;
use pf_console_app::core::media::{FeedFlags, MediaClock, VideoSink, VideoSinkCaps};
use pf_console_app::platform::{StreamSpec, VideoE2e};
use pf_ps5_sys::kernel::*;
use pf_ps5_sys::videodec2::*;
use pf_ps5_vk::{GpuDevice, Picture, Planes, VideoSlot};
use punktfunk_core::quic::Codec;
use punktfunk_core::reanchor::DecoderClass;

use crate::decode_cost::{self, Fit};

/// Frame slots the decoder writes into; a slot is free again once its copy has finished.
const FRAME_SLOTS: usize = 4;
/// Plane copies in flight on the GPU. Each is waited only when its command buffer comes round
/// again or its frame slot is about to be decoded into, so the copy overlaps the next decode
/// instead of being waited inside this one.
const COPIES: usize = 2;
/// How often the lane logs where a picture's time went.
const TIMING_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);
/// Device-local plane sets the presenter samples; one is reused once nothing holds it. The
/// presenter holds one per frame in flight plus one waiting in the slot, and the lane writes one.
const PLANE_SETS: usize = pf_ps5_vk::ui::FRAMES + 2;

/// One direct-memory mapping, released on drop.
struct Direct {
    addr: *mut c_void,
    len: usize,
    phys: i64,
}

// SAFETY: the mapping is process-wide memory this struct owns; access is serialized by the
// decoder's mutex.
unsafe impl Send for Direct {}

impl Direct {
    fn new(len: usize, prot: i32) -> Result<Self> {
        let len = page_align(len.max(1));
        let mut phys = 0i64;
        let mut addr = std::ptr::null_mut();
        // SAFETY: out-parameters are locals; the search range is the whole direct pool.
        unsafe {
            let limit = sceKernelGetDirectMemorySize();
            let rc = sceKernelAllocateDirectMemory(0, limit, len, PAGE, MEMORY_TYPE, &mut phys);
            if rc != 0 {
                bail!("sceKernelAllocateDirectMemory({len}): {}", pf_ps5_sys::sce_error(rc));
            }
            let rc = sceKernelMapDirectMemory(&mut addr, len, prot, 0, phys, PAGE);
            if rc != 0 {
                sceKernelReleaseDirectMemory(phys, len);
                bail!("sceKernelMapDirectMemory({len}): {}", pf_ps5_sys::sce_error(rc));
            }
        }
        Ok(Self { addr, len, phys })
    }
}

impl Drop for Direct {
    fn drop(&mut self) {
        // SAFETY: unmapping and releasing what `new` mapped; nothing uses it any more (the decoder
        // and the GPU copies that read it finished before their owners dropped this).
        unsafe {
            sceKernelMunmap(self.addr, self.len);
            sceKernelReleaseDirectMemory(self.phys, self.len);
        }
    }
}

/// The flexible workspace Videodec2 asks for on the CPU side.
struct Flexible {
    addr: *mut c_void,
    len: usize,
}

// SAFETY: as `Direct`.
unsafe impl Send for Flexible {}

impl Drop for Flexible {
    fn drop(&mut self) {
        // SAFETY: releasing what was mapped for the decoder, after the decoder is deleted.
        unsafe {
            sceKernelReleaseFlexibleMemory(self.addr, self.len);
            sceKernelMunmap(self.addr, self.len);
        }
    }
}

/// A Videodec2 compute queue and the memory it runs in, which outlives it.
struct ComputeQueue {
    queue: *mut c_void,
    _memory: Direct,
}

impl ComputeQueue {
    fn new() -> Result<Self> {
        // SAFETY: `cm` is a local out-parameter; the memory handed to the queue is owned by the
        // returned value, which releases the queue before the memory drops.
        unsafe {
            let mut cm = Videodec2ComputeMemory::new();
            check(sceVideodec2QueryComputeMemoryInfo(&mut cm), "query compute memory")?;
            let memory = Direct::new(cm.cpu_gpu_size as usize, PROT_CPU_GPU_RW)?;
            cm.cpu_gpu = memory.addr;
            cm.cpu_gpu_size = memory.len as u64;
            let mut queue = std::ptr::null_mut();
            check(
                sceVideodec2AllocateComputeQueue(&Videodec2ComputeConfig::new(), &cm, &mut queue),
                "allocate compute queue",
            )?;
            Ok(Self { queue, _memory: memory })
        }
    }
}

impl Drop for ComputeQueue {
    fn drop(&mut self) {
        // SAFETY: the decoder on this queue was deleted before its `Session` dropped the queue.
        unsafe {
            sceVideodec2ReleaseComputeQueue(self.queue);
        }
    }
}

/// What loading the module answered: 0 once loaded, `i32::MIN` before [`warm_up`] ran.
static LOADED: AtomicI32 = AtomicI32::new(i32::MIN);

/// Whether [`warm_up`] loaded the module, or the console's code where it didn't.
pub fn loaded() -> Result<()> {
    match LOADED.load(Ordering::Relaxed) {
        0 => Ok(()),
        i32::MIN => bail!("Videodec2 was never loaded"),
        rc => bail!("load Videodec2: {}", pf_ps5_sys::sce_error(rc)),
    }
}

/// Loads the module and asks for the compute memory once, before anything that could take the
/// process out of its sandbox (the 13.60 trap). Call first thing at start-up.
pub fn warm_up() {
    // SAFETY: plain calls; `mem` is a local out-parameter.
    unsafe {
        let rc = pf_ps5_sys::sysmodule::sceSysmoduleLoadModule(pf_ps5_sys::sysmodule::VIDEODEC2);
        LOADED.store(rc, Ordering::Relaxed);
        if rc != 0 {
            tracing::warn!("videodec2: load module: {}", pf_ps5_sys::sce_error(rc));
            return;
        }
        let mut mem = Videodec2ComputeMemory::new();
        let rc = sceVideodec2QueryComputeMemoryInfo(&mut mem);
        tracing::info!(
            "videodec2: compute memory {} bytes ({})",
            mem.cpu_gpu_size,
            pf_ps5_sys::sce_error(rc)
        );
    }
}

/// How a slot reaches the GPU copy.
enum Upload {
    /// The slot's own memory, imported.
    Imported {
        buffer: vk::Buffer,
        memory: vk::DeviceMemory,
    },
    /// A host-visible copy of it.
    Staged {
        buffer: vk::Buffer,
        memory: vk::DeviceMemory,
        ptr: *mut u8,
    },
}

/// The buffer the GPU copy reads one of the session's frame slots through. It goes before the
/// session, whose mapping it may import.
struct SlotBuffer {
    dev: Arc<GpuDevice>,
    upload: Upload,
}

impl Drop for SlotBuffer {
    fn drop(&mut self) {
        let (Upload::Imported { buffer, memory } | Upload::Staged { buffer, memory, .. }) = self.upload;
        // SAFETY: no copy reads the buffer any more: `Decoder` idles the device before its
        // slots drop, and a slot dropped inside `Decoder::new` never had a copy submitted.
        unsafe {
            self.dev.device.destroy_buffer(buffer, None);
            self.dev.device.free_memory(memory, None);
        }
    }
}

/// Runs its closure on drop unless [`Undo::keep`] took it. `Decoder::new` gives the command pool
/// back when a later step fails.
struct Undo<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Undo<F> {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl<F: FnOnce()> Drop for Undo<F> {
    fn drop(&mut self) {
        if let Some(undo) = self.0.take() {
            undo();
        }
    }
}

/// The device-local planes one picture is copied into.
struct PlaneSet {
    dev: Arc<GpuDevice>,
    images: [vk::Image; 2],
    memory: [vk::DeviceMemory; 2],
    views: [vk::ImageView; 2],
}

impl Drop for PlaneSet {
    fn drop(&mut self) {
        // SAFETY: the last holder drops this after its sampling frame finished; the lane keeps
        // every set until the decoder drops, which idles the device first.
        unsafe {
            for i in 0..2 {
                self.dev.device.destroy_image_view(self.views[i], None);
                self.dev.device.destroy_image(self.images[i], None);
                self.dev.device.free_memory(self.memory[i], None);
            }
        }
    }
}

/// The stream a decoder is created for, and how Videodec2 spreads its work.
#[derive(Clone, Copy)]
pub struct Setup {
    codec_type: u32,
    profile: u32,
    level: u32,
    width: u32,
    coded_height: u32,
    /// Pictures the decoder works on at once.
    pub depth: u32,
    /// The CPUs the decoder's workers run on.
    pub workers: u64,
}

impl Setup {
    /// One picture at a time, the workers on [`DEFAULT_AFFINITY`].
    pub fn new(codec: Codec, ten_bit: bool, width: u32, height: u32, hz: u32) -> Result<Self> {
        let (codec_type, profile, level) = config_for(codec, ten_bit, width, height, hz)?;
        // HEVC codes 32-row blocks: at 2160 rows a 2160-high decoder refused every picture
        // (0x811d0302), and console titles size it 2176 (H.264's 16-row macroblocks fit 2160).
        let align = if codec_type == CODEC_HEVC { 32 } else { 16 };
        Ok(Self {
            codec_type,
            profile,
            level,
            width,
            coded_height: height.div_ceil(align) * align,
            depth: 1,
            workers: DEFAULT_AFFINITY,
        })
    }
}

/// One Videodec2 decoder with every mapping it reads and writes: access units in, frame slots out.
pub struct Session {
    decoder: *mut c_void,
    depth: u32,
    needs_reset: bool,
    /// The Videodec2 calls' time for the last picture, microseconds.
    decode_us: u32,
    // `Drop` deletes the decoder first; the queue and the memory it was given go after it.
    _queue: ComputeQueue,
    _gpu: Option<Direct>,
    _cpu_gpu: Option<Direct>,
    _cpu: Option<Flexible>,
    /// An access unit stays in its slot until its picture is out, so one more than `depth`.
    inputs: Vec<Direct>,
    next_input: usize,
    frames: Vec<Direct>,
}

// SAFETY: the decoder handle and its mappings are used only through `&mut Session`.
unsafe impl Send for Session {}

impl Session {
    pub fn open(setup: &Setup, frame_slots: usize) -> Result<Self> {
        let queue = ComputeQueue::new()?;
        let mut cfg = Videodec2DecoderConfig::new();
        cfg.resource_type = RESOURCE_COMPUTE;
        cfg.codec_type = setup.codec_type;
        cfg.profile = setup.profile;
        cfg.max_level = setup.level;
        cfg.max_width = setup.width as i32;
        cfg.max_height = setup.coded_height as i32;
        cfg.max_dpb_frames = dpb_frames(setup.codec_type, setup.width, setup.coded_height);
        cfg.pipeline_depth = setup.depth;
        cfg.compute_queue = queue.queue as u64;
        cfg.cpu_affinity = setup.workers;
        cfg.cpu_priority = DEFAULT_PRIORITY;
        cfg.optimize_progressive = 1;
        // SAFETY: every out-parameter is a local. The memory and the queue handed to the decoder
        // are owned by the returned `Session`, which deletes the decoder first; a failure before
        // the decoder exists drops them alone.
        unsafe {
            let mut mem = Videodec2DecoderMemory::new();
            check(
                sceVideodec2QueryDecoderMemoryInfo(&cfg, &mut mem),
                "query decoder memory",
            )?;
            let cpu = if mem.cpu_size > 0 {
                let len = page_align(mem.cpu_size as usize);
                let mut addr = std::ptr::null_mut();
                check(
                    sceKernelMapNamedFlexibleMemory(&mut addr, len, PROT_CPU_RW, 0, c"pf-vd2-cpu".as_ptr()),
                    "map decoder workspace",
                )?;
                mem.cpu = addr;
                mem.cpu_size = len as u64;
                Some(Flexible { addr, len })
            } else {
                None
            };
            let gpu = (mem.gpu_size > 0)
                .then(|| Direct::new(mem.gpu_size as usize, PROT_CPU_W_GPU_RW))
                .transpose()?;
            if let Some(g) = &gpu {
                mem.gpu = g.addr;
                mem.gpu_size = g.len as u64;
            }
            let cpu_gpu = (mem.cpu_gpu_size > 0)
                .then(|| Direct::new(mem.cpu_gpu_size as usize, PROT_CPU_GPU_RW))
                .transpose()?;
            if let Some(g) = &cpu_gpu {
                mem.cpu_gpu = g.addr;
                mem.cpu_gpu_size = g.len as u64;
            }
            let slots = |count: usize, len: usize| -> Result<Vec<Direct>> {
                (0..count).map(|_| Direct::new(len, PROT_CPU_W_GPU_RW)).collect()
            };
            let inputs = slots(
                if setup.depth == 1 { 1 } else { setup.depth as usize + 1 },
                INPUT_SLOT_BYTES,
            )?;
            let frames = slots(frame_slots, page_align(mem.max_frame_size as usize))?;
            let mut decoder = std::ptr::null_mut();
            check(sceVideodec2CreateDecoder(&cfg, &mem, &mut decoder), "create decoder")?;
            let session = Self {
                decoder,
                depth: setup.depth,
                needs_reset: false,
                decode_us: 0,
                _queue: queue,
                _gpu: gpu,
                _cpu_gpu: cpu_gpu,
                _cpu: cpu,
                inputs,
                next_input: 0,
                frames,
            };
            check(sceVideodec2Reset(decoder), "reset")?;
            Ok(session)
        }
    }

    /// Decodes one access unit into frame slot `slot`. `None` is a unit that brought no picture:
    /// above depth one the picture comes from a later call or from [`Session::flush`]. After an
    /// error the next unit starts from a reset, so it has to be a keyframe.
    pub fn decode(&mut self, au: &[u8], slot: usize) -> Result<Option<Videodec2Output>> {
        let at = &self.inputs[self.next_input];
        if au.len() > at.len {
            bail!(
                "access unit of {} bytes exceeds the {}-byte input slot",
                au.len(),
                at.len
            );
        }
        self.next_input = (self.next_input + 1) % self.inputs.len();
        if self.needs_reset {
            // SAFETY: a live decoder handle.
            check(unsafe { sceVideodec2Reset(self.decoder) }, "reset")?;
            self.needs_reset = false;
        }
        let started = Instant::now();
        let mut frame = self.offer(slot);
        let mut out = Videodec2Output::new();
        // SAFETY: the input slot is writable for its length and holds no unit the decoder still
        // reads: there is one more than the pictures it works on. The structs are locals the
        // calls borrow, and the frame slot is this session's.
        let rc = unsafe {
            std::ptr::copy_nonoverlapping(au.as_ptr(), at.addr.cast::<u8>(), au.len());
            let mut input = Videodec2Input::new();
            input.au = at.addr;
            input.au_size = au.len() as u64;
            input.dts = u64::MAX;
            let mut rc = sceVideodec2Decode(self.decoder, &mut input, &mut frame, &mut out);
            // Depth one: a picture Decode did not return comes from Flush into the same frame,
            // for either codec (`src/moonlight_stream.cpp:2035-2041`).
            if rc == 0 && out.valid == 0 && self.depth == 1 {
                out = Videodec2Output::new();
                rc = sceVideodec2Flush(self.decoder, &mut frame, &mut out);
            }
            rc
        };
        self.settle("decode", rc, &out)?;
        self.decode_us = micros(started);
        Ok((out.valid != 0 && out.picture_count == 1).then_some(out))
    }

    /// Waits for the oldest picture still in the decoder. Once a flush has run, Videodec2 refuses
    /// a decode until every picture is out, so the caller flushes until the decoder is empty.
    pub fn flush(&mut self, slot: usize) -> Result<()> {
        let mut frame = self.offer(slot);
        let mut out = Videodec2Output::new();
        // SAFETY: a live decoder handle, locals, and a frame slot of this session.
        let rc = unsafe { sceVideodec2Flush(self.decoder, &mut frame, &mut out) };
        self.settle("flush", rc, &out)?;
        if out.valid == 0 {
            self.needs_reset = true;
            bail!("flush brought no picture");
        }
        Ok(())
    }

    fn offer(&self, slot: usize) -> Videodec2Frame {
        let mut frame = Videodec2Frame::new();
        frame.buffer = self.frames[slot].addr;
        frame.buffer_size = self.frames[slot].len as u64;
        frame
    }

    fn settle(&mut self, what: &str, rc: i32, out: &Videodec2Output) -> Result<()> {
        if rc != 0 || out.error != 0 {
            self.needs_reset = true;
            bail!("{what}: {} (error flag {})", pf_ps5_sys::sce_error(rc), out.error);
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the decoder is deleted before its queue and memory, which drop after this.
        unsafe {
            sceVideodec2DeleteDecoder(self.decoder);
        }
    }
}

struct Decoder {
    dev: Arc<GpuDevice>,
    ten_bit: bool,
    hevc: bool,
    /// The visible picture.
    width: u32,
    height: u32,
    /// One per frame slot of `session`, and dropped before it.
    uploads: Vec<SlotBuffer>,
    session: Session,
    next_frame: usize,
    planes: Vec<Arc<PlaneSet>>,
    pool: vk::CommandPool,
    copies: [PlaneCopy; COPIES],
    next_copy: usize,
    timing: Timing,
    color: ColorDesc,
}

// SAFETY: the decoder handle and mappings are used only under the sink's mutex.
unsafe impl Send for Decoder {}

/// One plane copy's command buffer and fence, and the frame slot it reads while in flight.
struct PlaneCopy {
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    reading: Option<usize>,
}

/// Where the lane's time went over one [`TIMING_WINDOW`]: the Videodec2 calls (what
/// `ProsperoLight` times, `src/moonlight_stream.cpp:1989-2001,2040-2045`) and the plane copy's
/// submit, which includes waiting out the presenter's turn and an earlier copy.
struct Timing {
    since: Instant,
    pictures: u32,
    empty: u32,
    decode_us: u64,
    decode_max_us: u32,
    copy_us: u64,
    copy_max_us: u32,
    /// The decode time against the unit's size, since the decoder opened.
    fit: Fit,
    /// The slices the host put into this window's first unit.
    slices: usize,
    workers: u64,
}

impl Timing {
    fn new(workers: u64) -> Self {
        Self {
            since: Instant::now(),
            pictures: 0,
            empty: 0,
            decode_us: 0,
            decode_max_us: 0,
            copy_us: 0,
            copy_max_us: 0,
            fit: Fit::default(),
            slices: 0,
            workers,
        }
    }

    /// `None` as `copy_us` is a unit that brought no picture.
    fn note(&mut self, au: &[u8], hevc: bool, decode_us: u32, copy_us: Option<u32>) {
        if self.pictures + self.empty == 0 {
            self.slices = decode_cost::slices(au, hevc);
        }
        self.decode_us += u64::from(decode_us);
        self.decode_max_us = self.decode_max_us.max(decode_us);
        match copy_us {
            Some(us) => {
                self.pictures += 1;
                self.copy_us += u64::from(us);
                self.copy_max_us = self.copy_max_us.max(us);
                self.fit.add(au.len(), decode_us);
            }
            None => self.empty += 1,
        }
        if self.since.elapsed() < TIMING_WINDOW {
            return;
        }
        let calls = u64::from(self.pictures + self.empty).max(1);
        let ms = |us: u64| us as f64 / 1000.0;
        tracing::debug!(
            "videodec2[2s]: {} pictures, {} without one; decode mean {:.1}ms max {:.1}ms; copy mean {:.1}ms max {:.1}ms; {}",
            self.pictures,
            self.empty,
            ms(self.decode_us / calls),
            ms(u64::from(self.decode_max_us)),
            ms(self.copy_us / u64::from(self.pictures.max(1))),
            ms(u64::from(self.copy_max_us)),
            self.cost(),
        );
        *self = Self {
            fit: self.fit,
            slices: self.slices,
            ..Self::new(self.workers)
        };
    }

    /// The decoder's cost so far, with what it was measured on.
    fn cost(&self) -> String {
        format!("cost {}, {} slices, workers {:#x}", self.fit, self.slices, self.workers)
    }
}

fn micros(since: Instant) -> u32 {
    u32::try_from(since.elapsed().as_micros()).unwrap_or(u32::MAX)
}

/// Opens Videodec2 sinks that publish to the presenter's slot.
#[derive(Clone)]
pub struct Vd2Lane {
    dev: Arc<GpuDevice>,
    slot: Arc<VideoSlot>,
}

impl Vd2Lane {
    pub fn new(dev: Arc<GpuDevice>, slot: Arc<VideoSlot>) -> Self {
        Self { dev, slot }
    }

    /// `workers` is the CPUs asked for the decoder's workers.
    pub fn open(&self, spec: &StreamSpec, workers: u64) -> Result<Box<dyn VideoSink>> {
        let decoder = Decoder::new(self.dev.clone(), spec, workers)?;
        Ok(Box::new(Vd2Sink {
            decoder: Mutex::new(decoder),
            slot: self.slot.clone(),
            hud: spec.hud.clone(),
            video_e2e: spec.video_e2e.clone(),
            started: Instant::now(),
        }))
    }
}

/// Profile and level for a mode, from the table console titles decode with.
fn config_for(codec: Codec, ten_bit: bool, width: u32, height: u32, hz: u32) -> Result<(u32, u32, u32)> {
    let fast = hz > 60;
    let big = width * height;
    match codec {
        Codec::H264 => {
            let level = if big > 2560 * 1440 {
                if fast {
                    60
                } else {
                    52
                }
            } else if big > 1920 * 1088 && fast {
                52
            } else {
                51
            };
            Ok((CODEC_AVC, AVC_HIGH, level))
        }
        Codec::H265 => {
            let level = match (big > 2560 * 1440, big > 1920 * 1088, fast) {
                (true, _, true) => 156,
                (true, _, false) | (false, true, true) => 153,
                (false, true, false) | (false, false, true) => 150,
                (false, false, false) => 123,
            };
            Ok((CODEC_HEVC, if ten_bit { HEVC_MAIN10 } else { HEVC_MAIN }, level))
        }
        Codec::Av1 | Codec::PyroWave => bail!("Videodec2 decodes H.264 and HEVC, not codec 0x{:02x}", codec.bit()),
    }
}

/// The DPB a conforming stream of this size may ask for, plus the picture being decoded. A
/// smaller one fails every picture `OVERSIZE_DECODE`: VAAPI on Intel reserves nine references
/// at 1440p. Sized against level 5.1/5.0 so 4K stays at six, what the decoder has always had.
fn dpb_frames(codec_type: u32, width: u32, coded_height: u32) -> i32 {
    if codec_type == CODEC_HEVC {
        // H.265 A.4.2, MaxLumaPs 8 912 896; maxDpbSize already counts the current picture.
        let (ps, max) = (width * coded_height, 8_912_896);
        match ps {
            _ if ps <= max / 4 => 16,
            _ if ps <= max / 2 => 12,
            _ if ps <= max * 3 / 4 => 8,
            _ => 6,
        }
    } else {
        // H.264 A.3.1, MaxDpbMbs 184 320; max_dec_frame_buffering leaves out the current picture.
        // Videodec2 refuses more than 16 (`0x811d0209` from the memory query at 1080p's 17).
        let mbs = width.div_ceil(16) * coded_height.div_ceil(16);
        ((184_320 / mbs).clamp(1, 16) as i32 + 1).min(16)
    }
}

impl Decoder {
    /// Asks for `workers` as the decoder's CPUs, then for [`DEFAULT_AFFINITY`] where Videodec2
    /// refuses them.
    fn new(dev: Arc<GpuDevice>, spec: &StreamSpec, workers: u64) -> Result<Self> {
        let ten_bit = spec.bit_depth >= 10;
        let mut setup = Setup::new(spec.codec, ten_bit, spec.width, spec.height, spec.refresh_hz)?;
        let session = match Session::open(&Setup { workers, ..setup }, FRAME_SLOTS) {
            Ok(session) => {
                setup.workers = workers;
                session
            }
            Err(e) if workers != setup.workers => {
                tracing::warn!(
                    "videodec2: workers {workers:#x} refused, taking {:#x}: {e:#}",
                    setup.workers
                );
                Session::open(&setup, FRAME_SLOTS)?
            }
            Err(e) => return Err(e),
        };
        let uploads = session
            .frames
            .iter()
            .map(|slot| {
                Ok(SlotBuffer {
                    dev: dev.clone(),
                    upload: upload_for(&dev, slot)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        // SAFETY: every object is created on `dev` and owned by the returned `Decoder`; on an
        // early return the guard destroys the pool.
        unsafe {
            let pool = dev.device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(dev.qf)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )?;
            let pool_dev = dev.clone();
            let destroy_pool = Undo(Some(move || pool_dev.device.destroy_command_pool(pool, None)));
            let cmds = dev.device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(COPIES as u32),
            )?;
            let mut copies: Vec<PlaneCopy> = Vec::with_capacity(COPIES);
            for cmd in cmds {
                let fence = match dev.device.create_fence(&vk::FenceCreateInfo::default(), None) {
                    Ok(fence) => fence,
                    Err(e) => {
                        copies.iter().for_each(|c| dev.device.destroy_fence(c.fence, None));
                        return Err(e.into());
                    }
                };
                copies.push(PlaneCopy {
                    cmd,
                    fence,
                    reading: None,
                });
            }
            let copies: [PlaneCopy; COPIES] = copies
                .try_into()
                .map_err(|_| anyhow!("allocated the wrong number of copy command buffers"))?;
            let imported = uploads.iter().all(|u| matches!(u.upload, Upload::Imported { .. }));
            tracing::info!(
                "videodec2: {}x{} (coded {}) codec {:#x} profile {} level {}, dpb {}, workers {:#x}, frame slot {} bytes, {}",
                spec.width,
                spec.height,
                setup.coded_height,
                setup.codec_type,
                setup.profile,
                setup.level,
                dpb_frames(setup.codec_type, setup.width, setup.coded_height),
                setup.workers,
                session.frames[0].len,
                if imported { "imported (step 2)" } else { "staged (step 3)" }
            );
            destroy_pool.keep();
            Ok(Self {
                dev,
                ten_bit,
                hevc: setup.codec_type == CODEC_HEVC,
                width: spec.width,
                height: spec.height,
                uploads,
                session,
                next_frame: 0,
                planes: Vec::new(),
                pool,
                copies,
                next_copy: 0,
                timing: Timing::new(setup.workers),
                color: ColorDesc {
                    primaries: spec.color.primaries,
                    transfer: spec.color.transfer,
                    matrix: spec.color.matrix,
                    full_range: spec.color.full_range != 0,
                },
            })
        }
    }

    /// Decodes one access unit; `Some` is a picture ready on the GPU.
    fn decode(&mut self, au: &[u8]) -> Result<Option<(Arc<PlaneSet>, u32)>> {
        let slot = self.next_frame;
        self.next_frame = (self.next_frame + 1) % FRAME_SLOTS;
        for i in 0..COPIES {
            if self.copies[i].reading == Some(slot) {
                self.wait_copy(i)?;
            }
        }
        let out = self.session.decode(au, slot)?;
        let decode_us = self.session.decode_us;
        let Some(out) = out else {
            self.timing.note(au, self.hevc, decode_us, None);
            return Ok(None);
        };
        let index = self
            .session
            .frames
            .iter()
            .position(|f| f.addr == out.buffer)
            .ok_or_else(|| anyhow!("decoder wrote outside the frame pool"))?;
        let copying = Instant::now();
        let planes = self.copy(index, &out)?;
        self.timing.note(au, self.hevc, decode_us, Some(micros(copying)));
        Ok(planes.map(|planes| (planes, out.height)))
    }

    /// Waits for copy `i` to finish, if it is in flight, and frees its command buffer and slot.
    /// A copy that outlasts the wait stays in flight, so the next call waits for it again.
    fn wait_copy(&mut self, i: usize) -> Result<()> {
        let c = &mut self.copies[i];
        if c.reading.is_some() {
            // SAFETY: the fence is this decoder's and was submitted with copy `i`.
            unsafe {
                self.dev
                    .device
                    .wait_for_fences(&[c.fence], true, 1_000_000_000)
                    .context("plane copy")?;
                self.dev.device.reset_fences(&[c.fence])?;
            }
            c.reading = None;
        }
        Ok(())
    }

    /// A plane set nothing else holds, or a new one while there are fewer than [`PLANE_SETS`].
    fn free_planes(&mut self, coded_w: u32, coded_h: u32) -> Result<Option<Arc<PlaneSet>>> {
        if let Some(p) = self.planes.iter().find(|p| Arc::strong_count(p) == 1) {
            return Ok(Some(p.clone()));
        }
        if self.planes.len() >= PLANE_SETS {
            return Ok(None);
        }
        let (yf, cf) = if self.ten_bit {
            (vk::Format::R16_UNORM, vk::Format::R16G16_UNORM)
        } else {
            (vk::Format::R8_UNORM, vk::Format::R8G8_UNORM)
        };
        let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
        let local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let (yi, ym) = pf_ps5_vk::util::image(
            &self.dev,
            vk::Extent2D {
                width: coded_w,
                height: coded_h,
            },
            yf,
            usage,
            local,
        )?;
        let (ci, cm) = pf_ps5_vk::util::image(
            &self.dev,
            vk::Extent2D {
                width: coded_w / 2,
                height: coded_h / 2,
            },
            cf,
            usage,
            local,
        )?;
        let set = Arc::new(PlaneSet {
            dev: self.dev.clone(),
            images: [yi, ci],
            memory: [ym, cm],
            views: [
                pf_ps5_vk::util::view(&self.dev, yi, yf)?,
                pf_ps5_vk::util::view(&self.dev, ci, cf)?,
            ],
        });
        self.planes.push(set.clone());
        Ok(Some(set))
    }

    /// Copies frame slot `index` into a free plane set without waiting for the copy: the
    /// presenter samples the set on the same queue, after it, and the barriers below order the
    /// two. `None` skips the picture when the presenter still holds every set: the decoder's
    /// state is intact, so this is a dropped frame, never a reason to freeze or ask for a keyframe.
    fn copy(&mut self, index: usize, out: &Videodec2Output) -> Result<Option<Arc<PlaneSet>>> {
        let bytes_per_sample = if self.ten_bit { 2 } else { 1 };
        let pitch_bytes = if out.pitch_bytes != 0 {
            out.pitch_bytes as usize
        } else {
            out.pitch as usize * bytes_per_sample
        };
        let coded_h = out.height;
        let y_bytes = pitch_bytes * coded_h as usize;
        let uv_bytes = pitch_bytes * (coded_h as usize).div_ceil(2);
        // Both copies below read `y_bytes + uv_bytes` from the slot.
        let slot_len = self.session.frames[index].len;
        if y_bytes + uv_bytes > slot_len {
            bail!(
                "picture of {} bytes exceeds the {slot_len}-byte frame slot",
                y_bytes + uv_bytes
            );
        }
        let Some(planes) = self.free_planes(out.width, coded_h)? else {
            tracing::warn!("videodec2: every plane set is still on screen — skipping this picture");
            return Ok(None);
        };
        let buffer = match &self.uploads[index].upload {
            Upload::Imported { buffer, .. } => *buffer,
            Upload::Staged { buffer, ptr, .. } => {
                // SAFETY: the staging buffer maps the slot's length and the copy stays inside it
                // (checked above); the decoder finished writing the slot before Decode returned.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.session.frames[index].addr.cast::<u8>(),
                        *ptr,
                        y_bytes + uv_bytes,
                    );
                }
                *buffer
            }
        };
        let i = self.next_copy;
        self.next_copy = (i + 1) % COPIES;
        self.wait_copy(i)?;
        let (cmd, fence) = (self.copies[i].cmd, self.copies[i].fence);
        let dev = &self.dev;
        let row = |pitch: usize, texel: usize| (pitch / texel) as u32;
        // SAFETY: the command buffer and fence are this decoder's and idle (waited above); the
        // images belong to the plane set, which only this lane writes while it is free.
        unsafe {
            dev.device
                .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())?;
            dev.device.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            for image in planes.images {
                // After the presenter's last read and any earlier copy into this set, which a
                // replaced picture can leave in flight.
                pf_ps5_vk::util::barrier(
                    dev,
                    cmd,
                    image,
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    (
                        vk::PipelineStageFlags2::FRAGMENT_SHADER | vk::PipelineStageFlags2::COPY,
                        vk::AccessFlags2::TRANSFER_WRITE,
                    ),
                    (vk::PipelineStageFlags2::COPY, vk::AccessFlags2::TRANSFER_WRITE),
                );
            }
            let layers = vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                layer_count: 1,
                ..Default::default()
            };
            let y = [vk::BufferImageCopy::default()
                .buffer_row_length(row(pitch_bytes, bytes_per_sample))
                .image_subresource(layers)
                .image_extent(vk::Extent3D {
                    width: out.width,
                    height: coded_h,
                    depth: 1,
                })];
            let uv = [vk::BufferImageCopy::default()
                .buffer_offset(y_bytes as u64)
                .buffer_row_length(row(pitch_bytes, bytes_per_sample * 2))
                .image_subresource(layers)
                .image_extent(vk::Extent3D {
                    width: out.width / 2,
                    height: coded_h / 2,
                    depth: 1,
                })];
            dev.device.cmd_copy_buffer_to_image(
                cmd,
                buffer,
                planes.images[0],
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &y,
            );
            dev.device.cmd_copy_buffer_to_image(
                cmd,
                buffer,
                planes.images[1],
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &uv,
            );
            for image in planes.images {
                pf_ps5_vk::util::barrier(
                    dev,
                    cmd,
                    image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    (vk::PipelineStageFlags2::COPY, vk::AccessFlags2::TRANSFER_WRITE),
                    (vk::PipelineStageFlags2::FRAGMENT_SHADER, vk::AccessFlags2::SHADER_READ),
                );
            }
            dev.device.end_command_buffer(cmd)?;
            let cmds = [cmd];
            dev.vkd.queue_lock.yield_to_present();
            {
                let _q = dev.vkd.queue_lock.guard();
                dev.device
                    .queue_submit(dev.queue, &[vk::SubmitInfo::default().command_buffers(&cmds)], fence)?;
            }
        }
        self.copies[i].reading = Some(index);
        Ok(Some(planes))
    }
}

/// The slot imported as a buffer, or a staging buffer when the driver refuses the pointer.
fn upload_for(dev: &GpuDevice, slot: &Direct) -> Result<Upload> {
    if dev.host_memory_import {
        match import(dev, slot) {
            Ok(u) => return Ok(u),
            Err(e) => tracing::warn!("videodec2: host-pointer import refused, staging instead: {e:#}"),
        }
    }
    let (buffer, memory, ptr) = pf_ps5_vk::util::host_buffer(dev, slot.len as u64, vk::BufferUsageFlags::TRANSFER_SRC)?;
    Ok(Upload::Staged { buffer, memory, ptr })
}

fn import(dev: &GpuDevice, slot: &Direct) -> Result<Upload> {
    let ext = ash::ext::external_memory_host::Device::new(&dev.instance, &dev.device);
    let mut props = vk::MemoryHostPointerPropertiesEXT::default();
    // SAFETY: the pointer is a live direct-memory mapping of `slot.len` bytes, 16 KiB aligned.
    unsafe {
        (ext.fp().get_memory_host_pointer_properties_ext)(
            dev.device.handle(),
            vk::ExternalMemoryHandleTypeFlags::HOST_ALLOCATION_EXT,
            slot.addr,
            &mut props,
        )
    }
    .result()?;
    let mut external = vk::ExternalMemoryBufferCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::HOST_ALLOCATION_EXT);
    // SAFETY: builders are locals; the buffer and memory are destroyed with the frame slot, or
    // here when the import fails, since the caller then stages instead.
    unsafe {
        let buffer = dev.device.create_buffer(
            &vk::BufferCreateInfo::default()
                .size(slot.len as u64)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .push_next(&mut external),
            None,
        )?;
        let req = dev.device.get_buffer_memory_requirements(buffer);
        let imported = dev
            .memory_type(
                req.memory_type_bits & props.memory_type_bits,
                vk::MemoryPropertyFlags::empty(),
            )
            .ok_or_else(|| anyhow!("no memory type takes the host pointer"))
            .and_then(|index| {
                let mut import = vk::ImportMemoryHostPointerInfoEXT::default()
                    .handle_type(vk::ExternalMemoryHandleTypeFlags::HOST_ALLOCATION_EXT)
                    .host_pointer(slot.addr);
                let memory = dev.device.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(slot.len as u64)
                        .memory_type_index(index)
                        .push_next(&mut import),
                    None,
                )?;
                if let Err(e) = dev.device.bind_buffer_memory(buffer, memory, 0) {
                    dev.device.free_memory(memory, None);
                    return Err(e.into());
                }
                Ok(memory)
            });
        match imported {
            Ok(memory) => Ok(Upload::Imported { buffer, memory }),
            Err(e) => {
                dev.device.destroy_buffer(buffer, None);
                Err(e)
            }
        }
    }
}

fn check(rc: i32, what: &str) -> Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(anyhow!("videodec2 {what}: {}", pf_ps5_sys::sce_error(rc)))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        tracing::info!(
            "videodec2: closed after {} pictures; {}",
            self.timing.fit.pictures(),
            self.timing.cost()
        );
        let dev = self.dev.clone();
        {
            let _q = dev.vkd.queue_lock.guard();
            // SAFETY: idling the shared device before the slots and buffers go.
            let _ = unsafe { dev.device.device_wait_idle() };
        }
        // SAFETY: the Vulkan objects are this decoder's and idle.
        unsafe {
            for c in &self.copies {
                dev.device.destroy_fence(c.fence, None);
            }
            dev.device.destroy_command_pool(self.pool, None);
        }
    }
}

struct Vd2Sink {
    decoder: Mutex<Decoder>,
    slot: Arc<VideoSlot>,
    hud: Arc<punktfunk_core::hud::Stats>,
    video_e2e: VideoE2e,
    started: Instant,
}

impl VideoSink for Vd2Sink {
    fn name(&self) -> &'static str {
        "Videodec2"
    }

    fn caps(&self) -> VideoSinkCaps {
        VideoSinkCaps {
            pts: true,
            partial_au: false,
            flush: false,
            intra_only: false,
            holds_pts: false,
            plane_paced: false,
            decoder_class: DecoderClass::Strict,
            wave_heals: false,
        }
    }

    fn feed(&self, au: &[u8], _pts_ns: u64, flags: FeedFlags) -> Result<()> {
        let mut d = self.decoder.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((planes, coded_h)) = d.decode(au)? else {
            return Ok(());
        };
        let views = planes.views;
        let uv_scale = [1.0, d.height as f32 / coded_h.max(1) as f32];
        self.slot.publish(Picture {
            planes: Planes::Two(views),
            layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            width: d.width,
            height: d.height,
            color: d.color,
            depth: if d.ten_bit { 10 } else { 8 },
            msb_packed: d.ten_bit,
            sample_scale: if d.ten_bit { 64.0 } else { 1.0 },
            uv_scale,
            decoded_at: Instant::now(),
            pts_ns: flags.host_pts_ns,
            decoded_ns: u64::try_from(punktfunk_core::client::now_realtime_ns()).unwrap_or(0),
            turn: None,
            hud: Some(self.hud.clone()),
            video_e2e: self.video_e2e.clone(),
            hold: Box::new(planes),
        });
        Ok(())
    }

    fn clock(&self) -> Option<&dyn MediaClock> {
        Some(self)
    }

    /// The Videodec2 calls alone. The plane copy and the presenter's turn are this lane's
    /// cost, not the decoder's, and charging them parked the bitrate controller at a fraction
    /// of what the decoder sustains.
    fn decode_us(&self) -> Option<u32> {
        Some(
            self.decoder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .session
                .decode_us,
        )
    }
}

impl MediaClock for Vd2Sink {
    fn now_ns(&self) -> u64 {
        self.started.elapsed().as_nanos() as u64
    }
}
