# RV 陷入、信号安装及双架构稀疏文件并发回归

#121 从 #116 的 `c6db65f` 起步，随后同步到 `a755082`。下表对照 #121 的 `13550ad` 和同步前的 `e0c6d61`，同步后的复跑结果另见 [PR 记录](https://github.com/Xujunteng/OSKernel2026nailong/pull/121)。使用 nightly-2025-05-20、QEMU 9.2.1、单核 1 GiB、默认时钟，RV 串口确认 OpenSBI v1.7。沿用 #119 的组预算和原 LTP 单项策略。来源见 [THIRD_PARTY.md](../THIRD_PARTY.md)。

## RV ch5 disk-suite 的边界

完整陷入和返回仍各切换一次 satp，执行 sfence.vma，完整返回保留 fence.i。单 hart 仅在调度、信号处理之后准备以下两种互斥的连续调用，每次完整返回先清空上一轮的额度。

- 身份查询只允许重复准备好的 getpid、getppid 或 gettid。答案来自当前任务，存在仅 S 态可访问的陷阱上下文中。汇编只改返回值和返回 PC，不碰浮点寄存器。
- 上次调用为 write、pselect6、newfstatat、fstat、clock_gettime 或 rt_sigaction 时，可以为这些调用准备临时页表。仅当用户 Sv39 根的第 2 项为空、RAM 末端不超过 0xc0000000，才复制根页并借用内核该项的 S 态 RAM 子树。原始两张根表均不改，不引入设备区。使用独立的 S 态栈，保留整数、浮点和 CSR 状态，返回前执行 fence.i。**这会在用户运行期间保留受特权位保护的内核 RAM 映射**，依赖内核子树不授予 U 权限和单 hart 串行复用。若需要严格的内核页表隔离或引入 SMP，应先禁用此路径或重做映射与并发保护。
- Rust 入口仅接受单页常驻缓冲区，按原用户页表检查范围和读写权限。只处理单调时钟系、非 SIGALRM 的信号动作、立即就绪的普通文件单集合查询、RAM 节点的 fd 属性查询和可同步完成的普通 RAM 文件写入。沿用原信号表、文件表和 VFS 写入实现。需要 RTC 采样、写入限额处理、文件监视、映射同步或缺页等时转回完整处理。跨页也回退，不在临时根下处理设备 I/O 或阻塞。
- 身份查询只保存 t0–t2 和 a0–a1，最多连续 64 次。其他内联调用保留 32 次上限。非用户 ecall、已使能的待处理中断、最早墙钟或目标截止时间到达时立即回完整入口。信号交接、排队信号、待恢复掩码、CPU 或 POSIX 定时器阻止启动。单独存在尚未到期的墙钟闹钟不会禁用整批。完整陷入时把真实 rdtime 交给 Rust，先按累计内核区间拆分用户和系统时间，再发布统计和计算睡眠截止时间。内联计时不含最开始保存和最后恢复寄存器的指令。
- RV 常驻 pselect6 仅接受一个立即就绪的普通文件读集合或写集合。不改变信号掩码，要求无超时参数或全零时长，超时缓冲区与结果重叠时回退。两架构共用文件表中的位图，每位只表示对应 fd 已确认是非 O_PATH 的普通文件。关闭、替换和重置清除对应位，复制表从空缓存开始，CLONE_FILES 共享同一份。管道、套接字和混合集合仍走原有事件检查。

## LA 调度及 RAM 写入

普通全局轮转在切换时检查可运行的进程。同一父进程的至少 8 个可运行进程与其他父进程的可运行进程竞争时，按同胞数量缩短每个同胞的时间片，除数上限 16。线程不计入同胞数量，有可运行实时任务或仅有一组可运行进程时保持原时间片。该策略保留轮转顺序，但会改变大规模 fork 时各进程所占的 CPU 份额。短写在缓冲区独立且不超过一页时尝试复用 VFS 的 RAM 写路径。上次调用为 rt_sigaction、当前线程是组长且没有共享 VM 和信号处理表的存活同伴时，可在原地址空间直接调用现有的信号动作实现。只使用单页常驻且权限允许的私有内存，保留先读新动作再写旧动作的顺序。共享处理表、待处理信号、跨页和非常驻缓冲区回完整路径。

## 复跑

