# A · LA 原盘 LTP 与 lmbench 对照

## 机制和边界

- 先校验 ELF、解释器、栈和内存预留，成功后按 PT_LOAD 直接写目标页，清零非文件区。移除 5 MiB 整镜像中转，保留栈暂存。LA suite 主盘缓存由 128 KiB 增至 8 MiB，辅助盘和 RV 保持 128 KiB，缓存标签和失效路径相互独立。回收和唤醒只扫描已使用的进程与线程区间。
- LA 的 171 和 266 号系统调用支持实时时钟查询、权限检查、频率与 tick 修正、微秒模式、单次正负渐调和状态回读。副本通过校验并成功写回用户空间之后才提交。没有 NTP 同步源，返回 TIME_ERROR 和 STA_UNSYNC。未启用 PLL，普通 ADJ_OFFSET 不改动单次渐调。PPS、纳秒模式和不支持的控制位返回错误。实现依据 [Linux timex ABI](https://man7.org/linux/man-pages/man2/adjtimex.2.html) 和 [Linux v6.12 时钟语义](https://github.com/torvalds/linux/blob/v6.12/kernel/time/ntp.c)，代码由本项目实现。
- 原定时器不重新装载，同一调度区间至多直接完成 32 个符合条件的调用。覆盖身份查询和单个驻留私有页上的零设备读、零设备或空设备写。待处理信号、POSIX 计时器、未完成的等待、跨页、虚拟内存缺页、访问方向不符、需通知时回到普通路径。PLV3 的各段时间独立累加。未改测试选择、预算、QEMU、浮点实现或 RV 调度。

## 原盘 LTP 对照

glibc。按名称取最后一次有退出码的记录。同一例的多个 Summary 累加。“干净通过”列只累计退出 0、未触发单任务超时且无 TFAIL、TBROK 的记录中的 passed 子项。

| 轮次 | 有退出码的用例 | 有 passed 子项的用例 | passed 子项 | 干净通过的子项 |
| --- | ---: | ---: | ---: | ---: |
| 基线 | 212 | 62 | 606 | 605 |
| 候选单独运行 | 213 | 67 | 631 | 630 |
| 同一候选并行跑宿主测试 | 180 | 63 | 538 | 537 |

| 用例 | 基线退出码 | 候选退出码（单独 / 并行） | 候选单独运行 passed |
| --- | ---: | ---: | ---: |
| adjtimex01 | 2 | 0 / 0 | 2 |
| adjtimex02 | 6 | 0 / 0 | 7 |
| adjtimex03 | 2 | 0 / 0 | 1 |
| clock_adjtime01 | 32 | 0 / 0 | 9 |
| clock_adjtime02 | 32 | 0 / 0 | 6 |

以上各轮均达到组限时，缺少 END 标记，QEMU 退出 0。并行编译会影响在预算内覆盖的范围。两轮候选均使用同一 LA 内核，建议空闲主机串行复跑。

基线 LA ELF SHA-256 为 `1ce7dca1aa998e5fafd18925d57e62809d2346f8760124c7a973899993032279`，候选为 `fbce754a1a17540b9964920d1bbabe2114ca58e39373a0844fb52e5d16b8425f`。

## 原盘 lmbench 对照

musl 两轮都到达组限时，模拟器退出 0。共同 11 项的历史脚本分值之和为 12.1789 → 13.5930。下表为单轮冷启动测量，单位为微秒，越低越好。宿主使用电池供电，绝对时间和频率有关。优化前后各取一轮，不能推断小幅变化的统计显著性。

| 项目 | 基线 | 候选 |
| --- | ---: | ---: |
| 简单系统调用 | 107.8381 | 5.6555 |
| 读 | 171.5830 | 8.5441 |
| 写 | 150.1955 | 8.4367 |
| stat | 214.2976 | 203.9317 |
| fstat | 161.8420 | 212.8077 |
| open/close | 383.5444 | 384.7859 |
| 100 fd select | 205.0717 | 229.8183 |
| 信号处理器安装 | 371.6739 | 333.5148 |
| 信号处理开销 | 168.4704 | 138.9565 |
| 管道延迟 | 1498.8650 | 1412.1258 |
| fork+exit | 2433.8069 | 2382.8319 |

前一轮候选的 fstat 和 select 也较慢，值得单独复测。这两条调用走普通路径，当前对照不能归因。候选额外打印 fork+execve 和 fork+shell 延迟，直接解析会得到 13 项、合计 16.4482。两条都从有效对照中排除。脚本在第一次 exec 后才复制 hello，原盘 /tmp 下没有该文件。复制源是 51 字节的无 shebang 文本，shell 阶段串口出现 Exec format error。参见 [执行路径复核](a-la-workload-progress.md) 和 [C 的文件检查](c-stage3-development.md)。未修改原程序或将失败的子进程计为成功。

## 复跑与判读

2026-12-16，基线取 GitHub `main` 的 `3eb9a1cc1e015415b243515b5a127a09ef4b76a5`。该版 LA 的 SIGPOLL 构造遗漏计时字段，原样会报 E0063。对照只给该字段补零。候选从同一棵源码树改起，未接入 #98 的浮点分支。部分任务扫描和内存设备处理复用了团队 A 在早期实验分支的实现，按集成版的信号、权限和文件监视逻辑重新接入。

- Rust 1.99.1，`make official-la` 使用 locked/offline。QEMU 9.2.1 的 LA 可执行文件 SHA-256 为 `f3ab4d15c4a6a294d60774e32ccb4d09bd33cf600a190a48217ae06f48dafab8`。沿用仓库 `scripts/qemu-la.sh`，单核、1 GiB、无网卡。
- pre-20250615 原盘 SHA-256 为 `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50`。只在独立副本上移除其他组入口，每组独立冷启动。保留目标脚本、程序、参数和顺序，QEMU 只读挂盘。没有附加辅助盘。
- 内核仍使用 LTP 单任务 12 秒基础预算和既有空闲补偿。整组限时 LTP 430 秒，lmbench 570 秒。下方宿主看门狗只负责回收卡死的模拟器。
- 公开历史判分器取 [oscomp/autotest-for-oskernel 的固定提交](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge)。只比较本机日志，不推断正式平台总分。原脚本无论成败都输出 `FAIL LTP CASE`。核对行尾退出码和 Summary，保留超时、跳过和失败记录。

从仓库根目录运行。先按项目环境说明导出 `LA_JITTER_CC`、`QEMU_LA`、`IMG` 和指向上述公开仓库检出的 `JUDGE`。需 Bash、debugfs 和独立副本的磁盘空间。

```bash
set -euo pipefail
work=$(mktemp -d)
echo "1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50  $IMG" | sha256sum -c -
make official-la
make lint-la FEATURES=official,ltp-job-groups,la-nx-refill
python3 -m unittest tests.test_ltp_progress
rustc --edition=2024 --test kernel/src/la_timex.rs -o "$work/timex"
"$work/timex"
rustc --edition=2024 --test tests/ext4_host.rs -o "$work/disk"
"$work/disk" --test-threads=1
for pair in glibc/ltp musl/lmbench; do
    lib=${pair%/*}
    group=${pair#*/}
    keep="/${pair}_testcode.sh"
    disk="$work/$group.img"
    cp --reflink=auto --sparse=always "$IMG" "$disk"
    for dir in musl glibc; do
        debugfs -R "ls -p /$dir" "$IMG" |
            awk -F/ -v dir="$dir" -v keep="$keep" '
              $6 ~ /_testcode[.]sh$/ {
                path="/" dir "/" $6
                if (path != keep) print "rm " path
              }'
    done | debugfs -w -f - "$disk"
    cmp <(debugfs -R "cat $keep" "$IMG") <(debugfs -R "cat $keep" "$disk")
    limit=490
    if [[ $group == lmbench ]]; then limit=650; fi
    timeout -k 3 "$limit" sh scripts/qemu-la.sh \
        -drive "file=$disk,format=raw,if=none,id=d0,readonly=on" \
        -device virtio-blk-pci,drive=d0,disable-legacy=on >"$work/$group.log" 2>&1
    grep -F "[contest] finished $keep" "$work/$group.log"
    python3 "$JUDGE/kernel/judge/judge_$group-$lib.py" <"$work/$group.log" >"$work/$group.json"
done
python3 scripts/ltp_progress.py "$work/ltp.log" > "$work/progress.json"
echo "$work"
```

## #105 续测 · 时钟与文件查询

2026-12-16。比较对象为本 PR 首轮 `176c2d163c2bea6e27fb1681669536c9495ee6de`。复用上文的原盘、QEMU、分组方法和计时配置。每组冷启动，目标脚本与原盘逐字节比较，原程序、参数、顺序、单任务与组限时保持不变。未调整目标发现、任务预算、调度时钟或判分脚本。最终对照期间未并行编译。LA ELF SHA-256 为 `7e1accc34987d94ada1fb4004541da332fe2e452f8898078500a3d893a934cfb`。

### 实现和回退条件

- `clock_gettime` 的实时时钟和单调时钟复用普通入口的采样和 timespec 编码。`gettimeofday` 在不需要时区时复用现有实现。线程与进程 CPU 时钟仍走完整记账路径。保留原来的定时器和最多 32 次的批处理上限。
- 原盘 musl 的 `fstat` 走 `statx`，同时设置 `AT_EMPTY_PATH | AT_NO_AUTOMOUNT`。只为已打开的 RAM 节点和空路径处理这个查询，逐次读取当前元数据，复用同一个 statx 编码函数。保留挂载 ID、设备号与属性。保留位、其他路径、未知标志和设备访问交还 VFS。
- `pselect6` 仅处理单个读集合或写集合，范围为 1 至 256 个描述符。逐位检查当前文件表，所有关注的描述符都必须是可立即就绪的普通文件。超出 nfds 的位按原路径清零，不影响计数。失败前不改写集合。实际等待、非零超时、信号掩码切换、异常集合、管道、无效描述符和 O_PATH 都交给原实现。
- 所有新增短路径都要求相关内存位于已驻留的单个私有页内，并按读写方向验证权限。跨页、缺页、共享映射和需要写时复制的请求回到常规处理。保留原始信号、计时器和等待状态检查。

### 本地验证

`make all` 两架构 locked/offline 成功，LA 输出与 `make official-la` 逐字节一致。上文的 LA Clippy、LTP 统计测试及 EXT4 宿主测试通过。新增 `resident_statx_and_ready_sets_track_live_file_descriptions` 在变更文件长度后逐字节比较两种标志下的 statx，检查高位清零、无效 fd 不改写、关闭后复用、管道及 O_PATH 回退。宿主用例 179/179。本轮未重跑全量 make test，也未做 RV 原盘性能结论。

### LTP 实测与归因

| LA glibc 原脚本 | 有退出码的不同用例 | 有 passed 的用例 | Summary passed | 仅计退出 0 且无超时、TFAIL、TBROK 的 passed |
| --- | ---: | ---: | ---: | ---: |
| #105 首轮，电池 | 213 | 67 | 631 | 630 |
| 中间版 `3653eb58`，电池 | 212 | 68 | 637 | 636 |
| 最终版，运行中接入电源 | 288 | 77 | 669 | 667 |

三轮都触及原组限时 430 秒。最终版已覆盖的 66 个基线干净用例全部保留。新增 6 个时钟、3 个 cpio 和 28 个 creat 子项。最终版出现 17 条单任务超时，覆盖范围变大后遇到了更多后台辅助程序。不要把 37 个增量全部计为代码收益。首轮和中间版均在约 900 MHz 下运行，`clock_gettime04` 从 12.237 秒退出 137 变为 3.686 秒退出 0。最终版在接电后约 1.8 GHz 下为 1.737 秒，六项 TPASS。计时从 RUN 到记录退出码，包含脚本开销。

`copy_file_range01` 已完成 ext2 准备并进入复制，仍在第一种变体中用完单任务预算。`cp_tests.sh` 在建目录和填充文件期间超时。原盘的六个 cgroup_regression 辅助脚本会循环等待外部 USR1，单独启动没有相应控制进程，仍按原策略回收。未按名称提前退出、模拟通过或缩减限时。

### lmbench 与独立对照

最终版 LA musl 原脚本在接电状态下测得 fstat 6.7210 μs、100 fd select 8.2530 μs。首轮使用电池，不能直接按两轮比值归因。中间版在电池下分别为 181.0847 和 258.7251 μs，未解决回退。查到 libc 的额外标志和集合末尾的高位后，最终版在电池下单独运行原命令为 15.9805 和 19.0047 μs。当时还存在并发模拟器负载，仅作诊断。

接电对照另用诊断副本，仅缩小入口列表，先后换回首轮和最终内核。保留原有组限时及子任务策略，未将缩小范围的结果当作原盘整组成绩。复现时用上文的同一组副本，仅在额外诊断副本中修改入口。musl 保留原脚本创建 /var/tmp 和测试文件的命令、fstat 和 lat_select 两条原命令，glibc 将原循环的输入限定为 clock_gettime04、cpio_tests.sh、cp_tests.sh、copy_file_range01，依次独立启动两组。

| 接电定向复跑 | 首轮 | 最终版 |
| --- | ---: | ---: |
| fstat，μs | 88.4440 | 6.7919 |
| 100 fd select，μs | 120.1424 | 8.3464 |
| clock_gettime04，秒 / 退出码 | 12.116 / 137 | 1.250 / 0 |
| cpio_tests.sh，秒 / 退出码 | 6.608 / 0 | 6.561 / 0 |
| cp_tests.sh，秒 / 退出码 | 12.154 / 137 | 12.150 / 137 |
| copy_file_range01，秒 / 退出码 | 12.131 / 137 | 12.126 / 137 |

同一宿主接电，未锁定 CPU 频率，每个版本各冷启动一轮。旧版接电也能完成 cpio，故不算本轮修复。两项 lmbench 的定向和原脚本结果相符。完整原脚本达到原 570 秒组限时，已到文件系统延迟阶段，QEMU 退出 0。仍排除两项 exec，原脚本共同 11 项历史参考合计 13.5930 → 16.8769，受供电变化影响。两组均缺 END，未在正式平台评测。

## 12 月 16 日第三轮 · LA 的复制用例

对照提交为 `a754aaabf162989b90392162ef4d20d0afda2d98`。复用上文的 glibc LTP 分组流程。pre-20250615 只读副本仅移除非目标组入口，目标脚本、两个用例和 BusyBox 的 SHA-256 逐一对照原盘。内核仍用 `official,ltp-job-groups,la-nx-refill`。QEMU 9.2.1、单核 1 GiB、默认时钟、单任务 12 秒基础预算、原有等待和派生任务规则、整组 430 秒均未改。LA ELF SHA-256 为 `9881cab6dce6695effb51c09f59ac09505e4ec5c7b5d8681f61400f8a721979b`。

- 临时分段计时定位到高频写和定位时反复清空地址翻译，以及创建目录树时的 fork/exec 开销。正式构建未包含计时代码。页表、陷入和镜像管理路径不依赖用例名、进程名、文件路径或测试结果。
- 单核 LA suite 只允许部分文件和元数据调用在原地址空间、系统调用的下一条指令地址且页表未改的情况下沿用翻译。返回内核仍卸下 PGDL。新表、清表、修改叶项和部分映射失败均标记为需刷新，重新进入 PLV3 前检查根地址和脏标志。信号设置和返回、异常、中断及 NX guard 仍刷新。曾试过将复用扩大到所有正常系统调用，复现了 crash01 卡住，已撤回这一方案。此设计依赖当前单核独占 ASID，不能直接用于多核。不解决原版 QEMU 已有的热 TLB 命中 NX 递归问题。
- 每次启动一个脚本时，缓存初始只读 EXT4 程序的第一个 PT_LOAD（只在该段不可写时启用），包含已清零的页尾。额外预留 5 MiB 静态区和少量元数据。fork 继承映射，exec 仍解析路径、检查权限和 ELF，只有只读源 inode、大小与该段布局匹配才复用。其他段、栈和可写文件仍使用私有副本。对共享段申请写权限时，先在当前 VM 保留的空间完整复制并重映射，再按请求修改对应页权限。
- 已缓存大程序时，先尝试用剩余缓冲区装载不超过 256 KiB 的小程序，解释器使用小程序之后的空间。如果空间不足，提交前按原容量重新解析脚本及 ELF，避免压缩可装载大小。调度器每轮剔除进程区和线程区尾部已释放的空槽，保留未回收、已暂停和借用槽位的任务。此前大量派生进程后，空槽会一直参与本组后续每次定时器和调度扫描。
- `make test` 中的页表测试覆盖同根复用、新根、改权、撤销、分配中途失败和清表。另用 `make official-la` 后执行 `KERNEL_LA=./kernel-la sh scripts/test-la-text.sh` 检查用户态隔离。设置 `KERNEL_LA` 为上面构建的实际路径。脚本使用 LoongArch GNU as/ld（可设 `LA_CROSS` 前缀）和 mke2fs，只生成独立小盘。子进程对只读段的一页申请读写、写入 99，执行小程序读到 73，再执行同一大 ELF 和父进程均读到 42，子进程正常回收。

### 原顺序结果

计时从 RUN 到脚本记录返回码，包含脚本开销。脚本对返回 0 也固定打印 FAIL LTP CASE，以下按实际返回码、Summary 与单项结果核对。

| 用例 | 旧版秒数 / 退出码 | 新版秒数 / 退出码 | 新版通过 / 跳过 |
| --- | ---: | ---: | ---: |
| copy_file_range01 | 12.131 / 137 | 5.578 / 0 | 6 / 6 |
| cp_tests.sh | 12.182 / 137 | 9.812 / 0 | 10 / 0 |

两种调用入口在 ext2、vfat、tmpfs 上分别完成 144 次同设备复制。跨设备部分为 TCONF，不能算作通过。cp 的普通复制、硬链接、符号链接、递归复制和递归硬链接均有命令及内容比较的 TPASS。两例无 TFAIL、TBROK 或单任务超时。接电时测得 cp 有约 2.19 秒余量，宿主负载和降频仍可能影响结果。在额外诊断副本上按 crash01、dup01、copy_file_range01、cp_tests.sh、crash01、dup01 的顺序执行，六次退出均为 0，216 次派生与回收相符。复制两项分别为 5.732 秒与 10.346 秒。该轮只用于诊断。

### 整组与构建核对

使用上文相同的统计口径和 `python3 scripts/ltp_progress.py <serial.log>`，不将本地统计当成正式得分。

| glibc LTP | 有退出码的不同用例 | 有通过子项的用例 | Summary passed | 干净通过子项 | 超时事件 |
| --- | ---: | ---: | ---: | ---: | ---: |
| a754aaa | 288 | 77 | 669 | 667 | 17 |
| 本轮 | 534 | 209 | 1383 | 1375 | 18 |

上版 75 个有干净通过子项的用例逐一比对，均保留且数量未减少，本轮共有 204 个。整组中的 crash01、dup01 均退出 0，继续执行到 float_power 触及组限时，无 END 标记，QEMU 正常退出 0。新覆盖的 epoll-ltp、fanotify07 和 fanotify12 仍超时。上版运行中切换过供电，本轮全程接电，覆盖增量受宿主负载、频率和脚本进度影响。未做 RV 或 musl 整组结论。

默认 `make all` 双架构 locked/offline 构建成功，发布的 LA 文件与上述复跑产物逐字节一致。LA 官方特性 Clippy 和本次变动文件 rustfmt 通过。仓库级 `make fmt` 在未改动的 `os/src/disk/vfs/procfs.rs:1040` 报既有格式差异。

`make test` 返回 2。Rust 123 项通过。Python 124 项中 121 项通过，test_build 中过滤隐藏文件、修改链接入口、并行双架构三项均在首轮冷构建触发 120 秒超时。原顺序复跑后，另用 `CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_OPT_LEVEL=1 make test` 诊断，结果相同。此设置只用于该次宿主测试。恢复默认构建后再核对两份 ELF 摘要，均与测试前一致。

另行测量默认构建，未改测试限时。使用 tests/support.py 的 copy_build_tree 在独立临时目录复制源码，移除隐藏项，用空 Cargo 缓存并配置 aliyun 替换源。默认 `make all` 用时 162.158 秒，双架构入口和目标文件内容正确。移除两份发布文件后的第二次 `make all` 用时 0.533 秒，产物与首次相同。仅在该临时目录把 RV 链接入口从 0x80200000 改为 0x80400000，增量 `make -j2 all` 用时 32.903 秒，RV 入口随之变化，LA 入口保持 0x200000。该诊断没有让三项限时测试通过。

## 12 月 16 日第四轮 · LA glibc LTP 通知与进程回收

沿用上文的分组命令、默认时钟和组内顺序。基线为 `b2bfb36`，候选只读副本来自同一个 pre-20250615 原盘。QEMU 9.2.1、单核 1 GiB、单任务基础预算 12 秒、整组 430 秒均保持不变。下文的整组数据来自原版脚本。另在独立副本缩小脚本循环做定向复现，两类记录分别保存。

- [fanotify07](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/fanotify/fanotify07.c) 由 16 个子进程并发读文件。此前父进程一直等待权限事件。现在共享 VFS 在普通文件读和向量读的首次实际传输前检查 FAN_ACCESS_PERM，保存组、线程及打开文件的对应关系。收到有效答复后再传输或返回 EPERM。关闭组释放未答复的读者，已明确拒绝的结果仍然生效。事件 fd 本身不递归触发权限请求。
- [fanotify12](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/fanotify/fanotify12.c) 原先等不到可执行文件的打开事件。现在在提交执行映像时，对主程序和已记录的解释器用 FAN_OPEN 和 FAN_OPEN_EXEC 的组合掩码匹配监听和忽略标记。查询路径和准备 ELF 不会重复发事件。这里没有实现打开前的 FAN_OPEN_PERM、FAN_OPEN_EXEC_PERM 仲裁，也没有覆盖所有 Linux fanotify 扩展。
- [epoll-ltp](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/epoll/epoll-ltp.c) 的控制操作在子进程里逐组执行。LA fork 复制稠密页占用位图，逐页维护物理引用和 COW。退出最后一个地址空间使用者时，直接清空页表根并回收引用，重新进入用户态前重建映射。完整私有页按 8 个字一组复制。跟踪计时和预测写入页的试验均未进入提交。

| 原版脚本用例 | 上版秒 / 退出码 | 本轮秒 / 退出码 | 本轮 Summary passed |
| --- | ---: | ---: | ---: |
| fanotify07 | 12.042 / 137 | 1.167 / 0 | 2 |
| fanotify12 | 12.039 / 137 | 0.681 / 0 | 10 |
| epoll-ltp | 12.022 / 137 | 12.021 / 137 | 0 |
| copy_file_range01 | 5.578 / 0 | 5.235 / 0 | 6 |
| cp_tests.sh | 9.812 / 0 | 10.386 / 0 | 10 |

| glibc LTP | 有退出码的不同用例 | 有通过子项的用例 | Summary passed | 干净通过子项 | 超时事件 |
| --- | ---: | ---: | ---: | ---: | ---: |
| b2bfb36 | 534 | 209 | 1383 | 1375 | 18 |
| 本轮 | 552 | 222 | 1424 | 1416 | 16 |

上版有干净通过子项的 204 个用例全部保留，逐项数量未下降。新增 41 个干净通过子项，其中 12 个来自两个 fanotify 用例，另外 29 个来自在限时内继续跑到的 flock 和 fork 用例。进度会随宿主负载改变。整组到 fork_exec_loop 触及预算，没有 END 标记，QEMU 退出 0。本地统计不代表正式得分。

epoll-ltp 的 33 条创建检查通过，控制操作仍超时，不将前面的打印计入通过数。同样三例的定向副本中，脚本总 fork 次数从 5328 到 5866，包含外层脚本和其他两例，不能当作已完成的 epoll_ctl 数量。单独的 epoll_ctl01 至 05 均退出 0，epoll_pwait03 两版均有 11 个睡眠过长的失败，退出 1。后续优先检查子进程缺页、地址空间切换和等待定时精度。

宿主 `tests/ext4_host.rs` 单线程 182 项通过。新增回归覆盖重试去重、拒绝后关闭、未答复关闭、多个监听组、向量读、取消等待及执行通知掩码。两架构官方特性 Clippy 和 `make fmt` 均通过，按 rustfmt 规范化了同一 procfs 文件原有的匹配式换行。上一轮 `make test` 的 3 个冷构建超时仍为已知问题，本轮未重跑该全量入口。

`make all` 双架构 locked/offline 构建成功，LA 产物与定向和整组实测 ELF 逐字节一致。RV 使用默认构建产物，在 RV 只读盘副本上只枚举 glibc fanotify07 和 fanotify12，原 ELF 已逐字节核对。QEMU 9.2.1，串口 OpenSBI v1.7，两例分别通过 2、10 项，均退出 0，脚本和 QEMU 退出 0。RV 未跑整组。

| 构建产物 | SHA-256 |
| --- | --- |
| kernel-la | `865267f219441ba64c21788fdee019e72f4229809fec4a0bb7fa795afb232b20` |
| kernel-rv | `f56ed12199c20d502ccbaed0658802e4dfb5cc57531539857b87adf65bba407a` |

`python3 scripts/test-a-la-vm-phases.py --output "$work/vm"` 独立用户态探针通过，覆盖私有页、fork 写时复制和解除映射。LA MM 宿主测试 3 项、LTP 日志统计单元测试 3 项均通过。

## 2026-12-16 · #105 评审回归

基线为 `815ad24`。以下只验证评审中的三条路径，不替代前面的整组原序成绩。

- LA 的 `pselect6` 若保留有等待记录，必须回到 `wait_fds` 消费该记录并恢复原状态。合成探针让子进程经共享 fd 表将管道读端替换为普通文件，要求父进程醒来后连续两次空集合零超时 `ppoll` 均返回 0。
- 普通文件读在返回用户态前清理本次权限请求，仅内部重试保留。宿主回归让监听者允许一次读后关闭原 fd。重试应返回 EBADF，随后读 dup 应重新阻塞、生成新的 24 字节事件，并在第二次允许后读到首字节。
- LA 的绝对实时睡眠和实时 futex 同时保留墙上时钟目标与下一次计数器唤醒时间。调速或设置时间后重新换算，到期前重新读取实时时钟。探针用 ADJ_TICK=9000 验证不会提前到期，恢复 10000 后用另一个进程向前调整客体时钟跨过截止时间，验证两种等待及时结束、相对睡眠不受影响。该操作只在一次性 QEMU 客体内执行。

在独立检出中设置团队交叉工具链，`LA_JITTER_CC` 指向 LA GCC。依次执行以下命令。

```sh
make all
sh scripts/test-la-waits.sh
rustc --edition=2024 --test kernel/src/la_timex.rs -o /tmp/la-timex
/tmp/la-timex
rustc --edition=2024 --test tests/ext4_host.rs -o /tmp/la-vfs
/tmp/la-vfs --test-threads=1
```

QEMU 9.2.1 默认时钟，合成盘探针使用 15 秒宿主看门狗。相同探针在旧内核上三轮均打印 stale selector、early sleep 和 early futex，修复后三轮均以 0 退出，每轮回收 4 个子进程。时钟单测 7/7，VFS 183/183。用例 `fanotify_closed_read_cannot_authorize_a_new_read_on_dup` 在旧代码上第二次读返回 Some(1)，修复后先得到 None。

定向 LTP 使用 pre-20250615 两架构镜像的只读副本，仅保留 musl、glibc 的 LTP 入口并将脚本枚举范围收窄为 fanotify07 和 fanotify12。逐个核对盘内 ELF 与原件字节一致。四种组合分别通过 2 和 10 个子项，失败、跳过、损坏、警告均为 0，两组脚本与 QEMU 均退出 0。该结果仅代表这两个用例。
