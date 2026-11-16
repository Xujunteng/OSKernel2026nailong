//! Adapted from rCore-Tutorial-v3/ch1/os/src/console.rs, commit
//! 85fe952a04c4b671fef1beb2f470591ae7ea5123, GPL-3.0.
//! Modified 2026-11-16: byte output preserves UTF-8; no logging dependency.
//! See THIRD_PARTY.md.
use core::fmt::{self, Write};

struct Stdout;

impl Write for Stdout {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for byte in text.bytes() {
            crate::platform::console_putchar(byte);
        }
        Ok(())
    }
}

pub fn print(args: fmt::Arguments<'_>) {
    // The platform byte writer has no formatting failure path.
    let _ = Stdout.write_fmt(args);
}

#[macro_export]
macro_rules! println {
    ($fmt:literal $(, $($arg:tt)+)?) => {
        $crate::console::print(format_args!(concat!($fmt, "\n") $(, $($arg)+)?));
    };
}
