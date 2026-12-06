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

## RAM 和共享文件映射

mmap 保留文件来源、起始偏移和访问权限。首次硬件访问、内核用户地址访问或 mlock 才准备数据。RAM 的共享映射与文件读写使用同一缓存页，私有映射从缓存页读取，在首次写入时分离。只读 EXT4 的共享映射按页读取并复用缓存。关闭 fd、rename、unlink 后，文件引用继续有效。文件 futex 的键由持久文件标识和文件内偏移组成，物理页回收或 inode 槽复用不会混淆等待者。LA 的每页记录仍为 4 字节，单独保存活跃文件映射和驻留页的元数据。

双架构 VFS、管道、Unix IPC、文件映射探针共七项通过。64 页稀疏文件在同时建立共享和私有映射后仍占 0 个 512 字节块。访问其中一页后占 8 个块。探针同时验证私有映射写入前的可见性、写入隔离、文件重命名和解除链接后的首次取页。宿主 EXT4/VFS 50 项通过，双架构正式功能组合使用 locked/offline 构建成功。

原盘 musl ELF `mmap01`、`mmap02`、`ftruncate01`、`ftruncate03` 在两架构分别为 1、1、2、4 条 TPASS，四项均为零 TFAIL、TBROK、TCONF，来宾退出 0。LA `mmap17` 1 条 TPASS，退出 0。RV `mmap17` 按版本检查 TCONF，退出 32，与基线一致。本组两次 QEMU 均退出 0，公开判分无变化。

证据在 `pager-vfs/`、`pager-ltp-{rv,la}-final/`、`pager-host.log` 和 `pager-official-build-final.log`。双架构来宾探针可用 `python3 scripts/test-c-vfs.py --output "$OUT/pager"` 重跑。

## RAM 文件截断

`truncate`、`ftruncate` 和 `O_TRUNC` 共用大小变更。RAM 从文件索引摘下超出 EOF 的整页，仍有 pin 的页保持占用。RV 在监督器的各地址空间撤销相应 Sv39 叶子和私有副本。LA 撤销活动地址空间中的叶子，并更新其他进程的后备记录。复用旧物理页须等最后一个 pin 释放。两架构返回用户态时刷新 TLB。文件增长后，原 VMA 可在首次访问时以增长后的数据重新取页。

