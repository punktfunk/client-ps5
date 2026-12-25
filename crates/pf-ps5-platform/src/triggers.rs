//! The host's adaptive-trigger blocks into scePad's trigger effects.
//!
//! The host forwards what the game wrote to its virtual `DualSense`: the mode byte and ten
//! parameter bytes of the output report. scePad takes Sony's high-level modes only, so each raw
//! mode is decoded to the nearest one. Layouts are Nielk1's `TriggerEffectGenerator` gist. An
//! unknown mode turns the trigger off, so no earlier effect stays on it.

use pf_ps5_sys::pad::*;

/// Gallop carries no amplitude: the middle of scePad's 0..=8.
const GALLOP_AMPLITUDE: u8 = 4;

/// scePad's weapon takes a start of 2..=7 and an end past it, up to 8.
fn weapon(start: u8, end: u8, strength: u8) -> ScePadTriggerEffectCommand {
    let start = start.clamp(2, 7);
    let mut cmd = ScePadTriggerEffectCommand {
        mode: TRIGGER_MODE_WEAPON,
        ..ScePadTriggerEffectCommand::default()
    };
    cmd.data[..3].copy_from_slice(&[start, end.clamp(start + 1, 8), strength]);
    cmd
}

/// The command for one trigger, or `None` to leave it unchanged.
pub fn command(effect: &[u8]) -> Option<ScePadTriggerEffectCommand> {
    let b = |i: usize| effect.get(i).copied().unwrap_or(0);
    let pos = |raw: u8| (u32::from(raw) * 9 / 255) as u8;
    let level = |raw: u8| ((u32::from(raw) * 8 + 127) / 255) as u8;
    // The limited forms count strength 0..=10.
    let tenth = |raw: u8| (raw.min(10) * 8 + 5) / 10;
    // The zoned modes: a bit per position, then 3 bits per position.
    let zones = u16::from_le_bytes([b(1), b(2)]) & 0x3ff;
    let packed = u32::from_le_bytes([b(3), b(4), b(5), b(6)]);
    let first = zones.trailing_zeros() as u8;
    let last = 15u8.saturating_sub(zones.leading_zeros() as u8);
    let mut cmd = ScePadTriggerEffectCommand::default();
    match b(0) {
        // Calibration modes, which wedge the trigger: never forwarded.
        0xfc..=0xfe => return None,
        // Simple and limited feedback: position, force.
        mode @ (0x01 | 0x11) => {
            cmd.mode = TRIGGER_MODE_FEEDBACK;
            cmd.data[0] = pos(b(1));
            cmd.data[1] = if mode == 0x11 { tenth(b(2)) } else { level(b(2)) };
        }
        // Simple and limited weapon: start, end, force.
        mode @ (0x02 | 0x12) => {
            let force = if mode == 0x12 { tenth(b(3)) } else { level(b(3)) };
            cmd = weapon(pos(b(1)), pos(b(2)), force);
        }
        // Simple vibration: frequency, amplitude, position.
        0x06 => {
            cmd.mode = TRIGGER_MODE_VIBRATION;
            cmd.data[..3].copy_from_slice(&[pos(b(3)), level(b(2)), b(1)]);
        }
        // Feedback: strength-1 per active zone.
        0x21 => {
            cmd.mode = TRIGGER_MODE_MULTI_FEEDBACK;
            for i in 0..10 {
                if zones & (1 << i) != 0 {
                    cmd.data[i] = ((packed >> (3 * i)) & 7) as u8 + 1;
                }
            }
        }
        // Weapon: start and end zones, strength-1. Bow has the same fields plus a snap force:
        // it loses the snap-back, and a draw from zone 0 or 1 starts at 2.
        0x22 | 0x25 if zones != 0 => cmd = weapon(first, last, (b(3) & 7) + 1),
        // Galloping (start and end zones, two foot timings, frequency) as an even vibration:
        // it loses the two-beat rhythm.
        0x23 if zones != 0 => {
            cmd.mode = TRIGGER_MODE_MULTI_VIBRATION;
            cmd.data[0] = b(4);
            cmd.data[1 + usize::from(first)..=1 + usize::from(last)].fill(GALLOP_AMPLITUDE);
        }
        // Vibration: amplitude-1 per active zone, frequency at byte 9.
        0x26 => {
            cmd.mode = TRIGGER_MODE_MULTI_VIBRATION;
            cmd.data[0] = b(9);
            for i in 0..10 {
                if zones & (1 << i) != 0 {
                    cmd.data[1 + i] = ((packed >> (3 * i)) & 7) as u8 + 1;
                }
            }
        }
        // Machine (start and end zones, two amplitudes, frequency, period) as their mean:
        // it loses the alternation between the two.
        0x27 if zones != 0 => {
            let amplitude = ((b(3) & 7) + ((b(3) >> 3) & 7)).div_ceil(2);
            cmd.mode = TRIGGER_MODE_MULTI_VIBRATION;
            cmd.data[0] = b(4);
            cmd.data[1 + usize::from(first)..=1 + usize::from(last)].fill(amplitude);
        }
        // Off, a zoned mode with no zone, and every mode not listed here.
        _ => {}
    }
    Some(cmd)
}

