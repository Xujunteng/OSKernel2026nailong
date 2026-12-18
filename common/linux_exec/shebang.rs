// SPDX-License-Identifier: GPL-3.0-only
//! Resolve Linux script interpreters before either disk loader replaces the process image.

const HEADER_BYTES: usize = 256;
const MAX_SCRIPTS: usize = 4;
const ENOEXEC: isize = -8;
const ELOOP: isize = -40;

#[derive(Debug, PartialEq)]
struct Interpreter<'a> {
    path: &'a str,
    argument: Option<&'a [u8]>,
}

fn header(image: &[u8]) -> Result<Option<Interpreter<'_>>, isize> {
    if !image.starts_with(b"#!") {
        return Ok(None);
    }
    let sample = &image[2..image.len().min(HEADER_BYTES)];
    let end = sample.iter().position(|&b| b == b'\n' || b == 0);
    let line = &sample[..end.unwrap_or(sample.len())];
    let blank = |b: &u8| matches!(*b, b' ' | b'\t');
    let start = line.iter().position(|b| !blank(b)).ok_or(ENOEXEC)?;
    let line = &line[start..];
    let split = line.iter().position(blank);
    if split.is_none() && end.is_none() && image.len() >= HEADER_BYTES {
        return Err(ENOEXEC); // Do not open a truncated interpreter name.
    }
    let split = split.unwrap_or(line.len());
    let path = core::str::from_utf8(&line[..split]).map_err(|_| ENOEXEC)?;
    // Linux passes the optional remainder as one argument, including interior blanks.
    let tail = &line[split..];
    let argument = tail.iter().position(|b| !blank(b)).map(|first| {
        let last = tail.iter().rposition(|b| !blank(b)).unwrap();
        &tail[first..=last]
    });
    Ok(Some(Interpreter { path, argument }))
}

/// The next read reuses the ELF buffer. Keep each interpreter line alive
/// until the loader has copied the rewritten argument vector to user memory.
pub(crate) struct ScriptHeaders([[u8; HEADER_BYTES]; MAX_SCRIPTS]);

impl ScriptHeaders {
    pub(crate) const EMPTY: Self = Self([[0; HEADER_BYTES]; MAX_SCRIPTS]);

    pub(crate) fn resolve<'a>(
        &'a mut self,
        path: &'a str,
        buffer: &mut [u8],
        mut read_exec: impl FnMut(&str, &mut [u8]) -> Result<usize, isize>,
    ) -> Result<Executable<'a>, isize> {
        self.resolve_ranges(path, buffer, |name, buf| {
            read_exec(name, buf).map(|size| (0, size))
        })
        .map(|(_, exe)| exe)
    }

    pub(crate) fn resolve_ranges<'a>(
        &'a mut self,
        path: &'a str,
        buffer: &mut [u8],
        mut read_exec: impl FnMut(&str, &mut [u8]) -> Result<(usize, usize), isize>,
    ) -> Result<(usize, Executable<'a>), isize> {
        let mut next = path;
        let mut headers = self.0.iter_mut();
        let mut prefix: [&[u8]; 2 * MAX_SCRIPTS] = [&[]; 2 * MAX_SCRIPTS];
        let mut count = 0;
        loop {
            let (offset, size) = read_exec(next, buffer)?;
            let image = &buffer[offset..offset + size];
            if !image.starts_with(b"#!") {
                return Ok((
                    offset,
                    Executable {
                        size,
                        path: next,
                        prefix,
                        count,
                    },
                ));
            }
            let saved = headers.next().ok_or(ELOOP)?;
            let len = image.len().min(HEADER_BYTES);
            saved[..len].copy_from_slice(&image[..len]);
            let interpreter = header(&saved[..len])?.ok_or(ENOEXEC)?;
            prefix[count] = next.as_bytes();
            count += 1;
            if let Some(argument) = interpreter.argument {
                prefix[count] = argument;
                count += 1;
            }
            next = interpreter.path;
        }
    }
}

pub(crate) struct Executable<'a> {
    pub(crate) size: usize,
    pub(crate) path: &'a str,
    prefix: [&'a [u8]; 2 * MAX_SCRIPTS],
    count: usize,
}

impl Executable<'_> {
    pub(crate) fn with_argv<T>(
        &self,
        argv: &[&[u8]],
        action: impl FnOnce(&[&[u8]]) -> Result<T, isize>,
    ) -> Result<T, isize> {
        if self.count == 0 {
            return action(argv);
        }
        let tail = argv.get(1..).unwrap_or_default();
        let mut args: [&[u8]; 1 + 2 * MAX_SCRIPTS + super::MAX_STRINGS] =
            [&[]; 1 + 2 * MAX_SCRIPTS + super::MAX_STRINGS];
        args[0] = self.path.as_bytes();
        for (out, value) in args[1..]
            .iter_mut()
            .zip(self.prefix[..self.count].iter().rev())
        {
            *out = value;
        }
        let start = 1 + self.count;
        let end = start + tail.len();
        args.get_mut(start..end)
            .ok_or(super::E2BIG)?
            .copy_from_slice(tail);
        action(&args[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load<T>(
        path: &str,
        argv: &[&[u8]],
        buffer: &mut [u8],
        read_exec: impl FnMut(&str, &mut [u8]) -> Result<usize, isize>,
        build_image: impl FnOnce(&[u8], &[&[u8]]) -> Result<T, isize>,
    ) -> Result<T, isize> {
        let mut headers = ScriptHeaders::EMPTY;
        let exe = headers.resolve(path, buffer, read_exec)?;
        exe.with_argv(argv, |args| build_image(&buffer[..exe.size], args))
    }

    #[test]
    fn preserves_script_path_optional_argument_and_original_tail() {
        let mut buffer = [0; HEADER_BYTES];
        let got = load(
            "./test.sh",
            &[b"old argv0", b"date.lua"],
            &mut buffer,
            |p, out| {
                let bytes: &[u8] = match p {
                    "./test.sh" => b"#! \t/script/interp\tsh -eu \t\ntext",
                    "/script/interp" => b"#!/bin/busybox\n",
                    "/bin/busybox" => b"ELF",
                    _ => return Err(-2),
                };
                out[..bytes.len()].copy_from_slice(bytes);
                Ok(bytes.len())
            },
            |bytes, args| {
                assert_eq!(bytes, b"ELF");
                Ok(args.iter().map(|arg| arg.to_vec()).collect::<Vec<_>>())
            },
        )
        .unwrap();
        assert_eq!(
            got,
            [
                b"/bin/busybox".as_slice(),
                b"/script/interp",
                b"sh -eu",
                b"./test.sh",
                b"date.lua"
            ]
        );
    }

    #[test]
    fn rejects_missing_interpreter_truncated_path_and_recursive_scripts() {
        let mut buffer = [0; HEADER_BYTES];
        assert_eq!(header(b"#! \t\n"), Err(ENOEXEC));
        buffer.fill(b'a');
        buffer[..2].copy_from_slice(b"#!");
        assert_eq!(header(&buffer), Err(ENOEXEC));
        assert_eq!(
            load(
                "/loop",
                &[],
                &mut buffer,
                |_, b| {
                    b[..8].copy_from_slice(b"#!/loop\n");
                    Ok(8)
                },
                |_, _| Ok(())
            ),
            Err(ELOOP)
        );
        assert_eq!(
            load(
                "/script",
                &[],
                &mut buffer,
                |path, b| {
                    if path != "/script" {
                        return Err(-2);
                    }
                    b[..5].copy_from_slice(b"#!/sh");
                    Ok(5)
                },
                |_, _| Ok(())
            ),
            Err(-2)
        );
    }
}
