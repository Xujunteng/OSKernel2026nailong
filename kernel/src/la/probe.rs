//! LA64 平台自检。`verify_user` 检查用户态往返，`verify_preemption`
//! 检查定时抢占，`verify_nx_hits` 检查取指限制。各探针只证明指定的硬件路径，
//! 不能替代盘内 ELF 装载、系统调用或整组脚本的验证。
use super::{mm, pci, timer, trap};
use core::ptr::{NonNull, addr_of, addr_of_mut, read_volatile};
use mm::{AddressSpace, PAGE_SIZE, Table};
use trap::Context;

#[repr(C, align(4096))]
struct Page([u8; PAGE_SIZE]);

static mut TABLES: [Table; 4] = [const { Table::EMPTY }; 4];
static mut TEXT: Page = Page([0; PAGE_SIZE]);
static mut STACK: Page = Page([0; PAGE_SIZE]);
static mut NEXT_TABLES: [Table; 4] = [const { Table::EMPTY }; 4];
static mut NEXT_TEXT: Page = Page([0; PAGE_SIZE]);
static mut NEXT_STACK: Page = Page([0; PAGE_SIZE]);

unsafe extern "C" {
    static __la_probe_start: u8;
    static __la_probe_end: u8;
    static __la_spinner_start: u8;
    static __la_spinner_end: u8;
    static __la_memory_store: u8;
    static __la_memory_load: u8;
    #[cfg(feature = "la-nx-hit-probe")]
    static __la_read_and_jump: u8;
    #[cfg(all(feature = "la-nx-hit-probe", feature = "la-nx-guard"))]
    static __la_data_access: u8;
    #[cfg(all(feature = "la-nx-hit-probe", feature = "la-nx-guard"))]
    static __la_split_store: u8;
    #[cfg(all(feature = "la-nx-hit-probe", feature = "la-nx-guard"))]
    static __la_read_then_store: u8;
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
    verify_preemption(&mut space, text, stack, TEXT_VA, STACK_VA + PAGE_SIZE);
}

