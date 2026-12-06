//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Adapted from rCore ch5@a55bd55, GPL-3.0; generate into Cargo OUT_DIR.
use std::env;
use std::fs::{self, File};
use std::io::{Result, Write};
use std::path::PathBuf;
use std::process::Command;

fn install_rv_musl_loader() -> Result<()> {
    let script = "../scripts/build-rv-musl-loader.py";
    println!("cargo:rerun-if-changed={script}");
    for variable in ["RV_MUSL_LIBC", "RV_MUSL_CC", "CROSS_COMPILE", "PATH"] {
        println!("cargo:rerun-if-env-changed={variable}");
    }
    let destination = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("ld-musl-riscv64.so.1");
    let run = Command::new("python3")
        .arg(script)
        .arg(destination)
        .output()?;
    if !run.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&run.stderr).into_owned(),
        ));
    }
    let source = String::from_utf8(run.stdout).map_err(std::io::Error::other)?;
    println!("cargo:rerun-if-changed={}", source.trim_end());
    Ok(())
}

fn build_rv_glibc_runtime() -> Result<()> {
    let script = "../scripts/build-rv-glibc-runtime.py";
    println!("cargo:rerun-if-changed={script}");
    println!("cargo:rerun-if-changed=../third_party/rv-glibc-libgcc");
    println!("cargo:rerun-if-env-changed=RV_GLIBC_CC");
    println!("cargo:rerun-if-env-changed=PATH");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("libgcc_s.so.1");
    let status = Command::new("python3").arg(script).arg(output).status()?;
    if !status.success() {
        return Err(std::io::Error::other("RV glibc runtime build failed"));
    }
    Ok(())
}

fn main() -> Result<()> {
    if env::var_os("CARGO_FEATURE_RV_GLIBC_RUNTIME").is_some() {
        build_rv_glibc_runtime()?;
    }
    if env::var_os("CARGO_FEATURE_RV_MUSL_LP64D").is_some() {
        install_rv_musl_loader()?;
    }
    println!("cargo:rerun-if-changed=../user/src/bin");
    println!("cargo:rerun-if-env-changed=CH5_INIT_APP");
    println!("cargo:rerun-if-env-changed=CH5_APP_DIR");
    let init = env::var("CH5_INIT_APP").unwrap_or_else(|_| "forkexec".into());
    let app_dir = PathBuf::from(env::var("CH5_APP_DIR").expect("use root make build"));
    let mut apps = Vec::new();
    for entry in fs::read_dir("../user/src/bin")? {
        let path = entry?.path();
        if path.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            apps.push(path.file_stem().unwrap().to_str().unwrap().to_owned());
        } else if path.is_dir() && path.join("main.rs").is_file() {
            apps.push(path.file_name().unwrap().to_str().unwrap().to_owned());
        }
    }
    apps.sort();
    assert!(apps.contains(&init), "unknown CH5_INIT_APP: {init}");
    let mut output =
        File::create(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("link_app.S"))?;
    writeln!(
        output,
        ".align 3\n.section .data\n.global _num_app\n_num_app:\n.quad {}",
        apps.len()
    )?;
    for i in 0..apps.len() {
        writeln!(output, ".quad app_{i}_start")?;
    }
    writeln!(
        output,
        ".quad app_{}_end\n.global _app_names\n_app_names:",
        apps.len() - 1
    )?;
    for name in &apps {
        writeln!(output, ".string {name:?}")?;
    }
    for (i, name) in apps.iter().enumerate() {
        let actual = if name == "initproc" { &init } else { name };
        let elf = app_dir.join(actual);
        assert!(
            elf.is_file(),
            "missing user ELF {}; run make apps",
            elf.display()
        );
        println!("cargo:rerun-if-changed={}", elf.display());
        writeln!(
            output,
            ".section .data\n.align 3\napp_{i}_start:\n.incbin {:?}\napp_{i}_end:",
            elf.to_str().unwrap()
        )?;
    }
    Ok(())
}
