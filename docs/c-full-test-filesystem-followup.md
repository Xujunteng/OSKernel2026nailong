# C 文件系统与历史盘回归续作

2026-11-28 复核 GitHub。最新 `origin/main` 为 `405db35`。C 草稿 #17 的远端头为 `d4463dc`，B 草稿 #19 基于该提交，B 的头为 `b5eb5f8`。A #18 的头为 `cd5a56b`。本轮 C 在原个人分支提交。B+C 使用分离检出联调，A #18 的调度、计时和网络接口按其代码和文档核对，待共同集成树复跑。 [C #17](https://github.com/Xujunteng/OSKernel2026nailong/pull/17) · [A #18](https://github.com/Xujunteng/OSKernel2026nailong/pull/18) · [B #19](https://github.com/Xujunteng/OSKernel2026nailong/pull/19)

本轮源码和环境均在共享开发虚拟机复验。两张盘为 `pre-20250615` 历史 EXT4 输入。公开判分脚本固定 `d1bb3a3c4b27274e196a2648518525c1a304e339`。本机 Rust/Cargo 1.99.1、两架构 QEMU 8.2.2、debugfs/e2fsprogs 1.47.0。RV 串口报告 QEMU 默认 OpenSBI 1.3，LA 使用 QEMU 直接引导。原盘与联调用只读副本的整盘 SHA-256 均与重新生成的清单一致。本届区域赛项目绑定的实际镜像、判分器和成绩待平台验收。 [历史镜像](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615) · [公开评测器](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339)

## 本轮提交

| 提交 | 修改和验证 |
| --- | --- |
| `0499fa7`、`a4fa711` | `run_disk_suite.py` 和双架构 suite 区分用户期限、宿主单例与整次启动期限。只记录本地完整帧的公开判分，保存每次启动和选题范围。可选同组 RAM 工作区。fd、cwd 和管道按题重新建立。重启后失去工作区的依赖项标为 blocked。 |
| `646ff98` | `vfs/rename.rs`、`vfs/ram.rs` 支持 RAM 文件及目录 `renameat/renameat2`（含 `RENAME_NOREPLACE`）。保持被替换打开文件和被移动 cwd 的生命周期，拒绝目录循环和历史盘改写。 |
| `52ec976` | `vfs.rs` 的 `preadv/pwritev` 支持位置读写且保留共享 fd 偏移。`fsync/fdatasync` 对同步提交到 RAM 的文件与只读 EXT4 文件返回已完成，工作区的数据寿命仍以题或组选项为限。 |
| `d0c2a80`、`ce18336` | RV/LA 共用 16 个只读扇区缓存。EXT4 的 CRC32C 使用同一多项式的表驱动实现，保留原盘校验语义。 |
| `67ab1e5` | `vfs/dir_index.rs` 在单题内缓存一个已完整校验的大目录，按真实名称匹配。最多 4096 条、128 KiB 名称数据。超限回退到原检查路径。宿主测试覆盖后续块损坏时整目录查找失败。 |
| `fc96b03`、`0b871de` | 捕获 LA PCI 首个请求失败的扇区、队列进度和完成字段，按 A 的常量时钟限制块请求为 5 秒。PCI 请求异常后隔离 DMA 队列。宿主将首个块设备错误与后续 EXT4 包装错误区分。 |
| `5c3b596` | `suite.rs`、两架构 syscall 适配和结果 JSON 保留最多 16 个按出现顺序去重的 ENOSYS、ELF 身份校验状态及原始报错。 |
| `2ae40c0`、`9ff5f33` | `vfs/times.rs` 支持查找与校验 `utimensat` 的路径、fd、用户缓冲和 `UTIME_NOW/OMIT`。已用宿主注入实时时间核对 stat 可见的三种时间。来宾实际更新时间需 A 提供 `User::realtime()`。 |
| `fa99e44`、`a573350` | 新增双架构合成 QEMU 文件探针。真实 BusyBox 独立重放支持显式选择原命令清单的字面 echo 重定向，以及按运行修改 RV 来宾期限。 |