/// The full parameter for trigger `which` (0 = L2, 1 = R2).
pub fn param(which: u8, effect: &[u8]) -> Option<ScePadTriggerEffectParam> {
    let cmd = command(effect)?;
    let mut p = ScePadTriggerEffectParam::default();
    let index = usize::from(which.min(1));
    p.trigger_mask = if index == 0 { TRIGGER_L2 } else { TRIGGER_R2 };
    p.command[index] = cmd;
    Some(p)
}

/// Both triggers off: what a session leaves behind.
pub fn reset() -> ScePadTriggerEffectParam {
    ScePadTriggerEffectParam {
        trigger_mask: TRIGGER_L2 | TRIGGER_R2,
        ..ScePadTriggerEffectParam::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feedback from position 3 at strength 5: zones 3..9 active, each holding 4.
    #[test]
    fn zoned_feedback_decodes_per_position() {
        let zones: u16 = 0b11_1111_1000;
        let forces: u32 = (3..10).fold(0, |acc, i| acc | (4 << (3 * i)));
        let mut raw = vec![0x21];
        raw.extend_from_slice(&zones.to_le_bytes());
        raw.extend_from_slice(&forces.to_le_bytes());
        let cmd = command(&raw).unwrap();
        assert_eq!(cmd.mode, TRIGGER_MODE_MULTI_FEEDBACK);
        assert_eq!(&cmd.data[..10], &[0, 0, 0, 5, 5, 5, 5, 5, 5, 5]);
    }

    #[test]
    fn weapon_takes_its_end_zones() {
        let zones: u16 = (1 << 2) | (1 << 6);
        let mut raw = vec![0x25];
        raw.extend_from_slice(&zones.to_le_bytes());
        raw.push(7);
        let cmd = command(&raw).unwrap();
        assert_eq!(
            (cmd.mode, cmd.data[0], cmd.data[1], cmd.data[2]),
            (TRIGGER_MODE_WEAPON, 2, 6, 8)
        );
    }

    /// `(mode, data[0..3])` of the command for a block.
    fn decoded(raw: &[u8]) -> (u32, [u8; 3]) {
        let cmd = command(raw).unwrap();
        (cmd.mode, [cmd.data[0], cmd.data[1], cmd.data[2]])
    }

    /// A zoned block as the gist builds it: mode, start and end bits, then `tail`.
    fn zoned(mode: u8, start: u8, end: u8, tail: &[u8]) -> Vec<u8> {
        let mut raw = vec![mode];
        raw.extend_from_slice(&((1u16 << start) | (1 << end)).to_le_bytes());
        raw.extend_from_slice(tail);
        raw.resize(11, 0);
        raw
    }

    #[test]
    fn simple_and_limited_feedback() {
        assert_eq!(decoded(&[0x01, 255, 255]), (TRIGGER_MODE_FEEDBACK, [9, 8, 0]));
        assert_eq!(decoded(&[0x11, 255, 10]), (TRIGGER_MODE_FEEDBACK, [9, 8, 0]));
        assert_eq!(decoded(&[0x11, 0, 1]), (TRIGGER_MODE_FEEDBACK, [0, 1, 0]));
    }

    #[test]
    fn simple_and_limited_weapon() {
        assert_eq!(decoded(&[0x02, 85, 170, 255]), (TRIGGER_MODE_WEAPON, [3, 6, 8]));
        assert_eq!(decoded(&[0x12, 0x10, 0x60, 5]), (TRIGGER_MODE_WEAPON, [2, 3, 4]));
    }

    #[test]
    fn simple_vibration() {
        assert_eq!(decoded(&[0x06, 30, 255, 85]), (TRIGGER_MODE_VIBRATION, [3, 8, 30]));
    }

    /// The weapon zones a game can write outside scePad's range land inside it.
    #[test]
    fn weapon_zones_stay_in_scepads_range() {
        assert_eq!(decoded(&zoned(0x25, 0, 9, &[2])), (TRIGGER_MODE_WEAPON, [2, 8, 3]));
        assert_eq!(decoded(&zoned(0x25, 5, 5, &[0])), (TRIGGER_MODE_WEAPON, [5, 6, 1]));
    }

    #[test]
    fn bow_is_a_weapon_without_snap_back() {
        // Strength 6 and snap force 8, each stored minus one.
        let raw = zoned(0x22, 1, 7, &[5 | (7 << 3), 0]);
        assert_eq!(decoded(&raw), (TRIGGER_MODE_WEAPON, [2, 7, 6]));
    }

    #[test]
    fn galloping_vibrates_its_zones() {
        // Feet at 2 and 5, 4 Hz.
        let cmd = command(&zoned(0x23, 2, 9, &[5 | (2 << 3), 4])).unwrap();
        assert_eq!(cmd.mode, TRIGGER_MODE_MULTI_VIBRATION);
        assert_eq!(&cmd.data[..11], &[4, 0, 0, 4, 4, 4, 4, 4, 4, 4, 4]);
    }

    #[test]
    fn machine_vibrates_at_its_mean_amplitude() {
        // Amplitudes 2 and 7, 30 Hz, period 5.
        let cmd = command(&zoned(0x27, 1, 3, &[2 | (7 << 3), 30, 5])).unwrap();
        assert_eq!(cmd.mode, TRIGGER_MODE_MULTI_VIBRATION);
        assert_eq!(&cmd.data[..11], &[30, 0, 5, 5, 5, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn zoned_vibration_keeps_its_frequency() {
        // Zones 4 and 5 at amplitude 3, 40 Hz at byte 9.
        let packed: u32 = (2 << 12) | (2 << 15);
        let mut tail = packed.to_le_bytes().to_vec();
        tail.extend_from_slice(&[0, 0, 40]);
        let cmd = command(&zoned(0x26, 4, 5, &tail)).unwrap();
        assert_eq!(cmd.mode, TRIGGER_MODE_MULTI_VIBRATION);
        assert_eq!(&cmd.data[..11], &[40, 0, 0, 0, 0, 3, 3, 0, 0, 0, 0]);
    }

    #[test]
    fn off_unknown_and_calibration_modes() {
        for raw in [&[0x05][..], &[0x00], &[0x42, 1, 2], &[0x23], &[]] {
            assert_eq!(command(raw).unwrap().mode, TRIGGER_MODE_OFF, "{raw:?}");
        }
        for mode in 0xfc..=0xfe {
            assert!(command(&[mode, 1, 2]).is_none(), "{mode:#x}");
        }
        assert_eq!(param(1, &[0x05]).unwrap().trigger_mask, TRIGGER_R2);
    }
}
