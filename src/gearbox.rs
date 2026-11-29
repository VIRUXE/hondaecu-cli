//! The two A/T lines on the switch-input latch (4700h bits 7 and 6, the
//! board's "gear drive 4" and "gear drive 3" inputs) during a shift signalled
//! by an A/T controller. docs/GEARBOX.md has the ROM code and the evidence.
//!
//! Outside a shift the lines are the selector's position switches
//! (`wiring::apply_switches`). A leg with the `shift` setting replaces them,
//! from the start of the leg, with the sequence a P28-type ROM with its A/T
//! controller option (ROM 304: option byte 7BA6h bit 7, flag 227h.0) acts
//! on (0x2BCA..0x2C91): both lines released (arm), the D3 line alone (the
//! ignition factor from table 66BEh by road speed), both lines together (the
//! factor recovers by the step from 66C6h), then back to the selector.
//!
//! Established: what the ROM does with each pair of levels. Inferred: that a
//! controller drives these lines in this order. Each step changes one line
//! (a Gray code), and the ROM accepts a pair only after four equal samples,
//! so the lines are levels, not pulses. The step lengths are assumptions:
//! no source gives them; they are long enough for the ROM's four-sample
//! filter and well inside its 2.5 s window (timer 2CAh).

use crate::bus::{Bus, P28_IN_AT_GEAR_DRIVE_3, P28_IN_AT_GEAR_DRIVE_4, P28_IN_AT_GEAR_POSITION};
use crate::car::{Gearbox, Setup};

/// Both lines released: the ROM arms (22Ch.4, factor 247h = FFh).
pub const ARM_SECONDS: f64 = 0.1;
/// The D3 line alone: the ROM looks up 66BEh and 66C6h every pass.
pub const REDUCE_SECONDS: f64 = 0.5;
/// Both lines: the ROM adds the step to the factor until it overflows.
pub const RECOVER_SECONDS: f64 = 0.3;

/// The levels of the two lines, raw 1 = grounded, as the selector's switches
/// ground them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lines {
    pub drive_4: bool,
    pub drive_3: bool,
}

/// The lines `elapsed` seconds into a shift that starts at 0, or `None`
/// once it is over and the selector has them again.
pub fn shift_lines(elapsed: f64) -> Option<Lines> {
    let line = |drive_4, drive_3| Some(Lines { drive_4, drive_3 });
    if elapsed < 0.0 {
        None
    } else if elapsed < ARM_SECONDS {
        line(false, false)
    } else if elapsed < ARM_SECONDS + REDUCE_SECONDS {
        line(false, true)
    } else if elapsed < ARM_SECONDS + REDUCE_SECONDS + RECOVER_SECONDS {
        line(true, true)
    } else {
        None
    }
}

/// Put `lines` on the latch in place of the selector's switches: an
/// automatic only (a manual car has no such lines), and the park/neutral
/// line released, the selector being in a drive position. Call after
/// `wiring::apply_switches`; `None` leaves the selector's levels.
pub fn apply_shift_lines(bus: &mut Bus, setup: &Setup, lines: Option<Lines>) {
    let Some(lines) = lines else { return };
    if setup.gearbox != Gearbox::Automatic {
        return;
    }
    let port = &mut bus.p28_input_port;
    *port &= !(P28_IN_AT_GEAR_POSITION | P28_IN_AT_GEAR_DRIVE_3 | P28_IN_AT_GEAR_DRIVE_4);
    if lines.drive_4 {
        *port |= P28_IN_AT_GEAR_DRIVE_4;
    }
    if lines.drive_3 {
        *port |= P28_IN_AT_GEAR_DRIVE_3;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wiring::{apply_switches, Switches};

    const AT_BITS: u8 = P28_IN_AT_GEAR_POSITION | P28_IN_AT_GEAR_DRIVE_3 | P28_IN_AT_GEAR_DRIVE_4;

    #[test]
    fn a_shift_steps_through_arm_reduce_and_recover_one_line_at_a_time() {
        let at = |t: f64| shift_lines(t).map(|l| (l.drive_4, l.drive_3));
        assert_eq!(at(0.0), Some((false, false)));
        assert_eq!(at(ARM_SECONDS - 0.01), Some((false, false)));
        assert_eq!(at(ARM_SECONDS), Some((false, true)));
        assert_eq!(at(ARM_SECONDS + REDUCE_SECONDS), Some((true, true)));
        assert_eq!(at(ARM_SECONDS + REDUCE_SECONDS + RECOVER_SECONDS), None);
        assert_eq!(at(-0.01), None);
    }

    #[test]
    fn the_whole_shift_fits_the_roms_window() {
        // Timer 2CAh, loaded with FFh when the ROM is not in a shift, ran out
        // 2.6 s after arming in the emulator; past it the factor is dropped.
        const { assert!(ARM_SECONDS + REDUCE_SECONDS + RECOVER_SECONDS < 2.5) };
    }

    #[test]
    fn the_lines_replace_the_selector_on_an_automatic() {
        let s = Setup::preset("stock-p28-automatic").unwrap();
        let mut bus = Bus::new();
        apply_switches(&mut bus, &s, &Switches::default());
        assert_eq!(bus.p28_input_port & AT_BITS, P28_IN_AT_GEAR_POSITION);
        apply_shift_lines(&mut bus, &s, shift_lines(ARM_SECONDS));
        assert_eq!(bus.p28_input_port & AT_BITS, P28_IN_AT_GEAR_DRIVE_3);
        apply_shift_lines(&mut bus, &s, shift_lines(ARM_SECONDS + REDUCE_SECONDS));
        assert_eq!(bus.p28_input_port & AT_BITS, P28_IN_AT_GEAR_DRIVE_3 | P28_IN_AT_GEAR_DRIVE_4);
        apply_shift_lines(&mut bus, &s, shift_lines(0.0));
        assert_eq!(bus.p28_input_port & AT_BITS, 0);
        let rest = bus.p28_input_port;
        apply_shift_lines(&mut bus, &s, None);
        assert_eq!(bus.p28_input_port, rest);
    }

    #[test]
    fn a_manual_car_has_no_shift_lines() {
        let s = Setup::preset("stock-p28-manual").unwrap();
        let mut bus = Bus::new();
        let before = bus.p28_input_port;
        apply_shift_lines(&mut bus, &s, shift_lines(ARM_SECONDS));
        assert_eq!(bus.p28_input_port, before);
    }
}
