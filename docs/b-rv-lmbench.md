# RV lmbench 延迟组联调

B 基线 `d660dcc` 上，RV musl 和 glibc 都能执行原盘 BusyBox、原脚本和 lmbench_all。在本次选用的 180 秒整组来宾期限内，两者均只打印延迟组标题，没有完成脚本。C 在 #30 中记录了同一现象，未给出当时专用期限。

## 定位

- 原盘 musl 的单项 `lat_syscall -P 1 null` 先校准循环次数和计时开销，再 fork 测量进程。GDB 回放显示父进程在 `benchmp_parent` 的控制管道上调用 select，经 musl 进入 syscall 72。基线返回 ENOSYS，libc 返回 -1，异常 fd 集保留输入位。父进程随后清理、终止并回收子进程；单项可以退出 0 且没有延迟结果。
- 两种架构共用 fd_set 的快照和就绪判定。RV 的 pselect6 接入现有文件描述符、管道等待队列、信号与时钟，处理 EBADF、临时掩码和剩余超时。只接好 pselect6 的中间版本已在 300 秒内实测到前七个 musl 延迟指标。原脚本会为不同项目反复启动 lmbench_all，每次自行校准，所以全套需要独立于单项的总时限。
- 基准的 start/stop 使用 getrusage(165)。本实现读取实际调度记账，区分当前线程、整个进程及已回收的子孙进程；其余 14 项非 CPU 计数目前未统计。原盘前台跟踪看到 benchmp 用 alarm(5) 给 waitpid 设置五秒保护，回收后调用 alarm(0) 取消。这两次都经由 setitimer(103) 操作进程的 ITIMER_REAL。
- `lat_sig -P 1 prot lat_sig` 在只读文件映射上触发真实写保护异常。RV 现在优先处理写时复制，剩余的同步页故障按用户映射和访问类型构造信号帧。探针验证处理器可修正映射后继续运行，并核对未处理故障的子进程 wait 状态。

- 原盘 `lat_fs` 的 `mkfile` 在用户栈上留出 128 KiB。原 32 KiB 栈下，musl 把 SP 从 `0xd4bc0` 降至 `0xb4bc0`，再向 ELF 只读区 `0xb4b80` 写入。四种尺寸的子进程均触发页故障，父程序仍可退出 0。RV 现为主栈默认预留 256 KiB，未写入的页共用零页，首次写入时才分配物理页。fork 沿用写时复制，栈底保留保护页，降低 RLIMIT_STACK 后 exec 采用新的软上限。

## 复现与结果口径

```sh
python3 scripts/run_disk_suite.py "$INVENTORY" --judge "$JUDGE" \
    --arch rv --libc musl --original-script lmbench \
    --rv-user-timeout-ms 2500000 --case-timeout 2530 --timeout 2545 --output "$OUT"
python3 scripts/test-b-rv-lmbench.py --output "$PROBE_OUT"
```

把 libc 改为 glibc 可运行另一套原盘脚本。默认来宾时限仍是 3000 毫秒；显式给长脚本的时限与两架构内核 Case 的 64 位毫秒字段一致。每个 libc 在同一内核上独立冷启动两次，使用默认时钟、只读比赛盘。保留原程序的负载、迭代次数和校准流程。完整串口、脚本结束标记、QEMU 退出和固定公开判分器的 36 个指标须分别核对。

原盘的 exec 子项在脚本执行 `cp hello /tmp` 之前使用 `/tmp/hello`，干净盘上没有这个文件。shell 子项使用的盘内 hello 文件又引用了制盘机的绝对路径。两种 libc 的原盘子项均已单独跟踪。直接 exec 的子进程退出 1，shell 中的命令退出 127，父进程用空状态指针回收。公开判分器会收到两行正延迟，应按各自实际执行的失败路径解读。原盘使用的测试文件放在内核 RAM 工作区，文件吞吐应按这一路径解释。

原盘 `lmdd` 向 `/var/tmp/XXX` 请求写入 8192 字节时，公共 VFS 的普通文件 I/O 按 4096 字节缓冲截短请求。程序报告短写，随后依赖完整输入的 pagefault 和 mmap 项报告文件过小。C 可在普通文件路径分块完成大请求，并保留真实错误或空间不足时的部分写入。原盘 `lat_fs` 的建删速率按尝试次数计算，核对时也要检查实际成功的操作次数及 RAM 节点容量。

