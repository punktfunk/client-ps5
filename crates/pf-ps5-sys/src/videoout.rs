//! libSceVideoOut beside Mesa's WSI: the display's HDR capability, read before the WSI opens the
//! output for the process; a variable refresh of the output the WSI opened; and two probes. HDR10
//! scan-out registers buffers in the HDR10 pixel format and flips solid PQ fills, so the 64 KiB
//! tiling needs no swizzle. Output mode asks the output for each colorimetry and for a variable
//! refresh, under a grey SDR picture.

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::{kernel, sce_error, vrr};

const USER_SYSTEM: i32 = 0xff;
/// Packed R10 G10 B10 A2, red in the low bits; the format tags the output BT.2020 / PQ.
pub const FORMAT_HDR10: u64 = 0x8100_0704_2200_0000;
const TILING_64KB_R_X: u32 = 0;
const FORMAT_SDR: u64 = 0x8000_0000_0000_0000;
/// A flip at the next vblank, and one at the next line.
const FLIP_VSYNC: u32 = 1;
const FLIP_HSYNC: u32 = 2;
/// `sceVideoOutConfigureOutput` presets: the output's own mode, and 119.88 Hz.
const REQUEST_DEFAULT: u32 = 1;
const REQUEST_120_HZ: u32 = 15;
/// Opaque mid grey in the SDR format.
const GREY: u32 = 0xff80_8080;
/// The flip and vblank status records' words, a count and its process time first (shadPS4
/// `video_out.h`; Mesa's `wsi_common_videoout.c` reads the flip record's fourth).
const STATUS_WORDS: usize = 16;
const STATUS_PROCESS_TIME: usize = 1;
const STATUS_FLIP_ARG: usize = 3;
/// Colorimetry values asked for in turn. Firmware's log names the output's own state `0x5`
/// for 709 and `0xe` for BT.2020 PQ; shadPS4 has 12 for the PS4's BT.2020 PQ request.
const COLORIMETRIES: core::ops::RangeInclusive<u8> = 0..=15;
/// Flip rates paced under a variable refresh. 90 and 100 divide no 119.88 Hz grid.
const PACES: [u32; 4] = [60, 90, 100, 50];
/// `sceVideoOutConfigureOutput` presets asked about: 1 and 15 are known, the rest is the search
/// for the one that holds the output at 59.94 Hz.
const PRESETS: core::ops::RangeInclusive<u32> = 0..=31;
/// The mode record's refresh rates (shadPS4 `video_out.h`).
const REFRESH_59_94: u64 = 3;
const REFRESH_119_88: u64 = 13;
const WIDTH: u32 = 3840;
const HEIGHT: u32 = 2160;
const ALIGN: usize = 2 << 20;
/// Four bytes a pixel, height rounded to 128-row tiles, rounded to the alignment.
const BUFFER_BYTES: usize = (4 * WIDTH as usize * HEIGHT.div_ceil(128) as usize * 128).div_ceil(ALIGN) * ALIGN;
const DIRECT_TYPE_CPU: i32 = 12;
const PROT_CPU_GPU_RW: i32 = 0x01 | 0x02 | 0x10 | 0x20;
/// The capability word's bit for a display that shows BT.2020 PQ (shadPS4 `video_out.h`).
pub const CAPABILITY_BT2020_PQ: u64 = 0x80;
/// Record sizes offered to the capability call, smallest first. shadPS4's record is one `u64`.
const CAPABILITY_SIZES: [usize; 3] = [8, 16, 32];

/// The output mode a title asks for (shadPS4 `video_out.cpp`): `0xff` in a field is "any".
#[repr(C)]
pub struct Mode {
    pub size: u32,
    pub encoding: u8,
    pub range: u8,
    pub colorimetry: u8,
    pub depth: u8,
    pub refresh_rate: u64,
    pub resolution: u64,
    pub reserved: [u8; 8],
}

const _: () = assert!(size_of::<Mode>() == 32);

