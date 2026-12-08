# C 第四轮文件系统冲刺

从 C #47 的 `9bf973d` 接续。GitHub `main` 为 `4b22978`。核对了 A #48 `deed3bc` 的熵源缺省及负例、A #49 `a3f199c` 的 RV 任务和文件表容量及 FDT 内存上界、B #51 `9cfb45d` 的 RV musl LP64D 装载和 Docker 清理。#49 的文件表容量与 procfs 的 inode 槽位独立，合并预检未见冲突。复跑使用独立的 C 工作树，两架构均为 Rust 1.99.1、QEMU 9.2.1、单核及 pre-20250615 只读原盘。RV 为 128 MiB、串口 OpenSBI v1.7，LA 为 1 GiB。 [C #47](https://github.com/Xujunteng/OSKernel2026nailong/pull/47) · [A #48](https://github.com/Xujunteng/OSKernel2026nailong/pull/48) · [A #49](https://github.com/Xujunteng/OSKernel2026nailong/pull/49) · [B #51](https://github.com/Xujunteng/OSKernel2026nailong/pull/51)

RV LTP 专项复用既有 LP64D 装载特性和校验过的 SDK 解释器。功能提交为 `0ba1820`，LA 读取策略调整为 `cd79889`。

## 账号和权限

B 普查摘要给出的 `nobody` 首错覆盖分别为 RV musl 98、RV glibc 98、LA musl 99、LA glibc 99。当前 C 基线实跑确认 `access01–04`、`faccessat202`、`stat01` 四列都仍因查不到 `nobody` 而退出 2、0 TPASS。`access04` 的失败发生在 tmpfs 准备完成后。两张原盘的根目录及 `/musl`、`/glibc` 下的 `etc/passwd` 和 `etc/group` 均未找到。普通 EXT4 文件按 inode 中的 UID、GID 和 mode 字段读取，抽查两盘的 `/musl/basic/read` 均为 0:0、0755。RAM 文件有独立的所有者和权限位，创建应用每进程 umask。当前路径搜索检查目录类型，VFS 的权限入口仍依赖既有身份模型。

已在 #47 向 B 请求普查报告和确切基线，并对接真实凭据接口与账号文件来源。路径搜索和 `open` 需要 filesystem UID/GID、附加组及 DAC 能力，`access` 用 real UID/GID，`faccessat2(AT_EACCESS)` 用 effective UID/GID。`chmod` 和 `chown` 也需要所有权和能力检查。`/proc/<pid>/status` 的 `Uid` 和 `Gid` 四列待接入同一凭据来源。检查时未见可供联测的身份切换提交或账号文件。真实凭据接入和上述六道原题的权限阶段待联测。 [协作讨论](https://github.com/Xujunteng/OSKernel2026nailong/pull/47#issuecomment-7510847989) · [Linux access](https://man7.org/linux/man-pages/man2/access.2.html)

## procfs 与文件系统修复

