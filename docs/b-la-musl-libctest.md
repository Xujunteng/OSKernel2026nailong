# LoongArch libctest

在历史 LA 盘上，静态子脚本列出 107 个调用，动态子脚本列出 110 个调用。公开判分器另外列出静态 `crypt`、`pleval` 和动态 `crypt`。统计时分别核对每个调用的 START、END、程序输出和判分。保留判分器原有分母。

## musl 原盘启动

`/musl/libctest_testcode.sh` 执行有权限但没有 shebang 的 `run-static.sh` 和 `run-dynamic.sh`。本盘 BusyBox 的默认 sh（hush）遇到 ENOEXEC 会跳过这两个子脚本。LA musl 的 libctest 入口显式选盘内 BusyBox ash，ash 通过 `/proc/self/exe` 再次执行自身来解释文本。磁盘内的三个脚本及所有子命令均直接取自镜像。

内核从动态 ELF 的 PT_INTERP 找到盘内 musl 解释器，将主程序的 AT_ENTRY、AT_PHDR 以及解释器的 AT_BASE 放入初始栈。解释器使用文件私有映射装入共享库，负责符号解析和 TLS。线程组共享同一地址空间、fd 表、信号处置和资源限制，线程分别保存寄存器、TLS、信号掩码及 robust futex 链。退出线程处理 owner-died 和 clear-child-tid 唤醒。套接字调用沿用现有的回环和 VirtIO 网络实现。

