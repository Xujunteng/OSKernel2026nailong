// SPDX-License-Identifier: GPL-3.0-only
use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var("TARGET").as_deref() != Ok("loongarch64-unknown-none")
        || env::var_os("CARGO_FEATURE_LA_SUITE").is_none()
    {
        return;
    }
    let upstream = "third_party/jitterentropy";
    let port = "kernel/src/la/jitter";
    println!("cargo:rerun-if-changed={upstream}");
    println!("cargo:rerun-if-changed={port}");
    println!("cargo:rerun-if-env-changed=LA_JITTER_CC");
    println!("cargo:rerun-if-env-changed=PATH");
    let cc = env::var_os("LA_JITTER_CC").unwrap_or_else(|| {
        let local =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tools/bin/loongarch64-linux-gnu-gcc");
        if local.is_file() {
            return local.into_os_string();
        }
        // The judge installs both GNU and musl cross toolchains on PATH.
        // These freestanding objects use the same LoongArch LP64D ABI.
        let path = env::var_os("PATH").unwrap_or_default();
        env::split_paths(&path)
            .flat_map(|directory| {
                [
                    "loongarch64-linux-gnu-gcc",
                    "loongarch64-unknown-linux-gnu-gcc",
                    "loongarch64-linux-musl-gcc",
                ]
                .map(|name| directory.join(name))
            })
            .find(|program| program.is_file())
            .expect("install a LoongArch cross compiler or set LA_JITTER_CC")
            .into_os_string()
    });
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=third_party/la-musl");
    println!("cargo:rerun-if-changed=third_party/musl-message.patch");
    println!("cargo:rerun-if-changed=scripts/build-la-musl-runtime.py");
    let status = Command::new("python3")
        .arg("scripts/build-la-musl-runtime.py")
        .arg(&cc)
        .arg(out.join("ld-musl-loongarch-lp64d.so.1"))
        .status()
        .expect("run the LA musl user runtime builder");
    assert!(status.success(), "failed to build the LA musl interpreter");
    if env::var_os("CARGO_FEATURE_LA_GLIBC_RUNTIME").is_some() {
        println!("cargo:rerun-if-changed=third_party/la-glibc-libgcc");
        println!("cargo:rerun-if-changed=scripts/build-la-glibc-runtime.py");
        let status = Command::new("python3")
            .arg("scripts/build-la-glibc-runtime.py")
            .arg(&cc)
            .arg(out.join("libgcc_s.so.1"))
            .status()
            .expect("run the LA glibc user runtime builder");
        assert!(
            status.success(),
            "failed to build the LA glibc user runtime"
        );
    }
    let sources = ["base", "gcd", "health", "noise", "sha3"]
        .map(|name| format!("{upstream}/src/jitterentropy-{name}.c"));
    for source in sources.into_iter().chain([format!("{port}/port.c")]) {
        let object = out.join(
            PathBuf::from(&source)
                .with_extension("o")
                .file_name()
                .unwrap(),
        );
        let status = Command::new(&cc)
            .args([
                "-std=c11",
                "-O0",
                "-fwrapv",
                "-ffreestanding",
                "-fno-builtin",
                "-fno-stack-protector",
                "-fno-pic",
                "-fno-pie",
                "-ffunction-sections",
                "-fdata-sections",
                "-mabi=lp64d",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-I",
                upstream,
                "-I",
                port,
                "-c",
                &source,
                "-o",
            ])
            .arg(&object)
            .status()
            .expect("install the LoongArch GNU cross compiler or set LA_JITTER_CC");
        assert!(status.success(), "failed to compile {source}");
        println!("cargo:rustc-link-arg={}", object.display());
    }
}
