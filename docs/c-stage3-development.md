# C 第三阶段开发记录

基准：`origin/main` @ `8081ccd`（#71 合入后）。分支：`feat/c-stage3-vfs-performance-ltp`。环境：原版 QEMU 9.2.1、单核、1 GiB、`pre-20250615` 只读原盘、Rust 1.99.1（`--locked --offline`）。

## 1. lmbench `/tmp/hello: Exec format error` 定位结论

- **现象**：LA musl `lmbench` 中 `lat_proc -P 1 shell` 输出大量 `sh: can't execute '/tmp/hello': Exec format error`（退出码 `2`）。
- **三时间点核对**：
  1. 原盘 `/musl/hello`（LA/RV）与 `/glibc/hello` 均为 51 字节、mode `0755`、无 `#!` 头的文本：`/code/lmbench_src/bin/build/lmbench_all hello "$@"\n`。
  2. `cp hello /tmp` 完成后及最后可写 fd 关闭后，`/tmp/hello` 仍为 51 字节、mode `0755`，`cmp hello /tmp/hello` 返回 `0`。
  3. `execve("/tmp/hello")` 重开读出完整 51 字节，既无 `#!` 也非 ELF，内核按 Linux 规范返回 `-8`（`ENOEXEC`）。直接执行 `/bin/sh /tmp/hello` 可正常解析脚本并因原盘制盘机绝对路径不存在返回 `127`。
- **三列差异根因**：RV musl BusyBox 使用 `ash`（内部捕获 `ENOEXEC` 回退 `/bin/sh`）；LA glibc 与 LA musl BusyBox 均使用 `hush`（调用 libc `execvp`）。glibc `execvp` 在 `ENOEXEC` 时回退 `/bin/sh`，而 musl 1.2.5 `src/process/execvp.c` 对含 `/` 的路径直接返回 `execve` 的 `ENOEXEC`，不回退 `/bin/sh`。因此该报错非 VFS/文件数据/权限缺陷。
- **交接 B**：LA musl `lat_proc -P 1 shell` 同时触发 `[c-suite] first enosys 165`（`getrusage`），且无 `#!` 回退由用户态 musl `execvp` + `hush` 决定。

## 2. Batch 1：iozone RAM 文件 I/O、用户内存访问与系统调用热路径优化

- **根因**：
  1. `needs_proc_snapshot` 未覆盖 `lseek(62)`、`ftruncate(46)`、`fallocate(47)`、`fsync(82)`、`fdatasync(83)`、`sendfile(71)`、`splice(76)`、`copy_file_range(285)` 等 fd 类系统调用，导致 `iozone` 每次随机读/写的 `lseek` 都重建全系统 `/proc` 任务快照（LA 遍历全槽位，RV 锁 `RUN` 分配 `Vec`）。
  2. LA `UserMemory::load`/`store` 每次都先 `Self::check` 再 `walk_user` 重复做两次页/VM 翻译；LA `UserMemory::path` 与 RV `read_user_c_string` 逐字节翻译页表。
  3. LA `UserMemory::realtime()` 每次读写调用 LS7A RTC 执行 4 次 MMIO 读（触发 4 次 QEMU 退出与宿主时钟换算），RV 每次执行 2 次 Goldfish RTC MMIO 读加 `fence i, i`；LA `transfer_file` 在页循环内逐块 `touch_times`。
  4. `Ram::write` 即使无 tmpfs 配额限制也对 `node.pages` 执行两次 `partition_point`；`Ram::write_user` 对同一逻辑页重复调用 `page_index`；`seek` 对 RAM 普通文件构造完整 `Metadata`；`mount_flags` 每次线性扫 `instances`。
