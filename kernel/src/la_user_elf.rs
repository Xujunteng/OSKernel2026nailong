//! Load a LoongArch disk executable into private user pages.
//! Reuses the ch5 disk ELF validator and Linux argc/argv/auxiliary-vector builder.
//! The platform backs an image region and a separate, non-executable stack.

#[path = "../../os/src/mm/linux_elf.rs"]
mod linux_elf;

// Early BASIC PIEs use scratch beyond p_memsz in their low image window.
#[cfg(not(feature = "la-suite"))]
const BASIC_IMAGE_BYTES: usize = 0x4000;
#[cfg(feature = "la-suite")]
const BASIC_IMAGE_BYTES: usize = 0x8000;

// The downward-growing process stack has its own backing and a guard page.
// Size it independently of the low PIE window, including for fork and exec.
#[cfg(not(feature = "la-suite"))]
pub const STACK_BYTES: usize = BASIC_IMAGE_BYTES;
#[cfg(feature = "la-suite")]
pub const STACK_BYTES: usize = 512 * 1024;
pub const IMAGE_BASE: usize = 0x10000;
pub const STACK_BASE: usize = 0x20000;
const STACK_GUARD: usize = STACK_BASE - PAGE;
const _: () = assert!(IMAGE_BASE + BASIC_IMAGE_BYTES <= STACK_GUARD);

// The suite has one bounded image store per process. Static executable segments
// are packed in RAM independently of their linked VAs and their virtual holes.
// The largest verified program/interpreter pair uses 1157 packed 4 KiB pages.
#[cfg(feature = "la-suite")]
pub const IMAGE_BYTES: usize = 5 << 20;
#[cfg(not(feature = "la-suite"))]
pub const IMAGE_BYTES: usize = BASIC_IMAGE_BYTES;
pub const VM_BASE: usize = 0x0040_0000;
#[cfg(feature = "la-suite")]
pub const VM_BYTES: usize = crate::linux_vm::ARENA_PAGES * PAGE;
#[cfg(not(feature = "la-suite"))]
pub const VM_BYTES: usize = 2 << 20;
// Preserve the original reserved hole for fixed-address ELF files. A fixed
// segment inside the optional extension caps this image's VM below that segment.
#[cfg(feature = "la-suite")]
const RESERVED_VM_BYTES: usize = 17 << 20;
#[cfg(not(feature = "la-suite"))]
const RESERVED_VM_BYTES: usize = VM_BYTES;
pub const MAX_IMAGE_SEGMENTS: usize = linux_elf::MAX_LOAD;
const PAGE: usize = 4096;

#[derive(Clone, Copy, Debug, Default)]
pub struct LoadRange {
    // Page-aligned virtual interval, backing offset and ELF PF_R/PF_W/PF_X.
    pub start: usize,
    pub end: usize,
    pub offset: usize,
    pub flags: u32,
    #[cfg(feature = "la-suite")]
    pub file_offset: usize,
    #[cfg(feature = "la-suite")]
    pub file_end: usize,
}

#[derive(Clone, Copy)]
pub struct ImageMapping {
    ranges: [LoadRange; MAX_IMAGE_SEGMENTS],
    count: usize,
    used: usize,
    pub stack_bytes: usize,
    #[cfg(feature = "la-suite")]
    pub executable_ranges: usize,
}

impl ImageMapping {
    pub const EMPTY: Self = Self {
        ranges: [LoadRange {
            start: 0,
            end: 0,
            offset: 0,
            flags: 0,
            #[cfg(feature = "la-suite")]
            file_offset: 0,
            #[cfg(feature = "la-suite")]
            file_end: 0,
        }; MAX_IMAGE_SEGMENTS],
        count: 0,
        used: 0,
        stack_bytes: STACK_BYTES,
        #[cfg(feature = "la-suite")]
        executable_ranges: 0,
    };

    // CURRENT_MAPPING is only a software view of the installed image.
    // Ranges outside count are private, never queried or copied to users.
    #[cfg(any(feature = "la-suite", test))]
    pub(crate) fn restore_from(&mut self, image: &Self) {
        self.ranges[..image.count].copy_from_slice(image.segments());
        self.count = image.count;
        self.used = image.used;
        self.stack_bytes = image.stack_bytes;
        #[cfg(feature = "la-suite")]
        {
            self.executable_ranges = image.executable_ranges;
        }
    }

    pub fn segments(&self) -> &[LoadRange] {
        &self.ranges[..self.count]
    }