- `/proc/self/status` 和 `/proc/<pid>/status` 复用调度快照，输出任务的名称、状态、进程号、父进程号和线程数。LA 每次刷新统计同一线程组的活动任务，覆盖额外的 worker 槽。目录枚举和相对 self 链接复用同一 PID 索引。宿主测试验证 stat 模式及长度、分段读取、EOF 和槽位复用后旧文件返回 `ENOENT`。
- `/proc/cpuinfo` 在 RV 使用启动 hart 和固件设备树中的 ISA、compatible 及 timebase，在 LA 读取 CPUCFG 的 PRID 和常量计时器参数。两架构均对应实际运行的单核。来宾探针核对了架构字段。 [Linux proc_cpuinfo](https://man7.org/linux/man-pages/man5/proc_cpuinfo.5.html)
- `/proc/self/mounts` 和 `/proc/<pid>/mounts` 复用 `/proc/mounts` 的挂载表和偏移逻辑。双架构探针实测新挂 tmpfs、只读重挂载、恢复可写和卸载，以及真实 VFAT 挂载与卸载。新条目的 inode 由 PID 上限确定，没有用文件表容量计算。
- `mknodat` 在 RAM 工作区保存字符和块节点的实际设备号，`stat`、`statx` 以及目录类型反映该元数据。字符节点连接已注册的真实驱动，例如 `null` 和 `zero`。未注册块节点打开返回 `ENXIO`。本地原题只创建和删除设备节点，实际驱动访问另有宿主断言。
- 对 `fcntl34` 的 `F_OFD_SETLKW`（38）返回 `EINVAL`，补齐三种 OFD 锁命令，按打开文件描述持锁，支持冲突查询和阻塞等待。锁在最后一份描述引用关闭时释放，并与 POSIX 记录锁互相排斥。`F_GETLK` 查询 OFD 冲突时返回 `l_pid=-1`。
- `linkat` 解析目标父目录后先比较挂载实例。跨 procfs、tmpfs、VFAT 的硬链接按挂载边界返回 `EXDEV`，随后才检查同一卷的只读状态。

## 原题断言与退出状态

主对照 112 个组合，另选相邻文件系统原题形成 92 个对照组合。两轮的基线和候选均完成双架构调度，QEMU 退出 0。LA 取消直接复制后定向复跑 18 个组合，相关断言和退出状态保持一致。表内数值适用于 RV/LA × musl/glibc 四列，包含原始 LTP 的新旧输出格式。四个退出 0 的新增覆盖合计 56 条 TPASS。

| 原题 | 每列 TPASS | 每列退出码 | 前后首错 |
| --- | ---: | ---: | --- |
| `mknod01` | 2 → 7 | 3 → 0 | 字符设备创建 `EOPNOTSUPP` 消失 |
| `fcntl34` | 0 → 1 | 2 → 0 | `F_OFD_SETLKW` 由 `EINVAL` 进到并发写入的数据核对 |
| `fcntl36` | 0 → 7 | 2 → 0 | OFD 参数、冲突与锁操作原题通过 |
| `linkat01` | 21 → 22 | 1 → 0 | 跨挂载返回原题要求的 `EXDEV` |
| `clock_nanosleep02` | 0 → 1 | 2 → 1 | 由 `cpuinfo ENOENT` 进到实际计时，四列各 6 条 TFAIL |
| `getegid01` | 0 → 0 | 2 → 2 | 由打开 status 失败推进到读取 `Gid` 字段 |
| `access01–04`、`faccessat202`、`stat01` | 0 → 0 | 2 → 2 | 用户数据库查找仍阻塞 |
| `dup05` | 1 → 1 | 0 → 0 | 既有 FIFO 通过 |
| `sendfile03` | 4 → 4 | 0 → 0 | 既有文件传输通过 |

`clock_nanosleep02` 的 4 条部分通过断言单列。两个本地样本的其他对照条目保留原有通过数及退出状态。原题 `fallocate01–03` 分别为每列 4、8、8 条通过，`copy_file_range03` 每列 2 条通过。设备类 `fallocate04–06`、`copy_file_range01/02`、`fsync01/04`、`mount01–03` 和 `umount01` 仍缺真实辅助盘。已向 A 请求可联测的容量、读写接口与写扇区计数。`fsync03` 仍在独立 UNIX 流套接字处返回 `EAFNOSUPPORT`，`sendfile07` 仍在 UNIX 数据报 socketpair 处返回 `ESOCKTNOSUPPORT`。`fcntl35/37` 需要真实管道容量控制及凭据，`fcntl33` 需要文件租约。`fcntl07` 在该逐题环境中因自执行返回 `ENOENT`，待用原脚本的 PATH 复核。

预留页、已实现的文件扩容、tmpfs、只读重挂载、FIFO 和 sendfile 随本轮构建保留。正式判分、逐题限时和组级预算仍使用团队现状。本轮统计为本地专项断言。正式分数基线为 1252.99 分。

## I/O 性能

RV 对未建立文件映射的 RAM 文件按文件页直接向已验证的用户页复制。稀疏区读取零页，每次提交保留用户页边界，错误发生前已传输的字节仍计入返回值。已映射文件保留缓冲路径，以处理源数据与用户缓冲区指向同一物理页的情形。LA 保留原缓冲路径，单程序 `pread` 对照中，向匿名映射用户缓冲区直接复制稳定变慢。

原盘 iozone 3.506 执行原参数 `-t 4 -i 0 -i 1 -r 1k -s 1m`，另外将记录长度切到 64 KiB 作诊断。RV 固定宿主 CPU 4、五对，LA 固定宿主 CPU 5、三对。每对均使用相同的 QEMU 和原盘参数，并交替运行先后次序。64 次程序和 16 次 QEMU 均退出 0。下表为四工作进程合计中位数，单位 kB/s。

| 架构与运行库 | 1 KiB 首写 | 1 KiB 读取 | 64 KiB 首写 | 64 KiB 读取 |
| --- | ---: | ---: | ---: | ---: |
| RV musl | 15077 → 14815 | 15569 → 16819 | 231265 → 257030 | 247466 → 282323 |
| RV glibc | 15190 → 15764 | 13668 → 17567 | 221884 → 246503 | 223818 → 235824 |
| LA musl | 7148 → 7139 | 7518 → 7354 | 178458 → 197517 | 187478 → 204599 |
| LA glibc | 7631 → 7741 | 8464 → 8517 | 212402 → 212368 | 178489 → 176579 |

RV glibc 64 KiB 读取中位数较第三轮交付基线增加约 5%，LA 最终值低约 1%。RV glibc 基线有一轮 1 KiB 读取为 35,482 kB/s，其他轮明显低于该值，短时吞吐受测量波动影响。RAM 文件的单程序 `pread` 对照直接测页面查找和复制，可以排除 iozone 工作进程同步及 VirtIO 冷读。RV 的 1 KiB、4 KiB、64 KiB 对齐和 64 KiB 非对齐读取中位数分别为 54.16 → 49.80、57.31 → 51.08、172.33 → 121.91、194.56 → 155.89 µs。

LA 的直接复制试验一度提高 iozone 64 KiB glibc 读取中位数（182,337 → 205,834 kB/s），同轮 musl 64 KiB 首写下降（188,515 → 173,856 kB/s）。读取 RAM 文件到同一匿名映射缓冲区时，三对中的 64 KiB 对齐和非对齐复制都稳定变慢，试验版对齐读取为 775–3,536 µs/次。恢复原缓冲路径后用同一 ELF 复跑，对齐读取为 181–199 µs/次。由此在 LA 撤下该路径，保留 RV 上可重复的读收益。

EXT4 冷读复用第三轮同一夹具与 ELF，固定宿主 CPU 2。每架构三对，每次冷读 1 MiB，再测同一热页的 200 次读取。VirtIO 跟踪按文件 extent 匹配，确认 256 次 4 KiB 数据请求和另一次热身请求，后续热读命中缓存。无写请求。宿主页缓存保持正常运行状态。每请求摊销包含来宾复制和设备完成，热读差值包括缓存缺失带来的整条路径开销。

| 架构 | 1 MiB 冷读中位数 ms | 4 KiB 热读 µs | 每次冷请求摊销 µs | 冷热差值 µs |
| --- | ---: | ---: | ---: | ---: |
| RV | 60.90 → 57.63 | 70.08 → 68.16 | 237.87 → 225.11 | 167.79 → 156.95 |
| LA | 64.69 → 61.15 | 80.14 → 79.23 | 252.70 → 238.87 | 172.57 → 159.64 |

## 给 B 的整组耗时

复用仓库现有的 `run-test-group.sh`，执行原盘 Basic、iozone 的脚本和程序。历史盘的 `basic/run-all.sh` 是 0644，原有包装器通过 BusyBox sh 读取脚本。每架构使用同一固定宿主 CPU 做前后对照，RV 为 CPU 6，LA 为 CPU 7。下表为来宾组开始至退出的宿主墙钟秒数，保留现有的 Basic 60 秒和 iozone 240 秒来宾预算。

| 架构与运行库 | Basic | iozone |
| --- | ---: | ---: |
| RV musl | 2.607 → 2.434 | 104.169 → 104.192 |
| RV glibc | 2.481 → 2.447 | 112.109 → 112.427 |
| LA musl | 2.403 → 2.415 | 118.502 → 121.070 |
| LA glibc | 2.533 → 2.481 | 124.365 → 123.995 |

前后四列的组脚本和 QEMU 均退出 0。每个 Basic 脚本进入 32 个原子项，`mount`、`umount` 仍受历史盘 `/dev/vda2` 缺失影响，串口保留 `ENODEV`。每个 iozone 脚本均有 8 条原子命令完成标记。耗时供 B 做预算估算，正式运行器的配置和评分由团队另行确认。

## 验证和本地证据

- 两架构正式配置 locked/offline 构建、Clippy，及宿主 EXT4/VFS 58 项。
- 普通 VFS、RV 管道、Unix 流式 socketpair、映射探针和进程文件表／记录锁探针通过。可丢弃的 VFAT 夹具完成双架构真实写入、冷启动回读和 `fsck.fat -n`。
- 原盘运行证据在本地 `build/c-2700-round4/` 的 `control/`、`candidate/`、`neighbors-control/` 和 `neighbors-after/`。逐题对照 JSON 保存各类原始标记计数、程序退出状态、首错、耗时及串口路径。QEMU 命令、内核和镜像摘要保存在对应 `result.json`。
- 最终 LA 复跑见 `release-la/`，整组耗时见 `group-timing/` 和 `group-timing-final-la/`。配对吞吐、RAM 和冷读夹具的脚本、结果与串口均在同一证据目录。

```sh
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
make fmt
make -j2 lint lint-la FEATURES=official
make -j2 all NAILONG_BUILD_PROFILE=official
rustc --edition=2024 --test tests/ext4_host.rs -o "$OUT/ext4-host"
"$OUT/ext4-host"
python3 scripts/test-c-vfs.py --output "$OUT/vfs"
python3 scripts/test-c-vfat.py --persistent --output "$OUT/vfat"
python3 scripts/test-c-process-vfs.py --checkout . --expect-execve \
  --hard-links --record-locks --output "$OUT/process-vfs"
python3 scripts/run_disk_suite.py "$INVENTORY" --rv-musl-lp64d --group ltp \
  --case mknod01 --case fcntl34 --case fcntl36 --case linkat01 \
  --case getegid01 --case clock_nanosleep02 --case access04 \
  --case dup05 --case sendfile03 --rv-user-timeout-ms 16000 \
  --la-user-timeout-ms 16000 --case-timeout 21 --timeout 330 --output "$OUT/ltp"
```
