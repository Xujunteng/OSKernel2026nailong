//! Shared checked ELF64 and initial-stack logic for the opt-in disk cases.
//! The RISC-V and LoongArch ABIs accept different toolchain markers and flags.
//! A static executable can initialize TLS from its mapped template.
//! For an interpreted exec, relocation and symbol lookup run in the user ELF interpreter.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ElfAbi {
    Riscv64,
    LoongArch64,
}

impl ElfAbi {
    fn from_machine(machine: u16) -> Result<Self, &'static str> {
        match machine {
            243 => Ok(Self::Riscv64),
            258 => Ok(Self::LoongArch64),
            _ => Err("unsupported ELF machine"),
        }
    }

    fn load_alignment(self) -> usize {
        match self {
            Self::Riscv64 => 4096,
            Self::LoongArch64 => 16384,
        }
    }

    fn interpreter(self) -> &'static [u8] {
        match self {
            Self::Riscv64 => b"/lib/ld-linux-riscv64-lp64d.so.1\0",
            Self::LoongArch64 => b"/lib64/ld-linux-loongarch-lp64d.so.1\0",
        }
    }

    fn pie_flags(self) -> usize {
        match self {
            Self::Riscv64 => 0x0800_0001,     // DF_1_PIE | DF_1_NOW
            Self::LoongArch64 => 0x0800_0000, // DF_1_PIE
        }
    }
}
/// The disk-suite main stack reserves virtual space; untouched pages share a zero frame.
pub(crate) const RV_DISK_STACK_SIZE: usize = 512 * 1024;
// The supervisor starts a fresh disk-suite process as root.
pub(crate) const SUITE_UID: usize = 0;
pub(crate) const SUITE_GID: usize = 0;
const USER_LIMIT: usize = 1usize << 38;
const MAX_PH: usize = 32;
pub(crate) const MAX_LOAD: usize = 16;
const MAX_MAPPED: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Segment {
    pub(crate) offset: usize,
    pub(crate) vaddr: usize,
    pub(crate) filesz: usize,
    pub(crate) memsz: usize,
    pub(crate) flags: u32,
}

#[derive(Debug)]
pub(crate) struct Image {
    abi: ElfAbi,
    flags: u32,
    pub(crate) entry: usize,
    pub(crate) segments: [Segment; MAX_LOAD],
    pub(crate) count: usize,
    pub(crate) stack_bottom: usize,
    pub(crate) phdr: usize,
    pub(crate) phnum: usize,
    pub(crate) self_contained_pie: bool,
    pub(crate) interpreter_base: usize,
}

const STACK_WORDS: usize = 64;
// AT_RANDOM adds one auxv pair and two words of random data after AT_NULL.
const RANDOM_WORDS: usize = 4;

pub(crate) struct InitialStack {
    pub(crate) sp: usize,
    pub(crate) arg_address: usize,
    pub(crate) words: [usize; STACK_WORDS + RANDOM_WORDS],
    pub(crate) count: usize,
}

impl Image {
    /// The auxiliary vector describes the kernel's runtime page size.
    /// ELF segment alignment is checked separately during parsing.
    pub(crate) fn initial_stack(
        &self,
        argv0: &str,
        args: &[&str],
        size: usize,
        runtime_page_size: usize,
    ) -> Result<InitialStack, &'static str> {
        if argv0.is_empty() || argv0.len() > 255 || argv0.as_bytes().contains(&0) || size < 1024 {
            return Err("invalid first-case argv or stack size");
        }
        if args.len() > 32
            || args
                .iter()
                .any(|arg| arg.len() > 4095 || arg.as_bytes().contains(&0))
        {
            return Err("too many or invalid Linux arguments");
        }
        let strings = core::iter::once(argv0.as_bytes()).chain(args.iter().map(|s| s.as_bytes()));
        self.stack_for(
            strings,
            &[],
            None,
            size,
            runtime_page_size,
            [SUITE_UID, SUITE_UID, SUITE_GID, SUITE_GID],
        )
    }

    /// Stage a Linux stack with the caller's argv (including argv[0]), envp,
    /// and an independent AT_EXECFN. Some boot-only profiles use initial_stack.
    #[allow(dead_code)]
    pub(crate) fn initial_exec_stack(
        &self,
        path: &str,
        argv: &[&[u8]],
        envp: &[&[u8]],
        size: usize,
        page_size: usize,
        ids: [usize; 4],
    ) -> Result<InitialStack, &'static str> {
        let argv = exec_argv(argv);
        self.stack_for(
            argv.iter().copied(),
            envp,
            Some(path.as_bytes()),
            size,
            page_size,
            ids,
        )
    }

    fn stack_for<'a>(
        &self,
        argv: impl Iterator<Item = &'a [u8]> + Clone,
        envp: &[&'a [u8]],
        path: Option<&'a [u8]>,
        size: usize,
        runtime_page_size: usize,
        [uid, euid, gid, egid]: [usize; 4],
    ) -> Result<InitialStack, &'static str> {
        let top = self
            .stack_bottom
            .checked_add(size)
            .filter(|top| *top < USER_LIMIT)
            .ok_or("first-case stack address overflow")?;
        let argc = argv.clone().count();
        let slots = argc + envp.len() + 3;
        let aux_words = 20 + if self.phdr != 0 { 6 } else { 0 };
        if slots + aux_words > STACK_WORDS {
            return Err("too many initial stack entries");
        }
        let length = argv
            .clone()
            .chain(envp.iter().copied())
            .chain(path)
            .try_fold(0usize, |sum, item| {
                sum.checked_add(item.len())?.checked_add(1)
            })
            .ok_or("initial stack size overflow")?;
        if length > size {
            return Err("first-case stack overflow");
        }
        let arg_address = top - length;
        let mut stack = InitialStack {
            sp: 0,
            arg_address,
            words: [0; STACK_WORDS + RANDOM_WORDS],
            count: slots,
        };
        stack.words[0] = argc;
        let mut address = arg_address;
        for (index, arg) in argv.enumerate() {
            stack.words[index + 1] = address;
            address += arg.len() + 1;
        }
        for (index, var) in envp.iter().enumerate() {
            stack.words[argc + 2 + index] = address;
            address += var.len() + 1;
        }
        let execfn = if path.is_some() { address } else { arg_address };
        if self.phdr != 0 {
            stack.words[stack.count..stack.count + 6]
                .copy_from_slice(&[3, self.phdr, 4, 56, 5, self.phnum]);
            stack.count += 6;
        }
        // 动态执行时，AT_BASE（7）标识解释器基址，AT_ENTRY（9）仍指向主程序。
        // 解释器完成重定位后依靠后者移交控制，不能在这里填入首次进入用户态的 PC。
        let aux = [
            6,
            runtime_page_size,
            7,
            self.interpreter_base,
            9,
            self.entry,
            11,
            uid,
            12,
            euid,
            13,
            gid,
            14,
            egid,
            23,
            usize::from(uid != euid || gid != egid),
            31,
            execfn,
            0,
            0,
        ];
        stack.words[stack.count..stack.count + aux.len()].copy_from_slice(&aux);
        stack.count += aux.len();
        stack.sp = arg_address
            .checked_sub(stack.count * 8)
            .ok_or("first-case stack overflow")?
            & !15;
        if stack.sp < self.stack_bottom {
            return Err("first-case stack overflow");
        }
        Ok(stack)
    }
}