    pub fn used_bytes(&self) -> usize {
        self.used
    }

    /// Byte offset in the packed private image followed by the user stack.
    pub fn private_offset(&self, va: usize) -> Option<usize> {
        if (STACK_BASE..STACK_BASE + self.stack_bytes).contains(&va) {
            return Some(IMAGE_BYTES + va - STACK_BASE);
        }
        self.segments()
            .iter()
            .find(|range| (range.start..range.end).contains(&va))
            .map(|range| range.offset + (va - range.start))
    }

    fn from_elf(layout: &linux_elf::Image, bias: usize) -> Result<Self, &'static str> {
        if layout.phdr == 0 {
            return Err("LoongArch ELF program headers are not mapped");
        }
        let mut mapping = Self::EMPTY;
        mapping.append(layout, bias)?;
        Ok(mapping)
    }

    // 把程序和解释器的装载段归入同一映像。先核对合计段数，
    // 再加各自的装载偏移并按页取整，不能直接用文件偏移代替用户虚拟地址。
    fn append(&mut self, layout: &linux_elf::Image, bias: usize) -> Result<(), &'static str> {
        if self.count + layout.count > MAX_IMAGE_SEGMENTS {
            return Err("too many combined LoongArch load segments");
        }
        for load in &layout.segments[..layout.count] {
            let va = bias + load.vaddr;
            let start = va & !(PAGE - 1);
            let mut end = (va + load.memsz).next_multiple_of(PAGE);
            if layout.self_contained_pie {
                // The small BASIC PIEs used the full image window, including
                // scratch space beyond p_memsz. Retain that mapping for them.
                if layout.count != 1
                    || load.vaddr != 0
                    || load.flags != 7
                    || load.memsz > BASIC_IMAGE_BYTES
                {
                    return Err("unsupported LoongArch first-case segment layout");
                }
                end = start + BASIC_IMAGE_BYTES;
            }
            // The suite installs its signal return code on the page after the stack.
            let stack_end =
                STACK_BASE + STACK_BYTES + usize::from(cfg!(feature = "la-suite")) * PAGE;
            if (start < stack_end && end > STACK_GUARD)
                || (start < VM_BASE + RESERVED_VM_BYTES && end > VM_BASE)
            {
                return Err("ELF load overlaps reserved LoongArch userspace");
            }
            let length = end - start;
            if length > IMAGE_BYTES - self.used {
                return Err("LoongArch ELF exceeds image backing");
            }
            self.ranges[self.count] = LoadRange {
                start,
                end,
                offset: self.used,
                flags: load.flags,
                #[cfg(feature = "la-suite")]
                file_offset: load.offset / PAGE * PAGE,
                #[cfg(feature = "la-suite")]
                file_end: if load.filesz == 0 {
                    start
                } else {
                    (va + load.filesz).next_multiple_of(PAGE)
                },
            };
            self.count += 1;
            self.used += length;
        }
        Ok(())
    }
}

/// Lowest page initialized by the ELF loader. In the suite, the rest of
/// the stack is logically zero until its first access.
pub(crate) fn initial_stack_offset(sp: usize) -> usize {
    if cfg!(feature = "la-suite") {
        (sp - STACK_BASE) & !(PAGE - 1)
    } else {
        0 // The single-program runner maps its entire stack eagerly.
    }
}

pub struct UserStart {
    pub entry: usize,
    pub sp: usize,
    pub mapping: ImageMapping,
}

struct Object<'a> {
    bytes: &'a [u8],
    layout: linux_elf::Image,
    bias: usize,
}

pub(crate) struct Program<'a> {
    main: Object<'a>,
    loader: Option<Object<'a>>,
}

#[cfg(not(feature = "la-suite"))]
pub fn prepare(
    elf: &[u8],
    path: &str,
    args: &[&str],
    image: &mut [u8],
    stack: &mut [u8],
    page_size: usize,
) -> Result<UserStart, &'static str> {
    let bias = if elf.get(16..18) == Some(&3u16.to_le_bytes()) {
        IMAGE_BASE
    } else {
        0
    };
    let layout = linux_elf::parse_for(elf, linux_elf::ElfAbi::LoongArch64, bias)?;
    Program {
        main: Object {
            bytes: elf,
            layout,
            bias,
        },
        loader: None,
    }
    .start(path, args, image, stack, page_size)
}