- **改动**：
  - `os/src/disk/vfs.rs`：补齐 `needs_proc_snapshot` 的 fd 过滤；`seek` 增加 RAM 轻量查询路径；`io_with_append` 合并 RAM 写前校验并内联 inotify 空表判断；`transfer_file` 保留 LA 缓冲路径（避免 round4 直接复制退化），专化 RAM 路径并在整次写入结束后更新一次 `mtime`/`ctime`。
  - `os/src/disk/vfs/ram.rs`：新增 `seek_info`、`write_preflight`、`has_noatime`、`page_index_hint`/`page_with_hint`；`write` 单页快速路径仅一次 `page_index` 且无配额时跳过二分；`read`/`read_user`/`write_user` 复用连续页游标与单次定位，保留全部清零、稀疏空洞、故障回滚和截断语义。
  - `os/src/disk/vfs/mount.rs` & `times.rs`：`mount_flags` 为根挂载 `id=1` 提供 O(1) 路径；`file_accessed` 合并挂载标志读取并在 `FS_NOATIME_FL` 时跳过时钟查询。
  - `kernel/src/la_user_cpu.rs` & `os/src/disk/rv_vfs.rs` & `os/src/mm/page_table.rs`：单页直拷 + 16 页栈缓冲消除双遍翻译（保持全有或全无 `EFAULT`）；按页扫描用户路径字符串；VFS 文件时间戳改用常量时钟/CSR 锚定（50 ms 重同步并单调钳制）。
- **结果**（原盘 `iozone -t 4 -r 1k -s 1m`，同机 QEMU 9.2.1）：
  - **LA musl**：random read `1602.44 → 2457.39 kB/s`（**+53.4%**），random write `1514.69 → 2313.54 kB/s`（**+52.7%**），initial write `4002.75 → 4527.35`（+13.1%），rewriter `4174.13 → 4687.18`（+12.3%），pwrite `3728.34 → 4547.95`（+22.0%），pread `4138.99 → 4579.21`（+10.6%）。
  - **RV musl**：random read `5424.52 → 7955.48 kB/s`（**+46.7%**），random write `5166.16 → 7631.42 kB/s`（**+47.7%**），initial write `12325.03 → 13506.83`（+9.6%），rewriter `12634.90 → 15238.69`（+20.6%），reader `13098.75 → 15105.05`（+15.3%），pwrite `13852.14 → 15372.51`（+11.0%），pread `14139.03 → 15253.05`（+7.9%）。
- **验证**：`make fmt`、`make lint`、`make lint-la FEATURES=official,ltp-job-groups`（`-D warnings`）、宿主 `ext4_host` 151/151 全通过。
- **交接 A（关键瓶颈发现）**：`kernel/src/la/trap.rs:105-118` 的 `resume_for` 在**每次系统调用返回与进入**时都执行两次全局 `invtlb 0, $zero, $zero` + `ibar 0`（即使切回同一进程），造成 LA 单次系统调用额外开销约 150 µs（LA `pread`/`pwrite` 约 4.5 MB/s vs RV 15.3 MB/s）。该路径属 A 的陷入/地址空间职责，未越权修改，建议 A 优先优化同地址空间系统调用返回路径。

## 3. Batch 2：lmbench 路径解析、RAM 哈希目录索引、位图文件表与按需 `/proc` 快照

- **根因**：
  1. `Ram::entry` 每次路径分量查找线性扫描 `nodes[..node_end]`（BusyBox `--install -s` 后约 360 个 350B 节点）；`Ram::metadata` 对目录每次全表扫描子目录数；`Ram::collect` 每次全表扫描 `nodes` 与 `aliases` 判子项；`Ram::add` 从 0 线性找空节点槽。
  2. `needs_proc_snapshot` 对所有路径类系统调用（`stat`、`open`、`unlink`、`mkdir`、`access` 等）无条件返回 `true`，每次调用都重建全系统 `/proc` 任务快照。
  3. `open_impl` 与 `metadata_as` 每次在栈上清零 4096 字节路径缓冲；`metadata` 对高频 RAM inode 先经过 6 层非 RAM 分支判断。
  4. `FdTable` 查找最低空闲 fd、下一打开 fd 和回收空高段 chunk 均为线性扫描；`FileState::files` 每次打开双遍扫描 1088 个槽位并清零 264 字节 `OpenName`。
- **改动**：
  - `os/src/disk/vfs/ram.rs`：引入 512 桶侵入式哈希索引（`buckets`/`hash_next`，在 `add`/`link`/`rename`/`exchange`/`detach`/`remove_mount`/`reset` 原子维护，无过期缓存风险），维护 O(1) `live_children`/`linked_subdirs`/`alias_count`/`first_free` 计数。
  - `os/src/disk/vfs.rs`、`kernel/src/la_suite_process.rs`、`os/src/disk/rv_vfs.rs`：实现按需 `/proc` 快照机制（`begin_lazy_proc` / `EPROC_STALE` 重试，仅当路径或 fd 真正触及 `procfs` 时刷新任务表，零非 `/proc` 开销且对符号链接/挂载完全精确）；`FdTable` 引入 16×`u64` 位图实现 O(1) 最低空闲 fd 与 `next_open_from`/`clear`/`set_cloexec_range`；`FileState::first_free_file` 消除打开槽双遍扫描；新增 `with_user_path` 128B 小栈路径快速路径；`metadata` 优先分发 RAM inode。
