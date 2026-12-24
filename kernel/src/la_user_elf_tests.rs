// SPDX-License-Identifier: GPL-3.0-only
//! 用固定布局的 ELF 样本隔离装载器行为。分别核对段数据、初始栈、TLS 与
//! 解释器入口。测试直接观察生成的映像，不依赖块设备或真实陷入返回。
use super::*;
use linux_elf::{ElfAbi, tests::pie_fixture_for};

const PAGE: usize = 4096;
const TEXT: usize = 0x1_2000_0000;
const DATA_PAGE: usize = TEXT + 0xc000;
const DATA_FILE: usize = 0x4088;
const PAYLOAD: &[u8] = b"LA-data";

// Static ELF with a read/execute header segment and a non-page-aligned,
// read/write data segment followed by BSS. The virtual gap has no backing.
fn two_segment_elf(data_page: usize, data_memsz: usize) -> Vec<u8> {
    let mut elf = pie_fixture_for(ElfAbi::LoongArch64);
    elf.resize(DATA_FILE + PAYLOAD.len(), 0);
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[24..32].copy_from_slice(&(TEXT + 0x100).to_le_bytes());
    elf[56..58].copy_from_slice(&2u16.to_le_bytes());
    elf[68..72].copy_from_slice(&5u32.to_le_bytes()); // PF_R | PF_X
    elf[80..88].copy_from_slice(&TEXT.to_le_bytes());

    let data = &mut elf[120..176];
    data.fill(0);
    data[0..4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    data[4..8].copy_from_slice(&6u32.to_le_bytes()); // PF_R | PF_W
    data[8..16].copy_from_slice(&DATA_FILE.to_le_bytes());
    data[16..24].copy_from_slice(&(data_page + 0x88).to_le_bytes());
    data[32..40].copy_from_slice(&PAYLOAD.len().to_le_bytes());
    data[40..48].copy_from_slice(&data_memsz.to_le_bytes());
    data[48..56].copy_from_slice(&0x4000usize.to_le_bytes());
    elf[DATA_FILE..].copy_from_slice(PAYLOAD);
    elf
}

#[test]
fn static_exec_retains_virtual_addresses_permissions_and_bss() {
    let elf = two_segment_elf(DATA_PAGE, PAGE);
    let mut image = vec![0xa5; IMAGE_BYTES];
    let mut stack = vec![0x5a; STACK_BYTES];
    let start = prepare(&elf, "/musl/busybox", &["sh"], &mut image, &mut stack, PAGE).unwrap();

    assert_eq!(start.entry, TEXT + 0x100);
    let mapped = start.mapping.segments();
    assert_eq!(mapped.len(), 2);
    assert_eq!(
        (mapped[0].start, mapped[0].end, mapped[0].flags),
        (TEXT, TEXT + PAGE, 5)
    );
    assert_eq!(
        (mapped[1].start, mapped[1].end, mapped[1].flags),
        (DATA_PAGE, DATA_PAGE + 2 * PAGE, 6)
    );
    assert_eq!(start.mapping.used_bytes(), 3 * PAGE);
    assert_eq!(
        &image[mapped[0].offset..mapped[0].offset + PAGE],
        &elf[..PAGE]
    );
    let data = &image[mapped[1].offset..mapped[1].offset + 2 * PAGE];
    assert!(data[..0x88].iter().all(|&byte| byte == 0));
    assert_eq!(&data[0x88..0x88 + PAYLOAD.len()], PAYLOAD);
    assert!(data[0x88 + PAYLOAD.len()..].iter().all(|&byte| byte == 0));

    let words: Vec<_> = stack[start.sp - STACK_BASE..]
        .chunks_exact(8)
        .map(|word| usize::from_le_bytes(word.try_into().unwrap()))
        .collect();
    assert_eq!(words[0], 2);
    let aux: Vec<_> = words[5..]
        .chunks_exact(2)
        .take_while(|pair| pair[0] != 0)
        .collect();
    assert!(aux.contains(&[3, TEXT + 64].as_slice())); // AT_PHDR
    assert!(aux.contains(&[9, start.entry].as_slice())); // AT_ENTRY
}

#[test]
fn static_exec_rejects_reserved_or_oversized_segments_before_overwriting_old_image() {
    for (data_page, memsz) in [
        (STACK_BASE, PAGE),
        (0x0040_0000, PAGE),
        (DATA_PAGE, IMAGE_BYTES),
    ] {
        let elf = two_segment_elf(data_page, memsz);
        let mut image = vec![0x55; IMAGE_BYTES];
        let mut stack = vec![0xaa; STACK_BYTES];
        assert!(prepare(&elf, "/musl/busybox", &[], &mut image, &mut stack, PAGE).is_err());
        assert!(image.iter().all(|&byte| byte == 0x55));
        assert!(stack.iter().all(|&byte| byte == 0xaa));
    }
}

#[test]
fn rejects_elf_segment_extending_into_the_stack_guard() {
    let base = STACK_BASE - 4 * PAGE;
    let mut elf = pie_fixture_for(ElfAbi::LoongArch64);
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[24..32].copy_from_slice(&(base + 0x100).to_le_bytes());
    elf[56..58].copy_from_slice(&1u16.to_le_bytes()); // Only the header PT_LOAD.
    elf[80..88].copy_from_slice(&base.to_le_bytes());
    elf[104..112].copy_from_slice(&(3 * PAGE).to_le_bytes());
    let layout = linux_elf::parse_for(&elf, ElfAbi::LoongArch64, 0).unwrap();
    assert!(ImageMapping::from_elf(&layout, 0).is_ok());
    // Adding one byte makes the final page overlap the guard.
    elf[104..112].copy_from_slice(&(3 * PAGE + 1).to_le_bytes());
    let layout = linux_elf::parse_for(&elf, ElfAbi::LoongArch64, 0).unwrap();
    assert_eq!(
        ImageMapping::from_elf(&layout, 0).err(),
        Some("ELF load overlaps reserved LoongArch userspace")
    );
}

#[test]
fn static_tls_initializer_and_headers_are_visible_at_linked_addresses() {
    let mut elf = two_segment_elf(DATA_PAGE, PAGE);
    elf[56..58].copy_from_slice(&3u16.to_le_bytes());
    let tls = &mut elf[176..232];
    tls.fill(0);
    tls[..4].copy_from_slice(&7u32.to_le_bytes()); // PT_TLS
    tls[4..8].copy_from_slice(&4u32.to_le_bytes());
    tls[8..16].copy_from_slice(&DATA_FILE.to_le_bytes());
    tls[16..24].copy_from_slice(&(DATA_PAGE + 0x88).to_le_bytes());
    tls[32..40].copy_from_slice(&PAYLOAD.len().to_le_bytes());
    tls[40..48].copy_from_slice(&0x58u64.to_le_bytes()); // .tdata plus .tbss
    tls[48..56].copy_from_slice(&8u64.to_le_bytes());

    let mut image = vec![0xaa; IMAGE_BYTES];
    let mut stack = vec![0xaa; STACK_BYTES];
    let start = prepare(&elf, "/tls", &[], &mut image, &mut stack, PAGE).unwrap();
    let ranges = start.mapping.segments();
    let data = ranges[1].offset + DATA_PAGE + 0x88 - ranges[1].start;
    assert_eq!(&image[data..data + PAYLOAD.len()], PAYLOAD);
    assert_eq!(&image[176..232], &elf[176..232]);
    let words: Vec<_> = stack[start.sp - STACK_BASE..]
        .chunks_exact(8)
        .map(|word| usize::from_le_bytes(word.try_into().unwrap()))
        .collect();
    let aux: Vec<_> = words[4..]
        .chunks_exact(2)
        .take_while(|p| p[0] != 0)
        .collect();
    assert!(aux.contains(&[3, TEXT + 64].as_slice()));
    assert!(aux.contains(&[4, 56].as_slice()));
    assert!(aux.contains(&[5, 3].as_slice()));

    // The initialization bytes must correspond to the same readable PT_LOAD.
    elf[184..192].copy_from_slice(&(DATA_FILE - 8).to_le_bytes());
    assert_eq!(
        prepare(&elf, "/tls", &[], &mut image, &mut stack, PAGE).err(),
        Some("TLS initializer is not in readable load data")
    );
}

#[test]
fn packed_image_and_stack_have_disjoint_permission_slots() {
    let elf = two_segment_elf(DATA_PAGE, PAGE);
    let layout = linux_elf::parse_for(&elf, ElfAbi::LoongArch64, 0).unwrap();
    let map = ImageMapping::from_elf(&layout, 0).unwrap();
    assert_eq!(map.private_offset(TEXT), Some(0));
    assert_eq!(map.private_offset(TEXT + PAGE - 1), Some(PAGE - 1));
    assert_eq!(map.private_offset(TEXT + PAGE), None); // virtual hole
    assert_eq!(map.private_offset(DATA_PAGE), Some(PAGE));
    assert_eq!(map.private_offset(DATA_PAGE + PAGE), Some(2 * PAGE));
    assert_eq!(map.private_offset(DATA_PAGE + 2 * PAGE), None);
    assert_eq!(map.private_offset(STACK_BASE - 1), None);
    assert_eq!(map.private_offset(STACK_BASE), Some(IMAGE_BYTES));
    assert_eq!(
        map.private_offset(STACK_BASE + STACK_BYTES - 1),
        Some(IMAGE_BYTES + STACK_BYTES - 1)
    );
    assert_eq!(map.private_offset(STACK_BASE + STACK_BYTES), None);
}

#[test]
fn dynamic_loader_starts_with_main_auxv_and_preserves_lookup_errors() {
    let mut main = pie_fixture_for(ElfAbi::LoongArch64);
    main[512..520].copy_from_slice(&1u64.to_le_bytes()); // DT_NEEDED
    let mut loader = main.clone();
    loader[176..180].fill(0); // interpreters have no PT_INTERP
    let mut image = vec![0; IMAGE_BYTES];
    let mut stack = vec![0; STACK_BYTES];
    let program = Program::load(&main, |name| {
        assert_eq!(name, "/lib64/ld-linux-loongarch-lp64d.so.1");
        Ok(&loader)
    })
    .unwrap();
    let start = program
        .start("/main", &[], &mut image, &mut stack, PAGE)
        .unwrap();
    let ranges = start.mapping.segments();
    assert_eq!(ranges.len(), 2);
    assert!(ranges[1].start >= ranges[0].end);
    assert_eq!(start.entry, ranges[1].start + 0x100);
    let words: Vec<_> = stack[start.sp - STACK_BASE..]
        .chunks_exact(8)
        .map(|w| usize::from_le_bytes(w.try_into().unwrap()))
        .collect();
    let aux: Vec<_> = words[4..]
        .chunks_exact(2)
        .take_while(|w| w[0] != 0)
        .collect();
    assert!(aux.contains(&[3, ranges[0].start + 64].as_slice()));
    assert!(aux.contains(&[7, ranges[1].start].as_slice()));
    assert!(aux.contains(&[9, ranges[0].start + 0x100].as_slice()));
    assert_eq!(Program::load(&main, |_| Err(-2)).err(), Some(-2));
    assert_eq!(Program::load(&main, |_| Ok(&[0; 64])).err(), Some(-80));
}
