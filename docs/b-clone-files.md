# RV / LA 共享文件表与 close_range

## 集成顺序

工作基线是 C 的凭据分支 `9b2d7aa`。前置提交单独引入 C 的 `d6d403e`、`39c48f3`（内核及宿主测试），把 B 的 NOFILE 探针同步为 1024。已有这两项的分支只需取 B 的文件表改动，再核对探针的初始值。合并时注意保留 C 的稀疏高位块、权限和挂载逻辑。进程上下文保留 cwd、root、umask，描述符槽由任务选中的表管理。

- `FileState::select_task(tgid, tid)` 在 RV 进入 VFS 和 LA 上下文切换时选中任务。`clone_files(parent_tgid, parent_tid, child_tid, thread, share_files, share_fs)` 先选择实际调用者，普通 fork 复制其 fd 与标志，CLONE_FILES 共享同一张表。目录、根目录和 umask 单独按 CLONE_FS 共享，未设置时复制实际调用者的状态。线程组身份与 fd 表、目录状态分别管理。
- `unshare(CLONE_FILES)` 和 `close_range(..., CLOSE_RANGE_UNSHARE)` 只拆分调用者。先验证参数，再尝试分配高位块。拆表不会复制打开文件的偏移和管道端点。CLOEXEC 只改目标表中的 fd 标志。普通关闭和 dup 替换会通知同表等待者。
- `prepare_exec_files` 在替换映像之前完成可能失败的分配，`commit_exec_files` 在成功路径拆表并处理 CLOEXEC。`exit_task` 释放单个 TID，`exit_process` 回收整个线程组。最后一个表持有者退出才关闭表内描述符。POSIX 记录锁按表区分，OFD 锁按打开文件区分。
- 只覆盖现有的 SIGCHLD 进程克隆和线程克隆形式。未扩展 clone3、非组长线程 exec 或其他命名空间的 unshare。默认评测脚本和组限未改。

## 定向复验

在项目根目录使用新的输出目录。`$INVENTORY` 是原盘清单。探针使用独立合成盘。原题来自本地历史盘，不代表正式成绩。

```sh
make all
make fmt lint lint-la FEATURES=official
mkdir -p build
rustc --edition=2024 --test tests/ext4_host.rs -o build/fd-tests
build/fd-tests close_range shared_files posix_record_locks high_fd fd_table local_poll fork_inherits
for arch in rv la; do
    python3 scripts/test-b-clone-files.py --arch "$arch" --output "build/clone-files-$arch"
    python3 scripts/test-b-rlimit.py --arch "$arch" --output "build/files-rlimit-$arch"
done
python3 scripts/run_disk_suite.py "$INVENTORY" --group ltp --rv-musl-lp64d \
    --case ltp:close_range01 --case ltp:close_range02 --output build/close-single
```

单盘 02 四组合均为 11 条通过。01 在获取设备时创建 test_dev.img 返回 ENOSPC，不能据此验收共享语义。合成探针另查四类范围操作、fd 1000、拆表后的 cwd 与子进程继承、显式 unshare 及 exec。

## 双盘联调

仅在已经接入 A 的双盘驱动和 C 的块设备、tmpfs 容量支持的联调树运行。验证时使用 `725341e` 的辅助卷实现（含 `6726734`），A 的 `a406312` 和 C 的 `c94d3c6`。使用 C 的配置和凭据时保留工作区初始化时的凭据重置与设备刷回。符号链接创建保留属主设置和调用时刻。

```sh
for arch in rv la; do
    python3 scripts/test-b-close-range.py "$INVENTORY" --arch "$arch" --output "build/close-dual-$arch"
done
```

每架构新建 512 MiB 空白辅助镜像，保持主盘只读。01 由同一运行库目录中的原盘 BusyBox 安装小程序并设置 `LTP_DEV=/dev/vdb`，再 exec 原始 ELF。02 直接运行原始 ELF。未指定测试文件系统类型。两个架构的 musl 均跑 VFAT 和 tmpfs，各 8 条通过。glibc 均只检测到 tmpfs，各 4 条通过，串口提示找不到 mkfs.vfat。02 四组各 11 条通过。合计 68 条，8 次均退出 0。脚本按每题 Summary 校验，记录实际文件系统、两张盘的哈希、内核与完整串口。