fn verify_preemption(
    space: &mut AddressSpace<'_>,
    text: NonNull<u8>,
    stack: NonNull<u8>,
    va: usize,
    sp: usize,
) {
    let start = addr_of!(__la_spinner_start);
    let len = addr_of!(__la_spinner_end).addr() - start.addr();
    assert!((1..=PAGE_SIZE).contains(&len));
    let next_text = NonNull::new(addr_of_mut!(NEXT_TEXT).cast::<u8>()).unwrap();
    let next_stack = NonNull::new(addr_of_mut!(NEXT_STACK).cast::<u8>()).unwrap();
    // SAFETY: all probe pages are dedicated to this boot-hart test, and
    // neither address space is active while it is configured.
    let next_space = unsafe {
        core::ptr::copy_nonoverlapping(start, text.as_ptr(), len);
        core::ptr::copy_nonoverlapping(start, next_text.as_ptr(), len);
        let mut next_space = AddressSpace::new(&mut *addr_of_mut!(NEXT_TABLES)).unwrap();
        next_space.map_user(va, next_text, false, true).unwrap();
        next_space
            .map_user(sp - PAGE_SIZE, next_stack, true, false)
            .unwrap();
        next_space
    };
    #[cfg(all(feature = "la-nx-hit-probe", feature = "la-nx-guard"))]
    {
        // A writable alias must evict a cached physical frame, both on
        // insertion and when changing the permissions of an existing alias.
        let alias = va + PAGE_SIZE;
        assert_eq!(space.immutable_text(va), Some(text));
        // SAFETY: only this inactive test address space owns the text frame.
        unsafe { space.map_user(alias, text, true, false).unwrap() };
        assert!(space.immutable_text(va).is_none());
        space.protect_user(alias, true, false, false).unwrap();
        assert_eq!(space.immutable_text(va), Some(text));
        space.protect_user(alias, true, true, false).unwrap();
        assert!(space.immutable_text(va).is_none());
        space.unmap_user(alias).unwrap();
        assert_eq!(space.immutable_text(va), Some(text));
    }
    let frequency = timer::frequency().expect("LA constant timer frequency");
    let quantum = (frequency / 500).max(4) as usize;
    let mut contexts = [Context::new(va, sp), Context::new(va, sp)];
    for (index, context) in contexts.iter_mut().enumerate() {
        context.regs[2] = index + 0x1230; // Independent user TLS registers.
    }
    let mut empty_slices = 0;
    for turn in 0..4 {
        let index = turn % 2;
        let context = &mut contexts[index];
        let previous = context.regs[4];
        let (active, active_stack) = if index == 0 {
            (&*space, stack)
        } else {
            (&next_space, next_stack)
        };
        // A host pause can expire the virtual timer before this task
        // executes the spinner. Still require a progressing slice per turn.
        for _ in 0..16 {
            let before = timer::ticks();
            let event = unsafe { trap::resume_for(active, context, Some(quantum)) };
            assert!(event.is_timer() && event.plv == 3, "{event:?}");
            assert!(timer::ticks().wrapping_sub(before) >= quantum as u64);
            assert_eq!(context.regs[2], index + 0x1230);
            assert_eq!(context.regs[3], sp);
            if context.regs[4] != previous {
                break;
            }
            empty_slices += 1;
        }
        assert!(context.regs[4] > previous);
        // SAFETY: the inactive process wrote its TLS marker to this page.
        let tls_marker =
            unsafe { read_volatile(active_stack.as_ptr().add(PAGE_SIZE - 8).cast::<u64>()) };
        assert_eq!(tls_marker, (index + 0x1230) as u64);
    }
    crate::println!(
        "[la-timer] plv=3 frequency={} slices=4 contexts=2 empty_slices={}",
        frequency,
        empty_slices
    );

    // Confirm hardware sees permission changes and another context can run
    // after a failed user access. The probe reuses the existing NX stack page.
    let store = va + (addr_of!(__la_memory_store).addr() - start.addr());
    let load = va + (addr_of!(__la_memory_load).addr() - start.addr());
    space
        .protect_user(sp - PAGE_SIZE, true, false, false)
        .unwrap();
    let fault = unsafe { trap::resume(space, &mut Context::new(store, sp)) };
    assert_eq!(
        (fault.plv, fault.code, fault.badv),
        (3, 4, sp - 16),
        "{fault:?}"
    );
    #[cfg(feature = "la-nx-refill")]
    {
        // A load from the odd stack page reaches the following breakpoint.
        // Each resume flushes translations, so both NX probes test refills.
        let read = unsafe { trap::resume(space, &mut Context::new(load, sp)) };
        assert_eq!((read.plv, read.code), (3, 12));
        let fault = unsafe { trap::resume(space, &mut Context::new(sp - 16, sp)) };
        assert_eq!((fault.plv, fault.code, fault.badv), (3, 3, sp - 16));
        // Check the even leaf too, then restore execution for the unmap test.
        space.protect_user(va, true, false, false).unwrap();
        let fault = unsafe { trap::resume(space, &mut Context::new(load, sp)) };
        assert_eq!((fault.plv, fault.code, fault.badv), (3, 3, load));
        space.protect_user(va, true, false, true).unwrap();
        crate::println!("[la-mmu] NX refill verified on both leaves");
    }
    #[cfg(feature = "la-nx-hit-probe")]
    verify_nx_hits(space, stack, va, sp, load, frequency as usize);
    let resumed = unsafe { trap::resume_for(&next_space, &mut contexts[1], Some(quantum)) };
    assert!(resumed.is_timer());
    space.unmap_user(sp - PAGE_SIZE).unwrap();
    let fault = unsafe { trap::resume(space, &mut Context::new(load, sp)) };
    assert_eq!(
        (fault.plv, fault.code, fault.badv),
        (3, 1, sp - 16),
        "{fault:?}"
    );
    assert_eq!(
        space.unmap_user(sp - PAGE_SIZE),
        Err(mm::MapError::NotMapped)
    );
    crate::println!("[la-mmu] protection-and-unmap verified");
}

