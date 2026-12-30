//! Rest mode (DESIGN.md "Rest mode"): a thread reads the system state every 100 ms; from rest mode until 10 s after
//! the wake (maxpack_logic::rest::Watch) MaxPack's jobs wait at their next safe step, maxpack.log lines are kept in
//! memory, and the engine is paused (mp_pause_set), then all go on by themselves. A payload that goes on writing to
//! /data or a drive while the kernel suspends its disk threads can make the console panic.
//! Ported from Kraken Mount v0.6.5 src/shutdown.rs (quer3q, b80f7053 and 8bd63b3d), only the watch and the log hold.
use maxpack_logic::rest::{state_of, Event, Watch};
use std::ffi::c_char;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

extern "C" {
    fn sceKernelOpenEventFlag(ef: *mut isize, name: *const c_char) -> i32;
    fn sceKernelPollEventFlag(ef: isize, pattern: u64, mode: u32, result: *mut u64) -> i32;
    /// The engine's pause (vendor/maxpack analyze/mp_parallel.h): its threads end what they have and take nothing else.
    fn mp_pause_set(on: i32);
}

const POLL: Duration = Duration::from_millis(100);
/// SCE_KERNEL_EVF_WAITMODE_OR.
const WAIT_OR: u32 = 2;

static RESTING: AtomicBool = AtomicBool::new(false);
static WAKES: AtomicU64 = AtomicU64::new(0);

/// From rest mode until the end of the grace after the wake.
pub fn resting() -> bool {
    RESTING.load(Ordering::SeqCst)
}

/// How many times rest mode has ended: a job that counts time starts its clocks again when it changes.
pub fn wakes() -> u64 {
    WAKES.load(Ordering::SeqCst)
}

/// Blocks while `resting()`. Never with a lock held that the page or another job needs.
pub fn wait_awake() {
    wait_awake_or(|| false);
}

/// Blocks while `resting()` and `stop()` says no (a cancel ends the wait; the caller then sees it as usual).
pub fn wait_awake_or(stop: impl Fn() -> bool) {
    let mut logged = false;
    while resting() && !stop() {
        if !std::mem::replace(&mut logged, true) {
            if let Some(name) = std::thread::current().name() {
                crate::log!("rest mode: {name} waits for the wake");
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

pub fn spawn() {
    if let Err(e) = std::thread::Builder::new().name("rest".into()).spawn(watch) {
        crate::log!("rest mode: could not start its watch: {e}; jobs go on in rest mode");
    }
}

fn watch() {
    let mut ef: isize = 0;
    // SAFETY: a NUL-terminated name and an out pointer that outlive the call.
    let rc = unsafe { sceKernelOpenEventFlag(&mut ef, c"SceSystemStateMgrInfo".as_ptr()) };
    if rc < 0 {
        return crate::log!("rest mode: open event flag SceSystemStateMgrInfo: rc={rc:#x}; jobs go on in rest mode");
    }
    let mut w = Watch::new();
    let mut failed = false;
    loop {
        std::thread::sleep(POLL);
        let mut pattern = 0u64;
        // SAFETY: the flag opened above; an out pointer to a local.
        let rc = unsafe { sceKernelPollEventFlag(ef, u64::MAX, WAIT_OR, &mut pattern) };
        if rc < 0 {
            if !std::mem::replace(&mut failed, true) {
                crate::log!("rest mode: poll SceSystemStateMgrInfo: rc={rc:#x}");
            }
            continue;
        }
        let event = w.step(state_of(pattern), crate::sys::uptime_ms());
        WAKES.store(w.wakes(), Ordering::SeqCst);
        match event {
            Some(Event::Enter) => {
                RESTING.store(true, Ordering::SeqCst);
                // SAFETY: an atomic flag of the engine.
                unsafe { mp_pause_set(1) };
                crate::log!("rest mode: entering (SceSystemStateMgrInfo={pattern:#x}); jobs wait for the wake");
                // No write to /data while the kernel suspends its disk threads: the lines wait in memory.
                crate::sys::LOG_HOLD.store(true, Ordering::SeqCst);
            }
            Some(Event::Woke) => crate::log!("rest mode: woke (SceSystemStateMgrInfo={pattern:#x}); jobs go on in {} s",
                maxpack_logic::rest::GRACE_MS / 1000),
            Some(Event::Again) => crate::log!("rest mode: asleep again before the jobs went on"),
            Some(Event::Leave) => {
                crate::sys::LOG_HOLD.store(false, Ordering::SeqCst);
                // SAFETY: as above.
                unsafe { mp_pause_set(0) };
                RESTING.store(false, Ordering::SeqCst);
                crate::log!("rest mode: left; jobs go on");
            }
            Some(Event::Shutdown) => {
                // Written now: nothing writes the held lines later.
                crate::sys::LOG_HOLD.store(false, Ordering::SeqCst);
                crate::log!("rest mode: the console is shutting down (SceSystemStateMgrInfo={pattern:#x})");
            }
            None => {}
        }
    }
}
