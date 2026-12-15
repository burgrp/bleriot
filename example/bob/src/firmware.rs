//! Hardware wiring of the bob board.

use core::fmt::Display;
use core::sync::atomic::{AtomicI32, Ordering};

use bleriot_node::embassy::EmbassyClock;
use bleriot_node::{Node, Provisioning, yield_now};
use bob_spec::Config;
use embassy_executor::{Executor, Spawner};
use embassy_time::{Duration, Timer};
use py32_hal::gpio::{Input, Level, Output, Pull, Speed};
use py32_hal::rcc::HsiFs;
use rtt_target::{rprintln, rtt_init_print};
use static_cell::StaticCell;

use crate::device::{Blink, Device, blink, initial_period, red_led_on};

const LED_SPEED: Speed = Speed::Low;

static LED_PERIOD: AtomicI32 = AtomicI32::new(0);
static EXECUTOR: StaticCell<Executor> = StaticCell::new();

/// Starts the firmware with the baked provisioning and configuration. The
/// generated entry point calls it.
pub fn run(provisioning: Provisioning, config: Config) -> ! {
    rtt_init_print!();
    let mut hal = py32_hal::Config::default();
    // Run the core from the internal 24 MHz oscillator (HSI).
    hal.rcc.hsi = Some(HsiFs::HSI_24MHZ);
    let p = py32_hal::init(hal);
    let executor = EXECUTOR.init(Executor::new());
    executor.run(move |spawner| spawner.spawn(main(spawner, p, provisioning, config).unwrap()))
}

#[embassy_executor::task]
async fn main(
    spawner: Spawner,
    p: py32_hal::Peripherals,
    provisioning: Provisioning,
    config: Config,
) {
    rprintln!("BleRiot bob starting...");

    let mut green = Output::new(p.PB1, Level::High, LED_SPEED);
    let mut red = Output::new(p.PB0, Level::Low, LED_SPEED);
    let gpio = [
        Input::new(p.PA0, Pull::Down),
        Input::new(p.PA1, Pull::Down),
        Input::new(p.PA2, Pull::Down),
        Input::new(p.PA3, Pull::Down),
        Input::new(p.PA4, Pull::Down),
        Input::new(p.PA5, Pull::Down),
        Input::new(p.PA6, Pull::Down),
    ];
    Timer::after_millis(500).await;
    green.set_low();
    red.set_high();

    // PAN211x over 3-wire SPI: SCK on PA9, the bidirectional DATA on PA7, and the
    // active-low CSN on PA10.
    let radio = match bleriot_node::py32::radio(&provisioning, p.PA9, p.PA7, p.PA10) {
        Ok(radio) => radio,
        Err(err) => halt_blink(&mut red, &mut green, err, Duration::from_millis(100)).await,
    };

    rprintln!(
        "Device config: default_led_period {}",
        config.default_led_period
    );
    LED_PERIOD.store(initial_period(config.default_led_period), Ordering::Relaxed);
    spawner.spawn(led_loop(green, &LED_PERIOD).unwrap());

    let device = Device::new(&LED_PERIOD, move || {
        gpio.iter().enumerate().fold(0, |bits, (index, pin)| {
            if pin.is_high() {
                bits | 1 << index
            } else {
                bits
            }
        })
    });
    let mut node = Node::new(radio, &provisioning, device, EmbassyClock);
    loop {
        let status = node.poll_with_status().await;
        if status.changed {
            red.set_level(if red_led_on(status.online, status.led) {
                Level::High
            } else {
                Level::Low
            });
        }
        yield_now().await;
    }
}

#[embassy_executor::task]
async fn led_loop(mut pin: Output<'static>, period: &'static AtomicI32) {
    loop {
        match blink(period.load(Ordering::Relaxed)) {
            Blink::Off => {
                pin.set_low();
                Timer::after_millis(100).await;
            }
            Blink::On => {
                pin.set_high();
                Timer::after_millis(100).await;
            }
            Blink::Period(millis) => {
                pin.set_high();
                Timer::after_millis(millis.into()).await;
                pin.set_low();
                Timer::after_millis(millis.into()).await;
            }
        }
    }
}

// Logs the error once and blinks both LEDs forever: the board cannot continue.
async fn halt_blink(
    red: &mut Output<'_>,
    green: &mut Output<'_>,
    err: impl Display,
    period: Duration,
) -> ! {
    rprintln!("failed to start node: {}", err);
    loop {
        red.set_high();
        green.set_low();
        Timer::after(period).await;
        red.set_low();
        green.set_high();
        Timer::after(period).await;
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    rprintln!("{}", info);
    loop {
        cortex_m::asm::nop();
    }
}
