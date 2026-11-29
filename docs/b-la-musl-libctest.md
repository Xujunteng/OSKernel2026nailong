# LoongArch musl libctest

在历史 LA 盘上，静态子脚本列出 107 个调用，动态子脚本列出 110 个调用。公开判分器另外列出静态 `crypt`、`pleval` 和动态 `crypt`。统计时分别核对每个调用的 START、END、程序输出和判分。保留判分器原有分母。

## 原盘启动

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
