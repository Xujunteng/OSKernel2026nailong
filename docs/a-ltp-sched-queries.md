# 原盘 LTP 调度查询与 TCONF 核对

本轮基于 #115 的 `4b61fd7`。使用 [pre-20250615 历史盘](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615)，串口报告 LTP 20240524。以下统计覆盖[指定的 20 题](a-ltp-sleep-sigqueue.md)和 RV、LA 各自的 musl、glibc。一次退出 0 仍可能有多个跳过的断言。

## 为什么有 18 条跳过

| 用例 | 原记录 | 原因及处理 |
|---|---:|---|
| [sched_getparam01](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/sched_getparam/sched_getparam01.c) | 2 | 只有 RV musl 的 libc 变体跳过。两个子进程分别查询自己和父进程，直接系统调用均能读到优先级 0。 |
| [adjtimex02](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/adjtimex/adjtimex02.c) | 4 | 每组 libc 变体主动跳过坏指针。直接调用已验证 EFAULT。 |
| [clock_nanosleep01](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/clock_nanosleep/clock_nanosleep01.c) | 8 | 每组 libc 变体避开请求和剩余时间两个坏地址，防止封装函数提前解引用。直接调用已验证两次 EFAULT。 |
| [sigpending02](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/sigpending/sigpending02.c) | 4 | 这批 ELF 把旧接口号标记为 -1。每组的 libc 和 rt_sigpending 变体均已验证成功和 EFAULT 两条路径。 |

[LTP 调度包装层](https://github.com/linux-test-project/ltp/blob/20240524/include/tst_sched.h)遇到 ENOSYS 会报告 TCONF。RV 原盘的 /musl/ltp/testcases/bin/sched_getparam01 动态引用 sched_getparam，要求 LP64D 解释器。仓库固定的 RV musl 源包中，两项调度查询直接返回 ENOSYS。给补充解释器增加 [查询补丁](../third_party/musl-rv64/sched-queries.patch)，继续由内核查找线程、检查用户内存并返回结果，musl 负责 errno 转换。保留原有的解释器选择、调度设置函数和内核策略。

其余 16 条跳过发生在被测系统调用之前。保留原始输出，不向内核注册 -1 号调用，也不改变测试选择或计分规则。

## 如何复验

按[环境说明](environment.md)准备工具，指定两张只读原盘路径。脚本核对固定盘摘要和 ELF，逐一检查两个变体的 TPASS 数及退出状态。任一目标程序有 TCONF、TFAIL 或 TBROK 即失败。使用 QEMU 9.2.1 默认时钟，单题 12000 ms，每次启动宿主上限 60 秒。

```sh
make fmt && make lint && make lint-la
make -j2 official-rv official-la
out=$(mktemp -d)
python3 scripts/test-a-ltp-sched.py --rv-image "$RV_IMG" --la-image "$LA_IMG" --output "$out/sched"
```

查看 `$out/sched/{rv,la}/result.json` 和各题的 `*.serial`。每个组合要求 sched_getparam01 通过 4 条、sched_getparam03 通过 6 条、sched_getscheduler02 通过 2 条。后两题检查不存在的 PID、非法 PID 和空输出地址。另可按[睡眠与排队信号复跑说明](a-ltp-sleep-sigqueue.md)在只读副本上执行同一份 20 题名单，按组对照各题断言和跳过数。
