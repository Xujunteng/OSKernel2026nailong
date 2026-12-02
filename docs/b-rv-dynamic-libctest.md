# RV 动态 libctest

## musl 的装载路径

历史盘的 `/musl/entry-dynamic.exe` 在 ELF 的 `PT_INTERP` 中请求 `/lib/ld-musl-riscv64-sf.so.1`。库实际安装在 `/musl/lib`。RV 磁盘内核在易失工作区提供对应的库目录和解释器链接，分别映射主程序和解释器。内核从解释器入口开始执行，`AT_BASE` 指向解释器的装载基址，`AT_ENTRY` 和 `AT_PHDR` 指向主程序。重定位、符号查找及动态 TLS 初始化均由盘内 musl 执行。

`dlopen` 使用文件私有映射装入共享库。RV 读取指定偏移的数据并分配进程私有页，最后一个不满页的尾部补零。整页位于 EOF 后时只预留地址，允许后续用 `MAP_FIXED` 把另一段映射到那里。

原盘的 `run-static.sh` 和 `run-dynamic.sh` 有执行位，开头都是 `./runtest.exe`。BusyBox ash 收到 `ENOEXEC` 后会执行 `/proc/self/exe` 并解释该脚本。RV 记录成功装入的可执行文件，fork 继承，exec 成功后替换。对于有 `PT_INTERP` 的程序，该文件是主 ELF。

## 原盘复跑

在仓库根目录使用历史盘生成的 inventory 和固定在 `d1bb3a3c` 的公开判分器。选择一个新的输出目录。

```sh
export CARGO_NET_OFFLINE=true
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
python3 scripts/run_disk_suite.py "$INVENTORY" --judge "$JUDGE" \
  --arch rv --libc musl --original-script libctest \
  --rv-user-timeout-ms 180000 --case-timeout 210 --timeout 240 \
  --output "$OUT"
```

完整串口位于 `$OUT/rv/serial.log`，原脚本的判分位于 `$OUT/result.json` 对应组合的 `script_probe.judge_result`。对照原盘每题的 START、END 和 Pass! 可区分真实运行、失败及缺题。当前历史盘静态 107 项、动态 110 项。固定公开判分器另列静态 `crypt`、`pleval` 及动态 `crypt`，需单列为原盘缺项。

静态和动态的 `rlimit_open_files` 共用进程软上限接口，分配时由 C 在各 fd 入口执行上界。[进程资源限制接口](b-rlimit-nofile.md)

## glibc 的解释器与共享库

在 `6c289e4` 的两轮 RV 原盘冷启动中，110 个动态用例都在 exec 阶段返回 ENOENT。盘上已有 `/glibc/entry-dynamic.exe`，它的 PT_INTERP 指向 `/lib/ld-linux-riscv64-lp64d.so.1`。在同时安装 musl 和 glibc 的拆分镜像上，易失工作区现在将这个解释器链接到同名的 `/glibc/lib` 文件，并将 glibc 优先搜索的 `/lib/riscv64-linux-gnu` 链接到 `/glibc/lib`。这样两套 libc 各自加载与它匹配的库，盘上已有的 `/lib` 和已有目录项优先。