// Linux supplies an empty argv[0] when execve is called with argv == NULL
// or with an empty pointer vector.
fn exec_argv<'a>(argv: &'a [&'a [u8]]) -> &'a [&'a [u8]] {
    if argv.is_empty() { &[b""] } else { argv }
}

impl InitialStack {
    /// Insert AT_RANDOM before AT_NULL, keeping argv, envp and all strings at
    /// their original addresses. The kernel writes the payload with the words.
    #[allow(dead_code)] // Boot-only profiles use the plain stack.
    pub(crate) fn with_random(
        mut self,
        bottom: usize,
        random: Option<[u8; 16]>,
    ) -> Result<Self, &'static str> {
        if let Some(bytes) = random {
            self.sp = self
                .sp
                .checked_sub(RANDOM_WORDS * 8)
                .filter(|sp| *sp >= bottom)
                .ok_or("first-case stack overflow")?;
            let payload = self.count + 2;
            let address = self.sp + payload * 8;
            self.words[self.count - 2..payload].copy_from_slice(&[25, address, 0, 0]);
            for (i, chunk) in bytes.as_chunks::<8>().0.iter().enumerate() {
                self.words[payload + i] = usize::from_le_bytes(*chunk);
            }
            self.count += RANDOM_WORDS;
        }
        Ok(self)
    }

    #[allow(dead_code)] // Boot-only profiles use their existing string copier.
    pub(crate) fn write_exec_strings<E>(
        &self,
        path: &str,
        argv: &[&[u8]],
        envp: &[&[u8]],
        mut write: impl FnMut(usize, &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut addr = self.arg_address;
        for bytes in exec_argv(argv)
            .iter()
            .chain(envp)
            .copied()
            .chain(core::iter::once(path.as_bytes()))
        {
            write(addr, bytes)?;
            addr += bytes.len();
            write(addr, &[0])?;
            addr += 1;
        }
        Ok(())
    }
}

fn bytes<const N: usize>(input: &[u8], offset: usize) -> Result<[u8; N], &'static str> {
    input
        .get(offset..offset.checked_add(N).ok_or("ELF offset overflow")?)
        .ok_or("ELF truncated")?
        .try_into()
        .map_err(|_| "ELF truncated")
}
fn u16_at(input: &[u8], offset: usize) -> Result<u16, &'static str> {
    Ok(u16::from_le_bytes(bytes(input, offset)?))
}
fn u32_at(input: &[u8], offset: usize) -> Result<u32, &'static str> {
    Ok(u32::from_le_bytes(bytes(input, offset)?))
}
fn word(input: &[u8], offset: usize) -> Result<usize, &'static str> {
    usize::try_from(u64::from_le_bytes(bytes(input, offset)?)).map_err(|_| "ELF integer too large")
}
fn page_end(end: usize, page: usize) -> Result<usize, &'static str> {
    Ok(end.checked_add(page - 1).ok_or("ELF address overflow")? & !(page - 1))
}

#[cfg(any(not(target_arch = "loongarch64"), test))]
pub(crate) fn parse(input: &[u8]) -> Result<Image, &'static str> {
    parse_for(input, ElfAbi::Riscv64, 0)
}

/// Validate all externally supplied fields before allocating or mapping memory.
/// Segment/entry addresses in the result are still relative to the load bias.
#[cfg_attr(target_arch = "loongarch64", allow(dead_code))] // Used by standalone LoongArch profiles.
pub(crate) fn parse_for(
    input: &[u8],
    expected: ElfAbi,
    bias: usize,
) -> Result<Image, &'static str> {
    decode(input, expected, bias, Role::Standalone).map(|(image, _)| image)
}

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Standalone,
    Program,
    Interpreter,
}

#[allow(dead_code)] // Standalone/first-case builds do not run a dynamic ELF interpreter.
pub(crate) fn parse_program(input: &[u8]) -> Result<(Image, Option<&str>), &'static str> {
    parse_program_for(input, ElfAbi::Riscv64, 0x1_0000)
}

#[allow(dead_code)]
pub(crate) fn parse_program_for(
    input: &[u8],
    abi: ElfAbi,
    pie_base: usize,
) -> Result<(Image, Option<&str>), &'static str> {
    decode(input, abi, pie_base, Role::Program)
}

