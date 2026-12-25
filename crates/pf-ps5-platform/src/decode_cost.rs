//! What Videodec2 takes to decode a picture, and the two numbers the client picks for it: the
//! slices it asks the host to cut a picture into, and the CPUs the decoder's workers run on.
//!
//! A picture costs a fixed time plus a time per KB of its access unit. The workers read slices
//! in parallel, so both numbers act on the second part. [`Fit`] measures the two parts from the
//! pictures of a stream, or from the clips of the probe's `vd2-bench`.

use std::fmt;

/// Slices per picture the client asks for. A host takes 1 to 32, and one whose encoder cuts
/// fewer than asked holds every frame for the slices that never come. Eight is cut at every
/// picture size; more needs a host that says how many it cuts.
pub const SLICES: u8 = 8;

/// The CPUs Videodec2's workers run on: three physical cores, SMT siblings being adjacent. The
/// title's threads run on the other CPUs, `0x1fc0`: a CPU both use makes every picture slower.
pub const WORKERS: u64 = 0x3f;

/// The CPUs a title may run on.
const TITLE_CPUS: u64 = 0x1fff;

/// A slice count from the launch parameters; `None` for one a host refuses.
pub fn parse_slices(text: &str) -> Option<u8> {
    text.trim().parse().ok().filter(|n| (1..=32).contains(n))
}

/// A worker mask from the launch parameters, in hex (`0x3ff`); `None` for one without a CPU or
/// with a CPU a title may not run on.
pub fn parse_workers(text: &str) -> Option<u64> {
    let mask = u64::from_str_radix(text.trim().strip_prefix("0x")?, 16).ok()?;
    (mask != 0 && mask & !TITLE_CPUS == 0).then_some(mask)
}

/// Least squares of decode time over access-unit size, one picture at a time.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fit {
    n: f64,
    kb: f64,
    us: f64,
    kb_kb: f64,
    kb_us: f64,
}

impl Fit {
    pub fn add(&mut self, bytes: usize, us: u32) {
        let (kb, us) = (bytes as f64 / 1024.0, f64::from(us));
        self.n += 1.0;
        self.kb += kb;
        self.us += us;
        self.kb_kb += kb * kb;
        self.kb_us += kb * us;
    }

    /// Pictures added so far.
    pub fn pictures(&self) -> u64 {
        self.n as u64
    }

    /// The mean time, in ms.
    pub fn mean_ms(&self) -> f64 {
        self.us / self.n.max(1.0) / 1000.0
    }

    /// The fixed part in ms and the size's part in µs per KB. `None` while the sizes lie within
    /// about 1 KB of each other: a line through one point has no slope.
    pub fn parts(&self) -> Option<(f64, f64)> {
        let spread = self.n * self.kb_kb - self.kb.powi(2);
        if self.n < 2.0 || spread < self.n * self.n {
            return None;
        }
        let per_kb = (self.n * self.kb_us - self.kb * self.us) / spread;
        Some(((self.us - per_kb * self.kb) / self.n / 1000.0, per_kb))
    }
}

impl fmt::Display for Fit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.parts() {
            Some((fixed, per_kb)) => write!(f, "{fixed:.2} ms + {per_kb:.1} us/KB"),
            None => f.write_str("no fit, sizes too alike"),
        }
    }
}

/// The offset of each NAL unit's header byte in an Annex B stream.
pub fn nal_headers(data: &[u8]) -> impl Iterator<Item = usize> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || loop {
        match data.get(at..at + 3)? {
            [0, 0, 1] => {
                at += 3;
                return (at < data.len()).then_some(at);
            }
            [_, _, 0] => at += 1,
            _ => at += 3,
        }
    })
}

/// How many slices an access unit carries.
pub fn slices(au: &[u8], hevc: bool) -> usize {
    nal_headers(au)
        .filter(|&at| match hevc {
            true => (au[at] >> 1) & 0x3f < 32,
            false => matches!(au[at] & 0x1f, 1 | 5),
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fit_finds_both_parts() {
        let mut fit = Fit::default();
        for (i, kb) in (50..600).step_by(7).enumerate() {
            // 4 ms + 30 us/KB, with noise that cancels out.
            let noise = if i % 2 == 0 { 100 } else { -100 };
            fit.add(kb * 1024, (4000 + 30 * kb as i32 + noise) as u32);
        }
        let (fixed, per_kb) = fit.parts().unwrap();
        assert!((fixed - 4.0).abs() < 0.05, "{fixed}");
        assert!((per_kb - 30.0).abs() < 0.2, "{per_kb}");
        assert_eq!(fit.pictures(), 79);
    }

    #[test]
    fn equal_sizes_have_no_fit() {
        let mut fit = Fit::default();
        assert!(fit.parts().is_none());
        for _ in 0..100_000 {
            fit.add(123_456, 7000);
        }
        assert!(fit.parts().is_none());
        assert!((fit.mean_ms() - 7.0).abs() < 1e-6);
    }

    #[test]
    fn nal_units_are_found_after_either_start_code() {
        let stream = [0, 0, 0, 1, 0x40, 9, 0, 0, 1, 0x02, 1, 0, 0, 1, 0x02, 0, 0, 1];
        assert_eq!(nal_headers(&stream).collect::<Vec<_>>(), [4, 9, 14]);
        assert_eq!(slices(&stream, true), 2);
        assert_eq!(slices(&[0, 0, 1, 0x67, 0, 0, 1, 0x65, 8, 0, 0, 1, 0x41], false), 2);
    }

    #[test]
    fn launch_values_out_of_range_are_refused() {
        assert_eq!(parse_slices("32"), Some(32));
        assert_eq!(["0", "33", "x"].map(parse_slices), [None; 3]);
        assert_eq!(parse_workers("0x3ff"), Some(0x3ff));
        assert_eq!(["0x0", "0x2000", "3ff", "0x"].map(parse_workers), [None; 4]);
    }
}
