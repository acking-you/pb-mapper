//! Fine process timers on Windows: the power-throttling opt-out and
//! `timeBeginPeriod(1)`, counted across the process's sessions.

use windows::Win32::{
    Media::{TIMERR_NOERROR, timeBeginPeriod, timeEndPeriod},
    System::Threading::{
        GetCurrentProcess, GetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
    },
};

struct Held {
    guards: usize,
    /// `timeBeginPeriod(1)` took effect.
    period: bool,
    /// The throttling state to restore, once the opt-out took effect.
    throttling: Option<PROCESS_POWER_THROTTLING_STATE>,
}
static HELD: parking_lot::Mutex<Held> = parking_lot::const_mutex(Held {
    guards: 0,
    period: false,
    throttling: None,
});
const SIZE: u32 = size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32;

/// A state with no bit under control: the system decides.
fn system() -> PROCESS_POWER_THROTTLING_STATE {
    PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: 0,
        StateMask: 0,
    }
}

fn set(state: &PROCESS_POWER_THROTTLING_STATE) -> bool {
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            SIZE,
        )
    }
    .is_ok()
}

pub(crate) fn acquire() {
    let mut held = HELD.lock();
    held.guards += 1;
    if held.guards > 1 {
        return;
    }
    // What this process asked for before, restored at the end; where it
    // cannot be read, the system's own management.
    let mut before = system();
    let read = unsafe {
        GetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&mut before as *mut PROCESS_POWER_THROTTLING_STATE).cast(),
            SIZE,
        )
    }
    .is_ok();
    // Opted out of both: timers at the resolution asked for, and no
    // efficiency-class scheduling for the threads that pace and send.
    let opted_out = set(&PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION
            | PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    });
    held.throttling = opted_out.then(|| if read { before } else { system() });
    held.period = unsafe { timeBeginPeriod(1) } == TIMERR_NOERROR;
}

pub(crate) fn release() {
    let mut held = HELD.lock();
    held.guards = held.guards.saturating_sub(1);
    if held.guards > 0 {
        return;
    }
    if std::mem::take(&mut held.period) {
        unsafe {
            timeEndPeriod(1);
        }
    }
    if let Some(before) = held.throttling.take() {
        set(&before);
    }
}
