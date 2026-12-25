//! Variable refresh during a stream: the output follows the flips from a stream's first picture
//! to its end, and holds its fixed rate everywhere else.
//!
//! The display's range ends at 48 Hz, 20.8 ms between flips. Where pictures come further apart,
//! the one on screen goes out again in between ([`repeat_after`]). A repeat occupies the display
//! for one scan-out, so it is placed where no picture is expected.

use std::time::Duration;

use pf_console_app::platform::Refresh;

/// The longest wait for a picture before the one on screen goes out again: 20.8 ms less the
/// time a frame takes to draw and flip.
const LONGEST: Duration = Duration::from_millis(19);
/// Pictures further apart than this get a repeat at an even split. It leaves a picture 1 ms to
/// be late before [`LONGEST`], and the split 9 ms for the repeat's scan-out of 8.3.
const SPLIT: Duration = Duration::from_millis(18);
/// A flip this long after the one before it finds a display that follows waiting: past the
/// scan-out of 8.3 ms, before the display's own refresh at 20.8.
const WAITING: std::ops::RangeInclusive<Duration> = Duration::from_millis(10)..=Duration::from_millis(18);
/// Such flips without one the display waited for: it holds its fixed rate. Half a second of a
/// 60 Hz stream; a display that follows waits for one of the first few.
const UNANSWERED: u32 = 30;
/// The slowest mode that is unpegged. At 59.94 Hz a scan-out takes twice as long as the rules
/// here count on, and the variable range is 48 to 60 Hz.
const SLOWEST: Refresh = Refresh(100_000);

/// How the output is switched. Plain functions: the console has one output.
#[derive(Clone, Copy)]
pub struct Switch {
    /// Lets flips set the refresh, with the call's answer; `Err` says why it stays fixed.
    pub unpeg: fn() -> Result<i32, String>,
    /// Holds the fixed rate again, with the call's answer.
    pub peg: fn() -> i32,
    /// Flips that found the display waiting since `unpeg`, or the answer to one that was refused.
    pub at_once: fn() -> Result<u32, i32>,
}

/// How long after a flip the picture on screen goes out again, when no newer one arrives.
/// `interval` is the time between the stream's pictures, zero while unknown, and `repeats` the
/// flips since the last new one.
pub fn repeat_after(interval: Duration, repeats: u32) -> Duration {
    let parts = u32::try_from(interval.as_nanos().div_ceil(SPLIT.as_nanos())).unwrap_or(u32::MAX);
    if repeats.saturating_add(1) < parts {
        (interval / parts).min(LONGEST)
    } else {
        // A picture is due next: it gets all the time there is.
        LONGEST
    }
}

/// One stream's refresh, told of each frame the presenter shows.
pub struct Variable {
    switch: Option<Switch>,
    /// The stream asked for a variable refresh already, whatever the answer.
    asked: bool,
    on: bool,
    pts_ns: u64,
    /// The last two intervals between new pictures, by the host's capture clock. The shorter one
    /// counts, so one late picture does not put a repeat where the next one arrives.
    intervals: [Duration; 2],
    repeats: u32,
    /// Since the refresh became variable. `due` counts the flips [`WAITING`] after the one before.
    due: u32,
    flips: u64,
    repeated: u64,
    longest: Duration,
}

impl Variable {
    /// `None` is an output that has no variable refresh.
    pub fn new(switch: Option<Switch>) -> Self {
        Self {
            switch,
            asked: false,
            on: false,
            pts_ns: 0,
            intervals: [Duration::ZERO; 2],
            repeats: 0,
            due: 0,
            flips: 0,
            repeated: 0,
            longest: Duration::ZERO,
        }
    }

    /// How long until the picture on screen is due again, `since` the last present. `None` while
    /// the refresh is fixed, which needs no repeats.
    pub fn repeat_in(&self, since: Duration) -> Option<Duration> {
        let interval = self.intervals[0].min(self.intervals[1]);
        self.on
            .then(|| repeat_after(interval, self.repeats).saturating_sub(since))
    }

