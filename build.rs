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
    let cc = env::var_os("LA_JITTER_CC").unwrap_or_else(|| {
        let local =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tools/bin/loongarch64-linux-gnu-gcc");
        if local.is_file() {
            local.into_os_string()
        } else {
            "loongarch64-linux-gnu-gcc".into()
        }
    });
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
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