type ModeSetAny = unsafe extern "C" fn(*mut Mode, u32);
type ConfigureOutputMode = unsafe extern "C" fn(i32, u32, *const Mode, *const c_void, u32, u32) -> i32;
type VrrUnpeg = unsafe extern "C" fn(i32) -> i32;
type VrrPeg = unsafe extern "C" fn(i32, u64, u64) -> i32;

/// The two calls of a variable refresh.
struct Vrr {
    unpeg: VrrUnpeg,
    peg: VrrPeg,
}

impl Vrr {
    /// The title's own imports, or what a lookup by name finds where the loader bound neither.
    /// `Err` is the lookup's code: system software before 5.02 has neither call.
    fn find() -> Result<Self, i32> {
        let imports = [
            sceVideoOutVrrUnpegFromFixedRate as *const (),
            sceVideoOutVrrPegToFixedRate as *const (),
        ];
        // SAFETY: a live local. Volatile, because to the compiler no function is at address 0
        // and it would drop the check.
        let [unpeg, peg] = unsafe { core::ptr::read_volatile(&imports) };
        if vrr::bound(unpeg.addr(), peg.addr()) {
            return Ok(Self {
                unpeg: sceVideoOutVrrUnpegFromFixedRate,
                peg: sceVideoOutVrrPegToFixedRate,
            });
        }
        let module = kernel::module("libSceVideoOut.sprx")?;
        let unpeg = kernel::export(module, c"sceVideoOutVrrUnpegFromFixedRate")?;
        let peg = kernel::export(module, c"sceVideoOutVrrPegToFixedRate")?;
        // SAFETY: both are the module's exports under their own names: a handle, and a handle
        // with two reserved words.
        Ok(unsafe {
            Self {
                unpeg: core::mem::transmute::<*mut c_void, VrrUnpeg>(unpeg),
                peg: core::mem::transmute::<*mut c_void, VrrPeg>(peg),
            }
        })
    }

    /// Lets flips set the refresh of `handle`'s output.
    fn unpeg(&self, handle: i32) -> i32 {
        // SAFETY: a plain call; a handle `VideoOut` does not know is an error code.
        unsafe { (self.unpeg)(handle) }
    }

    /// Holds the refresh at the output's mode again. Refused without an unpeg before it.
    fn peg(&self, handle: i32) -> i32 {
        // SAFETY: as above; the reserved words are zero.
        unsafe { (self.peg)(handle, 0, 0) }
    }
}

#[repr(C)]
struct Buffer {
    data: *mut c_void,
    metadata: *mut c_void,
    reserved: [*mut c_void; 2],
}