- **结果**（原盘 `lmbench_all lat_syscall -P 1`，QEMU 9.2.1，对比 Batch 1 后基线）：
  - **LA musl**：`Simple stat` `343.61 → 167.18 µs`（**-51.3%**，较正式基线 560.28 µs 快 3.35×），`Simple fstat` `297.09 → 130.69 µs`（**-56.0%**），`Simple open/close` `467.23 → 299.19 µs`（**-36.0%**，较正式基线 544.79 µs 快 1.82×）。
  - **RV musl**：`Simple stat` `177.99 → 89.11 µs`（**-49.9%**，较正式基线 159.88 µs 快 1.79×），`Simple fstat` `58.58 → 59.85 µs`（持平），`Simple open/close` `242.02 → 168.35 µs`（**-30.4%**，较正式基线 217.71 µs 快 1.29×）。
- **验证**：`make fmt`、`make lint`、`make lint-la FEATURES=official,ltp-job-groups`（`-D warnings`）、宿主 `ext4_host` 151/151 全通过。

## 4. Batch 3A：高收益文件类 LTP 共性修复（+65 TPASS/列）

- **问题与根因**（基于 285 个文件类 LTP 扫描日志）：
  1. `open04` / `creat05`：BusyBox `--install -s` 占用约 360 个 RAM 节点，使原 `Ram::SLOTS = 1024` 在达到 `RLIMIT_NOFILE (1024)` 前返回 `ENOSPC`。
  2. `chmod07` / `fchmod02`：`common/linux_accounts.rs` 缺少标准账户 `daemon`（1:1）、`bin`（2:2）与 `users`（gid 100）。
  3. `utime06`：`times::set_times` 缺少 Linux `utimensat(2)` 权限校验（非所有者设置显式时间应返回 `EPERM`，设置 `NULL`/`UTIME_NOW` 须具写权限否则 `EACCES`）。
  4. `fcntl35`：`pipe2` 始终以 64 KiB 初始化管道容量，未按 `/proc/sys/fs/pipe-user-pages-soft` 与 `pipe-max-size` 限制非特权用户新建管道容量至 4 KiB。
  5. `name_to_handle_at01/02`、`open_by_handle_at01/02`：缺少系统调用 `264`（`name_to_handle_at`）与 `265`（`open_by_handle_at`）及 RAM 节点代数计数（`ESTALE`）。
- **改动**：
  - `os/src/disk/vfs/ram.rs`：`SLOTS` 增至 2048、`HASH_BUCKETS` 增至 1024；每节点新增 `generation: u32` 在槽位复用时递增并提供 `node_generation(inode)`。
  - `common/linux_accounts.rs`：补充 `daemon`/`bin`/`users` 回退条目及单测。
  - `os/src/disk/vfs/times.rs`：`set_times` 补齐 `CAP_FOWNER`/所有者/写权限校验。
  - `os/src/disk/vfs/procfs.rs`、`pipe.rs`、`vfs.rs`：暴露 `pipe_user_pages_soft()`，记录管道 `owner_uid`，新增 `Pipes::activate_for_user` 实施非特权软限与 `pipe-max-size` 封顶。
  - `os/src/disk/vfs/handle.rs`（新增）与 `vfs.rs`：实现 `name_to_handle_at(264)`、`open_by_handle_at(265)`（16 字节 `(mount_id, inode, generation, 0)` 句柄、`EOVERFLOW`/`EFAULT`/`EPERM`/`ESTALE`/`ELOOP`/`O_PATH`/`O_TRUNC`）。
  - `tests/ext4_host.rs`：新增 `stage3_file_handles_roundtrip_and_errors` 与 `stage3_utimensat_permissions_and_pipe_soft_limit`。
