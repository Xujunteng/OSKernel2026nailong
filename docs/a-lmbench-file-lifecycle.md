# lmbench 短文件和实时属性复核

基线为 [99018475](https://github.com/Xujunteng/OSKernel2026nailong/commit/99018475bdfafd043d9b3bca430ccda6b67ab548)，RV 延续 rCore ch5，LA 使用团队的独立单核实现。两边共用 VFS。以下均为本地原盘结果，官网得分需要另行送评。

## 12 月 22 日追加复测，普通进程轮转

上一轮发现 RV 四进程在 26 个阶段存在零传输，LA glibc 的 pread 也比主线慢约 13%。这次针对竞争的普通进程调整时间片，未改变 FIFO、单任务、时钟频率或测试限时。参考 [Linux 的调度粒度说明](https://docs.kernel.org/scheduler/sched-design-CFS.html)，在本队的普通就绪队列中实现，没有移入外部调度器代码。

- RV 在至多 8 个任务竞争时，若队首是同父、不同线程组且可调度的普通进程，使用 1 ms 时间片。其他情况保持原来的队列长度计算。一个进程的线程不会单凭共享父进程触发该规则。
- LA 保持同父、不同地址空间、普通队列和页表可驻留的判定，竞争时的上限从 1 ms 调为 1.6 ms。对照中 2 ms 的四读阶段中位数只有约 36969 kB/s，0.8 ms 为 40976 kB/s，1.6 ms 为 42113 kB/s。该粒度也保留了原有更短的进程家族份额。
- 扩展 `make test-platform-waits` 的四读者探针到 RV。在原 RV 内核上有读者未能完成首次读取，触发 `s->read[i]` 断言。修订版两端都完成读者、阻塞、唤醒和回收检查。另跑两端 FIFO、resident、trap，均退出 0。

每个架构用同一 ELF 冷启动三次，仍为下文的只读原盘、QEMU 9.2.1 和原时钟。LA 仅在对照副本叠加 #135。诊断检出只在排序前保留 `iozone`、`cyclictest` 和 `lmbench` 三组原脚本，未改参数。每轮六个脚本全部退出 0，QEMU 正常结束。IOzone 逐段核对四个进程，下面为三轮结果。

| 架构 | 零传输阶段（每轮） | 三轮最小传输 KiB | 40 阶段父进程吞吐中位数 kB/s | glibc 第 18 阶段 pread 中位数 kB/s |
| --- | ---: | ---: | ---: | ---: |
| RV | 0/40 | 920 | 86489 | 95052 |
| LA | 0/40 | 891 | 39534 | 42435 |

LA glibc pread 高于原整盘主线 41994 kB/s。每轮两个架构、两种 libc 各取得 36/36 项 lmbench 有效读数，带载 P8 均为八个线程有采样，Hackbench 终止及用时记录齐全。LA glibc 带载 P8 的各线程最大延迟均值分别为 788.875、902.5、1420.125 微秒，仍有波动。三轮均为定向回归，不替代下文上一版的完整原序。复现时按下文启动命令各保存串口，分别执行 `python3 scripts/verify_a_perf.py rv rv.log --iozone` 与 `python3 scripts/verify_a_perf.py la la.log --iozone`。

## 12 月 22 日复核 #134（上一版 5d28483a）

本节对应 [B 的反馈](https://github.com/Xujunteng/OSKernel2026nailong/pull/134#issuecomment-7940596844)。以下「主线」为 `99018475`，「旧版」为 `19058a6b`，「修订版」包含 [LA 轮转](https://github.com/Xujunteng/OSKernel2026nailong/commit/2c91ab5e14c60c06b780b96f8091b3235dd3c05b)和[共享文件映射回退](https://github.com/Xujunteng/OSKernel2026nailong/commit/6f4067ec116fcdb929691529befabe19aac50bc6)。三个 LA 性能构建都叠加 [#135 的 39162033](https://github.com/Xujunteng/OSKernel2026nailong/commit/391620339c27ad585041db9fa5c59c33eab6d6ff)，只做同补丁联调。#134 不包含 RTC 代码。RV 直接测各版。QEMU、只读盘和时钟参数同下文，默认组限时保持 IOzone 240 秒、lmbench 1300 秒、LTP 1200 秒，LTP 单项 12 秒。

### 四个读进程是否都做了工作

原盘用四个进程，每个处理 1 MiB，记录大小 1 KiB。一个进程完成后，其他进程可能停止计量。旧版一次读循环可以在原先 10 ms 的轮转间隔内结束，单进程的最大吞吐仍为正。现在从本轮进程**开始运行时**算起，当普通就绪队列的下一个进程与当前进程同父、地址空间不同且进程槽上界不超过可保留的根页表数（7 个备用加 1 个活动）时，轮转间隔最多为 1 ms。原本更短的份额、FIFO 和大进程集沿用原有规则。这样避免在大进程集中频繁淘汰页表，也保留父子进程的交接时机。

完整原序、无计数插桩。每格为 IOzone 父进程吞吐（kB/s），末列为修订版四个进程中的最小传输量（KiB）。

| 阶段 | 主线 | 旧版 | 修订版 | 最小传输量 |
| --- | ---: | ---: | ---: | ---: |
| musl 18 pread | 42093 | 13940 | 42488 | 1002 |
| glibc 3 read | 41294 | 15549 | 41788 | 1020 |
| glibc 4 re-read | 41345 | 15570 | 41814 | 1020 |
| glibc 18 pread | 41994 | 15599 | 36349 | 930 |
| 四阶段中位数 | 41670 | 15560 | 41801 | |
| 全 40 阶段中位数 | 39292 | 38658 | 39681 | |

- LA 的零传输阶段数依次为 0、4、0。另用只保留 IOzone 和 lmbench 的启动副本做三轮定向冷启动，修订版每轮都是 0/40，最低 935 KiB。四阶段父进程吞吐中位数主线 41676、修订版 41788，全 40 项中位数 39291、39691。glibc 第 18 阶段仍慢约 13.3%（41994 到 36408）。RV 三个版本都有相同的 26/40 个零传输阶段，严格检查会拒绝这些结果。
- 独立诊断构建在派发、首个 I/O 和计量结束处采样。旧版三个 glibc 阶段分别在约 9.85、9.83、9.68 ms 就有进程完成，其余三个读者没有发出读取。插桩改变了 musl 的交错，只复现三项，不能与上表混算。修订版四个阶段中的最后一个读者都在约 3.15 ms 内开始读取。按上表顺序，修订版四进程合计的 1 KiB 读取次数为 3985、4052、4057、3797。四阶段总次数依次为主线 15977、旧版 7141、修订版 15891，恢复至主线的 99.46%。
- 三轮定向 LA 的每个 libc 每轮都返回 0 且有 36/36 项有效 lmbench 读数。按各组合中位数，创建吞吐提高 17.1% 至 31.0%，删除提高 28.3% 至 35.2%，`stat` 延迟下降 79.6% 至 79.9%，`fstat` 下降 35.6% 至 36.0%。

### 共享文件映射与 mmap3

普通区域总共还空 2127 页，但最大连续空位只有 402 页，种子 57 的 497 页请求会失败。共享文件的非固定映射现在先找低区连续空位，再尝试原有、有上限的高区按需映射。没有增加物理内存或预留区容量。固定地址不能搬移，文件映射失败必须回滚，同一区间恢复可用后优先使用低区。宿主回归覆盖冲突与回滚，双架构来宾覆盖碎片、非零偏移、跨 fork 的共享写入、关闭 fd 后访问和解除映射。

在独立副本只启动原盘 musl 的 `ltp/testcases/bin/mmap3`，记录程序打印的种子，每个版本比对两次种子 57。主线两次 ENOMEM 后退出 2，旧版两次 ENOMEM 后退出 137，曾观察到清理时重复写入 `MAP_FAILED`。修订版两次均记录 259 次线程写入，无 ENOMEM、无同样的清理异常，**两次仍为 137**。独立计时诊断见进程设置 60 秒闹钟，超过原 12 秒单项预算。另一次退出探针中，最后一个线程退出后，26 个映射和 6734 个驻留页引用均清零。此次只消除了碎片导致的提前失败，没有把 137 计入通过，也没有为用例设置特殊限时。

另跑一组只选 LA musl LTP 的派发计时诊断。下表中的时刻从首个用例派发开始，耗时取本用例首两次派发标记的间隔，包含监督开销。

| 版本 | mmap3 种子 | 开始 / 秒 | 耗时 / 秒 | 退出码 | 启动项数 | 末项和开始时刻 / 秒 |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| 主线 | 61 | 1054.94 | 3.90 | 2 | 1619 | pthserv 1189.05 |
| 修订版 | 56 | 1047.00 | 12.06 | 137 | 1619 | pthserv 1185.18 |

本次 `mmap3` 多用约 8.16 秒，但开始得也更早。两版均有 1618 个可比退出码，只有这一项不同。两次种子不同，且测量本身影响执行顺序。不能据此断定 B 观察到的 72 项差额全来自这个用例，或保证每台机器的组尾相同。

### 双架构完整原序

两份原盘均按 24 个脚本的原顺序运行，未加派发计数。核对的是每份脚本的运行及退出记录，LTP 的启动数含组超时前已启动但可能没有退出码的末项。下表三列都使用相同顺序。历史数值按 [d1bb3a3c](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge/judge_ltp-musl.py) 在本地回放。

| LTP | 主线启动数 | 旧版启动数 | 修订版启动数与末项 | 三版历史原始计数 |
| --- | ---: | ---: | --- | --- |
| RV musl | 1708 | 1708 | 1708 rename14 | 6301 / 6301 / 6301 |
| RV glibc | 1458 | 1458 | 1458 nptl01 | 5704 / 5704 / 5704 |
| LA musl | 1620 | 1708 | 1702 rename08 | 6131 / 6282 / 6281 |
| LA glibc | 1229 | 1286 | 1229 memcg_test_4.sh | 5410 / 5627 / 5410 |

LA 组尾相较旧版分别少 6 和 57 项，不能承诺扩大覆盖。与主线相比，musl 多 82 项，glibc 持平。主线与修订版四组合共有 6012 个可比退出码。RV glibc 的 `mmap-corruption01` 和 `mmap2` 分别从 139 和 255 变为 0，LA musl 的 `mmap3` 从 2 变为 137，其余相同。LA 两组 `dio_append` 均退出 0。`futex_waitv02` 三版均是 musl 32，glibc 34，后者三次都有相同地址的用户态异常，未修复。

| 修订版完整原序 | lmbench | stat / fstat（微秒） | 10 KiB 创建 / 删除（文件每秒） |
| --- | ---: | ---: | ---: |
| RV musl | 36/36 | 15.41 / 6.68 | 12992 / 39149 |
| RV glibc | 36/36 | 14.04 / 6.56 | 13381 / 41466 |
| LA musl | 36/36 | 18.76 / 11.75 | 12389 / 37789 |
| LA glibc | 36/36 | 18.53 / 11.49 | 12357 / 39110 |

两端 QEMU 都退出 0，四组 lmbench 脚本均退出 0。32 项文件创建和删除吞吐均高于主线。各组的 LTP、UnixBench 仍触发组限时。复核原盘和 QEMU 的 SHA-256 均未变。

四组 cyclictest 的带载和空载 P8 都有八个线程的有效采样，Hackbench 均记录了终止和用时。LA glibc 带载 P8 的八个线程各自最大延迟的均值在本次完整运行中为 1896.875 微秒，主线 760.5、旧版 765。相同修订版 ELF 的另两次完整 cyclictest 段为 766.75 和 763.125 微秒（一次后续整盘中断，一次复测在该脚本结束后停止）。该波动尚未归因，不能据此保证实时延迟稳定。

### 复核方法

按下文原版流程运行默认发布构建及整盘命令。为复验联调，在 LA 的三个**独立检出**中分别从 #135 的提交取同一份 `kernel/src/la/rtc.rs`。整盘不做脚本筛选。定向三轮则只在诊断副本的 `scripts.sort_by_key` 前增加 `scripts.retain(|s| s.group == "iozone" || s.group == "lmbench");`。保留脚本原参数。完整串口中用以下命令检查每个阶段的四进程吞吐和最小传输量、脚本退出码与关机前的遍历结束标记。

~~~sh
python3 scripts/verify_a_perf.py la la.log --iozone
make test-platform-waits
sh scripts/test-b-vm-reap.sh both
for probe in fifo trap resident
do
    PROBE="$probe" sh scripts/test-a-trap-cost.sh rv la
done
~~~

- 修订版未叠加 RTC 的源码通过格式、两端 Clippy、默认离线发布构建、VFS 286/286、VM 26/26 和两端等待、计时、回收、FIFO、陷入及常驻路径探针。LA 的四读者探针要求每个子进程在有同伴用满 6 ms 进程 CPU 时间前，均完成一次带内容检查的 1 KiB 读取。旧内核对四读者和碎片映射均未通过。叠加 #135 后又通过两种时钟的 6 次严格 RTC 探针。
- 默认 `make test` 在本机仍有过滤隐藏文件、链接脚本重建、并行构建三次宿主冷编译超过原 120 秒。单独执行 `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4 make test` 后，238 项 Rust、135 项 Python 测试通过。此环境变量只用于宿主测试，未写入发布配置。
- 修订版完整原序的 RV ELF SHA-256 为 `b4e006eb88db149ed9f21eea6ca0efe8c6228c1e3e8cd17fd2ed36e8f930e2fe`，LA 联合版为 `c0c891723df09ed189420bad9304d79250ee97f6e6b04ad98b9776f7454635bb`。整盘 RV 串口为 OpenSBI v1.5.1。

## 原版记录（12 月 21 日，19058a6b）

以下数据保留作历史对照。修订后的实验使用上文的版本及补丁，特别注意两次校时实现和回归测试数量的区别。

### 发生了什么

- 创建时对同一叶名重复算哈希，删除已查到的文件还要遍历同一条冲突链。在同一次系统调用中复用桶和前驱，检查链接仍指向目标。硬链接别名仍走原有逻辑。父目录写权限只在同一不可抢占批次内复用，读查找不能授予写权限。
- 写入新页时用户页边界常落在文件页中间。原来首段写入新页时可能清零下一段即将覆盖的数据。现在只在新页前补空洞，并在本次连续写入结束时清掉实际剩余的尾部。保留配额、部分写入和已有数据。试过回收短文件的空页索引，独立探针中的收益不到 1%，已撤掉。
- 按名查询过去会离开常驻系统调用路径，按 fd 查询还要组装中间字段数组。现在先复制单页内有终止符的短路径，重新查找叶节点和实时属性，直接按 ABI 固定偏移编码。权限、设备号、时间戳、硬链接数和已删除文件的旧 fd 仍取自当前节点。遇到监听、挂载、特殊文件、复杂路径或跨页访问就交给原处理流程。
- 在 LA 上，初版使常规读写慢了约 3% 到 5%。检查符号表发现编译器把返回循环内联到了调度函数。隔离属性处理并保留独立的用户态返回循环后，重新验证普通读写。

### 三轮交替冷启动

每轮顺序为基线 LA、基线 RV、候选 LA、候选 RV。每次在同一个内核上用当时的[启动器](https://github.com/Xujunteng/OSKernel2026nailong/blob/7744fd4bfb71aed305f0081cb13ce08a615d6a3f/os/src/disk/suite/run-lmbench.sh) 顺序执行原盘 musl 和 glibc 的完整 lmbench 脚本。下表为三轮中位数，箭头左侧为基线。创建与删除单位为文件/秒，系统调用单位为微秒/次。

| 操作 | RV glibc | RV musl | LA glibc | LA musl |
| --- | ---: | ---: | ---: | ---: |
| 0 KiB 创建 | 35870 → 42177 | 32071 → 37233 | 30240 → 39643 | 29358 → 37789 |
| 0 KiB 删除 | 37644 → 46775 | 36447 → 44030 | 32199 → 43992 | 31643 → 41450 |
| 1 KiB 创建 | 21576 → 24103 | 21332 → 22437 | 18967 → 22415 | 18431 → 21766 |
| 1 KiB 删除 | 35252 → 43200 | 34252 → 38376 | 31197 → 40945 | 30306 → 39216 |
| 4 KiB 创建 | 17619 → 20624 | 17013 → 19811 | 15891 → 19513 | 15488 → 19148 |
| 4 KiB 删除 | 35252 → 43193 | 34252 → 37595 | 31197 → 40989 | 30300 → 39179 |
| 10 KiB 创建 | 11311 → 13381 | 10923 → 13038 | 10555 → 12357 | 10345 → 12391 |
| 10 KiB 删除 | 34057 → 41441 | 33137 → 36216 | 30404 → 39598 | 29558 → 37926 |
| `stat` | 70.74 → 14.05 | 72.01 → 15.41 | 92.26 → 18.53 | 92.00 → 18.73 |
| `fstat` | 9.85 → 6.56 | 11.05 → 6.68 | 18.00 → 11.49 | 18.26 → 11.75 |
| `open/close` | 33.38 → 19.46 | 33.56 → 19.79 | 37.69 → 21.28 | 37.02 → 21.62 |
| `read` | 21.14 → 21.15 | 21.25 → 21.26 | 8.74 → 8.28 | 8.86 → 8.38 |
| `write` | 21.00 → 21.00 | 21.11 → 21.12 | 8.44 → 7.93 | 8.55 → 8.05 |

12 次启动中，24 个脚本均退出 0。逐项核对共 864 个正读数，每组均为 36/36。按每个组合的中位数，16 项创建吞吐提高 5.2% 至 31.1%，16 项删除提高 9.3% 至 36.6%。`stat` 延迟下降 78.6% 至 80.1%，`fstat` 下降 33.3% 至 39.5%。

用[历史公开脚本](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge/judge_lmbench-glibc.py)复算，四个组合各自总和的中位数相加从 188.96 到 193.82（+4.87）。这个数只用来比较同一环境里的 lmbench，不能外推到本届正式得分。

另取 [#130 的父提交](https://github.com/Xujunteng/OSKernel2026nailong/commit/6d1dc6d8cfec146d4bb027b0483db9e95555bb42) 的本地记录作历史参照。按表中列序，原 `stat` 为 84.55、85.78、74.25、74.15 微秒，`fstat` 为 8.04、9.23、13.94、14.17 微秒。本次四个组合的三轮读数均低于各自的历史值。

RV 的 `read` 和 `write` 延迟略增，幅度小于 0.05%。LA 的两项延迟降低了 5.4% 至 6.0%。RV musl 的 1 KiB 创建和 10 KiB 删除收益最小。基线和候选均有系统调用 278 未实现的诊断，未影响这四组脚本退出或指标采集。

### 复现与边界

使用仓库的 nightly-2025-05-20 和离线依赖。先在原始检出上运行下列检查。合成盘探针使用脚本原有 15 秒看门狗。按本机安装位置设置 QEMU、QEMU_LA、SBI、RV_CC、LA_JITTER_CC。

~~~sh
make fmt && make lint && make lint-la
make test
mkdir -p build
rustc --edition=2024 --test tests/ext4_host.rs -o build/ext4-tests
build/ext4-tests
make -j2 official-rv official-la
for probe in fileset inodes resident trap
do
    PROBE="$probe" sh scripts/test-a-trap-cost.sh rv la
done
PROBE=lsx sh scripts/test-a-trap-cost.sh la
for i in $(seq 2 10)
do
    PROBE=trap sh scripts/test-a-trap-cost.sh rv
done
~~~

- `make fmt`、`make lint`、`make lint-la`、默认 `make -j2 official-rv official-la` 均完成。独立 VFS 测试 286/286。来宾探针 18/18，含 RV 陷入测试连续 10 次、LA LSX 一次。每端实际创建、读回并删除 36,000 个 10 KiB 文件，再测试重建、保留旧 fd 及 131,136 个节点。来宾探针使用独立测试盘，RV 显式固件串口为 OpenSBI v1.7。
- 这台 i7-8550U 的默认 `make test` 有三次冷构建超过宿主测试的 120 秒，涉及过滤隐藏文件、修改链接脚本和并行构建。原 `main` 单独复跑也在过滤隐藏文件的检查中超时。只对宿主测试执行 `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4 make test` 后，237 项 Rust 测试及 134 项 Python 测试全部通过，未放宽任何超时。性能对照和整盘联调均使用仓库默认发布配置。
- 在空 Cargo 缓存中模拟移除隐藏文件后直接运行 `make all`，首次用时 132.49 秒。删除两个发布副本后重建用时 0.34 秒，均通过架构、入口地址与重发布检查。固定相同绝对构建路径时，过滤前后的两个 ELF 均逐字节一致。不同目录可能因第三方依赖的源码路径嵌入而不同。
- 默认发布 ELF 的 SHA-256 分别为 RV `a144036069f8d1a5545866a60ff512e9a9a02b3232694eba0dc9a7923062434c`、LA `83f1cbff6995e6a0f3ecff6fc86b5863c4496af13114bad92a7b08bbc3f44af3`。LA 联调版额外叠加校时补丁，摘要不同。

原盘使用团队固定的 pre-20250615 镜像。两端均为 QEMU 9.2.1、单核、1 GiB。RV 使用默认固件，串口为 OpenSBI v1.5.1。两组保留每脚本 1300 秒和宿主进程 7200 秒保护。未改 QEMU、脚本、测试盘、组预算或调度参数。

- RV 盘 SHA-256 为 `95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8`。
- LA 盘 SHA-256 为 `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50`。
- LA 的基线和候选实验都叠加了交给 B 复核的 RTC 校时补丁，SHA-256 为 `e26f12d73269d2d967238a86fedadcf315cfd241c51bf68d7334bf9097e40404`。主线的固定轮数校时在指令时钟下可能只剩整秒精度。这份实验补丁留给 B 处理，未进入文件优化分支。未经校时的 LA 结果不可直接与表格对比。

为缩短对照周期，在两份独立诊断副本上只缩小启动脚本集合。在 [official.rs](../os/src/disk/suite/official.rs) 发现脚本之后、排序之前，加入下面一行。交付源码保留全部脚本。LA 先用 `sha256sum` 核对上面的实验补丁，再在两个诊断副本各执行一次 `git apply "$RTC_PATCH"`。单独验证文件分支时不叠加校时补丁。发布构建和诊断构建的输出目录要分开。

~~~rust
scripts.retain(|s| s.group == "lmbench" && matches!(s.cwd, "/musl" | "/glibc"));
~~~

在各自的构建目录运行。变量 RV_IMG、LA_IMG 指向只读原盘，两次启动分别保存串口和退出码，每次都应返回 0。

~~~sh
set -e
make -j2 official-rv official-la
timeout -k 4s 7200s qemu-system-riscv64 -machine virt -kernel kernel-rv \
  -m 1G -nographic -smp 1 -bios default \
  -drive file="$RV_IMG",if=none,format=raw,id=x0,readonly=on \
  -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 -no-reboot \
  -device virtio-net-device,netdev=net -netdev user,id=net \
  -icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm >rv.log 2>&1
timeout -k 4s 7200s qemu-system-loongarch64 -kernel kernel-la \
  -m 1G -nographic -smp 1 \
  -drive file="$LA_IMG",if=none,format=raw,id=x0,readonly=on \
  -device virtio-blk-pci,drive=x0 -no-reboot \
  -device virtio-net-pci,netdev=net0 -netdev user,id=net0 \
  -icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm >la.log 2>&1
~~~

核验四个完整脚本的起止、36 个正读数和退出码。下面的检查也适用于未筛选原盘的 lmbench 段。

~~~sh
PYTHONPATH=scripts python3 - <<'PY'
from pathlib import Path
from verify_a_perf import span, lmbench
for arch in ("rv", "la"):
    log = Path(arch + ".log").read_text(errors="replace")
    assert "[contest] finished all" in log
    assert "kernel panic" not in log and "panicked at" not in log
    for libc in ("musl", "glibc"):
        name = "lmbench-" + libc
        group, tail = span(log, f"#### OS COMP TEST GROUP START {name} ####",
                           f"#### OS COMP TEST GROUP END {name} ####")
        assert f"[contest] finished /{libc}/lmbench_testcode.sh: exit 0" in tail
        print(arch, name, lmbench(group))
PY
~~~