交叉编译器、SDK 和固件见[环境说明](environment.md)。准备 mke2fs、debugfs、RV_CC、LA_JITTER_CC 和[两张 pre-20250615 原盘](a-ltp-sched-queries.md)。指定两个镜像路径后执行下列命令。

```sh
make fmt && make lint && make lint-la
make -j2 official-rv official-la
sh scripts/test-a-trap-cost.sh rv la
sh scripts/test-b-cpu-itimer.sh
sh scripts/test-b-vm-reap.sh
sh scripts/test-a-ltp-guards.sh
python3 scripts/test-a-dio-traps.py --rv-image "$RV_IMG" --la-image "$LA_IMG" --output "$(mktemp -d)/raw"
```

合成探针可以用 KERNEL 和 KERNEL_LA 指向对照 ELF。RV 用 rdtime 包围相对睡眠，分别连续查询三种身份 32、33、34、64、65、66 次后直接调用 nanosleep 或 clock_nanosleep，验证 36 个组合。另用 140 次连续 ecall 核对临时寄存器及参数寄存器。同时核对孤儿重挂、非主线程 TID、先读 /proc/self/stat 再读 getrusage 和 times。双架构检查信号动作别名、信号打断、非零写入、坏地址、跨页回退、偏移与读回，以及 100 个描述符的就绪位和关闭后的 EBADF。延迟取每次启动内三次测量的中位数，前期对照再跨三次启动取中位数，本次交替对照使用八次。

原盘命令单独构建诊断内核，校验固定镜像及各 ELF 摘要，以只读方式直接执行盘内程序。每个架构依次跑 musl、glibc 的 dio_sparse（每项 12 秒），然后分别跑原脚本的 lmbench_all lat_sig -P 1 install。检查 16 个不同子进程、零值读取 TPASS、无失败或跳过、有效延迟、退出 0 和整次启动完成。保留各架构的 result.json、串口和内核摘要。此命令没有运行完整 LTP 或 lmbench 组。

## 2026-12-18 同步 #116 前的定向结果

| 架构及 libc | 原盘 dio_sparse 秒 | official 内核定向副本秒 | 原盘信号安装 μs |
| --- | ---: | ---: | ---: |
| RV musl | 8.845 | 8.975 | 9.8074 |
| RV glibc | 8.345 | 8.425 | 9.2498 |
| LA musl | 5.856 | 5.719 | 67.0394 |
| LA glibc | 6.844 | 6.470 | 65.8584 |

旧版同机 RV 原盘两项均触发超时，信号安装为 68.6399 和 64.253 μs。另用只缩小脚本选项范围的只读副本，从 official 内核的原执行入口复验。旧版四项都触发预算并退出 137，新版四项均有 TPASS 且退出 0。表中两类秒数均为宿主观测值。副本另跑每组 20 个关联 LTP 用例，四组共 592 条 TPASS、16 条 TCONF、无 TFAIL 或 TBROK。TCONF 涉及 adjtimex02、clock_nanosleep01 的 libc 分支及 sigpending02 的旧调用。不能将断言条数当作用例数或换算平台得分。

## 2026-12-18 同步 #116 后的原盘整组复跑

基于 `baebf5a`。固定工具链和时钟同上。两张 pre-20250615 镜像分别与仓库的 SHA-256 核对，挂载只读，无辅助盘。每个架构一个 QEMU，两台客机并行，各自按原顺序串行执行 lmbench musl、lmbench glibc、LTP musl、LTP glibc。仅在临时源码副本筛选这两个测试组，不筛选组内用例。原盘脚本、判分方式、12 秒单项策略、900 秒 LTP 组预算和 800 秒 lmbench 组预算保持不变。结果是本机一次观测，不能换算正式成绩。

### 原盘 lmbench

下表的调用延迟单位是 μs。耗时为宿主从脚本启动到退出或命中预算的观测值。

| 组合 | 组耗时（秒） | 结果 | syscall | fstat | select 100 fd | 安装信号处理器 |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| RV musl | 800.086 | 超时 | 2.8202 | 90.1864 | 13.9386 | 10.9575 |
| RV glibc | 800.104 | 超时 | 2.7479 | 97.9165 | 13.5052 | 9.6841 |
| LA musl | 800.092 | 超时 | 2.6445 | 4.7361 | 4.7209 | 4.8151 |
| LA glibc | 730.652 | END，退出 0 | 2.6789 | 4.4174 | 4.9720 | 5.7191 |