/// Place the ELF interpreter above the complete main program. The caller
/// then places the stack, guard pages and brk/mmap arena above both images.
#[allow(dead_code)]
pub(crate) fn parse_interpreter(input: &[u8], program: &Image) -> Result<Image, &'static str> {
    const EF_RISCV_FLOAT_ABI: u32 = 6;
    let ld = parse_interpreter_for(input, ElfAbi::Riscv64, program.stack_bottom)?;
    if (ld.flags ^ program.flags) & EF_RISCV_FLOAT_ABI != 0 {
        return Err("RISC-V interpreter floating-point ABI mismatch");
    }
    Ok(ld)
}

#[allow(dead_code)]
pub(crate) fn parse_interpreter_for(
    input: &[u8],
    abi: ElfAbi,
    minimum: usize,
) -> Result<Image, &'static str> {
    decode(input, abi, minimum, Role::Interpreter).map(|(image, _)| image)
}

fn decode(
    input: &[u8],
    expected: ElfAbi,
    bias: usize,
    role: Role,
) -> Result<(Image, Option<&str>), &'static str> {
    if input.len() < 64 || input.get(..7) != Some(&b"\x7fELF\x02\x01\x01"[..]) {
        return Err("expected ELF64 little-endian version 1");
    }
    if !matches!(input[7], 0 | 3) || input[8] != 0 {
        return Err("unsupported ELF OS ABI");
    }
    let elf_type = u16_at(input, 16)?;
    let abi = ElfAbi::from_machine(u16_at(input, 18)?)?;
    if abi != expected || !matches!(elf_type, 2 | 3) || u32_at(input, 20)? != 1 {
        return Err("invalid ELF machine, type or version");
    }
    let page = abi.load_alignment();
    let mut alignment = page;
    let mut tls_header = None;
    let mut interpreter = None;
    let mut dynamic = None;
    if u16_at(input, 52)? != 64 || u16_at(input, 54)? != 56 {
        return Err("invalid ELF header size");
    }
    let flags = u32_at(input, 48)?;
    match abi {
        ElfAbi::Riscv64 if flags & !7 != 0 => return Err("unsupported RISC-V ELF flags"),
        ElfAbi::LoongArch64 if flags != 0x43 => return Err("expected LoongArch LP64D object v1"),
        _ => {}
    }
    let phoff = word(input, 32)?;
    let phnum = usize::from(u16_at(input, 56)?);
    if phnum == 0 || phnum > MAX_PH {
        return Err("unsupported program header count");
    }
    let phend = phoff
        .checked_add(phnum * 56)
        .ok_or("ELF program header overflow")?;
    if phoff < 64 || phend > input.len() {
        return Err("truncated program header table");
    }
    let entry = word(input, 24)?;
    let mut image = Image {
        abi,
        flags,
        entry,
        segments: [Segment::default(); MAX_LOAD],
        count: 0,
        stack_bottom: 0,
        phdr: 0,
        phnum,
        self_contained_pie: false,
        interpreter_base: 0,
    };
    let mut total = 0usize;
    let mut highest = 0usize;
    let mut executable_entry = false;
    for i in 0..phnum {
        let p = phoff + i * 56;
        let kind = u32_at(input, p)?;
        if kind == 7 {
            if tls_header.replace(p).is_some() {
                return Err("duplicate PT_TLS");
            }
            continue;
        }
        if kind == 2 || kind == 3 {
            let offset = word(input, p + 8)?;
            let size = word(input, p + 32)?;
            let end = offset.checked_add(size).ok_or("ELF metadata overflow")?;
            if size == 0 || end > input.len() {
                return Err("ELF metadata out of bounds");
            }
            if kind == 2 {
                if dynamic
                    .replace((offset, word(input, p + 16)?, size))
                    .is_some()
                {
                    return Err("duplicate PT_DYNAMIC");
                }
            } else if interpreter.replace((offset, size)).is_some() {
                return Err("duplicate PT_INTERP");
            }
        }
        if kind != 1 {
            continue;
        }
        if image.count == MAX_LOAD {
            return Err("too many load segments");
        }
        let seg = Segment {
            flags: u32_at(input, p + 4)?,
            offset: word(input, p + 8)?,
            vaddr: word(input, p + 16)?,
            filesz: word(input, p + 32)?,
            memsz: word(input, p + 40)?,
        };
        let align = word(input, p + 48)?;
        let file_end = seg
            .offset
            .checked_add(seg.filesz)
            .ok_or("ELF file range overflow")?;
        let end = seg
            .vaddr
            .checked_add(seg.memsz)
            .ok_or("ELF address overflow")?;
        if seg.filesz > seg.memsz || file_end > input.len() {
            return Err("ELF load data out of bounds");
        }
        if seg.memsz == 0 {
            if seg.filesz != 0 {
                return Err("invalid empty load segment");
            }
            continue;
        }
        if (seg.vaddr < page && elf_type == 2) || end >= USER_LIMIT {
            return Err("ELF load range outside low user addresses");
        }
        if (align > 1
            && (!align.is_power_of_two()
                || (role == Role::Standalone && !bias.is_multiple_of(align))
                || seg.vaddr % align != seg.offset % align))
            || seg.vaddr % page != seg.offset % page
        {
            return Err("ELF load alignment mismatch");
        }
        if seg.flags & !7 != 0 || seg.flags & 5 == 0 || (seg.flags & 2 != 0 && seg.flags & 4 == 0) {
            return Err("unsupported ELF load permissions");
        }
        alignment = alignment.max(align);
        let start_page = seg.vaddr & !(page - 1);
        let end_page = page_end(end, page)?;
        for other in &image.segments[..image.count] {
            let other_start = other.vaddr & !(page - 1);
            let other_end = page_end(other.vaddr + other.memsz, page)?;
            if start_page < other_end && other_start < end_page {
                return Err("overlapping ELF load pages unsupported");
            }
        }
        total = total
            .checked_add(end_page - start_page)
            .ok_or("ELF memory size overflow")?;
        if total > MAX_MAPPED {
            return Err("ELF exceeds first-case memory limit");
        }
        highest = highest.max(end_page);
        // 入口必须指向可执行段中实际来自文件的字节。用 filesz 检查上界，
        // 如果改用 memsz，段尾只靠补零形成的区域也会被当成程序入口。
        executable_entry |= seg.flags & 1 != 0
            && entry >= seg.vaddr
            && entry < seg.vaddr + seg.filesz
            && entry.is_multiple_of(match abi {
                ElfAbi::Riscv64 => 2,
                ElfAbi::LoongArch64 => 4,
            });
        if seg.flags & 4 != 0 && phoff >= seg.offset && phend <= file_end {
            image.phdr = seg.vaddr + (phoff - seg.offset);
        }
        image.segments[image.count] = seg;
        image.count += 1;
    }
    if !executable_entry || image.count == 0 {
        return Err("entry is not in executable load data");
    }
    let self_contained = elf_type == 3
        && role != Role::Interpreter
        && tls_header.is_none()
        && verify_self_contained_pie(input, &image, dynamic, interpreter).is_ok();
    image.self_contained_pie = self_contained;
    let path = match (role, interpreter) {
        (Role::Program, Some((offset, size))) if !self_contained => {
            let path = input[offset..offset + size]
                .strip_suffix(&[0])
                .filter(|p| !p.is_empty() && p.len() < 4096 && !p.contains(&0))
                .and_then(|p| core::str::from_utf8(p).ok())
                .ok_or("invalid ELF interpreter path")?;
            if image.phdr == 0 {
                return Err("interpreted program needs readable mapped headers");
            }
            Some(path)
        }
        (Role::Interpreter, None) if elf_type == 3 => None,
        (Role::Interpreter, _) => return Err("expected an ET_DYN interpreter without PT_INTERP"),
        _ if self_contained || (elf_type == 2 && dynamic.is_none() && interpreter.is_none()) => {
            None
        }
        _ => return Err("ELF requires a dynamic interpreter"),
    };
    if let Some((offset, address, size)) =
        dynamic.filter(|_| path.is_some() || role == Role::Interpreter)
        && (!size.is_multiple_of(16)
            || file_range(&image, address, size)? != offset
            || !input[offset..offset + size]
                .as_chunks::<16>()
                .0
                .iter()
                .any(|tag| tag[..8] == [0; 8]))
    {
        return Err("invalid PT_DYNAMIC mapping or terminator");
    }
    if let Some(header) = tls_header {
        validate_tls(input, header, &image, phoff, phend - phoff)?;
    }
    // A dynamic PIE must not occupy page zero. The interpreter is separately
    // relocated, using a bias satisfying every PT_LOAD alignment.
    let relocate = if role == Role::Interpreter || (elf_type == 3 && path.is_some()) {
        bias
    } else {
        0
    };
    if relocate != 0 {
        let base = page_end(relocate, alignment)?;
        highest = highest
            .checked_add(base)
            .filter(|end| *end < USER_LIMIT)
            .ok_or("relocated ELF exceeds user address space")?;
        for seg in &mut image.segments[..image.count] {
            seg.vaddr += base;
        }
        image.entry += base;
        if image.phdr != 0 {
            image.phdr += base;
        }
        if role == Role::Interpreter {
            image.interpreter_base = base;
        }
    }
    // Leave the page immediately after the last load segment unmapped.
    image.stack_bottom = highest.checked_add(page).ok_or("ELF stack overflow")?;
    let stack_reserve = match abi {
        ElfAbi::Riscv64 => RV_DISK_STACK_SIZE,
        // LA validates its actual stack at a separate fixed virtual address.
        ElfAbi::LoongArch64 => 8192,
    };
    if image
        .stack_bottom
        .checked_add(stack_reserve)
        .ok_or("ELF stack overflow")?
        >= USER_LIMIT
    {
        return Err("ELF leaves no user stack space");
    }
    Ok((image, path))
}

