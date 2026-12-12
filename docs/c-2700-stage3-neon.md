# C 第三阶段持续开发记录（Gemini Neon 独立分支）

开发分支：`feat/c-neon-fs-stage3`
基线：`origin/feat/c-2700-stage2`（`f88cab3`，包含阶段一至二十九成果）
独立工作树：`/home/xjt/OSKernel2026nailong-neon`

说明：本记录仅记录 C 第三阶段（阶段三十至三十六）的独立内核开发与最小必要验证，不代表全队集成验收或正式比赛成绩。

---

## 阶段三十 A：单进程文件描述符容量扩展

### 1. 容量与内存评估
- **单进程上限**：`MAX_FDS` 由 `256` 扩展至 `1024`（支持 `fd 0..=1023`，包含 `fd 1000`），与 Linux 默认 `RLIMIT_NOFILE = 1024` 一致；全局打开文件描述池 `MAX_OPEN_FILES` 扩展至 `1088`，确保单进程打开 1024 个独立文件时先触达 `EMFILE` 而非提前 `ENFILE`，且仍远低于 `Fd(NonZeroU16)` 槽位编码上限（`32767`）。
- **分段按需表 `FdTable`**：每进程内联保留低位 `64` 个槽位（`128 B`），高位 `64..1024` 拆分为 `15` 个 `64` 项按需堆块（每块 `128 B`，经 `Vec::try_reserve_exact` 可失败分配，`ENOMEM` 无 panic，块清空时即时释放）。单 `ProcessFiles` 静态占用由 `~544 B` 降至 `~280 B`，`512` 进程下静态 BSS 仅 `~143 KiB`（相比扁平 1024 数组节省 `>900 KiB`），常规低编号进程零堆开销，稀疏 `dup2(fd, 1000)` 仅分配 1 个 `128 B` 高位块。
- **栈与接口安全**：
  - `fork_process` 通过 `FdTable::try_clone` 仅复制已分配的高位块，不再在内核栈复制大数组；
  - `poll_ready` 消除原 `[0; MAX_FDS * 8]`（`8 KiB`）栈数组，改为 64 项分块（`512 B` 栈缓冲）双遍扫描/回写；
  - `procfs` 的 `FD_TABLE_SPAN = MAX_FILE_TABLES * FD_GENERATIONS * MAX_FDS` 增加编译期防溢出断言，在 512 进程表规模下仍远高于 `1 << 24`；`select::BYTES` 同步扩至 `128 B`（1024 位），LA `la_suite_select::Interest::Select` 改为按需堆分配，避免 `416` 个任务槽位的静态 BSS 膨胀。

### 2. 关键修改文件
- `os/src/disk/vfs.rs`
- `os/src/disk/vfs/procfs.rs`
- `kernel/src/la_suite_select.rs`
- `kernel/src/la_suite_process.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`fd_table_expands_sparsely_to_1024_and_reclaims_chunks` 通过（验证 `MAX_FDS >= 1024`、稀疏 `dup3(3, 1000)` 仅分配 1 个高位块、读写共享描述、1023 合法/1024 `EBADF`、`fork` 独立复制及关闭后高位块自动回收）。
- 静态检查：`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 尚未完成与下一步
- 阶段三十 A 已完成。

---

## 阶段三十 B：高编号文件描述符完整操作语义

### 1. 已实现功能
- **原位替换与 ABI 归一化**：`dup`/`dup3`/`fcntl`/`close` 统一按 32 位有符号 `int` 归一化 fd 参数，防止 64 位寄存器高位残留或负数误判；`dup3` 替换已有高编号描述符时复用已分配高位块（`close_inner(..., false)`），避免关闭旧描述符后发生 `ENOMEM` 破坏原子性；`poll` 入口按 `Self::fd_limit::<U>()` 校验 `nfds` 并复用分块安全路径。
- **全链路高编号核对**：验证 `dup`/`dup3`/`F_DUPFD`/`F_DUPFD_CLOEXEC`/`F_GETFD`/`F_SETFD`/`close`/`close_range`（含 `UINT_MAX` 与 `CLOSE_RANGE_CLOEXEC`）/`close_on_exec`/`fork`/引用计数归零释放/`RLIMIT_NOFILE` 动态下调（保留已开高 fd 访问、拒绝新分配）以及 `/proc/self/fd`、`fdinfo`、`poll`（跨 64 项分块）、`pselect6`（`nfds=1001`）与 `epoll`（高 `epfd` 监听高目标 fd）。
- `close_range01` 当前仍缺 B 的 `CLONE_FILES` 共享文件表拆分与 A/B 侧辅助块设备/运行器条件，本阶段完成 C 侧单进程高编号 fd 全语义。

