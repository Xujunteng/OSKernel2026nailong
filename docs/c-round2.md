# C 第二轮历史盘验收

## 提交与验收基线

独立工作树固定 #17 `e921066`、#18 `cd5a56b`、#19 `93bb904`、#21 `8e4fb9c`、#22 `1037b262`。#22 的两个父提交为 #21 和 #18，#21 的历史包含 #19 和 #17。本轮沿用 #22 的集成树，C 的修改以 #23 和 #24 单独评审。 [管道 #23](https://github.com/Xujunteng/OSKernel2026nailong/pull/23) · [文件系统 #24](https://github.com/Xujunteng/OSKernel2026nailong/pull/24)

| 提交 | 内容 |
| --- | --- |
| `bd0d1e9` | RV 管道阻塞和 `ppoll`，复用共享 VFS 的就绪条件与事件代次 |
| `ac365ed` | 双架构将已有实时时钟接入 `utimensat` |
| `4a9c6df` | 从实际盘内 BusyBox 运行 Lua 原脚本并判分 |
| `d2c478d` | MBR EXT4 根卷和真实只读 VFAT 挂载、路径访问、卸载与空间统计 |
| `bde784a` | 双架构 fd、cwd、共享映射及 execve 独立用户态复审探针 |
| `eaa636b` | 对分区副本中的完整 EXT4 字节再次核对 SHA-256 |
| `a4bf97e`、`9c05160` | 拆分挂载栈帧，给 RV 磁盘套件的嵌套路径保留带保护页的栈 |
| `7a0d2a7` | RV Goldfish RTC 接入共享 `/dev/rtc0`，真实 BusyBox `hwclock` 输出 UTC 并退出 0 |
| `4402b0b` | RV RAM 节点容量与 LA 同为 512，安装实际 applet 后 `which ls` 返回 `/bin/ls` |
| `b0271cb` | 双架构 `/dev/null` 的 EOF、写入丢弃、设备属性与 shell 重定向 |

环境为 Rust 1.99.1、QEMU 8.2.2、RV 串口 OpenSBI 1.7，LA 直接启动。Cargo 构建使用 locked/offline。公开判分器固定 `d1bb3a3c4b27274e196a2648518525c1a304e339`，所有表格均为历史盘本地验收。正式区域赛输入与成绩待平台复验。 [历史盘](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615) · [公开判分器](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339)

第一批工作树位于主仓库下，Cargo 合并了两层 LoongArch 链接配置并重复传入链接脚本。LA ELF 的 RW 段产生错误长度。正式复验迁到 `/tmp` 的外层独立工作树，两架构的套件均正常执行。跟踪文件保持固定提交，诊断尝试和日志保留在本地。

## 管道交接

干净 #22 的 RV musl BASIC `pipe` 实际执行，评分为 0/4，空读返回 ENOSYS 63。原 BusyBox 在空管道 `ppoll` 收到 ENOSYS 73，`cat` 随后报 Broken pipe，正式命令未执行，评分为 0/53。证据在 `pr22-clean-priorities/result.json` 和该目录的 `rv/serial.log`。C 修复后，RV 两组 BASIC `pipe` 各 4/4。实时等待探针核对了 EAGAIN、零与有限超时、数据就绪提前唤醒、POLLIN、缓冲有数据时同时报告 HUP、退出关闭最后写端后的 HUP/EOF、关闭接收端后的 EPIPE 以及队列重复分配。

> B，请在 #22 之后接入 C 的 `bd0d1e9`。RV 适配已包含。本次共用 `FileState::syscall_may_block` 的 `None`、`pipe_generation`、`poll_timeout` 和 `poll_ready`。VFS 写入、读走字节和关闭最后一个端点后推进事件代次。调度端释放 FILES 和 DISK 借用后登记等待，恢复时重新扫描。A 的 WaitQueue 接入绝对 tick 期限，事件和超时择一入就绪队列。退出、CLOEXEC 和批次结束已接资源清理。B 接入信号掩码、EINTR、SIGPIPE 和 Linux 原始 ppoll 的超时写回。证据位于 `ship-vfs/rv-pipe/boot/serial.log`、`final-basic/result.json` 和 `pipe-rv-busybox-long/result.json`。

