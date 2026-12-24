//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Embedded teaching applications, in the order emitted by `os/build.rs`.
//! The address table ends with a sentinel so the last image uses the same
//! half-open range as all preceding images.

use alloc::vec::Vec;
use lazy_static::*;
/// Read the application count from the first machine word of the linker table.
pub fn get_num_app() -> usize {
    unsafe extern "C" {
        safe fn _num_app();
    }
    // SAFETY: `_num_app` names an aligned, statically linked count, not executable code.
    unsafe { (linker_symbol_addr!(_num_app) as *const usize).read_volatile() }
}
/// Return one linked image without copying it.
///
/// # Panics
/// Panics when `app_id` is outside the generated table.
pub fn get_app_data(app_id: usize) -> &'static [u8] {
    unsafe extern "C" {
        safe fn _num_app();
    }
    let num_app_ptr = linker_symbol_addr!(_num_app) as *const usize;
    let num_app = get_num_app();
    // SAFETY: The count is followed by one address per image and the final end address.
    let app_start = unsafe { core::slice::from_raw_parts(num_app_ptr.add(1), num_app + 1) };
    assert!(app_id < num_app);
    // SAFETY: The checked index has a successor, including for the last image.
    // The linker keeps these ordered byte ranges resident for the kernel lifetime.
    unsafe {
        core::slice::from_raw_parts(
            app_start[app_id] as *const u8,
            app_start[app_id + 1] - app_start[app_id],
        )
    }
}

lazy_static! {
    /// Names use the same indices as the generated image ranges.
    static ref APP_NAMES: Vec<&'static str> = {
        let num_app = get_num_app();
        unsafe extern "C" {
            safe fn _app_names();
        }
        let mut start = linker_symbol_addr!(_app_names) as *const u8;
        let mut v = Vec::new();
        // SAFETY: The generator emits exactly one NUL-terminated name per image.
        // These strings remain in the linked kernel after the vector is initialized.
        unsafe {
            for _ in 0..num_app {
                let mut end = start;
                while end.read_volatile() != b'\0' {
                    end = end.add(1);
                }
                let slice = core::slice::from_raw_parts(start, end as usize - start as usize);
                let str = core::str::from_utf8(slice).unwrap();
                v.push(str);
                start = end.add(1);
            }
        }
        v
    };
}

#[allow(unused)]
/// Look up an embedded image by its exact build-time name.
pub fn get_app_data_by_name(name: &str) -> Option<&'static [u8]> {
    let num_app = get_num_app();
    (0..num_app)
        .find(|&i| APP_NAMES[i] == name)
        .map(get_app_data)
}
/// Print the teaching applications in linker order.
pub fn list_apps() {
    println!("/**** APPS ****");
    for app in APP_NAMES.iter() {
        println!("{}", app);
    }
    println!("**************/");
}
