//! Adapted from rCore-Tutorial-v3/ch1/os/src/console.rs, commit
//! 85fe952a04c4b671fef1beb2f470591ae7ea5123, GPL-3.0.
//! Modified 2026-11-16: byte output preserves UTF-8; no logging dependency.
//! See THIRD_PARTY.md.
use core::fmt::{self, Write};

struct Stdout<const RECORD: bool>;

impl<const RECORD: bool> Write for Stdout<RECORD> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        #[cfg(feature = "la-suite")]
        if RECORD {
            crate::la_syslog::append(text.as_bytes());
        }
        for byte in text.bytes() {
            crate::platform::console_putchar(byte);
        }
        Ok(())
    }
}

pub fn print(args: fmt::Arguments<'_>) {
    let _ = Stdout::<true>.write_fmt(args);
}

#[cfg(feature = "la-suite")]
pub(crate) fn serial(args: fmt::Arguments<'_>) {
    let _ = Stdout::<false>.write_fmt(args);
}

#[macro_export]
macro_rules! println {
    ($fmt:literal $(, $($arg:tt)+)?) => {
        $crate::console::print(format_args!(concat!($fmt, "\n") $(, $($arg)+)?));
    };
}
