//! [`Clock`](crate::Clock) and [`pan211x::Clock`] on the Embassy time driver.

use core::future::Future;
use core::time::Duration;

/// Monotonic time and waits from the Embassy time driver.
///
/// [`crate::Clock::sleep`] lets other tasks run. The PAN211x driver's fixed
/// waits block the executor.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmbassyClock;

impl crate::Clock for EmbassyClock {
    fn now(&self) -> Duration {
        Duration::from_micros(embassy_time::Instant::now().as_micros())
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> {
        let micros = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        embassy_time::Timer::after(embassy_time::Duration::from_micros(micros))
    }
}

impl pan211x::Clock for EmbassyClock {
    fn now_us(&mut self) -> u64 {
        embassy_time::Instant::now().as_micros()
    }

    fn delay_us(&mut self, us: u32) {
        embassy_time::block_for(embassy_time::Duration::from_micros(us.into()));
    }
}