// TLS 模板既有文件范围，也有进程中的虚拟地址范围。验证时应把初始化
// 字节和额外零填充区分开，不能把整段内存长度都算作文件中可读取的内容。
/// The startup runtime discovers PT_TLS through AT_PHDR. It allocates its own
/// thread block, copies the initializer, zeroes the tail and installs tp.
fn validate_tls(
    input: &[u8],
    header: usize,
    image: &Image,
    phoff: usize,
    phsize: usize,
) -> Result<(), &'static str> {
    let offset = word(input, header + 8)?;
    let vaddr = word(input, header + 16)?;
    let filesz = word(input, header + 32)?;
    let memsz = word(input, header + 40)?;
    let align = word(input, header + 48)?;
    if u32_at(input, header + 4)? != 4 || filesz > memsz || memsz > MAX_MAPPED {
        return Err("invalid TLS template");
    }
    if offset
        .checked_add(filesz)
        .is_none_or(|end| end > input.len())
        || vaddr.checked_add(memsz).is_none_or(|end| end > USER_LIMIT)
    {
        return Err("TLS template out of bounds");
    }
    if align > 1 && (!align.is_power_of_two() || vaddr % align != offset % align) {
        return Err("invalid TLS alignment");
    }
    // Only the initialized prefix is read from the image. In particular, a
    // pure .tbss template needs no file-backed memory at its p_vaddr.
    let readable_at = |va: usize, len, file_offset| {
        image.segments[..image.count].iter().any(|s| {
            s.flags & 4 != 0
                && va >= s.vaddr
                && va + len <= s.vaddr + s.filesz
                && s.offset + (va - s.vaddr) == file_offset
        })
    };
    if image.phdr == 0 || !readable_at(image.phdr, phsize, phoff) {
        return Err("TLS requires readable mapped program headers");
    }
    if filesz != 0 && !readable_at(vaddr, filesz, offset) {
        return Err("TLS initializer is not in readable load data");
    }
    Ok(())
}