`lat_ctx -P 1 -s 32 2 4 8 16 24 32 64 96` 在测量第一个环之前会尝试为最大的环创建 96 条管道。独立 musl 回放在 create_pipes 失败处读到目标 96、成功 4，控制管道已经占用一部分 VFS 管道槽。缺少上下文切换结果时，应先核对管道、每进程 fd 和文件表容量，再判断进程数是否够用。[公开判分器](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge/judge_lmbench-musl.py) · [上游 lmbench 计时框架](https://github.com/intel/lmbench/blob/master/src/lib_timing.c) · [上游 lat_ctx](https://github.com/intel/lmbench/blob/master/src/lat_ctx.c)

## 正式入口的 120 秒回归

2026-12-02 从比赛脚本修复提交 `8d1c791` 接入 B 分支的 `eb63b32` 和 `5be4365`。在 RV 上保留了集成版的 ppoll 参数检查顺序、32 位 nfds 和 RLIMIT_NOFILE 软上限。pselect6 单独读取 fd_set 和信号掩码；普通访存异常仍可由父进程按 SIGSEGV 回收。正式入口继续为每个 lmbench 脚本提供 120 秒。

QEMU 9.2.1 使用同一 `make all` 内核（RV SHA-256 `e620745a15db38f5864eede983923f3c3bd5fa20e94e8ed0aff59ef2cf3ad8a5`），读取历史 EXT4 原盘。两个独立冷启动使用各自的临时磁盘快照，在互不重叠的宿主 CPU 上同时运行。按公开判分器 `d1bb3a3c` 核对原始串口：

| RV 组合 | 修复前 120 秒 | 第一轮 | 第二轮 |
| --- | ---: | ---: | ---: |
| musl | 0/36 | 3/36 | 2/36 |
| glibc | 0/36 | 2/36 | 2/36 |

四次都产生了系统调用、读取延迟；第一轮 musl 还产生了写入延迟。首项在约 41–45 秒输出，读取在约 84–87 秒输出。四次都在后续项目执行期间触发组限，内核继续运行下一组。历史专测在每组 2500 秒的预算下获得过 24/36，不能将它记入这两轮正式入口结果。

两轮 RV 整盘中 glibc BusyBox 均在最后一条 find 前超时（53/55）。另用相同宿主 CPU、新旧内核分别从原盘冷启动至同一组，两者都实际跑完 find、获得 54/55 并正常结束该组。复核该现象时应记录主机负载、组限和串口。

## 前两项的计时分解

在 `bd87793` 上分别观察历史盘的 `lat_syscall -P 1 null` 和 `lat_syscall -P 1 read`。musl 诊断盘使用原盘逐字节导出的脚本、BusyBox 和 lmbench ELF；两轮各配一次无断点冷启动，第二轮对调宿主 CPU。表中时间从各命令进入 `benchmp` 算起。首次校准包含选取测量时长、估算计时器开销和测循环开销。

| RV musl 原盘命令 | 首次校准 | 其中测循环开销 | 随后子进程测量 | 最后回收子进程 |
| --- | ---: | ---: | ---: | ---: |
| null | 29.59–29.95 s | 23.51–23.71 s | 12.06–12.51 s | 9–12 ms |
| read | 33.23–33.49 s | 23.85–25.14 s | 12.98–13.69 s | 10–11 ms |

第二轮读取原程序的 CPU 记账值，两个循环校准阶段分别消耗 23.57 s 和 23.71 s 用户态 CPU。两轮无断点对照从延迟组标题到第二行输出分别用 82.88 s、87.52 s。

glibc 的独立调度计数同样使用原盘与 120 秒组限。从 exec 装载程序到退出，null 用 42.83 s，read 用 44.07 s。两者 fork 前各用约 31 s。之后父进程等待事件分别用了 11.83 s、12.69 s，同期工作子进程各实际占用 CPU 11.82 s、12.69 s。等待时间与子进程运行时间重叠，最后回收很快。未插桩的 glibc 对照从组选中到前两项输出用 45.43 s、88.88 s。

这些数据用于区分校准和内核开销。比较内核改动时保持原程序的校准、迭代、时钟和组限一致，另报底层单次操作延迟与整组得分。
