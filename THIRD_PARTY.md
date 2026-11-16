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
| kernel/src/entry-loongarch64.S、loongarch64.rs、kernel/linker-loongarch64.ld | 本团队新增平台探路 | 保留共用 rCore 衍生段/栈结构；自行实现 PLV0 直接地址入口、UART 与 GED。仅依据 QEMU v8.2.2 和 ISA 的硬件 ABI，未复制 QEMU 或获奖内核实现；原始资料及验证见 docs/background-alignment.md |

新写的 Makefile、Python/启动脚本、测试与文档同样采用 GPL-3.0-only。Cargo.lock 只有本工程，无第三方 Rust crate。SBI ABI 依据 [RISC-V SBI 原始规范](https://github.com/riscv-non-isa/riscv-sbi-doc)，不是复制其实现。

QEMU、OpenSBI、GDB 和系统动态库来自 Ubuntu 官方软件源，仅用于开发环境；它们的二进制和许可证包未复制入 Git。下载包的固定版本与 SHA-256 在 tools/ubuntu-packages.lock，`.tools/` 完全忽略。

UMI 和 Maturin 只做工程/设计阅读，未复制代码、依赖库、镜像或固件，阅读范围见 docs/research.md。以后导入任何第三方模块，应同时更新本表、源文件头与设计文档，说明基础版本、许可证、实际修改及其作用。

补充背景后已知历史团队功能建议为 ch5；本启动 PR 仍明确以已验证 ch1 为基础，不伪称导入完整 ch5，原因与 B/C 边界见 docs/background-alignment.md。用户完整对话记录未上传到仓库。

质量拓展：两架构致命异常入口/独立应急栈、共用诊断、ELF/验收/演示工具为本次新增。CSR 与异常编号依据 [RISC-V supervisor ISA](https://docs.riscv.org/reference/isa/v20260120/priv/supervisor.html)、[LoongArch Volume 1](https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html)；未复制其文本或实现。asciicast 输出格式依据官方 v2 规范，视频字体和 FFmpeg/Pillow 仅是宿主可选依赖，不打包入 Git。Docker 基础镜像为 Canonical 官方 ECR 发布物，digest 与来源见环境文档。