## BASIC、挂载与真实镜像布局

原 `mount` 和 `umount` ELF 请求 `vfat`、`/dev/vda2`、`./mnt`。原 `run-all.sh` 已进入 `/musl/basic` 或 `/glibc/basic`，四个目录确有 `mnt`。两张原盘均为 4 GiB 裸 EXT4，无 MBR/GPT 和第二分区。最终实现在该输入上按设备查找返回 ENODEV。

复验副本使用第一主分区盛装原有完整 EXT4，第二主分区盛装由 `mkfs.vfat` 建立、`fsck.fat -n` 验证的 FAT32 卷。四组继续执行原 ELF，独立校验每个 ELF 摘要与第一分区的整卷摘要。内核真实解析 BPB、FAT 链和目录项，将挂载点切换为 FAT 根并通过原 VFS 访问。第一版有两条 RV 栈保护页回归，分别出现在普通 `fstatat("/etc/busybox.conf")` 与挂载路径。分别保留在 `rv-trap-trace.log`、`rv-mount-trap.log`。后续将挂载 scratch 与常规分发栈帧分开，RV 磁盘套件栈从 32 KiB 增至 64 KiB，保留栈保护页。合成探针覆盖长文件名、跨簇读取、目录遍历、cwd、statfs、遮蔽前已打开的 fd、忙时 EBUSY 和卸载后恢复。支持一个只读挂载、MBR 主分区和 512 字节扇区 FAT32，挂载内节点编号使用 256 槽。写入、FAT 文件 mmap、延迟卸载、GPT 和通用 mount options 仍待后续交付。

| 组合 | 干净 #22 裸原盘 | C 候选裸原盘 | C 候选 MBR 副本复验 |
| --- | ---: | ---: | ---: |
| RV musl | 29/32 | 30/32 | 32/32 |
| RV glibc | 29/32 | 30/32 | 32/32 |
| LA musl | 30/32 | 30/32 | 32/32 |
| LA glibc | 30/32 | 30/32 | 32/32 |

副本四组的 `mount`、`umount` 各 5/5，实际程序及两台 QEMU 退出 0。证据为 `pr22-basic/result.json`、`pr22-basic-la-clean/result.json`、`ship-basic-bare/result.json`、`ship-basic-vfat/result.json`、`ship-basic-rv-vtime/result.json` 和 `ship-vfat/result.json`。MBR 副本表中 RV 两组使用 QEMU 指令时钟的复验，LA 使用默认时钟。原盘、镜像副本和判分源码均以只读方式用于验收。

## #19 独立复审

固定 `93bb904` 的 EXT4/VFS 宿主测试 21 项通过。双架构 QEMU 的独立用户探针证明 fork 继承后共享普通 fd 偏移、父子 cwd 初始一致且其后独立。两次映射同一 RAM 文件，映射写、普通 fd 读写和另一映射互相可见。部分 munmap 释放中页且相邻两页仍可访问。文件 rename/unlink 后已打开 fd 与映射继续可用。关闭 fd 后映射依旧有效。子进程退出后释放映射引用，父进程撤销自身映射后用同一文件的最后一个打开 fd 截断为零成功。

#19 的 RV 和 LA 原 `execve` 均返回 ENOSYS 221。在已包含 #21 的候选上复跑，失败 exec 保留 cwd 和普通/CLOEXEC fd，成功 exec 保留原 cwd 与普通 fd 且关闭 CLOEXEC。复审定位入口为 `os/src/disk/vfs.rs` 的 `fork_process`、`map_file_page`，`os/src/mm/linux_vm_pages.rs` 与 `kernel/src/la_suite_vm.rs` 的映射、撤销和退出。现有揭示的边界包括文件 MAP_PRIVATE 缺失及截断仍被整页映射的文件返回 EBUSY。复审覆盖项未见回归，各项调用、退出和判分保留在 `pr19-review-clean/`、`pr19-review-fixture/` 和 `pr22-review-fixture/`。复审结论供队友评审。 [B #19](https://github.com/Xujunteng/OSKernel2026nailong/pull/19) · [B #21](https://github.com/Xujunteng/OSKernel2026nailong/pull/21)