// Resolve metadata through the validated file-backed PT_LOAD ranges.
fn file_range(image: &Image, address: usize, length: usize) -> Result<usize, &'static str> {
    let end = address
        .checked_add(length)
        .ok_or("PIE metadata address overflow")?;
    for segment in &image.segments[..image.count] {
        if address >= segment.vaddr && end <= segment.vaddr + segment.filesz {
            return Ok(segment.offset + (address - segment.vaddr));
        }
    }
    Err("PIE metadata is not file-backed load data")
}

fn verify_self_contained_pie(
    input: &[u8],
    image: &Image,
    dynamic: Option<(usize, usize, usize)>,
    interpreter: Option<(usize, usize)>,
) -> Result<(), &'static str> {
    let (interp, size) =
        interpreter.ok_or("PIE requires the audited toolchain interpreter marker")?;
    if input.get(interp..interp + size) != Some(image.abi.interpreter()) {
        return Err("unsupported PIE interpreter marker");
    }
    let (offset, address, size) = dynamic.ok_or("PIE has no dynamic metadata")?;
    if size > 1024 || size % 16 != 0 || file_range(image, address, size)? != offset {
        return Err("invalid PIE dynamic metadata");
    }
    let mut symtab = None;
    let mut strtab = None;
    let mut strsz = None;
    let mut syment = None;
    let mut flags1 = None;
    let mut terminated = false;
    for position in (offset..offset + size).step_by(16) {
        let tag = word(input, position)?;
        let value = word(input, position + 8)?;
        if terminated {
            if tag != 0 || value != 0 {
                return Err("nonzero dynamic data after DT_NULL");
            }
            continue;
        }
        match tag {
            0 if value == 0 => terminated = true,
            5 if strtab.replace(value).is_none() => {}
            6 if symtab.replace(value).is_none() => {}
            10 if strsz.replace(value).is_none() && value == 1 => {}
            11 if syment.replace(value).is_none() && value == 24 => {}
            21 | 7 | 8 if value == 0 => {} // DEBUG, RELA, RELASZ: no runtime work.
            9 if value == 24 => {}
            30 if value == 8 => {} // DF_BIND_NOW, harmless with no imports.
            0x6fff_fffb if flags1.replace(value).is_none() && value == image.abi.pie_flags() => {}
            4 if image.abi == ElfAbi::LoongArch64 => {
                // The LA sample also has a SysV hash table. No symbol lookup is needed.
                file_range(image, value, 8)?;
            }
            0x6fff_fef5 => {
                file_range(image, value, 16)?;
            } // Unused GNU hash metadata.
            _ => {
                return Err("PIE needs unsupported dynamic linking, relocation, or initialization");
            }
        }
    }
    if !terminated
        || strsz != Some(1)
        || syment != Some(24)
        || flags1 != Some(image.abi.pie_flags())
    {
        return Err("incomplete self-contained PIE metadata");
    }
    let strings = file_range(image, strtab.ok_or("PIE missing string table")?, 1)?;
    if input[strings] != 0 {
        return Err("PIE string table contains external names");
    }
    let symbols = symtab.ok_or("PIE missing symbol table")?;
    // This narrow mode requires a section table so the complete dynsym extent
    // can be checked. Stripped/no-section dynamic files remain unsupported.
    let shoff = word(input, 40)?;
    let shnum = usize::from(u16_at(input, 60)?);
    if u16_at(input, 58)? != 64
        || shnum == 0
        || shnum > 128
        || shoff < 64
        || shoff
            .checked_add(shnum * 64)
            .is_none_or(|end| end > input.len())
    {
        return Err("PIE needs a bounded section table for symbol validation");
    }
    let mut found = false;
    for index in 0..shnum {
        let section = shoff + index * 64;
        if u32_at(input, section + 4)? != 11 {
            continue;
        }
        let address = word(input, section + 16)?;
        let offset = word(input, section + 24)?;
        let size = word(input, section + 32)?;
        if found
            || address != symbols
            || size == 0
            || size > 4096
            || size % 24 != 0
            || word(input, section + 56)? != 24
            || file_range(image, address, size)? != offset
        {
            return Err("invalid PIE dynamic symbol table");
        }
        found = true;
        if input[offset..offset + 24].iter().any(|byte| *byte != 0) {
            return Err("invalid PIE null symbol");
        }
        for symbol in (offset + 24..offset + size).step_by(24) {
            // Only nameless, local, defined SECTION symbols are allowed.
            if u32_at(input, symbol)? != 0
                || input[symbol + 4] != 3
                || input[symbol + 5] != 0
                || u16_at(input, symbol + 6)? == 0
                || usize::from(u16_at(input, symbol + 6)?) >= shnum
                || word(input, symbol + 16)? != 0
            {
                return Err("PIE contains imports or unsupported dynamic symbols");
            }
            file_range(image, word(input, symbol + 8)?, 1)?;
        }
    }
    if !found {
        return Err("PIE dynamic symbols were not verified");
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    fn fixture() -> Vec<u8> {
        let mut v = vec![0u8; 4096];
        v[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        put16(&mut v, 16, 2);
        put16(&mut v, 18, 243);
        put32(&mut v, 20, 1);
        put64(&mut v, 24, 0x10100);
        put64(&mut v, 32, 64);
        put16(&mut v, 52, 64);
        put16(&mut v, 54, 56);
        put16(&mut v, 56, 1);
        put32(&mut v, 64, 1);
        put32(&mut v, 68, 5);
        put64(&mut v, 80, 0x10000);
        put64(&mut v, 96, 4096);
        put64(&mut v, 104, 4096);
        put64(&mut v, 112, 4096);
        v
    }
    fn put16(v: &mut [u8], o: usize, x: u16) {
        v[o..o + 2].copy_from_slice(&x.to_le_bytes());
    }
    fn put32(v: &mut [u8], o: usize, x: u32) {
        v[o..o + 4].copy_from_slice(&x.to_le_bytes());
    }
    fn put64(v: &mut [u8], o: usize, x: u64) {
        v[o..o + 8].copy_from_slice(&x.to_le_bytes());
    }
    fn pie_fixture() -> Vec<u8> {
        pie_fixture_for(ElfAbi::Riscv64)
    }
    pub(crate) fn pie_fixture_for(abi: ElfAbi) -> Vec<u8> {
        let mut v = fixture();
        let base = match abi {
            ElfAbi::Riscv64 => 0x10000,
            ElfAbi::LoongArch64 => {
                put16(&mut v, 18, 258);
                put32(&mut v, 48, 0x43);
                put32(&mut v, 68, 7);
                put64(&mut v, 112, 0x4000);
                0
            }
        };
        put64(&mut v, 24, base + 0x100);
        put64(&mut v, 80, base);
        put16(&mut v, 16, 3);
        put16(&mut v, 56, 3);
        put64(&mut v, 40, 2048);
        put16(&mut v, 58, 64);
        put16(&mut v, 60, 2);
        // PT_DYNAMIC; all pointers refer to the existing file-backed load.
        put32(&mut v, 120, 2);
        put64(&mut v, 128, 512);
        put64(&mut v, 136, base + 0x200);
        put64(&mut v, 152, 176);
        put64(&mut v, 160, 176);
        put64(&mut v, 168, 8);
        put32(&mut v, 176, 3);
        put64(&mut v, 184, 704);
        let interp = abi.interpreter();
        put64(&mut v, 208, interp.len() as u64);
        v[704..704 + interp.len()].copy_from_slice(interp);
        let dynamic = [
            (5, base + 0x330),
            (6, base + 0x300),
            (10, 1),
            (11, 24),
            (7, 0),
            (8, 0),
            (9, 24),
            match abi {
                ElfAbi::Riscv64 => (30, 8),               // DT_FLAGS: BIND_NOW
                ElfAbi::LoongArch64 => (4, base + 0x380), // DT_HASH
            },
            (0x6fff_fffb, abi.pie_flags() as u64),
            (0, 0),
        ];
        for (i, (tag, value)) in dynamic.into_iter().enumerate() {
            put64(&mut v, 512 + i * 16, tag);
            put64(&mut v, 520 + i * 16, value);
        }
        // The one non-null dynamic symbol is local SECTION and defined.
        v[796] = 3;
        put16(&mut v, 798, 1);
        put64(&mut v, 800, base + 0x100);
        put32(&mut v, 2116, 11);
        put64(&mut v, 2128, base + 0x300);
        put64(&mut v, 2136, 768);
        put64(&mut v, 2144, 48);
        put64(&mut v, 2168, 24);
        v
    }
    #[test]
    fn self_contained_pie_is_valid() {
        let image = parse(&pie_fixture()).unwrap();
        assert!(image.self_contained_pie);
        assert_eq!(image.entry, 0x10100);
    }
    #[test]
    fn dynamic_program_and_interpreter_have_distinct_runtime_addresses() {
        let mut data = pie_fixture();
        // Replace only a dynamic tag; this PIE now needs the real interpreter.
        put64(&mut data, 512, 1); // DT_NEEDED
        let (mut main, requested) = parse_program(&data).unwrap();
        assert_eq!(
            requested.unwrap().as_bytes(),
            ElfAbi::Riscv64.interpreter().strip_suffix(&[0]).unwrap()
        );
        assert!(!main.self_contained_pie);
        let main_entry = main.entry;
        let mut so = data.clone();
        put32(&mut so, 176, 0); // The interpreter does not request another interpreter.
        put64(&mut so, 112, 0x1_0000); // PT_LOAD alignment exceeds the page size.
        let ld = parse_interpreter(&so, &main).unwrap();
        assert!(ld.interpreter_base.is_multiple_of(0x1_0000));
        assert!(ld.interpreter_base >= main.stack_bottom);
        assert!(ld.segments[0].vaddr > main.segments[0].vaddr);
        assert_ne!(ld.entry, main_entry);
        main.interpreter_base = ld.interpreter_base;
        main.stack_bottom = ld.stack_bottom;
        let stack = main
            .initial_exec_stack("/test", &[b"test"], &[], 8192, 4096, [0; 4])
            .unwrap();
        let aux: Vec<_> = stack.words[4..stack.count]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| (pair[0], pair[1]))
            .collect();
        assert!(aux.contains(&(3, main.phdr)));
        assert!(aux.contains(&(7, ld.interpreter_base)));
        assert!(aux.contains(&(9, main_entry)));
        assert!(parse_interpreter(&data, &main).is_err());
        assert!(parse_interpreter_for(&so, ElfAbi::Riscv64, USER_LIMIT - 4096).is_err());
        // LP64 and LP64D have incompatible calling conventions. RVC alone
        // changes instruction encoding, not the ABI of function calls.
        put32(&mut so, 48, main.flags ^ 1);
        assert!(parse_interpreter(&so, &main).is_ok());
        put32(&mut so, 48, main.flags ^ 4);
        assert_eq!(
            parse_interpreter(&so, &main).unwrap_err(),
            "RISC-V interpreter floating-point ABI mismatch"
        );
        put32(&mut so, 48, main.flags);
        put64(&mut so, 112, 3);
        assert!(parse_interpreter(&so, &main).is_err());
        data[704] = 0;
        assert!(parse_program(&data).is_err());
    }

    #[test]
    fn pie_rejects_linker_work_and_unknown_tags() {
        for tag in [1, 12, 13, 17, 23, 25, 0x1234] {
            let mut v = pie_fixture();
            put64(&mut v, 512, tag);
            assert!(parse(&v).is_err(), "accepted dynamic tag {tag}");
        }
        for (position, value) in [
            (512 + 5 * 16 + 8, 24),
            (512 + 8 * 16 + 8, 1),
            (512 + 10 * 16, 1),
        ] {
            let mut v = pie_fixture();
            put64(&mut v, position, value);
            assert!(parse(&v).is_err());
        }
    }
    #[test]
    fn pie_rejects_imports_and_unbounded_symbols() {
        let mut v = pie_fixture();
        put16(&mut v, 798, 0);
        assert!(parse(&v).is_err());
        let mut v = pie_fixture();
        v[796] = 0x12;
        assert!(parse(&v).is_err());
        let mut v = pie_fixture();
        put64(&mut v, 2144, u64::MAX);
        assert!(parse(&v).is_err());
        let mut v = pie_fixture();
        put64(&mut v, 40, u64::MAX);
        assert!(parse(&v).is_err());
        let mut v = pie_fixture();
        v[816] = b'x';
        assert!(parse(&v).is_err());
        let mut v = pie_fixture();
        v[704] = b'x';
        assert!(parse(&v).is_err());
    }
    #[test]
    fn pie_rejects_tls_and_truncated_metadata() {
        let mut v = pie_fixture();
        put32(&mut v, 176, 7);
        assert!(parse(&v).is_err());
        let mut v = pie_fixture();
        put64(&mut v, 152, 1025);
        assert!(parse(&v).is_err());
    }
    #[test]
    fn stack_has_argc_argv_and_terminators() {
        let image = parse(&fixture()).unwrap();
        let stack = image
            .initial_stack("/musl/basic/write", &[], 8192, 4096)
            .unwrap();
        assert_eq!(stack.sp % 16, 0);
        assert_eq!(&stack.words[..4], &[1, stack.arg_address, 0, 0]);
        assert_eq!(&stack.words[stack.count - 2..stack.count], &[0, 0]);
        assert_eq!(
            stack.arg_address + "/musl/basic/write".len() + 1,
            image.stack_bottom + 8192
        );
        assert!(stack.sp >= image.stack_bottom && stack.sp + stack.count * 8 <= stack.arg_address);
    }
    #[test]
    fn stack_preserves_multiple_arguments_and_alignment() {
        let data = pie_fixture_for(ElfAbi::Riscv64);
        let image = parse_for(&data, ElfAbi::Riscv64, 0).unwrap();
        let stack = image
            .initial_stack("iozone", &["-r", "1k", ""], 8192, 4096)
            .unwrap();
        let first = stack.arg_address;
        assert_eq!(
            &stack.words[..7],
            &[4, first, first + 7, first + 10, first + 13, 0, 0]
        );
        assert_eq!(stack.sp % 16, 0);
        assert!(
            image
                .initial_stack("iozone", &["x"; 33], 8192, 4096)
                .is_err()
        );
    }

    #[test]
    fn exec_stack_separates_argv_envp_and_executable_path() {
        let image = parse(&fixture()).unwrap();
        let args: &[&[u8]] = &[b"alias", b"\xff"];
        let env: &[&[u8]] = &[b"K=V"];
        let stack = image
            .initial_exec_stack("bin/echo", args, env, 8192, 4096, [0; 4])
            .unwrap();
        let base = stack.arg_address;
        assert_eq!(&stack.words[..6], &[2, base, base + 6, 0, base + 8, 0]);
        assert!(
            stack.words[6..stack.count]
                .chunks_exact(2)
                .any(|pair| pair == [31, base + 12])
        );
        let mut buf = [0xeeu8; 21];
        stack
            .write_exec_strings("bin/echo", args, env, |addr, data| {
                buf[addr - base..addr - base + data.len()].copy_from_slice(data);
                Ok::<_, ()>(())
            })
            .unwrap();
        assert_eq!(&buf, b"alias\0\xff\0K=V\0bin/echo\0");
        let empty = image
            .initial_exec_stack("echo", &[], &[], 8192, 4096, [0; 4])
            .unwrap();
        assert_eq!(&empty.words[..4], &[1, empty.arg_address, 0, 0]);
        assert!(
            image
                .initial_exec_stack("echo", &[b"".as_slice(); 36], &[], 8192, 4096, [0; 4])
                .is_err()
        );
    }

    #[test]
    fn at_random_preserves_full_exec_arguments_and_respects_the_stack_limit() {
        let image = parse(&fixture()).unwrap();
        let args = [b"x".as_slice(); 35];
        let layout = || {
            image
                .initial_exec_stack("x", &args, &[], 8192, 4096, [0; 4])
                .unwrap()
        };
        let plain = layout().with_random(image.stack_bottom, None).unwrap();
        assert_eq!(plain.count, STACK_WORDS);
        let bytes = *b"0123456789abcdef";
        let stack = layout()
            .with_random(image.stack_bottom, Some(bytes))
            .unwrap();
        assert_eq!(stack.sp % 16, 0);
        assert_eq!(
            &stack.words[..plain.count - 2],
            &plain.words[..plain.count - 2]
        );
        let payload = stack.count - 2;
        assert_eq!(
            &stack.words[plain.count - 2..payload],
            &[25, stack.sp + payload * 8, 0, 0]
        );
        assert_eq!(stack.words[payload].to_le_bytes(), bytes[..8]);
        assert_eq!(stack.words[payload + 1].to_le_bytes(), bytes[8..]);
        assert!(stack.sp + stack.count * 8 <= stack.arg_address);
        assert!(layout().with_random(stack.sp + 1, Some(bytes)).is_err());
    }

    #[test]
    fn bad_initial_args_are_rejected() {
        let image = parse(&fixture()).unwrap();
        for arg in ["", "a\0b"] {
            assert!(image.initial_stack(arg, &[], 8192, 4096).is_err());
        }
        assert!(image.initial_stack("write", &[], 0, 4096).is_err());
        assert!(image.initial_stack("write", &[], usize::MAX, 4096).is_err());
    }
    #[test]
    fn static_exec_is_valid() {
        let x = parse(&fixture()).unwrap();
        assert_eq!(x.phdr, 0x10040);
        assert_eq!(x.stack_bottom, 0x12000);
    }
    #[test]
    fn rv_disk_stack_and_guard_must_fit_below_user_limit() {
        let mut elf = fixture();
        // One load page and one guard page flank the low end of the stack.
        let page = ElfAbi::Riscv64.load_alignment();
        let base = (USER_LIMIT - RV_DISK_STACK_SIZE - 2 * page) as u64;
        put64(&mut elf, 24, base);
        put64(&mut elf, 80, base);
        assert_eq!(parse(&elf).unwrap_err(), "ELF leaves no user stack space");
        put64(&mut elf, 24, base - page as u64);
        put64(&mut elf, 80, base - page as u64);
        let image = parse(&elf).unwrap();
        assert_eq!(image.stack_bottom, base as usize + page);
        assert_eq!(image.stack_bottom + RV_DISK_STACK_SIZE, USER_LIMIT - page);
    }

    #[test]
    fn truncated_inputs_do_not_panic() {
        let v = fixture();
        for n in 0..v.len() {
            assert!(parse(&v[..n]).is_err());
        }
    }
    #[test]
    fn reject_wrong_arch_and_dynamic() {
        let mut v = fixture();
        put16(&mut v, 18, 62);
        assert!(parse(&v).is_err());
        put16(&mut v, 18, 243);
        put16(&mut v, 16, 3);
        assert!(parse(&v).is_err());
    }
    fn tls_fixture() -> Vec<u8> {
        let mut elf = fixture();
        put16(&mut elf, 56, 2);
        let tls = 120;
        put32(&mut elf, tls, 7);
        put32(&mut elf, tls + 4, 4);
        put64(&mut elf, tls + 8, 512);
        put64(&mut elf, tls + 16, 0x10200);
        put64(&mut elf, tls + 32, 8);
        put64(&mut elf, tls + 40, 32);
        put64(&mut elf, tls + 48, 16);
        elf
    }

    #[test]
    fn static_rv_tls_program_headers_reach_startup_and_exec() {
        let elf = tls_fixture();
        let image = parse(&elf).unwrap();
        for stack in [
            image.initial_stack("/tls", &[], 8192, 4096).unwrap(),
            image
                .initial_exec_stack("/tls", &[b"/tls"], &[], 8192, 4096, [0; 4])
                .unwrap(),
        ] {
            let aux = stack.words[4..stack.count].as_chunks::<2>().0;
            assert!(aux.contains(&[3, 0x10040]));
            assert!(aux.contains(&[4, 56]));
            assert!(aux.contains(&[5, 2]));
        }
        // A pure .tbss template need not have file-backed bytes.
        let mut tbss = elf;
        put64(&mut tbss, 152, 0);
        put64(&mut tbss, 136, 0x11000);
        assert!(parse(&tbss).is_ok());
    }

    #[test]
    fn static_tls_rejects_unreadable_or_inconsistent_metadata() {
        for (field, value) in [
            (128, 4096),     // file range outside ELF
            (136, 0x10400),  // readable bytes at the wrong file offset
            (136, u64::MAX), // address overflow
            (152, 33),       // more initialized bytes than template space
            (168, 3),        // invalid TLS alignment
        ] {
            let mut elf = tls_fixture();
            put64(&mut elf, field, value);
            assert!(parse(&elf).is_err(), "accepted field {field}={value}");
        }
        let mut elf = tls_fixture();
        put32(&mut elf, 68, 1); // execute-only load contains the header table
        assert!(parse(&elf).is_err());
        let mut elf = tls_fixture();
        put64(&mut elf, 72, 0x100);
        put64(&mut elf, 80, 0x10100);
        put64(&mut elf, 96, 0x500);
        // Template is readable, but the header table would be absent from auxv.
        assert!(parse(&elf).is_err());
        let mut elf = tls_fixture();
        put16(&mut elf, 56, 3);
        elf.copy_within(120..176, 176);
        assert!(parse(&elf).is_err());
    }

    #[test]
    fn rejects_empty_dynamic_headers() {
        for kind in [2, 3] {
            let mut v = fixture();
            put16(&mut v, 56, 2);
            put32(&mut v, 120, kind);
            assert!(parse(&v).is_err());
        }
    }
    #[test]
    fn reject_overflow_and_large_mapping() {
        let mut v = fixture();
        put64(&mut v, 104, u64::MAX);
        assert!(parse(&v).is_err());
        put64(
            &mut v,
            104,
            (MAX_MAPPED + ElfAbi::Riscv64.load_alignment()) as u64,
        );
        assert!(parse(&v).is_err());
    }
    #[test]
    fn reject_bad_entry_and_alignment() {
        let mut v = fixture();
        put64(&mut v, 24, 0x20000);
        assert!(parse(&v).is_err());
        put64(&mut v, 24, 0x10100);
        put64(&mut v, 112, 3);
        assert!(parse(&v).is_err());
    }
    #[test]
    fn reject_overlapping_pages() {
        let mut v = fixture();
        put16(&mut v, 56, 2);
        let ph = v[64..120].to_vec();
        v[120..176].copy_from_slice(&ph);
        assert!(parse(&v).is_err());
    }
    #[test]
    fn accept_non_page_aligned_data() {
        let mut v = fixture();
        put64(&mut v, 72, 0x100);
        put64(&mut v, 80, 0x10100);
        put64(&mut v, 96, 512);
        put64(&mut v, 104, 1024);
        assert!(parse(&v).is_ok());
    }
}
