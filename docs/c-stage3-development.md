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
