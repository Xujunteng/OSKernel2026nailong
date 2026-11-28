// SPDX-License-Identifier: GPL-3.0-only
//! Resolve #! interpreters before the RV disk loader commits a new process image.
extern crate alloc;

use self::alloc::{borrow::Cow, vec::Vec};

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

pub(crate) fn load<T>(
    path: &str,
    argv: &[&[u8]],
    buffer: &mut [u8],
    mut read_exec: impl FnMut(&str, &mut [u8]) -> Result<usize, isize>,
    build_image: impl FnOnce(&[u8], &[&[u8]]) -> Result<T, isize>,
) -> Result<T, isize> {
    let mut next = Cow::Borrowed(path);
    let mut prefix = Vec::<Vec<u8>>::new();
    let mut remaining = MAX_SCRIPTS;
    loop {
        let size = read_exec(&next, buffer)?;
        let image = &buffer[..size];
        let Some(Interpreter {
            path: interpreter,
            argument,
        }) = header(image)?
        else {
            if prefix.is_empty() {
                return build_image(image, argv);
            }
            let arguments: Vec<_> = core::iter::once(next.as_bytes())
                .chain(prefix.iter().rev().map(Vec::as_slice))
                .chain(argv.iter().skip(1).copied())
                .collect();
            return build_image(image, &arguments);
        };
        if remaining == 0 {
            return Err(ELOOP);
        }
        remaining -= 1;
        // Own the header fields before reading the next file into the same buffer.
        let interpreter = Cow::Owned(interpreter.into());
        prefix.push(
            core::mem::replace(&mut next, interpreter)
                .into_owned()
                .into_bytes(),
        );
        if let Some(argument) = argument {
            prefix.push(argument.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