单题对照中，仅让旧内核找到解释器后，原版加载器打开了 `libm.so.6`。它请求 `mmap(0, 458896, PROT_READ | PROT_EXEC, MAP_PRIVATE | MAP_DENYWRITE, 3, 0)` 时收到 EOPNOTSUPP。内核现按 Linux 语义接受并忽略 `MAP_DENYWRITE`，继续按私有文件映射处理其余参数。原盘脚本和用户态程序均保持原样。[Linux mmap(2)](https://man7.org/linux/man-pages/man2/mmap.2.html)

定向复跑可沿用上面的命令，将 libc 改为 `--libc glibc`。第一题的成功依据是 `START entry-dynamic.exe argv` 与对应 END 之间出现原程序的 `Pass!`。整盘对照另使用 `make all` 生成的比赛内核，按默认时钟、原盘独立快照和正式入口的组时限运行。

提交 `bee5ece` 的两次正式入口冷启动均完成 RV glibc 的 110 个动态用例。每轮动态通过 80/110（上版 0/110），静态通过 79/107。两轮 musl 静态均为 107/107、动态均为 110/110。

该版 glibc 动态剩下 30 个失败，26 个在同盘 glibc 静态组也失败。首项 `clocale_mbfuncs` 从字节 0x80 起出现字符转换断言；在 Linux 上用 QEMU user 运行原盘程序和同一套 glibc 库，得到相同输出。另四项只在动态组执行，包括 `sem_init`、`tls_init`、`tls_local_exec`、`tls_get_new_dtv`，日志分别指向 futex 或 pthread_create。

## glibc 线程栈和条件变量

原盘动态 `pthread_cond` 用 `MAP_PRIVATE | MAP_ANONYMOUS | MAP_STACK` 预留 104 KiB，再用 `mprotect` 将后 100 KiB 设为读写，留下首个 4 KiB 保护页。在 `bee5ece` 上该 mmap 返回 EOPNOTSUPP。共享 mmap 现在接受 `MAP_STACK` 提示，沿用已有的映射和保护权限。只改映射时，glibc 已能创建线程，但第一条带掩码的 futex 等待返回 ENOSYS，原题随即中止。[Linux mmap(2)](https://man7.org/linux/man-pages/man2/mmap.2.html)

RV 的 `FUTEX_WAIT_BITSET` 会记录等待者的 32 位掩码，`FUTEX_WAKE_BITSET` 只唤醒掩码相交的等待者。普通等待和唤醒使用全位掩码，重排等待队列保留原掩码。带掩码的等待使用绝对时限，默认采用单调时钟，设置 `FUTEX_CLOCK_REALTIME` 时采用实时时钟。普通 `FUTEX_WAIT` 继续使用相对时限。[Linux FUTEX_WAIT_BITSET](https://man7.org/linux/man-pages/man2/FUTEX_WAIT_BITSET.2const.html)

最终内核上，原版动态 `pthread_cond` 的 7 次线程创建均成功，3 次条件等待和 3 次线程结束等待均返回 0，程序输出 `Pass!` 并退出 0。复跑掩码交集、重排、两种绝对时钟超时和错误参数专项使用以下命令。

```sh
python3 scripts/test-b-rv-sched.py --output "$PROBE_OUT"
```

定向运行完整原版 glibc 脚本，结果如下。最终版本的三个动态取消或退出用例仍报缺少 `libgcc_s.so.1`，只读盘目录扫描未找到该库。

| RV 版本 | glibc 静态 | glibc 动态 |
| --- | ---: | ---: |
| `bee5ece` | 79/107 | 80/110 |
| 仅支持线程栈映射 | 80/107 | 81/110 |
| 加入按掩码等待和唤醒 | 89/107 | 91/110 |

## RV glibc 的线程取消与退出

历史盘的 RV glibc 2.35 在线程取消和线程退出时按需打开 `libgcc_s.so.1`，由它展开调用栈并执行清理函数。基线 `a314fa8` 上，三个动态用例都打印缺库提示，随后收到 SIGABRT。在诊断盘副本中只增加与 RV64 LP64D 匹配的系统库，原版 `pthread_cancel` 和 `pthread_exit_cancel` 即可通过。

正式构建和包含 RV glibc 用例的定向构建需要 RISC-V GNU/Linux 交叉 GCC 与目标 glibc 开发头文件（Ubuntu 软件包 `gcc-riscv64-linux-gnu`、`libc6-dev-riscv64-cross`）。可通过 `RV_GLIBC_CC` 指定编译器。磁盘内核通过只读文件把运行库提供给拆分安装的 RV glibc。`/glibc/lib/libgcc_s.so.1` 与 glibc 的多架构搜索路径指向同一文件。盘内已有同名文件或符号链接时保留原目录项。可用下列命令在历史测试盘快照上启动完整跑分入口，QEMU 使用 9.2.1。

```sh
make all
qemu-system-riscv64 -machine virt -kernel kernel-rv -m 1G -nographic \
  -smp 1 -bios default -drive "file=$RV_IMAGE,if=none,format=raw,id=x0,snapshot=on" \
  -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 -no-reboot \
  -device virtio-net-device,netdev=net -netdev user,id=net -rtc base=utc
```

`pthread_cancel_points` 在补库后执行到原题第 141 行。用同一份原盘程序、解释器和 glibc 在普通 Linux 上通过 QEMU 用户态模拟复核，两个取消或退出用例退出 0，该题仍在同一行退出 1。该断言检查无需阻塞的 `pthread_join` 是否触发正在等待处理的取消请求。