impl<'a> Program<'a> {
    #[cfg(any(feature = "la-suite", test))]
    pub(crate) fn load(
        elf: &'a [u8],
        read_interpreter: impl FnOnce(&str) -> Result<&'a [u8], isize>,
    ) -> Result<Self, isize> {
        let abi = linux_elf::ElfAbi::LoongArch64;
        let (layout, interp) =
            linux_elf::parse_program_for(elf, abi, VM_BASE + VM_BYTES).map_err(|_| -8isize)?; // ENOEXEC
        let bias = if layout.self_contained_pie {
            IMAGE_BASE
        } else {
            0
        };
        let loader = if let Some(name) = interp {
            let bytes = read_interpreter(name)?;
            // 在主程序和预留区确定之后再约束解释器的位置，防止两份映像选中重叠的地址范围。
            let minimum = layout.stack_bottom.max(VM_BASE + VM_BYTES);
            let ld = linux_elf::parse_interpreter_for(bytes, abi, minimum).map_err(|_| -80isize)?; // ELIBBAD
            Some(Object {
                bytes,
                layout: ld,
                bias: 0,
            })
        } else {
            None
        };
        Ok(Self {
            main: Object {
                bytes: elf,
                layout,
                bias,
            },
            loader,
        })
    }

    pub(crate) fn start(
        mut self,
        path: &str,
        args: &[&str],
        image: &mut [u8],
        stack: &mut [u8],
        page_size: usize,
    ) -> Result<UserStart, &'static str> {
        if image.len() != IMAGE_BYTES {
            return Err("wrong size for LoongArch user memory");
        }
        let start = self.prepare_stack(
            stack,
            STACK_BYTES,
            |layout| layout.initial_stack(path, args, STACK_BYTES, page_size),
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
        )?;
        // SAFETY: the full backing is exclusively borrowed and disjoint
        // from the parsed ELF. install_image initializes every mapped byte.
        unsafe { self.install_image(&start.mapping, image.as_mut_ptr(), [0..0, 0..0]) };
        Ok(start)
    }

    #[cfg(feature = "la-suite")]
    pub(crate) fn prepare_exec(
        mut self,
        path: &str,
        argv: &[&[u8]],
        envp: &[&[u8]],
        (stack_limit, ids): (usize, [usize; 4]),
        stack: &mut [u8],
    ) -> Result<(Self, UserStart), isize> {
        let bytes = stack_limit.min(STACK_BYTES);
        let start = self
            .prepare_stack(
                stack,
                bytes.next_multiple_of(PAGE),
                |layout| {
                    layout.initial_exec_stack(
                        path,
                        argv,
                        envp,
                        bytes,
                        crate::la::mm::PAGE_SIZE,
                        ids,
                    )
                },
                |initial, stack| {
                    let Ok(()) = initial.write_exec_strings(path, argv, envp, |va, bytes| {
                        let offset = va - STACK_BASE;
                        stack[offset..offset + bytes.len()].copy_from_slice(bytes);
                        Ok::<(), core::convert::Infallible>(())
                    });
                },
            )
            .map_err(|err| match err {
                "first-case stack overflow"
                | "too many initial stack entries"
                | "initial stack size overflow" => -7isize,
                "LoongArch ELF exceeds image backing" => -12,
                _ => -8,
            })?;
        Ok((self, start))
    }

    // 段的用户虚拟地址决定程序看到的位置，offset 决定映像缓冲中的位置。
    // 即使两个装载段在缓冲中紧邻，也不能把它们之间的虚拟空洞当作可访问页。
    /// # Safety
    /// The mapping must be the one just prepared for this program. The
    /// caller exclusively owns mapping.used_bytes() writable bytes at dst,
    /// disjoint from both ELF inputs. The pages may be uninitialized.
    /// A nonempty shared interval is one entire read-only PT_LOAD
    /// installed separately by the caller (main image or interpreter).
    pub(crate) unsafe fn install_image(
        &self,
        mapping: &ImageMapping,
        dst: *mut u8,
        shared: [core::ops::Range<usize>; 2],
    ) {
        // SAFETY: the caller reserved the validated packed extent.
        let image = unsafe {
            core::slice::from_raw_parts_mut(
                dst.cast::<core::mem::MaybeUninit<u8>>(),
                mapping.used_bytes(),
            )
        };
        let mut ranges = mapping.segments().iter();
        for object in core::iter::once(&self.main).chain(self.loader.as_ref()) {
            for load in &object.layout.segments[..object.layout.count] {
                let range = ranges.next().expect("validated image mapping");
                let end = range.offset + (range.end - range.start);
                if range.flags & 2 == 0 && shared.contains(&(range.offset..end)) {
                    continue;
                }
                install_segment(
                    &mut image[range.offset..end],
                    object.bias + load.vaddr - range.start,
                    &object.bytes[load.offset..load.offset + load.filesz],
                );
            }
        }
    }

    fn prepare_stack(
        &mut self,
        stack: &mut [u8],
        stack_bytes: usize,
        frame: impl FnOnce(&linux_elf::Image) -> Result<linux_elf::InitialStack, &'static str>,
        put_strings: impl FnOnce(&linux_elf::InitialStack, &mut [u8]),
    ) -> Result<UserStart, &'static str> {
        if stack.len() != STACK_BYTES {
            return Err("wrong size for LoongArch user memory");
        }
        let layout = &mut self.main.layout;
        let mut mapping = ImageMapping::from_elf(layout, self.main.bias)?;
        #[cfg(feature = "la-suite")]
        {
            mapping.executable_ranges = mapping.count;
        }
        mapping.stack_bytes = stack_bytes;
        layout.entry += self.main.bias;
        layout.phdr += self.main.bias;
        let entry = if let Some(ld) = &self.loader {
            mapping.append(&ld.layout, 0)?;
            layout.interpreter_base = ld.layout.interpreter_base;
            ld.layout.entry
        } else {
            layout.entry
        };
        layout.stack_bottom = STACK_BASE;
        let initial = frame(layout)?;
        #[cfg(feature = "la-suite")]
        let initial = initial.with_random(STACK_BASE, crate::la::entropy::exec_random()?)?;
        stack[initial_stack_offset(initial.sp)..stack_bytes].fill(0);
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
            entry,
            sp: initial.sp,
            mapping,
        })
    }
}

