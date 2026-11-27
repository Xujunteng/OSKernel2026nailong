//! Load one of the audited LoongArch disk programs into private user pages.
//! Reuses the ch5 disk ELF validator and Linux argc/argv/auxiliary-vector builder.
//! The platform backs an image region and a separate, non-executable stack.

#[path = "../../os/src/mm/linux_elf.rs"]
mod linux_elf;

#[cfg(not(feature = "la-suite"))]
pub const USER_REGION_BYTES: usize = 0x4000;
// The historical BASIC clone ELF has a single 0x48d0-byte PT_LOAD.
// Keep the larger private suite image and stack in disjoint virtual ranges.
#[cfg(feature = "la-suite")]
pub const USER_REGION_BYTES: usize = 0x8000;
pub const IMAGE_BASE: usize = 0x10000;
pub const STACK_BASE: usize = 0x20000;
const _: () = assert!(IMAGE_BASE + USER_REGION_BYTES <= STACK_BASE);

pub struct UserStart {
    pub entry: usize,
    pub sp: usize,
}

/// Populate the private RAM that the platform will map at IMAGE_BASE and STACK_BASE.
/// Validation precedes any writes. This mode deliberately accepts the single RWE
/// PT_LOAD layout of the audited self-contained PIE, with no dynamic linker work.
pub fn prepare(
    elf: &[u8],
    path: &str,
    args: &[&str],
    image: &mut [u8],
    stack: &mut [u8],
    page_size: usize,
) -> Result<UserStart, &'static str> {
    prepare_image(
        elf,
        image,
        stack,
        |layout| layout.initial_stack(path, args, USER_REGION_BYTES, page_size),
        |initial, stack| {
            debug_assert_eq!(initial.arg_address, initial.words[1]);
            for (index, arg) in core::iter::once(path)
                .chain(args.iter().copied())
                .enumerate()
            {
                let offset = initial.words[index + 1] - STACK_BASE;
                stack[offset..offset + arg.len()].copy_from_slice(arg.as_bytes());
            }
        },
    )
}

/// execve preserves argv[0] exactly as supplied by the old image. AT_EXECFN
/// points to the separate pathname, and environment entries follow argv.
#[cfg(feature = "la-suite")]
pub(super) fn prepare_exec(
    elf: &[u8],
    path: &str,
    argv: &[&[u8]],
    envp: &[&[u8]],
    image: &mut [u8],
    stack: &mut [u8],
) -> Result<UserStart, &'static str> {
    prepare_image(
        elf,
        image,
        stack,
        |layout| {
            layout.initial_exec_stack(
                path,
                argv,
                envp,
                USER_REGION_BYTES,
                crate::la::mm::PAGE_SIZE,
            )
        },
        |initial, stack| {
            // initial_exec_stack already bounded every address to this stack.
            let Ok(()) = initial.write_exec_strings(path, argv, envp, |va, bytes| {
                let offset = va - STACK_BASE;
                stack[offset..offset + bytes.len()].copy_from_slice(bytes);
                Ok::<(), core::convert::Infallible>(())
            });
        },
    )
}

