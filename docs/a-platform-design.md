# 双架构内核的平台设计与验证

最后的奶龙队　2026 年中西部与华南区域赛　OS 内核实现赛道

成员 A　2026 年 12 月 23 日　[GitHub 8057545c](https://github.com/Xujunteng/OSKernel2026nailong/commit/8057545c0fd03976a8bea736114dab5a93b81887)　[GitLab 658f313e](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/commit/658f313ed85d22d7e3a3f823344cf8b5f6105e48)

## 1　项目背景与总体设计

### 1.1　让同一批程序在两种体系结构上运行

一条睡眠请求在 RISC-V 64（RV64）上由监管态定时器中断唤醒，在 LoongArch 64（LA64）上由本地定时器唤醒。用户程序关心的却是同一件事，即到期后能否继续执行。我们将截止时间、权限与等待结果的判定从寄存器操作中分离，使两种内核可以共用一组边界测试。

团队选择 Rust，是因为页帧、任务和设备队列都有明确的所有者，借用和类型可以约束一部分生命周期错误。页表切换、汇编入口与直接内存访问（DMA）仍须手工证明安全。RV64 从 [rCore-Tutorial-v3 第五章](https://github.com/rcore-os/rCore-Tutorial-v3/tree/a55bd5598a19cd5878af9bd8211540cff48dd4d1) 起步，复用进程、页表与陷入机制。LA64 单独实现启动和特权状态管理，保留与 RV64 相同的脚本执行接口。

### 1.2　平台与公共代码的分界

| RV64 执行路径 | LA64 执行路径 |
|---|---|
| 用户程序　musl、glibc 原盘脚本与 ELF | 用户程序　musl、glibc 原盘脚本与 ELF |
| 系统调用　ecall → trap_handler | 系统调用　syscall → __la_exception |
| 公共代码　等待向量校验、实时预算、虚拟文件系统（VFS）和脚本顺序 | 公共代码　等待向量校验、实时预算、虚拟文件系统（VFS）和脚本顺序 |
| 架构层　Sv39、任务管理器、SBI | 架构层　地址空间、任务槽、本地定时器 |
| 设备层　VirtIO MMIO、串口 | 设备层　VirtIO PCI、UART、GED |

图 1-1　两端沿列向下发起请求，向上返回结果。公共代码编入两个独立内核，运行时各自持有状态。

### 1.3　以一次启动为例

两个入口都把盘上发现的脚本交给 `official::run`。它逐项调用各架构的执行函数，等待退出或超时，再开始下一项。平台负责把扇区交给存储层，VFS 提供文件内容，装载器建立用户映射，调度器接管首个上下文。第 4、5 章分别展开用户程序与存储实现。

## 2　编译环境与双架构启动

### 2.1　固定输入与独立产物

12 月 22 日的联调使用 Ubuntu 24.04 x86_64 宿主。工程用 `rust-toolchain.toml` 固定 nightly-2025-05-20，本机复查为 rustc 1.89.0-nightly（60dabef95）及 LLVM 20.1.5。根 Makefile 分开指定目标和产物目录，清除可能替换链接脚本的外部 Rust 标志。

表 2-1　联调产物及 readelf -h 的实测结果

| 文件 | Rust 编译目标 | ELF 机器类型 | 入口地址 |
|---|---|---|---|
| kernel-rv | riscv64gc-unknown-none-elf | RISC-V | 0x80200000 |
| kernel-la | loongarch64-unknown-none | LoongArch | 0x200000 |

在干净检出的仓库根目录执行下列命令。工具链和两个裸机目标需提前安装。默认 `make all` 调用两项 official 构建，RV64 还会先构建 user/。锁文件约束版本，vendor/ 提供依赖源码。若评测检出过滤了隐藏文件，构建入口依据 tools/judge-cargo-files.json 恢复 Cargo 配置和校验文件。

```bash
export RUSTUP_TOOLCHAIN=nightly-2025-05-20
export CARGO_NET_OFFLINE=true
rustc -Vv
make -j2 official-rv official-la
readelf -h kernel-rv kernel-la
sha256sum kernel-rv kernel-la
```

### 2.2　区分构建容器和实测环境

根目录 `Dockerfile` 使用固定摘要的 Ubuntu 24.04，安装交叉编译工具、QEMU 8.2.2 和 OpenSBI 1.7，并指定 SBI 文件。默认容器命令为 `make check`。要复现离线编译，可在干净检出中显式指定构建命令。首次制镜需要访问软件源。

```bash
docker build --build-arg SOURCE_REV="$(git rev-parse HEAD)" \
  -t nailong-build .
docker run --rm --network=none nailong-build make all
```

本次只核对了容器配方与构建入口，未重新制镜。第 6 章数据取自本机 QEMU 9.2.1，RV64 用默认固件，串口显示 OpenSBI v1.5.1。两套环境的固件与仿真器版本须分别记录。

**复现时先排除旧产物。** RV64 和 LA64 分别在 target/official-rv 与 target/official-la 下编译，再复制到仓库根目录。若刚执行过教学或定向构建，应重新执行两个 official 目标，并把 ELF 摘要与串口日志一起存档。只看文件名，无法排除测试启动了上一轮内核。

### 2.3　从复位到第一个用户进程

**RV64。** OpenSBI 移交启动核编号和设备树地址。`os/src/main.rs` 的 `rust_main` 初始化设备树、内存和磁盘。比赛配置进入 `os/src/task/disk_suite.rs` 的 `run`，由 `run_case` 读取实际文件。串口先报告 MMIO 基址 0x10001000，随后读出 /musl/busybox 的 inode 55 和 1,387,560 字节。监督进程派生 PID 2，最终以退出码 0 回收。

**LA64。** 直接装入 ELF 后，`kernel/src/entry-loongarch64.S` 在 PLV0 设置栈和异常入口，将 EUEN 设为 3，使能浮点和 LSX。Rust 入口初始化堆、用户镜像池和平台状态。`kernel/src/la_firstcase.rs` 的比赛路径打开 PCI 块设备、挂载 EXT4、读取 ELF，并用 `SuiteSupervisor` 管理执行。首次用户入口为 0x1201b640c，监督进程回收 PID 2 时状态为 0x0。

表 2-2　同一轮启动中的独立检查点（2026-12-22）

| 检查点 | RV64 串口 | LA64 串口 |
|---|---|---|
| 内核进入 Rust | hart=0，arch=riscv64 | hart=0，arch=loongarch64 |
| 设备识别 | virtio-blk，8,388,608 扇区 | virtio-blk-pci，同容量 |
| 文件系统解析 | EXT4，偏移 0，块长 4096 B | EXT4，偏移 0，块长 4096 B |
| 用户程序返回 | musl BASIC 脚本退出 0 | musl BASIC 脚本退出 0 |
| 扫描及收尾 | 24 个脚本，QEMU 退出 0 | 24 个脚本，QEMU 退出 0 |

### 2.4　设备地址与关机路径

RV64 通过 MMIO 传输层操作队列。LA64 的 `root_devices` 枚举根总线，`device_address` 限制配置空间和设备寄存器范围，`dma_address` 则要求缓冲区连续、非空并完整落在低端 RAM。队列所有者须保留内存直至 DMA 停止。设备寄存器的虚拟地址不能直接交给设备作 DMA 地址。

以 LA64 为例，零长度、末地址溢出，或跨出配置空间和 MMIO 窗口的请求都会在地址转换时失败。这样可以在访问寄存器之前定位平台错误，避免把错误的设备地址误诊为 EXT4 解析失败。

脚本全部收尾后，RV64 通过 SBI 系统复位接口请求关机。LA64 向 GED 睡眠控制寄存器写入 0x34。GED 不传递失败状态，故须同时检查串口中的脚本结果、异常记录及宿主退出码。两端的超时项目见第 6 章。

## 3　内存管理、异常与调度

### 3.1　映射变更之后，旧地址还能否使用

RV64 采用 Sv39 和 4 KiB 页。读取用户缓冲区时，`check_user_range` 和 `user_byte_address` 检查范围、叶项和用户权限。若一次系统调用要向用户缓冲区写回数据，还必须具备写权限。一个跨页缓冲区即使首页合法，下一页也可能只读或未映射，不能用首页的物理地址推断后续页可访问。

频繁切换根页表会增加刷新开销。单核比赛路径的 `suite_root::compose` 先检查内存边界、内核栈和三个保留槽，再把用户根表复制到临时表，填入内核子树。目标槽已有用户条目或内核项类型不合要求时，函数在写入前返回失败，调用方可沿用双根页表路径。这样可以保留用户子树、跳板与上下文的隔离。

LA64 为每个停止的进程保留自己的页记录，当前进程使用硬件叶项。`la_suite_vm::resolve_fault` 将异常码 1、2/4、3 分别解释为读、写、取指，先查布局与保护位，再决定能否补页。共享页跨 fork 保留引用，私有页在首次写入时分离。即使根表地址相同，重建过的映射也必须使旧翻译失效。

### 3.2　区分系统调用返回与故障重试

表 3-1　一次用户态陷入的保存点与恢复点

| 阶段 | RV64 | LA64 |
|---|---|---|
| 入口 | trap.S 经 sscratch 取得可信上下文，保存用户栈与寄存器 | __la_enter 预置内核栈，__la_exception 保存现场并返回内核 |
| 判断 | 读取 scause、stval、sepc，区分调用、页故障和定时器 | 读取异常码、ERA 和 BADV，区分系统调用、地址故障和定时器 |
| 恢复 | ecall 完成后 sepc 前进 4 字节，恢复现场后 sret | 按处理结果更新 PC，装入地址空间与上下文，使用 ertn |

可恢复的缺页要让原指令再执行一次。若把系统调用的前移规则用于缺页，原来的读写就会被跳过。若地址非法或权限不足，则进入用户故障处理。LA64 的 NX 路径保留数据页的取指限制，在原版 QEMU 上处理部分标量访存和对齐的原子操作。其覆盖面受指令解码范围限制。

以 LA64 高地址区的匿名映射为例，假设它允许读写但禁止执行。首次读可以按布局补入零页，后续写需要私有可写页。若 PC 指向这段数据，`resolve_fault` 会在检查执行位时拒绝补页，不能沿用读故障的成功结果。

### 3.3　如何把睡眠截止时间交给硬件

只靠固定调度节拍检查睡眠队列时，另一个持续计算的进程可能让短睡眠等到下个节拍。RV64 在 `processor.rs` 的 `dispatch_deadline` 中，从脚本期限、应唤醒的任务、当前时间片和适用的实时预算边界中取最早者，再用 SBI 设置定时器。到期后，`wake_due` 将符合条件的任务送回就绪队列。

LA64 使用本地单次定时器。若已有更早的中断，`DispatchTimer` 可保留它，到点再检查任务状态。`la_suite_process.rs` 的 `next_runnable` 负责选择任务，`switch` 处理执行现场切换。两个后端共用时间窗口的计算规则，各自维护硬件状态。

表 3-2　RV64 musl BASIC 中 PID 34 的一次 nanosleep

| 起始计数 | 请求截止计数 | 记录唤醒计数 | 计数频率 |
|---|---|---|---|
| 12,605,834 | 22,605,834 | 22,605,958 | 10,000,000 Hz |

请求跨度为 10,000,000 个计数，即 1 秒。记录点比截止点晚 124 个计数，折合 12.4 微秒。样本来自 rv-official.log 第 297 行，只说明这次唤醒没有提前。它无法给出最坏延迟，也无法代表带载线程恢复到用户态的完整耗时。

### 3.4　实时任务和普通任务如何分享单核

`common/rt_window.rs` 按 20 ms 划分预算窗口，仅对实时任务实际运行的区间计费。RV64 和 LA64 的实时预算分别为窗口的 70% 和 80%。当实时预算耗尽，调度器为普通任务留出运行机会。距实时唤醒不超过 125 微秒且不跨越传入的截止点和预算边界时，允许短暂等待，以减少一次来回切换。

四个普通读进程同时启动时，较长的时间片可能让先运行者完成短任务，其他进程尚未传输数据。团队在 [#134](https://github.com/Xujunteng/OSKernel2026nailong/pull/134) 将 RV64 小队列中同父、不同线程组的竞争者限制到 1 ms，LA64 对符合地址空间与父进程条件的竞争者设置 1.6 ms 上限。更短的轮转能改善参与度，也会增加切换开销。[并发读者复核记录](https://github.com/Xujunteng/OSKernel2026nailong/blob/8057545c/docs/a-lmbench-file-lifecycle.md) 给出了各阶段的实际传输量。

**回归判据。** `tests/fixtures/a_fifo_load.c` 让 2 个普通进程持续计算，分别读取测量前后的进度计数，同时要求 8 个 FIFO 子任务各完成 96 次采样。只要有一个普通进程的进度不变，或有一个实时任务没有完成采样，探针就失败。这能区分“某个任务很快”和“所有任务都有机会执行”。

### 3.5　向量等待在两套 libc 上的故障复盘

LA64 原盘执行 `futex_waitv02` 时，musl 报系统调用 449 缺失，返回 32。glibc 也记录了同一提示，随后出现 ecode=1、BADV=0x6efff0，父进程得到信号状态 0xb，LTP 报告 TBROK。两份日志把排查范围缩到同一调用入口。仅凭这次取证，无法把后续访问错误归结为某一条用户指令。

**修复。** [#136](https://github.com/Xujunteng/OSKernel2026nailong/pull/136) 使一个任务可以等待多个 futex 字，被唤醒的任务从系统调用返回时得到命中项的下标。`common/linux_waitv.rs` 先验证 1～128 个、每个 24 字节的描述符，再解析地址和期望值。保留字段非零时返回 EINVAL，值不匹配时返回 EAGAIN，均不进入等待队列。单核路径在校验与挂起之间不切回用户程序，睡眠记录保留解析后的键和顺序。

表 3-3　2026-12-22 历史盘 futex_waitv02 前后记录

| 版本与盘模式 | 架构 | 运行库 | 退出码 | 用例原始证据 |
|---|---|---|---|---|
| 5d28483a＋#135，只读 | LA64 | musl | 32 | TCONF，缺少调用 449 |
| 5d28483a＋#135，只读 | LA64 | glibc | 34 | TCONF 后出现 SIGSEGV |
| 8057545c，快照 | LA64 | musl | 0 | TPASS，passed 1 |
| 8057545c，快照 | LA64 | glibc | 0 | TPASS，passed 1 |
| 8057545c，快照 | RV64 | musl | 32 | TCONF，要求内核 ≥ 5.16 |
| 8057545c，快照 | RV64 | glibc | 32 | TCONF，要求内核 ≥ 5.16 |

每行取一次执行。两轮同时存在版本与挂盘方式差异，表中只比较功能表现。RV64 上 LTP 在版本检查处跳过，不能把接口实现计为原题通过。脚本用固定前缀 FAIL LTP CASE 输出所有退出码，包括 0。核验时需同时读取用例自身的断言和退出码。

### 3.6　墙上时钟与调度计数分开维护

LA64 在指令时钟下曾退回整秒精度。B 在 [#135](https://github.com/Xujunteng/OSKernel2026nailong/pull/135) 中用 RDTIME 约束启动校时，结合 LS7A 的日历换秒与 32,768 Hz 计数器确定亚秒相位。正常推进时最多等待两秒，计数器停滞时每次轮询另有 65,536 次上界。校时失败仍保留整秒读数。A 负责同补丁对照和边界复查，调度仍使用单调计数。

## 6　验证、成绩与不足（平台部分）

### 6.1　样本与判定口径

2026 年 12 月 22 日，两端各冷启动一次，使用 #134、#135、#136 联调构建。12 月 23 日将合并版本的 1,809 个跟踪文件与构建检出逐一比较，内容一致。两站点保留了不同的提交历史，文件树均为 `97413485768c242576efa9bd334742660ef2df4b`。本节沿用合并前联调日志，正式平台成绩另按提交记录归档。

[历史测试盘 pre-20250615](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615) 每盘 4 GiB。QEMU 使用 1 GiB 内存、单核、指令时钟与虚拟 RTC。原始文件通过快照隔离，来宾看到可写块设备。EXT4 由只读解析器读取。该配置无法证明关机后修改仍能保留。

表 6-A1　带载 cyclictest P8 实测，单位为微秒，延迟越低越好

| 架构 | 运行库 | 有样本线程 | 各线程 Max 均值 | 全组最高 Max |
|---|---|---|---|---|
| RV64 | musl | 8/8 | 497.875 | 665 |
| RV64 | glibc | 8/8 | 489.750 | 665 |
| LA64 | musl | 8/8 | 1,356.750 | 1,866 |
| LA64 | glibc | 8/8 | 791.250 | 1,089 |

每组取 8 条线程记录，先检查样本数 C 大于零，再将各线程 Max 等权平均。四组均有 Hackbench 终止成功和用时输出。LA64 musl 中单线程最大值达到 1,866 微秒，说明采样完整仍可能伴随较高调度延迟。单轮数据不足以估计稳定收益或长尾分布。

### 6.2　组超时和宿主回归

两端各发现并执行 24 个脚本，各有 20 个退出 0。musl 与 glibc 的 LTP、UnixBench 均触及组限时，对应每脚本 1,200 秒与 120 秒。两端均输出 `finished all 24 scripts`，QEMU 退出 0。LA64 收尾时还有无活动定时器的警告。不能将脚本返回 0 或仿真器退出等同于组内全部断言通过。

12 月 23 日独立运行 4 组宿主测试。实时窗口 4/4、等待向量 3/3、Sv39 根表 3/3、RTC 6/6。单编根表模块时出现 WARM_STACKS 未使用警告。用例覆盖预算边界、描述符错误、地址冲突和时钟停滞，未覆盖多核竞争。

<a id="ai-tools"></a>

## 7　AI 工具使用与核验（成员 A）

### 7.1　开发与调试

**工具和版本。** 2026 年 11 月 16 日起使用 OpenAI Codex 桌面应用。仓库 [AI 使用留档](https://github.com/Xujunteng/OSKernel2026nailong/blob/8057545c/docs/ai-usage.md) 记录为 GPT-6/Codex。历史桌面构建号、服务端快照及每次切换的具体模型未完整留存。12 月 23 日本机另查得 codex-cli 0.177.4，该编号仅标识当日可执行文件。

**交互方式。** 成员 A 提供代码入口、评审反馈和脱敏串口，要求按“先复现、再定位、保留原命令复测”的顺序处理。重点追问同一现象在两个架构上是否来自不同的时钟源、哪个状态必须在任务切换前保存、异常返回时是否应继续原指令。工具参与检索源码、生成候选改动、编写边界测试和整理对照记录。

**具体取舍。** 早期启动骨架只能证明入口和串口工作。成员 A 指定 RV64 回到固定的 rCore ch5 进程链路，保留 LA64 独立实现。处理同父进程公平性时，成员 A 要求对照原盘实际传输量，保留普通进程和 FIFO 并发回归。校时实现由 B 提交，A 在同一 RTC 补丁上对照，避免把校时差异计入文件路径优化。

### 7.2　证据核验与报告整理

**人工判断与自动检查。** 成员 A 确定架构基线、测试参数和职责边界。B 在 [#134 评审](https://github.com/Xujunteng/OSKernel2026nailong/pull/134#issuecomment-7940596844) 中反馈并发读者与性能问题。修订时用每个进程的最小传输量检查是否真正参与，再看吞吐。工具执行命令、提取日志并核对哈希。最终正式成绩须由团队依据平台记录确认。

**本次整理。** 12 月 23 日用 OpenAI Codex（GPT-6 系列）对照区域赛方案与团队分工，生成章节、核查源码位置、运行 16 项宿主测试并排版。交互要求按实际版本区分原盘与官方成绩。对脚本固定的 FAIL 前缀，回查 TPASS、TCONF 和返回码。对 P8，逐条核对 C 和 Max。保留仍然超时及未覆盖的情况。以上为交互摘要，未附私人会话或凭据。

### 7.3　未采纳的判断

工具可以按关键字筛查异常，但“串口出现 ready 即通过”“脚本退出 0 即全部成功”都会漏掉失败。我们把完成条件拆成设备识别、文件读取、用户态执行和退出回收四步。例如 LA64 即使发生组超时，GED 仍能使 QEMU 返回 0。第 6 章因此保留了全部超时项目。

## 8　来源、许可与团队分工（平台部分）

### 8.1　复用与自主实现

表 8-A1　平台相关的主要来源和使用范围

| 来源及版本 | 许可或性质 | 使用位置与修改 |
|---|---|---|
| rCore-Tutorial-v3，ch5 | GPL-3.0-only | 导入 os/、user/ 的 65 个文件。扩展比赛盘执行、权限检查、调度与计时。 |
| riscv 0.16.1 | MIT 或 Apache-2.0 | RV64 特权寄存器访问，依赖按锁文件引入。 |
| sbi-rt 0.0.2 | MulanPSL-2.0 或 MIT | RV64 固件调用，关机路径见 os/src/sbi.rs。 |
| buddy_system_allocator 0.6.0 | MIT | 内核堆分配，保留原包元数据。 |
| xmas-elf 0.7.0 | Apache-2.0 或 MIT | ELF 解析，装载策略由内核实现。 |
| LoongArch 架构手册、VirtIO 1.2、QEMU 平台资料 | 接口与寄存器参考 | 团队编写入口、页表、PCI 和定时器代码。未将 LA64 整体归为 ch5 移植。 |

固定上游提交为 `a55bd5598a19cd5878af9bd8211540cff48dd4d1`。逐文件原始哈希见 [导入清单](https://github.com/Xujunteng/OSKernel2026nailong/blob/8057545c/tools/rcore-ch5-source.json)。os/src/main.rs、os/src/trap/trap.S 保留来源头。根 LICENSE、[第三方清单](https://github.com/Xujunteng/OSKernel2026nailong/blob/8057545c/THIRD_PARTY.md)、各 Cargo.lock 与 vendor/ 内许可共同界定复用范围。依赖按各自协议提供。

B 的校时设计参考 SapientOS 的单调截止时间思路，并核对 QEMU 的 LS7A 寄存器实现。来源清单记录了参考提交 3f6c9517 及涉及行号。具体计数器采样逻辑由团队实现。A 的向量等待依据 Linux futex2 接口约定实现，未引入外部内核代码。

### 8.2　工作归属和材料边界

A 负责构建、平台接入、异常与上下文、计时调度和本章对照。B 负责用户态与系统调用章节及 LA64 校时修复，C 负责存储、文件系统和块访问章节。向量等待由 A 在 #136 接入，用户可见的等待与信号语义由第 4 章统一说明。C 的 [#137](https://github.com/Xujunteng/OSKernel2026nailong/pull/137) 文档基于相同源码，交接版本为 b6c23240。联调结果属于团队。

本章依据《2026 年全国大学生计算机系统能力大赛操作系统设计赛中西部与华南区域赛技术方案》（2026-10-10 版，第 2～3 页）第 2.1、3.1.1、3.2 节整理。正式评测记录、演示视频及公开材料由团队按最终提交统一归档。

## 附录 A　复现命令与证据位置

### A.1　按联调参数运行历史盘

在仓库根目录放置已构建内核，将两个原始镜像放在当前目录或修改下方文件路径。使用 QEMU 9.2.1 和 Bash，依次运行。RV64 默认固件版本应由串口确认。本地未设置宿主端口转发，未挂辅助盘。快照用于保护原盘，不能用此命令验证跨启动持久化。

```bash
args=(-m 1G -nographic -smp 1 -no-reboot
      -icount shift=3,align=off,sleep=off
      -rtc base=utc,clock=vm)
timeout -k 4s 7200s qemu-system-riscv64 -machine virt -kernel kernel-rv \
  -bios default "${args[@]}" \
  -drive file=sdcard-rv.img,if=none,format=raw,id=x0,snapshot=on \
  -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 \
  -device virtio-net-device,netdev=net -netdev user,id=net \
  > rv-official.log 2>&1
echo "RV64 exit $?"
timeout -k 4s 7200s qemu-system-loongarch64 -kernel kernel-la "${args[@]}" \
  -drive file=sdcard-la.img,if=none,format=raw,id=x0,snapshot=on \
  -device virtio-blk-pci,drive=x0 \
  -device virtio-net-pci,netdev=net0 -netdev user,id=net0 \
  > la-official.log 2>&1
echo "LA64 exit $?"
```

### A.2　独立复查四组边界条件

```bash
mkdir -p build
for f in common/{rt_window,linux_waitv}.rs \
         os/src/mm/suite_root.rs kernel/src/la/rtc.rs
do
  rustc --edition=2024 --test "$f" -o build/a-unit &&
    ./build/a-unit || exit 1
done
```

同目录 [a-platform-evidence.md](a-platform-evidence.md) 保留测试盘和 ELF 的完整 SHA-256、串口原行号、两版向量等待结果与宿主测试名。P8 的四段起点分别为 RV64 第 4658、4713 行和 LA64 第 4445、5299 行。先核对脚本所属运行库，再读 C 和 Max 列。四个原始文件摘要可用 sha256sum 复查。

### A.3　定位关键路径

RV64 从 `os/src/main.rs` 进入 `os/src/task/disk_suite.rs`。陷入和返回见 `os/src/trap/trap.S`，缓冲区检查见 `os/src/mm/page_table.rs`。LA64 从 `kernel/src/main.rs` 进入 `kernel/src/la_firstcase.rs`，状态切换见 `kernel/src/la/trap.S`，缺页处理见 `kernel/src/la_suite_vm.rs`。