四份原盘的 `hello` 都是引用 `/code/lmbench_src/bin/build/lmbench_all` 的脚本。RV 串口出现路径不存在，LA musl 出现 Exec format error。涉及 `/tmp/hello` 的 exec 和 shell 数值不用于比较。RV 的 fstat 等仍需单独分析。组超时不意味着该组前面每项都失败，出现延迟值也不能证明整组完成。

### 原盘 LTP

原脚本统一打印 `FAIL LTP CASE … : 返回值`，按返回值和单项日志核对。下表中的“有返回”按能配对的启动和返回记录计数，“退出 0”仅为进程状态。超时列为脚本中观察到的单项预算到期。四组均触发 900 秒组预算。

| 组合 | 启动 | 有返回 | 退出 0 | 单项超时 | 最后启动 | dio_sparse 秒 |
| --- | ---: | ---: | ---: | ---: | --- | ---: |
| RV musl | 694 | 693 | 437 | 22 | ftest07 | 9.305 |
| RV glibc | 626 | 625 | 368 | 23 | fs_bind_rbind01.sh | 9.642 |
| LA musl | 695 | 694 | 442 | 22 | ftest08 | 6.348 |
| LA glibc | 1003 | 1002 | 556 | 27 | inotify09 | 6.462 |

两个 glibc 组中 `cpuset_memory_pressure` 的用法提示与返回行相连，`ltp_progress.py` 按整行匹配，原始有返回数为 624 和 1001。上表每组各补入一条串口明确显示的退出 1，未增加退出 0 的计数。每组最后一个用例没有返回。两台客机均打印 finished all 4 scripts 并退出 0，RV 3400.821 秒、LA 3332.027 秒。

四组 `dio_sparse` 都有 16 个不同的读进程、零值读取 TPASS 和退出 0，未见跳过或预算到期。四组 `clock_nanosleep02`、`copy_file_range01` 均退出 0。RV glibc 的 `cp_tests.sh` 在准备目录和文件时触发 12 秒上限并退出 137，其余三组退出 0。

为区分本次改动和既有问题，另在只保留 LTP 入口并缩小循环范围的只读副本上，用未筛选的 official 内核按旧、新、新、旧的顺序运行。核对两套 `cp_tests.sh` 与原盘内容相同。RV glibc 在 `baebf5a` 两轮为 12.085 和 12.070 秒，新版为 12.076 和 12.080 秒，四次都在创建测试树时超时退出 137。RV musl 四次均退出 0，各有 10 条通过。此对照证实旧版也会超时。后续修复见文末定向回归。

### 交替对照

用未过滤的 official 内核和本次同一份 `a_trap_cost.c` 比较 `baebf5a` 和新实现。两台长测客机退出后跑八轮，每轮交换新旧启动顺序。每版每架构八次冷启动，每次取三次测量的中位数，再跨启动取中位数。下表为合成探针的纳秒数，“更快”指新值小于旧值的轮数。

| 架构 | 调用 | 旧版 ns | 新版 ns | 延迟变化 | 更快 |
| --- | --- | ---: | ---: | ---: | ---: |
| RV | getpid | 3608 | 2712 | −24.83% | 8/8 |
| RV | getppid | 3639 | 2702 | −25.75% | 8/8 |
| RV | gettid | 3543 | 2556 | −27.86% | 8/8 |
| RV | select | 89243 | 11775 | −86.81% | 8/8 |
| RV | sigaction | 8777 | 8859 | +0.93% | 2/8 |
| LA | getpid | 2274.5 | 2317.5 | +1.89% | 3/8 |
| LA | getppid | 2394.5 | 2423.5 | +1.21% | 5/8 |
| LA | gettid | 2228.5 | 2263 | +1.55% | 3/8 |
| LA | select | 7449.5 | 3857 | −48.22% | 8/8 |
| LA | sigaction | 48485.5 | 3682 | −92.41% | 8/8 |

RV 的信号安装、LA 的三项身份查询中位数略高，未证实有改善。每轮都检查 RV 的 140 次寄存器保留和 36 个睡眠边界组合，以及双架构的高位 fd 被空管道替换、再换回普通文件和坏指针回退。另有宿主测试核对共享文件表和独立副本的缓存失效范围。