extern "C" {
    // The wrapped names' own functions (`scripts/link-title.sh`): what this crate opens and
    // flips itself never passes the wraps below.
    #[link_name = "__real_sceVideoOutOpen"]
    fn sceVideoOutOpen(user: i32, bus: i32, index: i32, param: *const c_void) -> i32;
    #[link_name = "__real_sceVideoOutSubmitFlip"]
    fn sceVideoOutSubmitFlip(handle: i32, index: i32, mode: u32, arg: i64) -> i32;
    #[link_name = "__real_sceAgcDriverSubmitDcb"]
    fn sceAgcDriverSubmitDcb(description: *const c_void) -> i32;
    fn sceAgcSuspendPoint() -> i32;
    fn sceVideoOutClose(handle: i32) -> i32;
    fn sceVideoOutSetFlipRate(handle: i32, rate: i32) -> i32;
    fn sceVideoOutConfigureOutput(
        handle: i32,
        request: u32,
        a: *const c_void,
        b: *const c_void,
        c: *const c_void,
    ) -> i32;
    fn sceVideoOutSetBufferAttribute2(
        attr: *mut c_void,
        format: u64,
        tiling: u32,
        width: u32,
        height: u32,
        r1: u64,
        r2: u32,
        r3: u64,
    );
    fn sceVideoOutRegisterBuffers2(
        handle: i32,
        set: i32,
        start: i32,
        buffers: *mut Buffer,
        count: i32,
        attr: *mut c_void,
        r: i32,
        option: *mut c_void,
    ) -> i32;
    fn sceVideoOutWaitVblank(handle: i32) -> i32;
    fn sceVideoOutGetVblankStatus(handle: i32, status: *mut [u64; STATUS_WORDS]) -> i32;
    fn sceVideoOutGetFlipStatus(handle: i32, status: *mut [u64; STATUS_WORDS]) -> i32;
    /// Positive where the output takes `request`.
    fn sceVideoOutIsOutputSupported(
        handle: i32,
        request: u32,
        a: *const c_void,
        b: *const c_void,
        c: *const c_void,
    ) -> i32;
    /// NID `kGVLc3htQE8`. The trailing `_` is the sized form, like `sceVideoOutModeSetAny_`:
    /// `size` is the caller's record, and a size it refuses fails `0x80290001`.
    fn sceVideoOutGetDeviceCapabilityInfo_(handle: i32, info: *mut u64, size: usize) -> i32;
    // Only through `Vrr::find`: a call to an import the system software lacks ends the process.
    // Not weak: the loader leaves a weak import empty even where the function exists.
    fn sceVideoOutVrrUnpegFromFixedRate(handle: i32) -> i32;
    fn sceVideoOutVrrPegToFixedRate(handle: i32, reserved1: u64, reserved2: u64) -> i32;
}

/// The display's capability word and the record size it answered at,
/// [`CAPABILITY_BT2020_PQ`] set when it shows HDR10. Opens and closes its own handle: Mesa's WSI
/// keeps the output once it opens it, so this runs first.
pub fn device_capability() -> Result<(u64, usize), i32> {
    // SAFETY: a null parameter block is the default output; the handle is closed below.
    let handle = unsafe { sceVideoOutOpen(USER_SYSTEM, 0, 0, core::ptr::null()) };
    if handle < 0 {
        return Err(handle);
    }
    // Sized for the widest record offered, in case this firmware's is wider than the one word.
    let mut info = [0_u64; 4];
    let mut answer = Err(0);
    for size in CAPABILITY_SIZES {
        // SAFETY: `info` is live, and 32 bytes long, the largest size offered.
        let rc = unsafe { sceVideoOutGetDeviceCapabilityInfo_(handle, info.as_mut_ptr(), size) };
        answer = if rc == 0 { Ok((info[0], size)) } else { Err(rc) };
        if rc == 0 {
            break;
        }
    }
    // SAFETY: `handle` came from sceVideoOutOpen and isn't used again.
    unsafe { sceVideoOutClose(handle) };
    answer
}

/// The output Mesa's WSI opened, negative before it did. Only the WSI calls the wrapped
/// `sceVideoOutOpen`, so no handle this crate opens lands here. The WSI opens one for the
/// process's life and never closes it.
static WSI: AtomicI32 = AtomicI32::new(-1);
/// Flips set the refresh of the WSI's output.
static UNPEGGED: AtomicBool = AtomicBool::new(false);
/// Flips that started a scan-out at once since the last [`unpeg`], and the process time of the
/// latest.
static AT_ONCE: AtomicU32 = AtomicU32::new(0);
static AT_ONCE_US: AtomicU64 = AtomicU64::new(0);
/// The answer to such a flip the output refused, 0 while it refused none.
static REFUSED: AtomicI32 = AtomicI32::new(0);

/// `sceVideoOutOpen` as Mesa's WSI calls it, bound with `--wrap=sceVideoOutOpen`.
///
/// # Safety
/// As `sceVideoOutOpen`.
#[no_mangle]
pub unsafe extern "C" fn __wrap_sceVideoOutOpen(user: i32, bus: i32, index: i32, param: *const c_void) -> i32 {
    // SAFETY: the caller's arguments, passed through.
    let handle = unsafe { sceVideoOutOpen(user, bus, index, param) };
    if handle >= 0 {
        WSI.store(handle, Relaxed);
    }
    handle
}

