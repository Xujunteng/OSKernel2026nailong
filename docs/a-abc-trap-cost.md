# RV 陷入路径与 LA 信号安装复验

以 #116 的 `c6db65f` 为对照，使用 `nightly-2025-05-20`、QEMU 9.2.1、单核 1 GiB、默认时钟，RV 串口确认 OpenSBI v1.7。保留 #119 已生效的组预算以及 LTP 单项策略。改动在现有 ch5 派生代码和团队测试框架内完成，来源见 [THIRD_PARTY.md](../THIRD_PARTY.md)。

## 为什么保留完整陷入路径的屏障

RV 在 `__alltraps` 和 `__restore` 切换页表各一次，两个方向都执行 `sfence.vma`，完整返回还执行 `fence.i`。不能根据空系统调用延迟断定其中某一条指令占了全部开销。直接删屏障会影响页表变更、指令更新和进程隔离。此次只让满足以下条件的查询留在原地址空间。

- 单 hart 的 disk-suite 在调度和信号处理后，按当前任务重新读取 TGID、父 PID 或 TID。答案存在仅 S 态可访问的陷阱上下文中，不使用用户提供的返回值。每次完整返回先清空旧额度。
- 用户 ecall 号必须和本次准备的查询完全相同。最多连续处理 32 次。中断、异常、其他 syscall 或已使能的待处理中断都回完整路径。待处理信号、信号交接、待恢复掩码或定时器表非空时不启用。
- 保留整型寄存器和用户栈，内联分支只改变返回值与返回 PC，不访问浮点寄存器。用两次读时钟之间的区间累计内核开销，在下一次正常陷入时从用户区间移到系统区间。测量不含入口和尾部恢复指令。
- 单核下，另一进程若要改变亲子关系，必先经过调度。将来启用 SMP、系统调用跟踪或过滤时，需要关闭这条路径或显式处理跨核失效与每次调用的可观察性。普通 read/write、缺页和切换仍走完整路径。

`pselect6` 只加速单个普通文件读集合或写集合，继续使用已检查的快照，按 nfds 清理高位。混合集合、空集合、无效 fd 等走原路径。LA 的信号动作发布只遍历进程与线程的已用区间，保留存活状态、共享地址空间和 sighand 检查。

## 可复跑的正确性检查

依赖与交叉编译器路径见 [环境说明](environment.md)，另需 mke2fs、RV_CC 和 LA_JITTER_CC。对比两个版本时把同一份新探针指向两套 ELF，交替启动。基线内核路径可通过 KERNEL、KERNEL_LA 指定。

```sh
make fmt && make lint && make lint-la
make -j2 official-rv official-la
sh scripts/test-a-trap-cost.sh rv la
sh scripts/test-b-cpu-itimer.sh
sh scripts/test-b-vm-reap.sh
sh scripts/test-a-ltp-guards.sh
make test
```

独立的只读合成盘检查父子身份、查询时的信号投递、信号动作别名与错误地址、100 个描述符的就绪位和关闭后的 EBADF。每项打印三次来宾平均纳秒数，先在每次启动内取中位数，再跨三次启动取中位数。只对返回值、串口完成标记、超时和退出状态作硬断言，速度需在同机低负载下比较。

## 历史盘对照范围

按 [历史盘说明](a-ltp-sched-queries.md)核对两张 pre-20250615 原盘，使用只读挂载，分别在 /musl 和 /glibc 执行原脚本中的 lmbench_all 子命令。RV 测 `lat_syscall -P 1 null`、`lat_select -n 100 -P 1 file`。LA 测 `lat_sig -P 1 install`、`lat_sig -P 1 catch`、`lat_sig -P 1 prot lat_sig`、`lat_pipe -P 1`。校验每个 ELF、退出码和对应的数值行。退出 0 但没有指标的调用单列为缺测。

这些是直接执行单个 ELF 的诊断，不能代替含前序命令的正式整组复跑，也不能据此推算 iozone、dio_sparse、整组覆盖率或平台分数。独立的 dio_sparse 定向测试使用只更换入口脚本的副本，内核和各题 ELF 与对应测试版本一致。
