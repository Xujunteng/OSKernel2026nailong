# 第一周 A 交接记录

日期：2026-11-16。用户授权的第一周启动/公共基础目标已经实施；原讨论中 A/B/C 具体分工尚未取得，不能宣称覆盖了原讨论里所有 A 职责。

## 目标与完成情况

| 验收项 | 实际结果 |
|---|---|
| 可复现 Rust/rCore 环境 | Rust 1.99.1、RISC-V 目标、固定上游提交；Ubuntu QEMU/OpenSBI/GDB 版本及包 SHA-256；原生用户目录工具准备已执行 |
| 清晰的最小工程 | kernel/、scripts/、tests/、tools/、docs/；GPL LICENSE、THIRD_PARTY 与源文件头 |
| 编译与真实启动 | ELF64 RISC-V、入口 0x80200000；串口进入 rust_main，自检通过、ready、正常退出 |
| 统一入口 | 根 Makefile 提供 all/build/run/clean/debug/gdb/env/check/test/smoke |
| 最小冒烟 | 检查启动标记及顺序、panic、非零退出、启动错误和超时；日志落盘；超时清理进程组 |
| 交接与文档 | README、环境/排错、规则调研、获奖作品阅读、AI 使用说明与本记录 |
| 协作 | 独立个人分支，提交后开 PR，等待人工 review；不更新 main、不自行合并 |