### 复现整组

在分支的干净检出中设置并导出环境说明中的 QEMU、QEMU_LA、SBI、RV_IMG、LA_IMG，路径均用绝对路径。先按上文构建未过滤的 official 内核跑探针。再创建独立源码目录，只筛选组名，避免上级 Cargo 配置叠加。初次在另一份工作区下构建 LA 时重复传入链接脚本，QEMU 加载 ELF 失败，该次不计入结果。以下命令可在两个终端分别跑两个启动命令。

```sh
src=$(mktemp -d /tmp/nailong-groups.XXXXXXXX)
git archive HEAD | tar -xf - -C "$src"
cd "$src"
sed -i '/^    scripts.sort_by_key/i\    scripts.retain(|s| matches!(s.group.as_str(), "ltp" | "lmbench"));' os/src/disk/suite/official.rs
make -j2 official-rv official-la
sha256sum kernel-rv kernel-la "$RV_IMG" "$LA_IMG"
KERNEL="$src/kernel-rv" timeout -k 5 7200 sh scripts/qemu.sh -m 1G -nic none \
  -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0 \
  -drive "file=$RV_IMG,format=raw,if=none,id=d0,readonly=on" > rv.log 2>&1
KERNEL_LA="$src/kernel-la" timeout -k 5 7200 sh scripts/qemu-la.sh \
  -device virtio-blk-pci,drive=d0,disable-legacy=on \
  -drive "file=$LA_IMG,format=raw,if=none,id=d0,readonly=on" > la.log 2>&1
python3 scripts/ltp_progress.py rv.log > rv.json
python3 scripts/ltp_progress.py la.log > la.json
```

## 2026-12-18 追加回归，RV glibc 复制脚本和文件属性查询

### 为什么超时

`11fa6d8` 在 RV glibc 上创建目录树时超时，带执行跟踪的复现到第 75 次 `/bin/touch` 就已耗尽预算。测试反复交替执行动态链接的 `tst_rod`、其解释器和 BusyBox。单槽只保留最近一个主程序的代码页。改成两个主程序槽后同一只读副本实测 11.893 秒，仍接近 12 秒上限。

现在按最近使用顺序保留三份只读 EXT4 映像，以 inode 和文件长度区分，主程序和 PT_INTERP 各自解析和验权。解释器读取从空键开始，避免用主程序或上次读取的键跳过加载。每份最多 512 个完整的只读可执行页，合计最多 6 MiB。非对齐页、可写段和 BSS 保持私有。淘汰只释放缓存引用，已有映射继续持有页。无键、组切换、drop_caches 或页帧不足时可以清空缓存。四个等长且内容不同的 ELF 探针覆盖交替执行、淘汰后重载和 fork 后私有写入。

用未筛选的 official 内核在上节同一只读缩减副本上复测，RV musl 6.530 秒，glibc 6.589 秒，各 10 条 TPASS、退出 0。下表另用两张未改写原盘验证。

### RV fstat

对 RAM 节点的 fstat 和空字符串加 AT_EMPTY_PATH 的 newfstatat，复用已有的单页常驻入口。每次重新查询当前文件表和 inode，与完整路径共用 128 字节的编码函数。提交前先检查用户页权限，写回时没有 VFS 借用。其他路径、标志、缺页、跨页输出或无法确认的 fd 回完整路径。探针逐字节比对结果，检查截断后的长度、跨页、错误标志、坏地址和无效 fd。

同一探针每种调用测三批，每批 1000 次，取每次调用耗时的批间中位数。RV fstat 从 `11fa6d8` 的 87.442 μs 降至 11.102 μs，newfstatat 从 93.310 μs 降至 11.768 μs。探针与下表的原盘程序分开计时。

### 两轮原盘定向验证

沿用上节 QEMU 9.2.1、RV OpenSBI v1.7、默认时钟、单核 1 GiB 和全部预算。每轮 RV、LA 并行冷启动，各自串行执行两套 libc 的 lmbench 指令和 LTP 用例。只在临时源码副本限定执行范围，原盘只读，前后 SHA-256 与仓库记录一致。表内两数依次为第一、二轮。秒数为宿主收到开始与返回行之间的时间，微秒数取自 lmbench 的 Simple fstat。

