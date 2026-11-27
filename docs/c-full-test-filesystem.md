# C 扩展验收

11 月 28 日的续作、最新 42 组合状态、首错及复现见[续作验收](c-full-test-filesystem-followup.md)。

2026-11-27 从已同步的 `origin/main@405db35` 建立 `feat/c-full-test-filesystem`。同步时 GitHub 没有开放 PR。验收输入为 RV、LA 的 `pre-20250615` 历史 EXT4 镜像，公开判分源码固定在 `d1bb3a3c4b27274e196a2648518525c1a304e339`。区域赛项目实际镜像、判分器和成绩仍待参赛平台确认。 [历史镜像](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615) · [公开评测源码](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339)

本机 Rust 1.99.1、QEMU 8.2.2、debugfs 1.47.0。RV 本次启动采用 QEMU 自带固件，串口显示 OpenSBI 1.3。LA 使用 QEMU 直接引导。两张输入均挂成只读，扩展验收另用两份 SHA-256 匹配的独立副本。

## 交付模块

| 模块 | 主要文件和能力 |
| --- | --- |
| 测例台账 | `scripts/test_inventory.py` 从两盘脚本及目录提取 42 个适用组合、12,342 条调用记录。8,804 条调用指向 ELF，3,538 条 LTP 条目是脚本或其他普通文件。记录包括盘内路径、脚本来源、调用顺序、参数、相关文件、原始字节长度及 SHA-256。可从固定版判分器提取 21 个脚本的判分项名称。两套 glibc 的 libctest 组合按交付范围排除。 |
| 调度及监督 | `os/src/disk/suite.rs`、`os/src/task/disk_suite.rs`、`kernel/src/la_firstcase.rs`、`kernel/src/la_user_cpu.rs`、`scripts/run_disk_suite.py`。每次读入一份原始 ELF，核对长度和摘要，按清单传入 argv/cwd。RV 在空闲栈回收进程页和内核栈，已处理的用户异常与 3 秒用户期限可结束当前项。LA 逐项重用受限用户映射，用户同步异常可回到运行器。LA 紧循环的期限由宿主负责，支持另起 QEMU 跑剩余项。 |
| EXT4 | `os/src/disk/ext4.rs` 继续供 RV MMIO 和 LA PCI 块设备复用。保留超级块、inode、组描述符、目录块等校验，增加带校验的外部 extent 节点、一层 HTree 目录、稀疏和未写入区段、inode 属性、目录游标、偏移读取以及上下文路径和符号链接解析。现有文件导出与扇区回归继续使用原入口。 |
| fd 和文件系统调用 | `os/src/disk/vfs.rs`、`rv_vfs.rs` 和 LA 同步陷入适配。复用已验证的用户地址检查，通过六参数 Linux 分发进入隔离运行环境。实现 `openat/read/write/close/lseek`、`fstat/fstatat/statx`、`getdents64`、`getcwd/chdir`、`readlinkat`、`dup/dup3`、`readv/writev`、`pread/pwrite` 及常用 `fcntl`。dup 共享打开文件状态和偏移，close-on-exec 标志保存在各 fd 上。 |
| 可写工作区及管道 | `os/src/disk/vfs/ram.rs`、`pipe.rs`。每题独立的 RAM 工作区为新文件和目录提供创建、截断、追加、偏移写入、删除及打开后 unlink 的生命周期。原盘文件保持只读。每题池上限 8 MiB，单文件 4 MiB，32 个节点和 128 个 fd。管道支持缓存读写、非阻塞、引用计数、EOF 和即时 `ppoll`，实际睡眠及信号处理依赖调度接口。 |
| 自动测试 | `tests/ext4_host.rs`、`tests/test_disk_suite.py`、共享 ELF 栈单测。覆盖区段边界、目录游标、链接、fd 共享偏移、用户缓冲区拒绝、临时文件追加和稀疏读写、管道及轮询、选题清单、异常生命周期。 |

