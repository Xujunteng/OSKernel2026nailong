# 第五轮共同候选复核

PR #30 将 B 从 `2b1c2cc` 到 `d660dcc` 的连续提交接到 `19815e0`。保留 A、B、C 的原始提交历史。复核范围包含 RV ch5 磁盘运行链路、LA 磁盘用户态、共享 VFS 及评测运行器。

LA 的普通文件和 socket 分配共用当前线程组的 `RLIMIT_NOFILE` 软上限。已有 fd 继续按文件表查询。RV 的 `socket`、`accept`、`accept4` 和 `openat` 共用新的打开文件分配检查，区分进程的 `EMFILE` 和系统文件表的 `ENFILE`。RV 的 `ppoll` 按 Linux 的表项数类型和调用者软上限校验输入。使用 `scripts/test-c-nofile.py --arch rv` 和 `--arch la` 可检查上限、旧 fd、管道回滚及套接字路径。RV 探针另让子进程填满共享打开文件表，核对父进程仍可用 `dup`。

## 后续任务

| 任务 | 负责人 | 验收条件 |
| --- | --- | --- |
| RV `fchmodat` 和 `fchownat` | C，B 复核 LTP | 校验 RAM inode 权限、类型和所有者，并复跑 B 交接的八个文件样本。 |
| RV `socketpair(AF_UNIX, SOCK_STREAM)` | C，A/B 联调 | 验证双向收发、阻塞唤醒和子进程的端点生命周期。 |
| hackbench 大规模进程容量 | B 负责进程与地址空间，A 复核调度，C 复核文件表和端点 | `socketpair` 可用后验证十组共 400 个工作进程实际运行、传递消息并能终止回收，随后复跑 cyclictest 带载两项。 |

## 独立复核

- A 从 PR 头提交干净检出，用两种 QEMU 9.2.1 跑离线构建、`make check`、`make validate` 和双架构网络专项。记录 RV OpenSBI 串口版本、LA 直接启动、运行退出码和 ELF 摘要。
- B 用固定历史盘和判分器复核双架构 NOFILE 与 musl libctest，再复跑 RV iozone、LA iperf、RV cyclictest 和文件 LTP 样本。将不同主机的测量值和原始日志与对应内核 SHA-256 一起保留。
- C 复核 BASIC、BusyBox、Lua 四组合以及 EXT4、VFAT、VFS、进程文件表和脚本运行器。各项以实跑结果记录，赛事平台成绩单列。