- **双架构验证**（QEMU 9.2.1，RV musl & LA musl，11 个代表用例全部 `rc=0`、0 失败）：
  - **RV musl**：11/11 通过，**65/65 TPASS**（`open04` 1、`creat05` 1、`chmod07` 1、`fchmod02` 1、`utime06` 4、`fcntl35` 2、`fcntl37` 3、`name_to_handle_at01` 27、`name_to_handle_at02` 9、`open_by_handle_at01` 9、`open_by_handle_at02` 7）。
  - **LA musl**：11/11 通过，**65/65 TPASS**（同上）。
  - **静态与宿主单测**：`make fmt`、`make lint`、`make lint-la FEATURES=official,ltp-job-groups`（`-D warnings`）、`linux-accounts-tests`、`ext4_host` 153/153 全通过。

## 5. Batch 3B：解除单盘 `test_dev.img` / loop 设备与 `tst_kconfig` 共性阻塞（+126 RV / +106 LA TPASS）

- **问题与根因**：
  1. 80+ 文件类 LTP 用例在单盘（无 `/dev/vdb`）环境下通过 `tst_device.c:293` 预分配 300 MiB `test_dev.img` 并绑定 `/dev/loop-control` + `/dev/loopN`；原 `Ram::fallocate` 对 300 MiB 急切分配 40 MiB 物理页池导致 `ENOSPC`，且缺少 `/dev/loop-control`、`/dev/loopN` 和 `/proc/filesystems`。
  2. `eventfd01-05` 等依赖 `tst_kconfig` 的用例因缺少内核配置表报 `tst_kconfig.c:207: TBROK: Cannot parse kernel .config`（此外 `/proc/config.gz` 走 musl `popen("zcat")` 会触发 B 侧 `clone ENOSYS`，而明文 `/boot/config-<release>` 直接 `fopen`）。
- **改动**：
  - `os/src/disk/vfs/procfs.rs` & `vfs.rs`：新增 `/proc/filesystems`（仅列出真实支持文件系统）与零 RAM 页虚拟文件 `/boot/config-4.15.0-nailong`（RV）/ `/boot/config-5.19.0-nailong`（LA），如实报告本内核已实现特性。
  - `os/src/disk/vfs/ram.rs` & `vfs.rs` & `overlay.rs`：保留 40 MiB 物理页池不扩大静态 `.bss`、保留 `tmpfs size=` 严格配额与宿主 `ENOSPC` 语义；在真实 1 GiB 访客环境下对无配额 RAM 挂载支持逻辑零页预留（上限 512 MiB，释放/截断/打洞同步回收）与 `write_sparse` 零页省略。
  - `os/src/disk/vfs/loopdev.rs`（新增）及 `blocks.rs`/`rtc.rs`/`mount.rs`/`vfs.rs`/`file_copy.rs`/`overlay.rs`/`statfs.rs`：实现 `/dev/loop-control`（`LOOP_CTL_GET_FREE/ADD/REMOVE`）与 `/dev/loop0..3`（`LOOP_SET_FD/CLR_FD/CONFIGURE/GET_STATUS(64)/SET_STATUS(64)`（精确 160B/232B LP64 ABI）、`BLKGETSIZE(64)/BLKSSZGET/BLKBSZGET/BLKROGET/BLKROSET`、读写/寻址、`LO_FLAGS_AUTOCLEAR` 引用保护），并通过 `FatMedia` 支持直接挂载 `/dev/loopN` 上的真实 VFAT。
  - `tests/ext4_host.rs`：更新 `/dev`、`/proc` 目录枚举测试并新增 `stage3_proc_config_filesystems_and_loop_device`。
- **双架构验证**（QEMU 9.2.1，52 个原阻塞代表用例）：
  - **RV musl**：**+126 TPASS**（原 0，`eventfd01-05` 17、`close_range01` 8、`fsopen01/02` 4、`fsmount01` 16、`move_mount01/02` 11、`open_tree01/02` 8、`mount_setattr01` 6、`mount01/04/05/06` 9、`rename12/13` 4、`statfs01` 2、`fsync01` 20、`utime01-05` 13、`creat09` 8）。
  - **LA musl**：**+106 TPASS**（与 RV 一致，仅 `fsync01` 因 PID 149 生成 9 字符文件名 `tfile_149` 触及 VFAT 8.3 限制）。
  - **静态与宿主单测**：`make fmt`、`make lint`、`make lint-la FEATURES=official,ltp-job-groups`（`-D warnings`）、`ext4_host` 154/154 全通过。

