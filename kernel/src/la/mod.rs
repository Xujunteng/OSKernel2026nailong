//! LoongArch platform handoff and self-check; disk and process policy live elsewhere.
pub mod mm;
pub mod pci;
pub mod trap;

use core::ptr::{NonNull, addr_of, addr_of_mut, read_volatile};
use mm::{AddressSpace, PAGE_SIZE, Table};
use trap::Context;

#[repr(C, align(4096))]
struct Page([u8; PAGE_SIZE]);

static mut TABLES: [Table; 4] = [const { Table::EMPTY }; 4];
static mut TEXT: Page = Page([0; PAGE_SIZE]);
static mut STACK: Page = Page([0; PAGE_SIZE]);

unsafe extern "C" {
    static __la_probe_start: u8;
    static __la_probe_end: u8;
}

pub fn init() {
    mm::enable();
}

pub fn verify() {
    crate::println!("[la-mmu] paging=on page_size={}", PAGE_SIZE);
    verify_pci();
    verify_user();
}

fn verify_pci() {
    let mut resources = pci::Resources::new();
    let mut found = false;
    for device in pci::root_devices() {
        if device.id() != (0x1af4, 0x1042) {
            continue;
        }
        found = true;
        // SAFETY: direct boot sees the device in reset; no other driver has
        // configured this endpoint or allocated from the aperture.
        let bars = unsafe { resources.assign(device) }.expect("virtio-blk PCI BAR assignment");
        let common = pci::virtio_common(device, &bars).expect("virtio-blk PCI common capability");
        // SAFETY: the common region is aligned and contains both registers.
        // This probe never enables device DMA.
        let (queues, status) = unsafe {
            (
                read_volatile(common.as_ptr().add(18).cast::<u16>()),
                read_volatile(common.as_ptr().add(20)),
            )
        };
        assert_eq!(status, 0);
        assert_ne!(queues, 0);
        let (slot, function) = device.bdf();
        crate::println!(
            "[la-pci] virtio-blk-pci bdf=00:{:02x}.{} id=1af4:1042 common_mmio={:#x} queues={} status={}",
            slot,
            function,
            common.as_ptr().addr(),
            queues,
            status
        );
    }
    if !found {
        crate::println!("[la-pci] no virtio-blk-pci");
    }
}

fn verify_user() {
    const TEXT_VA: usize = 0x1_0000;
    // Keep the text on an even page and the stack on an odd page in a
    // different leaf table. The probe stores and reloads a word on the stack.
    const STACK_VA: usize = 0x20_0000 + PAGE_SIZE;
    let text = NonNull::new(addr_of_mut!(TEXT).cast::<u8>()).unwrap();
    let stack = NonNull::new(addr_of_mut!(STACK).cast::<u8>()).unwrap();
    let start = addr_of!(__la_probe_start);
    let bytes = addr_of!(__la_probe_end).addr() - start.addr();
    assert!((1..=PAGE_SIZE).contains(&bytes));
    assert_eq!(
        mm::dma_address(text, PAGE_SIZE),
        Some(text.as_ptr().addr() as u64)
    );
    assert_eq!(
        mm::dma_address(mm::device_address(mm::ECAM, 4).unwrap(), 4),
        None
    );
    // SAFETY: the boot hart owns the probe pages, which are disjoint from the
    // kernel stack and the trap state for the entire two-trap round trip.
    let mut space = unsafe {
        core::ptr::copy_nonoverlapping(start, text.as_ptr(), bytes);
        let mut space = AddressSpace::new(&mut *addr_of_mut!(TABLES)).unwrap();
        space.map_user(TEXT_VA, text, false, true).unwrap();
        space.map_user(STACK_VA, stack, true, false).unwrap();
        space
    };
    // Mapping the same virtual page twice must preserve its first mapping.
    assert_eq!(
        unsafe { space.map_user(TEXT_VA, text, true, false) },
        Err(mm::MapError::AlreadyMapped)
    );
    assert_eq!(
        unsafe { space.map_user(mm::USER_END, stack, true, false) },
        Err(mm::MapError::Address)
    );
    let mut frame = Context::new(TEXT_VA, STACK_VA + PAGE_SIZE);
    let first = unsafe { trap::resume(&space, &mut frame) };
    assert_eq!(
        (first.plv, first.code, frame.regs[11], frame.regs[4]),
        (3, 11, 81, 17),
        "{first:?}"
    );
    frame.pc += 4;
    frame.regs[4] = 8;
    let second = unsafe { trap::resume(&space, &mut frame) };
    assert_eq!(
        (second.plv, second.code, frame.regs[11], frame.regs[4]),
        (3, 11, 82, 42),
        "{second:?}"
    );
    // SAFETY: both traps have returned and this aligned word is within the
    // dedicated stack page. The probe stores it at SP - 16.
    let stack_word = unsafe { read_volatile(stack.as_ptr().add(PAGE_SIZE - 16).cast::<u64>()) };
    assert_eq!(stack_word, 17);
    crate::println!(
        "[la-trap] plv=3 first=17 kernel_reply=8 second=42 text_va={:#x} stack_va={:#x} stack_word={}",
        TEXT_VA,
        STACK_VA,
        stack_word
    );
}
