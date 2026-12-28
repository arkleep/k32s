#![no_std]
#![no_main]

use k32s_sdk::{arg, exit, println, sleep_ms, Pin};

k32s_sdk::main!(main);

fn main() {
    let number = arg();
    let Some(mut led) = Pin::output(number) else {
        println!("GPIO {number} isn't granted");
        exit(1)
    };
    let mut on = false;
    loop {
        on = !on;
        led.set(on);
        println!("GPIO {number} is {}", if led.is_high() { "high" } else { "low" });
        sleep_ms(1000);
    }
}
