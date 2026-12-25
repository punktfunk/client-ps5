//! `vd2-bench`: what Videodec2 takes for a 4K HEVC picture, by slices per picture, by the CPUs of
//! its workers and by the pictures it works on at once.
//!
//! One line per configuration, on recorded clips fed as fast as the decoder takes them and with
//! the pictures thrown away, so neither a network nor the GPU copy is in the numbers. The time of
//! a picture is the time since the one before it, which counts overlapped work once. A
//! configuration the console refuses prints its code, and the run goes on. Nothing here may
//! panic: the console builds with `panic = "abort"`.
#![cfg_attr(not(target_vendor = "sie"), allow(dead_code))]

use std::collections::VecDeque;
use std::ops::Range;
use std::time::{Duration, Instant};

use anyhow::Result;
use pf_ps5_platform::decode_cost::{nal_headers, Fit};

use crate::Outcome;

/// The slice counts of the clips, `slices-N.h265`.
const SLICES: [usize; 3] = [8, 16, 32];
/// Three, four and five physical cores for the decoder's workers.
const WORKERS: [u64; 3] = [0x3f, 0xff, 0x3ff];
const DEPTHS: [u32; 2] = [1, 3];
/// How long one configuration runs. Eighteen of them stay under two minutes.
const CELL: Duration = Duration::from_secs(5);
/// A configuration stops after this many errors: the answer is in by then.
const MAX_ERRORS: u32 = 5;

/// The byte range of each access unit in an HEVC stream. One starts at a parameter set, a
/// delimiter or a prefix SEI after a picture, or at a picture's first slice.
fn access_units(clip: &[u8]) -> Vec<Range<usize>> {
    let mut starts: Vec<usize> = Vec::new();
    let mut in_picture = false;
    for at in nal_headers(clip) {
        let kind = (clip[at] >> 1) & 0x3f;
        let slice = kind < 32;
        let first_slice = slice && clip.get(at + 2).is_some_and(|b| b & 0x80 != 0);
        if starts.is_empty() || (in_picture && (matches!(kind, 32..=35 | 39) || first_slice)) {
            // The start code is three bytes, or four with a zero before them.
            let zero = at >= 4 && clip[at - 4] == 0;
            starts.push(at - if zero { 4 } else { 3 });
            in_picture = false;
        }
        in_picture |= slice;
    }
    let ends = starts.iter().skip(1).copied().chain([clip.len()]);
    starts.iter().zip(ends).map(|(&start, end)| start..end).collect()
}

/// One call on the decoder.
enum Step<'a> {
    Decode(&'a [u8]),
    Flush,
}

/// What one configuration did.
#[derive(Default)]
struct Cell {
    fit: Fit,
    worst_us: u32,
    errors: u32,
    first_error: Option<String>,
}

impl Cell {
    fn line(&self) -> String {
        let mut line = format!(
            "frames={} fit=[{}] mean={:.2}ms worst={:.2}ms errors={}",
            self.fit.pictures(),
            self.fit,
            self.fit.mean_ms(),
            f64::from(self.worst_us) / 1000.0,
            self.errors
        );
        if let Some(e) = &self.first_error {
            line.push_str(&format!(" first=[{e}]"));
        }
        line
    }
}