fn prepare_image(
    elf: &[u8],
    image: &mut [u8],
    stack: &mut [u8],
    frame: impl FnOnce(&linux_elf::Image) -> Result<linux_elf::InitialStack, &'static str>,
    put_strings: impl FnOnce(&linux_elf::InitialStack, &mut [u8]),
) -> Result<UserStart, &'static str> {
    if image.len() != USER_REGION_BYTES || stack.len() != USER_REGION_BYTES {
        return Err("wrong size for LoongArch user memory");
    }
    let mut layout = linux_elf::parse_for(elf, linux_elf::ElfAbi::LoongArch64, IMAGE_BASE)?;
    if !layout.self_contained_pie || layout.count != 1 || layout.phdr == 0 {
        return Err(
            "expected a self-contained PIE with one load segment and mapped program headers",
        );
    }
    let load = layout.segments[0];
    if load.vaddr != 0 || load.flags != 7 || load.memsz > image.len() {
        return Err("unsupported LoongArch first-case segment layout");
    }

    // parse_for bounds entry and phdr to file-backed PT_LOAD data. These
    // addresses in AT_ENTRY and AT_PHDR must include our nonzero load bias.
    layout.entry += IMAGE_BASE;
    layout.phdr += IMAGE_BASE;
    layout.stack_bottom = STACK_BASE;
    let initial = frame(&layout)?;

    image.fill(0);
    image[..load.filesz].copy_from_slice(&elf[load.offset..load.offset + load.filesz]);
    stack.fill(0);
    put_strings(&initial, stack);
    let offset = initial.sp - STACK_BASE;
    for (dst, word) in stack[offset..]
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(&initial.words[..initial.count])
    {
        dst.copy_from_slice(&word.to_le_bytes());
    }
    Ok(UserStart {
        entry: layout.entry,
        sp: initial.sp,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use linux_elf::{ElfAbi, tests::pie_fixture_for};

    #[test]
    fn loads_pie_and_builds_rebased_linux_stack() {
        let elf = pie_fixture_for(ElfAbi::LoongArch64);
        let mut image = [0xaa; USER_REGION_BYTES];
        let mut stack = [0xaa; USER_REGION_BYTES];
        let start = prepare(&elf, "/musl/basic/write", &[], &mut image, &mut stack, 4096).unwrap();
        assert_eq!(start.entry, IMAGE_BASE + 0x100);
        assert_eq!(&image[..elf.len()], &elf[..]);
        assert!(image[elf.len()..].iter().all(|&b| b == 0));
        assert_eq!(start.sp % 16, 0);

        let words: Vec<_> = stack[start.sp - STACK_BASE..]
            .as_chunks::<8>()
            .0
            .iter()
            .copied()
            .map(usize::from_le_bytes)
            .collect();
        assert_eq!(words[0], 1);
        assert_eq!(&words[2..4], &[0, 0]); // argv terminator and empty envp
        assert_eq!(&stack[words[1] - STACK_BASE..], b"/musl/basic/write\0");
        let pairs = words[4..].as_chunks::<2>().0;
        let end = pairs.iter().position(|item| *item == [0, 0]).unwrap();
        let auxv = &pairs[..end];
        assert!(auxv.contains(&[3, IMAGE_BASE + 64])); // AT_PHDR
        assert!(auxv.contains(&[6, 4096])); // AT_PAGESZ comes from translation, not p_align.
        assert!(auxv.contains(&[9, start.entry])); // AT_ENTRY
    }

    #[test]
    fn next_program_gets_clean_pages_and_its_own_argv0() {
        let elf = pie_fixture_for(ElfAbi::LoongArch64);
        let mut image = [0; USER_REGION_BYTES];
        let mut stack = [0; USER_REGION_BYTES];
        prepare(&elf, "/musl/basic/write", &[], &mut image, &mut stack, 4096).unwrap();
        image[USER_REGION_BYTES - 1] = 0x42;
        stack[0] = 0x42;

        let start = prepare(
            &elf,
            "/musl/basic/getpid",
            &[],
            &mut image,
            &mut stack,
            4096,
        )
        .unwrap();
        assert_eq!(image[USER_REGION_BYTES - 1], 0);
        assert_eq!(stack[0], 0);
        let argv0_slot = start.sp - STACK_BASE + 8;
        let argv0 = usize::from_le_bytes(stack[argv0_slot..argv0_slot + 8].try_into().unwrap());
        assert_eq!(&stack[argv0 - STACK_BASE..], b"/musl/basic/getpid\0");
    }

    #[test]
    fn rejects_wrong_arch_or_linker_work_before_touching_user_ram() {
        let mut image = [0xaa; USER_REGION_BYTES];
        let mut stack = [0xcc; USER_REGION_BYTES];
        for input in [pie_fixture_for(ElfAbi::Riscv64), {
            let mut elf = pie_fixture_for(ElfAbi::LoongArch64);
            elf[512..520].copy_from_slice(&1u64.to_le_bytes()); // DT_NEEDED
            elf
        }] {
            assert!(
                prepare(
                    &input,
                    "/musl/basic/write",
                    &[],
                    &mut image,
                    &mut stack,
                    4096
                )
                .is_err()
            );
            assert!(image.iter().all(|&b| b == 0xaa));
            assert!(stack.iter().all(|&b| b == 0xcc));
        }
    }
}