### 2. 关键修改文件
- `os/src/disk/vfs.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`high_fd_operations_dup_fcntl_close_range_procfs_poll_select_epoll_and_rlimit` 与 `fd_table_expands_sparsely_to_1024_and_reclaims_chunks` 通过。
- 静态检查：`make fmt`、`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 下一步开发位置
- 阶段三十 B 已完成。

---

## 阶段三十一：可写 RAM/tmpfs 上层文件系统

### 1. 已实现功能
- **RAM/tmpfs 上层原语（`os/src/disk/vfs/ram.rs`）**：
  - 将可写 RAM inode 池由 `512` 扩至 `1024`，满足 BusyBox、`/etc`、tmpfs 挂载及 OverlayFS `upperdir`/`workdir`/whiteout/copy-up 并存需求。
  - 新增 `is_ancestor`、`copy_metadata`（完整保留权限位含 SUID/SGID/sticky、`uid`/`gid`/`rdev` 与三时间戳）、`copy_xattrs`（可失败预留，过滤内部 `trusted.overlay.*`）、内部 `set_raw_xattr`/`get_raw_xattr`/`remove_raw_xattr`、`add_whiteout`/`is_whiteout`（真实字符设备 `0:0` 表示）及 `touch_times`。
  - 补齐创建、符号链接、写、截断、删除与重命名时的节点及父目录 `mtime`/`ctime` 更新。
- **tmpfs 空间配额与挂载选项（`os/src/disk/vfs/mount.rs`）**：
  - 新增可选 `size=<bytes|k|m|g>` 挂载参数，在 `Ram` 写/映射/`fallocate` 路径执行按挂载页配额校验，超限返回 `ENOSPC (-28)`，卸载或重置自动回收，并在 `statfs` 与 `/proc/self/mountinfo` 真实反映。
  - 放行 `MS_NOEXEC` 与 `MS_RELATIME` 标准挂载标志，确认 `upperdir` 与 `workdir` 可位于同一 tmpfs 挂载内并拥有独立真实目录 inode 与相同挂载身份。

### 2. 关键修改文件
- `os/src/disk/vfs/ram.rs`
- `os/src/disk/vfs/mount.rs`
- `os/src/disk/vfs/rename.rs`
- `os/src/disk/vfs.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`tmpfs_writable_upper_layer_supports_upper_work_isolation_xattr_whiteout_and_enospc` 通过（验证同 tmpfs 内 `upperdir`/`workdir` 隔离与跨目录重命名、权限/属主/扩展属性/时间戳/符号链接/whiteout 字符设备 `0:0`、`size=8k` `ENOSPC` 配额与回收、`statfs` 及卸载清理）。
- 静态检查：`make fmt`、`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 下一步开发位置
- 阶段三十一已完成。

---

## 阶段三十二 A：OverlayFS 基础挂载

### 1. 已实现功能
- **新增 `os/src/disk/vfs/overlay.rs`**：
  - 划定独立无冲突虚拟 inode 区间 `overlay::FIRST_INODE..=LAST_INODE`（1024 槽，位于 `inotify::FIRST_INODE` 之下、`ext4` 之上），同步收紧 `FileState::supports` 边界检查。
  - 实现 `mount("overlay", target, "overlay", flags, "lowerdir=...,upperdir=...,workdir=...")` 参数解析与严格校验：单 `lowerdir`、`upperdir`、`workdir` 均须存在且为目录；`upperdir`/`workdir` 须位于同一可写 RAM/tmpfs 文件系统；拒绝多 `lowerdir`、未知/重复/空选项、同目录或父子重叠目录、只读上层及已占用挂载目标；挂载失败自动回滚临时 `work` 子目录，不暴露半初始化对象。
  - 分配真实挂载对象、独立 `filesystem_id`/`st_dev`/`mount_id`、`/proc/self/mountinfo` 与 `/proc/self/mounts` 视图及 `statfs`（`OVERLAYFS_SUPER_MAGIC = 0x794c7630`）；实现基础 `umount` 忙检查、依赖底层 tmpfs 防早卸保护、卸载事件派发及内部节点与临时目录清理。