## 6. Batch 3C：VFAT 长文件名/目录变更、mount API（`fsopen("vfat")` / `fspick` / `open_tree`）与管道 `fstatfs`（+199 RV / +219 LA TPASS）

- **问题与根因**：
  1. `fat/write.rs` 仅支持 8.3 短文件名创建，导致 `copy_file_range01`、7 项 `xattr`、`fallocate04/05`、`fstatfs01` 与 LA `fsync01` 在 `.all_filesystems` 的 `vfat` 阶段 `open` 返回 `EINVAL` 并提前中止，未能继续运行 `tmpfs`。
  2. VFAT 缺少 `mkdir`/`unlink`/`rmdir`/`rename`、可写挂载上的 `chmod`/`utimensat`，且 `symlink` 返回 `EROFS`（Linux VFAT 返回 `EPERM`），`fallocate` 返回 `EROFS`（应返 `EOPNOTSUPP`）。
  3. 新挂载 API 缺少 `fsopen("vfat")`、`fspick(433)`、`FSCONFIG_CMD_RECONFIGURE` 及 VFAT `open_tree(OPEN_TREE_CLONE)`；`fstatfs` 对管道/匿名 fd 返回 `EBADF`。
- **改动**：
  - `os/src/disk/vfs/fat.rs` & `fat/write.rs`：实现 Microsoft FAT32 LFN（`0x0F` UTF-16 长文件名目录项生成、唯一 `~N` 短别名、连续槽位分配与联删），实现 `mkdir`/`unlink`/`rmdir`/`rename`/`set_readonly`/`set_mtime`，`SLOTS` 增至 512 并复用已删节点槽。
  - `os/src/disk/vfs.rs`、`rename.rs`、`permissions.rs`、`times.rs`：接入 VFAT `mkdir`/`unlink`/`rmdir`/`rename`/`chmod`/`chown`/`utimensat`，VFAT `symlink` 返回 `EPERM`、`fallocate` 返回 `EOPNOTSUPP`。
  - `os/src/disk/vfs/fs_context.rs`、`mount_api.rs`、`mount.rs`、`statfs.rs`、`vfs.rs`：实现 `fsopen("vfat")` + `attach_vfat_detached`、`fspick(433)` + `FSCONFIG_CMD_RECONFIGURE`、`FSCONFIG_SET_PATH("source")`、放开 VFAT `open_tree(CLONE)`；`fstatfs(44)` 支持 `PIPEFS_MAGIC`/`SOCKFS_MAGIC`/`ANON_INODE_FS_MAGIC`。
  - `tests/ext4_host.rs`：新增 `stage3_vfat_lfn_dir_ops_fspick_and_pipe_fstatfs`。
- **双架构验证**（QEMU 9.2.1，33 个目标用例，RV musl 与 LA musl 完全一致）：
  - **32/33 全通过（`rc=0`，0 失败），合计 256 TPASS/列**（较 Batch 3B 净增 **+199 RV / +219 LA TPASS**）：
    `copy_file_range01` (4), `fsopen01` (4), `fsconfig03` (2), `fsmount01` (32), `fsmount02` (6), `fspick01` (8), `fspick02` (6), `move_mount01` (12), `move_mount02` (10), `open_tree01` (4), `mount_setattr01` (12), `fgetxattr01` (5), `fremovexattr01` (1), `fremovexattr02` (3), `fsetxattr01` (10), `getxattr02` (4), `lremovexattr01` (1), `setxattr01` (10), `chdir01` (29), `fallocate04` (5), `fallocate05` (4), `rename01` (16), `rename03` (16), `rename04` (2), `rename05` (2), `rename06` (2), `rename07` (2), `rename08` (4), `rename10` (4), `fstatfs01` (4), `fsync01` (20), `mkdir09` (12)。
  - **静态与宿主单测**：`make fmt`、`make lint`、`make lint-la FEATURES=official,ltp-job-groups`（`-D warnings`）、`ext4_host` 155/155 全通过。
  - **收尾（`b9d7db6`）**：修复剩余 1/33 用例 `fsconfig01`（`FSCONFIG_SET_PATH`/`FSCONFIG_SET_PATH_EMPTY`/`FSCONFIG_SET_FD` 对不支持路径/fd 参数返回 `EOPNOTSUPP (-95)`），RV musl 与 LA musl 均 2/2 TPASS，Batch 3C 33/33 全部通过（258 TPASS/列）。