## 联调与后续接口

复用 #22 的 A+B+C 历史并实测 `bd0d1e9`。通过双架构默认启动、原盘原 `write/getpid`、EXT4/VFS 用户探针、RV 等待与短睡眠、LA 轮转和计时、RV VirtIO MMIO v1/v2、LA VirtIO PCI 与无设备分支。直连匿名 Unix 数据报套接字的两台 QEMU 完成双向 TCP/UDP。本机常规沙箱的套接字探针先在 SO_TYPE 处失败，已在允许本地 Unix 套接字的环境复验通过。A 的网卡和协议已可验证，套接字 fd 与 poll 仍依赖 B 的 Linux socket ABI 及一致的就绪/唤醒约定。 [A #22](https://github.com/Xujunteng/OSKernel2026nailong/pull/22)

C 的时间戳使用已有 Goldfish/LS7A 实时时钟。两架构合成 QEMU 探针验证显式时间、UTIME_NOW、ctime 以及随后的重命名/删除和原偏移。合成 FAT 核对实际空间统计。文件同步、截断、扩展与位置向量的 RAM 后端继续由宿主和来宾探针验证。持久写入仍缺少可写块设备路径和文件系统写回，测试盘、挂载副本均只读。

Lua 原包装脚本经盘内 BusyBox 执行，RV musl 首个 `./test.sh` 报 not found，LA musl 首个报 Exec format error。原 helper 存在且有 `#!/bin/busybox sh`，B 的磁盘 exec 加载器需接入 shebang 和相应参数。两组 musl 固定判分各 0/9。两组 glibc 在 shell 装载遇 TLS，未取得原组判分。iozone 和所选文件 LTP 的首错目前均在 B 的 ELF 装载，未到达 C 文件 I/O。具体解释器标记及逐项结果见下表和本地证据。

## 42 个适用组合

固定台账重新提取 42 个组合及 12,342 条调用，其中 8,804 条为 ELF。20 个组合完成本轮定义的整组入口尝试，6 个组合为抽样，16 个因运行前提未启动。原脚本遇装载拒绝仍记为一次尝试。台账在 `build/c-round2/inventory.json`。

| 组 | RV musl | RV glibc | LA musl | LA glibc |
| --- | --- | --- | --- | --- |
| BASIC | 裸盘 30/32，MBR 副本 32/32 | 裸盘 30/32，MBR 副本 32/32 | 裸盘 30/32，MBR 副本 32/32 | 裸盘 30/32，MBR 副本 32/32 |
| BusyBox | 原脚本 51/55 | TLS 装载失败 | 原脚本 54/55 | TLS 装载失败 |
| Lua | 原脚本 0/9，helper 执行失败 | shell TLS 装载失败 | 原脚本 0/9，helper 执行格式失败 | shell TLS 装载失败 |
| libctest | 1/217，getrlimit ENOSYS | 不适用 | 1/217，getrlimit ENOSYS | 不适用 |
| libcbench | 1/1，访存异常 15，0/27 有测量 | 1/1，TLS | 1/1，13/27 有测量，判分约 13.45 | 1/1，TLS |
| cyclictest | 5 项待运行 | 5 项待运行 | 5 项待运行 | 5 项待运行 |
| iozone | 8/8，带解释器的 ET_EXEC | 8/8，动态 PIE | 8/8，带解释器的 ET_EXEC | 8/8，动态 PIE |
| lmbench | 24 项待运行 | 24 项待运行 | 24 项待运行 | 24 项待运行 |
| iperf | 7 项待运行 | 7 项待运行 | 7 项待运行 | 7 项待运行 |
| netperf | 6 项待运行 | 6 项待运行 | 6 项待运行 | 6 项待运行 |
| 文件 LTP | 8/2820，PIE 解释器标记 | 8/2840，动态 PIE | 8/2820，带解释器的 ET_EXEC | 8/2840，动态 PIE |