默认 `make all` 仍提供 RV ch5 教学和 LA 启动 ELF。隐藏文件过滤的评测副本仍采用既有离线恢复和历史双题配置。扩展实验由宿主生成 Rust 清单并选用 `disk-suite`、`la-suite`，运行命令和镜像身份可在结果中复核。两架构 runner 都只持有一份有界 ELF 缓冲区，当前上限 12 MiB。单进程、整盘只读挂载、每题独立工作区和空 envp 都是扩展实验的运行条件。

`result.json` 记录每个调用的运行状态、退出码、宿主观测耗时、超时、原始串口文件、公开判分、首错和待补接口。独立进程退出 0 与公开脚本满分分别记录。BusyBox 壳探测保留实际盘内脚本及原始输出，只有来宾输出了真实组边界才提交已提取的组输出给公开判分器。未执行的条目保留为空。大批日志、结果、镜像副本和 ELF 位于被 Git 忽略的 `build/c-suite/`。

## 复现

先取得固定版公开评测器的干净检出。确认本机已有两张镜像后执行以下命令。命令中的拷贝是专门用于复验工作区写操作的副本。

```sh
rv="$HOME/images/pre-20250615/sdcard-rv.img"
la="$HOME/images/pre-20250615/sdcard-la.img"
judge=/tmp/nailong-c-judge

make -j2 all
make check
make validate
make smoke-week2 SD_IMAGE="$rv" LA_IMAGE="$la" TIMEOUT=30

mkdir -p build/c-suite/copies
cp --reflink=auto --sparse=always "$rv" build/c-suite/copies/sdcard-rv.img
cp --reflink=auto --sparse=always "$la" build/c-suite/copies/sdcard-la.img
python3 scripts/test_inventory.py --rv-image "$rv" --la-image "$la" \
  --judge "$judge" --output build/c-suite/inventory-judges.json
python3 scripts/run_disk_suite.py build/c-suite/inventory-judges.json \
  --output build/c-suite/replay --judge "$judge" \
  --rv-image build/c-suite/copies/sdcard-rv.img \
  --la-image build/c-suite/copies/sdcard-la.img \
  --group basic --group busybox --group lua --group libctest --group libcbench \
  --group cyclictest --group iozone --group lmbench --group iperf --group netperf --group ltp \
  --case 'busybox:basename /aaa/bbb' --case 'busybox:cat test.txt' --busybox-script \
  --case 'libctest:entry-static.exe argv' --case 'ltp:close01' --case 'ltp:dup01' \
  --case 'ltp:getdents01' --case 'ltp:open01' --case 'ltp:openat01' --case 'ltp:pread01' \
  --case 'ltp:pwrite01' --case 'ltp:read01' --resume-timeouts --timeout 90
```

`--output` 需填写尚不存在的运行目录。LTP 和 BusyBox applet 的独立探测使用 `--case` 指定条目。LTP 原脚本的 glob 顺序以 `LC_ALL=C` 记录，条目包含原脚本实际尝试调用的普通文件。

## 接口依赖

- **A** 提供 LA 用户定时期限和可恢复的异常退出，跨架构确定用户态唤醒、定时睡眠、信号打断、块 I/O 可调度范围，以及 loopback TCP/UDP 所需的平台接口。RV 的试验期限由现有 supervisor timer 执行，LA 的超时重启分属不同次启动。
- **B** 提供 Linux `clone/fork/execve/wait4`、`set_tid_address`、`brk/mmap/munmap`、TLS、动态解释器和重定位。LA 还需受权限和范围验证的多段 ELF 映射。新建任务要复制 cwd 与 fd 槽并共享打开文件描述，exec 据 close-on-exec 关闭相应槽，退出回收资源。磁盘 ELF、解释器和文件 mmap 经 VFS 偏移读取及 A/B 的用户映射接口接入。
- **C** 在取得 B 的进程引用与 A/B 的等待接口后接入阻塞管道、`ppoll` 等待和 SIGPIPE，再按 BusyBox 原脚本的失败顺序补齐 rename、权限、目录和重定向依赖。BASIC 的 mount 样本实际要求 `/dev/vda2`，当前两个历史盘是裸 EXT4，后续用具备真实块设备和挂载语义的测试环境验收。
- **C** 在可正常进入 iozone 和文件 LTP 后按实际 I/O 路径扩展缓冲、同步、空间分配和文件系统元数据。当前数据只在 RAM 中存活到本题结束。持久写入需另行实现并在镜像副本上对写前写后字节及文件系统一致性做验证。

