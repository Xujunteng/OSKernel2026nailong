# 七天冲刺第 1 天：进程与系统调用

本地 B 分支从 C 的批量运行器 #17（`d4463dc`）开始。RISC-V 复用 ch5 的任务控制块、页表复制、就绪队列和上下文切换。LoongArch 扩展运行器在 PLV3 执行，协作调度最多 8 个槽，每个进程有独立的寄存器、映像和栈。第一个盘内进程由持久的内核监督者创建。两边都按实际启动关系回答 `getppid`。

- `uname` 写入 6 个独立的 65 字节字段，先校验完整的目标范围。返回的 machine 分别为 `riscv64` 和 `loongarch64`。
- fork 型 `clone(SIGCHLD)` 给子进程复制私有地址空间和寄存器。子进程收到 0，父进程收到子 PID。文件描述符槽和 cwd 独立，打开文件描述的偏移量、管道端点保留共享引用。LoongArch 批量配置给单段映像留 32 KiB，容纳原盘 clone 样本的 0x48d0 字节装载段。
- `exit` 和 `exit_group` 取退出码低八位。当前支持的进程均为单线程。`wait4` 可以按 PID 等待和回收，支持 `WNOHANG`。普通退出状态按 `code << 8` 写回，重复等待返回 `-ECHILD`；无效状态缓冲区返回 `-EFAULT` 并允许重试。资源使用统计、共享地址空间的线程及信号语义尚待实现。
- 本轮沿用 C 的单题隔离。RV 边界由现有监督者和计时器管理。LA 协作调度仍依赖宿主处理无法主动返回的无限循环。合并 A 的 #18 后应重新验证中断和阻塞唤醒。

## 同一判分器的前后对照

在 Windows/WSL2 只读挂载两张 `pre-20250615` 历史盘，使用 Rust 1.99.1、QEMU 8.2.2。每个组合实际尝试 32 个原盘用例，只有公开判分器对该项所有断言给分才计入。

| BASIC 组合 | C 的基线 | 本分支 | 新增全部断言通过的项目 |
| --- | ---: | ---: | --- |
| RISC-V musl、glibc（各自） | 15/32 | 22/32 | clone、fork、getppid、uname、wait、waitpid、yield |
| LoongArch musl、glibc（各自） | 15/32 | 23/32 | 同上，另有 pipe |

四组均保留原通过项。两架构的原盘 `waitpid` 均打印 `wstatus: 3`。此前 `exit` 的表面满分不足以验证父子关系，C 的基线中 `clone` 曾返回 ENOSYS。本次另以自编用户态程序检验父子栈隔离、真实 PID、错误回收地址可重试、非零退出状态和二次等待。

## 从干净提交复跑

判分器需要固定在 `d1bb3a3c4b27274e196a2648518525c1a304e339` 的 oscomp/autotest-for-oskernel 检出。以下为 Bash，`judge`、`rv`、`la` 指向宿主实际文件。每次使用新结果目录。

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
export CARGO_NET_OFFLINE=true
judge="$HOME/projects/b-d1-public-judge"
rv="$HOME/images/pre-20250615/sdcard-rv.img"
la="$HOME/images/pre-20250615/sdcard-la.img"
mkdir -p build
out=$(mktemp -d "$PWD/build/b-basic-XXXXXX")
python3 scripts/test_inventory.py --rv-image "$rv" --la-image "$la" --judge "$judge" --output "$out/inventory.json"
python3 scripts/run_disk_suite.py "$out/inventory.json" --group basic --judge "$judge" --timeout 90 --output "$out/run"
make smoke-disk-kernels SD_IMAGE="$rv" LA_IMAGE="$la" TIMEOUT=30
```

在 `run/result.json` 中查看每次启动的完成标记、宿主超时状态和 QEMU 退出码，以及每个用例的 `judge_result`。部分程序在系统调用失败后仍退出 0。以原程序串口和逐项断言作准。

## 下次联调

B 的优先级是磁盘 `execve`、`brk` 和匿名 `mmap/munmap`，同时与 A 接通时间调用，与 C 对照 RV 阻塞管道及 fd 继承。A #18 的抢占和计时需在双方合并候选上复验。评测副本默认入口当前仍选择两题；在 C 的全组入口接入前，扩展能力由 `run_disk_suite.py` 显式启动。本页的计数来自固定历史盘，正式分数由希冀再次评测得出。