// Each PT_LOAD owns a separate packed range. Clear the prefix and
// BSS/page tail, including an entirely file-less mapping, exactly once.
fn install_segment(page: &mut [core::mem::MaybeUninit<u8>], prefix: usize, file: &[u8]) {
    let (head, rest) = page.split_at_mut(prefix);
    let (body, tail) = rest.split_at_mut(file.len());
    head.fill(core::mem::MaybeUninit::new(0));
    for (dst, &src) in body.iter_mut().zip(file) {
        dst.write(src);
    }
    tail.fill(core::mem::MaybeUninit::new(0));
}

#[cfg(test)]
mod tests {
    use super::*;
    use linux_elf::{ElfAbi, tests::pie_fixture_for};

    #[test]
    fn restoring_a_shorter_image_hides_old_segments_and_stack_pages() {
        let mut active = ImageMapping::EMPTY;
        let mut image = ImageMapping::EMPTY;
        for i in 0..2 {
            image.ranges[i] = LoadRange {
                start: PAGE * (i + 1),
                end: PAGE * (i + 2),
                offset: PAGE * i,
                flags: 4,
                #[cfg(feature = "la-suite")]
                file_offset: 0,
                #[cfg(feature = "la-suite")]
                file_end: 0,
            };
        }
        image.count = 2;
        image.used = 2 * PAGE;
        image.stack_bytes = 2 * PAGE;
        active.restore_from(&image);
        assert_eq!(active.private_offset(PAGE * 2 + 7), Some(PAGE + 7));
        assert_eq!(
            active.private_offset(STACK_BASE + PAGE),
            Some(IMAGE_BYTES + PAGE)
        );
        image.count = 1;
        image.used = PAGE;
        image.stack_bytes = PAGE;
        image.ranges[0].flags = 5;
        active.restore_from(&image);
        assert_eq!(active.used_bytes(), PAGE);
        assert_eq!(active.segments().len(), 1);
        assert_eq!(active.segments()[0].flags, 5);
        assert_eq!(active.private_offset(PAGE + 11), Some(11));
        assert_eq!(active.private_offset(2 * PAGE), None);
        assert_eq!(active.private_offset(STACK_BASE + PAGE), None);
        active.restore_from(&ImageMapping::EMPTY);
        assert!(active.segments().is_empty());
        assert_eq!(active.private_offset(PAGE), None);
        assert_eq!(active.used_bytes(), 0);
    }

