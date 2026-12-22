//! What Videodec2 takes to decode a picture, and the two numbers the client picks for it: the
//! slices it asks the host to cut a picture into, and the CPUs the decoder's workers run on.
//!
//! A picture costs a fixed time plus a time per KB of its access unit. The workers read slices
//! in parallel, so both numbers act on the second part.

/// Slices per picture the client asks for. A host takes 1 to 32, and one whose encoder cuts
/// fewer than asked holds every frame for the slices that never come. Eight is cut at every
/// picture size; more needs a host that says how many it cuts.
pub const SLICES: u8 = 8;

/// The CPUs Videodec2's workers run on: four physical cores, SMT siblings being adjacent. The
/// title's threads stay off the first three and share the fourth, so `0x1f00` is theirs alone.
pub const WORKERS: u64 = 0xff;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_values_out_of_range_are_refused() {
        assert_eq!(parse_slices("32"), Some(32));
        assert_eq!(["0", "33", "x"].map(parse_slices), [None; 3]);
        assert_eq!(parse_workers("0x3ff"), Some(0x3ff));
        assert_eq!(["0x0", "0x2000", "3ff", "0x"].map(parse_workers), [None; 4]);
    }
}