### 2. 关键修改文件
- `os/src/disk/vfs/overlay.rs`
- `os/src/disk/vfs/mount.rs`
- `os/src/disk/vfs/statfs.rs`
- `os/src/disk/vfs.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`overlayfs_mount_validates_options_layers_overlap_and_unmount` 通过（覆盖全部非法参数/非目录/跨文件系统/重叠目录/重复挂载/底层 tmpfs 忙卸保护、合法挂载、`statfs`、`mountinfo` 与反复卸挂清理）。
- 静态检查：`make fmt`、`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 下一步开发位置
- 阶段三十二 A 已完成。

---

## 阶段三十二 B：OverlayFS 合并目录及路径查询

### 1. 已实现功能
- **上下层目录合并与路径解析（`os/src/disk/vfs/overlay.rs`、`os/src/disk/vfs.rs`、`os/src/disk/vfs/procfs.rs`）**：
  - 实现 `OverlayState::iget_or_create`（按 `(mount_id, upper)` / `(mount_id, lower)` 复用逻辑 inode，避免重复分配并保持身份一致）与 `overlay_lookup`：上层同名节点优先，缺失时回退下层；同名目录合并为同时记录 `upper` 与 `lower` 的逻辑目录；非目录覆盖目录或目录覆盖非目录按上层优先处理；遇到上层 whiteout 返回 `ENOENT`；遵守 opaque 目录屏蔽规则。
  - 实现 `overlay_getdents`：合并上层与下层（支持 RAM/EXT4/FAT 下层）目录项，按上层名称去重，自动屏蔽 whiteout 与被覆盖项，支持短缓冲分页与 `d_ino == stat.st_ino`。
  - 完整接入 `lookup`/`resolve`/`resolve_entry`/`open`/`openat`/`openat2`（含 `RESOLVE_NO_XDEV`/`RESOLVE_BENEATH`）/`stat`/`fstat`/`statx`/`getdents64`/`read`/`readlink`/`chdir`/`fchdir`/`getcwd` 及 `/proc/self/fd` 逻辑路径还原。

### 2. 关键修改文件
- `os/src/disk/vfs/overlay.rs`
- `os/src/disk/vfs.rs`
- `os/src/disk/vfs/procfs.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`overlayfs_merged_directories_lookup_getdents_symlinks_and_chdir` 通过（验证嵌套合并目录、上层覆盖与下层独有文件读取、下层原文件只读不变、同名文件/目录类型冲突、符号链接读取与跟踪、短缓冲 `getdents64` 无重复枚举、`fchdir`/`chdir`/`getcwd`、挂载根 `..` 与 `openat2(RESOLVE_NO_XDEV)`）。
- 静态检查：`make fmt`、`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 下一步开发位置
- 阶段三十二 B 已完成。

---

## 阶段三十三 A：OverlayFS 普通文件 copy-up

### 1. 已实现功能
- **真实两阶段 copy-up（`os/src/disk/vfs/overlay.rs`）**：
  - 实现 `overlay_ensure_upper_dir`（递归按需创建缺失的上层父目录并保留元数据与扩展属性，同时保持合并目录的 `lower` 下层可见）与 `overlay_copy_up_file`：在 `workdir/work` 创建临时节点 `#cu<seq>`，按 4 KiB 分块完整复制原始文件内容（支持空文件、多页大文件及 `O_TRUNC` 零复制优化），保留完整 `mode`/`uid`/`gid`/时间戳及扩展属性，最后原子重命名发布至 `upperdir` 并在原地更新逻辑 `OverlayNode.upper`（保留逻辑 `ovl_ino` 与 `lower` 起源）；任意阶段失败（含 `ENOSPC`）立即回滚清理临时节点，不修改 `lowerdir` 且不暴露半成品。
  - 已完成 copy-up 的节点后续修改直接写上层，不重复 copy-up；已打开 fd 持有逻辑 `ovl_ino`，copy-up 后读/写/元数据查询自动保持一致。
