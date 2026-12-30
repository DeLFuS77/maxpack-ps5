//! Rest mode (src/rest.rs; DESIGN.md "Rest mode"): what the console's system state says, read every 100 ms from the
//! event flag SceSystemStateMgrInfo (its low 16 bits), and when MaxPack counts as resting. A payload that goes on
//! writing to /data or a drive while the kernel suspends its disk threads can make the console panic, so the jobs
//! wait while this says resting. The states and the 10 s grace after the wake follow ShadowMountPlus
//! (poll_shellcore_flag, RUNTIME_RESUME_GRACE_US) as Kraken Mount v0.6.5 ports them (src/shutdown.rs, GPL-3.0-or-later).

/// SYSTEM_STATE_MGR_STATE_SHUTDOWN_ON_GOING: the console powers off or restarts.
pub const SHUTDOWN_ON_GOING: u64 = 100;
/// The console is going into rest mode.
pub const SUSPEND_ON_GOING: u64 = 300;
/// The console is in rest mode.
pub const MAIN_ON_STANDBY: u64 = 500;
/// The console is awake.
pub const WORKING: u64 = 1000;
/// How long after WORKING again the jobs still wait: the drives and the network come back in that time.
pub const GRACE_MS: u64 = 10_000;

/// The state in a pattern of the event flag: its low 16 bits.
pub fn state_of(pattern: u64) -> u64 {
    pattern & 0xFFFF
}

/// What a poll changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Rest mode began: the jobs wait from now on.
    Enter,
    /// WORKING again: the grace runs.
    Woke,
    /// Back in rest mode before the grace ended: the jobs go on waiting.
    Again,
    /// The grace is over: the jobs go on.
    Leave,
    /// The console is shutting down (first seen).
    Shutdown,
}

/// The watch of the system state: fed every poll with the state and the time (milliseconds, any clock that does not
/// go back), it says when rest mode begins and ends.
#[derive(Debug, Default, Clone)]
pub struct Watch {
    prev: u64,
    resting: bool,
    /// When WORKING came back, while the grace runs.
    woke_at: Option<u64>,
    shutdown: bool,
    /// How many times rest mode ended (a job that measures time starts its clocks again when this changes).
    wakes: u64,
}

impl Watch {
    pub fn new() -> Watch {
        Watch::default()
    }

    /// From rest mode until the end of the grace after the wake.
    pub fn resting(&self) -> bool {
        self.resting
    }

    pub fn shutting_down(&self) -> bool {
        self.shutdown
    }

    /// How many times rest mode has ended.
    pub fn wakes(&self) -> u64 {
        self.wakes
    }