| 组合 | cp_tests.sh 秒 | dio_sparse 秒 | fstat μs |
| --- | ---: | ---: | ---: |
| RV musl | 6.807 / 6.630 | 9.519 / 9.655 | 13.2263 / 12.9138 |
| RV glibc | 6.545 / 6.510 | 8.856 / 9.190 | 13.0040 / 13.0021 |
| LA musl | 10.312 / 10.452 | 6.650 / 6.353 | 4.8887 / 4.3510 |
| LA glibc | 6.023 / 5.830 | 6.663 / 6.562 | 4.8429 / 4.1151 |

八次 cp_tests.sh 各有 10 条 TPASS，failed、broken、skipped 均为 0。八次 dio_sparse 各见 16 个不同读进程和零值读取 TPASS。三项命令全部退出 0，四台客机正常关机。LA musl 的复制测试最接近上限。全组仍以上节旧版本记录为准，本轮只验证这三项。

### #121 合入后的追加核对

前一张表使用 `11fa6d8` 加本次修复，组预算为 LTP 900 秒和 lmbench 800 秒。验证期间 #122 和 #121 先后进入 main。以 `389aa8e` 为基线后，上游唯一的源码差异是 #122 已将组预算分别改为 1200 和 1300 秒。本次补丁不包含预算修改。保留 LTP 单项 12 秒，重新构建并重复相同的两轮原盘验证，复现命令见下节。

| 组合 | cp_tests.sh 秒 | dio_sparse 秒 | fstat μs |
| --- | ---: | ---: | ---: |
| RV musl | 6.957 / 6.712 | 9.711 / 9.604 | 13.1818 / 12.7743 |
| RV glibc | 6.652 / 6.556 | 9.212 / 9.004 | 13.2996 / 12.9252 |
| LA musl | 10.522 / 10.748 | 6.651 / 6.500 | 4.6280 / 4.4995 |
| LA glibc | 5.949 / 5.983 | 6.808 / 6.594 | 4.5248 / 4.4800 |

八次复制测试各通过 10 项。八次稀疏读测试各有 16 个不同读进程和零值读取 TPASS，均退出 0。四台客机正常关机，无单项超时。

### 复现定向执行

先在干净检出中导出上节环境变量，执行以下命令。第一次临时启动器超过 4095 字节，未运行测试。下面的临时副本仅删去脚本注释行以容纳定向指令，保留原参数上限。构建后用上节两条 QEMU 命令，分别保存每轮串口。

```sh
make fmt && make lint && make lint-la && make -j2 official-rv official-la
sh scripts/test-b-exec-pages.sh
sh scripts/test-a-trap-cost.sh rv la
src=$(mktemp -d /tmp/nailong-fstat.XXXXXXXX)
git archive HEAD | tar -xf - -C "$src"
cd "$src"
python3 - <<'PY'
from pathlib import Path
p=Path("os/src/disk/suite/official.rs")
s=p.read_text()
assert s.count('    scripts.sort_by_key')==1
p.write_text(s.replace('    scripts.sort_by_key','    scripts.retain(|s| matches!(s.group.as_str(), "ltp" | "lmbench"));\n    scripts.sort_by_key'))
p=Path("os/src/disk/suite/run-test-group.sh")
s=p.read_text()
assert s.count('exec "$@" "$script"')==1
p.write_text(s.replace('exec "$@" "$script"',"""case "$script" in
    */ltp_testcode.sh)
        exec "$@" -c '
            for file in ltp/testcases/bin/cp_tests.sh ltp/testcases/bin/dio_sparse; do
                echo "START $file"
                "$file"
                rc=$?
                echo "RETURN $file $rc"
                [ "$rc" = 0 ] || exit "$rc"
            done'
        ;;
    */lmbench_testcode.sh)
        exec "$@" -c '
            ./busybox mkdir -p /var/tmp || exit 1
            ./busybox touch /var/tmp/lmbench || exit 1
            ./lmbench_all lat_syscall -P 1 fstat /var/tmp/lmbench
            rc=$?
            echo "RETURN fstat $rc"
            exit "$rc"'
        ;;
esac
exec "$@" "$script"
"""))
p.write_text("".join(line for line in p.read_text().splitlines(keepends=True) if not line.lstrip().startswith("# ") ))
PY
make -j2 official-rv official-la
sha256sum kernel-rv kernel-la "$RV_IMG" "$LA_IMG"
```