- **VFS 写与属性路径接入（`os/src/disk/vfs.rs`、`os/src/disk/vfs/{permissions,times,xattr,inotify}.rs`）**：
  - 接入 `open` 写模式/`O_TRUNC`、`write`/`pwrite`/`pwritev2`、`truncate`/`ftruncate`、`fallocate`、`chmod`/`chown`、`utimensat`、`setxattr`/`getxattr`/`listxattr`/`removexattr`（屏蔽内部 `trusted.overlay.*`），并在 `inotify` 中同步解析 OverlayFS 逻辑父目录与名称。

### 2. 关键修改文件
- `os/src/disk/vfs/overlay.rs`
- `os/src/disk/vfs.rs`
- `os/src/disk/vfs/permissions.rs`
- `os/src/disk/vfs/times.rs`
- `os/src/disk/vfs/xattr.rs`
- `os/src/disk/vfs/inotify.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`overlayfs_regular_file_copy_up_preserves_lower_and_handles_enospc` 通过（验证嵌套父目录创建、内容/权限/属主/扩展属性复制、下层原文件保持不变、已打开只读 fd 视图一致、后续修改不重复 copy-up、空文件与大文件截断、以及 `size=4k` 配额下部分复制失败 `ENOSPC` 完整回滚）。
- 静态检查：`make fmt`、`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 下一步开发位置
- 阶段三十三 A 已完成。

---

## 阶段三十三 B：OverlayFS 目录 copy-up

### 1. 已实现功能
- **按需目录 copy-up 与合并身份保持（`os/src/disk/vfs/overlay.rs`、`os/src/disk/vfs/{permissions,times,xattr,fifo}.rs`、`os/src/disk/vfs.rs`）**：
  - 在 `chmod`/`chown`/`utimensat`/`setxattr`/`removexattr` 上对下层目录触发 `overlay_ensure_upper_dir`：按需递归创建上层目录并保留元数据与扩展属性，原地更新逻辑目录节点的 `upper` 且保留 `lower` 下层可见性，不递归复制下层子树，不修改原始 `lowerdir`，维持稳定的逻辑目录 inode。
  - 实现 `overlay_create_file`、`overlay_mkdir`、`overlay_symlink` 与 `overlay_mknod`（拒绝用户态直接伪造字符 `0:0` whiteout）：在下层或合并目录中创建新文件/目录/符号链接/特殊节点时按需 copy-up 父目录，必要时清理旧 whiteout（重创建目录时标记 `trusted.overlay.opaque="y"`），失败时完整回滚并恢复原 whiteout。

### 2. 关键修改文件
- `os/src/disk/vfs/overlay.rs`
- `os/src/disk/vfs.rs`
- `os/src/disk/vfs/permissions.rs`
- `os/src/disk/vfs/times.rs`
- `os/src/disk/vfs/xattr.rs`
- `os/src/disk/vfs/fifo.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`overlayfs_directory_copy_up_preserves_lower_children_and_identity` 通过（验证嵌套下层目录 `chmod`/`chown` 按需 copy-up 且逻辑 `st_ino` 不变、不复制下层子文件、原始 `lowerdir` 元数据不变、在合并目录内新建文件/子目录后 `getdents64` 与读取同时完整呈现下层旧文件与上层新项）。
- 静态检查：`make fmt`、`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 下一步开发位置
- 阶段三十三 B 已完成。

---

## 阶段三十四 A：OverlayFS Whiteout 删除语义