    #[test]
    fn every_segment_replaces_old_data_without_touching_neighbours() {
        let data = [0x35u8; 257];
        for prefix in [0, 1, 8, 63] {
            for len in [0, 1, 63, 64, 65, 128, 257] {
                let mut backing = [core::mem::MaybeUninit::new(0xa5u8); 512];
                install_segment(&mut backing[64..448], prefix, &data[..len]);
                // SAFETY: the buffer was initialized before the call.
                let bytes = backing.map(|byte| unsafe { byte.assume_init() });
                assert_eq!(&bytes[..64], &[0xa5; 64]);
                assert!(bytes[64..64 + prefix].iter().all(|&b| b == 0));
                assert_eq!(&bytes[64 + prefix..64 + prefix + len], &data[..len]);
                assert!(bytes[64 + prefix + len..448].iter().all(|&b| b == 0));
                assert_eq!(&bytes[448..], &[0xa5; 64]);
            }
        }
    }

    #[test]
    fn shared_loader_segment_does_not_skip_the_private_program() {
        let bytes = pie_fixture_for(ElfAbi::LoongArch64);
        let object = |bias, flags| {
            let mut layout = linux_elf::parse_for(&bytes, ElfAbi::LoongArch64, IMAGE_BASE).unwrap();
            layout.self_contained_pie = false;
            layout.segments[0].flags = flags;
            Object {
                bytes: &bytes,
                layout,
                bias,
            }
        };
        let main = object(IMAGE_BASE, 6);
        let loader = object(IMAGE_BASE + PAGE * 2, 5);
        let mut mapping = ImageMapping::from_elf(&main.layout, main.bias).unwrap();
        mapping.append(&loader.layout, loader.bias).unwrap();
        let program = Program {
            main,
            loader: Some(loader),
        };
        let mut dst = [0xa5u8; IMAGE_BYTES];
        assert_eq!(mapping.used_bytes(), 2 * PAGE);
        // SAFETY: this private buffer covers both disjoint slots. The
        // loader's whole segment resides in a separate read-only image.
        unsafe { program.install_image(&mapping, dst.as_mut_ptr(), [0..PAGE, PAGE..2 * PAGE]) };
        assert_eq!(&dst[..PAGE], &bytes[..PAGE]);
        assert!(dst[PAGE..].iter().all(|&x| x == 0xa5));
        // An imprecise range is never enough to skip a complete segment.
        unsafe { program.install_image(&mapping, dst.as_mut_ptr(), [0..0, PAGE..2 * PAGE - 1]) };
        assert_eq!(&dst[PAGE..2 * PAGE], &bytes[..PAGE]);

        // Only two complete, read-only segments can skip both copies.
        let mut program = program;
        program.main.layout.segments[0].flags = 5;
        let mut mapping = ImageMapping::from_elf(&program.main.layout, program.main.bias).unwrap();
        let object = program.loader.as_ref().unwrap();
        mapping.append(&object.layout, object.bias).unwrap();
        dst.fill(0xa5);
        // SAFETY: both complete segments are backed separately.
        unsafe { program.install_image(&mapping, dst.as_mut_ptr(), [0..PAGE, PAGE..2 * PAGE]) };
        assert!(dst.iter().all(|&x| x == 0xa5));
    }

    #[test]
    fn loads_pie_and_builds_rebased_linux_stack() {
        let elf = pie_fixture_for(ElfAbi::LoongArch64);
        let mut image = [0xaa; IMAGE_BYTES];
        let mut stack = [0xaa; STACK_BYTES];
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
        let mut image = [0; IMAGE_BYTES];
        let mut stack = [0; STACK_BYTES];
        prepare(&elf, "/musl/basic/write", &[], &mut image, &mut stack, 4096).unwrap();
        image[IMAGE_BYTES - 1] = 0x42;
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
        assert_eq!(image[IMAGE_BYTES - 1], 0);
        assert_eq!(stack[0], 0);
        let argv0_slot = start.sp - STACK_BASE + 8;
        let argv0 = usize::from_le_bytes(stack[argv0_slot..argv0_slot + 8].try_into().unwrap());
        assert_eq!(&stack[argv0 - STACK_BASE..], b"/musl/basic/getpid\0");
    }

    #[test]
    fn rejects_wrong_arch_or_linker_work_before_touching_user_ram() {
        let mut image = [0xaa; IMAGE_BYTES];
        let mut stack = [0xcc; STACK_BYTES];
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

#[cfg(test)]
#[path = "la_user_elf_tests.rs"]
mod static_tests;
