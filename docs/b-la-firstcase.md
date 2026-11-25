# 在 LoongArch 上运行盘内 write

在 WSL 的仓库根目录执行：

```bash
make smoke-la-firstcase LA_IMAGE="$HOME/images/pre-20250615/sdcard-la.img"
```

使用 C 的 #8 固定的 LoongArch 历史镜像。脚本先检查整盘 SHA-256，再启动团队内核，QEMU 以只读方式挂载原盘。每次运行会输出独立的日志目录，其中 `serial.log` 是串口原文，`result.json` 记录源码、内核、镜像和验证结果。

## 顺着一次系统调用读代码

1. `kernel/src/la_disk.rs` 通过 QEMU 的 VirtIO PCI 块设备读扇区，复用 C 的 `os/src/disk/ext4.rs` 按路径找到 `/musl/basic/write`。`kernel/src/la_firstcase.rs` 对内核实际收到的 60,224 字节计算 SHA-256，并将同一个缓冲区交给装载器。
2. `kernel/src/la_user_elf.rs` 复用 ch5 工程的 ELF 校验和 Linux 初始栈构造。首题是自包含的 PIE，只有一个装载段，文件内偏移为 0。把该段的 10,240 字节复制到用户虚拟基址 `0x10000` 后，程序自身的第一条指令位于 `0x11000`。独立的用户栈含 `argc=1`、程序路径、环境结束标记和辅助向量。
3. `kernel/src/la_user_cpu.S` 设置用户映射、栈和异常返回地址，用 `ertn` 进入 PLV3。执行 `syscall` 时，CPU 进入内核并把先前特权级存入 `PRMD.PPLV`。汇编切换到内核栈，把这一值、异常原因和寄存器参数交给 Rust。
4. `kernel/src/la_user_cpu.rs` 从 `a7` 取得系统调用号。对 `write`（64），它检查文件描述符和用户缓冲区，将用户提供的字节写入串口，返回实际写出的长度。对 `exit` 或 `exit_group`（93、94），它记录程序传入的退出码并请求关机。验收脚本分别检查用户程序退出码、串口文本和 QEMU 进程的结束状态。

目标程序的固定摘要为 `2c8f2f4ec7c5e0d8a9889001d738d8dc745ee11e778f3b9844e3779c2c7cd846`。验收依次要求读到匹配的 ELF、系统调用来自 PLV3、用户打印首题开始行、问候语和结束行，再由 PLV3 调用退出并给出 0。默认无盘 `make smoke-la` 和磁盘首题各自构建并运行独立的内核文件。

本次范围为单核、单用户程序和该固定历史用例。LoongArch 多进程、整组用例串行运行与本届官方评测仍待验收。暂用这个单设备 PCI 启动驱动，供后续与 A、C 的平台和磁盘接口对接。