宿主 Linux 7.0.0-44 的 memfd 对照确认锁页可截断，缩短后整页触发 SIGBUS，增长后整页按零读取。共享末页的截去部分清零，同一末页上已分离的私有写入保留。双架构用户态探针覆盖跨进程驻留映射、未触页、私有副本、mlock、跨 EOF copyout、共享 futex 在重增长度后的唤醒、`O_TRUNC`，以及交替占用两文件的 32 轮映射、截断和卸载。每架构累计测试 3,072 个被截断的共享页及另外一个文件中同规模的数据，逐页验证零值和哨兵。两架构来宾和 QEMU 均退出 0。宿主 EXT4/VFS 50 项和双架构正式功能构建通过。 [Linux 页缓存截断接口](https://www.kernel.org/doc/html/v6.12/core-api/mm-api.html)

| 原盘 musl ELF | RV 和 LA 基线 TPASS / TFAIL / TBROK / TCONF，退出码 | RV 和 LA 候选 TPASS / TFAIL / TBROK / TCONF，退出码 |
| --- | --- | --- |
| truncate02 | 0 / 2 / 0 / 0，1 | 2 / 0 / 0 / 0，0 |
| truncate03 | 0 / 0 / 1 / 0，2 | 0 / 0 / 1 / 0，2，缺少 nobody 账户 |
| ftruncate04 | 0 / 0 / 1 / 0，2 | 0 / 0 / 1 / 0，2，测试框架无法读取内核配置 |

同组的 `mmap01`、`mmap02`、`ftruncate01`、`ftruncate03` 两架构分别保留 1、1、2、4 条 TPASS，均退出 0。固定公开判分器对此组每架构 7 → 9，合计增加 4 分。原盘证据在 `truncate-{rv,la}/`，探针、宿主 Linux 和公开判分别为 `truncate-vfs/`、`linux-truncate-native.log` 和 `truncate-score-d1bb3a3c.json`。

## MAP_SHARED_VALIDATE

公共 VMA 解析接受文件的 `MAP_SHARED_VALIDATE`，并将共享类型传给双架构页映射层。未知或未支持的标志返回 `EOPNOTSUPP`。匿名映射使用该类型仍返回 `EINVAL`。宿主 VMA 9 项通过，双架构用户证据包含通过该类型建立的只读 EXT4 别名。 [Linux mmap](https://man7.org/linux/man-pages/man2/mmap.2.html)

原盘 musl `mmap20` 在 RV、LA 各从 0 TPASS、1 TFAIL、退出 1 变为 1 TPASS、0 TFAIL、退出 0。四次执行的 TBROK 和 TCONF 均为 0。两架构 `mmap01/02` 各保留一条 TPASS，退出 0。固定公开判分器对三题每架构 1 → 2，合计增加 2 分。证据在 `mmapabi-{rv,la}/`、`mmapabi-guest/` 和 `mmapabi-score-d1bb3a3c.json`。

## 文件描述上的 flock

共享和独占锁由打开文件描述持有。dup 和 fork 共享同一个锁。不同描述按 inode 检查冲突，支持 `LOCK_NB`、显式解锁、锁模式转换和最后一个描述关闭时唤醒等待者。宿主 Linux 对照确认非阻塞升级失败会先释放原共享锁。双架构进程 VFS 探针验证失败升级、同 inode 不同描述冲突、dup 后中间关闭和最后关闭唤醒。 [Linux flock](https://man7.org/linux/man-pages/man2/flock.2.html)

| 原盘 musl ELF | RV 和 LA 基线 TPASS / TFAIL / TBROK / TCONF，退出码 | RV 和 LA 候选 TPASS / TFAIL / TBROK / TCONF，退出码 |
| --- | --- | --- |
| flock01 | 0 / 3 / 0 / 0，1 | 3 / 0 / 0 / 0，0 |
| flock02 | 0 / 3 / 0 / 0，1 | 3 / 0 / 0 / 0，0 |
| flock03 | 0 / 2 / 1 / 0，3 | 3 / 0 / 0 / 0，0 |
| flock04 | 0 / 2 / 0 / 0，1 | 6 / 0 / 0 / 0，0 |
| flock06 | 1 / 3 / 0 / 0，1 | 4 / 0 / 0 / 0，0 |

所有候选原版 ELF 和 QEMU 均退出 0。两架构公开判分各 1 → 19，合计增加 36 分。证据在 `flock-base-{rv,la}/`、`flock-{rv,la}/`、`flock-guest/` 和 `flock-score-d1bb3a3c.json`。

## EXT4 连续读

一次普通读操作复用已校验的 EXT4 inode。磁盘读按文件块边界分段，向用户缓冲区提交时单独按用户页边界分段。用户地址与文件偏移不对齐时，完整 4 KiB 的文件块仍走一条 VirtIO 请求。后续用户页不可写时保留已交付的前缀和相应文件偏移。双架构探针以原文件向跨页缓冲区 copyout，验证保护页时短读，以及解除保护后继续读取。宿主 EXT4/VFS 50 项、双架构正式构建和七项来宾 VFS 探针通过。

使用同一原盘 BusyBox 执行 `sha256sum /musl/lmbench_all`。每架构按前、后、前、后交替冷启动，四次 ELF 和 QEMU 均退出 0，摘要与宿主读取一致。下表计入完整冷启动的 VirtIO 请求。两轮分别产生相同的请求数和扇区数。

| 架构 | VirtIO 读请求，前 → 后 | 扇区，前 → 后 | 两次宿主墙钟，前 → 后 |
| --- | ---: | ---: | --- |
| RV | 3,981 → 1,496 | 8,881 → 8,881 | 1.982 / 1.899 s → 0.865 / 0.772 s |
| LA | 4,443 → 1,846 | 11,667 → 11,667 | 2.910 / 2.974 s → 2.352 / 2.080 s |

墙钟只描述这个工作负载。原盘 musl `readv01/02`、`preadv01/02`、`preadv201/202` 在 RV、LA 各为 10、5、3、8、6、8 条 TPASS，均零 TFAIL、TBROK、TCONF，退出 0。证据在 `io-alternating-summary.json`、`io-alternating-*/`、`io-ltp-{rv,la}/` 和 `io-guest/`。

## 已驻留私有页的锁页行为

宿主 Linux 的可写私有 RAM 映射先读入、再 mlock 时完成 COW。随后的原文件写入不会改变该私有页。RV 的锁页路径现在也在已建立只读硬件叶子的私有 RAM 映射上完成 COW。双架构文件映射探针按这一顺序通过。EXT4 已校验来源单独以可失败分配保存，RAM 与静态运行库映射只持有其较小的后备描述。

原盘 musl `mlock01` 在 RV 和 LA 各 4 TPASS、零 TFAIL、TBROK、TCONF，退出 0。`mlock02` 各 1 TBROK、其余计数为零，退出 2，原因是测试初始化无法查到 nobody。两架构 `mmap01/02` 各 1 TPASS，退出 0。日志在 `mlock-file-probe/` 和 `mlock-ltp-{rv,la}/`。双架构正式构建、Clippy 与格式检查通过。LA 容量探针在 1 GiB、256 MiB 和 257 MiB 三个配置均通过，保持 416 进程槽使用的 4 字节页面记录。

## lat_ctx 定位和交接

RV 原盘完整参数在诊断内核上仍打印 2、4、8 进程的指标。此后每次异常前，PID 3 的 fork 均在已有 8 个子进程槽占用时返回 `-EAGAIN`，未观察到 pipe2 失败。故障时实际 Sv39 页表对 `0x400000000` 无叶子，`cleanup_overhead+0x34`（`0x1bedc`）在解引用管道描述数组前出错。回溯到二层返回地址 `0x6d67c`，反汇编显示原 ELF 的 `benchmp_child_sigchld` 把 `_benchmp_child_state`（`0xc90b8`）直接作为清理回调上下文，导致该值被按 `lat_ctx` 的状态结构解释。B #33 `78f9e20` 中也仍是 8 个子进程槽。

最小复现为同一原盘 musl ELF 的 `lat_ctx -P 1 -N 1 -s 32 16`。原上限触发同样的 fork 失败和地址异常。只在临时对照内核上将上限调至 18 后，同一 ELF 打印 16 进程结果并正常退出。B 可用这条命令复核进程容量接口。记录在 `ctx-rv-diagnostic2/` 和 `ctx-rv-16-cap{8,18}/`，未提交的诊断补丁及构造专项的本地脚本在 `repro/`。 [上游计时框架](https://github.com/intel/lmbench/blob/master/src/lib_timing.c)

LA 使用原参数在 120 秒内产生 4、8、16 进程指标，来宾超时。相同 ELF 仅将重复次数改为 `-N 1` 后，2、4、8、16、24、32、64、96 八组均有正指标，来宾与 QEMU 退出 0。较短重复次数只用于定位。两轮的来宾诊断均记录 syscall 165 和 103 的 ENOSYS。B #33 已接入 LA 的 103，可在后续共享接口复验时对照 165 和计时结果。A 可单独复核原重复次数下的调度耗时。当前证据只确定 LA 专项时限与重复次数的关系。日志在 `ctx-la-120s/` 和 `ctx-la-one-repetition/`。

## 最终共享接口复核

C 的 procfs 提交 `2fd5b86` 推送后，B #33 更新到 `36084c0`。B 在 RV 也从真实监督器和组长发布进程快照，并用 `ProcStat` 提供线程数、进程及子进程的 CPU 时间。后续评审需对齐 `file_transfer` 的快照入口、任务的命令名和启动时间字段，以及 procfs 记录类型。C 的 LA 监督器来源、按 proc fd 筛选快照的逻辑和双架构原盘及用户态证据可与 B 的线程、记账字段配合。B 的 wait4 改动留在 #33。两支本轮只核对源码接口。A #43 仍为 `a33a6c1`。

本轮新增通过原盘 musl 的 `getpgid01`、`truncate02`、`mmap20` 和 `flock01/02/03/04/06`，两架构各八个用例由失败转为退出 0。对这些专项，固定公开判分器 RV 增加 22、LA 增加 22。后续 C 工作包括 `mmap-corruption01`、fcntl 记录锁与原盘其余文件用例。辅助盘等待 A 的第二 VirtIO 设备、独立 DMA 队列与稳定设备标识，以及 B 的 `LTP_DEV` 传递。原盘 `fallocate04/05/06` 已确认在申请设备时 TBROK，当前保持原题日志。

## POSIX 文件记录锁

RV 和 LA 共用 `F_GETLK`、`F_SETLK` 与 `F_SETLKW`。记录锁按进程 fd 表和文件身份持有，关闭该进程指向同一文件的任意 fd 时释放，覆盖 dup3 替换、CLOEXEC 和退出。fork 共享父进程的打开描述，父进程的记录锁归父进程所有。已有 flock 仍随打开描述存续。阻塞请求保存归一化后的范围，使用已有 fd 等待和信号递送，检测锁等待环。 [Linux 记录锁 ABI](https://man7.org/linux/man-pages/man2/fcntl_locking.2.html)

以 `f3f9e79` 为基线，使用原盘 musl ELF 和固定环境。下列 12 题在 RV 和 LA 均由非零退出转成退出 0。

- `fcntl05/09/10/11/13/15/16/17/19/20/21/22`。
- LA `fcntl14` 另有 96 条 TPASS，退出 0。RV 原题的 133 号 `rt_sigsuspend` 返回 ENOSYS，父进程提前解锁，需由 B 配合复验。
- `fcntl18` 的前两项 EFAULT 断言在 RV、LA 各通过两条。随后原题的 `getpwnam("nobody")` 返回空指针，子进程解引用失败。LA 父进程仍退出 0，第三块按未通过记录。RV 报 TBROK、退出 5。 [原题 fcntl14](https://github.com/oscomp/testsuits-for-oskernel/blob/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/ltp-full-20240524/testcases/kernel/syscalls/fcntl/fcntl14.c) · [原题 fcntl18](https://github.com/oscomp/testsuits-for-oskernel/blob/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/ltp-full-20240524/testcases/kernel/syscalls/fcntl/fcntl18.c)

固定公开判分器对上述 14 题专项在每架构从 7 增至 22，合计增加 30。判分输入用历史脚本格式封装实际串口和退出码，原题结果仍以真实断言为准。原盘核对了整盘和 ELF 摘要，相关 QEMU 启动均退出 0，RV 串口显示 OpenSBI 1.7。

用户态探针在 RV 和 LA 核对三种 whence、负长度与到 EOF 区间、合并与拆分、读写冲突、EFAULT、EBADF、EINVAL、EOVERFLOW、阻塞和 EINTR，以及 fork、dup、独立描述关闭、退出和 exec 的锁生命周期。两架构来宾各两组均退出 0。复跑命令如下。

```sh
python3 scripts/test-c-process-vfs.py --checkout "$PWD" --expect-execve --record-locks \
  --output "$OUT/record-lock-probe"
```

本地证据在 `build/c-final-20261206/` 的 `original-before/rv`、`la-original-before/la`、`record-lock-after/rv`、`la-record-lock-after/la`、`record-lock-probe` 和 `record-lock-score-d1bb3a3c.json`。LA 构建在独立 checkout 运行，避免嵌套 checkout 重复加载上层 Cargo 链接参数。


## RAM 硬链接

双架构共享 `linkat`，按目标文件的 inode 共享内容、权限、锁、映射和链接数。额外名字用独立目录项存储，最后一个名称删除后，已有 fd、映射和执行文件引用仍按既有规则保留。移动、交换和删除按目录项定位。已打开的 fd 和 procfs 执行链接继续引用原对象。链接范围为可写 RAM；复用既有只读 EXT4 和 VFAT 路径。 [Linux linkat](https://man7.org/linux/man-pages/man2/link.2.html)

| 原盘 musl ELF | RV | LA |
| --- | --- | --- |
| `link02` | ENOSYS → 2 TPASS，退出 0 | ENOSYS → 2 TPASS，退出 0 |
| `link05` | ENOSYS → 新建 1,000 个硬链接，退出 0 | ENOSYS → 新建 1,000 个硬链接，退出 0 |
| `fstat02` | 准备 TBROK → 5 TPASS，1 TFAIL，退出 1 | 准备 TBROK → 6 TPASS，退出 0 |

RV `fstat02` 的 `st_nlink = 2` 断言通过。剩余断言将 174 号 `getuid` 的 ENOSYS 转成无符号 uid 后与 `st_uid` 比较，由 B 核对调用身份接口。LA 整题通过。`renameat201/202` 在两架构各保留 6/1 条 TPASS，退出 0。固定公开判分器对表内三题专项 RV 增加 8、LA 增加 9，包含 RV `fstat02` 已实际通过的部分断言。两项开发合计专项 RV +23、LA +24。

独立用户态回归核对链接后的 inode、链接数、数据可见性、跨目录改名、同 inode 改名、符号链接的跟随选项和最后一个名称删除后的 fd 生命周期。与记录锁一起在 RV 和 LA 各两组均退出 0。宿主 EXT4/VFS 50 项、双架构正式配置 Clippy 和格式检查通过。原题与回归日志在 `links-before/`、`file-ltp/`、`links-confirmed/`、`links-probe-confirmed/`。公开判分记录为 `link-score-d1bb3a3c.json`。

```sh
python3 scripts/test-c-process-vfs.py --checkout "$PWD" --expect-execve --record-locks \
  --hard-links --output "$OUT/links-probe"
```

原盘记录锁和硬链接的专项对照使用相同架构内存配置，两架构均为单核。LA 使用 1 GiB；RV 原盘 CLI 回放沿用该脚本默认的 128 MiB，独立容量探针使用 1 GiB。原盘在回放中按摘要核对，并以只读块设备打开。

## mmap-corruption01 容量定位

只读原盘 musl ELF 在 RV 和 LA 都复现访存异常，故障地址为 `0xffffffffffffffff`。原题对同一个新文件执行 `ftruncate(fd, 128 MiB)`，随后申请 128 MiB 的 `MAP_SHARED` 并直接 `memset`，中间没有检查两次返回值。原 ELF 的全局数据和调用点反汇编与该源码一致。 [原题 mmap-corruption01](https://github.com/oscomp/testsuits-for-oskernel/blob/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/ltp-full-20240524/testcases/kernel/mem/mmapstress/mmap-corruption01.c)

最小复现为新建 0600 的可写文件后调用以下接口。在固定工具链的独立容量探针中，RV 和 LA 得到同一组结果。

| 调用 | RV 和 LA 实际结果 |
| --- | --- |
| `ftruncate(fd, 128UL << 20)` | `EFBIG` |
| 任意有效可写 fd 上的 `mmap(NULL, 128UL << 20, PROT_READ \\| PROT_WRITE, MAP_SHARED, fd, 0)` | `ENOMEM` |
| `mmap(NULL, 128UL << 20, PROT_READ \\| PROT_WRITE, MAP_PRIVATE \\| MAP_ANONYMOUS, -1, 0)` | `ENOMEM` |
| 对同一文件截断到 4 KiB 并建立共享映射 | 成功，映射写入可立即由 `pread` 读出 |

宿主 Linux 同样建立 128 MiB 共享映射，给每页写入哨兵，再从 fd 逐页读取对照。截断为零并增长后，逐页经旧映射读到零。双架构容量探针及 QEMU 均退出 0。证据在 `mmap-capacity-confirmed/` 和 `mmap-capacity-linux.log`，原题故障见 `original-before/rv/0034.serial`、`la-original-before/la/0034.serial`。原题退出前尚未取得有效 VMA，证据指向两层容量限制。

- C 的 RAM 单文件上限为 4 MiB，全池为 8 MiB。该原题需要 128 MiB 的可写文件和足量驻留页。扩大后备容量须继续让 read/write、共享映射及截断使用同一页身份，并保留最后一个 pin 释放前的隔离。
- B 的通用 mmap 窗口在 RV 为 64 MiB、LA 为 48 MiB。匿名探针独立确认同样上限。B 提供能容纳 128 MiB 单个 VMA 的接口后，C 可用同一探针核对文件后备容量。普通静态内存布局和物理内存边界由 A 配合核对。
- LA 原 ELF 另记录 103 号 ENOSYS。B #33 的 `0af8ddc` 已分发相关定时器接口和双架构 133 号 `rt_sigsuspend`。候选 C 分支的故障、计时和信号结果分别保留，未把 B 的接口代码并入 #35。

## 文件类剩余项及性能专项

| 分类 | 原盘证据与负责人 |
| --- | --- |
| 原盘账户准备 | 两张原盘均无 `/etc/passwd`。`truncate03`、`mlock02`、`fchmod04`、`fchown03` 和 `fcntl18` 的后续块需要 `getpwnam("nobody")`。B 与测试准备方核对真实身份及凭据接口。 |
| 原盘测试配置 | `ftruncate04` 和 `fcntl39` 找不到 `KCONFIG_PATH` 指定的配置、`/proc/config.gz` 或与 `uname` 版本匹配的模块目录或 boot 配置。 [LTP 配置查找](https://github.com/oscomp/testsuits-for-oskernel/blob/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/ltp-full-20240524/lib/tst_kconfig.c) |
| 原盘设备准备 | `fallocate04/05/06` 既有日志和本次 `chmod06`、`linkat02`、`sync01`、`utime01/05` 都止于设备准备。辅助盘已移出本轮。 |
| 文件和平台接口 | `fcntl07`、`linkat01`、`fsync03` 需要命名 FIFO，`statx01` 先要求 `mknod`。这些是仍缺的文件接口。`fsync02` 先读取 `/proc/cpuinfo`，由 A 提供平台数据，VFS 再暴露真实视图。文件租约 `F_SETLEASE` 与 OFD 锁有各自 ABI，单独保留为后续扩题。 |
| libc 行为 | RV 的固定 musl `readlinkat` 将用户传入的零长度改成 1 字节探测，随后把正返回值改成 0。原题的零长度断言因此失败。共享 VFS 的直接零长度请求走 EINVAL；原题其余五条断言在 RV、LA 都通过。 |
| 已通过的文件接口回归 | 本次两架构原盘的 `chown01`、`fdatasync01/02`、`renameat202`、`unlinkat01` 退出 0。上轮已通过的默认和 KEEP_SIZE 预分配、向量 I/O、截断及映射回归见前文。 |

BusyBox 原盘 musl 脚本两架构均退出 0，固定判分器各为 54/55。余项为 `kill 10`，本次路径、目录、重定向及管道的已执行评分项均通过。旧 RV 日志中停在文件命令中途的现象，在本次给原脚本留足来宾期限后未复现。

既有 RV iozone 原脚本记录 20/20。LA musl 原脚本在 105 秒宿主单题限时内跑到 stride-read。将专项宿主单题限时设为 235 秒后，原脚本完整退出 0，QEMU 退出 0，固定判分器给 20/20，启动至关机墙钟 167.622 秒。两次保持原脚本及 ELF 参数，归为时限问题。日志在 `busybox/`、`iozone-la/` 和 `iozone-la-extended/`。本轮没有继续调整 I/O 性能。