/// `sceVideoOutSubmitFlip` as Mesa's WSI calls it, always for the next vblank. A display that
/// waits for a flip has no vblank before its own refresh at 48 Hz, so there an unpegged output
/// takes the flip at once. Bound with `--wrap=sceVideoOutSubmitFlip`.
///
/// # Safety
/// As `sceVideoOutSubmitFlip`.
#[no_mangle]
pub unsafe extern "C" fn __wrap_sceVideoOutSubmitFlip(handle: i32, index: i32, mode: u32, arg: i64) -> i32 {
    let variable = UNPEGGED.load(Relaxed) && REFUSED.load(Relaxed) == 0;
    if variable && mode == FLIP_VSYNC && since_scan_us(handle).is_some_and(vrr::idle) {
        // SAFETY: the caller's arguments but for the mode.
        let rc = unsafe { sceVideoOutSubmitFlip(handle, index, FLIP_HSYNC, arg) };
        if rc == 0 {
            // SAFETY: a clock read.
            AT_ONCE_US.store(unsafe { kernel::sceKernelGetProcessTime() }, Relaxed);
            AT_ONCE.fetch_add(1, Relaxed);
            return 0;
        }
        REFUSED.store(rc, Relaxed);
    }
    // SAFETY: the caller's arguments, passed through.
    unsafe { sceVideoOutSubmitFlip(handle, index, mode, arg) }
}

/// Mesa's GPU submission, bound with `--wrap=sceAgcDriverSubmitDcb`. The console starts one at
/// the next vblank unless a suspend point follows it, and an unpegged display may have none for
/// 20.8 ms. Mesa's suspend point comes from a thread of its own, which can be late, so an
/// unpegged output gets one here as well.
///
/// # Safety
/// As `sceAgcDriverSubmitDcb`.
#[no_mangle]
pub unsafe extern "C" fn __wrap_sceAgcDriverSubmitDcb(description: *const c_void) -> i32 {
    // SAFETY: the caller's argument, passed through.
    let rc = unsafe { sceAgcDriverSubmitDcb(description) };
    if rc == 0 && UNPEGGED.load(Relaxed) {
        // SAFETY: takes nothing; the submission it follows was accepted.
        unsafe { sceAgcSuspendPoint() };
    }
    rc
}

/// Microseconds since the output last began a scan-out: at its last vblank, or at a flip that
/// went out at once after it. `None` where the output's record can't be read.
fn since_scan_us(handle: i32) -> Option<u64> {
    let mut status = [0_u64; STATUS_WORDS];
    // SAFETY: `status` is the record's full size; the clock read takes nothing.
    let (read, now) = unsafe {
        (
            sceVideoOutGetVblankStatus(handle, &mut status),
            kernel::sceKernelGetProcessTime(),
        )
    };
    let began = status[STATUS_PROCESS_TIME].max(AT_ONCE_US.load(Relaxed));
    now.checked_sub(began).filter(|_| read == 0)
}

fn vrr_calls() -> &'static Result<Vrr, i32> {
    static CALLS: OnceLock<Result<Vrr, i32>> = OnceLock::new();
    CALLS.get_or_init(Vrr::find)
}

/// Lets flips set the refresh of the WSI's output, with the call's answer; `Err` says why the
/// output keeps its fixed rate.
pub fn unpeg() -> Result<i32, String> {
    let handle = WSI.load(Relaxed);
    if handle < 0 {
        return Err("the WSI opened no output".into());
    }
    let calls = vrr_calls()
        .as_ref()
        .map_err(|&code| format!("the system software has no call for it: {}", sce_error(code)))?;
    // A vblank record that names another clock would send every flip to the display's own
    // refresh. No output goes 50 ms without a vblank.
    match since_scan_us(handle) {
        Some(0..=50_000) => {}
        other => return Err(format!("the last vblank reads {other:?} us ago")),
    }
    let answer = vrr::release(|| calls.unpeg(handle), || calls.peg(handle))
        .map_err(|code| format!("unpeg -> {}", sce_error(code)))?;
    REFUSED.store(0, Relaxed);
    AT_ONCE.store(0, Relaxed);
    UNPEGGED.store(true, Relaxed);
    Ok(answer)
}