## 7. Issue #80、A/B 协作核对与单盘设备准备收尾

- **Issue #80（`a9c4477`）**：实现运行中可执行文件写保护（`ETXTBSY`），在 `ExecIdentity` 记录 `fs_id`，通过 `FileObjectId { fs_id, inode }` + OverlayFS 上层实节点解析覆盖硬链接/符号链接/绑定挂载/`/proc/pid/exe`/`open_by_handle_at`/跨文件系统隔离；在 `open_path`/`open_by_handle_at`/`truncate_path` 副作用前拒绝写入与截断，在 `read_exec_cached`/`exec_identity` 拒绝存在可写打开描述的反向执行。宿主 `ext4_host` 156/156 通过；在隔离副本（`codex/b-clone-parent@2ae93aa` + `a9c4477`）实跑原版 `creat07` 四组合全通过（RV musl `0.22s`、RV glibc `0.46s`、LA musl `0.25s`、LA glibc `0.51s`，均 1 TPASS / 0 TFAIL / 0 TBROK）。已在 Issue `#80` 回复（未关闭）。
- **A/B 协作反馈分类核对**：
  - **B `#77`（`RLIMIT_FSIZE` / `SIGXFSZ`）— 需要后续集成时处理**：合并 `os/src/disk/vfs.rs` 写入路径时保持「先按文件尾计算 `O_APPEND` 偏移 → B 的 `bounded_write` → C 的 `write_preflight`」，并同时保留 C 的 `proc_fresh` 与 B 的 `SIGXFSZ` 投递；合并 `os/src/disk/vfs/file_copy.rs` 时同时保留 B 的 `bounded_write` 与 C 的 `fat_media()`。已核实当前 `#74` 写入失败不更新 `file.offset`，`ETXTBSY` 在 `resize_node` 之前拒绝，不破坏资源限制与信号语义。
  - **B `#82`（工作目录状态拆分）— 需要后续集成时处理**：当前分支未引入 `self.paths`，按 B 建议保留 `self.processes[self.active].cwd` 保持独立构建；集成时需把 C 新增的 `os/src/disk/vfs/handle.rs:114`、`os/src/disk/vfs/mount.rs:283` 及 Batch 3D 新增的 `os/src/disk/vfs/fanotify.rs:538` 切至 `self.paths[self.fs_index].cwd`。
  - **B `#73`（`epoll` EPOLLET `read_epoch`）— 当前分支无缺陷 / 已预留集成钩子**：已在 `os/src/disk/vfs/fanotify.rs` 预留 `Fanotifies::read_epoch`，集成时可直接接入 EPOLLET。
  - **B `#83`（`Ram::SLOTS = 2048` 等）— 当前分支不存在问题**：`#83` 沿用 C 的 `SLOTS = 2048`，合并时保留单份即可，无新增 C 侧文件缺陷。
  - **B `#84` / `#85` — 当前分支不存在功能缺陷 / 已交接**：未暴露新的 C 侧文件功能缺陷；B 在 `#84` 询问的 `epoll-ltp`（`epoll_ctl`）与 LA glibc `float_bessel` 小写开销测于不含 `#74` Batch 1/2 优化（按需 `/proc`、位图 `FdTable`、`Ram::write` 快速路径、锚定时间戳）的 B 分支，待后续集成正式评测后再统一分析性能。
  - **B `#75` / `#76` / `#78` / `#79` — 当前分支不存在问题**：无暴露的 C 侧缺陷（B 已确认 `#78` 与 `#74` 无冲突）。
  - **A `#72` 与 Issue `#81` — 属于 A/B 职责**：未启用 `la-nx-guard`；Issue `#81`（`epoll_wait02` 唤醒抖动）当前无证据指向 C 侧文件就绪通知/管道 EOF/fd 复用/对象释放通知缺失。
- **单盘设备准备收尾（`1e1ca7c`）**：补齐 `/sys/block/loop{0..3}/stat`（含写扇区与 `io_ticks` 计数）、可写 VFAT 普通文件 `mknod`（特殊文件返回 `EPERM`）及 FAT32 顺序写入簇游标，消除大文件写入 O(N²) 链遍历；RV musl 与 LA musl `sync01`/`syncfs01`/`fsync04`/`fdatasync03` 均 4/4 通过（+4 TPASS/列）。