## 42 个组合状态

满分以固定公开判分脚本的该题断言数为准。尝试数包括校验后由装载器拒绝的项。每种架构的 musl 与 glibc BASIC 目录存有 32 对 SHA-256 相同的 ELF，两套目录都实际运行。

| 组 | RV musl | RV glibc | LA musl | LA glibc |
| --- | --- | --- | --- | --- |
| basic | 32 项，15 满分 | 32 项，15 满分 | 32 项，15 满分 | 32 项，15 满分 |
| busybox | 2/55 个 applet 和原脚本探测。basename 退出 0，cat 缺 test.txt，shell 报内存不足 | 2/55 和原脚本探测，TLS 装载拒绝 | 2/55 和原脚本探测，需多段静态 ELF 映射 | 2/55 和原脚本探测，TLS 装载拒绝 |
| lua | 9 项均在创建 Lua 状态时报内存不足 | 9 项均遇 TLS 装载拒绝 | 9 项均需多段静态 ELF 映射 | 9 项均遇 TLS 装载拒绝 |
| libctest | 1/217 个调用，runtest 报 fork 未实现 | 不适用 | 1/217 个调用，需多段静态 ELF 映射 | 不适用 |
| libcbench | 1 项，退出 0，公开脚本零分，串口无测量输出 | 1 项，TLS 装载拒绝 | 1 项，需多段静态 ELF 映射 | 1 项，TLS 装载拒绝 |
| cyclictest | blocked，5 个实际调用 | blocked，5 个实际调用 | blocked，5 个实际调用 | blocked，5 个实际调用 |
| iozone | 8 项，带解释器的 ET_EXEC 被拒 | 8 项，PIE 需要动态链接 | 8 项，带解释器的 ET_EXEC 被拒 | 8 项，PIE 需要动态链接 |
| lmbench | blocked，24 个实际调用 | blocked，24 个实际调用 | blocked，24 个实际调用 | blocked，24 个实际调用 |
| iperf | blocked，7 个实际调用 | blocked，7 个实际调用 | blocked，7 个实际调用 | blocked，7 个实际调用 |
| netperf | blocked，6 个实际调用 | blocked，6 个实际调用 | blocked，6 个实际调用 | blocked，6 个实际调用 |
| ltp | 8/2,820 项，musl PIE 解释器标记被拒 | 8/2,840 项，PIE 需要动态链接 | 8/2,820 项，带解释器的 ET_EXEC 被拒 | 8/2,840 项，PIE 需要动态链接 |

`cyclictest` 组需要计时、线程及 hackbench 进程和信号。lmbench 脚本需要设置测试目录和文件，再执行进程、管道、页故障和 mmap 子项。iperf、netperf 脚本各自先启动服务器，再跑 loopback TCP/UDP。以上组合未启动，条件列在结果的 `required_interface`。

iozone 的历史 musl ELF 请求 RV 的 `/lib/ld-musl-riscv64-sf.so.1` 或 LA 的 `/lib64/ld-musl-loongarch-lp64d.so.1`。RV musl LTP 的 `open01` 请求 `/lib/ld-musl-riscv64.so.1`。两张盘的 musl 目录提供各自的 `/musl/lib/libc.so`，实际解释器路径映射及 ABI 核对交给 B。glibc 的加载器实物分别位于 `/glibc/lib/ld-linux-riscv64-lp64d.so.1` 和 `/glibc/lib/ld-linux-loongarch-lp64d.so.1`，LA ELF 的 PT_INTERP 则使用 `/lib64`。这些路径通过 `readelf -Whl` 和 `debugfs` 对照得到。

LTP 这次从原盘选取 `close01`、`dup01`、`getdents01`、`open01`、`openat01`、`pread01`、`pwrite01`、`read01`。访达并核对了索引目录中的原始 ELF。判分器未取得这些程序的文件 I/O 输出。

## BASIC 增量与首错

