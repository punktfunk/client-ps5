//! The rules of a variable refresh that need no console: what the answers of its two calls mean,
//! and when a flip may start a scan-out at once. `videoout` makes the calls and the flips.

/// Both calls' answer when the output already is in the state asked for.
pub const ALREADY: i32 = 0x8029_001c_u32 as i32;

/// Lets flips set the refresh: `Ok` with the answer that released the output, `Err` with the one
/// that refused, after which the output is pegged again. Some system software answers a first
/// unpeg with [`ALREADY`] while the output is still pegged: a peg clears that, and a second unpeg
/// counts. Where the peg answers [`ALREADY`] too, the system released the output itself.
pub fn release(unpeg: impl Fn() -> i32, peg: impl Fn() -> i32) -> Result<i32, i32> {
    let mut answer = unpeg();
    if answer == ALREADY {
        match peg() {
            0 => answer = unpeg(),
            ALREADY => return Ok(ALREADY),
            _ => {}
        }
    }
    if answer == 0 {
        return Ok(0);
    }
    peg();
    Err(answer)
}

/// Whether the loader bound the title's imports of both calls. System software before 5.02 has
/// neither and starts the title all the same: both addresses are then 0, or both are the one
/// function that ends a process calling an import nobody provides.
pub fn bound(unpeg: usize, peg: usize) -> bool {
    unpeg != 0 && peg != 0 && unpeg != peg
}

/// Whether the display waits for a flip, `us` microseconds after its last scan-out began. One
/// scan-out at 119.88 Hz takes 8.34 ms, and a flip inside it tears; the display starts one of
/// its own at its 48 Hz floor, 20.8 ms. An output held at 119.88 Hz has a vblank every 8.34 ms,
/// so it never counts as waiting.
pub fn idle(us: u64) -> bool {
    (8_400..=19_500).contains(&us)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Runs [`release`] against scripted answers and returns the calls it made.
    fn run(answers: &[(&'static str, i32)]) -> (Result<i32, i32>, usize) {
        let left = RefCell::new(answers.iter());
        let answer = |call: &str| {
            let (expected, code) = left.borrow_mut().next().expect("one call too many");
            assert_eq!(call, *expected);
            *code
        };
        let result = release(|| answer("unpeg"), || answer("peg"));
        let unused = left.borrow().len();
        (result, unused)
    }

    #[test]
    fn a_release_that_answers_already_is_asked_for_once_more() {
        assert_eq!(run(&[("unpeg", 0)]), (Ok(0), 0));
        assert_eq!(run(&[("unpeg", ALREADY), ("peg", 0), ("unpeg", 0)]), (Ok(0), 0));
        assert_eq!(run(&[("unpeg", ALREADY), ("peg", ALREADY)]), (Ok(ALREADY), 0));
    }

    #[test]
    fn a_refused_release_leaves_the_output_pegged() {
        assert_eq!(run(&[("unpeg", -5), ("peg", 0)]), (Err(-5), 0));
        let twice = [("unpeg", ALREADY), ("peg", 0), ("unpeg", ALREADY), ("peg", 0)];
        assert_eq!(run(&twice), (Err(ALREADY), 0));
        assert_eq!(run(&[("unpeg", ALREADY), ("peg", -7), ("peg", -7)]), (Err(ALREADY), 0));
    }

    #[test]
    fn a_call_the_loader_did_not_find_is_not_bound() {
        assert!(bound(0x8_1000_65a0, 0x8_1000_6720));
        assert!(!bound(0, 0));
        assert!(!bound(0x8_1000_65a0, 0) && !bound(0, 0x8_1000_65a0));
        assert!(!bound(0x8_0003_2780, 0x8_0003_2780), "libkernel's trap");
    }

    #[test]
    fn a_flip_starts_a_scan_out_only_between_two() {
        assert!(!idle(0));
        assert!(!idle(8_342), "a fixed 119.88 Hz output is never idle");
        assert!(idle(8_403), "119 pictures a second");
        assert!(idle(16_667), "the next picture of a 60 Hz stream");
        assert!(!idle(20_833), "the display's own refresh");
    }
}