交付分支：`feat/a-week1-bootstrap`；[PR #1：完成 A 第一周 Rust/rCore 启动基线](https://github.com/Xujunteng/OSKernel2026nailong/pull/1)，已创建，等待队友人工 review，未合并。实现提交 [`49328ec`](https://github.com/Xujunteng/OSKernel2026nailong/commit/49328ec9c31c60820e15e5cf4412082234e7b020)、链接脚本重建修复 [`6a5265c`](https://github.com/Xujunteng/OSKernel2026nailong/commit/6a5265ca0b12466b80357b14086b60aff67483bd)、Cargo 输出目录修复 [`5636af6`](https://github.com/Xujunteng/OSKernel2026nailong/commit/5636af68a59f2556949a73bf6c176e98f8247c42)。使用 GitHub 连接器发布，远程各提交源码 tree SHA 与本地已验证版本逐一一致；本地任务分支已对齐远端提交，原 review 提交保留在本地备份分支。没有修改 main，未猜测 reviewer 或开启自动合并。

## 实际验证与证据

以下为实际运行记录摘要，未编辑/伪造内核日志。运行产物仅保存在忽略的 build/；队友可执行相同命令重新生成。

| 命令/检查 | 结果 |
|---|---|
| 固定上游：在 ch1/os 执行 `cargo +1.99.1 build --release` 后以相同 QEMU/OpenSBI 运行其 ELF | 成功，`[kernel] Hello, world!`，正常关机；初次 offline 因尚无 sbi-rt 缓存失败，联网准备后通过 |
| `python3 scripts/setup_ubuntu.py` | 12 个固定 Ubuntu 包逐个 SHA 校验后解压；无 sudo，无系统包升级 |
| `make check` | rustfmt、Clippy（-D warnings）、10 个冒烟器子进程测试、链接布局和 Cargo 环境覆盖共 2 个构建回归、实际 QEMU 启动均通过 |
| 干净 Git 源码导出后 `make check` | 在独立 /tmp 目录重新编译，无原 target、Git 元数据或构建日志；显式复用已验证 QEMU/SBI，正常通过 |
| `readelf -h -l kernel-rv` | ELF64 / RISC-V，入口 0x80200000，RX/R/RW 段；不是把 raw bin 冒充 ELF |
| `make smoke FEATURES=boot-panic LOG=build/panic.log` | 预期失败，实际输出 `[boot] PANIC`；make 返回 2、冒烟器返回 1 |
| `make smoke FEATURES=boot-hang TIMEOUT=1 LOG=build/hang.log` | 预期失败，即使已有 ready 也因 1 秒超时拒绝，终止 QEMU |
| `make smoke QEMU=/nonexistent/week1-qemu LOG=build/missing-qemu.log` | 预期失败，启动命令返回 127，并输出缺失路径 |
| `make smoke SBI=/nonexistent/week1-sbi LOG=build/missing-firmware.log` | 预期失败，明确提示固件不可读 |
| 正常 `make check` 恢复 | 再次通过，未遗留失败 feature 的 kernel-rv |
| `make debug` 等效 QEMU `-S -gdb tcp:127.0.0.1:1234` + GDB batch | 命中 rust_main：pc=0x802003b6，a0=0，a1=0x87e00000；detach 后 QEMU 返回 0 |

实测正常串口末尾：

```text
[boot] rust_main hart=0 dtb=0x87e00000
[boot] bss/data ok
[boot] ready
PASS: kernel booted and shut down; log: build/boot.log
```

实际排错：沙箱无法访问宿主代理/DNS、禁止 GDB 本机 socket，获准宿主执行后可用；sudo 需要密码，故仅解压官方包。首次 GDB 验证脚本期待错误的提示文本，改为实际 `Breakpoint 1,` 后确认成功，没有将该脚本失败算作内核通过。还在独立目录复现了 Cargo 未追踪 linker.ld 导致旧 ELF 被复用的问题；新增先失败的回归测试，以匿名 include_bytes 常量加入 rustc dep-info，修复后仅改链接地址即可触发重链接且测试通过，没有新增宿主构建依赖。私有 Git 本机无 HTTPS/SSH 认证，但连接器可读取真实 tree/commit；通过 GitHub Git Data 导出原始提交并核对 SHA，建立以 `e5846829283169a136849d49e98608ac44dbf203` 为基线的精确浅检出，不创造替代的 main 历史。原工作目录没有源码和修改。

## 与队友的接口

独立 AI 代码 review 检查了完整分支，未发现 Critical；发现一个 Important：继承 `CARGO_TARGET_DIR` 或 `CARGO_BUILD_TARGET` 时，Cargo 输出可能与 Makefile 复制路径不一致，造成成功构建却发布旧内核。已用先失败的回归实证，再显式固定 Cargo `--target` / `--target-dir`（包括清理目录），12 项测试及真实 QEMU 重新通过。该 review 只作额外质量检查，不替代队友人工 review。Docker 实跑、官方平台成绩/补充规则、后续子系统和不可读原分工不在该审查结论内，仍保留上述限制。

- 已提供且可依赖：`make all` → 根 kernel-rv；`make smoke` → 退出码/真实串口日志；rust_main(hart_id, dtb) 为裸机入口；console 输出/SBI 关机为最小平台接口。
- 启动栈区间在 sbss 之前，清 BSS 不触碰当前栈；单 hart，尚无并发输出保证。以后加入多核须重新设计栈、初始化同步及控制台锁，不能直接扩大 -smp。
- kernel/linker.ld 与 .cargo/config.toml 是当前构建接口；改地址/布局需一起 review 与重跑 smoke/GDB。禁止悄悄改变根目录产物名、feature 默认值或工具链版本。
- 页表、trap、任务、syscall、FS 等模块不在本周实现。由团队按原分工确定所属人，本记录不指定给 B/C。
- reviewer 账号未知，不能根据仓库 owner 猜测其就是负责 review 的队友。发布 PR 后等待团队指定并进行 review。

## 当前限制与下一周建议

1. 先在本届区域赛平台确认实际赛道报名及评测规格，特别是测试分支/镜像、架构组合、Rust/QEMU/SBI 版本与 make 入口。Github PR 不能替代规定的赛事 GitLab 提交。
2. 如双架构是强制项，由团队排期增加独立 LoongArch 启动；当前没有 kernel-la，未运行任何 LoongArch 测试。
3. 取得测试集后，把内核进入用户态、trap/基础 syscall 的最小闭环列为下一周候选；由已有团队分工确定负责人和接口，避免各自重复做同一子系统。
4. 未有比赛功能/性能分数，未读取 EXT4/FAT 镜像，未录制视频，未公开仓库，未接入赛事 GitLab。Dockerfile 已提供但未在本机构建，基础镜像 digest 与完整依赖锁定需实测后完善。
5. 背景分享页通过网页抓取、宿主 HTTP 与浏览器重试，始终无可读对话正文。请团队在 review 时补充原讨论 A 的职责与约定；补充前本周范围限定于用户明确授权的基础目标。
