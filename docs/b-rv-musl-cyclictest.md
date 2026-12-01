# RV musl cyclictest 调度与计时联调

在 B 基线 `c47be96` 上，历史盘的四次 cyclictest 都在创建测量线程前退出。跟踪盘内 ELF 看到 `sched_getaffinity`、`clock_gettime`、`sched_getscheduler` 和 `sched_getparam` 返回 ENOSYS。打印 “unable to get scheduler parameters” 的直接原因是对当前任务的 `sched_getparam(0, &old)` 失败。原程序会先切换到 FIFO/1 并恢复策略来检查权限，随后创建优先级 99 的测量线程。

## B 接入的接口

- 单 hart 的有效 CPU 是 0。亲和性调用实际检查调用者的缓冲区和目标 TID，按 RV64 内核 mask 大小写回。进程和线程各有调度属性。带盘运行队列按实时优先级派发 FIFO，阻塞或主动 yield 的任务会让出 CPU，较高优先级任务就绪时可抢占。相同优先级的 FIFO 任务不会仅因时间片到了而轮转。支持普通策略、FIFO 和 RESET_ON_FORK。
- RV 的单调时间来自设备树 timebase 和硬件计数器，墙钟来自 Goldfish RTC。相对、绝对睡眠均交给现有定时器和调度等待队列；收到信号可以提前返回。现场 RV timebase 为 10 MHz，`clock_getres(CLOCK_MONOTONIC)` 返回 100 ns。原盘程序只有在分辨率恰为 1 ns 时才跳过高分辨率告警。
- cyclictest 对一段 30 字节的映射调用 `mlock`。RV 磁盘内核无交换分区，用户页由映射持有；内存锁定须验证完整范围并提前准备需要的页。独立探针核对页驻留及 fork 后的隔离。

## 历史盘复跑

使用固定公开判分器 `d1bb3a3c`，原盘只读。每轮启动新的 QEMU，使用默认时钟。记录运行器的源码、ELF 和镜像 SHA-256、串口及逐项判分结果。

```sh
python3 scripts/run_disk_suite.py "$INVENTORY" --judge "$JUDGE" \
    --arch rv --libc musl --original-script cyclictest \
    --rv-user-timeout-ms 180000 --case-timeout 190 --timeout 210 --output "$OUT"
python3 scripts/test-b-rv-sched.py --output "$PROBE_OUT"
```

原脚本分别使用 `-a -i 1000 -t1/-t8 -p99 -D 1s -q`。逐项检查实际线程号、每线程循环次数和以微秒计的延迟。带载的两项还需确认 hackbench 在采样期间运行。它使用 10 组共 400 个任务；在当前 RV 文件层，首个 `socketpair(AF_UNIX, SOCK_STREAM, 0, sv)` 返回 ENOSYS，hackbench 在创建工作进程前退出。脚本随后仍会测量并打印两项 STRESS 的延迟。公开判分器在缺少成功终止 hackbench 的标记时，将整个组合计为 0/4。

C 需提供实际可双向收发的本地流式 socket 对。进到 fork 后，B 还需与 A、C 联调 400 个工作进程的任务、地址空间和文件表容量。当前单个测试的进程/任务预算分别为 8 个子进程和 32 个驻留任务，共享 VFS 当前提供 16 张进程文件表。请在压力进程确实存活并产生消息流量时复跑，才能验收带载延迟。[原版比赛脚本](https://github.com/oscomp/testsuits-for-oskernel/tree/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/scripts/cyclictest) · [公开判分器](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge/judge_cyclictest-musl.py)