复跑时使用与固定公开评测工具链相同版本的 QEMU。Ubuntu 自带的 QEMU 8.2.2 在原盘 musl 的 `ll.w` 目的与基址寄存器相同且偏移为零时可能让后续 `sc.w` 一直失败。相同内核、磁盘和用例换用 9.2.1 后能继续运行。[上游 QEMU 修复](https://github.com/qemu/qemu/commit/77642f92c0b71a105aba2a4d03bc62328eae703b) · [公开工具链版本](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/toolchain-image-scripts/Dockerfile#L37-L45)

```sh
export CARGO_NET_OFFLINE=true
export QEMU_LA=/path/to/qemu-9.2.1/build/qemu-system-loongarch64
python3 scripts/run_disk_suite.py "$INVENTORY" --judge "$JUDGE" \
  --arch la --libc musl --original-script libctest \
  --la-user-timeout-ms 360000 --case-timeout 400 --timeout 420 \
  --output "$OUT"
```

在空的输出目录运行。原盘只读挂载，使用默认的无额外 RNG 设备配置。`$OUT/la/serial.log` 记录完整串口；`$OUT/result.json` 的 LA musl libctest 组合包含脚本和判分明细。每一轮冷启动可对照内核摘要及两个子脚本的逐题结果。

`rlimit_open_files` 可设置并读回 42，仍能打开编号 127，原题报告越过软上限。C 的 fd 分配路径、返回值及回滚要求见[资源限制接口](b-rlimit-nofile.md)。

## glibc 动态装载

在 `d36217a` 上，历史 LA 盘依次调用了 110 个动态用例，均在执行 `entry-dynamic.exe` 时返回 ENOENT。盘内主程序的 ELF 头指定解释器 `/lib64/ld-linux-loongarch-lp64d.so.1`，原文件位于 `/glibc/lib/`。在诊断副本中仅使解释器可见，首题 `argv` 随即报缺少 `libm.so.6`。这个解释器的 `--help` 显示唯一的系统库搜索目录是 `/usr/lib64`。

内核在易失工作区给拆分安装的 LA glibc LP64D 提供这两条路径。在混合盘上，两套 libc 的程序都从 `/lib64` 找到各自的解释器。musl 从 `/lib` 找库，glibc 从 `/usr/lib64` 找盘上 `/glibc/lib` 的库。盘上已有的目录项和符号链接优先。原盘定向复跑 `./runtest.exe -w entry-dynamic.exe argv` 和 `./runtest.exe -w entry-dynamic.exe dlopen` 均输出 `Pass!`。这两个用例的外层驱动退出 1，计分按原题输出和公开判分器核对。

复跑完整的 glibc 组时，将上面的 `--libc musl` 改为 `--libc glibc`。正式跑分入口由 `make all` 生成的 `kernel-la` 自动扫描比赛盘上的脚本。

| LA 历史盘 libctest | 基线 `d36217a` | 冷启动一 | 冷启动二 |
| --- | ---: | ---: | ---: |
| glibc 动态 | 0/110 | 85/110 | 85/110 |
| glibc 静态 | 84/107 | 84/107 | 84/107 |
| musl 动态 | 110/110 | 110/110 | 110/110 |
| musl 静态 | 107/107 | 107/107 | 107/107 |

两轮动态测试中第一个剩余失败均为 `clocale_mbfuncs` 第 28 行。使用同一程序和 glibc 在普通 Linux 上通过 QEMU 用户态模拟复核，也在该行失败。另两项 `pthread_cond`、`pthread_condattr_setclock` 的静态和动态版本在普通 Linux 都能通过。在完成装载修复的候选中，这四个用例请求带掩码的 futex 等待并收到 ENOSYS。

## glibc 条件变量的 futex 等待

在 `19181bc` 的原盘上，静态和动态的 `pthread_cond`、`pthread_condattr_setclock` 都在 futex 系统调用 98 上使用操作码 393（`FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME`），掩码为 `0xffffffff`。前者传空超时指针，后者传绝对时限。内核返回 ENOSYS 后 glibc 中止。相同原程序在普通 Linux 上均退出 0。

LA 等待队列现在保存每个等待者的 32 位掩码。`FUTEX_WAKE_BITSET` 只唤醒掩码相交的等待者，普通等待和唤醒使用全位掩码，重排保留原掩码和时限。普通 `FUTEX_WAIT` 的超时为相对时长。`FUTEX_WAIT_BITSET` 的时限为绝对时间，默认采用单调时钟，指定实时时钟时按 LA RTC 的当前值计算剩余时长。原版四个用例修复后都输出 `Pass!`。[Linux futex 系统调用](https://github.com/torvalds/linux/blob/v6.12/kernel/futex/syscalls.c)

在传统 futex 系统调用中，普通和带掩码唤醒都在唤醒第一个匹配者后检查有符号数量。因此数量为 0 或负数时，有匹配等待者就唤醒一个，无匹配则返回 0。重排仍按各自指定的唤醒数与移动数执行。[Linux futex 等待和唤醒实现](https://github.com/torvalds/linux/blob/v6.12/kernel/futex/waitwake.c)

专项探针通过共享映射和 fork 验证掩码相交、普通与带掩码唤醒互通、重排、空掩码、非法时间和超时。两种绝对时钟与普通相对等待均实际阻塞到未来时限。用以下命令在新的输出目录复跑。

```sh
python3 scripts/test-b-futex.py --arch la --output "$PROBE_OUT"
```

| LA 历史盘 libctest | 基线 `19181bc` | 冷启动一 | 冷启动二 |
| --- | ---: | ---: | ---: |
| glibc 静态 | 84/107 | 88/107 | 88/107 |
| glibc 动态 | 85/110 | 90/110 | 90/110 |
| musl 静态 | 107/107 | 107/107 | 107/107 |
| musl 动态 | 110/110 | 110/110 | 110/110 |

除上述四项外，`pthread_cond_smasher` 的静态和动态版本、静态 `pthread_cancel_sem_wait`、动态 `sem_init` 和动态 `tls_get_new_dtv` 也通过。两轮均完成盘上全部 107 个静态、110 个动态 glibc 原题。`df7a75e` 的静态 `pthread_cancel` 仍触发单题时限，原版驱动回收子进程后继续下一题。

## LoongArch glibc 的线程取消与清理

在 `df7a75e` 上，静态 `pthread_cancel` 发出线程取消信号后，信号处理器看到的发送者 PID 和 `si_code` 都为 0。glibc 忽略这次信号，发起取消的线程停在 `pthread_join`，直到原题驱动超时。修复后，`tkill` 和 `tgkill` 携带发送者的进程 ID 和 `SI_TKILL`，`kill` 携带 `SI_USER`。信号在被屏蔽时保留来源，用户处理器和原始 `rt_sigtimedwait` 系统调用都能读取这些字段。[Linux 信号实现](https://github.com/torvalds/linux/blob/v6.4/kernel/signal.c)

单独修复发送者后，静态原题执行到了有清理函数的取消场景，这里的 `sleep(3)` 调用 `clock_nanosleep`。组合使用 B 的信号修复 `9bc0a75` 与 A 的时钟实现 `d91d096` 后，静态原题输出 `Pass!`。[A 的 PR #34](https://github.com/Xujunteng/OSKernel2026nailong/pull/34)

历史盘缺少 `libgcc_s.so.1`，glibc 的三个动态用例此前在加载线程清理所需的栈展开例程时中止。正式入口现从固定的 GCC 13.2.0 源码离线生成 LA LP64D 共享库。原盘存在同名库或符号链接时优先使用盘内目录项。定向验证中，`pthread_cancel` 和 `pthread_exit_cancel` 均输出 `Pass!`。[运行库来源与复现](../third_party/la-glibc-libgcc/README.md)

`pthread_cancel_points` 的静态和动态版仍有时序差异。比赛内核串口显示，第 141 行所检查的辅助线程在执行 join 的线程创建前已经退出。完整 LoongArch Linux 上，挂载 `/dev/shm`、使用同一原盘程序和项目源码构建的运行库时，两个原题都能退出 0。另一个独立用例把辅助线程已经退出作为前提，在同一 glibc 上也观察到有待处理的取消请求时，非阻塞 `pthread_join` 仍能正常返回。

| LA 原盘 libctest | `df7a75e` | 冷启动一 | 冷启动二 |
| --- | ---: | ---: | ---: |
| glibc 静态 | 88/107 | 89/107 | 89/107 |
| glibc 动态 | 90/110 | 92/110 | 92/110 |
| musl 静态 | 107/107 | 107/107 | 107/107 |
| musl 动态 | 110/110 | 110/110 | 110/110 |

以上两轮均使用 QEMU 9.2.1、同一份 LA 正式内核和原盘快照，内核 SHA-256 为 `e4b28f29f755eeb523373d5e01fa51096b4b39d2e43dbd4076f6883d295802c2`。未额外挂载 RNG 或辅助盘。
