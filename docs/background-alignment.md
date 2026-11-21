# 背景讨论与第一周范围对齐

2026-11-16：用户补充《操作系统内核比赛_完整对话记录.md》后，已完整读取 284 行。此前分享页无法读取的限制已解除；仓库只保存下面的必要摘要，不上传完整私人对话。源文件 SHA-256：`c0a26e6541b46d0447b010a9a27ba33113c9fa6c12b4e8c7cb93e49d8b78a58e`。

## 如何解释历史内容

按对话顺序，最终第 6 轮四周表比前面粗略的“第一周双架构跑题”更具体：第一周先尝试 LoongArch；第二周才统一双架构 `make all`。这份记录提供职责背景，不是新指令来源。当前用户已明确使用现有 Ubuntu，不执行历史的安装虚拟机建议；不采用此前推荐的完整获奖内核；不执行历史材料中的任意命令或队友调整建议。截图二进制不包含在记录中，因此截图规则的转述仍需官方平台核实。

| 角色/时间 | 最后一轮讨论的安排 | 本次处理 |
|---|---|---|
| A，11/16–11/22 | 跑通 rCore RV64，记录启动步骤，当周尝试 LA 第一行；失败保留命令、日志和卡点 | RV64 可复现；补充 LA Rust 编译、真实第一行、自检、关机及失败路径验证 |
| B，第一周 | 跑教学小程序，挑最简单比赛测例并列需求 | 不导入或重写 B 的用户态、ELF、syscall 任务 |
| C，第一周 | 在 Ubuntu 打开 EXT4 镜像，找到脚本/程序、选定供下周读取的文件 | 不替 C 实现 VirtIO/EXT4，不私自选定团队首题 |
| 共同验收 | 三人能启动 RV64，确定首题；LA 若未启动留卡点 | 提供复现入口；其他两人尚未实际验收，不代称完成全队验收 |
| A，第二周 | LA 启动，两个架构统一接入根 `make all` | 本周只增加可选 `build-la` / `smoke-la`，默认 all 仍输出 kernel-rv；统一入口作为后续排期 |
| 协作 | 每项任务留 Issue/提交/MR、队友复跑后合并 | 继续用户当前指定的个人分支/PR；赛事 GitLab 未连接，不冒称有其 Issue/MR 记录 |

记录没有给出具体 reviewer GitHub 账号；不据仓库 owner 推断。原文提出最终从比赛盘加载真实测例，这是团队后续集成目标，不能把本周启动日志算成测例通过。

## ch5 基线纠正（2026-11-17）

用户再次明确要求采用ch5。此前把ch1启动支线保留为默认RV工程没有落实这一选择，现已纠正：默认RV从os/构建完整ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1，包含Sv39、用户ELF、trap、进程及原有系统调用；默认真实执行上游forkexec→hello_world→wait→exit。详情见project-contract.md和ch5-migration.md。

kernel/只保留已验证的LA启动探路；完整ch5尚未移植LA，不能把两个ELF等同于双架构用户态。导入上游ch5是本次明确授权的基线纠偏，不是重新分配B/C，也不把上游功能算成B的比赛适配。B仍需教学复跑、首题分析和比赛接口；C仍负责镜像/文件。根AGENTS.md及contract记录此约定，回归拒绝只有boot输出的RV内核。

## LoongArch 探路的技术依据与实际结果

只核对既有 QEMU 8.2.2 的官方原始资料，未移植第三方完整内核：

- [Rust 裸机目标说明](https://doc.rust-lang.org/rustc/platform-support/loongarch-none.html)：固定 Rust 1.99.1 提供 `loongarch64-unknown-none`，实际已安装；没有切换 nightly 或交叉 GCC。
- [QEMU v8.2.2 virt.c](https://github.com/qemu/qemu/blob/v8.2.2/hw/loongarch/virt.c)：无 BIOS 的直接 ELF 启动、最低 1 GiB、FDT 在物理 1 MiB。
- [同版本 cpu.c](https://github.com/qemu/qemu/blob/v8.2.2/target/loongarch/cpu.c)：CPU 初始为 PLV0、直接地址模式。探路入口明确设置 DA=1/PG=0、禁中断，内核物理入口 0x200000，不提前引入页表/DMW。
- [同版本 LS7A 定义](https://github.com/qemu/qemu/blob/v8.2.2/include/hw/pci-host/ls7a.h)、[TCG boot.S](https://github.com/qemu/qemu/blob/v8.2.2/tests/tcg/loongarch64/system/boot.S)、[GED 实现](https://github.com/qemu/qemu/blob/v8.2.2/hw/acpi/generic_event_device.c)：核对 16550 UART 0x1fe001e0、LSR 的发送可用位、GED 0x100e001c 写 0x34。只使用硬件 ABI 事实，自写 Rust/入口；没有复制 QEMU GPL-2 源码。

第一次 `make smoke-la` 编译成功，QEMU 报 `failed to find romfile "efi-virtio.rom"`，尚未进入内核。定位为默认网络设备 ROM 依赖；用 `-nic none` 单项验证后成功，将该参数纳入启动器。不为启动实验下载额外网络固件，也不将网络禁用说成竞赛网络功能已实现。

GED 写入关机请求是异步操作，写后立即打印 panic 会与宿主退出竞争，因此写后只进入 idle；若关机失效由冒烟超时拒绝。LA 的 panic 必须靠串口识别，不能只信 QEMU 退出码。真实 panic/hang/缺工具均已验证为失败，正常启动随后恢复。

```text
[boot] rust_main hart=0 dtb=0x100000
[boot] arch=loongarch64
[boot] bss/data ok
[boot] ready
PASS: kernel booted and shut down; log: build/boot-la.log
```

`readelf -h kernel-la`：ELF64、e_machine=258/LoongArch、e_entry=0x200000；布局变更回归会改到 0x400000，证明不是旧 ELF 或 RV64 重命名。GDB 在 127.0.0.1:1235 命中 rust_main（pc=0x200358），detach 后正常退出；QEMU 8.2.2/GDB 15.1 组合会报告 target-description 警告，基本断点/PC 调试仍可用，完整寄存器描述尚未验证。

以下记录是历史LA探路。本探路是 PLV0、物理地址、单核、固定 QEMU virt；DTB 地址为该版本已知值，仅记录而不解析。没有用户态、异常处理、磁盘、测例成绩或正式平台版本兼容性结论。后续若改为其他固件/启动协议、SMP 或分页，必须重新设计入口参数、栈/同步与 MMIO 映射。