所选 LTP 为 `fsync01`、`ftruncate01`、`open01`、`preadv01`、`pwritev01`、`read01`、`renameat201`、`utimensat01`。`pipe-rv-io-ltp/result.json` 与 `final-la-io-ltp/result.json` 保存了 32 项 iozone 和 32 项 LTP 的逐项 ELF 校验与首错。没有取得 iozone 性能和这些文件 LTP 的通过记录。B 的解释器路径映射、动态依赖、TLS 和线程 ABI 接通后可继续。libcbench 和 libctest 见 `final-libc/result.json`。网络两组需要 B 的 socket ABI 和 C 的 fd/poll，cyclictest 需要 A/B 的线程、策略及计时，lmbench 需要可执行的原 shell 流程及进程/映射依赖。

BusyBox 的固定脚本把本次实际出现的标记与预置条目合并。因此基线 0/53 和执行完整用例后的分母 55 均来自同一脚本。干净 `9c05160` 上，RV musl 为 **51/55**，LA musl 为 **54/55**，两次原脚本均闭合并正常退出。RV 从 #23 的 49/55 新增 `hwclock` 和 `which ls`。后者使用运行器先在 RAM 中由实际 BusyBox 安装 applet 并导出 PATH，盘内原脚本按原字节执行。无 applet 准备的上一个干净候选 `7a0d2a7` 得 50/55。证据为 `ship-rv-busybox/`、`ship-la-busybox/`、`release-rv-busybox/` 和 `rv-which-installed/`。

RV 首条实际失败是 `dmesg` 调用 `klogctl` 返回 ENOSYS 116。背景任务的 `kill` 返回 ENOSYS 129，`free` 遇 RV `sysinfo` 和 `/proc/meminfo` 缺口，新加 `/dev/null` 已解除后台重定向报错。两架构原脚本均未生成判分器预置的 `busybox kill 10` 标记。RV 的信号、时钟及进程统计由 B 核对，A 复核平台日志接口及抢占点。C 负责在 VFS 层提供 `/proc/meminfo` 视图和 socket fd/poll 就绪适配，依赖 A/B 供给真实内存计数和 socket 接口。

并发主机负载下，一次 RV 双 libc 副本复验的 `pipe` 数据和退出均成功，但两个进程的 `cpid:` 在串口按 syscall 边界交错，判分降为 0/4 与 1/4。原始记录为 `fat-final-basic/rv/0022.serial` 和 `0054.serial`。队友可据此核对抢占时机或判分对串口输出顺序的假设。最终干净 `9c05160` 的默认时钟复跑为 RV musl 32/32、RV glibc 31/32、LA 两组各 32/32。RV glibc 仍只丢 `pipe`，原始串口同样出现父子 `cpid:` 交错。按 A 已用于短睡眠探针的方式采用 QEMU 指令时钟，并将 RTC 绑定虚拟时钟后，同一干净 RV 候选两组均为 32/32。保留两个复验结果和全部原始串口。

## 复现

在独立工作树执行以下命令。本机现有判分器在主仓库 `build/c-round2/judge`，路径可以按同一固定提交替换。正式环境使用固定工具链，并根据本届平台输入单独判分。