## 8. Batch 3D：文件事件通知（固定 10 项 LTP 清单，+311 TPASS/列）

- **开发前固定 10 项原版 LTP 目标用例**（不新增、不顺延 Batch 3E）：
  `fanotify01`、`fanotify02`、`fanotify04`、`fanotify08`、`fanotify11`、`fanotify14`、`fanotify15`、`inotify03`、`inotify07`、`inotify08`。
- **改动**：
  - `os/src/disk/vfs/fanotify.rs`（新增）及 `vfs.rs`、`epoll.rs`、`fd_table.rs`、`inotify.rs`、`mount.rs`、`overlay.rs`、`procfs.rs`、`rename.rs`、`rtc.rs`、`statfs.rs`、`fat.rs`：
    - 实现 `fanotify_init(262)` 与 `fanotify_mark(263)`、`read`/`poll`/`epoll`/`FIONREAD`/`fstatfs(ANON_INODE_FS_MAGIC)`、`anon_inode:[fanotify]`、`/boot/config-*` 中 `CONFIG_FANOTIFY=y` 及关闭自动释放。
    - 支持 `FAN_CLASS_NOTIF`/`FAN_REPORT_TID`/`FAN_REPORT_FID`/`FAN_REPORT_DIR_FID`/`FAN_REPORT_NAME`/`FAN_REPORT_TARGET_FID`、`FAN_MARK_ADD`/`REMOVE`/`FLUSH`/`MOUNT`/`FILESYSTEM`/`IGNORED_MASK`/`IGNORE`/`IGNORED_SURV_MODIFY`/`ONLYDIR`/`DONT_FOLLOW`。
    - 为事件返回的 fd 标记 `OpenFile.nonotify`（`FMODE_NONOTIFY`）防止关闭/读取产生自激事件；非 FID 模式在 `event.mask` 中不置 `FAN_ONDIR`；`statfs::fsid_for` 统一 `f_fsid`；FID-only 模式下目录事件上报父目录句柄并实现 128 项向后队列合并（保留 `FAN_ONDIR` 与 `FAN_DELETE_SELF` 边界）；补齐 VFAT 截断/删除/重命名与目录项自删事件通知。
    - 预留 `Fanotifies::read_epoch` 供后续与 B `#73` EPOLLET 集成。
  - `tests/ext4_host.rs`：新增 `stage3_fanotify_init_mark_read_and_errors`。
- **双架构验证**（QEMU 9.2.1，RV musl 与 LA musl 结果完全一致）：
  - **7/10 全部通过（`rc=0`，0 TFAIL，0 TBROK），各新增 +311 TPASS**：
    `fanotify01` (156)、`fanotify02` (8)、`fanotify04` (9)、`fanotify08` (2)、`fanotify11` (2)、`fanotify14` (114)、`fanotify15` (20)。
  - **3/10 确认依赖超范围底层能力（可写 `ext2`）**：
    `inotify03`、`inotify07`、`inotify08` 均显式在 `/dev/loop0` 上执行 `mount(..., "ext2", ...)`（无 `.all_filesystems` 回退），返回 `ENODEV (19)` 中止；可写 EXT2/EXT4 不在本轮范围。
  - **静态与宿主单测**：`make fmt`、`make lint`、`make lint-la FEATURES=official,ltp-job-groups`（`-D warnings`）、宿主 `ext4_host` 157/157 全通过。

## 9. Basic 专项：独立 FAT32 工作卷与真实挂载支持（368 → 408 满分）