评测器的公开驱动支持缺少组尾时按 EOF 收集。续作的宿主报告只将已闭合帧送给原判分脚本，部分选题落在 `judge_attempts`，多次启动的结果保留各自原始边界。 [公开组解析代码](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/run.py#L222-L273)

## 实跑增量

C 单独运行 `disk-suite/la-suite` 时，四组 BASIC 均实际尝试 32 项、各 15 项满分。并入 B #19 接口的分离候选中，RV 两组各 25 项、LA 两组各 26 项满分。与 C 单独候选相比，四组都增加 `clone`、`fork`、`getppid`、`uname`、`wait`、`waitpid`、`yield`、`brk`、`mmap`、`munmap`，LA 另增加 `pipe`。这些增量包含 B 的进程与内存实现。分离候选 `e105f58` 上，RV 与 LA 分别在单次启动尝试并核对 165 个 ELF 入口，QEMU 均正常关机。出错用例继续保留各自状态。

RV musl 独立探测确认真实 BusyBox 的 `grep hello busybox_cmd.txt` 读取并打印了原盘两行，`mkdir test_dir → mv test_dir test → rmdir test` 和 `cp busybox_cmd.txt busybox_cmd.bak → rm busybox_cmd.bak` 各条退出 0。后续 `touch test.txt` 通过不存在文件的创建路径，真实 BusyBox sh 的 echo 内建重定向写入了 `hello world`，盘内 BusyBox `cat` 读回该行，追加后 `wc` 输出 2 行、3 词、20 字节，`rm test.txt` 退出 0。探测使用原盘命令及真实应用，选中的重定向由 BusyBox 内建 echo 执行。原始完整脚本仍在第 3 行调用 `./busybox` 时遇 ENOSYS 221，退出 126，未形成完整组输出。对已经存在的 RAM 文件，真实时间更新仍需要实时时钟。原参数的 `find -name "busybox_cmd.txt"` 在块缓存与 CRC 加速的候选上触及 45 秒来宾期限。启用完整校验的目录索引后，隔离复验读到 `./busybox_cmd.txt`，31.75 秒退出 0。两者均搜索完整的盘内工作目录。最终批次的 RV musl 15 条独立 BusyBox 命令均验证 ELF 并退出 0，其中 `find` 用时 35.05 秒。

合成探针分别在 RV、LA 校验实际 ELF 身份，验证跨 4 KiB 边界写入并读回 `abcdefg`，VFS 同步后重命名并删除路径，持有的 fd 继续读取同样字节，原文件偏移保持 27。双架构探针及 QEMU 均正常退出。这一回归使用自建只读 EXT4 输入和 RAM 数据。早期 LA 长批次在扇区 8139113 的固定迭代轮询超时。切换到 A 单调计数后的两次长批次均完成 165 个入口，glibc Lua、libcbench、iozone、LTP 已取得实际 ELF 检查结果。

## 42 个适用组合

本轮重新从实物提取 42 个组合、12,342 条调用，其中 8,804 条指向 ELF。下表为 B+C 历史盘联调的已选用例结果，RV musl BusyBox 另有同组工作区复验。尝试包括内核校验后拒绝装载的项。两套 glibc libctest 依交付口径不适用。

| 测试组 | RV musl | RV glibc | LA musl | LA glibc |
| --- | --- | --- | --- | --- |
| basic | 32 项，25 满分 | 32 项，25 满分 | 32 项，26 满分 | 32 项，26 满分 |
| busybox | 15/55 项独立命令退出 0。原脚本缺 `execve` | 15/55 项及原脚本，ELF TLS | 15/55 项及原脚本，LA 静态多段 ELF | 15/55 项及原脚本，ELF TLS |
| lua | 9/9 个原 Lua 文件直接执行并退出 0。公开脚本需要包装脚本输出，直接运行得 0 | 9/9 装载遇 TLS | 9/9 需 LA 静态多段 ELF | 9/9 装载遇 TLS |
| libctest | 1/217，runtest 实际报 getrlimit、exec 和信号调用失败 | 不适用 | 1/217，需 LA 静态多段 ELF | 不适用 |
| libcbench | 1/1，访问异常 15 | 1/1，TLS | 1/1，需 LA 静态多段 ELF | 1/1，TLS |
| cyclictest | blocked，5 调用 | blocked，5 调用 | blocked，5 调用 | blocked，5 调用 |
| iozone | 8/8，带解释器的 ET_EXEC | 8/8，PIE 动态链接 | 8/8，带解释器的 ET_EXEC | 8/8，PIE 动态链接 |
| lmbench | blocked，24 调用 | blocked，24 调用 | blocked，24 调用 | blocked，24 调用 |
| iperf | blocked，7 调用 | blocked，7 调用 | blocked，7 调用 | blocked，7 调用 |
| netperf | blocked，6 调用 | blocked，6 调用 | blocked，6 调用 | blocked，6 调用 |
| ltp | 16/2820，PIE 解释器标记 | 16/2840，PIE 动态链接 | 16/2820，带解释器的 ET_EXEC | 16/2840，PIE 动态链接 |

16 个组合尝试了清单内全部条目，10 个部分尝试，16 个因运行前提阻塞。另选的文件 LTP 样本包括 `fsync01`、`ftruncate01`、`preadv01`、`pwritev01`、`rename01`、`renameat01`、`renameat201` 和 `utimensat01`。所选用户程序各次退出、已观察耗时、超时、校验及原始串口索引留在 `result.json`。每架构分别有自己的 QEMU 命令与启动记录。`failures.csv` 汇总本轮 220 条运行失败、未获满分或阻塞记录，包含 16 个未启动的组。区域赛正式评测仍待平台复测。

## 首错与待接接口

- BASIC 四组的 `execve` 首错为 221，`gettimeofday` 和 `sleep` 为 169，`times` 为 153，`mount` 与 `umount` 均先卡在 40。实际挂载目标是 `/dev/vda2` 到 `./mnt`，现有输入为裸 EXT4。RV 的 `pipe` 读空管道出现 ENOSYS 63。LA 该题在 B 的候选中已满分。
- RV BusyBox 原脚本和 libctest 需 B 的真实文件 `execve`。libctest 还报告资源限制和信号接口。同组执行实际的写入步骤后，`cat` 读回了脚本所需文件。BusyBox `find` 扫描包含 LTP 的目录树，已通过目录索引后的独立复验。RV musl libcbench 首错为 `Exception(15)`，出错地址为 `0x1c568`。iozone 和文件 LTP 的装载首错见表，当前没有取得实测性能分数。
- A 提供 RV `WaitQueue::park_if/wake_one`、绝对 tick 睡眠、LA `trap::resume_for` 和 VirtIO/网络协议入口的共同导入版本。C 需要在释放 fd/VFS 借用后可原子注册并睡眠，唤醒后重新检查 pipe 与 poll 就绪。时间戳还需要带真实 Unix epoch 的 (sec, nsec)，单调时间用于计时、期限和网络轮询。 `cyclictest` 依赖定时/线程、调度和信号，`lmbench` 还依赖 shell 管道和文件准备，网络两组要先启动服务器及运行 loopback。
- B 提供六参数 Linux ABI 下的动态 ELF、加载器路径、重定位、TLS、LA 多段静态 ELF、磁盘 `execve`、信号及用户凭据。#19 已验 fd/cwd 的 fork 继承与文件页引用。成功 exec 时需关闭对应进程的 CLOEXEC 槽，保持其他打开描述和 cwd。失败 exec 保留现有表。退出先释放各任务的映射和引用。文件及解释器读取使用 VFS 路径解析和偏移读取，沿用页权限与用户范围检查。
- C 在共同树接入阻塞管道、`ppoll` 和信号，再按 BusyBox 原脚本首错补齐权限、FD 重定向和元数据。动态装载就绪后复跑 iozone 与文件 LTP，按实测 I/O、同步与空间需求验证更大的工作区及持久存储路径。持久写入实验应使用独立副本或独立可写设备。

## 复现与证据

在 C 工作树复现默认构建、隐藏文件过滤后的公开构建入口、双架构启动和原盘对照。干净代码提交 `67ab1e5` 已通过 `make -j2 all`、`make check`（91 项 Python 和 18 项 EXT4/VFS 宿主 Rust）、`make validate`（14 项启动与异常矩阵）、`make smoke-week2`、双架构合成探针及扩展配置 Clippy。用于验收的 `make check` 包括模拟希冀过滤隐藏文件和空 Cargo 缓存后的裸 `make all`，核对根目录两份正确架构 ELF。

```sh
rv=/home/xjt/images/pre-20250615/sdcard-rv.img
la=/home/xjt/images/pre-20250615/sdcard-la.img
judge=/tmp/nailong-c-judge-pin

make -j2 all
make check
make validate
make smoke-week2 SD_IMAGE="$rv" LA_IMAGE="$la" TIMEOUT=30
python3 scripts/test-c-vfs.py --output build/c-suite/c-vfs-probe

python3 scripts/test_inventory.py --rv-image "$rv" --la-image "$la" \
  --judge "$judge" --output build/c-suite/inventory-refresh.json
python3 scripts/run_disk_suite.py build/c-suite/inventory-refresh.json \
  --judge "$judge" --group basic --output build/c-suite/basic-refresh \
  --case-timeout 20 --timeout 150 --resume-timeouts
```

从 B+C 分离候选复现 RV musl 文件写入、追加、目录查找及删除。以下使用已核对的历史盘副本。

```sh
python3 scripts/run_disk_suite.py /path/to/inventory-refresh.json \
  --rv-image /path/to/verified-copy/sdcard-rv.img \
  --judge "$judge" --arch rv --libc musl --group busybox --busybox-script \
  --busybox-builtin-redirections --share-workspace busybox \
  --case 'busybox:touch test.txt' --case 'busybox:echo "hello world" > test.txt' \
  --case 'busybox:cat test.txt' --case 'busybox:echo "ccccccc" >> test.txt' \
  --case 'busybox:wc test.txt' --case 'busybox:rm test.txt' \
  --case 'busybox:mkdir test_dir' --case 'busybox:mv test_dir test' \
  --case 'busybox:rmdir test' --case 'busybox:cp busybox_cmd.txt busybox_cmd.bak' \
  --case 'busybox:rm busybox_cmd.bak' --case 'busybox:find -name "busybox_cmd.txt"' \
  --rv-user-timeout-ms 65000 --timeout 150 --case-timeout 85 \
  --output build/c-suite/busybox-refresh
```

本地证据在 `build/c-suite/continuation/`。其中 `inventory.json` 是重新提取的台账，`delivery-basic/result.json` 是 C 单独 BASIC 复跑，`b19-c-index-release/result.json` 是最终 B+C 长批次，`b19-c-release/result.json` 保留早期 RV 超时与 LA 请求失败，`la-clock-release/result.json` 是 LA 真实期限的独立复验，`find-index-experiment/result.json` 是目录索引的独立复验，`b19-c-busybox-data/result.json` 是真实字节链路。临时联调候选保留在 `/tmp/nailong-c-b19-c`，其源码身份记录在各结果中。`batch-command.sh` 保留完整选题命令，从分离候选目录执行。另以 0.15 秒的宿主单题期限复验 LA 重启监督，两次启动各完成对应 libc 的 `write` 并在 BusyBox 装载时命中超时，证据为 `la-watchdog-restart/result.json`。镜像、内核和原始日志留在本地。

初版与续作统一在 #17 评审，C 的个人分支为 `feat/c-full-test-filesystem`。用 `git log --oneline d4463dc..HEAD` 可核对续作提交，临时联调提交也可在本机检出。#19 从 `d4463dc` 开发，需要同步 #17 更新后的头提交。重叠接口包括两端批次、LA 用户运行、RV VFS 导出和 fd 状态，分离检出已验证对应改法。同步最新 main 后，按 #17、#18、#19 的依赖和评审结果确定共同候选。#18 与 C/B 的 LA trap 调用和 RV 调度/trap 修改需共同复跑。接下来优先接 RV 阻塞 pipe、真实时间和磁盘 execve，复验 BusyBox 脚本后再推进文件 LTP 和 iozone。
