//! Status LEDs on MCP2210 GPIO outputs, each with an auto-off timer.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// MCP2210 GPIO pins of the status LEDs (see
/// `dongle/mcp2210/board/dongle-mcp2210.kicad_sch`). Both LEDs are active-high.
pub(super) const LED_RED_PIN: u8 = 1;
pub(super) const LED_GREEN_PIN: u8 = 2;

// How long an LED stays on after its event. A new event extends the time, so
// continuous activity keeps the LED on.
const LED_HOLD: Duration = Duration::from_millis(100);

pub(super) type SetPin = Arc<dyn Fn(u8, bool) + Send + Sync>;

#[derive(Default)]
struct Timer {
    off_at: Option<Instant>,
    stopped: bool,
}

type Shared = Arc<(Mutex<Timer>, Condvar)>;

/// One status LED. The pin function does its own locking.
pub(super) struct Led {
    set: SetPin,
    pin: u8,
    timer: Shared,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Led {
    pub(super) fn new(set: SetPin, pin: u8) -> Led {
        let timer: Shared = Arc::default();
        let worker = std::thread::spawn({
            let (set, timer) = (set.clone(), timer.clone());
            move || turn_off_when_due(&set, pin, &timer)
        });
        Led {
            set,
            pin,
            timer,
            worker: Mutex::new(Some(worker)),
        }
    }

    /// Turns the LED on and sets its auto-off time to [`LED_HOLD`] from now.
    pub(super) fn trigger(&self) {
        (self.set)(self.pin, true);
        let (lock, wake) = &*self.timer;
        lock.lock().unwrap().off_at = Some(Instant::now() + LED_HOLD);
        wake.notify_one();
    }

    /// Stops the timer and turns the LED off immediately.
    pub(super) fn stop(&self) {
        self.halt();
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
        (self.set)(self.pin, false);
    }

    fn halt(&self) {
        let (lock, wake) = &*self.timer;
        let mut timer = lock.lock().unwrap();
        timer.stopped = true;
        timer.off_at = None;
        wake.notify_one();
    }
}

impl Drop for Led {
    fn drop(&mut self) {
        self.halt();
    }
}

fn turn_off_when_due(set: &SetPin, pin: u8, timer: &Shared) {
    let (lock, wake) = &**timer;
    let mut state = lock.lock().unwrap();
    while !state.stopped {
        match state.off_at {
            None => state = wake.wait(state).unwrap(),
            Some(at) => {
                let now = Instant::now();
                if now < at {
                    state = wake.wait_timeout(state, at - now).unwrap().0;
                    continue;
                }
                state.off_at = None;
                drop(state);
                set(pin, false);
                state = lock.lock().unwrap();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn recorder() -> (SetPin, mpsc::Receiver<(u8, bool)>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        (
            Arc::new(move |pin, on| tx.lock().unwrap().send((pin, on)).unwrap()),
            rx,
        )
    }

    #[test]
    fn trigger_and_stop() {
        let (set, changes) = recorder();
        let led = Led::new(set, LED_GREEN_PIN);
        led.trigger();
        led.stop();
        assert_eq!(changes.recv().unwrap(), (LED_GREEN_PIN, true));
        assert_eq!(changes.recv().unwrap(), (LED_GREEN_PIN, false));
        assert!(changes.try_recv().is_err(), "unexpected extra change");
    }

    #[test]
    fn turns_off_after_hold() {
        let (set, changes) = recorder();
        let led = Led::new(set, LED_RED_PIN);
        let started = Instant::now();
        led.trigger();
        assert_eq!(changes.recv().unwrap(), (LED_RED_PIN, true));
        assert_eq!(
            changes.recv_timeout(Duration::from_secs(2)).unwrap(),
            (LED_RED_PIN, false)
        );
        assert!(started.elapsed() >= LED_HOLD);
        led.stop();
    }
}
