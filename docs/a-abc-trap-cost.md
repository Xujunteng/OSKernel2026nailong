# RV 陷入、信号安装及双架构稀疏文件并发回归

#121 从 #116 的 `c6db65f` 起步，随后同步到 `a755082`。下表对照 #121 的 `13550ad` 和同步前的 `e0c6d61`，同步后的复跑结果另见 [PR 记录](https://github.com/Xujunteng/OSKernel2026nailong/pull/121)。使用 nightly-2025-05-20、QEMU 9.2.1、单核 1 GiB、默认时钟，RV 串口确认 OpenSBI v1.7。沿用 #119 的组预算和原 LTP 单项策略。来源见 [THIRD_PARTY.md](../THIRD_PARTY.md)。

## RV ch5 disk-suite 的边界

完整陷入和返回仍各切换一次 satp，执行 sfence.vma，完整返回保留 fence.i。单 hart 仅在调度、信号处理之后准备以下两种互斥的连续调用，每次完整返回先清空上一轮的额度。

- 身份查询只允许重复准备好的 getpid、getppid 或 gettid。答案来自当前任务，存在仅 S 态可访问的陷阱上下文中。汇编只改返回值和返回 PC，不碰浮点寄存器。
- 上次调用为 write、clock_gettime 或 rt_sigaction 时，可以为这三类调用准备临时页表。仅当用户 Sv39 根的第 2 项为空、RAM 末端不超过 0xc0000000，才复制根页并借用内核该项的 S 态 RAM 子树。原始两张根表均不改，不引入设备区。使用独立的 S 态栈，保留整数、浮点和 CSR 状态，返回前执行 fence.i。**这会在用户运行期间保留受特权位保护的内核 RAM 映射**，依赖内核子树不授予 U 权限和单 hart 串行复用。若需要严格的内核页表隔离或引入 SMP，应先禁用此路径或重做映射与并发保护。
- Rust 入口仅接受单页常驻缓冲区，按原用户页表检查范围和读写权限。只处理单调时钟系、非 SIGALRM 的信号动作和可同步完成的普通 RAM 文件写入。沿用原信号表、文件表和 VFS 写入实现。需要 RTC 采样、写入限额处理、文件监视、映射同步或缺页等时转回完整处理。跨页也回退，不在临时根下处理设备 I/O 或阻塞。
- 最多连续 32 次。非用户 ecall、已使能的待处理中断、最早墙钟或目标截止时间到达时立即回完整入口。信号交接、排队信号、待恢复掩码、CPU 或 POSIX 定时器阻止启动。单独存在尚未到期的墙钟闹钟不会禁用整批。完整陷入时把真实 rdtime 交给 Rust，先按累计内核区间拆分用户和系统时间，再发布统计和计算睡眠截止时间。内联计时不含最开始保存和最后恢复寄存器的指令。
- pselect6 只加速单个普通文件读集合或写集合。混合集合、空集合和无效 fd 仍走原检查。

## LA 调度及 RAM 写入

普通全局轮转在切换时检查可运行的进程。同一父进程的至少 8 个可运行进程与其他父进程的可运行进程竞争时，按同胞数量缩短每个同胞的时间片，除数上限 16。线程不计入同胞数量，有可运行实时任务或仅有一组可运行进程时保持原时间片。该策略保留轮转顺序，但会改变大规模 fork 时各进程所占的 CPU 份额。短写在缓冲区独立且不超过一页时尝试复用 VFS 的 RAM 写路径。信号动作发布只遍历已用进程和线程区间，保留存活、VM、sighand 和待处理信号检查。

## 复跑

交叉编译器、SDK 和固件见[环境说明](environment.md)。准备 mke2fs、debugfs、RV_CC、LA_JITTER_CC 和[两张 pre-20250615 原盘](a-ltp-sched-queries.md)。指定两个镜像路径后执行下列命令。

```sh
make fmt && make lint && make lint-la
make -j2 official-rv official-la
sh scripts/test-a-trap-cost.sh rv la
sh scripts/test-b-cpu-itimer.sh
sh scripts/test-b-vm-reap.sh
sh scripts/test-a-ltp-guards.sh
python3 scripts/test-a-dio-traps.py --rv-image "$RV_IMG" --la-image "$LA_IMG" --output "$(mktemp -d)/raw"
```

合成探针可以用 KERNEL 和 KERNEL_LA 指向对照 ELF。RV 用 rdtime 包围相对睡眠，分别连续查询三种身份 32、33、34 次后直接调用 nanosleep 或 clock_nanosleep，验证 18 个组合。另核对孤儿重挂、非主线程 TID、先读 /proc/self/stat 再读 getrusage 和 times。双架构检查信号动作别名、信号打断、非零写入、坏地址、跨页回退、偏移与读回，以及 100 个描述符的就绪位和关闭后的 EBADF。延迟取每次启动内三次测量的中位数，再跨三次启动取中位数。

原盘命令单独构建诊断内核，校验固定镜像及各 ELF 摘要，以只读方式直接执行盘内程序。每个架构依次跑 musl、glibc 的 dio_sparse（每项 12 秒），然后分别跑原脚本的 lmbench_all lat_sig -P 1 install。检查 16 个不同子进程、零值读取 TPASS、无失败或跳过、有效延迟、退出 0 和整次启动完成。保留各架构的 result.json、串口和内核摘要。此命令没有运行完整 LTP 或 lmbench 组。

## 2026-12-18 定向结果

| 架构及 libc | 原盘 dio_sparse 秒 | official 内核定向副本秒 | 原盘信号安装 μs |
| --- | ---: | ---: | ---: |
| RV musl | 8.845 | 8.975 | 9.8074 |
| RV glibc | 8.345 | 8.425 | 9.2498 |
| LA musl | 5.856 | 5.719 | 67.0394 |
| LA glibc | 6.844 | 6.470 | 65.8584 |

旧版同机 RV 原盘两项均触发超时，信号安装为 68.6399 和 64.253 μs。另用只缩小脚本选项范围的只读副本，从 official 内核的原执行入口复验。旧版四项都触发预算并退出 137，新版四项均有 TPASS 且退出 0。表中两类秒数均为宿主观测值。副本另跑每组 20 个关联 LTP 用例，四组共 592 条 TPASS、16 条 TCONF、无 TFAIL 或 TBROK。TCONF 涉及 adjtimex02、clock_nanosleep01 的 libc 分支及 sigpending02 的旧调用。不能将断言条数当作用例数或换算平台得分。
