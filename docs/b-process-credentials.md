# RV 和 LA 的进程凭据接口

底层实现位于 `common/linux_credentials.rs`。适用于两个架构的带盘套件。

## C 接入 VFS

- `FileState::credentials` 是本次调用线程的快照。按线程切换，不能从共享 fd 表或父进程推断。`uid` 和 `gid` 各有 `real`、`effective`、`saved`、`fs`。`groups()` 返回排序后的附加组。
- `credentials.allows(which, node.uid, node.gid, node.mode, mask)` 判断属主、属组、其他用户和 DAC 能力。传含文件类型的 mode，mask 用读 4、写 2、执行或搜索 1。`Access::Real` 用于 `access` 和普通 `faccessat`，`Access::Effective` 用于 `AT_EACCESS`，`Access::Filesystem` 用于 `open` 及常规路径查找。本轮只在 access 系列接入末级 inode。C 还需将同一身份选择贯穿每级目录搜索，并接入新文件属主、open、chmod、chown 和挂载限制。
- `credentials.capable(CAP_SYS_CHROOT)` 查询有效能力。常量为位掩码。C 的 chroot 入口还需要核对目录和搜索权限。
- `FileState::can_read_maps(pid)` 使用最新进程快照，返回 `Result<bool, isize>`。先发布进程状态，按目标 PID 检查，拒绝时由 maps 入口返回 EACCES。支持同线程组、FS 身份与目标真实/有效/保存身份匹配、dumpable、有效能力覆盖目标 permitted 集及 CAP_SYS_PTRACE。当前 main 没有 maps 文件入口，待 C 的 #54 接线。
- `/proc/<pid>/status` 的 Uid、Gid、Groups、CapInh、CapPrm、CapEff 来自目标线程组首线程。

## 生命周期和边界

每个独立套件任务以 UID/GID 0、空附加组和已实现的能力集开始。fork 和 clone 继承调用线程的值。原始凭据系统调用只更改当前线程，POSIX 线程同步由 libc 协调。普通 exec 成功后将保存和文件系统身份置为有效身份，按新身份重建能力，并设置 AT_UID、AT_EUID、AT_GID、AT_EGID 和 AT_SECURE。失败保留旧身份。进程的 dumpable 由线程组共享，有效或文件系统身份改变时重置，也用于决定是否生成 core 文件。

实现 set/get UID/GID、re/res/fs 变体、getgroups/setgroups、capget/capset 和 prctl 的 GET/SET_DUMPABLE。附加组上限为 32，超限返回 EINVAL。能力集限于代码中 SUPPORTED 的位。未实现用户命名空间、文件能力或 set-ID 可执行文件提权。只读盘缺少系统账号库，未改测试盘、脚本或提供账号特例。此接口不代表所有系统调用已完成权限检查。

参考 [Linux v6.12 身份切换](https://github.com/torvalds/linux/blob/v6.12/kernel/sys.c)、[capabilities(7)](https://man7.org/linux/man-pages/man7/capabilities.7.html)、[ptrace(2)](https://man7.org/linux/man-pages/man2/ptrace.2.html) 和 [PR_SET_DUMPABLE](https://man7.org/linux/man-pages/man2/PR_SET_DUMPABLE.2const.html)。

## 管道扩容

F_SETPIPE_SZ 扩容后超过 pipe-max-size 时需要有效的 CAP_SYS_RESOURCE。以页对齐、向上取整后的容量判断。已有大管道仍可缩小，底层内存池上限仍适用。见 [Linux v6.12 的管道实现](https://github.com/torvalds/linux/blob/v6.12/fs/pipe.c#L1251-L1288) 和 [LTP fcntl37](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/fcntl/fcntl37.c)。

## 复验

```sh
make all
make fmt lint lint-la FEATURES=official
make test-elf
python3 -m unittest discover -s tests -p test_ext4.py
python3 scripts/test-b-credentials.py --arch rv --output build/credentials-rv
python3 scripts/test-b-credentials.py --arch la --output build/credentials-la
```

探针使用独立合成只读盘，每个输出目录需为新路径。检查退出码、身份切换与拒绝、线程隔离、fork 继承、exec 成败、辅助向量、组列表、能力、dumpable、status 和 access 两种身份。历史盘的定向 LTP 另行统计，不能换算成正式成绩。