### 1. 已实现功能
- **真实 whiteout 删除与生命周期（`os/src/disk/vfs/overlay.rs`、`os/src/disk/vfs.rs`）**：
  - 实现 `overlay_dir_is_empty`、`overlay_purge_upper_whiteouts`、`overlay_unlink` 与 `collect_overlay`。
  - 删除仅在下层存在或已 copy-up 至上层的文件/目录时，在 `workdir/work` 预分配真实字符 `0:0` whiteout 节点并原子发布至 `upperdir`，防止暴露下层原对象且永不修改 `lowerdir`；删除纯上层文件/目录直接移除而不留冗余 whiteout。
  - `rmdir` 校验合并目录为空（含自动忽略仅剩内部 whiteout 的上层目录并清理其 whiteout 子项）；已删除但仍打开的 OverlayFS 文件在关闭最后引用时经 `collect_overlay` 释放逻辑节点与已解链的上层 RAM inode；`getdents64` 完全隐藏 whiteout；删除后重建同名文件正确替换 whiteout。

### 2. 关键修改文件
- `os/src/disk/vfs/overlay.rs`
- `os/src/disk/vfs.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`overlayfs_whiteout_deletion_hides_lower_and_handles_recreate_and_open_fd` 通过（验证下层删除留存真实字符 `0:0` whiteout 与打开 fd 延续可读、已 copy-up 对象删除不暴露下层、重建覆盖 whiteout、非空 `rmdir` `ENOTEMPTY` 与清子项后成功 `rmdir`、`getdents64` 不暴露 whiteout）。
- 静态检查：`make fmt`、`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 下一步开发位置
- 阶段三十四 A 已完成。

---

## 阶段三十四 B：OverlayFS Opaque 目录和基础重命名

### 1. 已实现功能
- **Opaque 目录与基础重命名（`os/src/disk/vfs/overlay.rs`、`os/src/disk/vfs/rename.rs`）**：
  - 删除下层目录后重建同名目录时在上层持久写入真实 `trusted.overlay.opaque="y"` 扩展属性，合并查找与枚举严格屏蔽旧下层子项且对用户态 `getxattr`/`listxattr` 隐藏内部属性。
  - 实现 `overlay_rename`：支持上层文件重命名、下层普通文件经 copy-up 后重命名（源位置自动放置 whiteout 防止暴露下层）、目标文件覆盖与 `RENAME_NOREPLACE`（`EEXIST`）、纯上层目录重命名（目标覆盖下层目录名时自动标 opaque）与保留逻辑 inode 及已打开 fd；不支持的跨层/合并目录重命名明确返回 `EXDEV (-18)`，`RENAME_EXCHANGE` 明确返回 `EOPNOTSUPP (-95)`；同步派发 `IN_MOVED_FROM`/`IN_MOVED_TO`（同 cookie）/`IN_MOVE_SELF` 及被替换目标的 `IN_DELETE_SELF` 与节点回收。

### 2. 关键修改文件
- `os/src/disk/vfs/overlay.rs`
- `os/src/disk/vfs/rename.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`overlayfs_opaque_dirs_and_basic_rename_semantics` 通过（验证删目录重建 `trusted.overlay.opaque="y"` 屏蔽下层旧子项、下层普通文件 copy-up 重命名覆盖目标且保留逻辑 inode 与源位 whiteout、`RENAME_NOREPLACE` `EEXIST`、合并目录重命名 `EXDEV` 与纯上层目录重命名成功）。
- 静态检查：`make fmt`、`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 下一步开发位置
- 阶段三十四 B 已完成。

---

## 阶段三十五 A：OverlayFS inode 身份管理