    /// The grace's end, checked first, then the edge from the last state to `state` (only a change counts).
    pub fn step(&mut self, state: u64, now_ms: u64) -> Option<Event> {
        let mut event = None;
        if self.woke_at.is_some_and(|t| now_ms.saturating_sub(t) >= GRACE_MS) {
            self.woke_at = None;
            self.resting = false;
            self.wakes += 1;
            event = Some(Event::Leave);
        }
        if state != self.prev {
            self.prev = state;
            match state {
                SHUTDOWN_ON_GOING if !self.shutdown => {
                    self.shutdown = true;
                    return Some(Event::Shutdown);
                }
                SUSPEND_ON_GOING | MAIN_ON_STANDBY if self.resting => {
                    // Asleep again within the grace: it starts over at the next wake.
                    if self.woke_at.take().is_some() {
                        return Some(Event::Again);
                    }
                }
                SUSPEND_ON_GOING | MAIN_ON_STANDBY => {
                    self.resting = true;
                    // A Leave in this same step is followed at once by rest mode again.
                    return Some(Event::Enter);
                }
                WORKING if self.resting && self.woke_at.is_none() => {
                    self.woke_at = Some(now_ms);
                    return Some(Event::Woke);
                }
                _ => {}
            }
        }
        event
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_bits() {
        assert_eq!(state_of(0x0001_0000 | WORKING), WORKING);
        assert_eq!(state_of(0xFFFF_0000_0000_01F4), MAIN_ON_STANDBY);
    }

    #[test]
    fn awake_at_start_is_not_resting() {
        let mut w = Watch::new();
        assert_eq!(w.step(WORKING, 0), None);
        assert_eq!(w.step(WORKING, 100), None);
        assert!(!w.resting());
    }

    #[test]
    fn rest_then_wake_then_grace() {
        let mut w = Watch::new();
        w.step(WORKING, 0);
        assert_eq!(w.step(SUSPEND_ON_GOING, 100), Some(Event::Enter));
        assert!(w.resting());
        assert_eq!(w.step(MAIN_ON_STANDBY, 200), None);
        assert!(w.resting());
        assert_eq!(w.step(WORKING, 1_000), Some(Event::Woke));
        // Still resting through the grace.
        assert_eq!(w.step(WORKING, 1_000 + GRACE_MS - 1), None);
        assert!(w.resting());
        assert_eq!(w.wakes(), 0);
        assert_eq!(w.step(WORKING, 1_000 + GRACE_MS), Some(Event::Leave));
        assert!(!w.resting());
        assert_eq!(w.wakes(), 1);
        assert_eq!(w.step(WORKING, 1_000 + GRACE_MS + 100), None);
    }

    #[test]
    fn standby_without_suspend_first() {
        let mut w = Watch::new();
        w.step(WORKING, 0);
        assert_eq!(w.step(MAIN_ON_STANDBY, 100), Some(Event::Enter));
        assert!(w.resting());
    }

    #[test]
    fn asleep_again_within_the_grace() {
        let mut w = Watch::new();
        w.step(WORKING, 0);
        w.step(SUSPEND_ON_GOING, 100);
        assert_eq!(w.step(WORKING, 1_000), Some(Event::Woke));
        assert_eq!(w.step(SUSPEND_ON_GOING, 5_000), Some(Event::Again));
        // The old wake no longer ends it.
        assert_eq!(w.step(SUSPEND_ON_GOING, 1_000 + GRACE_MS + 1), None);
        assert!(w.resting());
        assert_eq!(w.step(WORKING, 20_000), Some(Event::Woke));
        assert_eq!(w.step(WORKING, 20_000 + GRACE_MS), Some(Event::Leave));
        assert!(!w.resting());
        assert_eq!(w.wakes(), 1);
    }

    #[test]
    fn grace_end_and_new_rest_in_one_step() {
        let mut w = Watch::new();
        w.step(WORKING, 0);
        w.step(SUSPEND_ON_GOING, 100);
        w.step(WORKING, 1_000);
        // The grace is over and the console sleeps again in the same poll: resting again.
        assert_eq!(w.step(SUSPEND_ON_GOING, 1_000 + GRACE_MS + 50), Some(Event::Enter));
        assert!(w.resting());
        assert_eq!(w.wakes(), 1);
    }

    #[test]
    fn other_states_change_nothing() {
        let mut w = Watch::new();
        w.step(WORKING, 0);
        assert_eq!(w.step(200, 100), None);
        assert!(!w.resting());
        w.step(SUSPEND_ON_GOING, 200);
        assert_eq!(w.step(700, 300), None);
        assert!(w.resting());
    }

    #[test]
    fn shutdown_once() {
        let mut w = Watch::new();
        w.step(WORKING, 0);
        assert_eq!(w.step(SHUTDOWN_ON_GOING, 100), Some(Event::Shutdown));
        assert!(w.shutting_down());
        w.step(WORKING, 200);
        assert_eq!(w.step(SHUTDOWN_ON_GOING, 300), None);
    }

    #[test]
    fn shutdown_from_rest_keeps_resting() {
        let mut w = Watch::new();
        w.step(MAIN_ON_STANDBY, 0);
        assert!(w.resting());
        assert_eq!(w.step(SHUTDOWN_ON_GOING, 100), Some(Event::Shutdown));
        assert!(w.resting());
    }
}