/// Holds the WSI's output at its fixed rate again, with the call's answer.
pub fn peg() -> i32 {
    UNPEGGED.store(false, Relaxed);
    match vrr_calls() {
        Ok(calls) => calls.peg(WSI.load(Relaxed)),
        Err(code) => *code,
    }
}

/// Flips that found the display waiting since the last [`unpeg`], or the answer to one that was
/// refused.
pub fn flips_at_once() -> Result<u32, i32> {
    match REFUSED.load(Relaxed) {
        0 => Ok(AT_ONCE.load(Relaxed)),
        code => Err(code),
    }
}

/// One solid fill: a name, its 10-bit PQ codes, and how long it shows.
pub struct Phase {
    pub name: &'static str,
    pub rgb: [u32; 3],
    pub seconds: u64,
}

/// Red 1000 nits (shows the channel order), grey 203 (SDR white), white 1000, PQ full scale.
pub const PHASES: [Phase; 4] = [
    Phase {
        name: "red 1000 nits",
        rgb: [769, 0, 0],
        seconds: 8,
    },
    Phase {
        name: "grey 203 nits",
        rgb: [592, 592, 592],
        seconds: 8,
    },
    Phase {
        name: "white 1000 nits",
        rgb: [769, 769, 769],
        seconds: 8,
    },
    Phase {
        name: "white pq 1023",
        rgb: [1023, 1023, 1023],
        seconds: 8,
    },
];

/// Fills the buffers with one pixel value and writes them through to memory for the scan-out.
fn fill(buffer: &mut [u32], pixel: u32) {
    buffer.fill(pixel);
    for at in (0..buffer.len()).step_by(16) {
        // SAFETY: `at` is inside `buffer`; clflush only writes the line back to memory.
        unsafe { core::arch::x86_64::_mm_clflush(buffer.as_ptr().add(at).cast()) };
    }
    // SAFETY: a fence has no memory operands.
    unsafe { core::arch::x86_64::_mm_mfence() };
}

/// Opens `VideoOut`, registers two 3840x2160 HDR10 buffers and flips each phase in turn, logging
/// every result. Returns the first failing call's code. The display shows the phases while it runs.
pub fn hdr_scanout_probe(log: &mut dyn FnMut(String)) -> Result<(), i32> {
    // SAFETY: a null parameter block is the default output; the handle is closed below.
    let handle = unsafe { sceVideoOutOpen(USER_SYSTEM, 0, 0, core::ptr::null()) };
    log(format!("open handle={handle:#010x}"));
    if handle < 0 {
        return Err(handle);
    }
    let result = flip_phases(handle, log);
    // SAFETY: `handle` came from sceVideoOutOpen and isn't used again.
    let closed = unsafe { sceVideoOutClose(handle) };
    log(format!("close -> {closed:#010x}"));
    result
}

/// Direct memory for two 3840x2160 buffers, as their pixels. Never unmapped: `VideoOut` may
/// hold the buffers.
fn two_buffers(log: &mut dyn FnMut(String)) -> Result<&'static mut [u32], i32> {
    let bytes = 2 * BUFFER_BYTES;
    let mut phys = -1_i64;
    // SAFETY: the out-pointer is a live i64; the range is the whole direct-memory space.
    let rc = unsafe {
        kernel::sceKernelAllocateDirectMemory(
            0,
            kernel::sceKernelGetDirectMemorySize(),
            bytes,
            ALIGN,
            DIRECT_TYPE_CPU,
            &mut phys,
        )
    };
    log(format!("alloc {bytes} bytes -> {rc:#010x}"));
    if rc != 0 {
        return Err(rc);
    }
    let mut address: *mut c_void = core::ptr::null_mut();
    // SAFETY: maps the block just allocated.
    let rc = unsafe { kernel::sceKernelMapDirectMemory(&mut address, bytes, PROT_CPU_GPU_RW, 0, phys, ALIGN) };
    log(format!("map -> {rc:#010x}"));
    if rc != 0 {
        return Err(rc);
    }
    // SAFETY: the mapping is `bytes` long, writable, 2 MiB aligned, and nothing else refers to it.
    Ok(unsafe { core::slice::from_raw_parts_mut(address.cast::<u32>(), bytes / 4) })
}

