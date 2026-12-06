# C 文件系统续作，2026-12-06

本轮从 PR #35 的 `228066838da3ea41a3bfa6d41a569210b7bc524c` 开始。恢复的本地 bundle 头为 `85109cf`，与远端头的源码树一致。A #43 `a33a6c1` 和 B #33 `78f9e20` 只用于共享接口核对。上一轮结果见 [文件系统专项](c-20261206-filesystem.md)。

## procfs 与进程组

两个比赛运行器都拥有真实的内核监督器。RV 由 `Run` 持有 PID，LA 由 `SuiteSupervisor` 持有。它是测试根进程的父进程，负责孤儿收养和回收。已有 getpgid 和 getsid 接口将它视为会话和进程组的领导者。procfs 直接接收这个运行器对象的 PID 和启动时间，显示其等待状态及 PPID 0。RV 的普通进程快照从实际任务、父关系和进程组成员资格生成，保留 fork 后的进程名和 PID 的真实生命周期。

| 原盘 musl ELF | 架构 | 基线 TPASS / TFAIL / TBROK / TCONF，退出码 | 修改后 TPASS / TFAIL / TBROK / TCONF，退出码 |
| --- | --- | --- | --- |
| getpgid01 | RV、LA 各自实跑 | 7 / 0 / 1 / 0，2 | 8 / 0 / 0 / 0，0 |
| getpgid02 | RV、LA 各自实跑 | 2 / 0 / 0 / 0，0 | 2 / 0 / 0 / 0，0 |

新增断言核对 `getpgid(1)` 与实际 `/proc/1/stat` 的 PGID。一条双架构进程 VFS 探针同时核对监督器、测试父进程和 fork 子进程的 PID、PPID、PGID、SID 与 stat 的 52 字段。两架构来宾和 QEMU 均退出 0。固定公开判分器对这两题合计 RV 9 → 10、LA 9 → 10。判分输入来自原版 ELF 的串口和实际退出码。

本地证据在 `build/c-dec06-continuation/`，包括 `baseline-rv/`、`baseline-la-repeat/`、`proc-rv/`、`proc-la/`、`proc-probe-final/` 和 `proc-score-d1bb3a3c.json`。使用 QEMU 9.2.1、Rust 1.99.1、RV 串口 OpenSBI 1.7、只读 pre-20250615。公开判分器固定为 `d1bb3a3c4b27274e196a2648518525c1a304e339`。

```sh
python3 scripts/run_disk_suite.py "$INVENTORY" --judge "$JUDGE" --group ltp \
  --libc musl --case getpgid01 --case getpgid02 --rv-musl-lp64d --output "$OUT/original"
python3 scripts/test-c-process-vfs.py --checkout "$PWD" --expect-execve --output "$OUT/probe"
```