四个组合各自新增满分的真测例为 `chdir`、`close`、`dup2`、`dup`、`exit`、`fstat`、`getcwd`、`getdents`、`mkdir_`、`openat`、`open`、`read`、`unlink`。既有 `getpid`、`write` 均满分。`exit` 的公开断言已满足，日志中的 clone 调用依旧返回 ENOSYS。

| 未获满分项 | 两架构实测首错与对应接口 |
| --- | --- |
| brk | B 的 Linux brk，214 返回 ENOSYS |
| clone | RV 到达 Linux clone，220 返回 ENOSYS。LA 已读取原 ELF，后续在单段映射限制内拒装 |
| fork、pipe、wait、waitpid、yield | B 的 Linux clone，220 返回 ENOSYS。单进程管道可创建，父子调度与等待仍缺 |
| execve | B 的磁盘 execve，221 返回 ENOSYS |
| getppid | B 的 getppid，173 返回 ENOSYS |
| gettimeofday、sleep | A/B 的 Linux 计时 ABI，169 返回 ENOSYS |
| mmap | B 的 mmap，222 返回 ENOSYS，程序访问错误地址后由运行器判为用户异常 |
| munmap | 前置 mmap，222 返回 ENOSYS |
| mount、umount | 前置 mount，40 返回 ENOSYS。输出中的请求为 `/dev/vda2` 到 `./mnt` |
| times | B 的 times，153 返回 ENOSYS |
| uname | B 的 uname，160 返回 ENOSYS |

BusyBox、Lua、libctest 的 RV musl 启动期还观察到 `set_tid_address`（96）未实现。BusyBox applet 缺文件、shell 内存不足、Lua 创建状态失败、libctest 调用 fork 失败分别用原始串口确认。分组执行和各用例的日志索引以 `build/c-suite/accepted/result.json` 为准。

## PR 准备

分支为 `feat/c-full-test-filesystem`，拟以 GitHub 的 `main` 为目标。阶段提交为 `5568838` 台账、`57edef6` 调度、`d21eb27` EXT4、`087ab07` 只读 VFS、`f4aed48` RAM 写入、`d9f2f56` 真实参数与组回归、`22e8027` 管道及轮询、`b0bc0e8` 判分报告修复。最终的本地文档提交提供台账范围、结果和复现步骤。交接内容随草稿 PR 提交，待后续迭代与队友审阅。 [PR #17](https://github.com/Xujunteng/OSKernel2026nailong/pull/17)

下次同步后先接入新的 ELF、clone/exec/wait、用户计时和阻塞唤醒接口。按 RV musl BusyBox 原脚本重跑，用首错补齐文件权限、rename 和有状态的重定向。随后复跑 Lua 文件脚本、iozone 和上述 LTP 样本，依据真实写入量和失败的 syscall 更新可写实现。LA 在多段 ELF 和 TLS 接口接通后复跑同样的组合。

## 交接时的验证记录

扩展运行的代码提交为 `b0bc0e8`。当时工作区还有本文和来源说明的草稿。RV 的 123 个入口在一次 QEMU 启动中尝试完毕。LA 的 123 个入口分两次启动，首次达到整个批次的 90 秒宿主期限时正在处理 glibc LTP 的 `pread01`，二次启动尝试了后续两项。单独复验 `pread01` 时完成原 ELF 校验，首错为 PIE 需要动态链接。扩展结果记录了 16 个已尝试全部列出入口的组合、10 个部分尝试的组合和 16 个有依赖阻塞的组合。

本地证据索引

- `build/c-suite/inventory-judges.json` 保存 42 个组合及其真实文件、参数和判分项。
- `build/c-suite/accepted/result.json` 保存完整批次指标、实际 QEMU 命令、每次启动和原始串口索引。
- `build/c-suite/la-ltp-pread-retry/result.json` 保存单项复验结果。
- `build/c-suite/week2.log` 保存两架构只读盘、原 write/getpid 双题、LA 平台和默认启动回归，均通过。
- 固定 `b0bc0e8` 源码快照上的 `make -j2 all` 、`make check` 与 `make validate` 已通过。`make check` 包含隐藏文件过滤后的离线评测构建和 86 项 Python 测试。两种扩展配置另行通过目标架构的 Clippy 检查。
