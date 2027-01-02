// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Whether a hidden editor is ready to replace the current client.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Restart,
    Observe,
    Admit,
}

#[derive(Clone, Copy)]
pub struct Editor {
    pub empty: bool,
    pub clear: bool,
    pub complete: bool,
    pub current: bool,
    pub running: bool,
    pub welcome: bool,
}

impl Editor {
    /// The clock starts over after any question, outstanding read, refusal,
    /// progress report or interruption. A policy failure cannot admit.
    pub fn after(self, elapsed_ms: u64) -> Step {
        #[cfg(feature = "blood")]
        {
            let flags = u8::from(self.empty)
                | u8::from(self.clear) << 1
                | u8::from(self.complete) << 2
                | u8::from(self.current) << 3
                | u8::from(self.running) << 4
                | u8::from(self.welcome) << 5;
            match crate::blood::replacement(flags, elapsed_ms) {
                Some(2) => Step::Observe,
                Some(3) => Step::Admit,
                _ => Step::Restart,
            }
        }
        #[cfg(not(feature = "blood"))]
        self.reference(elapsed_ms)
    }

    #[cfg(any(test, not(feature = "blood")))]
    fn reference(self, elapsed_ms: u64) -> Step {
        if !self.empty || !self.clear || !self.complete || !self.current || !self.running {
            return Step::Restart;
        }
        let hold = if self.welcome { 200 } else { 20 };
        if elapsed_ms < hold {
            Step::Observe
        } else {
            Step::Admit
        }
    }
}

// [limit.safe] A complete idle prompt can precede another read in the same frame.
#[test]
fn only_a_settled_live_replacement_can_take_over() {
    for flags in 0..64 {
        let view = Editor {
            empty: flags & 1 != 0,
            clear: flags & 2 != 0,
            complete: flags & 4 != 0,
            current: flags & 8 != 0,
            running: flags & 16 != 0,
            welcome: flags & 32 != 0,
        };
        for ms in [0, 1, 19, 20, 21, 199, 200, 201, u64::MAX] {
            let step = view.after(ms);
            assert_eq!(step, view.reference(ms));
            let admitted = match flags {
                31 => ms >= 20,
                63 => ms >= 200,
                _ => false,
            };
            assert_eq!(step == Step::Admit, admitted, "flags {flags}, {ms} ms");
        }
    }
}
