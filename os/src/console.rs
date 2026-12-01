//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! SBI console driver, for text output
use crate::sbi::console_putchar;
use core::fmt::{self, Write};

struct Stdout<const RECORD: bool>;

impl<const RECORD: bool> Write for Stdout<RECORD> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        #[cfg(feature = "disk-suite")]
        if RECORD {
            crate::disk::syslog::append(s.as_bytes());
        }
        for c in s.chars() {
            console_putchar(c as usize);
        }
        Ok(())
    }
}

pub fn print(args: fmt::Arguments) {
    Stdout::<true>.write_fmt(args).unwrap();
}

#[cfg(feature = "disk-suite")]
pub(crate) fn serial(args: fmt::Arguments<'_>) {
    Stdout::<false>.write_fmt(args).unwrap();
}

#[macro_export]
/// print string macro
macro_rules! print {
    ($fmt: literal $(, $($arg: tt)+)?) => {
        $crate::console::print(format_args!($fmt $(, $($arg)+)?));
    }
}

#[macro_export]
/// println string macro
macro_rules! println {
    ($fmt: literal $(, $($arg: tt)+)?) => {
        $crate::console::print(format_args!(concat!($fmt, "\n") $(, $($arg)+)?));
    }
}
