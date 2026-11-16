# 第三方来源与本次修改

查阅日期：2026-11-16。首次导入即记录基础版本，不将上游工作算作团队独创。

上游：[rCore-Tutorial-v3](https://github.com/rcore-os/rCore-Tutorial-v3)，分支 `ch1`，固定提交 [`85fe952a04c4b671fef1beb2f470591ae7ea5123`](https://github.com/rcore-os/rCore-Tutorial-v3/tree/85fe952a04c4b671fef1beb2f470591ae7ea5123)。上游 LICENSE 原文保留于根目录；本次衍生代码采用 GPL-3.0-only。上游作者及各文件原贡献者的权利保留。本次修改日期为 2026-11-16。

| 本仓库 | 上游文件（相对于固定提交） | 使用方式与修改 |
|---|---|---|
| kernel/src/entry.S | os/src/entry.asm | 入口与 64 KiB 栈布局；增加 gp 初始化、屏蔽中断和返回兜底 |
| kernel/linker.ld | os/src/linker-qemu.ld | 0x80200000、段布局与栈/BSS 边界；增加 KEEP、gp 符号、NOLOAD 与精确 ebss |
| kernel/src/console.rs | os/src/console.rs | fmt::Write 与输出宏骨架；逐 UTF-8 字节输出，移除多余宏 |
| kernel/src/main.rs | os/src/main.rs、os/src/lang_items.rs | no_std 入口、清 BSS 和 panic 组织方式；重写启动协议、自检、失败注入 |
| kernel/src/sbi.rs | os/src/sbi.rs | 沿用 console_putchar/shutdown 接口思路；重新实现 ecall，移除 sbi-rt 依赖 |

新写的 Makefile、Python/启动脚本、测试与文档同样采用 GPL-3.0-only。Cargo.lock 只有本工程，无第三方 Rust crate。SBI ABI 依据 [RISC-V SBI 原始规范](https://github.com/riscv-non-isa/riscv-sbi-doc)，不是复制其实现。

QEMU、OpenSBI、GDB 和系统动态库来自 Ubuntu 官方软件源，仅用于开发环境；它们的二进制和许可证包未复制入 Git。下载包的固定版本与 SHA-256 在 tools/ubuntu-packages.lock，`.tools/` 完全忽略。

UMI 和 Maturin 只做工程/设计阅读，未复制代码、依赖库、镜像或固件，阅读范围见 docs/research.md。以后导入任何第三方模块，应同时更新本表、源文件头与设计文档，说明基础版本、许可证、实际修改及其作用。
