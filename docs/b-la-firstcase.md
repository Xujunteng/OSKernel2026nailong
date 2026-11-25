# 在 LoongArch 上运行盘内 write 和 getpid

在 WSL 的仓库根目录执行：

```bash
make smoke-la-firstcase LA_IMAGE="$HOME/images/pre-20250615/sdcard-la.img"
```

使用 C 的 #8 固定的 LoongArch 历史镜像。脚本先检查整盘 SHA-256，再启动团队内核，QEMU 以只读方式挂载原盘。每次运行会输出独立的日志目录，其中 `serial.log` 是串口原文，`result.json` 记录源码、内核、镜像和验证结果。

## 顺着一次系统调用读代码

1. `kernel/src/la_disk.rs` 通过 QEMU 的 VirtIO PCI 块设备读扇区，复用 C 的 `os/src/disk/ext4.rs` 按路径找到 `/musl/basic/write`。`kernel/src/la_firstcase.rs` 对内核实际收到的 60,224 字节计算 SHA-256，并将同一个缓冲区交给装载器。
2. `kernel/src/la_user_elf.rs` 复用 ch5 工程的 ELF 校验和 Linux 初始栈构造。首题是自包含的 PIE，只有一个装载段，文件内偏移为 0。把该段的 10,240 字节复制到用户虚拟基址 `0x10000` 后，程序自身的第一条指令位于 `0x11000`。独立的用户栈含 `argc=1`、程序路径、环境结束标记和辅助向量。
3. `kernel/src/la_user_cpu.S` 设置用户映射、栈和异常返回地址，用 `ertn` 进入 PLV3。执行 `syscall` 时，CPU 进入内核并把先前特权级存入 `PRMD.PPLV`。汇编切换到内核栈，把这一值、异常原因和寄存器参数交给 Rust。
4. `kernel/src/la_user_cpu.rs` 从 `a7` 取得系统调用号。对 `write`（64），它检查文件描述符和用户缓冲区，将用户提供的字节写入串口，返回实际写出的长度。对 `exit` 或 `exit_group`（93、94），它取出程序传入的退出码，恢复内核栈并返回给运行循环。循环记录退出码，运行完选定的程序后请求关机。验收脚本分别检查用户程序退出码、串口文本和 QEMU 进程的结束状态。

目标程序的固定摘要为 `2c8f2f4ec7c5e0d8a9889001d738d8dc745ee11e778f3b9844e3779c2c7cd846`。验收依次要求读到匹配的 ELF、系统调用来自 PLV3、用户打印首题开始行、问候语和结束行，再由 PLV3 调用退出并给出 0。默认无盘 `make smoke-la` 和磁盘首题各自构建并运行独立的内核文件。

## 在同一次开机中串行复跑两题

```bash
make smoke-la-two-cases LA_IMAGE="$HOME/images/pre-20250615/sdcard-la.img"
```

第二题选用同一张盘中的 `/musl/basic/getpid`。盘内 `run-all.sh` 列出了这两个测试；本次选定执行顺序为 `write → getpid`。`getpid` 使用已有的 ELF 布局，系统调用返回内核为当前程序分配的 PID。用户程序打印这个返回值，可用来核对第二次装载和用户态执行。`exit`、`yield` 两个备选测试还用到了创建、等待子进程的接口。

内核只挂载一次 EXT4。收到第一个程序的退出码后，运行循环才按第二条路径读盘，检查 ELF 大小与摘要，重新填充用户映像、初始栈及 `argv[0]`。两个程序可以复用同一虚拟入口和栈地址。各自的盘内路径、内容摘要和 PID 用于识别本次运行的是哪个程序。

| 程序 | 文件大小 | 分配的 PID | 用户态输出节选 | 实测退出码 |
| --- | ---: | ---: | --- | ---: |
| `/musl/basic/write` | 60,224 | 1 | `Hello operating system contest.` | 0 |
| `/musl/basic/getpid` | 60,064 | 2 | `getpid success.`、`pid = 2` | 0 |

`build/la-two-cases-*/serial.log` 提供完整执行顺序。`result.json` 的 `cases` 数组按顺序记录从串口解析出的程序身份、PID 和退出码。验收还要求第二次回收后出现关机标记且 QEMU 正常退出。整组程序自动发现、并发调度及正式赛事成绩仍待验收。