/// Registers the two buffers [`two_buffers`] mapped as indices 0 and 1, in `format`.
fn register(handle: i32, words: &mut [u32], format: u64) -> i32 {
    let base = words.as_mut_ptr().cast::<u8>();
    let null = core::ptr::null_mut();
    let mut buffers = [0, 1].map(|i| Buffer {
        // SAFETY: both pointers are inside the mapping, one buffer apart.
        data: unsafe { base.add(i * BUFFER_BYTES) }.cast(),
        metadata: null,
        reserved: [null; 2],
    });
    let mut attr = [0_u8; 80];
    // SAFETY: `attr` is the 80-byte attribute block the call fills; the mapping outlives the
    // registration.
    unsafe {
        sceVideoOutSetBufferAttribute2(
            attr.as_mut_ptr().cast(),
            format,
            TILING_64KB_R_X,
            WIDTH,
            HEIGHT,
            0,
            0,
            0,
        );
        sceVideoOutRegisterBuffers2(handle, 0, 0, buffers.as_mut_ptr(), 2, attr.as_mut_ptr().cast(), 0, null)
    }
}

fn flip_phases(handle: i32, log: &mut dyn FnMut(String)) -> Result<(), i32> {
    let words = two_buffers(log)?;
    // SAFETY: a plain setter on a live handle.
    log(format!("flip rate -> {:#010x}", unsafe {
        sceVideoOutSetFlipRate(handle, 0)
    }));
    let null_c = core::ptr::null();
    // SAFETY: the default output request takes no parameter blocks.
    let rc = unsafe { sceVideoOutConfigureOutput(handle, REQUEST_DEFAULT, null_c, null_c, null_c) };
    log(format!("configure output -> {rc:#010x}"));
    let rc = register(handle, words, FORMAT_HDR10);
    log(format!("register hdr10 {WIDTH}x{HEIGHT} -> {rc:#010x}"));
    if rc != 0 {
        // The SDR format tells a refused format from a refused buffer.
        let sdr = register(handle, words, FORMAT_SDR);
        log(format!("register sdr {WIDTH}x{HEIGHT} -> {sdr:#010x}"));
        return Err(rc);
    }
    let mut flip = 0_i64;
    for (n, phase) in PHASES.iter().enumerate() {
        let [r, g, b] = phase.rgb;
        fill(words, r | (g << 10) | (b << 20) | (3 << 30));
        log(format!("phase {n} {} for {} s", phase.name, phase.seconds));
        let (mut failed, end) = (
            0_u32,
            std::time::Instant::now() + std::time::Duration::from_secs(phase.seconds),
        );
        while std::time::Instant::now() < end {
            // SAFETY: buffer indices 0 and 1 are the two registered above.
            let rc = unsafe { sceVideoOutSubmitFlip(handle, (flip & 1) as i32, FLIP_VSYNC, flip) };
            if rc != 0 {
                failed += 1;
                if failed <= 3 {
                    log(format!("flip {flip} -> {rc:#010x}"));
                }
            }
            flip += 1;
            // SAFETY: a wait on a live handle.
            unsafe { sceVideoOutWaitVblank(handle) };
        }
        log(format!("phase {n} done flips={flip} failed={failed}"));
    }
    Ok(())
}

