//! Checked ELF64/RISC-V loader policy for the opt-in first disk case.
//! ET_EXEC and a strictly verified self-contained PIE subset load at bias zero.
//! No dynamic linker, relocations, imported symbols, or TLS are implemented.

const PAGE: usize = 4096;
const USER_LIMIT: usize = 1usize << 38;
const MAX_PH: usize = 32;
const MAX_LOAD: usize = 16;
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
    pub(crate) entry: usize,
    pub(crate) segments: [Segment; MAX_LOAD],
    pub(crate) count: usize,
    pub(crate) stack_bottom: usize,
    pub(crate) phdr: usize,
    pub(crate) phnum: usize,
    pub(crate) self_contained_pie: bool,
}

pub(crate) struct InitialStack {
    pub(crate) sp: usize,
    pub(crate) arg_address: usize,
    pub(crate) words: [usize; 32],
    pub(crate) count: usize,
}

impl Image {
    pub(crate) fn initial_stack(
        &self,
        argv0: &str,
        size: usize,
    ) -> Result<InitialStack, &'static str> {
        if argv0.is_empty() || argv0.len() > 255 || argv0.as_bytes().contains(&0) || size < 1024 {
            return Err("invalid first-case argv or stack size");
        }
        let top = self
            .stack_bottom
            .checked_add(size)
            .filter(|top| *top < USER_LIMIT)
            .ok_or("first-case stack address overflow")?;
        let arg_address = top - argv0.len() - 1;
        let mut stack = InitialStack {
            sp: 0,
            arg_address,
            words: [0; 32],
            count: 4,
        };
        stack.words[..4].copy_from_slice(&[1, arg_address, 0, 0]);
        if self.phdr != 0 {
            stack.words[4..10].copy_from_slice(&[3, self.phdr, 4, 56, 5, self.phnum]);
            stack.count = 10;
        }
        let aux = [
            6,
            PAGE,
            7,
            0,
            9,
            self.entry,
            11,
            0,
            12,
            0,
            13,
            0,
            14,
            0,
            23,
            0,
            31,
            arg_address,
            0,
            0,
        ];
        stack.words[stack.count..stack.count + aux.len()].copy_from_slice(&aux);
        stack.count += aux.len();
        stack.sp = (arg_address - stack.count * 8) & !15;
        if stack.sp < self.stack_bottom {
            return Err("first-case stack overflow");
        }
        Ok(stack)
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
fn page_end(end: usize) -> Result<usize, &'static str> {
    Ok(end.checked_add(PAGE - 1).ok_or("ELF address overflow")? & !(PAGE - 1))
}

