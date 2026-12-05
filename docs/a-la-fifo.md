# LoongArch 单核 FIFO 与调度属性

LoongArch 磁盘运行器使用同一套任务属性实现 sched_getattr、sched_setattr 和原有 raw sched_getparam、sched_setparam、sched_getscheduler、sched_setscheduler。SCHED_OTHER 使用原有时间片。SCHED_FIFO 使用 1 到 99 的优先级，在就绪任务中选择最高优先级，同优先级按入队顺序运行。阻塞后唤醒和主动让出排至本级队尾，较高优先级就绪时立即重选。致命信号的内核交付可优先调度，避免同组 FIFO 线程阻止整个线程组退出。fork 可继承策略，也可通过 RESET_ON_FORK 恢复到 SCHED_OTHER。子任务的 CHILD_SETTID 在首次切入自己的地址空间时写回。

当前套件只有启动核运行用户任务。case 截止计时器照常限制整个测试。RR、DEADLINE、SCHED_OTHER 的非零 nice 与利用率夹限暂未实现。属性结构读取支持 48/56 字节与零填充扩展；超过已知结构后的非零扩展返回 E2BIG。

原盘 LA musl 的 libc SHA-256 为 `816cff1d1abbef3f1423bbce01a56f00c97b6ff8e20d49966c9d4b6d27e5e7be`。其中 sched_getparam、sched_getscheduler、sched_setscheduler 直接产生 ENOSYS，没有 syscall 指令。串口跟踪也显示 cyclictest 打印调度参数错误前没有调用这几个内核号。原盘 libc 的兼容路径需与用户程序装载联调。

```sh
python3 scripts/test-a-la-sched.py --output /tmp/nailong-la-fifo
```

PLV3 探针执行真实系统调用，核对结构大小和错误路径、高优先级抢占及睡眠唤醒、同优先级主动让出、fork 属性和延迟子 TID 写回。 [Linux v6.12 调度 syscall](https://github.com/torvalds/linux/blob/v6.12/kernel/sched/syscalls.c) · [Linux v6.12 UAPI](https://github.com/torvalds/linux/blob/v6.12/include/uapi/linux/sched/types.h)