/// One line to the kernel log, where firmware's own lines about the output sit beside it.
fn klog(line: &str) {
    if let Ok(text) = std::ffi::CString::new(format!("punktfunk-ps5: output-mode: {line}\n")) {
        // SAFETY: a NUL-terminated string that outlives the call.
        unsafe { kernel::sceKernelDebugOutText(0, text.as_ptr()) };
    }
}

/// Flips the two buffers at `fps` for `seconds`. Returns the spacing between the flips the
/// output showed, by its own stamps: least, median and most.
fn paced(handle: i32, fps: u32, seconds: u32, flip: &mut i64) -> Option<[u64; 3]> {
    let period = Duration::from_nanos(1_000_000_000 / u64::from(fps));
    let started = Instant::now();
    let (mut shown, mut stamps) = (0, Vec::new());
    for n in 0..fps * seconds {
        if let Some(rest) = (period * n).checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
        *flip += 1;
        let mut status = [0_u64; STATUS_WORDS];
        // SAFETY: buffer indices 0 and 1 are registered; `status` is the record's full size.
        let read = unsafe {
            sceVideoOutSubmitFlip(handle, (*flip & 1) as i32, FLIP_VSYNC, *flip);
            sceVideoOutGetFlipStatus(handle, &mut status)
        };
        if read == 0 && status[STATUS_FLIP_ARG] != shown {
            shown = status[STATUS_FLIP_ARG];
            stamps.push(status[STATUS_PROCESS_TIME]);
        }
    }
    let mut gaps: Vec<u64> = stamps.windows(2).map(|pair| pair[1].wrapping_sub(pair[0])).collect();
    gaps.sort_unstable();
    Some([*gaps.first()?, gaps[gaps.len() / 2], *gaps.last()?])
}

/// Opens `VideoOut` under a grey SDR picture, asks it for each colorimetry in turn, then
/// unpegs the refresh and flips at rates a fixed 119.88 Hz can't show evenly. Each step goes
/// to the kernel log as it happens: firmware's `video mode(…)`, `v-request` and
/// `video: port:HDMI …` lines beside it say what the output did. Returns the first failing
/// call's code.
pub fn output_mode_probe(log: &mut dyn FnMut(String)) -> Result<(), i32> {
    let mut say = |line: String| {
        klog(&line);
        log(line);
    };
    // SAFETY: a null parameter block is the default output; the handle is closed below.
    let handle = unsafe { sceVideoOutOpen(USER_SYSTEM, 0, 0, core::ptr::null()) };
    say(format!("open handle={handle:#010x}"));
    if handle < 0 {
        return Err(handle);
    }
    let result = output_modes(handle, &mut say);
    let null = core::ptr::null();
    // SAFETY: the default request takes no parameter blocks; the handle isn't used after the close.
    let (restored, closed) = unsafe {
        (
            sceVideoOutConfigureOutput(handle, REQUEST_DEFAULT, null, null, null),
            sceVideoOutClose(handle),
        )
    };
    say(format!("restore -> {restored:#010x}; close -> {closed:#010x}"));
    result
}