### 1. 已实现功能
- **真实缓存回收与逻辑 inode 身份稳定（`os/src/disk/vfs/overlay.rs`、`os/src/disk/vfs/inotify.rs`、`os/src/disk/vfs/procfs.rs`、`os/src/disk/vfs.rs`）**：
  - 在 `/proc/sys/vm/drop_caches` 命令 `2` 接入 `overlay_drop_caches`：真实回收所有未被打开文件、进程 `cwd`/`root`、可执行映像或活跃 inotify watch 引用的 OverlayFS dentry/inode 缓存节点，同时保留被 watch 绑定的逻辑 inode（置 `pinned_dentry = false`，解绑已回收父目录指针），不通过常驻全缓存绕过回收。
  - 在 `iget_or_create` 中通过 `(mount_id, upper)` 与 `(mount_id, lower)` 实现跨 `drop_caches=2`、跨 copy-up、跨重新查找与重新打开的稳定逻辑 inode 重关联，保持原 watch 持续生效；同时保证不同 OverlayFS 挂载实例、直接访问 `lowerdir` 与直接访问 `upperdir` 之间 watch 完全隔离。
  - 在 `inotify_rm_watch` 与关闭 `inotify` 描述符时回收已解链的 OverlayFS 节点，杜绝卸载/删除后的节点泄漏。

### 2. 关键修改文件
- `os/src/disk/vfs/overlay.rs`
- `os/src/disk/vfs/inotify.rs`
- `os/src/disk/vfs/procfs.rs`
- `os/src/disk/vfs.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`overlayfs_inode_identity_survives_copy_up_drop_caches_and_isolates_mounts` 通过（验证两独立挂载不同逻辑 inode、`drop_caches=2` 将缓存节点从 `>=6` 真实回收至 `3`（2 挂载根 + 1 被监听节点）、直接改下层或另一挂载不污染 watch、`drop_caches=2` 后 `chmod` 触发 copy-up 保持同一逻辑 `st_ino` 并投递 `IN_ATTRIB`、再次 `drop_caches=2` 后重开文件仍匹配同一逻辑节点并投递 `IN_OPEN`/`IN_CLOSE_NOWRITE`、卸载后节点归零）。
- 静态检查：`make fmt`、`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 下一步开发位置
- 阶段三十五 A 已完成。

---

## 阶段三十五 B：OverlayFS inotify07 与 inotify08 语义

### 1. 已实现功能
- **真实 VFS 事件链路与 `fdinfo` 完善（`os/src/disk/vfs/procfs.rs`、`tests/ext4_host.rs`）**：
  - 在 `/proc/self/fdinfo/<inotify_fd>` 中为每个 watch 输出实际设备号 `sdev:{:x}`（对接 `stat_device`，OverlayFS/tmpfs 报告真实次设备号而非固定 `0`）。
  - 对照 LTP 20240524 `inotify07.c` 与 `inotify08.c` 完整验证真实 EXT4 下层 + tmpfs 上层 OverlayFS 挂载下的全套事件语义：
    - `inotify07`：文件 watch → `drop_caches=2` 回收缓存 → `chmod` 触发文件 copy-up → 连续 `chmod` 重复事件合并 → `open(O_RDWR)` / `close` → 精确按序投递 `IN_ATTRIB`、`IN_OPEN`、`IN_CLOSE_WRITE`（空名）、重复 `inotify_add_watch` 返回同一 `wd`、`inotify_rm_watch` 有效、直接操作 `upperdir` 不污染 overlay watch。
    - `inotify08`：目录 watch → `drop_caches=2` 回收缓存 → `chmod` 触发目录 copy-up → 精确投递 `IN_ISDIR | IN_ATTRIB`（空名）→ 对合并目录内既有下层子文件执行 `chmod`/`open(O_RDWR)`/`write`/`close` → 精确按序投递子文件 `IN_ATTRIB`/`IN_OPEN`/`IN_CLOSE_WRITE`（携带 `"file"` 名称）、重复 `inotify_add_watch` 返回同一 `wd`、直接操作 `upperdir` 不污染 overlay watch。
  - 原盘 LTP `inotify07`/`inotify08` 运行仍需 B 侧提供 `LTP_DEV` 块设备与制盘运行器环境；C 侧内核语义已在真实 EXT4+tmpfs 后端验证完备。

### 2. 关键修改文件
- `os/src/disk/vfs/procfs.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`overlayfs_inotify07_and_inotify08_semantics_on_ext4_and_ram_lowers` 通过。
- 静态检查：`make fmt`、`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 下一步开发位置
- 阶段三十五 B 已完成。

---

## 阶段三十六：OverlayFS 元数据和生命周期