```sh
rv=/home/xjt/images/pre-20250615/sdcard-rv.img
la=/home/xjt/images/pre-20250615/sdcard-la.img
judge=/home/xjt/OSKernel2026nailong/build/c-round2/judge
out=$(mktemp -d /tmp/nailong-c-evidence-XXXXXX)
export CARGO_NET_OFFLINE=true
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin

make -j2 all
make check
make validate
make smoke-week2 SD_IMAGE="$rv" LA_IMAGE="$la" TIMEOUT=30
rustc --edition=2024 --test tests/ext4_host.rs -o "$out/ext4-host"
"$out/ext4-host"
make smoke-net
make smoke-net-peer

python3 scripts/test-c-vfs.py --output "$out/vfs"
python3 scripts/test-c-vfat.py --output "$out/vfat"
python3 scripts/test_inventory.py --rv-image "$rv" --la-image "$la" \
  --judge "$judge" --output "$out/inventory.json"

python3 scripts/run_disk_suite.py "$out/inventory.json" --judge "$judge" \
  --group basic --rv-user-timeout-ms 10000 --la-user-timeout-ms 10000 \
  --case-timeout 20 --timeout 150 --output "$out/basic-bare"

python3 scripts/test-c-vfat.py --history-inventory "$out/inventory.json" \
  --output "$out/vfat-history"
python3 scripts/run_disk_suite.py "$out/vfat-history/inventory.json" --judge "$judge" \
  --group basic --rv-user-timeout-ms 10000 --la-user-timeout-ms 10000 \
  --case-timeout 20 --timeout 160 --output "$out/basic-partitions"

python3 scripts/run_disk_suite.py "$out/inventory.json" --judge "$judge" \
  --libc musl --group busybox --case busybox_testcode.sh --busybox-script \
  --install-busybox-applets --case-timeout 430 --rv-user-timeout-ms 295000 --la-user-timeout-ms 400000 \
  --timeout 460 --output "$out/busybox"

python3 scripts/run_disk_suite.py "$out/inventory.json" --judge "$judge" \
  --group lua --case lua_testcode.sh --lua-script --case-timeout 45 \
  --rv-user-timeout-ms 35000 --la-user-timeout-ms 35000 --timeout 100 \
  --output "$out/lua"

python3 scripts/run_disk_suite.py "$out/inventory.json" --judge "$judge" \
  --group iozone --group ltp --case ltp:fsync01 --case ltp:ftruncate01 \
  --case ltp:open01 --case ltp:preadv01 --case ltp:pwritev01 --case ltp:read01 \
  --case ltp:renameat201 --case ltp:utimensat01 --case-timeout 20 --timeout 120 \
  --output "$out/file-io"

python3 scripts/test-c-process-vfs.py --checkout /tmp/nailong-c-round2-pr19 \
  --output "$out/review-19"
python3 scripts/test-c-process-vfs.py --checkout "$PWD" --expect-execve \
  --output "$out/review-exec"
```

RV MBR 副本的指令时钟对照使用以下 QEMU 启动包装。默认时钟的结果仍保留在普通 MBR 副本批次。

```sh
cat > "$out/qemu-rv-vtime.sh" <<'SH'
#!/bin/sh
exec qemu-system-riscv64 -icount shift=3,align=off,sleep=off -rtc clock=vm "$@"
SH
chmod +x "$out/qemu-rv-vtime.sh"
QEMU="$out/qemu-rv-vtime.sh" python3 scripts/run_disk_suite.py \
  "$out/vfat-history/inventory.json" --judge "$judge" --arch rv --group basic \
  --case-timeout 32 --rv-user-timeout-ms 15000 --timeout 180 \
  --output "$out/basic-partitions-rv-vtime"
```

需要复现 #22 的基线时，先在 `/tmp` 下独立检出 `1037b2620069ad966e0d342a6dbff1f5c328d8fe`，重用已校验的 `inventory.json`。在该工作树先执行 `--arch rv --libc musl --group basic --case pipe --judge "$judge"`，另执行 `--arch rv --libc musl --group busybox --case busybox_testcode.sh --busybox-script --judge "$judge"`。两次分别指定新的 `--output`。判分 JSON 与原始 serial.log 一同留存。

本机证据根目录为 `/home/xjt/OSKernel2026nailong/build/c-round2`。每组目录内保存带源码身份的 `result.json`、两架构 `serial.log`、单用例串口及生成清单。原盘 SHA-256 与独立 MBR 副本的第一分区 SHA-256 均已逐字节复核。