/// Validate all externally supplied fields before allocating or mapping memory.
pub(crate) fn parse(input: &[u8]) -> Result<Image, &'static str> {
    if input.len() < 64 || input.get(..7) != Some(&b"\x7fELF\x02\x01\x01"[..]) {
        return Err("expected ELF64 little-endian version 1");
    }
    if !matches!(input[7], 0 | 3) || input[8] != 0 {
        return Err("unsupported ELF OS ABI");
    }
    let kind = u16_at(input, 16)?;
    if !matches!(kind, 2 | 3) || u16_at(input, 18)? != 243 || u32_at(input, 20)? != 1 {
        return Err("expected RV64 ET_EXEC or verified self-contained PIE");
    }
    let mut interpreter = None;
    let mut dynamic = None;
    if u16_at(input, 52)? != 64 || u16_at(input, 54)? != 56 {
        return Err("invalid ELF header size");
    }
    if u32_at(input, 48)? & !7 != 0 {
        return Err("unsupported RISC-V ELF flags");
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
        entry,
        segments: [Segment::default(); MAX_LOAD],
        count: 0,
        stack_bottom: 0,
        phdr: 0,
        phnum,
        self_contained_pie: kind == 3,
    };
    let mut total = 0usize;
    let mut highest = 0usize;
    let mut executable_entry = false;
    for i in 0..phnum {
        let p = phoff + i * 56;
        let kind = u32_at(input, p)?;
        if kind == 7 {
            return Err("TLS ELF is unsupported");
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
        if (seg.vaddr < PAGE && !image.self_contained_pie) || end >= USER_LIMIT {
            return Err("ELF load range outside low user addresses");
        }
        if (align > 1 && (!align.is_power_of_two() || seg.vaddr % align != seg.offset % align))
            || seg.vaddr % PAGE != seg.offset % PAGE
        {
            return Err("ELF load alignment mismatch");
        }
        if seg.flags & !7 != 0 || seg.flags & 5 == 0 || (seg.flags & 2 != 0 && seg.flags & 4 == 0) {
            return Err("unsupported ELF load permissions");
        }
        let start_page = seg.vaddr & !(PAGE - 1);
        let end_page = page_end(end)?;
        for other in &image.segments[..image.count] {
            let other_start = other.vaddr & !(PAGE - 1);
            let other_end = page_end(other.vaddr + other.memsz)?;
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
        executable_entry |= seg.flags & 1 != 0
            && entry >= seg.vaddr
            && entry < seg.vaddr + seg.filesz
            && entry % 2 == 0;
        if phoff >= seg.offset && phend <= file_end {
            image.phdr = seg.vaddr + (phoff - seg.offset);
        }
        image.segments[image.count] = seg;
        image.count += 1;
    }
    if !executable_entry || image.count == 0 {
        return Err("entry is not in executable load data");
    }
    if image.self_contained_pie {
        verify_self_contained_pie(input, &image, dynamic, interpreter)?;
    } else if dynamic.is_some() || interpreter.is_some() {
        return Err("interpreted ET_EXEC is unsupported");
    }
    image.stack_bottom = highest.checked_add(PAGE).ok_or("ELF stack overflow")?;
    if image
        .stack_bottom
        .checked_add(8192)
        .ok_or("ELF stack overflow")?
        >= USER_LIMIT
    {
        return Err("ELF leaves no user stack space");
    }
    Ok(image)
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
    if input.get(interp..interp + size) != Some(b"/lib/ld-linux-riscv64-lp64d.so.1\0") {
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
            0x6fff_fffb if flags1.replace(value).is_none() && value == 0x0800_0001 => {}
            0x6fff_fef5 => {
                file_range(image, value, 16)?;
            } // Unused GNU hash metadata.
            _ => {
                return Err("PIE needs unsupported dynamic linking, relocation, or initialization");
            }
        }
    }
    if !terminated || strsz != Some(1) || syment != Some(24) || flags1 != Some(0x0800_0001) {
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
mod tests {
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
        let mut v = fixture();
        put16(&mut v, 16, 3);
        put16(&mut v, 56, 3);
        put64(&mut v, 40, 2048);
        put16(&mut v, 58, 64);
        put16(&mut v, 60, 2);
        // PT_DYNAMIC; all pointers refer to the existing file-backed load.
        put32(&mut v, 120, 2);
        put64(&mut v, 128, 512);
        put64(&mut v, 136, 0x10200);
        put64(&mut v, 152, 176);
        put64(&mut v, 160, 176);
        put64(&mut v, 168, 8);
        put32(&mut v, 176, 3);
        put64(&mut v, 184, 704);
        let interp = b"/lib/ld-linux-riscv64-lp64d.so.1\0";
        put64(&mut v, 208, interp.len() as u64);
        v[704..704 + interp.len()].copy_from_slice(interp);
        let dynamic = [
            (5, 0x10330),
            (6, 0x10300),
            (10, 1),
            (11, 24),
            (7, 0),
            (8, 0),
            (9, 24),
            (30, 8),
            (0x6fff_fffb, 0x0800_0001),
            (0, 0),
        ];
        for (i, (tag, value)) in dynamic.into_iter().enumerate() {
            put64(&mut v, 512 + i * 16, tag);
            put64(&mut v, 520 + i * 16, value);
        }
        // The one non-null dynamic symbol is local SECTION and defined.
        v[796] = 3;
        put16(&mut v, 798, 1);
        put64(&mut v, 800, 0x10100);
        put32(&mut v, 2116, 11);
        put64(&mut v, 2128, 0x10300);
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
        let stack = image.initial_stack("/musl/basic/write", 8192).unwrap();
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
    fn bad_initial_args_are_rejected() {
        let image = parse(&fixture()).unwrap();
        for arg in ["", "a\0b"] {
            assert!(image.initial_stack(arg, 8192).is_err());
        }
        assert!(image.initial_stack("write", 0).is_err());
        assert!(image.initial_stack("write", usize::MAX).is_err());
    }
    #[test]
    fn static_exec_is_valid() {
        let x = parse(&fixture()).unwrap();
        assert_eq!(x.phdr, 0x10040);
        assert_eq!(x.stack_bottom, 0x12000);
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
    #[test]
    fn reject_interpreter_and_tls() {
        for kind in [2, 3, 7] {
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
        put64(&mut v, 104, (MAX_MAPPED + PAGE) as u64);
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