### 1. 已实现功能
- **元数据与 `statfs`/`statx` 身份完善（`os/src/disk/vfs/statfs.rs`、`os/src/disk/vfs.rs`、`os/src/disk/vfs/overlay.rs`）**：
  - `statfs`/`fstatfs` 返回 `OVERLAYFS_SUPER_MAGIC (0x794c7630)`、块大小 `4096`、基于 `(mount_id, mount_root)` 的独立 `f_fsid`（与底层 tmpfs 区分）、真实只读标志 `ST_VALID | ST_RDONLY`。
  - `statx_attributes` 对 OverlayFS 节点透传底层真实 RAM inode 的支持属性；`stat`/`fstat`/`statx` 共享独立次设备号（与 EXT4/tmpfs 不冲突）并对齐 `mountinfo` `0:<minor>`。
  - `overlay_mount_id` 改为按单调递增 `mount.id` 分配，反复挂载/卸载持续获得不重复的挂载 ID。
- **挂载生命周期、`remount`、`/proc` 视图与泄漏防护（`os/src/disk/vfs/mount.rs`、`os/src/disk/vfs/overlay.rs`、`os/src/disk/vfs/procfs.rs`、`os/src/disk/vfs.rs`）**：
  - 支持 `MS_REMOUNT` 切换 OverlayFS `rw`/`ro`（存在可写打开描述符时 `rw -> ro` 返回 `EBUSY`；底层 tmpfs 只读时 `ro -> rw` 返回 `EROFS`）。
  - `overlay_unlink`/`overlay_rename` 在标记 `unlinked` 时保留逻辑 `parent`，并在 `proc_node_path` 中完善 `parent == 0 && unlinked` 兜底，保证已删除但仍打开的 OverlayFS 文件在 `/proc/self/fd/<fd>` 中正确显示 `/... (deleted)`（含 `drop_caches=2` 后）。
  - `unmount_overlay` 拒绝打开文件/目录、进程 `cwd`/`chroot`、嵌套 tmpfs/OverlayFS 等忙挂载（`EBUSY` 且不误发 `IN_UNMOUNT`）；成功卸载时投递 `[IN_UNMOUNT, IN_IGNORED]`、释放全部逻辑节点并回收残留的已解链上层 RAM inode、清理空 `workdir/work` 并解除对底层 tmpfs 的占用；同时在 VFAT 卸载检查中保护被 OverlayFS 使用的 VFAT 挂载点/下层目录。
  - `FileState::start_with_config` 同工作区重置路径中接入 `overlay_cleanup_work_dirs()`，并在工作区重置时彻底清理活跃 OverlayFS 状态；移除 `OverlayNode` 冗余字段 `pinned_dentry` 与所有临时 `#[allow(dead_code)]`。

### 2. 关键修改文件
- `os/src/disk/vfs/overlay.rs`
- `os/src/disk/vfs/mount.rs`
- `os/src/disk/vfs/statfs.rs`
- `os/src/disk/vfs/procfs.rs`
- `os/src/disk/vfs.rs`
- `tests/ext4_host.rs`

### 3. 必要验证结果
- 宿主定向单测：`overlayfs_metadata_procfs_remount_busy_unmount_and_lifecycle` 通过（覆盖 `stat`/`fstat`/`statx`/`statfs`/`fstatfs`、`/proc/self/mountinfo`、`/proc/<pid>/mountinfo`、`/proc/self/mounts`、`/proc/self/fd` 与 `fdinfo`（含已删打开文件与 `drop_caches=2`）、`MS_REMOUNT` `rw<->ro`、六类忙卸载与无误报 `IN_UNMOUNT`、成功卸载 `[IN_UNMOUNT, IN_IGNORED]` 及清理 `work/work`、16 轮反复卸挂无泄漏且 `mnt_id` 单调递增、同/新工作区重置清理）。
- 静态检查：`make fmt`、`git diff --check`、RV/LA `official` Clippy 零警告通过。

### 4. 本轮收尾状态
- 阶段三十至阶段三十六已全部按计划完成并推送至 `feat/c-neon-fs-stage3`，本轮开发按终止条件结束（不越界进入阶段三十七或团队集成验收）。
