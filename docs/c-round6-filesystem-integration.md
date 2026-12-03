# C 文件系统与联调复验

## 基线和提交关系

GitHub `main` 为 `aad700c12a40c7972b1b5fa131e91e179e7caeef`。平台公布的基线为 1159 分。本地固定历史盘复跑有独立判分记录。

| PR | 已核对的头 | 状态和依赖 |
| --- | --- | --- |
| #33 | `886e340` | 开放草稿，已含 #34 |
| #34 | `d91d096` | 开放，已由 #33 带入 |
| #35 | `e9afa03` | 开放，C 本轮起点 |
| #36 | `a19b797` | 开放，独立于 #33 和 #39 |
| #37 | `844892b` | 开放，已由 #39 带入 |
| #38 | `b01c85f` | 开放，基于 #37，已由 #39 带入 |
| #39 | `4fcab0a` | 开放，基于 #38 |

独立工作树从 #33 开始，依次合入 #36、#39 和 #35，再应用本轮 C 的三笔实现。LA 进程模块的合并保留 B 的 `SignalInfo` 和 A 的常驻私有映像。资源限制探针合成 256 项 NOFILE 和 B 的分架构栈上限。实现候选 `9a06530` 的提交历史只存在于本地联调工作树。 [B #33](https://github.com/Xujunteng/OSKernel2026nailong/pull/33) · [C #35](https://github.com/Xujunteng/OSKernel2026nailong/pull/35) · [A #36](https://github.com/Xujunteng/OSKernel2026nailong/pull/36) · [A #39](https://github.com/Xujunteng/OSKernel2026nailong/pull/39)

## 文件 LTP

RV musl 八个原盘 ELF 用已校验的 LP64D 解释器运行。六个样本完整通过，共 17 条 TPASS。新增 `open01` 的 sticky 位断言，目录类型断言继续通过。RAM VFS 创建普通文件时保留 `S_ISUID`、`S_ISGID`、`S_ISVTX` 和低九位权限，文件类型由创建路径指定。当前套件以 UID/GID 0 运行。双架构探针也覆盖了 `O_CREAT` 打开已有文件时保持原 mode。

| 原盘样本 | 结果 |
| --- | --- |
| `ftruncate01` | 2/2 |
| `open01` | 2/2 |
| `preadv01` | 3/3 |
| `pwritev01` | 3/3 |
| `read01` | 1/1 |
| `renameat201` | 6/6 |
| `fsync01`、`utimensat01` | 创建 `test_dev.img` 返回 `EFBIG`，设备准备阶段 TBROK |

