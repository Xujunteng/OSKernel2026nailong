# B：RV 进程侧 RLIMIT_NOFILE

2026-11-29，基于 `df65606`（包含 C round4 `34241b1` 及 B 的 LA shebang 修复）。本轮范围是 RV `disk-suite` 的资源限制状态和 Linux syscall ABI；LA 的资源限制与 C 的 fd 分配检查不在本轮实现范围内。

## 给 C 的接口

```rust
crate::task::disk_suite::rlimit::nofile_soft_limit() -> usize
```

在当前用户进程上下文中读取，返回**新分配 fd 编号的排他上界**。例如 42 允许新分配 0 到 41，0 也是合法限制。接口只短暂借用资源状态，不调度、不访问用户内存。不要在没有当前任务的启动初始化阶段调用。

- 初始 soft/hard 均取现有 VFS `MAX_FDS`（128）；仅导出该常量，未改分配逻辑。
- 资源状态由进程拥有。同组线程共享 `Arc`；fork 复制当前值，随后父子修改互不影响；成功或失败的 exec 均保留限制。
- 支持 getrlimit(163)、setrlimit(164)、prlimit64(261)，资源编号 7。prlimit64 可读写当前进程，也可操作本轮进程族中存在的 PID/TID。
- 保留既有无 `CAP_SYS_RESOURCE` 的权限模型：soft 大于 hard 返回 EINVAL，提升 hard 返回 EPERM；无效用户地址返回 EFAULT，不存在的 PID 返回 ESRCH。
- prlimit64 的 new/old 指针可以重合；有效新值先安装，旧值写回失败仍保留新设置。STACK 与 NOFILE 分别保存，互不覆盖。

C 需在 `openat`、`dup`、`fcntl(F_DUPFD*)`、`pipe2`、socket、accept 等实际分配路径读取并执行此上界，并验证 EMFILE、目标 fd 边界、close 后重用及 pipe 失败回滚。降低限制不关闭已有 fd；已有高位 fd 的读写/关闭不应被拒绝。共享 VFS 可从 RV 适配层传入或增加对应的 User 接口，避免共享代码直接依赖 RV 任务模块。

## 真实验证与复现

独立用户态探针在合成只读 EXT4 镜像运行，覆盖 ABI、错误边界、fork 双向独立、跨 PID/TID 读写、线程双向共享、exec 保留及 STACK 回归。它不是比赛测例，不计入比赛通过数。

```sh
export PATH=/home/osdev/.cargo/bin:$PATH
export CARGO_NET_OFFLINE=true
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
python3 scripts/test-b-rlimit.py --output /path/to/new-evidence/probe
```

脚本仅构建一次候选内核，执行两次冷启动；`result.json` 包含命令、源码身份、镜像/ELF/内核摘要、逐轮检查与完整串口位置。

本轮独立探针两次冷启动全部通过；`make check` 与带 `disk-suite` 特性的 Clippy 均通过。基线 `df65606` 的原盘静态 107 项已重新执行，实际通过 104 项；候选提交的两轮逐题对照另保存完整 JSON 和串口证据。

历史原盘精确命令是 `/musl` 下的 `./runtest.exe -w entry-static.exe rlimit_open_files`。运行器直接调用原程序和原参数，原盘和判分器保持不变：

```sh
python3 scripts/run_disk_suite.py /path/to/inventory.json \
  --judge /path/to/autotest-for-oskernel --arch rv --libc musl \
  --group libctest --case 'entry-static.exe rlimit_open_files' \
  --rv-user-timeout-ms 3000 --timeout 45 --output /path/to/new-evidence/original
```

基线原程序在设置/读回时返回 ENOSYS，并报告 fd=127 超过限制 42。接上进程侧后，设置和读回错误消失，仍报告 fd=127：这是 C 分配检查尚未接入的明确边界，**本轮不能声称 rlimit_open_files 已通过**。完整静态组和工程回归结果由对应提交的本地证据记录，不混用旧 B 分支分数。

ABI 行为对照 [Linux v6.12 kernel/sys.c](https://github.com/torvalds/linux/blob/v6.12/kernel/sys.c) 与 [资源编号定义](https://github.com/torvalds/linux/blob/v6.12/include/uapi/asm-generic/resource.h)，未复制其实现。新增探针及适配采用 GPL-3.0-only，无新增依赖。

## LA 进程侧接入

RV 与 LA 的 64 位系统调用共用 `common/linux_rlimit.rs`。LA 调度器按线程组找到进程保存的限制。fork 复制父进程的值，线程读写同一份限制，exec 沿用当前进程的限制。C 可在 LA 调度器调用共享 VFS 之前读取 `tasks.current_limits().nofile.soft`，将上界作为参数传入。RV 继续使用上文的 `nofile_soft_limit()`。两边均在每次分配时取值。

分配新 fd 时，`openat`、`dup`、`socket`、`accept/accept4` 在上界内找空位，空间用尽返回 EMFILE。`dup3` 的目标编号达到上界返回 EBADF。`fcntl(F_DUPFD/F_DUPFD_CLOEXEC)` 的起始编号达到上界返回 EINVAL，合法区间内无空位返回 EMFILE。`pipe2` 两端都须低于上界，失败应回滚两端。close 后低位编号可重新分配，降低上界后仍应允许操作已有高位 fd。

运行 `python3 scripts/test-b-rlimit.py --arch la --output "$OUT"` 可单独验证 LA 进程所有权和系统调用，`--arch rv` 验证 RV。