fn output_modes(handle: i32, say: &mut dyn FnMut(String)) -> Result<(), i32> {
    let words = two_buffers(say)?;
    let null = core::ptr::null();
    // SAFETY: plain calls on a live handle; the 119.88 Hz request takes no parameter blocks.
    let (supported, configured) = unsafe {
        sceVideoOutSetFlipRate(handle, 0);
        (
            sceVideoOutIsOutputSupported(handle, REQUEST_120_HZ, null, null, null),
            sceVideoOutConfigureOutput(handle, REQUEST_120_HZ, null, null, null),
        )
    };
    say(format!(
        "119.88 Hz supported {supported}, configure -> {configured:#010x}"
    ));
    // A question only: no preset is taken here, so the output stays as it is.
    let offered: Vec<String> = PRESETS
        .filter_map(|preset| {
            // SAFETY: a query on a live handle with no parameter blocks.
            let rc = unsafe { sceVideoOutIsOutputSupported(handle, preset, null, null, null) };
            (rc > 0).then(|| format!("{preset}={rc}"))
        })
        .collect();
    say(format!("presets the output takes: {}", offered.join(" ")));
    let rc = register(handle, words, FORMAT_SDR);
    say(format!("register sdr {WIDTH}x{HEIGHT} -> {rc:#010x}"));
    if rc != 0 {
        return Err(rc);
    }
    fill(words, GREY);
    let mut flip = 0_i64;
    paced(handle, 60, 2, &mut flip);

    let module = kernel::module("libSceVideoOut.sprx");
    say(match module {
        Ok(handle) => format!("libSceVideoOut module {handle}"),
        Err(code) => format!("libSceVideoOut module -> {code:#010x}"),
    });
    let Ok(module) = module else { return Ok(()) };

    match (
        kernel::export(module, c"sceVideoOutModeSetAny_"),
        kernel::export(module, c"sceVideoOutConfigureOutputMode_"),
    ) {
        (Ok(any), Ok(configure)) => {
            // SAFETY: both are the module's exports under their own names, with the PS4
            // signatures the names carry.
            let (any, configure) = unsafe {
                (
                    core::mem::transmute::<*mut c_void, ModeSetAny>(any),
                    core::mem::transmute::<*mut c_void, ConfigureOutputMode>(configure),
                )
            };
            let size = size_of::<Mode>() as u32;
            // SAFETY: `mode` is written by the first call for `size` bytes and read by the second.
            let ask = |colorimetry: Option<u8>, refresh: Option<u64>| unsafe {
                let mut mode = core::mem::zeroed::<Mode>();
                any(&mut mode, size);
                if let Some(colorimetry) = colorimetry {
                    mode.colorimetry = colorimetry;
                }
                if let Some(refresh) = refresh {
                    mode.refresh_rate = refresh;
                }
                configure(handle, 0, &mode, null, size, 0)
            };
            for colorimetry in COLORIMETRIES {
                let rc = ask(Some(colorimetry), None);
                say(format!("colorimetry {colorimetry:#x} -> {rc:#010x}"));
                if rc == 0 {
                    paced(handle, 60, 2, &mut flip);
                }
            }
            say(format!("colorimetry any -> {:#010x}", ask(None, None)));
            // A display that shows 3840x2160 only at 60 Hz drops to 1920x1080 for 119.88:
            // the 59.94 request is what would keep its resolution.
            for (name, refresh) in [("59.94", REFRESH_59_94), ("119.88", REFRESH_119_88)] {
                let rc = ask(None, Some(refresh));
                say(format!("refresh {name} -> {rc:#010x}"));
                if rc == 0 {
                    paced(handle, 60, 2, &mut flip);
                }
            }
            say(format!("refresh any -> {:#010x}", ask(None, None)));
        }
        (any, configure) => say(format!(
            "mode request not exported: set-any {:#010x}, configure {:#010x}",
            any.err().unwrap_or(0),
            configure.err().unwrap_or(0)
        )),
    }

    match Vrr::find() {
        Ok(calls) => {
            // SAFETY: a plain call on a live handle.
            let configured = unsafe { sceVideoOutConfigureOutput(handle, REQUEST_120_HZ, null, null, null) };
            let unpegged = calls.unpeg(handle);
            say(format!("119.88 Hz -> {configured:#010x}, unpeg -> {unpegged:#010x}"));
            for fps in PACES {
                say(format!(
                    "unpegged {fps} fps: spacing {:?} us",
                    paced(handle, fps, 3, &mut flip)
                ));
            }
            say(format!("peg -> {:#010x}", calls.peg(handle)));
            say(format!(
                "pegged 90 fps: spacing {:?} us",
                paced(handle, 90, 3, &mut flip)
            ));
        }
        Err(code) => say(format!("vrr calls not exported: {code:#010x}")),
    }
    Ok(())
}