RAM 文件后端每文件最多 4 MiB，物理页池共 8 MiB。LTP 默认实际写入 300 MiB 来预分配回环 backing。增大文件逻辑长度无法提供这些可写页，也不会补齐 loop 设备和 ioctl。当前 `/dev/vdaN` 是 VFAT 挂载实现识别的来源名，用户态尚不能把它作为块设备打开并执行 `BLKGETSIZE64`。历史盘只读，EXT4 仅提供读取。已有写入、flush 和持久化能力位于 VFAT 回归使用的独立可写测试分区中。 [LTP 设备准备](https://github.com/oscomp/testsuits-for-oskernel/blob/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/ltp-full-20240524/lib/tst_device.c#L272) · [VFS 挂载](../os/src/disk/vfs/mount.rs)

设备题下一次复验需要 A 提供与历史盘隔离的至少 300 MiB 可写块设备，C 接通真实块节点、容量 ioctl、格式化和相应的可写文件系统路径，B 核对原盘 `mkfs.*` 和运行环境中 `LTP_DEV` 的传递。两题会实际格式化和挂载文件系统。 `utimensat01` 还检查 append-only、immutable 和时间戳更新，目前 VFAT 路径不具备这组语义。 [fsync01](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/fsync/fsync01.c) · [utimensat01](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/utimensat/utimensat01.c)

## 映射与 IPC

两架构的 `msync` 通过 VM 验证地址对齐、标志、页范围和映射空洞，`PROT_NONE` 的有效预留仍算映射。RAM `MAP_SHARED` 使用同一文件页作 backing，文件读取和各别名随写入直接看到相同字节，映射通过页引用独立于 fd 生命周期。EXT4 文件映射只读，VFAT 尚不支持映射，因此当前范围没有持久化映射脏页需要写回。VFAT `fsync` 继续通过块设备 flush。 [Linux msync](https://github.com/torvalds/linux/blob/v6.12/mm/msync.c) · [共享 VFS](../os/src/disk/vfs.rs)

每进程仍是 256 项 fd。系统独立打开文件描述池增至 512 项，进程文件表增至 64 份。fork 共享已有描述，最后一个引用释放后才回收对应管道或 Unix 端点。管道池使用固定的 1024 个 4 KiB 缓冲区，为所有描述均保留两个通道的情况提供上限。RV 耗尽探针先让两名子进程各持有 200 个独立描述，再由父进程填满剩余空间，实测 `ENFILE`、描述符复制、端点创建失败回滚和子进程退出后的重新分配。

原版 LA Hackbench 的 400 个工作进程仍受任务数、地址空间和每组预留的 4 MiB ELF 物理 backing 限制。按 400 个进程计算，单是 ELF backing 就需要约 1.56 GiB。64 份文件表覆盖本轮 48 地址空间的联调配置。扩大至原版规模时，A/B 需先确定页预算和调度容量，再据峰值进程数扩充 C 的文件表。 [A 常驻映像](https://github.com/Xujunteng/OSKernel2026nailong/pull/39)

## 复现环境

Ubuntu 24.04.4、Rust 与 Cargo 1.99.1、QEMU 9.2.1。RV 显式选择固件，串口开头为 `OpenSBI v1.7`。历史盘使用 `pre-20250615`，两张 4 GiB EXT4 镜像只读。公开判分器固定在 `d1bb3a3c4b27274e196a2648518525c1a304e339`。运行判分器时使用 `python3 -B`，保留其 Git 中跟踪的 bytecode 文件原样。 [固定公开判分器](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339)

| 镜像 | SHA-256 |
| --- | --- |
| RV | `95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8` |
| LA | `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50` |

将 Ubuntu GNU/Linux 交叉 GCC 13.3.0 加入 PATH。已用 `-dumpmachine` 确认 `riscv64-linux-gnu`、`loongarch64-linux-gnu`。RV 可用 `RV_GLIBC_CC` 显式选择带目标 glibc sysroot 的 GCC，LA 用 `LA_JITTER_CC` 选择同时构建 jitterentropy 和 glibc unwind 库的交叉编译器。 [B 运行库构建](https://github.com/Xujunteng/OSKernel2026nailong/pull/33)

```sh
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
export PYTHONDONTWRITEBYTECODE=1
make -j2 all
make check
make validate
make -j2 all
python3 scripts/test-c-vfs.py --output "$OUT/vfs"
python3 scripts/test-c-process-vfs.py --checkout "$PWD" --expect-execve --output "$OUT/process-vfs"
python3 scripts/test-c-vfat.py --output "$OUT/vfat"
python3 scripts/test-c-nofile.py --arch rv --output "$OUT/nofile-rv"
python3 scripts/test-c-nofile.py --arch la --output "$OUT/nofile-la"
```

文件 LTP 的 `$INVENTORY` 是按上述镜像生成的清单，`$JUDGE` 指向固定公开判分器。 `$RV_MUSL_LIBC` 需要指向 B 文档记录的 LP64D 解释器。 [镜像清单工具](../scripts/test_inventory.py) · [原盘 LTP 与运行库](https://github.com/Xujunteng/OSKernel2026nailong/blob/886e3409962109ce300a18e4db98a6132427e313/docs/b-rv-musl-file-ltp.md)

```sh
python3 scripts/run_disk_suite.py "$INVENTORY" --judge "$JUDGE" \
  --arch rv --libc musl --group ltp --rv-musl-lp64d \
  --case ltp:fsync01 --case ltp:ftruncate01 --case ltp:open01 --case ltp:preadv01 \
  --case ltp:pwritev01 --case ltp:read01 --case ltp:renameat201 --case ltp:utimensat01 \
  --rv-user-timeout-ms 45000 --case-timeout 60 --timeout 540 --output "$OUT/file-ltp"
```

正式入口回放使用同一宿主的独立 CPU 核。来宾均为单核、1 GiB、原盘只读、默认时钟和源码内原组限。每次从同一已记录提交的 `make -j2 all` 产物冷启动，宿主外层等待上限 7800 秒。可用以下命令分别保存串口和退出码。

```sh
timeout 7800 qemu-system-riscv64 -machine virt -smp 1 -m 1G \
  -nographic -monitor none -no-reboot -bios "$SBI" -kernel ./kernel-rv \
  -drive "file=$RV_IMAGE,format=raw,if=none,id=suite,readonly=on" \
  -device virtio-blk-device,drive=suite,bus=virtio-mmio-bus.0 \
  -device virtio-net-device,netdev=net -netdev user,id=net -rtc base=utc \
  > "$OUT/rv-serial.log" 2>&1
printf '%s\n' "$?" > "$OUT/rv.status"

timeout 7800 qemu-system-loongarch64 -machine virt -smp 1 -m 1G \
  -nographic -monitor none -no-reboot -kernel ./kernel-la \
  -drive "file=$LA_IMAGE,format=raw,if=none,id=suite,readonly=on" \
  -device virtio-blk-pci,drive=suite \
  -device virtio-net-pci,netdev=net -netdev user,id=net -rtc base=utc \
  > "$OUT/la-serial.log" 2>&1
printf '%s\n' "$?" > "$OUT/la.status"

PYTHONPATH="$JUDGE/kernel:$JUDGE" python3 -B - "$JUDGE" "$OUT" <<'PY'
import json
from pathlib import Path
import sys
from postwork import postwork
from pygrading.job import Job
from run import parse_serial_out_new

judge, out = map(Path, sys.argv[1:])
config = {"testcase_dir": str(judge.resolve() / "kernel/judge")}
results = {arch: parse_serial_out_new(config, str(out / f"{arch}-serial.log"))
           for arch in ("rv", "la")}
job = Job()
job.set_config(config)
job.set_summary([results])
job.add_log("Historical disk replay", "START TIME")
postwork(job)
report = {"score": job._JobBase__score, "rank": job._JobBase__rank, "results": results}
(out / "score.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
PY
```

lmbench 文件阶段用 RV 历史盘的 BusyBox 建立 `/var/tmp`，按 `/musl/lmbench_testcode.sh` 的原参数依次运行 `lmdd`、`lat_pagefault` 和 `lat_mmap`，同一启动跨三个命令保留 backing。三步实际退出均为 0，`lmdd` 输出 31521 KB/s，`lat_mmap` 输出 `0.524288 4595`。 `lat_pagefault` 越过了 `msync` 的 ENOSYS，未给出正的缺页计时。当前文件映射即时安装页，缺页与回收行为仍待 VM 团队完善。

| LA Hackbench 的来宾参数 | 实际结果 |
| --- | --- |
| 默认容量，`-g 1 -f 1 -l 500` | 原盘 ELF 真正传输，打印 `Time: 0.213`，回收 2/2，来宾与 QEMU 退出 0 |
| 48 地址空间、72 任务槽，`-g 1 -f 20 -l 100` | 打印 `Time: 22.690`，回收 40/40，来宾与 QEMU 退出 0 |
| 同一诊断容量，原参数 `-l 100000000` | 创建到 47 次 fork 后遇到 `EAGAIN`，回收 46 个，45 秒来宾组限结束，QEMU 退出 0 |

48 地址空间的诊断只在 `kernel/src/la_suite_process.rs` 将 `LIMIT` 从 8 调为 48、`TASKS` 从 32 调为 72。使用同一个历史盘 `/musl/hackbench`，ELF SHA-256 `8c64a55634c367834566b297ad374a01aaba83436ac63cbf927a67f07203c4bc`。LA musl 原版 cyclictest 专项的四个计时项均报调度参数错误，脚本内 Hackbench 启动四个子进程后遇到 `EAGAIN`。该定向轮在宿主期限结束前未取得组结束标记。盘内 musl 调度桩仍需 B 核对。 [A 的原盘诊断](https://github.com/Xujunteng/OSKernel2026nailong/pull/38)

## 692 分对照

旧 `e9afa03` 日志用同一判分器重新算得 692 分。固定环境复跑中，`aad700c` 与 `e9afa03` 都获得 1283 分。六次来宾启动的时限参数保留原值。正式平台 1159 分另有平台环境和日志口径。

| 本地旧轮与本轮同宿主控制 | RV 执行 / 超时 | LA 执行 / 超时 | 固定判分器 |
| --- | ---: | ---: | ---: |
| 旧 `e9afa03` | 24 / 12 | 24 / 17 | 692 |
| `aad700c` | 24 / 7 | 24 / 9 | 1283 |
| `e9afa03` | 24 / 7 | 24 / 11 | 1283 |
| A/B/C `9a06530` | 24 / 9 | 24 / 10 | 1494 |

同一 `e9afa03` 回升的主要分项包括 LA 两套 BASIC 共 184 分、RV musl libctest 86 分、LA musl libctest 52 分、RV musl iozone 20 分，以及 BusyBox 的已执行断言。对照中两个版本的 RV musl iozone 均完成 20/20 个正吞吐指标，旧日志的 RV `IllegalInstruction` 未复现。旧日志无异常 PC 或指令字，历史宿主也无同等级的负载记录，因此最低一轮的具体触发条件仍未定位。两组源码在同一宿主对照中得分相同，LA glibc BusyBox 只有一条断言的差异，另有动态性能分差异。

A/B/C 两架构共执行 48 个脚本并退出 QEMU 0，较本地控制增加 211 分。RV 两套 iozone 均有 20/20 个固定判分器识别的正吞吐项目。LA 两套脚本已闭合，判分器均为 0。新增计分还包括 RV glibc LTP 28 分、LA 两套 iperf 各 6 分。glibc libctest 在 RV 从 76 增到 180，LA 从 79 增到 181。

联调仍有组限差异。RV glibc BusyBox 比 main 少 14 条断言，串口停在追加和后续文件命令前，组限结束。双架构 glibc libcbench 也在组限内未跑完。RV musl libctest 的动态 `fscanf` 在整盘内单题超时，定向复跑静态和动态都打印 `Pass!`，其 `runtest.exe -w` 包装进程均退出 1，保留整盘扣分及原始状态。

LA glibc LTP 在 main、`e9afa03` 与集成的 32 KiB 定向组均复现 `ecode=2, pc=0x1201c6f84, badv=0x1ec60`。原盘静态 BusyBox 在该 PC 的指令是 `stptr.d $s2, $a0, 0`，目的地址来自刚向下调整的栈指针。当前 LA 栈为 `[0x20000, 0x28000)`，实际写地址越过了 32 KiB 栈底。

| 控制内核 | RV ELF SHA-256 | LA ELF SHA-256 |
| --- | --- | --- |
| main | `fbb3f8a7c1fd89c9e71c74a5bb970fd1483ea0b3fd1fa419cab5b9b270338603` | `3bd54f1b71d0a3d116405e3f3397de2a7df68be0b3739042231d832e56b868ec` |
| #35 起点 | `398dbee116dad1ee44d93f7b22f37152b4274b847b253b173e65555a036448dc` | `7e7ae0094d12ebaf5429fe339a3b1e5a58aaea1038d4505f9bc8017d9b60b03d` |
| A/B/C `9a06530` | `9629a692c9599b87116738248fda3a583aedb0e022d2efcb9e283142c6032ba1` | `2bffbf12f8ae9cac25131a83bc75cc9dbdbbac65ee93d8e4595024739b189993` |

在同一 A/B/C 候选上仅把 `kernel/src/la_user_elf.rs` 的套件栈容量从 `0x8000` 改成 `0x10000`，保持栈底和运行参数。该轮原脚本越过 BusyBox 栈写故障，发起 18 个 LTP 样本命令，在 120 秒组限结束。多题随后因 LA `setpgid` 的 ENOSYS 或设备准备而失败。可据此由 A/B 复核 LA 栈布局、`RLIMIT_STACK` 与真正的进程组语义。64 KiB 实验仅保留于诊断工作树。

本机原证据位于 `build/c-round6/`。整盘包含 `main/`、`c35/`、`integration/` 的逐架构 `*.source`、启动命令、内核 SHA-256、串口、QEMU 退出码和固定判分器 JSON。专项包含 `file-ltp-final/`、`lmbench-file-rv/`、`ltp-la-stack32-retry/`、`ltp-la-stack64-retry/`、`hackbench-la-small/`、`hackbench-la-capacity/`、`cyclic-la-original/` 及两架构的 VFS、VFAT、NOFILE 和 Unix IPC 结果。

C `c3e98b4` 的双架构正式构建通过，Cargo 使用 `--locked --offline`。标准 `make check` 与 `make validate` 复跑通过。后者内含 `make check` 的 103 项 Python 测试及 Rust 宿主测试，14 个启动、故障注入和恢复场景均通过。更早的两核并发复验中，两个测试自己启动的全新构建超过 120 秒。通过轮保留原时限，使用独立检出和四个宿主 CPU，`make validate` 的初始构建和检查共 355.77 秒。

C 的两架构 VFS、共享映射与普通文件大块 I/O、VFAT、Unix IPC 和 NOFILE 专项均通过。联调镜像的 RV 和 LA `libgcc_s.so.1` 均为 LP64D ELF，动态依赖是 `libc.so.6`，各自通过 B 构建脚本的版本导出自检。正式 ELF 入口分别为 `0x80200000` 和 `0x200000`。

A/B/C `9a06530` 的生产源码树是 `be8f0bc9520a9631d215b959e942da115488e25d`。它另外通过两架构 VFS、进程共享映射、VFAT、Unix IPC 与 NOFILE 专项，以及正式特性的 LA Clippy。RV 原盘 Hackbench 的 `-g 1 -f 1 -l 500` 输出 `Time: 0.224`，来宾与 QEMU 退出 0。

#35 起点的 LA musl cyclictest 组从 main 的退出 0 变为来宾超时，两轮该组都得 0 分。#35 的 socketpair 使 Hackbench 实际进入 fork 和清理，随后触及现有任务数及收尾路径。新版 A/B/C 仍须处理原盘 musl 的调度桩、进程容量和带载退出。
