# 第三方来源、固定版本与团队适配

更新：2026-11-17。当前功能基线为 **rCore-Tutorial-v3/ch5**；此前ch1启动验收保留为Git历史，不继续充当默认RV功能底座。

## rCore ch5

- 上游：[rcore-os/rCore-Tutorial-v3](https://github.com/rcore-os/rCore-Tutorial-v3)，分支ch5，固定提交 [`a55bd5598a19cd5878af9bd8211540cff48dd4d1`](https://github.com/rcore-os/rCore-Tutorial-v3/tree/a55bd5598a19cd5878af9bd8211540cff48dd4d1)，2026-07-03。
- 原样导入范围：上游跟踪的os/和user/，65个源码/配置文件；原文件SHA-256及路径见tools/rcore-ch5-source.json。上游固件、IDE/CI配置与构建产物未导入。根LICENSE保留GPLv3原文，rCore衍生代码采用GPL-3.0-only，原作者权利保留。
- 独立原版验证：现有Rust1.99.1编译，QEMU8.2.2/OpenSBI1.7执行官方TEST=1对应教学程序，11项正常和1项预期失败均正确，退出0。不是本届比赛成绩。

| 文件范围 | 实际适配 |
|---|---|
| os/src/mm、task、trap、syscall、sync；user/src | 完整保留ch5教学逻辑：Sv39、ELF、用户态、进程和原有syscall；加来源头。程序均是上游复用，不记作本队新写的比赛功能 |
| os/build.rs、os/src/main.rs | 应用表生成改到OUT_DIR；从根target读取实际ELF，initproc别名选择forkexec/usertests/原initproc；跟踪环境与每个ELF，不覆盖原程序；启动标志和故障注入，include链接脚本使改布局触发重链 |
| os/src/entry.asm、linker-qemu.ld | 基于ch5布局，带回已有A的gp/屏蔽中断/16KiB应急栈/早期异常向量补丁，保留trampoline；正常后ch5 trap接管stvec |
| os/src/lang_items.rs、task/mod.rs | 统一PANIC诊断，真实PID1退出时记录退出码后沿用SBI关机；未伪造用户测试输出 |
| os/src/mm/address.rs、frame_allocator.rs、memory_set.rs；sync/up.rs；task/pid.rs、processor.rs；trap/mod.rs | 当前Clippy的文档/contains/自动解引用/同型转换等兼容修正；schedule标为unsafe并明确调用前提；只允许上游教学构造器new_without_default风格，Rust warnings仍deny |
| os/.cargo、os/Makefile、user/Makefile | 明确链接脚本与根入口；取消编译时自动安装工具；依赖锁定/离线；用户库include链接脚本使布局变化触发重建；保留原有user程序源码 |

2026-12-18，B 在上述 ch5 的 `os/src/mm` 和 `os/src/task` 基础上调整 RV 的帧初始化、只读 ELF 整页复用、Sv39 批量页表遍历、派生与退出回收。新增的 [RV 隔离测试](scripts/test-b-exec-pages.sh) 使用团队自写的 [测试程序](tests/fixtures/b_exec_pages.c) 和现有系统调用头文件，无新增第三方依赖。

2026-12-19，B 基于上列 ch5 固定版本和团队实现，修改 RV 的线程组轮转、内核栈与陷阱帧移除、Sv39 私有映射和按需分配的地址范围。双架构共用线程创建参数检查、描述符表查找和堆内保护页替换。LA 调整借用进程槽的扫描、唤醒及匿名页初始化。代码和独立回归探针均使用 Codex 辅助编写，沿用 GPL-3.0-only。未引入第三方实现或修改测试盘。

同日 B 扩展 RV 内核驻留窗口对小块 RAM 文件读写和向量写入的处理，沿用团队用户缓冲校验、配额、时间戳和文件表机制。新增文件事件、部分读写及跨页故障回归。使用 Codex 辅助编写，沿用 GPL-3.0-only。

同日 B 沿用 ch5 和团队实现，扩展 RV 受限驻留窗口的 RAM 文件定位与向量读写、空设备读写、信号屏蔽和健壮锁链表登记。私有匿名零页首次写入复用现有缺页处理，批量丢弃保留页权限。使用 Codex 辅助编写代码和独立测试，沿用 GPL-3.0-only，未新增依赖或改动比赛测试程序。

2026-12-22，B 在团队现有 ch5 驻留窗口和共享 VFS 上调整 RV 零设备及空设备的检查顺序，沿用原有权限、通知与跨页检查。新增独立用户态回归，使用团队已有的系统调用头文件。代码与测试由团队使用 Codex 辅助编写，沿用 GPL-3.0-only，无新增外部依赖。

2026-12-23，B 使用 Codex 辅助，根据本队小读写的双架构对照，为 LA 增加已校验单页的内存设备读写路径和独立回归。复用现有的权限、通知和描述符检查，跨页及定位读写仍用原有路径。未引入外部实现或新依赖。

2026-12-23，B 使用 Codex 辅助，将团队已有的批量复制实现复用到常规内存文件页，保留原有权限检查、页边界、错位处理和尾部处理，未引入外部源码或依赖。

2026-12-23，B 使用 Codex 辅助排查 RV64 连续创建线程时的退出积压，参考已登记的 musl 源码中 pthread_create.c 对线程链表锁的使用，在本队 futex 显式唤醒路径复用原有就绪队列轮转。独立编写连续创建和统一回收回归，沿用仓库内的 RV64 musl 及补丁，未引入新的第三方代码或依赖。

2026-12-23，B 根据本队内核的指令采样，使用 Codex 辅助独立实现 RV64 的标量内存填充和非重叠复制循环，并在保护页之间验证最终内核的指令。沿用 RV64 调用约定，未新增外部源码或依赖。

2026-12-23，B 使用 Codex 辅助，根据本队两架构的路径解析指令采样，在共享 VFS 的已校验页内分块复制文件名并核对目录前缀。采用通用的逐字节零值检测方法，独立实现并增加首个 NUL、中文路径、截断输入与前缀差异测试。LA 将快照与目录前缀比较分别保留为独立函数，减少在陷阱返回路径中的重复展开。保留原有字符校验和逐次查找末级目录项的约束，未引入外部源码或依赖。

各Rust/汇编/链接脚本文件头记录完整ch5提交及本次适配时间。逐文件原始哈希可用于对照原版；后续改动以Git diff为准，不伪称仍是原样源码。

额外兼容修正：os/src/syscall/fs.rs按SBI legacy规范把usize::MAX（-1）识别为无输入，保留有效NUL，修复OpenSBI1.7下交互shell空闲时喷出0xff并分配失败。应用枚举只取.rs及main.rs目录，与Cargo自动发现一致。监督器/恢复显式固定入口和profile；混合运行工作流在同一make内串行，普通双架构all保持并行。以上均有实际失败回归与修复记录。

2026-11-18：A 的 ch5 基线（`f7720f9`）增加 Sv39 用户地址范围、叶页表项和读写权限检查及其系统调用接入；教学套件使用独立的 Cargo 输出与 ELF。B 在 #5 中补充了控制台读写的错误返回、边界行为及用户态回归。

2026-11-21 处理 ch5 评审意见。`exec` 用有界缓冲区读取用户程序名。`waitpid` 检查完整退出码缓冲区并写回后才回收子进程。两条路径复用 Sv39 用户页权限检查。

## Cargo依赖

[依赖索引](docs/dependencies.md)按名称和版本列出 38 个离线包，分别标出根目录、os 和 user 三份锁文件的收录情况。vendor 保留原始源码、许可证、包清单和校验文件。编译使用 `--locked --offline`。下文按引入时间记录各组件的来历，版本与许可汇总以索引和原包为准。

2026-11-27 的可选 `net-platform` 启用 [smoltcp v0.12.0](https://github.com/smoltcp-rs/smoltcp/tree/v0.12.0)（0BSD）的以太网、IPv4、TCP、UDP。双架构锁文件固定同一版本。新增离线包为 smoltcp 0.12.0、byteorder 1.5.0（Unlicense/MIT）、cfg-if 1.0.5、hash32 0.3.1、heapless 0.8.0、stable_deref_trait 1.2.1（以上四项 MIT/Apache-2.0）和 managed 0.8.0（0BSD）。vendor 保留原始包源码、许可证和校验值，评测恢复清单从同一份 vendor 生成。双架构 VirtIO 网卡、队列与帧适配为团队 GPL-3.0-only 代码，寄存器及队列按 [OASIS VirtIO 1.2](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html) 实现。

## 早期LA启动探路

kernel/仅为LoongArch单核启动、UART/GED、早期致命异常与关机，尚非完整ch5移植。共用启动组织曾衍生自[rCore ch1@85fe952](https://github.com/rcore-os/rCore-Tutorial-v3/tree/85fe952a04c4b671fef1beb2f470591ae7ea5123)，GPL；平台硬件ABI依据QEMU8.2.2/LoongArch原始规范自写，未复制完整获奖内核。旧RV ch1的entry/SBI/linker已从当前默认工程删除。

SBI/ISA事实依据[RISC-V SBI规范](https://github.com/riscv-non-isa/riscv-sbi-doc)、[RISC-V supervisor ISA](https://docs.riscv.org/reference/isa/v20260120/priv/supervisor.html)、[LoongArch Volume1](https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html)。旧来源与实验见历史周报及background-alignment；UMI、Maturin仅阅读，未复制。

2026-11-23 A 增加 `kernel/src/la/`。PCI 地址表按 QEMU v8.2.2 `include/hw/pci-host/ls7a.h`，分页、直接映射窗口和异常 ABI 按 LoongArch Volume 1，VirtIO capability 按 OASIS VirtIO 1.2。参考队友 PR #9 的 PLV0 直接映射与 PLV3 入口设计，本实现使用独立的 4 KiB 页表、BAR 分配器及可返回 Rust 的 trap 上下文。镜像仅作为外部复现输入。

RV 教学回归仍核对原来的 PID 和输出。把 `forkexec` 父子并发时的行和 `hello_world` 问候行各通过一次 `write` 提交，避免任务切换将 PID 和正文分开。

第二周双题集成沿用本队 B 的 ELF 校验、系统调用与串行运行策略，以及 C 的只读块设备和 EXT4。RV 的引导批次复用 rCore ch5 进程与调度接口，LA 的磁盘执行复用 A 的共享 trap、分页和 BAR/DMA。两架构的 ELF 均从固定历史原盘读取，镜像和样本的摘要见 `tools/*fixture.json`。

2026-12-21，B 根据 A 的 LS7A 实时钟诊断和团队实验补丁，使用 Codex 辅助修订启动校时及[独立回归](scripts/test-b-la-rtc.sh)。沿用本队 `constant_clock` 计数器限制等待时间，UTC 与亚秒仍取自 LS7A。A 的方案参考了 [SapientOS 的单调时钟截止时间](https://gitlab.eduxiji.net/T2026104869913133/oskernel2026-t2026104869913133/-/blob/3f6c951701f0bd54124fdcaaf9e0fb73ca04d986/arch/loongarch64/clock.c#L111-157)。本轮核对了 [QEMU 9.2.1 的 RTC 寄存器](https://github.com/qemu/qemu/blob/v9.2.1/hw/rtc/ls7a_rtc.c)。新增实现和探针沿用 GPL-3.0-only，未移入外队源码、判分脚本或新增依赖。

## 工程与工具

团队新增Make/Python/测试/文档采用GPL-3.0-only；AGENTS与project-contract记录用户选择和分工。QEMU/OpenSBI/GDB来自Ubuntu官方包，只用于环境，不把其二进制入Git。Docker使用Canonical官方Ubuntu镜像摘要；视频只回放实际捕获输出，字体/FFmpeg/Pillow不打包。私人对话全文、构建缓存、ELF、镜像、日志和视频均不入Git。

## B 的用户实验及 C 读盘桥接（2026-11-17）

- B新增hello_b/exit_b/b_user_tests、日志监督与初始栈/受限ELF解析属于本队适配，GPL-3.0-only；原ch5进程/trap/syscall仍属上游复用。
- os/src/disk/ext4.rs、virtio_blk.rs复用本队C分支881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b，保留模块来源。只增加ch5路径说明、单次DMA所有权Send说明等集成适配；不更换文件系统实现或称B重新实现。
- os/src/disk/mod.rs与board映射为ch5桥接；memory_set/task/main增加可选磁盘首题入口和检查。默认教学路径不替换，LA无用户态移植。
- scripts/firstcase.py的串口hex解码改自同一C提交scripts/disk_smoke.py；先核原盘SHA，再验证guest实际读取字节与执行过程。
- 历史官方镜像仅作为本地输入，原始ELF未修改且不提交二进制；地址/哈希见tools/firstcase-fixture.json。自建栈探针源码在tests/fixtures/firstcase_stack.rs，明确不是官方程序或成绩。

2026-11-23，按公开评测脚本的挂盘参数适配 RV legacy MMIO 与 LA PCI 传输。驱动在设备提供 `VIRTIO_BLK_F_RO` 时才协商此特性，只暴露原有读取接口并只提交 `VIRTIO_BLK_T_IN`。启动参数依据 oscomp/autotest-for-oskernel 固定提交 `d1bb3a3c`，未导入评测器实现。试验使用从 Ubuntu 软件包提取的 iPXE ROM，仓库不分发固件。 [公开脚本](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339)

C 的 LA 独立读盘探针以 GPL-3.0-only 提供。沿用本队 RV 探针的串口字节记录格式、现有 PCI/DMA/VirtIO/EXT4 实现和宿主解码逻辑。宿主调用 e2fsprogs 的 `debugfs` 作只读对照，本轮 Ubuntu 包为 `1.47.0-2.4~exp1ubuntu4.1`。工具与导出的盘内文件由运行环境提供。

## C 的扩展磁盘验收

新增共享 VFS、RAM 工作区、管道和宿主工具采用 GPL-3.0-only。EXT4 按 Linux 公开盘面格式扩展原团队实现。Linux syscall 数据布局按 RV/LA 使用的 UAPI 校对。两架构沿用原块设备驱动。公开评测器固定到 `d1bb3a3c4b27274e196a2648518525c1a304e339`，由宿主在独立 checkout 执行原脚本。镜像、评测器源码、构建产物和实跑日志均为外部输入或本地产物。 [EXT4 目录](https://www.kernel.org/doc/html/latest/filesystems/ext4/directory.html) · [Extent 格式](https://www.kernel.org/doc/html/latest/filesystems/ext4/ifork.html) · [Linux stat UAPI](https://github.com/torvalds/linux/blob/v6.12/include/uapi/asm-generic/stat.h) · [公开评测器](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339)

11 月 28 日续作的 `kernel/src/la/constant_clock.rs` 复用 A #18 固定提交的 `frequency()` 和 `ticks()`。LA 块请求采用团队原有 RV 五秒期限。位置向量和时间戳实现在团队共享 VFS 中自写，ABI 对照 Linux v6.12。合成探针、目录索引和批量运行器采用 GPL-3.0-only。 [A 的时钟实现](https://github.com/Xujunteng/OSKernel2026nailong/blob/cd5a56b8ebd3e7a0eaad19a8b95b24f3a22cb169/kernel/src/la/timer.rs) · [Linux 位置向量 ABI](https://github.com/torvalds/linux/blob/v6.12/fs/read_write.c#L1060-L1145) · [Linux utimensat ABI](https://github.com/torvalds/linux/blob/v6.12/fs/utimes.c#L75-L155)

## C 的历史盘挂载续作

新增的只读 FAT32 读取器和 MBR 分区检查为团队独立实现，遵循 Microsoft FAT 盘面规范。盘内探针、分区副本生成器及挂载生命周期管理采用 GPL-3.0-only。宿主使用现有的 dosfstools 和 util-linux 生成、核对镜像。历史原盘、FAT 分区、镜像副本与串口日志均为本地输入或产物。 [Microsoft FAT 盘面规范](https://www.pcjs.org/documents/papers/microsoft/MS_FAT_OVERVIEW_103-2000-12-06.pdf)

C 第三轮在既有 GPL-3.0-only 块驱动增加 VirtIO 1.2 节 5.2 的 OUT/FLUSH 请求和缓存失效。FAT32 写入继续使用第二轮的盘面格式与分区解析，新增代码按 GPL-3.0-only 提供。原盘及公开判分器固定为第二轮版本，运行器只从原盘调用脚本。 [OASIS VirtIO 1.2](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html)

2026-11-28，A 按 [OASIS VirtIO 1.2 §4.1.4、§5.4](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html) 自行实现 LoongArch PCI 熵设备轮询驱动，复用本仓库的 BAR 与 DMA 接口。无新增第三方源码或依赖。

RISC-V 盘内 UDP 复用 A 的以太帧适配、VirtIO 队列和 MMIO 传输代码（GPL-3.0-only）。`os/Cargo.lock` 固定 smoltcp 0.12.0（0BSD）。此构建启用 IPv4、以太网、IP 回环、UDP 和动态缓冲区。系统使用 QEMU 用户网络的默认来宾地址 10.0.2.15/24 和网关 10.0.2.2。[A 的固定提交](https://github.com/Xujunteng/OSKernel2026nailong/tree/cd5a56b8ebd3e7a0eaad19a8b95b24f3a22cb169) · [smoltcp 上游](https://github.com/smoltcp-rs/smoltcp/tree/v0.12.0)

网络依赖沿用 A 的原版 vendor（byteorder、cfg-if、hash32、heapless、managed 和 stable_deref_trait）。`alloc` 特性使 Cargo 额外解析可选的 defmt 依赖。对应发布包的版本和 SHA-256 来自 `vendor/smoltcp/Cargo.lock`，包括 defmt 0.3.8、defmt-macros 0.3.7、defmt-parser 0.3.4、proc-macro-error 和 proc-macro-error-attr 1.0.4、syn 1.0.109、thiserror 和 thiserror-impl 1.0.56、version_check 0.9.4。vendor 保留源码及许可证，原包 SHA-256 与逐文件 SHA-256 保存在各包的 `.cargo-checksum.json`，评测恢复清单由 `python3 scripts/restore_judge_cargo.py --capture` 生成。

RISC-V 盘内 TCP 沿用同一版本 smoltcp 及上述网卡适配，启用 `socket-tcp`。回环与 VirtIO 使用相同的 TCP 状态机，本地接口为监听队列、文件描述符收发和关闭保留各连接的 smoltcp socket。

2026-12-22，B 结合本队定长请求与响应的计数，使用 Codex 辅助改进已有的 TCP 用户缓冲区校验、用户态数据复制和 RV 陷入返回。RAM 文件页保留原有的复制粒度。LA 对少量任务使用等价位图，保留实时调度、信号和轮转策略。新增[跨页收发回归](tests/fixtures/b_stream_window.c)和[运行脚本](scripts/test-b-stream-window.sh)沿用本队 A 的静态客体头文件和本队测试环境。改动按本仓库 GPL-3.0-only 授权，未引入第三方协议栈代码或修改赛题。

2026-12-23，B 用 Codex 辅助复核本机网络唤醒与多任务延迟，改进 LA 既有候选位图的多字扫描。保留同一份快照、轮转次序和唤醒判断，增加跨字回绕回归。未引用外部代码，未增加依赖。

2026-12-19，B 在共享 IPv4、RV ch5 文件等待队列和 LA 阻塞调用重试路径实现本机 TCP 握手结果检查、按连接唤醒、按需收发窗口、相邻小写入合并、分段复制与端口保护。回环设备的 TCP_MAXSEG 按本仓 smoltcp 0.12.0 两端 SYN 使用的 IPv4 MTU 和首部长度推导。RV 在内核可执行区中将编译器自带的内存复制等函数集中放在独立跳板之后的页首，TCP 跨环读取直接分段写入目标缓冲。另调整 UDP 队列满时的让出行为、pselect 位图遍历和团队自测。使用 Codex 辅助编写，沿用 GPL-3.0-only，未引入新依赖，未改动 smoltcp、测试盘和判分器。

同日，B 继续用 Codex 辅助改进 RV 用户页校验及 LA 等待线程的描述符复核。LA 跨页传输在权限预检后对齐的整页复用本队已有的页复制函数。本机 TCP 在进入 TIME_WAIT 后保留至多 128 组端点和地址复用标记，与仍在发送数据或 FIN 的连接分开管理。

同日，B 在上述实现上使用 Codex 辅助编写本机 TCP 已建立连接的有界接收队列、UDP 载荷存储复用、RV 本机应答等待及回归测试。队列使用现有 smoltcp 的公开环形缓冲接口，握手、未接收连接、外部网卡和连接关闭仍由原协议栈处理。未修改第三方库或引入外部代码。

同日，B 在团队已有的 RV 和 LA 短系统调用路径中接入本机 TCP、UDP 连续收发。仅复用已验证的驻留页和原收发队列，保留页故障、唤醒和背压处理。LA 对本机 UDP 的相邻反向传递记录一次调度提示，沿用既有 Socket 身份及阻塞读者唤醒，不改变调度优先级。使用 Codex 辅助编写实现和回归用例，沿用 GPL-3.0-only，未增加外部依赖。

2026-12-20，B 在团队已有 smoltcp 协议栈和本机有界接收队列上使用 Codex 辅助，为 RV 和 LA 的标量读实现受检查前缀与后续分段拷贝。LA 在连接双方都曾实际读过数据、短写令队列变为可读时沿用团队 UDP 读者的唤醒方式，以配对的 Socket ID 匹配实际等待者，继续由原调度器选取任务。设计对照了[啥队的用户缓冲复制](https://gitlab.eduxiji.net/T2026104869913069/os-project/-/blob/f21a14a488b30c13d62a1149d024d3627078b4aa/kernel/linux_socket.c#L331)和[cips-1 的环形队列](https://gitlab.eduxiji.net/T2026116539914039/cips-1/-/blob/84fb82275c76087eb416df7451a62edeea32e7c8/kernel/loopback.c)。未引入外队代码或新依赖。

同日，B 对照 [cips-1 的本机载荷传递](https://gitlab.eduxiji.net/T2026116539914039/cips-1/-/blob/84fb82275c76087eb416df7451a62edeea32e7c8/kernel/loopback.c)，在单核同步 Socket 读写中复用本次已验证的至多两段用户页地址。RV 带地址的普通 UDP 收发在等待重试时重新验证描述符和页面。借鉴按接收队列字节计费的做法，将 UDP 单包上限与未设置缓冲区时的接收配额分开，默认接收配额从一个最大报文扩大到两个，按现有伙伴块计费，在多队列接近共享存储上限时及时通知调度。两项均为团队在 Codex 辅助下独立编写，沿用 GPL-3.0-only，未修改依赖或移入外队源码。

同日，B 用 Codex 辅助将本队 RV 带地址 UDP 的普通系统调用页检查复用于 LA。继续使用各自的地址翻译，重试时重新核对端点与所有页，保留原有唤醒和超时处理。无新增依赖。

同日，B 用 Codex 辅助对本队 UDP 载荷回收做独立调整。仅当移除一个更小的空闲块就能放下刚刚消费完的报文时才替换。数据交给新接收者以前仍须完整覆盖，套接字配额、全局上限与包数不变。无新增依赖。

同日，B 用 Codex 辅助依据本队诊断调整 UDP 的空闲块保留量。排队与空闲仍合计限于 LA 512 KiB、RV 2 MiB。仅提高 LA 活跃期可保留的空闲量至 384 KiB，任一 UDP 套接字关闭时清理超过原上限的空闲集合，最后关闭时全部清理。无新增依赖。

2026-12-23，B 使用 Codex 辅助，依据仓库内 [smoltcp 0.12.0 的 TCP 实现](vendor/smoltcp/src/socket/tcp.rs)（0BSD）检查连接重置、关闭与重新监听的行为。在本队本机 TCP 路径中独立实现空闲缓冲区的容量匹配和预算回收，并编写反复建连、半关闭、端口占用和数据隔离的双架构来宾测试。协议栈源码、许可和原始出处均保留，未新增依赖。

2026-12-23，B 使用 Codex 辅助，基于本队 RV64 驻留系统调用的批内文件描述符缓存，减少重复获取偏移地址的开销。双架构对照后仅保留 RV64 改动，未引入外部代码或依赖。

2026-12-23，B 使用 Codex 辅助，在本队 RV64 与 LoongArch64 的 rt_sigaction 及 RV64 的 rt_sigprocmask 入口复用本次调用已检查的用户缓冲区，补充独立的重叠、权限和跨页回归。系统调用号及信号字段沿用本队原有 Linux ABI 实现，未引入外部代码。

2026-12-23，B 使用 Codex 辅助，根据本队内核指令采样独立实现 LoongArch64 的标量 memset，保留工具链的复制函数。扩展本队 [内存原语回归](scripts/test-b-kernel-memory.sh) 以检查 LA 填充边界，无新增外部实现或依赖。

2026-12-24，B 使用 Codex 辅助，依据本队 LA 进程切换和访存记录，缩小普通进程退出时的页表失效范围，并复用本队已有的分组复制函数处理固定私有页。扩展本队 [虚拟内存回归](scripts/test-b-vm-reap.sh)，覆盖跨进程私有写入、共享文件、槽位复用与截断。无新增第三方代码或依赖。

2026-12-23，B 使用 Codex 辅助，在本队 RV64 内核的标量 memset 和 memcpy 中加入 1 KiB 对齐分块循环。沿用现有 ABI 和分组访存顺序，未引入第三方实现。

LA 本机 IP 设备沿用 [smoltcp 0.12.0 的回环设备](vendor/smoltcp/src/phy/loopback.rs)及其 Device、TxToken、RxToken 接口（0BSD）。仅在原分配块有余量时将大报文起点错开一页，避免收发环与报文缓冲的地址转换缓存冲突。定位时对照本地 QEMU 9.2.1 的 [tlb_index](https://gitlab.com/qemu-project/qemu/-/blob/v9.2.1/accel/tcg/cputlb.c) 及[默认缓存配置](https://gitlab.com/qemu-project/qemu/-/blob/v9.2.1/include/exec/cpu-defs.h)。未移植 QEMU 代码。延续本队 GPL-3.0-only，未修改依赖、外部网卡路径、原盘或判分器。

为核对只读 TCP_MAXSEG 与 TCP_CONGESTION 的职责，查阅了[别急我在自旋队的套接字选项分发](https://gitlab.eduxiji.net/T2026106999912729/oskernel2026-spin/-/blob/32eaebfce521028e0b0289a5561378072c8c83d2/os/src/syscall/net.rs)。仅对照接口边界，没有移植外部代码。网卡对端的协商值未由当前依赖公开，继续报告不支持。

B 的盘内 stat 复用 C 在 #24 提交的 /dev/null 字符设备、设备号编码和原生读写测试。在 B 的 RISC-V 命名空间中将该设备与已有的 /dev/shm 注册到同一个目录；进程有效身份与 ELF 辅助向量使用相同的 UID 和 GID。[C 的原提交](https://github.com/Xujunteng/OSKernel2026nailong/commit/b0271cb93066e250e38626ca53cbe9eeeaac4d7e)

2026-11-29，B 扩展既有 RV 资源限制模块，支持进程级 RLIMIT_NOFILE、fork 继承及线程共享。ABI 对照 [Linux v6.12 kernel/sys.c](https://github.com/torvalds/linux/blob/v6.12/kernel/sys.c) 和 [asm-generic/resource.h](https://github.com/torvalds/linux/blob/v6.12/include/uapi/asm-generic/resource.h)，未复制实现。新增独立用户态探针及运行脚本采用 GPL-3.0-only，无新增第三方依赖；比赛原盘与判分器不变。范围和 C 的分配接口见 [B 资源限制交接](docs/b-rlimit-nofile.md)。

2026-11-29，B 在 RV 磁盘内核实现每线程的 robust futex 链表登记、查询和普通互斥锁的退出清理。内核和独立探针使用本项目的用户页检查、线程和 futex 等待队列，采用 GPL-3.0-only。ABI 参照 [Linux v6.12 系统调用](https://github.com/torvalds/linux/blob/v6.12/kernel/futex/syscalls.c) 和 [退出时的锁处理](https://github.com/torvalds/linux/blob/v6.12/kernel/futex/core.c)，未引入外部实现或依赖。

2026-11-29，B 为 RV disk-suite 的首次装载和 exec 增加 Linux `AT_RANDOM`。本机 QEMU virt 通过设备树 `/chosen/rng-seed` 注入启动种子。内核复用项目内的 SHA-256，使用 HMAC-SHA-256 对每次装载的独立计数生成 16 字节。RV uname 分别报告目标 Linux ABI 版本和 Nailong 项目版本。内核改动及用户态回归探针采用 GPL-3.0-only，无新增依赖或外部实现代码。[Linux ELF 初始栈](https://github.com/torvalds/linux/blob/v6.12/fs/binfmt_elf.c) · [QEMU 8.2.2 的启动种子](https://github.com/qemu/qemu/blob/v8.2.2/hw/riscv/virt.c#L955-L981) · [HMAC 规范](https://www.rfc-editor.org/rfc/rfc2104)

2026-11-29，B 为 LoongArch 历史盘静态 glibc 程序接入原有 PT_TLS 模板校验、AT_PHDR 和 AT_RANDOM，扩展有界程序映像与页表，并实现按页 mprotect 和私有地址空间 fork 的子 TID 写回。AT_RANDOM 来自团队已有 VirtIO RNG 驱动。原盘 BusyBox 与 Lua 的 GNU ABI note 均为 Linux 5.19.0。新增代码与用户态边界探针由团队按 GPL-3.0-only 编写，无新增依赖。参考 [Linux ELF 栈布局](https://github.com/torvalds/linux/blob/v6.12/fs/binfmt_elf.c)、[Linux mprotect](https://github.com/torvalds/linux/blob/v6.12/mm/mprotect.c) 和 [Linux clone 与 mm_release](https://github.com/torvalds/linux/blob/v6.12/kernel/fork.c)。在本地 LA suite 用 `--la-entropy` 挂载随机数设备，运行 `scripts/test-b-exec-random.py --arch la` 和 `scripts/test-b-la-process.py` 可分别核对随机数据、进程与映射语义。

2026-11-29，B 为 LoongArch 引入 Stephan Mueller 的 Jitterentropy Library 3.7.0，固定提交 `e783cf1c450bce4d72f95c9f9c84546a6094976a`。`third_party/jitterentropy/` 保留上游的公开头文件、采集与健康检查、GCD 校准和 SHA3/XDRBG 实现，源文件未经修改。本项目采用上游提供的 BSD 三条款选项，版权、条件和免责声明见该目录下的 LICENSE 和 LICENSE.bsd。团队以 GPL-3.0-only 编写的 `kernel/src/la/jitter/` 提供 LoongArch `rdtime.d` 读时钟、固定内存区和有界的单次启动采集。该时钟用于测量指令和内存访问的耗时变化。内核使用上游启动及连续健康检查，在 QEMU 环境中质量还须结合原始时间差的测量评估。所有采集源文件按上游要求关闭优化，由本地 GNU 交叉编译器离线构建。[上游版本、接口和虚拟化说明](https://github.com/smuellerDD/jitterentropy-library/tree/e783cf1c450bce4d72f95c9f9c84546a6094976a) · [上游许可证](https://github.com/smuellerDD/jitterentropy-library/blob/e783cf1c450bce4d72f95c9f9c84546a6094976a/LICENSE)

LA 与 RV 共用仓库里的 `fdt 0.2.0-alpha3`（MPL-2.0）解析设备树。QEMU 9.2.1 的 LoongArch virt 机型创建 `/chosen/rng-seed` 时调用宿主随机源。LA 分页前读取该属性并清除原始字节，后续沿用项目已有的 HMAC-SHA-256 派生函数。[fdt 源码](https://github.com/repnop/fdt) · [QEMU 9.2.1 的启动种子](https://github.com/qemu/qemu/blob/v9.2.1/hw/loongarch/virt.c#L314-L333)

2026-11-29，B 在 RV 磁盘内核接入 ELF 程序请求的动态解释器。装载器将启动地址及辅助向量交给原盘 musl；共享库重定位、符号解析和动态 TLS 均由该用户态解释器完成。文件私有映射复用团队已有的 VFS 和 ch5 页框。新增适配及边界测试采用 GPL-3.0-only。历史盘的 musl 和测试程序仅用于只读运行，无新增第三方代码或依赖。[Linux ELF 装载与辅助向量](https://github.com/torvalds/linux/blob/v6.12/fs/binfmt_elf.c) · [RISC-V ELF ABI](https://github.com/riscv-non-isa/riscv-elf-psabi-doc/blob/master/riscv-elf.adoc)
2026-11-29，A 参照 [OASIS VirtIO 1.2 §4.2、§5.4](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html) 为 QEMU virt 的 RISC-V 平台适配 MMIO 熵设备。驱动沿用团队 #26 的单请求 DMA、短读和超时隔离思路，无新增第三方依赖。

LA musl libctest 的装载、进程资源、线程和信号适配沿用本队的 RV 磁盘内核、LA 页表及用户态切换代码，团队新增部分采用 GPL-3.0-only。LA 套接字复用仓库已有的 smoltcp 0.12.0（0BSD）、buddy_system_allocator 0.6.0（MIT）和团队的 VirtIO PCI 网络驱动。原盘 BusyBox ash、musl 解释器和测试文件由只读镜像提供。Linux 原生 LoongArch 信号帧按用户态 ABI 布局实现。[LoongArch UAPI](https://github.com/torvalds/linux/tree/v6.12/arch/loongarch/include/uapi/asm) · [依赖许可证](docs/dependencies.md)

2026-12-22，B 使用 Codex 辅助，在团队既有的页框清零、RV 陷入返回路径上减少重复工作，新增独立的 [线程与匿名页测试](tests/fixtures/b_pthread_reuse.c)、[LA 等待路径改动的双架构回归](tests/fixtures/b_futex_quiet.c) 及[运行脚本](scripts/test-b-pthread-reuse.sh)。新增代码按本仓库 GPL-3.0-only 授权。测试离线复用本仓库已有的 LA musl 1.2.5 源包及补丁和外部 RV GNU 工具链，授权沿用各自原文，未引入第三方实现或更改赛题。

2026-12-20，B 使用 Codex 辅助，在团队 LA 单核用户态入口和匿名映射管理器上独立实现数据页首次访问重试。设计参考 [cips-1 的单页对失效说明](https://gitlab.eduxiji.net/T2026116539914039/cips-1/-/blob/84fb82275c76087eb416df7451a62edeea32e7c8/DESIGN.md)，指令语义核对 [LoongArch 卷一 §4.2.4.7](https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html) 和 [Linux v6.12 的 LA TLB 处理](https://github.com/torvalds/linux/blob/v6.12/arch/loongarch/mm/tlb.c)。只在同一用户根、单个非全局匿名叶项、原调度期限内重试，保留 VM 普通处理。未移入外队或 Linux 的代码、二进制和依赖，新增实现沿用 GPL-3.0-only。

B 针对合入 #131 后的新主线更新了该路径。LA 首次缺页成功后，在下一次驻留系统调用前丢弃该批次的读写翻译，保留原指令、LSX 上下文和硬件期限。RV 沿用已合并的批内用户根及软件翻译失效机制，只在分配器已有的借用中检查空闲帧。内存压力留给普通缺页路径。使用 Codex 辅助，未新增依赖。

2026-11-29，B 在 RV 磁盘内核原有的 ch5 页表与页框分配器上实现私有匿名零页和 fork 写时复制，使用 Sv39 为内核保留的 RSW 位。System V 共享内存登记、映射和探针为团队新增代码，采用 GPL-3.0-only。接口与结构体布局对照 Linux v6.12，未引入第三方实现。历史盘内的 iozone 3.506 和 musl 仅作只读验证。[Linux shm 实现与 ABI](https://github.com/torvalds/linux/blob/v6.12/ipc/shm.c) · [RISC-V supervisor 规范](https://docs.riscv.org/reference/isa/priv/supervisor.html)

2026-11-29，RV 磁盘内核为只读历史盘内的 LP64D musl 程序提供对应用户态解释器。运行库来自 musl.cc 的 riscv64-linux-musl-cross 工具链（GCC 11.2.1 20211120），随库标记为 musl 1.2.2-git-50-gb76f37fd。仓库随附 SDK sysroot 中未经修改的 `third_party/musl-rv64/libc.so`。RV 的 official 构建在嵌入前校验其 SHA-256 `0e8d838333fb961d00f40ae687552640f69b98c7225f7d89d782982f4dcd4ac5`。对应 musl 源码固定于 `b76f37fd5625d038141b52184956fb4b7838e9a5`，完整上游快照和 COPYRIGHT 位于 `third_party/musl-rv64/`，快照 SHA-256 为 `b65870590770e068c41d6f19d04f65588d52c546360bba78a72d67ac17e62903`。musl 以 MIT 为主，其他组件条款见上游 COPYRIGHT。运行库供用户态执行，新增 VFS、ABI 校验和离线安装脚本由团队编写。比赛镜像、测试二进制和交叉编译器由本地环境提供。[上游 musl 源码](https://git.musl-libc.org/cgit/musl/commit/?id=b76f37fd5625d038141b52184956fb4b7838e9a5) · [SDK 校验清单](https://musl.cc/SHA512SUMS) · [复跑与 VFS 交接](docs/b-rv-musl-file-ltp.md)

2026-11-29，LA musl iperf 适配沿用仓库已有的 smoltcp 0.12.0、回环设备、字符设备和启动熵源。socket 选项、UDP 分发、LA 会话与 pselect6/ppoll、调度时间片和探针由团队按 GPL-3.0-only 编写。历史盘中的 ESnet iperf3 作为未修改的用户程序运行；竞赛制盘代码固定于 `4b40ee92`，公开判分器固定于 `d1bb3a3c`。未新增第三方实现或构建依赖。[Linux socket 选项](https://man7.org/linux/man-pages/man7/socket.7.html) · [Linux pselect6](https://man7.org/linux/man-pages/man2/pselect.2.html) · [复现与判分口径](docs/b-la-musl-iperf.md)

2026-11-29，RV cyclictest 的用户态 ABI、FIFO 派发、时钟与内存驻留适配及探针由团队按 GPL-3.0-only 编写，复用本仓 rCore ch5 调度入口、既有单 hart 定时器、RTC 和 Sv39 映射。历史盘 rt-tests、hackbench 与公开判分器只用于验证，均保持原样，未新增构建依赖。[Linux v6.12 调度接口](https://github.com/torvalds/linux/blob/v6.12/kernel/sched/syscalls.c) · [Linux v6.12 内存锁定](https://github.com/torvalds/linux/blob/v6.12/mm/mlock.c) · [测试分工与复现命令](docs/b-rv-musl-cyclictest.md)

RV lmbench 的 Linux pselect6、CPU 用量记账、ITIMER_REAL 和同步用户页故障适配及专项探针由团队按 GPL-3.0-only 编写，复用仓库已有 fd 就绪、定时器、进程与信号帧。未引入外部实现或依赖，比赛盘中的 lmbench 程序、脚本和独立的公开判分器用于只读验证。[Linux v6.12 select 实现](https://github.com/torvalds/linux/blob/v6.12/fs/select.c) · [RISC-V Linux 信号 ABI](https://github.com/torvalds/linux/tree/v6.12/arch/riscv/include/uapi/asm) · [复现与指标口径](docs/b-rv-lmbench.md)

2026-12-02，RV glibc 用户态的 `libgcc_s.so.1` 从 GCC 11.4.0 源码随内核离线编译。原盘 `entry-dynamic.exe` 标记为 Ubuntu GCC 11.4.0，原盘 libc 与动态解释器为 glibc 2.35。构建使用 GNU/Linux RISC-V 交叉 GCC、配套的 glibc 开发头文件和链接器；可用 `RV_GLIBC_CC` 指定编译器。GCC 上游文件保留各自的版权声明，其运行库文件按文件头适用 GPLv3+ 及 GCC Runtime Library Exception 3.1 等条款。所有采用的源码、目标配置头和许可证均在 `third_party/rv-glibc-libgcc/` 的源码包内。项目编写的离线构建脚本及 VFS 接入采用 GPL-3.0-only。[源码与选取说明](third_party/rv-glibc-libgcc/README.md) · [GCC 11.4.0](https://gcc.gnu.org/gcc-11/) · [GCC 运行库例外](https://www.gnu.org/licenses/gcc-exception-3.1.html)

2026-12-02，LA 拆分安装的 glibc 运行库适配复用团队已有的 EXT4 读取与易失工作区符号链接，按 GPL-3.0-only 编写。解释器、libc、libm 和测试程序均从比赛盘读取。[路径与复现](docs/b-la-musl-libctest.md)

2026-12-02，LA 的 futex 掩码等待和唤醒按 Linux 接口语义由团队编写，复用本仓的线程队列、timespec 检查、RTC 和单调计数器。双架构探针基于已有 RV 探针扩展。[原盘定位与复现](docs/b-la-musl-libctest.md)

LoongArch 的 GNU 用户态 `libgcc_s.so.1` 从 GCC 13.2.0 源码随内核离线编译。源文件、目标配置、glibc 与 Linux 开发头、构建清单及各组件许可证位于 `third_party/la-glibc-libgcc/`。GCC 运行库适用各文件头声明的 GPL 条款与 GCC Runtime Library Exception 3.1，glibc 和 Linux 头文件保留各自的版权与使用条件。团队编写的构建脚本和 VFS 接入采用 GPL-3.0-only。原盘 glibc 负责加载和解析共享库。[来源、校验和复现](third_party/la-glibc-libgcc/README.md)

2026-12-16，A 调整 LA 运行库的离线编译方式。对 GCC 13.2.0 `fixed-bit.c`，同一模式的运算一起编译，类型转换每 32 项生成一个临时编译单元，每次展开后清除模板宏。上游源码归档、校验值和许可不变。构建仍核对全部带版本导出和 glibc 依赖。

2026-12-03，RISC-V 进程组和会话系统调用，以及按进程组发信号和等待子进程的逻辑，由团队按 Linux 接口语义编写，复用仓库的 PID 句柄、进程表、信号和等待队列。未增加第三方源码或依赖。[Linux 进程组和会话接口](https://github.com/torvalds/linux/blob/v6.12/kernel/sys.c) · [按组等待](https://github.com/torvalds/linux/blob/v6.12/kernel/exit.c)

2026-12-03，LA iozone 的用户映像、按需匿名页、写时复制与 System V 共享内存由团队在已有 LA 页表和 VM 实现上扩展，采用 GPL-3.0-only。RV 与 LA 共用原有 RV 的 asm-generic 64 位 IPC 元数据布局和验证，测试复用仓库的 RV 用户态探针。原盘 iozone 和解释器用于本地验证。[原盘复跑](docs/b-rv-musl-iozone.md) · [Linux 共享内存接口](https://man7.org/linux/man-pages/man2/shmat.2.html)

2026-12-04，C 的 RAM 普通文件创建与双架构映射同步为团队 GPL-3.0-only 实现。创建权限掩码和 msync 参数、映射范围语义对照 Linux v6.12。探针为本队源码，原盘 LTP 未改动。 [Linux 文件创建](https://github.com/torvalds/linux/blob/v6.12/fs/namei.c) · [Linux 映射同步](https://github.com/torvalds/linux/blob/v6.12/mm/msync.c)

LA 的分目录 musl 安装缺少标准 PT_INTERP 入口时，内核提供从 musl 1.2.5 源码离线构建的 LP64D 动态解释器。源包和 COPYRIGHT 位于 third_party/la-musl，与历史盘 libc 版本相同。依照 Linux 的按线程调度接口，四个 sched_* 包装函数通过 musl 的内部 syscall 宏调用内核并转换 errno。该适配沿用 musl 的 MIT 许可。原盘的程序、libc 文件和已有解释器条目均保留。源包 SHA-256 为 a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4。[musl 1.2.5 源码](https://musl.libc.org/releases/musl-1.2.5.tar.gz) · [发行说明](https://www.openwall.com/lists/musl/2024/03/01/2) · [Linux 调度接口](https://man7.org/linux/man-pages/man2/sched_setscheduler.2.html)

2026-12-07，共享 VFS 的创建掩码、访问标志、目录读取和文件复制，以及对应的宿主断言，沿用本项目 GPL-3.0-only 许可。语义按 Linux 接口文档及 v6.12 ABI 核对。pre-20250615 盘内原题和固定公开判分器仅用于原样验证。 [Linux umask](https://man7.org/linux/man-pages/man2/umask.2.html) · [Linux faccessat2](https://man7.org/linux/man-pages/man2/access.2.html) · [Linux v6.12 文件复制 ABI](https://github.com/torvalds/linux/blob/v6.12/fs/read_write.c#L1574-L1635)

2026-12-08，第四轮 procfs、OFD 锁、设备节点和跨挂载硬链接由团队在现有 VFS 上实现，采用 GPL-3.0-only。RV CPU 参数读取复用既有 FDT 解析器，LA 常量计时参数复用本队 `constant_clock`。设备号的磁盘编码对照 Linux v6.12。原盘 ELF 和脚本只作为运行输入。 [Linux proc_pid_status](https://man7.org/linux/man-pages/man5/proc_pid_status.5.html) · [Linux proc_pid_mounts](https://man7.org/linux/man-pages/man5/proc_pid_mounts.5.html) · [Linux OFD 锁](https://man7.org/linux/man-pages/man2/fcntl_locking.2.html) · [Linux mknod](https://man7.org/linux/man-pages/man2/mknod.2.html) · [Linux v6.12 EXT4](https://github.com/torvalds/linux/blob/v6.12/fs/ext4/inode.c)

C 第三轮的 tmpfs 和命名 FIFO 自写并复用团队 RAM/VFS 和管道队列。挂载、只读重挂载和 FIFO ABI 对照 Linux 文档与 v6.12 源码。LTP 20240524 用例通过原始只读测试盘回放，未导入用例源码或测试盘内容。 [Linux tmpfs](https://docs.kernel.org/filesystems/tmpfs.html) · [Linux v6.12 FIFO](https://github.com/torvalds/linux/blob/v6.12/fs/pipe.c) · [LTP 20240524](https://github.com/linux-test-project/ltp/tree/20240524)

2026-12-15，B 将 RV LP64D 补充解释器改为用仓库已有的 musl 源包 b76f37fd5625d038141b52184956fb4b7838e9a5 离线构建，校验源包 SHA-256 后应用团队编写的 [参数检查补丁](third_party/musl-rv64/clone-arguments.patch)，沿用 musl 的 MIT 许可。clone 函数在汇编向新栈写入之前拒绝空回调或空栈，原始系统调用保留 fork 语义。参考 [clone 接口](https://man7.org/linux/man-pages/man2/clone.2.html)。沿用原有 RV GNU/Linux 编译器，保留旧 SDK 预编译文件作为历史对照，不再用于构建。盘内原程序、脚本、运行库和已有解释器条目不变。

同日，LA 继续使用原有 musl 1.2.5 源包和 MIT 许可。团队编写的 [clone 回调补丁](third_party/la-musl/linux-clone.patch) 经现有 CLONE_VM 汇编入口传递显式请求的线程标志和退出清零地址。仅允许同时具备 VM 与 SIGHAND 的线程，仍拒绝 CLONE_SETTLS。此类低层回调与调用者复用 TLS，不提供独立的 pthread 运行环境，应仅使用不依赖线程局部状态的操作。双架构内核新增的父进程归属和工作目录共享逻辑沿用仓库 GPL-3.0-only。使用 Codex 辅助实现及验证，未导入其他参赛队代码。

2026-12-18，A 在 RV LP64D 补充解释器使用的同一份 musl 源包（`b76f37fd5625d038141b52184956fb4b7838e9a5`）上增加[调度查询补丁](third_party/musl-rv64/sched-queries.patch)。参考团队已有的 [LA 实现](third_party/la-musl/linux-scheduler.patch)，仅将 sched_getparam 与 sched_getscheduler 转发到 Linux 系统调用，沿用 musl 的 MIT 许可和 [COPYRIGHT](third_party/musl-rv64/COPYRIGHT)。保留归档摘要校验和只读原盘，不替换已有解释器。使用 Codex 辅助编写。

2026-12-15，B 在上述 RV musl 源包（b76f37fd5625d038141b52184956fb4b7838e9a5）上增加 [epoll 参数检查](third_party/musl-rv64/epoll-size.patch)。LP64D 补充解释器在调用 epoll_create1 前对非正的 size 返回 EINVAL。沿用离线源包校验及 MIT 许可，未改测试盘文件。使用 Codex 辅助编写。

2026-12-16，B 在 RV 的 b76f37fd5625d038141b52184956fb4b7838e9a5 和 LA 的 musl 1.2.5 源包上共用 [LP64 消息补丁](third_party/musl-message.patch)。补丁沿用 musl 的 MIT 许可，版权与条款见 [RV COPYRIGHT](third_party/musl-rv64/COPYRIGHT) 和 [LA COPYRIGHT](third_party/la-musl/COPYRIGHT)。离线构建仍校验原始归档。补充解释器用同进程 process_vm_readv 处理 recvmmsg 的两个填充字和 sendmsg 的消息头、控制数据，保留原有长度转换与取消点。内核的同进程向量复制、回环状态查询、TCP 发送错误处理和独立探针由团队按 GPL-3.0-only 编写，使用 Codex 辅助。未引入依赖，未替换测试盘文件。跨进程复制和回环状态修改未实现。

2026-12-17，B 在 RV 补充解释器的原有 musl 源包（固定提交 `b76f37fd5625d038141b52184956fb4b7838e9a5`）上应用自写的 [nice 错误转换补丁](third_party/musl-rv64/nice-errno.patch)，沿用 [MIT 许可](third_party/musl-rv64/COPYRIGHT)。仅在 nice 调用受限时将 setpriority 的 EACCES 转为 EPERM。双架构的优先级查询、权限和继承按 [Linux v6.12 系统调用](https://github.com/torvalds/linux/blob/v6.12/kernel/sys.c)、[调度接口](https://github.com/torvalds/linux/blob/v6.12/kernel/sched/syscalls.c) 和 [能力检查](https://github.com/torvalds/linux/blob/v6.12/security/commoncap.c) 自写，使用 Codex 辅助。未修改原始归档、赛题或镜像。普通任务时间片仍未按 nice 加权。

## LoongArch64 普通内存复制与填充

2026-12-24，B 使用 Codex 辅助，根据本队内核的采样结果和已有 RV64 复制函数，独立编写龙架构的非重叠复制实现，并扩展已有的填充实现。对齐的 512 字节块分组传送，零碎区域单独处理。入口沿用本队已有的 LSX 使能与陷入现场保护。对照 [LoongArch ELF ABI](https://loongson.github.io/LoongArch-Documentation/LoongArch-ELF-ABI-EN.html) 和 [LLVM 的 LoongArch 调用约定](https://github.com/llvm/llvm-project/blob/main/llvm/lib/Target/LoongArch/LoongArchCallingConv.td) 核对寄存器使用。没有引入外部实现、库或新构建选项。

扩展本队的内核内存回归，在隔离的来宾程序中直接执行最终内核的叶函数指令。包含填充字节截断和零长度测试。复制时源区间只读，源和目标两侧均设保护页，逐一检查不同长度、16 种起始偏移、目标前后哨兵与返回值。赛事镜像、测试负载、时钟和判分均未修改。

## LoongArch 本地模拟器对照

2026-12-13，`tools/qemu-9.2.1-la-pnx.patch` 针对 [QEMU v9.2.1 的 target/loongarch/cpu.c](https://gitlab.com/qemu-project/qemu/-/blob/v9.2.1/target/loongarch/cpu.c)，原文件 © 2021 Loongson Technology Corporation Limited，补丁沿用 GPL-2.0-or-later。仅把 PNX 移到无需重新取指更新 BADI 的异常路径。[QEMU 源包](https://download.qemu.org/qemu-9.2.1.tar.xz) SHA-256 为 `72874fe9c395ced0c7fd7c22c43744072697f7ee1926a72237bd81784b2faf62`。没有引入 QEMU 二进制。仅用于开发机上独立构建和对照，默认构建、比赛内核和原始模拟器均不应用该补丁。见 [复跑说明](docs/a-la-nx-wait.md)。

2026-12-18，B 单独移植团队提交 `cec7243` 的 [LA musl 主程序文本重定位补丁](third_party/la-musl/main-textrel.patch)，使用上述 musl 1.2.5 固定源包及 MIT 许可。仅在启动时处理有 DT_TEXTREL 的主程序绝对符号重定位。目标字须对齐且位于加载段内，非可写页先临时改为读写、不可执行，完成后恢复原权限。保留原有调度、克隆和消息补丁。

团队另在 ch5 进程链路分开管理 RV 用户进程号与内核栈映射槽。LA 重新适配团队 `4ec7567`、`9ab7cfc` 的线程栈和私有匿名映射思路，复用已验证的高地址物理内存。文件读取在现有权限检查后复制，未引入旧版绕开检查的 resident_io 入口。无新增第三方依赖。

2026-12-18，A 在上述 rCore ch5 的 RV 磁盘程序链路扩展只读 EXT4 代码页复用，主程序与解释器分别选取映像。在团队已有的常驻陷入路径和 VFS 中共用 RAM 节点属性查询与 stat 编码。新增回归由团队编写，无新增第三方源码或二进制。详见 [RV 回归记录](docs/a-abc-trap-cost.md)。

2026-12-20，C 在 #129 复用本队 B 的 [私有零页检查](https://github.com/Xujunteng/OSKernel2026nailong/commit/a37ec0ed041a0ef0618feecb34faa3b8453937bb) 与 [重试协议](https://github.com/Xujunteng/OSKernel2026nailong/commit/a37bc86ea1db6f36e787664aa4acb452c09388ba)，接入 ch5 的驻留陷入入口，增加批内软件翻译失效和可执行页写出、原指令重试探针。沿用 GPL-3.0-only，无新增依赖。

同日，C 复用本队 B [#128 的 udp_large 探针与 LA 链接地址](https://github.com/Xujunteng/OSKernel2026nailong/tree/8f7844df5d64d215570bbc70ad7ecf423a350c8f)，保持原报文、边界和逐字节断言。LA 上下文与信号帧按交叉工具链的 Linux LoongArch asm/sigcontext.h 中 LSX 布局自写，保存 32 个完整向量。未引入外部实现。

C 同时沿用 #127 的空设备及零设备权限检查（同一 a37bc86e），把跨页预检和实际传输接入 FastRamFd 分派，移除对只读用户源构造可变引用的做法。

## cyclictest 和 lmbench 的设计参考

2026-12-22，B 在团队既有的 RV 双根页表、LA 备用页表和匿名管道路径上，增加未变映射的切换复用和[独立回归](scripts/test-b-pipe-switch.sh)。保留原调度、权限检查和地址翻译失效处理。RV 阻塞读醒来后按当前文件表、关闭计数及队列身份重新确认端点，复用原有整页预检和复制。新增[跨页、信号、短读和权限回归](tests/fixtures/b_pipe_pages.c)，通过同一脚本的 `--pages` 参数运行。团队按 GPL-3.0-only 编写，使用 Codex 辅助，未引入外部代码、二进制或依赖。

2026-12-19 查阅下列公开实现和上游行为。团队在现有 ch5、LA 单核内核及共享 VFS 上独立设计并编写实现与测试，未引入这些仓库的源码、二进制或新的依赖。

- [SapientOS 的唤醒路径](https://gitlab.eduxiji.net/T2026104869913133/oskernel2026-t2026104869913133/-/commit/8faeefba)和[别急我在自旋的空闲等待](https://gitlab.eduxiji.net/T2026106999912729/oskernel2026-spin/-/commit/3897aaf4)提供了检查最早截止时间和空闲调度的思路。团队在两端按实际运行时间扣减 FIFO 预算。
- [青天小老爷的短管道](https://gitlab.eduxiji.net/T2026104869913314/oscontest/-/commit/0f118a5f)和[路径解析](https://gitlab.eduxiji.net/T2026104869913314/oscontest/-/commit/71c70e18)以及 [Gensokyo 的 lmbench 记录](https://gitlab.eduxiji.net/T2026145329913079/gensokyo/-/blob/d8b430bc9a7afc668b631f487d7e521904bf626a/docs/stages/2026-12-14-phase26-lmbench.md)用于定位 IPC 与文件操作成本。
- [lmbench lat_fs](https://github.com/intel/lmbench/blob/master/src/lat_fs.c)、[lat_sig](https://github.com/intel/lmbench/blob/master/src/lat_sig.c) 和 [QEMU 9.2.1 访存行为](https://github.com/qemu/qemu/blob/v9.2.1/target/riscv/csr.c)用于核实测量边界与地址空间切换成本。原盘复跑方法见[专项记录](docs/a-cyclic-lmbench.md)。
- [C 的 LA 联合分支实现 f967ef96](https://github.com/Xujunteng/OSKernel2026nailong/commit/f967ef96bbe22be6f1968b02c7949002a3f4889f) 为本仓库团队代码。#130 复用其中的 LSX 上下文保存方式和信号帧布局，在共用的 FrameState 中处理普通投递、常驻投递与返回，另加跨页回退和寄存器逐位校验。

## RV 临时根表与管道等待

2026-12-24，B 使用 Codex 辅助，依据本队单核内核的本地指令采样，在原有两张临时页表和管道就绪代数的基础上独立实现。RV 为临时根表固定预留 128 KiB，每次失效后重新核对映射。短管道只在私有文件表、读队列唯一且就绪变化连续时缩小查找范围，实际唤醒仍复核事件。扩展本队主机测试和自建来宾程序，检查轮换、超时、共享文件表和重复读端。沿用仓库 GPL-3.0-only，未引入外部代码、二进制或依赖。

## 短文件生命周期与属性查询

2026-12-21 查阅 [Gensokyo 的 lmbench 优化记录](https://gitlab.eduxiji.net/T2026145329913079/gensokyo/-/blob/764aea4a3cdebbb3afbde1a8aa7b9b257d2cc10c/docs/stages/2026-12-16-phase30-lmbench-sprint-and-latfs-quota.md#L12-26)。参考了在目录查找时保存删除位置、检查配额对吞吐测量影响的思路。在本仓库的 RAM 目录冲突链上独立实现位置检查、单次调用内的复用和回归测试，未引入对方源码、二进制或依赖。对照方法见[双架构复核记录](docs/a-lmbench-file-lifecycle.md)。

2026-12-22 复核 #134 时查阅 [IOzone 手册第 9 页](https://www.iozone.org/docs/IOzone_msword_98.pdf#page=9)、[LTP 20240524 的 mmap3](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/mem/mtest06/mmap3.c#L70-L185) 和 [LTP 测试框架](https://github.com/linux-test-project/ltp/blob/20240524/lib/tst_test.c#L1569-L1590)，用于核对多进程停止计量、映射失败清理与定时退出条件。调度、共享映射与回归均在本仓库独立实现，未引入外部代码或依赖。

2026-12-24，B 使用 Codex 辅助，根据本队双架构驻留系统调用的本地指令统计，优化同一不可抢占窗口内的 RAM 普通文件删除。仅复用打开文件、进程映像、FIFO 和回环块设备均未持有 RAM 对象的检查结果。每次重新核对目录项、权限、挂载、监听、链接数、映射和页引用。沿用本队合成盘的系统调用封装，新增独立的打开后删除、同名重建、跨进程持有、硬链接和映射回归。未引入外部实现、依赖或测例内容。

## 双架构 futex_waitv

2026-12-22 查阅 [Linux futex2 用户 ABI](https://docs.kernel.org/userspace-api/futex2.html) 核对 24 字节等待项、最多 128 项、FUTEX_32、私有标志、绝对时限和索引返回。两架构沿用本队的 futex 键、时钟与阻塞队列独立实现，未引入外部代码或依赖。单核下先复制描述符并校验所有被等待的字，再一次性进入等待态。唤醒、超时或信号中断后整组退出等待，重排队保留原下标。

本地 `make test-platform-waits` 的双架构来宾探针验证错误参数、已过期和实际到期的超时、共享页上的第二个等待字被重排后唤醒并返回下标 1、其余等待项无残留。原盘 LTP 另行核对。RV 的兼容版本仍为 4.15.0-nailong，LTP 20240524 在执行 waitv 用例之前检查 5.16 最低版本，故 RV 的该组三项仍为 TCONF。没有修改 uname 或测试程序。

## 双架构信号帧的对齐与跨页复制

2026-12-24，B 使用 Codex 辅助，依据本队在 RV64 与 LoongArch64 上的指令采样和原有信号帧布局独立实现。对齐内核栈上的临时副本，沿用各架构的寄存器、浮点状态、备用栈、屏蔽字和返回地址检查。龙架构在同一不可抢占窗口内逐页检查私有映射，全部满足条件后才复制，缺页或其他映射仍交回原流程。

独立小盘探针沿用本队的系统调用头文件。测试 16 字节对齐的帧边界、嵌套信号和返回屏蔽字，不修改赛事测试或判分。未引入新的第三方代码或依赖。

## RV RAM 文件数据映射的描述符分配

2026-12-24，B 使用 Codex 辅助，依据本队 lmbench 本地采样和已有的延迟映射设计独立实现。只对初始为只读或读写的 RAM 文件映射分批。批内只共享固定地址的存储，每个页槽独立持有缓存引用或私有帧。分组申请失败回退到逐页申请，fork 不共享可变页描述符。沿用官方 nightly 的可失败分配接口。扩展本队自建来宾测试，覆盖 2 MiB 页表边界、保护页、局部解除映射、写时复制、回收和文件截断。未引入第三方代码或依赖。

在同一末级页表内一次定位相邻槽位，按页保留独立的延迟文件描述符。首次读取仍以原有预取上限、权限、文件身份、连续偏移和缓存状态为界。

## LA 映射位图与连续页回收

2026-12-24，B 使用 Codex 辅助，在本队已有的 LoongArch64 映射所有权位图和硬件页表区间清除接口上实现。只处理确实有归属的连续槽，逐页保留文件页、匿名页和共享内存的引用回收。将已有的 RV 映射边界探针扩展到 LA，并补充空洞和局部替换测试。未引入第三方代码或依赖。

## LA 单块读取与预读扇区边界

2026-12-24，B 使用 Codex 辅助，依据本队 LoongArch64 的磁盘请求和用户缺页记录，复用现有 VirtIO 缓冲区及设备独立的扇区缓存。只将块对齐的单块读取归入能完整读出的窗口。已覆盖盘尾、逆序取块、字节内容与写后失效。未引入第三方代码或新依赖。

## LoongArch64 进程切换与私有管道唤醒

2026-12-24，B 在 Windows、WSL2 Ubuntu 24.04 下使用 OpenAI Codex 辅助分析本队内核的页表切换、管道等待和本地 UDP 接收端调度，编写代码并核对测试结果。依据本队原有的设备树解析、页表组、等待位图及 VFS 队列实现。合成盘回归沿用本仓库的 `a_wait_guest.h`，以真实子进程检查页表淘汰、同地址隔离、端点别名和退出后复用。未引入第三方代码或新依赖。