    /// A stream's frame was presented, `gap` after the one before it: `picture` is the capture
    /// time of a new one, `None` for one shown again. The first new picture unpegs the output. An
    /// output that refuses a flip between vblanks is pegged for the rest of the stream: every
    /// picture would wait for the display's own refresh. So is one that answers the unpeg and
    /// holds its fixed rate, as with VRR off in the console's settings: it needs no repeats.
    pub fn presented(&mut self, picture: Option<u64>, gap: Duration, refresh: Refresh) {
        if self.on {
            self.flips += 1;
            self.repeated += u64::from(picture.is_none());
            self.longest = self.longest.max(gap);
            self.due += u32::from(WAITING.contains(&gap));
            match self.switch.map(|s| (s.at_once)()) {
                Some(Ok(0)) if self.due >= UNANSWERED => {
                    tracing::info!("variable refresh off: the display holds its fixed rate");
                    self.peg();
                }
                Some(Err(_)) => self.peg(),
                _ => {}
            }
        }
        let Some(pts_ns) = picture else {
            self.repeats = self.repeats.saturating_add(1);
            return;
        };
        let interval = Duration::from_nanos(pts_ns.saturating_sub(self.pts_ns));
        self.intervals = [self.intervals[1], interval];
        self.pts_ns = pts_ns;
        self.repeats = 0;
        if !std::mem::replace(&mut self.asked, true) {
            self.unpeg(refresh);
        }
    }

    /// The stream ended: the menu runs at the fixed rate, and the next stream asks again.
    pub fn end(&mut self) {
        self.peg();
        *self = Self::new(self.switch);
    }

    fn unpeg(&mut self, refresh: Refresh) {
        let Some(switch) = self.switch else { return };
        if refresh.0 < SLOWEST.0 {
            tracing::info!("variable refresh off: the output runs at {} mHz", refresh.0);
            return;
        }
        match (switch.unpeg)() {
            Ok(answer) => {
                self.on = true;
                tracing::info!("variable refresh asked for: unpeg -> {answer:#010x}");
            }
            Err(why) => tracing::info!("variable refresh off: {why}"),
        }
    }