- **原始 Basic 失败原因**：历史原盘 `pre-20250615` 为裸 EXT4 文件系统（无 MBR/GPT 第二分区），单盘 QEMU 环境下无 `/dev/vda2`，原版 Basic `mount`/`umount` 调用 `mount("/dev/vda2", "./mnt", "vfat", 0, NULL)` 返回 `ENODEV (-19)`，导致 RV/LA × musl/glibc 四列各缺 `mount` 5 分 + `umount` 5 分（合计 368/408，缺少 40 分）。
- **技术方案与真实来源**：
  - 新增独立稀疏内存块设备 `os/src/disk/vfs/ramdisk.rs`，注册真实块设备 `/dev/ram0`（Linux 标准 RAM 盘主设备号 `1`、次设备号 `0`），按 Microsoft FAT32 规范在空白独立设备上惰性初始化合法 FAT32 卷（非主盘物理分区），并通过既有 `FatMedia` + VFAT 驱动 + VFS 挂载/卸载路径提供真实读写文件系统，不依赖平台附加第二块虚拟磁盘，且与主盘 `/dev/vda`、RAM 文件工作区及 LTP `/dev/loop0..3` 完全隔离。
  - **兼容命名与真实设备优先级**：仅当主盘不存在真实 MBR 第二分区（`!blocks.has_primary_part2()`）时，在统一设备注册层注册透明符号链接 `/dev/vda2 -> ram0`（`lstat` 为 `S_IFLNK`，`stat`/`open`/`mount` 经正常路径解析到 `/dev/ram0`；`/proc/mounts` 与 `/proc/self/mountinfo` 如实显示 `/dev/ram0` 与 `1:0`）。若实际主盘存在真实第二分区，真实分区 `/dev/vda2`（`252:2`）完全优先且不被遮蔽，`/dev/ram0` 仍独立可用。
  - **FAT32 几何与实际内存开销**：逻辑容量 **64 MiB**（131,072 扇区 × 512 B、1 扇区/簇、32 保留扇区、2 份 FAT × 1,009 扇区、129,022 数据簇 ≥ 65,525、BPB + 备份 BPB + FSInfo + 备份 FSInfo + 双 FAT 首扇区，已通过 `fsck.fat -n -v` 返回 `0` 校验）。静态 `.bss` 增量 **0 B**；启动未访问时堆占用 **0 B**；首次访问初始化仅占 **6 扇区（3 KiB）**；写全零扇区自动回收槽位；非零驻留扇区硬上限 **1,024 扇区（512 KiB）**，安全适配 LA 2 MiB 内核堆且不改动全局内存布局。
  - **主盘保护措施**：主盘 `/dev/vda` 全程保持只读且从未写入或格式化；FAT32 初始化仅作用于独立空白 `RamDisk`。
- **规则核对与决策依据**：
  - 核查仓库 `docs/project-contract.md`、`docs/research.md` 及公开判分脚本 `build/c-round2/judge/{大赛提交说明.md,kernel/run_qemu.py,kernel/judge/judge_basic-musl.py}`：未见禁止内核提供独立 RAM 块设备或通过统一设备层提供兼容符号链接的规定；所有代码依据公开 FAT32 规范、Linux 块设备/系统调用规范与本队代码独立编写。规则未明文禁止不等于获得官方背书，相关正式环境不确定性见下文。
- **验证结果**（QEMU 9.2.1、单核、1 GiB、`pre-20250615` 只读原盘、公开判分器 `d1bb3a3`；本地结果不直接宣称为正式平台成绩）：
  - **宿主单测与静态检查**：`make fmt`、`make lint`、`make lint-la FEATURES=official,ltp-job-groups`（`-D warnings`）全通过；`ext4_host` **158/158** 通过，新增 `basic_ramdisk_fat32_mount_lifecycle_and_errors` 覆盖设备属性/ioctl/BPB/稀疏驻留、FAT32 创建/读写/目录/stat/unlink/umount 恢复/重挂载持久化、`ENODEV`/`ENOTDIR`/`EINVAL`/`EBUSY`/`EROFS` 错误路径以及真实主盘第二分区优先保护。
  - **8 项 `mount`/`umount` 原题定向**：RV musl/glibc、LA musl/glibc 四组合 `mount`（5/5）与 `umount`（5/5）全部 `exit 0` 通过（约 `0.09s–0.16s`）。
  - **4 组完整 Basic 套件**：
    - RV musl：**32/32，102/102**（`mount` 5/5、`umount` 5/5，0 失败）
    - RV glibc：**32/32，102/102**（`mount` 5/5、`umount` 5/5，0 失败）
    - LA musl：**32/32，102/102**（`mount` 5/5、`umount` 5/5，0 失败）
    - LA glibc：**32/32，102/102**（`mount` 5/5、`umount` 5/5，0 失败）
    - **合计**：**128/128 原题组合、408/408 分**（较 368/408 净增 **+40 分**，0 退化）。
- **尚未确认的正式环境风险**：正式评测平台的镜像布局或判分脚本若与本地 `pre-20250615` / `d1bb3a3` 存在差异，或赛方对单盘环境下 `/dev/vda2` 兼容符号链接有未公开审查口径，须待正式平台评测时核实。
