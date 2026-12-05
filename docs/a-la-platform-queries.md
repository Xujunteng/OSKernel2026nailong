# LoongArch 时钟分辨率与 CPU 亲和性

盘内 LA musl cyclictest 会查询当前 CPU 亲和性。LoongArch 当前只在启动核运行用户任务。sched_getaffinity 写入一个代表 CPU 0 的机器字并返回实际写入字节数。sched_setaffinity 接受与 CPU 0 有交集的掩码，空交集返回 EINVAL。任务查找包括套件的 PID 1 和尚未回收的 PID。多核运行时应使用实际在线 CPU 集。

clock_getres 覆盖已有的 clock_gettime 时钟。墙钟分辨率来自 RTC 的 32,768 Hz 计数器，失去校准时使用秒级读值。单调时钟和 CPU 时间使用恒定计数器周期。已支持的时钟 ID 允许空输出指针。

```sh
python3 scripts/test-a-la-platform-queries.py --output /tmp/nailong-la-platform-queries
```

探针在 PLV3 核对实际分辨率、掩码、写入字节数、异常长度、无效指针和 PID。原版 LA musl cyclictest 还需要调度策略，带载项还依赖 hackbench 的端点和任务容量。 [Linux v6.12 调度 ABI](https://github.com/torvalds/linux/blob/v6.12/kernel/sched/syscalls.c) · [QEMU v9.2.1 RTC](https://github.com/qemu/qemu/blob/v9.2.1/hw/rtc/ls7a_rtc.c)