    /// The log line says whether the display followed: one that holds its fixed rate never waits
    /// for a flip.
    fn peg(&mut self) {
        let Some(switch) = self.switch.filter(|_| self.on) else {
            return;
        };
        self.on = false;
        let at_once = match (switch.at_once)() {
            Ok(flips) => format!("the display waited for {flips}"),
            Err(code) => format!("one between vblanks was refused: {code:#010x}"),
        };
        let answer = (switch.peg)();
        tracing::info!(
            "variable refresh over: peg -> {answer:#010x}; {} flips, {at_once}, {} without a new picture, longest gap \
             {:.1} ms",
            self.flips,
            self.repeated,
            self.longest.as_secs_f64() * 1e3
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const MODE: Refresh = Refresh(119_880);
    const GAP: Duration = Duration::from_millis(8);

    thread_local! {
        /// Calls the output took: unpegs, pegs.
        static CALLS: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
        /// What the output answers about the flips it waited for.
        static AT_ONCE: Cell<Result<u32, i32>> = const { Cell::new(Ok(0)) };
    }

    fn switch() -> Switch {
        CALLS.set((0, 0));
        AT_ONCE.set(Ok(0));
        Switch {
            unpeg: || {
                CALLS.set((CALLS.get().0 + 1, CALLS.get().1));
                Ok(0)
            },
            peg: || {
                CALLS.set((CALLS.get().0, CALLS.get().1 + 1));
                0
            },
            at_once: || AT_ONCE.get(),
        }
    }

    fn ms(ms: f64) -> Duration {
        Duration::from_secs_f64(ms / 1e3)
    }

    /// The flips of one interval between pictures: every gap, the last one up to the picture.
    fn gaps(interval: Duration) -> Vec<Duration> {
        let (mut left, mut out) = (interval, Vec::new());
        for repeats in 0.. {
            let next = repeat_after(interval, repeats);
            if next >= left {
                break;
            }
            out.push(next);
            left -= next;
        }
        out.push(left);
        out
    }

    #[test]
    fn the_display_never_waits_longer_than_its_range_allows() {
        for tenths in 83..2000 {
            let interval = ms(f64::from(tenths) / 10.0);
            assert!(gaps(interval).iter().all(|&g| g <= LONGEST), "{interval:?}");
        }
        assert_eq!(repeat_after(Duration::ZERO, 0), LONGEST, "no cadence known yet");
        assert_eq!(repeat_after(Duration::from_secs(1 << 40), 0), LONGEST);
        assert_eq!(repeat_after(ms(50.0), u32::MAX), LONGEST, "the stream went quiet");
    }

    #[test]
    fn no_repeat_is_still_scanning_out_when_a_picture_is_due() {
        for tenths in 83..2000 {
            let interval = ms(f64::from(tenths) / 10.0);
            let last = *gaps(interval).last().unwrap();
            assert!(last >= ms(8.3), "{interval:?}: {last:?} after the last repeat");
        }
        assert_eq!(gaps(ms(16.7)).len(), 1, "60 pictures a second need no repeat");
        assert_eq!(gaps(ms(33.4)).len(), 2);
    }

    #[test]
    fn one_late_picture_keeps_the_cadence() {
        let mut v = Variable::new(Some(switch()));
        for pts_ms in [1000, 1016, 1032, 1080] {
            v.presented(Some(pts_ms * 1_000_000), GAP, MODE);
        }
        assert_eq!(v.repeat_in(Duration::ZERO), Some(LONGEST));
        v.presented(Some(1_128_000_000), GAP, MODE);
        assert_eq!(
            v.repeat_in(ms(10.0)),
            Some(ms(6.0)),
            "a third of 48 ms, 10 of them gone"
        );
        assert_eq!(v.repeat_in(ms(30.0)), Some(Duration::ZERO), "overdue");
    }

    #[test]
    fn the_output_is_unpegged_from_the_first_picture_to_the_end() {
        let mut v = Variable::new(Some(switch()));
        v.presented(None, GAP, MODE);
        assert_eq!((CALLS.get(), v.repeat_in(GAP)), ((0, 0), None));
        for pts in 1..4 {
            v.presented(Some(pts), GAP, MODE);
        }
        assert_eq!(CALLS.get(), (1, 0));
        assert!(v.repeat_in(GAP).is_some());
        v.end();
        v.end();
        assert_eq!((CALLS.get(), v.repeat_in(GAP)), ((1, 1), None));
        v.presented(Some(5), GAP, MODE);
        assert_eq!(CALLS.get(), (2, 1), "the next stream asks again");
    }

    #[test]
    fn a_refusal_leaves_the_fixed_rate_for_the_stream() {
        let mut v = Variable::new(Some(Switch {
            unpeg: || Err("refused".into()),
            ..switch()
        }));
        v.presented(Some(1), GAP, MODE);
        v.end();
        assert_eq!((CALLS.get(), v.repeat_in(GAP)), ((0, 0), None), "nothing to peg");

        let mut v = Variable::new(Some(switch()));
        v.presented(Some(1), GAP, MODE);
        AT_ONCE.set(Err(-1));
        for pts in 2..4 {
            v.presented(Some(pts), GAP, MODE);
        }
        assert_eq!((CALLS.get(), v.repeat_in(GAP)), ((1, 1), None));

        let mut v = Variable::new(Some(switch()));
        v.presented(Some(1), GAP, Refresh(59_940));
        assert_eq!(CALLS.get(), (0, 0));
    }

    #[test]
    fn a_display_that_never_waits_goes_back_to_the_fixed_rate() {
        let pegged = |waited: u32, gap: Duration| {
            let mut v = Variable::new(Some(switch()));
            AT_ONCE.set(Ok(waited));
            for pts in 1..=u64::from(UNANSWERED) + 1 {
                v.presented(Some(pts), gap, MODE);
            }
            v.repeat_in(gap).is_none()
        };
        assert!(pegged(0, ms(16.7)), "60 pictures a second");
        assert!(!pegged(1, ms(16.7)), "the display follows");
        assert!(!pegged(0, ms(8.3)), "no flip finds it waiting at 120");
        assert!(!pegged(0, ms(19.5)), "a repeat meets the display's own refresh");
    }
}
