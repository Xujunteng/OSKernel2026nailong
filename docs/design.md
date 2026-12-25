# OSKernel2026nailong 操作系统设计与分析

最后的奶龙队　2026 年全国大学生计算机系统能力大赛  
操作系统设计赛中西部与华南区域赛　OS 内核实现赛道  
2026 年 12 月 25 日　[送测源码 7744fd4b](https://github.com/Xujunteng/OSKernel2026nailong/tree/7744fd4bfb71aed305f0081cb13ce08a615d6a3f)

## 摘要

同一段用户程序在两套处理器上运行时，系统调用入口、页表和定时器各不相同。我们让 RV64 和 LA64 分别维护特权状态，把 ELF 检查、等待条件、文件对象和脚本顺序放到两端共用的实现中。本文沿着一个盘内程序从读盘到退出的路径，说明两种架构怎样对应用给出一致的结果。

12 月 25 日，最后的奶龙队在希冀平台的最终有效成绩为 **2764.7238 分**，对应 GitHub `7744fd4b` 和赛事 GitLab `cc814853`。对照实验表明，指令时钟参数会显著影响性能测量。正文分别报告平台成绩、历史盘实验和演示程序的断言。

| 阅读目的 | 章节 |
| --- | --- |
| 系统如何工作 | [1 总体设计](#architecture)　[2 构建与启动](#boot)　[3 内存与调度](#platform) |
| 程序如何运行 | [4 Linux 兼容](#userspace)　[5 存储与文件系统](#storage) |
| 结果如何核验 | [6 验证与成绩](#results)　[7 AI 工具使用](#ai-tools)　[8 来源与分工](#sources)　[附录](#reproduce) |

<a id="architecture"></a>

## 1　项目背景与总体设计

### 1.1　让同一批程序在两种体系结构上运行

一条睡眠请求在 RISC-V 64（RV64）上由监管态定时器中断唤醒，在 LoongArch 64（LA64）上由本地定时器唤醒。用户程序关心的却是同一件事，即到期后能否继续执行。我们将截止时间、权限与等待结果的判定从寄存器操作中分离，使两种内核可以共用一组边界测试。

团队选择 Rust，是因为页帧、任务和设备队列都有明确的所有者，借用和类型可以约束一部分生命周期错误。页表切换、汇编入口与直接内存访问（DMA）仍须手工证明安全。RV64 从 [rCore-Tutorial-v3 第五章](https://github.com/rcore-os/rCore-Tutorial-v3/tree/a55bd5598a19cd5878af9bd8211540cff48dd4d1) 起步，复用进程、页表与陷入机制。LA64 单独实现启动和特权状态管理，保留与 RV64 相同的脚本执行接口。

### 1.2　平台与公共代码的分界

![RV64 与 LA64 的请求路径。公共源码分别编译，运行状态由两个内核独立持有。](figures/architecture.png)

*图 1-1　RV64 与 LA64 的请求路径。公共源码分别编译，运行状态由两个内核独立持有。*

两端各自生成一份内核 ELF。文件系统、调度和设备驱动都在内核态执行。共享源码在构建时分别编入两个目标，运行时各自维护任务表、页缓存和时钟。以下三处最能看清共享逻辑与架构实现的分工。

表 1-1　同一项操作在公共代码和平台代码之间的交接

| 操作 | 公共约定 | 两端各自负责什么 |
| --- | --- | --- |
| 执行盘内程序 | [脚本发现](../os/src/disk/suite/official.rs)保留工作目录和运行库，[ELF 校验](../os/src/mm/linux_elf.rs)检查装载布局。 | RV64 在进程地址空间建立映射，LA64 将程序和解释器放入[私有映像](../kernel/src/la_user_elf.rs)。 |
| 等待多个地址 | [等待向量](../common/linux_waitv.rs)先校验所有描述符，保留每个地址在原数组中的下标。 | 各端从当前用户页读取等待字，挂起任务，唤醒时退出整组等待。第 3.5 节给出两端结果差异。 |
| 读取普通文件 | [文件层](../os/src/disk/vfs.rs)处理打开对象、偏移与实际传输量。 | 两端分别校验目标页并保持映射有效。任何一端都不能把快速路径回退解释成读到文件尾。 |

### 1.3　以一次启动为例

两个入口都把盘上发现的脚本交给 `official::run`。它逐项调用各架构的执行函数，等待退出或超时，再开始下一项。平台负责把扇区交给存储层，虚拟文件系统（VFS）提供文件内容，装载器建立用户映射，调度器接管首个上下文。第 4、5 章分别展开用户程序与存储实现。

**证据与版本。** `7744fd4b` 是最终送测源码。平台及存储设计以 `8057545c` 为起点。用户程序核对到 `4e480d20`，带注释的源码链接固定在 `1810fb05`。第 6 章单独标注送测版本，本轮已包含的映射与预读优化列在 6.5 节。早期原型和整合顺序见[变更记录](../CHANGELOG.md)。

### 1.4　从入口追到一次陷入

RV64 从[内核入口](../os/src/main.rs)进入[盘内任务](../os/src/task/disk_suite.rs)。陷入和返回见[跳板汇编](../os/src/trap/trap.S)，缓冲区检查见[页表实现](../os/src/mm/page_table.rs)。LA64 从[内核入口](../kernel/src/main.rs)进入[盘内程序](../kernel/src/la_firstcase.rs)，状态切换见[陷入汇编](../kernel/src/la/trap.S)，缺页处理见[映射管理](../kernel/src/la_suite_vm.rs)。

表 1-2　按问题选择复核版本

| 版本 | 适合核对 | 原始材料 |
| --- | --- | --- |
| 8057545c | 原盘脚本、等待向量、调度和演示录像。 | [平台节选](a-platform-evidence.md)保留行号与摘要。演示另用独立小盘。 |
| 7744fd4b | 第 6.1 节的团队成绩及提交来源。 | [成绩核对](b-user-evidence.md)记录平台时间、源码和分项。 |
| 4e480d20 与 1810fb05 | 12 月 24 日送测后的主线与 B 的注释提交。 | 双架构功能事件相同，整份 ELF 摘要不同，指令段摘要一致。 |
| 4408d353 | 第一次总稿与补充注释后的项目快照。 | [合并记录](https://github.com/Xujunteng/OSKernel2026nailong/pull/157)可核对改动范围。未沿用前版分数。 |

<a id="boot"></a>

## 2　编译环境与双架构启动

### 2.1　固定输入与独立产物

12 月 22 日的联调使用 Ubuntu 24.04 x86_64 宿主。工程用 `rust-toolchain.toml` 固定 nightly-2025-05-20，本机复查为 rustc 1.89.0-nightly（60dabef95）及 LLVM 20.1.5。根 Makefile 分开指定目标和产物目录，清除可能替换链接脚本的外部 Rust 标志。

表 2-1　联调产物及 readelf -h 的实测结果

| 文件 | Rust 编译目标 | ELF 机器类型 | 入口地址 |
|---|---|---|---|
| kernel-rv | riscv64gc-unknown-none-elf | RISC-V | 0x80200000 |
| kernel-la | loongarch64-unknown-none | LoongArch | 0x200000 |

在干净检出的仓库根目录执行下列命令。工具链和两个裸机目标需提前安装。默认 `make all` 调用两项 official 构建，RV64 还会先构建 user/。锁文件约束版本，vendor/ 提供依赖源码。若评测检出过滤了隐藏文件，构建入口依据 tools/judge-cargo-files.json 恢复 Cargo 配置和校验文件。

宿主还需要 C 链接器、patch、RISC-V 交叉 GCC 与 glibc 开发头、LoongArch 交叉 GCC。版本及环境变量见[环境说明](environment.md)。开发验证会重写根目录同名文件。若要留存比赛产物，先完成开发验证，最后执行下面的正式构建。

```bash
set -eu
git rev-parse HEAD
export RUSTUP_TOOLCHAIN=nightly-2025-05-20
export CARGO_NET_OFFLINE=true
rustc -Vv
make -j2 official-rv official-la NAILONG_BUILD_PROFILE=official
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

上例在临时容器中验证编译，退出后产物随容器移除。保留 ELF 的命令见[环境说明](environment.md)。此次核对了容器配方，未重新制镜。第 6 章的历史盘与演示数据取自本机 QEMU 9.2.1，RV64 用默认固件，串口显示 OpenSBI v1.5.1。两套环境的固件与仿真器版本须分别记录。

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

<a id="platform"></a>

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

![已完成的系统调用和可恢复缺页采用不同的返回位置。](figures/trap-return.png)

*图 3-1　已完成的系统调用和可恢复缺页采用不同的返回位置。*

### 3.3　如何把睡眠截止时间交给硬件

只靠固定调度节拍检查睡眠队列时，另一个持续计算的进程可能让短睡眠等到下个节拍。RV64 在 `processor.rs` 的 `dispatch_deadline` 中，从脚本期限、应唤醒的任务、当前时间片和适用的实时预算边界中取最早者，再用 SBI 设置定时器。到期后，`wake_due` 将符合条件的任务送回就绪队列。

LA64 使用本地单次定时器。若已有更早的中断，`DispatchTimer` 可保留它，到点再检查任务状态。`la_suite_process.rs` 的 `next_runnable` 负责选择任务，`switch` 处理执行现场切换。两个后端共用时间窗口的计算规则，各自维护硬件状态。

表 3-2　RV64 musl BASIC 中 PID 34 的一次 nanosleep

| 起始计数 | 请求截止计数 | 记录唤醒计数 | 计数频率 |
|---|---|---|---|
| 12,605,834 | 22,605,834 | 22,605,958 | 10,000,000 Hz |

请求跨度为 10,000,000 个计数，即 1 秒。记录点比截止点晚 124 个计数，折合 12.4 微秒。样本来自 rv-official.log 第 297 行，只说明这次唤醒没有提前。它无法给出最坏延迟，也无法代表带载线程恢复到用户态的完整耗时。

![从调度到回收的主要状态变化。到期先恢复就绪，实际执行仍需调度。](figures/task-states.png)

*图 3-2　从调度到回收的主要状态变化。到期先恢复就绪，实际执行仍需调度。*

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

<a id="userspace"></a>

## 4　用户程序与 Linux 兼容

父进程写入 7。子进程把它改成 42，父进程读到的仍是 7。换成同一进程的线程加 5，主线程却读到了 12。区别在于它们是否共享地址空间。

团队用同一份程序，在 RISC-V 64（RV64）和 LoongArch 64（LA64）上核对从装载到退出的行为。两端共享接口约定，各自处理页表、陷入和返回。

**表 4-1　两端使用相同的可观察结果验证接口**

| 观察对象 | 内核负责的约定 | 演示中的证据 |
| --- | --- | --- |
| 动态装载 | 保留主程序入口，先运行解释器。 | 比对 ELF 入口与串口地址。 |
| 进程和线程 | 区分私有内存与线程共享内存，按身份回收。 | 子进程退出码 23，父进程读到 7，线程修改后读到 12。 |
| 信号与网络 | 延迟投递被屏蔽的信号，保留未被消费的字节。 | 解除屏蔽后处理 1 次。窥读 PI 后仍能取回 PING。 |

两端分别记录 10 条事件，主进程都以 0 退出。运行环境和适用边界见 6.2 节。

### 4.1　从 ELF 到运行库入口

文件存在，执行时却报 `not found`。排查这类问题时，团队先读可执行文件（ELF）的程序头。动态程序还要打开 `PT_INTERP` 指定的解释器。主文件和解释器只要有一个无法装载，应用就没有机会运行自己的第一条指令。

#### 为什么 RV64 的 82 个程序启动失败

12 月 7 日的正式记录中，RV64 musl 的 LTP 脚本执行到 110 个目标，其中 84 个以 127 退出。逐个对照历史盘，发现其中 82 个 ELF 请求硬浮点解释器 `/lib/ld-musl-riscv64.so.1`。盘内现有库使用软浮点调用约定，默认构建又漏启了匹配的解释器。

团队用同一份内核源码、历史盘副本和 QEMU 9.2.1 运行 `abort01`，只切换 `rv-musl-lp64d`。关闭时退出 127，开启后出现两条 TPASS，退出 0。随后将这个特性接入默认构建。

**表 4-2　[PR #51](https://github.com/Xujunteng/OSKernel2026nailong/pull/51) 的本地历史盘对照，整组时限均为 120 秒**

| RV64 musl LTP | 修复前 | 修复后 | 如何解释 |
| --- | --- | --- | --- |
| 脚本轮到的目标数 | 110 | 107 | 分母变化，不能直接算通过率。 |
| 退出码为 127 的目标数 | 84 | 2 | 剩余两个脚本要求盘上缺失的 Bash。 |
| 判分器计入的通过断言数 | 0 | 32 | 82 个程序启动并不代表 82 个通过。 |

#### 解释器和主程序有两个不同的入口

两端共用 ELF 检查和初始栈布局。内核先检查目标架构、装载段范围和解释器，再把参数、环境与辅助向量放到用户栈。解释器取得控制权后完成符号解析、重定位和线程局部存储初始化。

本次 RV64 样本中，解释器基址为 `0x16000`，它的 ELF 入口偏移为 `0x4fe84`。相加得到 `0x65e84`，与串口记录的首次用户入口一致。辅助向量中的 `AT_ENTRY` 仍为主程序的 `0x10c00`。

![图 4-1　RV64 的控制权转移。地址取自演示程序和内核串口。](figures/elf.png)

*图 4-1　RV64 的控制权转移。地址取自演示程序和内核串口。*

源码　[ELF 校验与初始栈](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/mm/linux_elf.rs#L188-L218)、[RV64 装载](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/mm/memory_set.rs#L580-L618)、[LA64 装载](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la_user_elf.rs#L238-L270)。解释器由预编译改为从固定源码离线构建。

### 4.2　系统调用、进程创建与回收

用户程序依照 Linux 应用二进制接口（ABI）请求内核服务。RV64 的磁盘程序由 `linux_syscall` 分派调用号和六个参数，LA64 在进程执行循环中分派。两端共用参数解析逻辑，分别检查用户地址并写回结果。

#### 先把输入从旧地址空间取完

执行 `execve` 时，文件名、参数向量和环境向量都在旧地址空间里。过早换掉页表，剩余指针就失去了含义。[ExecInput::capture_call](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/common/linux_exec.rs#L236-L295) 逐项读取指针和以零结尾的字符串，只对路径要求 UTF-8，保留参数及环境的原始字节。

**表 4-3　装载入口的检查顺序与错误返回**

| 输入或状态 | 接口结果 | 对应处理 |
| --- | --- | --- |
| 用户指针不可读 | EFAULT（14） | 停止复制，不把未读完的字符串交给新映像。 |
| 参数或环境超限 | E2BIG（7） | 两组向量合计最多 32 项。路径与全部字符串共用 4,096 字节。 |
| 路径指向缺失文件 | ENOENT（2） | 向旧程序返回错误，原程序仍能继续调用 execve。 |
| 新映像准备完成 | 从新入口开始 | 安装新映像和栈，按执行时关闭标志更新文件表。 |

#### 同一个子进程的两次执行请求

子进程先改写私有页，再执行一个缺失的文件。原程序读回 42，记录错误码 2。第二次执行 `/child`，新映像核对参数 `resume` 和环境项 `B_STAGE=exec`，以 23 退出。

![图 4-2　父子进程的等待关系。子进程替换程序后仍是 PID 3。](figures/exec.png)

*图 4-2　父子进程的等待关系。子进程替换程序后仍是 PID 3。*

回收时，父进程比较 `waitpid` 的返回值与创建时取得的 PID，再检查完整状态字 `23 << 8`。在两端的 wait4 路径中，状态字写回先于回收。若地址无效，父进程还有机会重试。这个顺序只针对状态字，不能据此推断所有附加输出都先写后收。

源码　[RV64 系统调用](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/syscall/mod.rs#L50-L63)、[映像替换](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite.rs#L72-L145)、[LA64 执行入口](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la_suite_process.rs#L660-L742)、[RV64 等待](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/wait.rs#L63-L122)、[LA64 等待](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la_suite_wait.rs#L89-L130)。RV64 仅允许线程组长替换映像。

### 4.3　线程共享与私有内存

创建任务时要分别回答三个问题。它是否共享地址空间，是否属于同一线程组，文件描述符表是否共享。把三者绑在一个判断上，会让本应独立的进程错误地共享资源。

#### 同一个虚拟地址的两次写入

RV64 的 [clone_process](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/process.rs#L14-L158) 检查 `CLONE_VM`、`CLONE_SIGHAND` 和 `CLONE_THREAD` 等标志，单独检查文件表共享。LA64 在自己的任务槽中保存执行上下文和组信息。线程共享进程地址空间，仍分别保存寄存器、线程局部存储指针和信号掩码。

**表 4-4　演示程序对同一块匿名内存的观察**

| 操作 | 进程或线程读取的值 | 验证的语义 |
| --- | --- | --- |
| mmap 后写入 | 新页初读为 0，父进程写入 7。 | 应用可见的匿名页初值为零。 |
| fork 后改写 | 子进程读到 7，写入 42。父进程等待后仍读到 7。 | 私有写入相互隔离。单凭结果无法区分预先复制和写时复制。 |
| pthread_join 后 | 线程在原值上加 5，主线程读到 12，返回指针也相同。 | 线程切实修改了同一地址空间。 |

线程退出时，若登记了清零地址，RV64 先清除用户态线程编号，再唤醒对应的 futex 等待者。这个同步过程与父进程回收子进程分开处理。

#### 首次写入触发缺页后，原指令要重试

RV64 只为符合条件的私有零页走快速处理。分配并更新映射后，`RETRY_STORE = 3` 让汇编刷新该地址的翻译，保留原程序计数器。若误走普通系统调用返回路径，程序计数器会前进 4 字节，刚才的写入就会丢失。

LA64 在单次驻留执行中最多就地处理 32 次符合条件的数据缺页。修复后使旧的硬件地址翻译失效，并在后续内联系统调用前作废已缓存的翻译。共享映射、权限错误等仍由常规路径处理。

#### 线程栈预留为什么会失败

早期 RV64 的高地址区只容纳 64 段，带保护页的线程栈常被拆成两段。有些运行库还省略了 MAP_STACK。[PR #124](https://github.com/Xujunteng/OSKernel2026nailong/pull/124) 将段数上限提高到 320，优先在高区安放符合条件的大块私有匿名保护区，给普通分配保留低区空洞。代价是每个独立地址空间约多用 3 KiB 元数据。

历史探针同时保留 8 个 64 MiB 区域，再建立 144 个带保护页的栈，最后申请 40 MiB 可写映射。修改前 RV64 失败，修改后两端均通过。

源码　[RV64 零页判断](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/mm/page_table/private.rs#L277-L282)、[缺页分支](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/trap/resident.rs#L201-L213)、[汇编返回](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/trap/trap.S#L158-L173)、[LA64 重试](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la/trap.rs#L239-L271)、[线程退出](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/threads.rs#L15-L30)。另见 [PR #132](https://github.com/Xujunteng/OSKernel2026nailong/pull/132)。

### 4.4　信号投递与等待计时

线程没有立即响应，可能是因为信号仍被屏蔽，也可能是等待期限尚未到达。调试时团队先核对掩码和待决信号，再核对等待操作选用的时钟，避免把延迟投递误判成计时异常。

#### 屏蔽期间收到的信号去了哪里

两个架构都先读取新掩码，按请求写回旧掩码后才更新线程状态。这一顺序允许调用者用同一个缓冲区传入和取回掩码，也让写回失败时保留原来的屏蔽状态。两端都要求信号集长度为 8 字节。RV64 还会在同一次调用内复用已检查的用户地址。

演示程序只让处理函数增加计数。主线程屏蔽 `SIGUSR1`，再用 `raise` 发送一次，计数仍为 0。恢复旧掩码后，计数变为 1。这个顺序同时排除了提前执行和解除屏蔽后丢失信号两种情况。

#### 一次等待使用哪一种时间

普通 `FUTEX_WAIT` 接收相对时长。带掩码的 `FUTEX_WAIT_BITSET` 接收绝对截止时间，默认使用单调时钟，显式指定后可用实时时钟。唤醒时要匹配同一个 futex 键，且唤醒掩码与等待掩码须有交集。若把相对时长误当绝对时间，线程可能一入队就超时。

#### LA64 为什么会把短操作记成零秒

A 定位到 LS7A 启动校时环节，B 在 [PR #135](https://github.com/Xujunteng/OSKernel2026nailong/pull/135) 中修订等待条件。旧实现轮询 800 万次等待日历跨秒。在指令时钟下，轮询次数可能先耗尽，时间戳便只剩整秒。

新实现用 RDTIME 控制最长两秒的等待，并限制单次等待读数推进的次数。只有日历跨秒且 32,768 Hz 计数器确实推进才计算相位。UTC 仍由 LS7A 提供，异常时保留整秒回退。

**表 4-5　LA64 历史时钟探针，各 3 轮，每轮 512 次采样**

| 版本 | 报告的时钟分辨率 | 指令时钟下的观察 |
| --- | --- | --- |
| 旧版 99018475 | 1 秒 | 3 轮均未观察到亚秒推进。 |
| 修订版 39162033 | 30,518 纳秒 | 3 轮均有推进，无倒退。 |

两版在默认时钟下均报告 30,518 纳秒。该值描述时钟分辨率，不能当作每次调用的耗时。

源码　[RV64 掩码](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/child_signal.rs#L25-L64)、[LA64 掩码](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la_signals.rs#L344-L376)、[futex 等待](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/futex.rs#L21-L77)、[LS7A 校时](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la/rtc.rs#L119-L168)。校时探针取自历史记录，本次演示未重测。

### 4.5　本机 TCP 与 UDP 通信

团队把回环优化限制在已经确认的本机连接。建连、关闭和外部设备仍由原协议栈处理。即使两端同处一台虚拟机，应用仍可能遇到部分读写、缓冲区已满和对端只关闭一个方向的情况。

#### 一条连接如何进入本机队列

服务端接受连接后，`pair_after_accept` 检查两端都处于已建立状态，并核对本地与远端地址是否相互对应。它保存连接标识 SocketId。描述符数字和数组下标都可能复用，单独用它们寻找对端可能把数据交给后来的连接。

发送时，只有协议栈的本端发送队列和对端接收队列都为空，才尝试写入对端的有界接收队列。环形缓冲区可能跨越末端，写入的所有片段复制成功后才推进写指针。读取只按已复制的字节数推进，窥读保留队首。

![图 4-3　同一条 TCP 流中，前两次接收均保留四个字节。](figures/tcp.png)

*图 4-3　同一条 TCP 流中，前两次接收均保留四个字节。*

**表 4-6　同一条 TCP 连接的四次观察，两端结果一致**

| 操作 | 实际返回 | 能说明什么 |
| --- | --- | --- |
| 发送 PING 后窥读 | MSG_PEEK 得到 PI。 | 最前面两个字节可以查看。 |
| 请求一次读满 | MSG_WAITALL 返回 −1，errno 为 95。 | 当前接收接口拒绝此标志。拒绝发生在出队之前。 |
| 改用普通 recv | 每次最多读 2 字节，拼回 PING。 | 窥读和失败的调用均未消费原来的数据。 |
| 客户端关闭写端 | 服务端读到 EOF，反向发送 OK 成功。 | 一个方向结束后，反向仍可传递数据。 |

#### UDP 要保留每个报文的边界

客户端依次发送 A 和 BC。接收方用足够大的缓冲区读取两次，分别得到 1 字节和 2 字节。内核按报文入队，同时限制总字节和包数。即使发送空报文，队列也不能无限增长。

默认接收额度为 131,014 字节，单包上限为 65,507 字节，每个接收队列最多 64 包。排队与可复用载荷合计受架构预算限制，RV64 为 2 MiB，LA64 为 512 KiB。

源码　[接收标志检查](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/disk/vfs/rv_socket.rs#L166-L183)、[连接配对与收发](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/ipv4/tcp/local.rs#L49-L251)、[UDP 默认额度](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/ipv4.rs#L34-L39)、[UDP 入队](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/ipv4/udp_rx.rs#L129-L170)。变更见 [PR #128](https://github.com/Xujunteng/OSKernel2026nailong/pull/128) 和 [PR #133](https://github.com/Xujunteng/OSKernel2026nailong/pull/133)。

<a id="storage"></a>

## 5　存储与文件系统

### 5.1　从只读程序到可写工作区

测试程序需要两种不同的保证。反复运行时，盘上的程序与脚本应保持原样。运行过程中，程序又要能创建、截断、映射和删除文件。我们把读盘、可写存储与进程看到的文件接口分开，让 RV64 和 LA64 共用同一套文件语义。

表 5-1　比赛盘、临时文件和可写卷的职责

| 对象 | 设计与接口 | 数据边界 |
| --- | --- | --- |
| 比赛盘 | [块设备视图](../os/src/disk/block.rs)限制访问范围，[扇区缓存](../os/src/disk/sector_cache.rs)减少重复读。上层通过 `ReadAt` 请求字节区间 | 设备与分区先确定可见范围。写入可写介质时必须使相应旧缓存失效 |
| 盘内文件 | [Ext4](../os/src/disk/ext4.rs) 校验卷布局，按目录项找到 inode，再沿 extent 映射取数 | 支持只读子集，典型布局为 4 KiB 块、256 字节 inode。不回放日志，不向原盘写入 |
| 临时文件 | [RAM 工作区](../os/src/disk/vfs/ram.rs)按需分配数据页，文件长度与实际占用分开维护 | 空洞读零，容量受限。工作区释放后数据不持久 |
| 可写卷与合并视图 | [挂载管理](../os/src/disk/vfs/mount.rs)区分挂载实例和目录，支持独立可写卷及 overlay 视图 | 可写 ext2 在临时镜像上验证。overlay 修改下层普通文件时先复制到上层，删除可用白化标记遮住下层同名项 |

以历史样本 `/musl/basic/write` 为例，`Ext4::open` 先检查超级块，`resolve` 从根目录逐段解析路径，`read_file_at` 按文件偏移读取。文件跨越多个 extent 时，逻辑上相邻的字节可以来自不同物理块。未分配的逻辑区间需要填零，损坏的元数据应返回错误。宿主测试预先用非零字节填充缓冲区，可以识别漏填零的问题。核对文件内容只能证明读盘链路，程序退出还需要独立的用户态执行记录。

### 5.2　目录项、打开文件与映射

[共享 VFS](../os/src/disk/vfs.rs) 将进程的 fd 指向打开文件描述。目录项决定能否按名找到文件，打开文件描述保存当前位置，映射另持文件引用。把这三者分开可以解释下面这组操作。

![两个描述符共享当前位置，目录项与映射分别持有文件关系。](figures/vfs-lifetime.png)

*图 5-1　两个描述符共享当前位置，目录项与映射分别持有文件关系。*

表 5-2　同一文件在关闭、删除和截断时的行为

| 操作 | 必须保持的行为 | 设计原因 |
| --- | --- | --- |
| 打开文件得到 fd，再用 dup 得到 fd2 | 通过 fd 顺序读 16 字节，fd2 从偏移 16 继续。单独设置的 CLOEXEC 只影响指定描述符 | 当前位置属于打开文件描述，关闭执行标记属于 fd 表项 |
| 通过 fd2 定位读偏移 0 的 4 字节 | 顺序位置仍为 16 | 显式位置只适用于本次传输，向量操作也遵守此约束 |
| 建立共享映射后 unlink，再关闭两个 fd | 旧名字消失，映射仍可访问原文件的有效范围 | [映射引用](../os/src/disk/vfs/mapping.rs)有独立身份，避免 fd 槽复用后缺页读到新文件 |
| 另一次实验中，保留可写 fd，截短文件再扩展 | 被截去的数据不能重新出现。活跃共享页不能因清缓存而失去一致性 | 文件大小、页内容与映射可见范围必须一起更新 |

#### 延迟卸载后，为什么有些挂载一直不能回收

[第 118 号 PR](https://github.com/Xujunteng/OSKernel2026nailong/pull/118)记录了两种容易混淆的故障。其一，挂载已从目录树移除，底层仍记录原挂点，导致目录不能及时删除。其二，一个实例的后端仍被 loop 设备持有，释放返回 `EBUSY` 后，其他本可释放的实例也一直滞留。

1. `detach_instance` 解除原挂点和传播关系。旧 fd、工作目录和映射可以继续持有旧实例，原路径则重新参与正常查找。
2. `instance_busy_excluding` 检查打开文件、cwd/root、映射及其他持有者。`reap_detached` 收集候选，遇到一个忙实例就继续尝试下一个。每释放一个便重新计算依赖，整轮无进展时退出，避免空转。
3. [loop 设备](../os/src/disk/vfs/loopdev.rs)解除后端绑定或自动清除后再次触发回收。这样最后一次释放无需等待新挂载请求。

该轮宿主回归包含 32 轮重复挂载和延迟卸载。复查时要同时观察原目录能否复用、旧引用能否继续访问、最终实例能否回收。只检查卸载返回值会漏掉后两个问题。

### 5.3　普通文件 I/O 的优化与代价

短读写反复查找 fd、检查节点和定位页时，固定开销占比很高。[第 120 号 PR](https://github.com/Xujunteng/OSKernel2026nailong/pull/120)将普通 RAM 文件的常见操作集中处理，[第 129 号 PR](https://github.com/Xujunteng/OSKernel2026nailong/pull/129)进一步复用同一批次中已验证的描述符信息。

- **进入条件。** `populate_fast_ram_fd` 先查 fd 和打开对象。设备、非普通可定位文件以及带 O_PATH、O_DIRECT 等标志的对象不进入这条路径。需要处理监听、映射或写入限制时，仍须执行相应检查。
- **返回约定。** 以 `fast_ram_write_raw` 为例，负的定位偏移返回 `EINVAL`，`Ok(None)` 表示交还通用路径，`Ok(Some(n))` 表示已经完成 n 字节。误把回退当成写入 0 字节会让调用者丢掉本次写请求。部分写入后只按实际完成量更新顺序位置。
- **安全条件。** 批次开始清空缓存。期间改变 fd、挂载、映射、通知或文件标志后必须重新验证。读文件会写用户缓冲区，写文件会读用户缓冲区。同页交替读写也要分别验权，跨页不能沿用上一页权限。

#### 用字节校验定位 LA 数据错误

优化初版出现大缓冲区校验失败。长度 65,495、页内起点 +1 时，偏移 31 应为 `0x1f`，实际为 `0x10`。把校验提前到发送之前仍失败，去掉套接字后仍能复现，错误间隔为 16 字节。这把排查范围缩小到用户向量状态的保存与恢复。修复版在进入 Rust 处理时保存并恢复全部 32 个 128 位 LSX 寄存器，再分别缓存同页读写权限，保留逐字节和边界检查。

修复有可测成本。LA 合成探针每组执行两次 seek、一次写和一次读，3 次启动各 7 轮，每轮 3000 组。21 轮中位数从有数据错误的初版 `abda1af0` 的 1630 ns/组变为独立修复版 `2e15df11` 的 2094 ns/组。保留完整状态恢复，因为初版无法保证结果正确。

#### 历史盘复测记录

下表摘自第 129 号 PR 的最终联合版记录。使用 QEMU 9.2.1、单核、1 GiB、只读 pre-20250615 和参考判分器 `d1bb3a3c`。各组合原脚本退出 0，20 个计分项均有值。最后一轮只修改 LA，RV 沿用同源码的前一次结果。

表 5-3　历史盘 IOzone 参考分

| 架构 | 实测版本 | glibc 参考分 | musl 参考分 |
| --- | --- | ---: | ---: |
| RV64 | `194b8e93` | 39.5568 | 39.5489 |
| LA64 | `f967ef96` | 39.7575 | 39.6540 |

这些数据仅反映当时的本地 IOzone 实验。联合版含其他改动，宿主负载也有变化，不能由分差推算 C 单项贡献或当前平台成绩。

### 5.4　接口约束与验证方法

按模块查阅源码注释时，[EXT4 文件头](../os/src/disk/ext4.rs)给出来源、许可证和支持范围，[映射模块](../os/src/disk/vfs/mapping.rs)解释映射键不能复用的原因，[挂载模块](../os/src/disk/vfs/mount.rs)解释分离后保留的对象。[VFS](../os/src/disk/vfs.rs) 中三个原始缓冲区接口的 `# Safety` 规定调用方前提。审查时应对照调用点的 `SAFETY` 注释，逐项核对缓存有效期、缓冲区驻留、无别名和读写方向。

输入跨块边界时，用非零值预填目标缓冲区，可以同时发现漏填空洞和实际数据错位。验证映射时，先让映射跨越删除操作存活，再截断并扩展文件。两类实验分别检查数据内容与对象身份，命令见附录 B。

<a id="results"></a>

## 6　验证、成绩与限制

### 6.1　12 月 25 日正式评测

北京时间 2026 年 12 月 25 日，希冀平台于 04:54:30 开始评测，06:13:28 完成。最后的奶龙队在内核实现赛道的最终有效成绩为 **2764.7238 分**。

评测开始时，赛事 [GitLab cc814853](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/commit/cc8148533923b457d0a1c8cb4d00a4f03c11d990) 与 GitHub [7744fd4b](https://github.com/Xujunteng/OSKernel2026nailong/tree/7744fd4bfb71aed305f0081cb13ce08a615d6a3f) 的文件树一致，已包含 #149 至 #151。之后的 GitLab 160d5658 与 GitHub 643004ae 仅更新 README，内核源码保持不变。

与 12 月 24 日的 2754.1138 分相比，团队总分提高 10.6100 分。两轮基础四组和 LTP 计入值相同，增量来自六项性能。表 6-1 列出其中三组，其余三组 cyclictest、iozone 和 lmbench 合计 441.4176 分。

**表 6-1　12 月 25 日正式评测的三个性能组，单位为分**

| 测试组 | LA glibc | RV glibc | LA musl | RV musl | 合计 |
| --- | --- | --- | --- | --- | --- |
| libcbench | 38.8551 | 38.4665 | 35.0593 | 34.0747 | 146.4555 |
| netperf | 9.5385 | 9.6252 | 9.5289 | 9.6256 | 38.3183 |
| iperf | 11.1954 | 11.0752 | 11.1885 | 11.0733 | 44.5323 |
| 三组合计 | 59.5890 | 59.1668 | 55.7767 | 54.7736 | 229.3061 |

LA、RV 分别代表 LA64 和 RV64。各行各列均从平台原值独立舍入。三组合计已计入平台总分，不能额外累加，也不能分摊为个人得分。

#### 怎样读这份成绩

基础四组由 basic 408、busybox 216、libctest 434 和 lua 36 组成，共 1094 分。六个性能组合计 670.7238 分。LTP 在明细表的原始数是 31,409，按本轮总分扣除前两部分，实际计入约 1000 分。

LTP 明细按表 6-1 的列顺序分别为 7,881、7,872、7,840 和 7,816，合计比 12 月 24 日增加 1,329。两架构的串口启动行均显示内存为 1 GiB、单核，指令时钟参数为 shift=1。

#### 12 月 23 日至 24 日的历史对照：代码和时钟参数的影响

团队用同一历史盘交叉运行 [8057545c](https://github.com/Xujunteng/OSKernel2026nailong/tree/8057545c0fd03976a8bea736114dab5a93b81887) 与 [e295f004](https://github.com/Xujunteng/OSKernel2026nailong/tree/e295f0049c99185356e8bb6b9f0e39d308a24db8) 两个版本。12 月 23 日团队成绩为 2631.1100 分。按 24 日正式串口的 shift=1 运行，换代码后，六个性能组的合计分中位数提高 9.13 分。固定新版代码，把 shift 从 3 改为 1，中位数增加 101.09 分。各条件均测三轮。两项都是本地对照，不能把总分涨幅全归给代码。

依据　[希冀本队评测记录](https://course.educg.net/pages/contest/contest_submit.jsp?contestID=z0ZUSt-KKQQ&my=false&contestCID=0#contestSubAn)及两架构正式串口。对照使用 QEMU 9.2.1，单核、1 GiB。验证记录附有两种参数下的完整对照表。

表 6-2　历史盘六项性能分的交叉对照，每格取三轮中位数

| GitHub 版本 | shift=3 | shift=1 | 同一版本更换参数 |
| --- | ---: | ---: | ---: |
| 8057545c | 541.1920 | 650.9448 | +109.7528 |
| e295f004 | 558.9844 | 660.0716 | +101.0872 |
| 同一参数更换源码 | +17.7924 | +9.1268 | |

固定 shift=3 时，换源码增加 17.7924 分。固定 shift=1 时只增加 9.1268 分，两者相差 8.6656 分。以旧版 shift=3 为起点，先换源码再改时钟得到 17.7924 + 101.0872 = 118.8796 分。反过来先改时钟再换源码，109.7528 + 9.1268 也得到相同的端点差。若把两条都从旧版 shift=3 出发的增量直接相加，会高估端点差 8.6656 分。

以上是本地历史盘上六项性能的中位数差。每格只有三轮，不能单独估计某项优化的稳定收益，也不能据此倒推赛事平台的全部变化。平台分组及复核方法见[双架构验证记录](b-user-evidence.md)。

### 6.2　动态 musl 程序的双架构对照

2026 年 12 月 23 日，团队用主线 [8057545c](https://github.com/Xujunteng/OSKernel2026nailong/tree/8057545c0fd03976a8bea736114dab5a93b81887) 已构建的两个内核运行同一份 C 演示程序。脚本分别链接匹配的 musl，制作两个独立的 16 MiB 只读 EXT4 演示盘。QEMU 9.2.1 采用单核、1 GiB 内存和关闭网卡的配置。

原录像编号 2e69b6fa。内核使用 nightly-2025-05-20。RV64 固件横幅为 OpenSBI 1.5.1，LA64 直接启动。演示的时钟选项为下列两项。

```text
-icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm
```

**表 6-3　动态 musl 的用户态入口和退出记录**

| 核对项 | RV64 | LA64 |
| --- | --- | --- |
| 演示程序编译器 | GCC 11.4.0 | GCC 13.3.0 |
| 主程序 AT_ENTRY | 0x10c00 | 0x120000d00 |
| 解释器基址 AT_BASE | 0x16000 | 0x120010000 |
| 首次进入用户态的地址 | 0x65e84 | 0x12007f31c |
| 父进程收回的子进程 | PID 3，退出 23 | PID 3，退出 23 |
| 主进程退出码与事件数 | 0 / 10 条 | 0 / 10 条 |

#### 为什么要同时检查内核和应用

每次运行都有独立编号。宿主从 ELF 读取真实入口，从串口核对父子进程身份、每条事件的顺序与内容，最后检查内核回收、脚本退出和模拟器返回码。只出现开机信息、成功字样或进程退出码 0 都不足以通过。

在原始记录的内存副本上，两端各构造 18 种异常，包括缺行、顺序颠倒、错误 PID 和非零退出。校验器拒绝全部 36 份异常副本。原始串口保留在演示包的 `demo/sample/rv.log` 和 `la.log`。

#### 验证范围

串口里的 `first enosys 283` 说明两端都未实现 `membarrier`。LA64 在结束时另有无活动计时器的模拟器提示。此次演示只验证所列的 musl 行为，不覆盖 glibc、外部网卡、完整测试盘或平台得分。

在另行保存的原演示包根目录执行 `python3 -B demo/run.py --replay` 可核对录像留样。12 月 24 日，团队在两个空构建目录分别执行 `make -j1 official-rv official-la`。主线 4e480d20 与注释版 1810fb05 在两架构上各产生 10 条事件，结果与表 6-3 一致。运行编号见 [b-user-evidence.md](b-user-evidence.md)。

### 6.3　历史盘的调度和超时记录

2026 年 12 月 22 日，两端各冷启动一次，使用 #134、#135、#136 联调构建。12 月 23 日将合并版本的 1,809 个跟踪文件与构建检出逐一比较，内容一致。两站点保留了不同的提交历史，文件树均为 `97413485768c242576efa9bd334742660ef2df4b`。本节沿用合并前联调日志，本轮联调数据与 6.1 节的正式评测分开统计。

[历史测试盘 pre-20250615](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615) 每盘 4 GiB。QEMU 使用 1 GiB 内存、单核、指令时钟与虚拟 RTC。原始文件通过快照隔离，来宾看到可写块设备。EXT4 由只读解析器读取。该配置无法证明关机后修改仍能保留。

表 6-4　带载 cyclictest P8 实测，单位为微秒，延迟越低越好

| 架构 | 运行库 | 有样本线程 | 各线程 Max 均值 | 全组最高 Max |
|---|---|---|---|---|
| RV64 | musl | 8/8 | 497.875 | 665 |
| RV64 | glibc | 8/8 | 489.750 | 665 |
| LA64 | musl | 8/8 | 1,356.750 | 1,866 |
| LA64 | glibc | 8/8 | 791.250 | 1,089 |

每组取 8 条线程记录。按表中顺序，32 行串口数据的分组样本总数分别为 3648、3648、3648、3646。所有线程的 C 均大于零。以 RV64 musl 为例，8 个 Max 合计 3983 微秒，除以 8 得到 497.875 微秒。这是线程最大值的等权平均，不能当成所有唤醒的平均延迟。原始行号和[复算方法](a-platform-evidence.md)可在不启动 QEMU 的情况下核对。四组均有 Hackbench 终止成功和用时输出。LA64 musl 中单线程最大值达到 1,866 微秒，说明采样完整仍可能伴随较高调度延迟。单轮数据不足以估计稳定收益或长尾分布。

#### 组超时和宿主回归

两端各发现并执行 24 个脚本，各有 20 个退出 0。musl 与 glibc 的 LTP、UnixBench 均触及组限时，对应每脚本 1,200 秒与 120 秒。两端均输出 `finished all 24 scripts`，QEMU 退出 0。LA64 收尾时还有无活动定时器的警告。不能将脚本返回 0 或仿真器退出等同于组内全部断言通过。

12 月 23 日独立运行 4 组宿主测试。实时窗口 4/4、等待向量 3/3、Sv39 根表 3/3、RTC 6/6。单编根表模块时出现 WARM_STACKS 未使用警告。用例覆盖预算边界、描述符错误、地址冲突和时钟停滞，未覆盖多核竞争。

### 6.4　分架构核对功能边界

表 6-5　不同实验的判定依据。横向比较限于同一行

| 试验与版本 | RV64 musl | RV64 glibc | LA64 musl | LA64 glibc |
| --- | --- | --- | --- | --- |
| 8057545c 历史盘向量等待 02 | TCONF | TCONF | TPASS | TPASS |
| 同版带载 P8 有样本线程 | 8/8 | 8/8 | 8/8 | 8/8 |
| 同版 LTP 与 UnixBench 整组 | 均超时 | 均超时 | 均超时 | 均超时 |
| 4e480d20 独立演示 | 10 个事件 | 未测 | 10 个事件 | 未测 |

历史盘两端均有 20 个脚本退出 0，分母为每端 24 个脚本。一次脚本执行可能包含多个断言。TCONF 表示条件不具备，组超时也无法推出其中每条断言的结果。详见[带原行号的串口节选](a-platform-evidence.md)。

#### 从一个失败返回值判断支持范围

两端动态 musl 演示都留下了 `first enosys 283`。对应的 `membarrier` 没有实现。演示进程仍能退出 0，只说明这次执行继续到了终点。表 4-6 中的 `MSG_WAITALL` 则是另一个层次的问题。调用到达了接收接口，内核拒绝该标志并返回 `EOPNOTSUPP`，后续普通读取仍能得到完整的 PING。把两者混记为“网络通过”，就无法区分缺失的系统调用、未支持的参数和已验证的数据传递。

### 6.5　12 月 24 日送测后合入的改动

表 6-6　后续实现与局部验证

| 主线节点 | 技术选择与代价 | 验证范围 |
| --- | --- | --- |
| [#149](https://github.com/Xujunteng/OSKernel2026nailong/pull/149) | LA 普通退出保留其他地址空间的备用页表。线程共享、需刷新或转储的路径仍做完整处理。 | 进程槽复用、私有页写入、共享文件和截断。 |
| [#150](https://github.com/Xujunteng/OSKernel2026nailong/pull/150) | RV 对 RAM 文件页描述符分批分配，每批至多 32 个。部分解除可能保留空描述符，跨 2 MiB 重新查表。 | 三轮定向 lat_mmap 中位数，musl 955 → 593 μs，glibc 961 → 590 μs。 |
| [#151](https://github.com/Xujunteng/OSKernel2026nailong/pull/151) | LA 分区间释放映射。对齐单块读复用 64 KiB 窗口，遇盘尾或不满足对齐时回退。 | 指定缺页场景每次读请求由 381 降至 368，不能外推整个测试组。 |

12 月 25 日送测版本已包含上述改动。表中的局部验证取自各 PR 的本地对照，无法据此分配每项改动对正式总分的贡献。

### 6.6　还有哪些结论需要验证

下表区分已经观察到的现象与下一次需要采集的证据。优先保留能推翻判断的反例，例如返回码为零但组内有用例跳过，或页表回收更快但共享文件内容发生变化。

表 6-7　可复查的边界与下一轮判据

| 场景 | 现有证据的边界 | 下一轮如何判断 |
| --- | --- | --- |
| RV64 向量等待 | 旧盘两套库均因内核版本条件跳过。宿主用例覆盖参数校验，尚不能说明用户态唤醒成功。 | 独立运行实际等待和唤醒，分别检查返回下标、值不匹配和超时。原盘结果继续保留 TCONF。 |
| LTP、UnixBench | 历史盘两端各有四个脚本超时。正式串口有截断，不能据此认定停止位置相同。 | 固定镜像、时钟和组预算，记录最后完成项、正在执行项及退出原因，区分组预算耗尽与单项等待。 |
| LA64 唤醒延迟 | P8 每线程均有样本，musl 的单线程最高值仍为 1866 微秒。 | 用相同负载多次冷启动。逐轮报告 C、Max 和负载退出状态，先排除未实际运行的线程。 |
| 映射与预读 | #149 至 #151 已纳入最终送测版本，单项贡献尚未分离。 | 先按附录 B 验证映射隔离、截断及缓存失效，再在同一时钟下比较延迟与读请求数。 |

<a id="ai-tools"></a>

## 7　AI 工具使用与核验

记录按成员和任务整理。工具参与源码阅读、实现、回归脚本、日志分析和文字整理。以下交互为任务摘要，版本依据分别来自当时界面、命令或项目留档。团队用返回值、数据内容和可重复的运行条件判断是否采用建议。

### 7.1　成员 A 的平台工作

**工具和版本。** 2026 年 11 月 16 日起使用 OpenAI Codex 桌面应用。仓库 [AI 使用留档](https://github.com/Xujunteng/OSKernel2026nailong/blob/8057545c/docs/ai-usage.md) 记录为 GPT-6/Codex。历史桌面构建号、服务端快照及每次切换的具体模型未完整留存。12 月 23 日本机另查得 codex-cli 0.177.4，该编号仅标识当日可执行文件。

**交互方式。** 成员 A 提供代码入口、评审反馈和脱敏串口，要求按“先复现、再定位、保留原命令复测”的顺序处理。重点追问同一现象在两个架构上是否来自不同的时钟源、哪个状态必须在任务切换前保存、异常返回时是否应继续原指令。工具参与检索源码、生成候选改动、编写边界测试和整理对照记录。

**具体取舍。** 早期启动骨架只能证明入口和串口工作。成员 A 指定 RV64 回到固定的 rCore ch5 进程链路，保留 LA64 独立实现。处理同父进程公平性时，成员 A 要求对照原盘实际传输量，保留普通进程和 FIFO 并发回归。校时实现由 B 提交，A 在同一 RTC 补丁上对照，避免把校时差异计入文件路径优化。

#### 证据核验与报告整理

**人工判断与自动检查。** 成员 A 确定架构基线、测试参数和职责边界。B 在 [#134 评审](https://github.com/Xujunteng/OSKernel2026nailong/pull/134#issuecomment-7940596844) 中反馈并发读者与性能问题。修订时用每个进程的最小传输量检查是否真正参与，再看吞吐。工具执行命令、提取日志并核对哈希。最终正式成绩须由团队依据平台记录确认。

**平台材料整理。** 12 月 23 日用 OpenAI Codex（GPT-6 系列）对照区域赛方案与团队分工，生成章节、核查源码位置、运行 16 项宿主测试并排版。交互要求按实际版本区分原盘与官方成绩。对脚本固定的 FAIL 前缀，回查 TPASS、TCONF 和返回码。对 P8，逐条核对 C 和 Max。保留仍然超时及未覆盖的情况。以上为交互摘要，未附私人会话或凭据。

#### 未采纳的判断

工具可以按关键字筛查异常，但“串口出现 ready 即通过”“脚本退出 0 即全部成功”都会漏掉失败。我们把完成条件拆成设备识别、文件读取、用户态执行和退出回收四步。例如 LA64 即使发生组超时，GED 仍能使 QEMU 返回 0。第 6 章因此保留了全部超时项目。

### 7.2　成员 B 的用户程序与网络工作

成员 B 使用 OpenAI Codex 辅助阅读源码、分析日志、实现局部修改和整理演示。使用环境为 Windows、WSL 2 和 Ubuntu 24.04。交互内容按任务归纳，省略私人对话、账号信息和机器路径。

**表 7-1　成员 B 的工具与版本记录**

| 记录日期 | 客户端或命令行版本 | 模型与依据 |
| --- | --- | --- |
| 12 月 13 日 | Codex 0.177.4 | 项目会话元数据记录 gpt-6.3-astra。 |
| 12 月 16 至 18 日 | Codex 0.178.0-alpha.5 | 项目会话元数据记录 gpt-6.3-astra。 |
| 12 月 18、20 日 | Codex 0.179.0-alpha.5.1 | 项目会话元数据记录 gpt-6.3-astra。 |
| 12 月 23 日 | Codex 桌面端 26.1215.9514.0，随附 CLI 0.179.0 | 本次使用 Codex（GPT-6 系列）。客户端版本据应用包与命令行核验，未指定模型小版本。 |
| 12 月 24 日 | Codex 桌面端 26.1218.6710.0，随附 CLI 0.180.0-alpha.5.1 | Codex（GPT-6 系列）。对照主线修订文档，逐项复核引用、注释差异和双架构演示。 |

#### 开发时如何提问，怎样决定是否采用

处理线程问题时，成员 B 要求工具把创建次数、返回码和执行时间分别列出，再沿着线程栈与匿名映射追查失败点。若旧版在创建时就返回 EAGAIN，完成工作量随之减少。这样的较短耗时不能作为性能优势。[PR #132](https://github.com/Xujunteng/OSKernel2026nailong/pull/132) 的独立计数内核与用于计时的内核分开记录。

处理网络问题时，成员 B 要求工具按连接建立、首次收发、阻塞和关闭的顺序检查调用路径，并说明什么时候必须回到原协议栈。核验时将本机队列与 [PR #133](https://github.com/Xujunteng/OSKernel2026nailong/pull/133) 的半关闭、复位、队列压力和重连记录对照，分别检查返回值及收到的字节。

#### 本次文档与演示的取舍

成员 B 提供了技术方案和团队分工，要求按提交区分平台成绩与本地验证。工具编写的第一版演示假定 `MSG_WAITALL` 能读满 4 个字节。实际调用在两端均返回 −1，`errno` 为 95。核对接收标志后，演示保留这次错误，再检查普通读取能否取回完整数据。

自动检查覆盖事件顺序、错误码和退出路径。人工复核时可对照 `guest.c` 的接收断言、表 4-6 的四次观测和串口第 07、08 条事件，再检查文档与字幕是否准确保留失败原因。

### 7.3　成员 C 的存储工作

以下记录按 C 实际使用的工具和模型整理。模型名按使用者提供的标识记录，客户端版本单列。交互内容为任务摘要，未收录私人会话。

表 7-2　成员 C 的工具、版本和交互记录

| 工具与版本 | 使用环节 | 主要交互方式 |
| --- | --- | --- |
| ChatGPT，GPT-6.2 Sol、GPT-6.3 Astra | 分析测试输出、规划文件系统任务、检查跨分支依赖 | 提供失败日志、相关 PR 和评审反馈，请模型区分读盘、权限、映射和运行时问题，列出 C 可独立修改的范围 |
| OpenAI Codex CLI，2026-12-15 记录为 0.177.4 | 终端开发、补充回归、核对差异及提交 | 指定分支与未覆盖的文件操作，要求先定位失败条件，再改共用实现，用针对性断言验证，逐阶段提交并报告未测项 |
| Gemini 4 Neon，终端入口 agy | 接续开发与 PR 反馈修订 | 读取当前工作区、已推提交和评审意见，区分已完成与中断部分。修订轮只处理已有反馈，保留原断言并说明剩余风险 |
| OpenAI Codex，GPT-6 系列 | 本文整理与文档审查 | 对照技术方案、主线源码、测试名称和历史 PR，区分上游能力、团队改动与本地实验，核对文档引用 |

**核验方法。** 对 AI 给出的解释，以可复现的失败条件和实际代码为准。例如第 129 号 PR 初期根据标量指令推断可以省略部分寄存器保存，随后字节级对照推翻了该判断。最终保留完整向量状态，分别报告正确性与耗时。工具生成的计划、预计分数或通过字样均不作为实测依据。

### 7.4　早期工程与本次整合

11 月 16 至 27 日，团队用 Codex 桌面端辅助准备 Ubuntu 和 WSL 2 环境、编写双架构启动与故障注入检查、迁移 ch5、对照首题 ELF 和内核实读摘要。11 月 18 日的缓冲区与 ELF 对照记录标明 GPT-6.2 Astra，其余早期记录仅能确认 GPT-6/Codex。首次准备环境时尚未运行内核，后续才用 QEMU 串口和退出状态复核。[早期记录的固定快照](https://github.com/Xujunteng/OSKernel2026nailong/blob/15704f923ce576e9fd50e08e54451e6938ab7db4/docs/ai-usage.md)保留了各阶段的使用范围。

12 月 24 日，团队要求 OpenAI Codex（GPT-6 系列，本轮未获取精确客户端构建号）对照提交和 PR，合并三份材料、整理版本和依赖、绘制流程图并补充源码说明。整合时分别核对正式记录和本地实验，检查引用路径、分项计算及注释差异。本次编辑未产生新的平台成绩或运行日志。人工复核可从第 6 章的提交号、原始事件和平台轮次逐项回查。

### 7.5　如何复核工具给出的结论

表 7-3　按原始证据判断是否采纳

| 任务与初始判断 | 与判断冲突的证据 | 团队采用的处理 |
| --- | --- | --- |
| A · 按脚本的 FAIL 字样筛查失败 | [串口节选](a-platform-evidence.md)中 LA64 行 30033 为 TPASS，行 30041 仍打印 FAIL，末尾状态为 0。 | 对照用例输出和退出码。RV64 同一用例的状态为 32，按 TCONF 单列。 |
| B · 假设 MSG_WAITALL 可读满 | [演示记录](b-user-evidence.md)中该调用返回 −1，错误码为 95。后续普通读取仍可取回原数据。 | 在表 4-6 中保留失败，区分不支持的标志与流中数据丢失。 |
| C · 尝试减少向量状态保存 | [联合调试记录](https://github.com/Xujunteng/OSKernel2026nailong/pull/129)中首个错误出现在偏移 31，去掉网络后仍能复现。 | 保留全部 LSX 状态。第 5.3 节同时记录字节正确性和每组操作增加的 464 ns。 |

本轮文档复核同样使用 OpenAI Codex（GPT-6 系列）。任务是对照规则、原始记录和代码入口，复算表 6-2 与 6-4，并验证复现命令遇到失败时如何退出。未保存的历史模型编号不由当前客户端推断。工具生成的文字与命令由团队在最终交付时确认，原始测试的署名、第三方许可及代码归属见第 8 章。

<a id="sources"></a>

## 8　来源、许可与团队分工

### 8.1　上游代码、运行库与团队改动

表 8-1　平台相关的主要来源和使用范围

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

表 8-2　运行库和网络依赖

| 组件 | 固定版本与许可 | 复用和改动 |
| --- | --- | --- |
| [musl（RV64）](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/third_party/musl-rv64/COPYRIGHT) | b76f37fd5625，MIT | 离线构建硬浮点解释器，应用参数检查、消息接口等补丁。 |
| [musl（LA64）](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/third_party/la-musl/COPYRIGHT) | 1.2.5，MIT | 离线构建匹配解释器，保留线程、消息和主程序重定位补丁。 |
| [smoltcp](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/vendor/smoltcp/Cargo.toml) | 0.12.0，0BSD | 沿用 IPv4、TCP、UDP 及环形缓冲接口，团队实现本机配对、接收预算和等待。 |
| libgcc_s | RV GCC 11.4.0、LA GCC 13.2.0 | 由随仓源码离线构建。运行库适用各文件许可及 GCC Runtime Library Exception 3.1，头文件保留各自声明。 |
| Jitterentropy | 3.7.0，BSD 三条款选项 | 保留上游采集代码，LA 侧提供计时与固定内存适配。 |

完整版本、其他依赖和许可保留在 [THIRD_PARTY.md](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/THIRD_PARTY.md)、锁文件及各组件的版权文件中。Linux 接口资料用于核对行为。cips-1 的页表失效与本机数据传递、SapientOS 的时钟设计用于思路对照，具体参考记录和改动范围见仓库来源清单。

- EXT4 读取器从队内提交 `881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b` 的 `kernel/src/ext4.rs` 迁移，依据 Linux 公开盘面格式实现。VirtIO 块请求参考 VirtIO 1.2 §5.2。共享 VFS、RAM 工作区和相关宿主测试沿用仓库团队实现。
- e2fsprogs 的 debugfs、mke2fs、e2fsck 分别用于宿主读取、制备临时卷和检查盘面。历史镜像和参考判分器仅用于实验，版本及外部资料见第三方清单。本次文档变更未引入依赖。

[依赖表](dependencies.md)按包名和版本列出随仓锁定的 38 项 registry 依赖。实际参与某一目标的组件取决于架构和构建特性。详细适配范围见[来源清单](../THIRD_PARTY.md)。

### 8.2　分工与交叉验证

表 8-3　成员职责与交叉验证

| 成员 | 负责范围 | 交叉验证 |
| --- | --- | --- |
| A | 构建、双架构启动、页表、异常、调度与计时 | 提供设备、陷入与计时依据，核对线程参与度。 |
| B | ELF、系统调用、进程线程、信号、运行库和网络 | 通过用户程序检查可观察结果，核对正式提交和本地对照。 |
| C | 比赛盘、块访问、文件系统、挂载、映射和 I/O | 核对文件身份、数据内容、回收顺序和历史盘性能。 |

A 提供平台启动、陷入、调度与设备支持，C 提供比赛盘和虚拟文件系统（VFS）。B 在这些接口上接入用户程序。校时一项沿用 A 的定位，B 实现带上界的等待并补充回归。联合版本的整机成绩属于团队。

线程栈见 [PR #124](https://github.com/Xujunteng/OSKernel2026nailong/pull/124)，小块 I/O、线程与匿名内存见 [PR #127](https://github.com/Xujunteng/OSKernel2026nailong/pull/127)、[PR #132](https://github.com/Xujunteng/OSKernel2026nailong/pull/132)，本机通信见 [PR #128](https://github.com/Xujunteng/OSKernel2026nailong/pull/128)、[PR #133](https://github.com/Xujunteng/OSKernel2026nailong/pull/133)。演示程序和脚本为团队新增辅助材料，按 GPL-3.0-only 提供，未替换比赛盘上的任何文件。

原录像使用 GitHub 提交 [8057545c](https://github.com/Xujunteng/OSKernel2026nailong/tree/8057545c0fd03976a8bea736114dab5a93b81887)。第 4 章的源码链接固定到 [1810fb05](https://github.com/Xujunteng/OSKernel2026nailong/tree/1810fb05fc39d659c704aa86986ed1e45cd9e7bb)，较主线 4e480d20 仅增加普通中文注释。演示包内的 rv.json、la.json 保存原录像的内核与解释器摘要。

编写依据　《2026 年全国大学生计算机系统能力大赛操作系统设计赛中西部与华南区域赛技术方案》2026 年 10 月 10 日版，第 2.1、3.1.1、3.2 节。

<a id="reproduce"></a>

## 附录 A　复现命令与证据位置

### A.1　按联调参数运行历史盘

要复查第 6.3 节，使用 `8057545c` 源码和 [pre-20250615 镜像](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615)，按[平台记录](a-platform-evidence.md)核对解压后的镜像摘要。在仓库根目录放置两份正式内核和两个原始镜像。以下 Bash 命令使用 QEMU 9.2.1，保留联调时的 shift=3。第 6.1 节的正式启动行是 shift=1。RV64 默认固件版本应由串口确认。本地未设置宿主端口转发，未挂辅助盘。快照用于保护原盘，不能用此命令验证跨启动持久化。

```bash
set -eu
rv=0
la=0
logdir=$(mktemp -d)
echo "Logs: $logdir"
args=(-m 1G -nographic -smp 1 -no-reboot
      -icount shift=3,align=off,sleep=off
      -rtc base=utc,clock=vm)
timeout -k 4s 7200s qemu-system-riscv64 -machine virt -kernel kernel-rv \
  -bios default "${args[@]}" \
  -drive file=sdcard-rv.img,if=none,format=raw,id=x0,snapshot=on \
  -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 \
  -device virtio-net-device,netdev=net -netdev user,id=net \
  > "$logdir/rv.log" 2>&1 || rv=$?
echo "RV64 exit $rv"
timeout -k 4s 7200s qemu-system-loongarch64 -kernel kernel-la "${args[@]}" \
  -drive file=sdcard-la.img,if=none,format=raw,id=x0,snapshot=on \
  -device virtio-blk-pci,drive=x0 \
  -device virtio-net-pci,netdev=net0 -netdev user,id=net0 \
  > "$logdir/la.log" 2>&1 || la=$?
echo "LA64 exit $la"
[ "$rv" -eq 0 ] && [ "$la" -eq 0 ] || exit 1
for log in "$logdir/rv.log" "$logdir/la.log"; do
  grep -F '[contest] finished all 24 scripts' "$log" || exit 1
done
```

两端各自保留日志。返回 124 通常表示宿主限时已到，与内核日志里单个脚本的 timeout 分开判断。最后一项检查仅适用于这对历史镜像。若更换测试盘，应重新核对发现的脚本数量。即使这个检查通过，也须查看各脚本及子用例的状态。

### A.2　独立复查四组边界条件

```bash
set -eu
mkdir -p build
for f in common/{rt_window,linux_waitv}.rs \
         os/src/mm/suite_root.rs kernel/src/la/rtc.rs
do
  rustc --edition=2024 --test "$f" -o build/a-unit &&
    ./build/a-unit || exit 1
done
```

同目录 [a-platform-evidence.md](a-platform-evidence.md) 保留测试盘和 ELF 的完整 SHA-256、串口原行号、两版向量等待结果与宿主测试名。P8 的四段起点分别为 RV64 第 4658、4713 行和 LA64 第 4445、5299 行。先核对脚本所属运行库，再读 C 和 Max 列。四个原始文件摘要可用 sha256sum 复查。

<a id="storage-tests"></a>

## 附录 B　存储回归与测试盘

### B.1　宿主端的文件系统断言

在仓库根目录使用项目固定的 Rust 工具链。以下命令从[宿主测试](../tests/ext4_host.rs)选取独立用例，使用合成数据，无需启动 QEMU。

```bash
set -euo pipefail
mkdir -p build
rustc +nightly-2025-05-20 --edition=2024 --test tests/ext4_host.rs -o build/c-storage-tests
for case_name in \
  external_extent_node_and_sparse_file \
  dup_retains_shared_offset_and_uses_per_descriptor_cloexec \
  positional_vectors_write_real_bytes_without_changing_shared_offset \
  sparse_file_offsets_and_short_writes_preserve_pages_on_enospc \
  stage52_mount_lifetime \
  shared_mapping_consistency_truncate_drop_caches_and_unlink \
  ram_fast_raw_vector_lseek_sync_stat_and_deferred_partial_zeroing
do
  build/c-storage-tests --list --exact "$case_name" | grep -Fx "$case_name: test"
  build/c-storage-tests --exact "$case_name" --test-threads=1
done
```

每次输出应为 1 passed、0 failed，若显示 0 tests 须检查名称。第一项从文件偏移 4090 读取 32 字节，前 6 字节应为零，第 7 字节来自下一个 4096 字节块。其余项目分别检查共享偏移、定位向量、空间不足时的短写、挂载生命周期、共享映射一致性和批量 I/O。

需要核对可写 ext2 时，先安装 e2fsprogs，再执行 `build/c-storage-tests --exact stage4b_ext2_writable_files_truncate_remount_and_e2fsck`。它会在 `build/c-stage4/ext2-4b/` 重建测试镜像，覆盖 1 KiB 和 4 KiB 块的写入、截断、重挂载和一致性检查。勿在该目录存放原盘。

### B.2　12 月 24 日送测后改动的定向复查

对 #149 至 #151，可在已有的宿主测试二进制上检查 LA64 预读窗口，再用[虚拟内存回归脚本](../scripts/test-b-vm-reap.sh)核对两端的内核行为。后者需要正式内核、两套交叉 GCC、mke2fs、QEMU 及 RV64 固件。脚本生成独立合成盘，默认使用根目录的两份内核。

```bash
set -eu
build/c-storage-tests la_window::tests:: --test-threads=1
sh scripts/test-b-vm-reap.sh both
```

窗口测试应运行两项，覆盖对齐、盘尾、逆序读取和写入失效。来宾测试要看两端的 `file mapping lifetime passed` 与脚本退出 0，并核对 LA64 的共享文件截断和 RV64 的私有写入。若只指定 `--build-only`，脚本只编译探针，不会启动内核。这里给出复查方法，未将这些步骤计为本轮新测结果。

实盘只读对照见[历史镜像命令](../README.md)。核对镜像摘要、串口实读内容和宿主导出，单项通过不能替代整机评测。