/// Feeds the clip in a loop for `budget`. `step` answers whether a picture came out; pictures
/// come out in the order they went in. The keyframe is left out of the numbers, since a stream
/// is P pictures, and an error starts the clip over at it.
fn run_cell(
    clip: &[u8],
    units: &[Range<usize>],
    depth: usize,
    budget: Duration,
    mut step: impl FnMut(Step<'_>) -> Result<bool>,
) -> Cell {
    let mut cell = Cell::default();
    // The size of each picture inside the decoder, `None` for the keyframe.
    let mut held: VecDeque<Option<usize>> = VecDeque::new();
    // At depth one a picture is out when its call returns.
    let room = if depth == 1 { 0 } else { depth };
    let started = Instant::now();
    let mut last = started;
    let mut next = 0;
    while cell.errors < MAX_ERRORS {
        let feeding = started.elapsed() < budget;
        if !feeding && held.is_empty() {
            break;
        }
        // Videodec2 refuses a decode between two flushes, so a drain runs until it is empty.
        let mut draining = !feeding;
        let mut result = if feeding {
            let unit = &clip[units[next].clone()];
            held.push_back((next != 0).then_some(unit.len()));
            next = (next + 1) % units.len();
            step(Step::Decode(unit))
        } else {
            step(Step::Flush)
        };
        loop {
            match result {
                Ok(true) => {
                    let us = u32::try_from(last.elapsed().as_micros()).unwrap_or(u32::MAX);
                    last = Instant::now();
                    if let Some(bytes) = held.pop_front().flatten() {
                        cell.fit.add(bytes, us);
                        cell.worst_us = cell.worst_us.max(us);
                    }
                }
                Ok(false) => {}
                Err(e) => {
                    cell.errors += 1;
                    cell.first_error.get_or_insert_with(|| format!("{e:#}"));
                    held.clear();
                    next = 0;
                    last = Instant::now();
                }
            }
            draining |= held.len() > room;
            if !draining || held.is_empty() {
                break;
            }
            result = step(Step::Flush);
        }
    }
    cell
}

/// Runs every configuration, each with a line of its own through `row`.
#[cfg(target_vendor = "sie")]
pub fn run(row: &mut dyn FnMut(&str)) -> Result<Outcome> {
    use anyhow::{bail, Context as _};

    pf_ps5_platform::videodec2_loaded()?;
    let dir = std::path::Path::new(pf_ps5_app::INSTALL_DIR).join("vd2-bench");
    let mut ran = 0;
    for slices in SLICES {
        let path = dir.join(format!("slices-{slices}.h265"));
        let clip = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let units = access_units(&clip);
        if units.is_empty() {
            bail!("{} holds no access unit", path.display());
        }
        for workers in WORKERS {
            for depth in DEPTHS {
                let cell = measure(&clip, &units, workers, depth);
                ran += u32::from(cell.is_ok());
                let result = cell.map_or_else(|e| format!("refused=[{e:#}]"), |cell| cell.line());
                row(&format!(
                    "vd2-bench: slices={slices} workers={workers:#x} depth={depth} {result}"
                ));
            }
        }
    }
    if ran == 0 {
        bail!("Videodec2 refused every configuration");
    }
    Ok(Outcome::Ok(format!(
        "ran={ran}/{}",
        SLICES.len() * WORKERS.len() * DEPTHS.len()
    )))
}

#[cfg(not(target_vendor = "sie"))]
pub fn run(_: &mut dyn FnMut(&str)) -> Result<Outcome> {
    Ok(Outcome::Skip("only the console has Videodec2".into()))
}

/// Runs one configuration on a thread of its own, off the CPUs of the decoder's workers.
#[cfg(target_vendor = "sie")]
fn measure(clip: &[u8], units: &[Range<usize>], workers: u64, depth: u32) -> Result<Cell> {
    use pf_ps5_platform::{Session, Setup};
    use pf_ps5_sys::kernel::{set_thread_affinity, thread_affinity};

    /// More than the pictures and the flushes of a drain at depth three can hold.
    const FRAME_SLOTS: usize = 8;

    let bench = move || -> Result<Cell> {
        let place = thread_affinity().and_then(|mask| set_thread_affinity(mask & !workers));
        if let Err(errno) = place {
            anyhow::bail!("move the bench thread off {workers:#x}: errno {errno}");
        }
        let mut setup = Setup::new(punktfunk_core::quic::Codec::H265, false, 3840, 2160, 120)?;
        (setup.workers, setup.depth) = (workers, depth);
        let mut session = Session::open(&setup, FRAME_SLOTS)?;
        let mut slot = 0;
        Ok(run_cell(clip, units, depth as usize, CELL, |step| {
            slot = (slot + 1) % FRAME_SLOTS;
            match step {
                Step::Decode(unit) => Ok(session.decode(unit, slot)?.is_some()),
                Step::Flush => session.flush(slot).map(|()| true),
            }
        }))
    };
    std::thread::scope(|s| {
        let thread = std::thread::Builder::new()
            .name("vd2-bench".into())
            .spawn_scoped(s, bench)?;
        thread
            .join()
            .map_err(|_| anyhow::anyhow!("the bench thread ended early"))?
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pf_ps5_platform::decode_cost::slices;

    /// Checks the clips `scripts/vd2-bench-clips.sh` generated. Git holds none, so one that is
    /// not there is skipped.
    #[test]
    fn each_clip_carries_its_slice_count() {
        for n in SLICES {
            let path = format!("{}/../../assets/vd2-bench/slices-{n}.h265", env!("CARGO_MANIFEST_DIR"));
            let Ok(clip) = std::fs::read(&path) else {
                println!("skipped: no {path}, scripts/vd2-bench-clips.sh generates it");
                continue;
            };
            let units = access_units(&clip);
            assert_eq!((units.len(), units[0].start), (28, 0), "{path}");
            assert!(units.windows(2).all(|w| w[0].end == w[1].start));
            assert_eq!(units[27].end, clip.len());
            for unit in &units {
                assert_eq!(slices(&clip[unit.clone()], true), n, "{path} {unit:?}");
            }
            let sizes = units[1..].iter().map(|u| u.len() / 1024);
            assert!(sizes.clone().min().unwrap() < 60 && sizes.max().unwrap() > 550);
        }
    }

    #[test]
    fn a_unit_starts_at_its_parameter_sets_or_first_slice() {
        let clip = [
            0, 0, 0, 1, 0x40, 1, 7, 0, 0, 1, 0x26, 1, 0x80, 0, 0, 1, 0x26, 1, 0, 0, 0, 1, 0x02, 1, 0x80, 0, 0, 0, 1,
            0x40, 1,
        ];
        // The VPS opens the first unit, with both slices of its picture; the last zero before the
        // P slice's start code is that start code's fourth byte.
        assert_eq!(access_units(&clip), [0..18, 18..25, 25..31]);
        assert!(access_units(&[1, 2, 3]).is_empty());
    }

    /// A decoder that returns each picture `depth` calls late, and holds none past `depth`.
    fn fake(depth: usize, fail_at: Option<u32>) -> impl FnMut(Step<'_>) -> Result<bool> {
        let (mut held, mut calls, mut draining) = (0, 0, false);
        move |step| {
            calls += 1;
            if fail_at == Some(calls) {
                (held, draining) = (0, false);
                anyhow::bail!("refused");
            }
            match step {
                Step::Decode(_) => {
                    assert!(!draining, "a decode between two flushes");
                    held += 1;
                    let out = held > depth || depth == 1;
                    held -= usize::from(out);
                    Ok(out)
                }
                Step::Flush => {
                    assert!(held > 0);
                    held -= 1;
                    draining = held > 0;
                    Ok(true)
                }
            }
        }
    }

    #[test]
    fn every_picture_but_the_keyframe_counts_once() {
        let clip = [0u8; 100];
        let units = [0..10, 10..40, 40..100];
        for depth in [1, 3] {
            let mut inner = fake(depth, None);
            let mut fed = 0u64;
            let cell = run_cell(&clip, &units, depth, Duration::from_millis(50), |step| {
                fed += u64::from(matches!(&step, Step::Decode(u) if u.len() != 10));
                std::thread::sleep(Duration::from_micros(100));
                inner(step)
            });
            assert!(fed > 3);
            assert_eq!((cell.fit.pictures(), cell.errors), (fed, 0), "depth {depth}");
        }
    }

    #[test]
    fn an_error_starts_the_clip_over() {
        let clip = [0u8; 100];
        let units = [0..10, 10..40, 40..100];
        let mut inner = fake(3, Some(3));
        let mut sizes = Vec::new();
        let cell = run_cell(&clip, &units, 3, Duration::from_millis(50), |step| {
            if let Step::Decode(unit) = &step {
                sizes.push(unit.len());
            }
            std::thread::sleep(Duration::from_micros(100));
            inner(step)
        });
        assert_eq!(sizes[..4], [10, 30, 60, 10]);
        assert_eq!(cell.errors, 1);
        assert!(cell.line().ends_with("errors=1 first=[refused]"), "{}", cell.line());
    }
}