/// Opt-in because stock QEMU 9.2.1 can hang before the PNX trap reaches PLV0.
#[cfg(feature = "la-nx-hit-probe")]
fn verify_nx_hits(
    space: &mut AddressSpace<'_>,
    stack: NonNull<u8>,
    va: usize,
    sp: usize,
    load: usize,
    hz: usize,
) {
    let entry = va + (addr_of!(__la_read_and_jump).addr() - addr_of!(__la_spinner_start).addr());
    let adjacent = va + PAGE_SIZE;
    let data = sp - 16;
    #[cfg(feature = "la-nx-guard")]
    {
        let page = sp - PAGE_SIZE;
        space.protect_user(page, false, false, false).unwrap();
        // SAFETY: dedicated user text and stack remain live between probes.
        let denied = unsafe { trap::resume(space, &mut Context::new(load, sp)) };
        assert_eq!((denied.plv, denied.code, denied.badv), (3, 5, data));
        space.protect_user(page, true, true, false).unwrap();
        let pc = va + (addr_of!(__la_data_access).addr() - addr_of!(__la_spinner_start).addr());
        let mut ctx = Context::new(pc, sp);
        // SAFETY: no aliases yet. The test writes only within its own stack.
        let event = unsafe { trap::resume(space, &mut ctx) };
        assert_eq!((event.plv, event.code), (3, 12));
        assert_eq!(
            &ctx.regs[4..9],
            &[usize::MAX - 1, 254, usize::MAX - 1, usize::MAX - 1, 0]
        );
        assert_eq!(&ctx.regs[9..12], &[usize::MAX - 1, 0, usize::MAX - 1]);
        assert_eq!(&ctx.regs[12..14], &[0, 0], "guarded loop across batches");
        assert_eq!(&ctx.regs[14..18], &[usize::MAX - 1, 1, 0, 0]);
        assert_eq!(&ctx.regs[18..20], &[1, 16], "SC status and lock word");
        assert_eq!(ctx.regs[20], 16, "contended lock must skip SC");
        let split = va + (addr_of!(__la_split_store).addr() - addr_of!(__la_spinner_start).addr());
        // SAFETY: the following page is unmapped. Check for no partial store.
        unsafe {
            let tail = stack.as_ptr().add(PAGE_SIZE - 4).cast::<u32>();
            tail.write_volatile(0x12345678);
            let fault = trap::resume(space, &mut Context::new(split, sp));
            assert_eq!((fault.plv, fault.code, fault.badv), (3, 2, sp));
            assert_eq!(tail.read_volatile(), 0x12345678);
        }
        space.protect_user(page, true, false, false).unwrap();
        let read =
            va + (addr_of!(__la_read_then_store).addr() - addr_of!(__la_spinner_start).addr());
        let mut ctx = Context::new(read, sp);
        // SAFETY: reads on this stack must not authorize a following write.
        let fault = unsafe { trap::resume(space, &mut ctx) };
        assert_eq!((fault.plv, fault.code, fault.badv), (3, 4, data));
        assert_eq!(&ctx.regs[12..14], &[17, 18]);
        assert_eq!(ctx.pc, read + 12);
        // Exercise a mixed-permission ELF-style mapping. Only the tail of
        // this dedicated page is used as data. A write has to finish at the
        // original user PC after leaving the read-only translation window.
        let store = va + (addr_of!(__la_memory_store).addr() - addr_of!(__la_spinner_start).addr());
        space.protect_user(va, true, true, true).unwrap();
        let text = space.immutable_text(entry).unwrap();
        let mut mixed = Context::new(entry, va + PAGE_SIZE);
        mixed.regs[4] = data;
        mixed.regs[5] = store;
        trap::WINDOW_USED.store(false, core::sync::atomic::Ordering::Relaxed);
        // SAFETY: both dedicated pages are pinned until this context stops.
        let event = unsafe { trap::resume_for(space, &mut mixed, Some(hz / 10)) };
        assert!(trap::WINDOW_USED.swap(false, core::sync::atomic::Ordering::Relaxed));
        assert_eq!((event.plv, event.code, mixed.pc), (3, 12, store + 4));
        // SAFETY: stopped user, aligned word in the same physical page.
        let word = unsafe { read_volatile(text.as_ptr().add(PAGE_SIZE - 16).cast::<usize>()) };
        assert_eq!(word, data);
        space.protect_user(va, true, false, true).unwrap();
        crate::println!("[la-nx] data permissions verified");
    }
    // SAFETY: the sole boot hart owns the inactive probe stack. Both
    // mappings are read-only and the alias is removed before unmap tests.
    unsafe { space.map_user(adjacent, stack, false, false).unwrap() };
    let run = |read, target| {
        let mut ctx = Context::new(entry, sp);
        ctx.regs[4] = read;
        ctx.regs[5] = target;
        ctx.regs[21] = 0x1234;
        #[cfg(feature = "la-nx-guard")]
        trap::WINDOW_USED.store(false, core::sync::atomic::Ordering::Relaxed);
        // SAFETY: same isolated text and stack as the protection probe.
        let fault = unsafe { trap::resume_for(space, &mut ctx, Some(hz / 10)) };
        assert_eq!(fault.plv, 3);
        #[cfg(feature = "la-nx-guard")]
        {
            assert!(trap::WINDOW_USED.swap(false, core::sync::atomic::Ordering::Relaxed));
            assert_eq!((ctx.regs[12], ctx.regs[21]), (0, 0x1234));
        }
        if read == data {
            assert_eq!(ctx.regs[6], 17); // the load retired before the branch
            assert_eq!(ctx.pc, target);
        }
        fault
    };
    // Positive control: data in the odd leaf must not poison text in the even one.
    assert_eq!(run(adjacent, load).code, 12);
    for (name, target) in [("read", data), ("neighbor", adjacent)] {
        crate::println!("[la-nx] testing {} at {:#x}", name, target);
        let fault = run(data, target);
        let (code, reason) = if cfg!(feature = "la-nx-guard") {
            (3, "PIF")
        } else {
            (6, "PNX")
        };
        assert_eq!((fault.code, fault.badv), (code, target), "{fault:?}");
        crate::println!("[la-nx] {} {} verified", name, reason);
    }
    space.unmap_user(adjacent).unwrap();
}
