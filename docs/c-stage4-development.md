# C 第四阶段开发记录

基准：`feat/c-stage3-vfs-performance-ltp` @ `252fed7`（PR #74 尚未合并，第四阶段独立分支 `feat/c-stage4-xattr-dnotify-path-ext2` 指向 #74 分支）。验证环境：原版 QEMU 9.2.1、单核、1 GiB、`pre-20250615` 只读原盘、Rust 1.99.1（`--locked --offline`）。

## 第一阶段：扩展属性 xattr 与特殊设备节点

- **当前状态**：已完成并实测通过。
- **修复前实际失败情况**（基线 `252fed7` 实跑）：
  - `fgetxattr02`：`TCONF: socket(1, 1, 0) failed: EAFNOSUPPORT (97)`（若越过 `socket`，随后对 `mknod(..., S_IFBLK|0777, makedev(1, 3))` 的 `open` 返回 `ENXIO (6)`，且 `fgetxattr` 对 socket fd 返回 `EOPNOTSUPP` 而非 `ENODATA`）。
  - `fsetxattr02`：`TCONF: brd driver not available`（缺少 `/lib/modules/<release>/modules.builtin` 中 `brd.ko` 声明与 minor `1..3` RAM 块设备、缺少 `AF_UNIX` `socket`/`bind` 以及 `fsetxattr` 对特殊文件 fd 的 `EPERM`）。
  - 既有已支持且持续通过：`fgetxattr01/03`、`flistxattr01-03`、`fremovexattr01/02`、`fsetxattr01`、`getxattr01/02`、`lgetxattr01/02`、`listxattr01-03`、`llistxattr01-03`、`lremovexattr01`、`removexattr01/02`、`setxattr01-03`、`mknod01-06/08/09`、`mknodat01`。
- **已完成的功能**：
  1. `os/src/disk/vfs/xattr.rs`：补齐 `user.*`（仅普通文件/目录、读写 DAC、sticky 目录所有者/`CAP_FOWNER` 检查）、`trusted.*`（`CAP_SYS_ADMIN` 读写权限与 `listxattr` 过滤）、`security.*`（写/删 `CAP_SYS_ADMIN`）；`system.*` 与未知前缀如实返回 `EOPNOTSUPP`；扩展 `xattr_target` 支持管道、FIFO、`UnixStream`/`UnixSocket`/IPv4 socket 描述符并调整检查顺序，使 devtmpfs/sockfs/pipefs 对 `user.*` 返回 `EPERM`（写/删）与 `ENODATA`（读），同时保持 VFAT 与 procfs 返回 `EOPNOTSUPP`。
  2. `os/src/disk/vfs/ramdisk.rs`、`vfs.rs`、`mount.rs`、`rtc.rs`、`handle.rs`：将既有稀疏 RAM 块设备扩展为通用多 minor 驱动（`/dev/ram0..3`，主设备号 `1`、次设备号 `0..3`），`/dev/ram0` 保留 Basic 惰性 FAT32 卷，`/dev/ram1..3` 为按需分配零页块设备；未知主/次设备号仍严格返回 `ENXIO`。
  3. `os/src/disk/vfs/procfs.rs`、`vfs.rs`：补充 `CONFIG_BLK_DEV_RAM=y` 与 `/lib/modules/<release>/modules.builtin`（仅如实列出已内置的 `brd.ko`、`loop.ko`、`vfat.ko`、`overlay.ko`）及空 `modules.dep`，挂接于已解析的 `/lib` 目标目录避免遮蔽动态链接器。
  4. `os/src/disk/vfs/unix.rs`、`rv_socket.rs`、`vfs.rs`、`epoll.rs`、`file_copy.rs`、`procfs.rs`：支持 `socket(AF_UNIX, SOCK_STREAM|SOCK_DGRAM|SOCK_SEQPACKET, 0)` 与文件系统路径 `bind()`（创建 `S_IFSOCK` 节点并检查 `EADDRINUSE`），补齐 `fstat`/`fstatfs`/`getsockname`/`getsockopt`/`close`/`poll`。
  5. `tests/ext4_host.rs`：更新 `/dev` 目录枚举并新增 `stage4_xattr_permissions_brd_and_unix_socket` 宿主单测（161/161 通过）。
- **四组合实测结果**（QEMU 9.2.1，本地历史盘，不直接等同正式赛题加分）：
  - **RV musl**：19/19 通过（85 TPASS，0 TFAIL，0 TBROK）；`fgetxattr02` 0→**13 TPASS**、`fsetxattr02` 0→**7 TPASS**（净增 **+20 TPASS**）。
  - **LA musl**：19/19 通过（85 TPASS，0 TFAIL，0 TBROK）；`fgetxattr02` **13 TPASS**、`fsetxattr02` **7 TPASS**（净增 **+20 TPASS**）。
  - **RV glibc**：6/6 定向通过（46 TPASS，0 TFAIL，0 TBROK）；`fgetxattr02` **13 TPASS**、`fsetxattr02` **7 TPASS**（净增 **+20 TPASS**）。
  - **LA glibc**：6/6 定向通过（46 TPASS，0 TFAIL，0 TBROK）；`fgetxattr02` **13 TPASS**、`fsetxattr02` **7 TPASS**（净增 **+20 TPASS**）。
- **ext2 阻塞项（记录至第四阶段统一处理）**：
  - `getxattr03`（测试跳过 `vfat`/`exfat`/`tmpfs`，需要可写 `ext2`）。
  - `mknod07`、`mknodat02`（显式 `mount(/dev/loop0, mntpoint, "ext2", MS_RDONLY, 0)` 返回 `ENODEV`）。
- **外部依赖阻塞（不伪造支持）**：
  - `getxattr04`：测试盘缺少 `mkfs.xfs` 且不在 XFS 范围。
  - `getxattr05`：LTP 编译期已编入 `TCONF: <sys/xattr.h> or <sys/acl.h> does not exist.`。
- **需 A/B 注意的兼容点**：
  - `rv_socket.rs` 仅在 `socket(AF_UNIX, ...)` 与 `Object::UnixSocket` 时返回 `Ok(None)` 回退 `FileState::syscall`，与 B #91（`O_PATH` 返回 `EBADF` 及 `accept` 校验）无冲突；`bind` 路径解析使用 `AT_FDCWD`，后续合入 B #82（`cwd` 拆分）时已通过既有 `parent_and_name` 自动兼容。
- **提交哈希**：`f6d329d`
- **下一步接续位置**：已进入并完成第二阶段。

## 第二阶段：Dnotify 目录事件通知

- **当前状态**：已完成并实测通过。
- **修复前实际失败情况**（基线 `f6d329d` 实跑）：
  - `fcntl38`、`fcntl39`、`fcntl38_64`、`fcntl39_64` 四项均因 `tst_kconfig.c:531: Constraint 'CONFIG_DNOTIFY=y' not satisfied!` 中止（TCONF，0 TPASS），且内核缺少 `F_NOTIFY` 注册、目录事件分发与 `siginfo_t.si_fd` 投递。
- **已完成的功能**：
  1. `os/src/disk/vfs/dnotify.rs`（新增）及 `os/src/disk/vfs.rs`：实现 `fcntl(fd, F_NOTIFY, mask)`（`DN_ACCESS`/`DN_MODIFY`/`DN_CREATE`/`DN_DELETE`/`DN_RENAME`/`DN_ATTRIB`/`DN_MULTISHOT`），校验目录描述符（非目录返回 `ENOTDIR`、`O_PATH` 返回 `EBADF`）、掩码合法性、重复注册掩码累积、`mask == 0` 取消、默认单次通知与 `DN_MULTISHOT` 持续通知、默认 `async_owner` 绑定、`close`/进程退出/目录回收注销及 fd 复用后的槽位身份校验。
  2. `os/src/disk/vfs/inotify.rs`、`rename.rs`、`overlay.rs`、`vfs.rs`：复用既有 VFS 事件入口分发 `DN_ACCESS`/`DN_MODIFY`/`DN_CREATE`/`DN_DELETE`/`DN_ATTRIB`（子目录自身属性变更同时通知父目录与自身）；重命名按 Linux Dnotify 语义区分同目录重命名（`DN_RENAME`）与跨目录移动（源目录 `DN_DELETE` + 目标目录 `DN_CREATE`，不误报 `DN_RENAME`）。
  3. `os/src/disk/vfs/lease.rs`、`os/src/task/disk_suite/signals/pending.rs`、`os/src/task/disk_suite/signals.rs`、`os/src/disk/rv_vfs.rs`、`kernel/src/la_signals.rs`、`kernel/src/la_suite_process.rs`：在现有 `PendingSignal` 上最小扩展 `si_fd: Option<i32>`，两架构按 Linux LP64 `siginfo_t` 布局填充 `si_code = POLL_MSG (5)`、`si_band` 与偏移 24 处的 `si_fd`，支持 `SIGIO`、`F_SETOWN`/`F_SETOWN_EX` 与 `F_SETSIG` 实时信号队列投递。
  4. `os/src/disk/vfs/procfs.rs`：在实际功能完成后于 `/boot/config-<release>` 中开启 `CONFIG_DNOTIFY=y`。
  5. `tests/ext4_host.rs`：新增 `stage4_dnotify_registration_events_and_lifecycle` 宿主单测（162/162 通过）。
- **四组合实测结果**（QEMU 9.2.1，本地历史盘，16/16 目标组合 + 16/16 既有通知回归全通过）：
  - **RV musl**：`fcntl38` (2)、`fcntl39` (4)、`fcntl38_64` (2)、`fcntl39_64` (4) 全通过（净增 **+12 TPASS**）；回归 `inotify01` (7)、`inotify02` (9)、`fanotify01` (156)、`fanotify02` (8) 0 退化。
  - **LA musl**：`fcntl38` (2)、`fcntl39` (4)、`fcntl38_64` (2)、`fcntl39_64` (4) 全通过（净增 **+12 TPASS**）；回归 `inotify01/02`、`fanotify01/02`（180 TPASS）0 退化。
  - **RV glibc**：`fcntl38` (2)、`fcntl39` (4)、`fcntl38_64` (2)、`fcntl39_64` (4) 全通过（净增 **+12 TPASS**）；回归 `inotify01/02`、`fanotify01/02`（102 TPASS）0 退化。
  - **LA glibc**：`fcntl38` (2)、`fcntl39` (4)、`fcntl38_64` (2)、`fcntl39_64` (4) 全通过（净增 **+12 TPASS**）；回归 `inotify01/02`、`fanotify01/02`（102 TPASS）0 退化。
- **需 A/B 注意的兼容点**：
  - B 侧信号结构未重构，仅新增 `Event::sigpoll`（RV）与 `SignalInfo::sigpoll` / `kill_with_info`（LA），与 B #97 实时定时器 `SI_TIMER` 改动正交。
- **提交哈希**：`72ad752`
- **下一步接续位置**：已进入并完成第三阶段。

## 第三阶段：文件路径解析与权限语义

- **当前状态**：C 侧权限、路径解析与 `O_PATH` 语义核查与缺陷修复已完成并实测通过；`access02` 实测确认阻塞于 B 侧 `clone(CLONE_VM|CLONE_VFORK)`（已由 B PR #77 修复，未跨分支合入）。
- **核查与修复前实际状态**（基线 `72ad752` 实跑 Stage 3 候选 10 项）：
  - **既有已通过（9/10，RV musl & LA musl 一致，265 TPASS/列）**：`access01` (199)、`access03` (8)、`access04` (12)、`faccessat01` (3)、`faccessat02` (2)、`openat01` (5)、`openat02` (6)、`readlinkat01` (12)、`fstatat01` (6)；此外 `faccessat201` (7)、`faccessat202` (6) 亦已通过。
  - **唯一失败项 `access02`**（12 TPASS / 4 TFAIL）：全部 `F_OK`/`R_OK`/`W_OK` 及符号链接检查均通过，仅执行 `./file_x` 阶段的 `system()` 触发 `[c-suite] enosys 220`（`clone` `CLONE_VM|CLONE_VFORK`），在 RV musl 报 `ENOSYS (38)`、RV glibc 报 `EPERM (1)`、LA musl 报 `EINVAL (22)`。核实 B PR #77（`codex/b-rusage-access-fsize`）已在双架构补齐 `vfork`，本分支不跨成员合入，待集成验证。
- **已完成的功能与缺陷修复**：
  1. `os/src/disk/vfs.rs`（`access_at`）：补齐不可变文件（`FS_IMMUTABLE_FL`）上的 `W_OK` 检查，返回 `EACCES (-13)`；核对实/有效 UID/GID、`AT_EACCESS`、补充组、root 对无执行位普通文件 `X_OK` 拒绝、`MS_RDONLY`/`MS_NOEXEC` 与路径解析边界无缺陷。
  2. `os/src/disk/vfs/rtc.rs`、`lease.rs`、`rv_socket.rs`：补齐 `O_PATH` 描述符在 `ioctl`、`fcntl(F_SETOWN/F_GETOWN/F_SETSIG/F_GETSIG/F_SETOWN_EX/F_GETOWN_EX/F_SETLEASE/F_GETLEASE)` 与共用 `socket_call` 路径上统一返回 `EBADF`（响应 B #91 协作核对），同时保留 `fstat`/`fstatat(AT_EMPTY_PATH)`/`readlinkat("")`/`fchdir` 等合法操作及既有 `FileObjectId` 与执行保护。
  3. `tests/ext4_host.rs`：新增 `stage4_access_path_resolution_and_opath_semantics` 宿主单测（163/163 通过）。
- **外部依赖阻塞（明确交接 B）**：
  - `access02`：`system("./file_x")` 调用 `clone(220, CLONE_VM|CLONE_VFORK)`，属 B 进程创建/ABI 职责，已由 B PR #77 解决。C 侧不放宽权限检查，不合入 B 分支。
- **提交哈希**：`23f2f09`
- **下一步接续位置**：已进入第四阶段。

## 第四阶段：真实可写 ext2 文件系统与 Overlay 兼容

### 阶段 4A：磁盘格式识别与只读访问

- **当前状态**：已完成并实测通过（宿主 `mke2fs -t ext2` 1/2/4 KiB 镜像全通过）。
- **已完成的功能**：
  1. `os/src/disk/vfs/ext2.rs`（新增）、`os/src/disk/vfs.rs`、`os/src/disk/ext4.rs`：实现真实 ext2 超级块解析与校验（magic `0xEF53`、1/2/4 KiB 块大小、rev 0/1、128/256 B inode、容量边界、特性位检查并严格拒绝含 extents/journal/64-bit/未知 ro_compat 的镜像）、块组描述符表、inode 表解析、直接/单/双/三级间接块寻址、稀疏空洞清零读、线性目录查找与枚举、快/慢符号链接读取、`statfs` 统计，以及 `ext2::FIRST..END`（262,144 个直接映射 VFS inode 区间）。
  2. `tests/ext4_host.rs`：新增 `stage4a_ext2_format_recognition_and_readonly_access` 宿主测试，使用标准 `mke2fs -t ext2`（1024/2048/4096 B 块大小）与 `debugfs` 构建独立临时镜像，验证列目录、小文件、80 KiB 间接块文件、快/慢符号链接字节一致以及 EXT4 镜像拒绝（164/164 通过）。
- **提交哈希**：`79ad526`
- **下一步接续位置**：已进入并完成阶段 4B。

### 阶段 4B：可写基础与空间管理

- **当前状态**：已完成并实测通过（1 KiB / 4 KiB 镜像写入、截断、重挂载、`debugfs` 读回与 `e2fsck -n -f` 全部 0 错误通过）。
- **已完成的功能**：
  1. `os/src/disk/vfs/ext2/write.rs`（新增）与 `os/src/disk/vfs/ext2.rs`：实现块/inode 位图读写与计数维护、块与 inode 分配/释放、直接/单/双/三级间接块按需分配与 `ENOSPC` 回滚、新建文件、覆盖写/跨块写/稀疏空洞清零、截断扩展与释放回收、时间戳与 `i_blocks` 扇区统计维护、以及超级块/块组描述符/设备 `sync`。
  2. `tests/ext4_host.rs`：新增 `stage4b_ext2_writable_files_truncate_remount_and_e2fsck` 宿主测试，在 1024 B 与 4096 B 独立 ext2 镜像上验证 76 KiB 间接块写入、跨块覆盖写、稀疏空洞、截断与间接块全回收、卸载重挂载持久化、宿主 `debugfs cat` 字节一致及 `e2fsck -n -f` 返回 0（165/165 通过）。
- **提交哈希**：`8c5a1e8`
- **下一步接续位置**：已进入并完成阶段 4C。

### 阶段 4C：目录、链接、权限、设备节点与磁盘 xattr

- **当前状态**：已完成并实测通过（166/166 宿主测试通过，全部变更后 `e2fsck -n -f` 退出码 0）。
- **已完成的功能**：
  1. `os/src/disk/vfs/ext2/ops.rs`（新增）与 `os/src/disk/vfs/ext2.rs`：实现 `mkdir`/`rmdir`（`.`/`..`、父链接数维护、空目录检查）、`unlink` 与孤儿 inode 延迟回收（`reclaim_inode`）、硬链接 `link`、快/慢符号链接 `symlink`、`mknod`（FIFO/字符/块/套接字及 Linux `rdev` 编码）、同目录与跨目录 `rename`（含目录祖先环路检测、空目录替换与 `..`/父链接数更新）、`chmod`/`chown`/`set_times`/`fs_flags`，以及真实磁盘 `i_file_acl` 扩展属性块（`EXT2_XATTR_MAGIC` 与 Linux 兼容哈希）。
  2. `tests/ext4_host.rs`：新增 `stage4c_ext2_dirs_links_rename_mknod_xattr_and_e2fsck` 宿主测试，覆盖全部目录/链接/孤儿/重命名/权限/xattr 操作及重挂载持久化，并通过 `e2fsck -n -f` 零错误校验（166/166 通过）。
- **提交哈希**：`be4ca8c`
- **下一步接续位置**：已进入并完成阶段 4D–4F 与 P1 `dio_truncate` 核查。

### 阶段 4D：ext2 设备挂载、完整 VFS 系统调用与信息暴露

- **当前状态**：已完成并实测通过（167/167 宿主测试 + 宿主 `e2fsck -n -f` 零错误 + 来宾实测通过）。
- **已完成的功能**：
  1. **设备接入与实例管理**（`os/src/disk/vfs/blocks.rs`、`mount.rs`、`fs_context.rs`、`ext2.rs`、`loopdev.rs`）：为 `Blocks` 增加独立 `ext2_mounted` 槽位与重叠加锁检查，共用 `block_media()` 适配 `/dev/loop*`、`/dev/ram*` 与 VirtIO 块设备；保留 `/dev/ram0` 原有 Basic FAT32 支持；支持 `mount("ext2")`、`fsopen("ext2")`/`fsconfig`/`fsmount`、`MS_RDONLY`/`MS_NOEXEC`/`MS_NODEV`/`MS_NOSUID`/`MS_REMOUNT`、`user_xattr`/`nouser_xattr`、忙碌挂载点保护（含打开文件、cwd/root、映射引用、loop 后端及嵌套挂载）、失败回滚及卸载后 `sync` 与 `autoclear` 释放。
  2. **完整 VFS 系统调用接入**（`os/src/disk/vfs.rs`、`xattr.rs`、`link.rs`、`rename.rs`、`fifo.rs`、`permissions.rs`、`times.rs`、`rtc.rs`、`handle.rs`、`unix.rs`、`file_copy.rs`、`mapping.rs`、`inotify.rs`）：将 `open`/`openat`/`openat2`/`O_TMPFILE`、`read`/`write`/`pread`/`pwrite`/`readv`/`writev`、`lseek`、`close`、`mkdirat`、`unlinkat`、`renameat`/`renameat2`、`linkat`、`symlinkat`/`readlinkat`、`stat`/`fstat`/`fstatat`/`statx`、`statfs`/`fstatfs`、`getdents64`、`truncate`/`ftruncate`、`chmod`/`chown`、`utimensat`、`mknodat`、`bind(AF_UNIX)`、`setxattr`/`getxattr`/`listxattr`/`removexattr`、`FS_IOC_GETFLAGS`/`FS_IOC_SETFLAGS`、`name_to_handle_at`/`open_by_handle_at`、`copy_file_range`/`sendfile`/`splice`、`fsync`/`fdatasync`/`sync`/`syncfs`/`sync_file_range` 及只读/私有文件映射（`MappingSource::Snapshot`）全部接入真实 ext2；维护 `FileObjectId`、`EXDEV` 跨文件系统检查、打开中的孤儿 inode 保留与最后关闭延迟回收（修正 `free_inode` 无墙钟时的 `i_dtime` 回退值避免与 ext2 孤儿链表字段冲突）。
  3. **真实文件系统信息暴露**（`os/src/disk/vfs/procfs.rs`、`mount.rs`、`statfs.rs`）：在功能完成后，于 `/proc/filesystems` 声明 `ext2` 与 `vfat`，于 `/proc/mounts`、`/proc/self/mountinfo`、`/proc/self/fd/<fd>` 输出真实挂载与 `(deleted)` 路径，于 `/boot/config-<release>` 增加 `CONFIG_EXT2_FS=y`、`CONFIG_EXT2_FS_XATTR=y`，于 `/lib/modules/<release>/modules.builtin` 增加 `kernel/fs/ext2/ext2.ko`，`statfs` 报告 `EXT2_SUPER_MAGIC (0xEF53)` 与真实块/inode 容量。
  4. **宿主一致性验证**（`tests/ext4_host.rs`：`stage4d_ext2_mount_vfs_syscalls_and_e2fsck`）：基于标准 `mke2fs -t ext2 -b 1024` 独立临时镜像经 `/dev/ram1` 执行全套 VFS 挂载、跨块写截断、链接/重命名/xattr/孤儿回收、只读重挂载写拒绝、卸载重挂载持久化及 `e2fsck -n -f`（退出码 0）。
- **提交哈希**：`c035225`

### 阶段 4E：OverlayFS 对 ext2 后端兼容与文件事件通知

- **当前状态**：已完成并实测通过（168/168 宿主测试 + 宿主 `e2fsck -n -f` 零错误 + 来宾实测通过）。
- **已完成的功能**：
  1. **OverlayFS ext2 后端兼容**（`os/src/disk/vfs/overlay.rs`、`ext2/ops.rs`、`statfs.rs`、`vfs.rs`、`permissions.rs`、`times.rs`、`xattr.rs`）：支持 `lowerdir`、`upperdir` 与 `workdir` 位于真实 ext2 挂载之上（保持 `upperdir`/`workdir` 同文件系统 `EINVAL` 校验）；补齐 ext2 upper 上的目录/文件 copy-up、char 0:0 whiteout 遮蔽与清理、`trusted.overlay.opaque` 磁盘 xattr、目录合并枚举与删除、`work/work` 暂存目录创建与卸载清理、`chmod`/`chown`/`utimensat`/`xattr`/`O_TMPFILE`/`truncate`/`rename`/`link` 透传、打开中 unlink 引用保持及释放后 ext2 孤儿回收。
  2. **文件事件通知接入**（`os/src/disk/vfs/inotify.rs`、`vfs.rs`、`rename.rs`、`overlay.rs`、`mount.rs`）：ext2 与 ext2-backed OverlayFS 的创建、删除、重命名、读写、属性变化、打开/关闭、删除自身（`IN_DELETE_SELF`）、`IN_EXCL_UNLINK` 及卸载（`IN_UNMOUNT`/`IN_IGNORED`）统一接入现有 inotify/Dnotify/fanotify 链路。
  3. **宿主一致性验证**（`tests/ext4_host.rs`：`stage4e_overlay_on_ext2_copyup_whiteout_inotify_and_e2fsck`）：验证 ext2 后端 OverlayFS 的跨 FS 校验拒绝、drop_caches + chmod copy-up + inotify 事件、whiteout 遮蔽、打开中 unlink 读取、卸载清理与 `e2fsck -n -f` 零错误。
- **提交哈希**：`742a695`

### 阶段 4F：七项原版 LTP ext2 目标定向验证

环境：原版 QEMU 9.2.1、单核、1 GiB、`pre-20250615` 只读原盘，独立临时回放（不代表正式平台成绩）。

#### 1. C 独立分支（`feat/c-stage4-xattr-dnotify-path-ext2` @ `742a695`，未含 B #77 `vfork` 与 B #92 `execveat`）

| 测例 | RV musl | LA musl | RV glibc | LA glibc | 说明 |
|---|---|---|---|---|---|
| `getxattr03` | **rc=0 (1 TPASS)** | **rc=0 (1 TPASS)** | rc=32 (TCONF) | rc=32 (TCONF) | glibc `tst_cmd` 调用 `vfork` 准备 `mkfs.ext2`（B #77） |
| `mknod07` | **rc=0 (6 TPASS)** | **rc=0 (6 TPASS)** | rc=2 (TBROK) | rc=2 (TBROK) | 同上：`vfork failed`（ENOSYS/EINVAL） |
| `mknodat02` | **rc=0 (9 TPASS)** | **rc=0 (9 TPASS)** | rc=2 (TBROK) | rc=2 (TBROK) | 同上：`vfork failed`（ENOSYS/EINVAL） |
| `inotify03` | **rc=0 (3 TPASS)** | **rc=0 (3 TPASS)** | rc=2 (TBROK) | rc=2 (TBROK) | 同上：`vfork failed`（ENOSYS/EINVAL） |
| `inotify07` | **rc=0 (4 TPASS)** | **rc=0 (4 TPASS)** | rc=2 (TBROK) | rc=2 (TBROK) | 同上：`vfork failed`（ENOSYS/EINVAL） |
| `inotify08` | **rc=0 (3 TPASS)** | **rc=0 (3 TPASS)** | rc=2 (TBROK) | rc=2 (TBROK) | 同上：`vfork failed`（ENOSYS/EINVAL） |
| `execveat03` | rc=2 (TBROK) | rc=2 (TBROK) | rc=2 (TBROK) | rc=2 (TBROK) | ext2 与 overlay 均成功挂载；随后 `tst_resource_copy` 经 `system("cp ...")` 触发 `vfork`（B #77）且用例需要 `execveat`（B #92） |

- C 独立分支上，musl 两条线 **12/12** 非 `execveat03` 目标全部实跑通过（每列 0→**26 TPASS**，0 TFAIL，0 TBROK，0 TCONF）。

#### 2. 本地最小临时组合验证（`742a695` + B #77 `b5e2075` + B #92 `f2302a9`，独立 `/tmp` worktree，验证后已清理，未提交至 C 分支）

| 测例 | 修复前（PR #74 / 4A 前） | RV musl | RV glibc | LA musl | LA glibc |
|---|---|---|---|---|---|
| `getxattr03` | TCONF (0 TPASS) | **rc=0 (1P/0F/0B/0C)** | **rc=0 (1P/0F/0B/0C)** | **rc=0 (1P/0F/0B/0C)** | **rc=0 (1P/0F/0B/0C)** |
| `mknod07` | TBROK ENODEV (0 TPASS) | **rc=0 (6P/0F/0B/0C)** | **rc=0 (6P/0F/0B/0C)** | **rc=0 (6P/0F/0B/0C)** | **rc=0 (6P/0F/0B/0C)** |
| `mknodat02` | TBROK ENODEV (0 TPASS) | **rc=0 (9P/0F/0B/0C)** | **rc=0 (9P/0F/0B/0C)** | **rc=0 (9P/0F/0B/0C)** | **rc=0 (9P/0F/0B/0C)** |
| `inotify03` | TBROK ENODEV (0 TPASS) | **rc=0 (3P/0F/0B/0C)** | **rc=0 (3P/0F/0B/0C)** | **rc=0 (3P/0F/0B/0C)** | **rc=0 (3P/0F/0B/0C)** |
| `inotify07` | TBROK ENODEV (0 TPASS) | **rc=0 (4P/0F/0B/0C)** | **rc=0 (4P/0F/0B/0C)** | **rc=0 (4P/0F/0B/0C)** | **rc=0 (4P/0F/0B/0C)** |
| `inotify08` | TBROK ENODEV (0 TPASS) | **rc=0 (3P/0F/0B/0C)** | **rc=0 (3P/0F/0B/0C)** | **rc=0 (3P/0F/0B/0C)** | **rc=0 (3P/0F/0B/0C)** |
| `execveat03` | TBROK ENODEV (0 TPASS) | **rc=0 (1P/0F/0B/0C)** | **rc=0 (1P/0F/0B/0C)** | **rc=0 (1P/0F/0B/0C)** | **rc=0 (1P/0F/0B/0C)** |
| **合计** | **0/28（0 TPASS）** | **7/7（27 TPASS）** | **7/7（27 TPASS）** | **7/7（27 TPASS）** | **7/7（27 TPASS）** |

- **28/28 目标组合全通过**（合计 **108 TPASS**，0 TFAIL，0 TBROK，0 TCONF），全部进入真实 ext2 格式化、挂载、断言与卸载流程；`execveat03` 四组均打印 `execveat_child.c:17: TPASS: execveat_child run as expected` 并干净卸载 `mntpoint/ovl` 与 `mntpoint`。
- 已知外部依赖阻塞项 `getxattr04`（缺 `mkfs.xfs`）与 `getxattr05`（编译期缺 `<sys/xattr.h>`/`<sys/acl.h>`）按约定不处理。

## P1：B #102 `dio_truncate` 普通文件 `SEEK_SET` 专项核查与优化

- **核查结论**：
  1. **proc 快照**：C 第三阶段已采用 `begin_lazy_proc()` / `EPROC_STALE` 按需懒快照，syscall 62（`lseek`）在非 procfs fd 上已完全不触发进程表快照（覆盖 B #102 的 `needs_proc_snapshot` `61..=70` 改动，不重复实现）。
  2. **元数据与 inode 查询**：核查发现原 `FileState::seek` 在普通文件 `SEEK_SET`/`SEEK_CUR` 上仍对 RAM 文件调用 `ram.borrow().seek_info(inode)` 查询 `(is_dir, size)`，对 ext2/ext4/fat/overlay 文件调用 `self.metadata(fs, inode)`（ext2 甚至会读盘）；同时 `SEEK_SET`/`SEEK_CUR` 并不需要文件长度。
- **最小修复**（`os/src/disk/vfs.rs`、`os/src/disk/vfs/handle.rs`）：
  - 在 `OpenFile` 增加 `regular_seek: bool`（仅对非 procfs、非设备的普通文件打开置位，利用既有结构体填充不增加内存占用）。
  - `seek()` 在 `file.regular_seek && whence <= 1` 时直接基于 `0` 或 `file.offset` 进行有符号溢出与 `[0, i64::MAX]` 范围校验并更新 `self.files[slot].offset`，零 `RefCell` 借用、零 inode/元数据查询、零路径解析；`SEEK_END`/`SEEK_DATA`/`SEEK_HOLE`、目录、`O_PATH`、管道及动态 procfs 文件保持原有完整语义。
  - 宿主单测：`tests/ext4_host.rs` 新增 `stage4_regular_seek_fast_path_and_edge_cases`（同步更新 `basic_ramdisk_fat32_mount_lifecycle_and_errors` 校验 FAT32 挂载为 ext2 返回 `EINVAL`、不支持的 `xfs` 返回 `ENODEV`；全部 **169/169** 宿主单测通过，`make fmt` 与 RV/LA `clippy -D warnings` 通过）。
- **LA 定向对比（QEMU 9.2.1，单核 1 GiB，`user_timeout_ms=90000`）**：
  - 基线（`742a695`）：LA musl `rc=0`（1 TPASS，约 `81.61s`）、LA glibc `rc=0`（1 TPASS，约 `78.52s`）。
  - 优化后（`0dd1a5e`）：LA musl `rc=0`（1 TPASS，约 `84.71s`）、LA glibc `rc=0`（1 TPASS，约 `78.78s`）。
  - **终止判定**：C 侧 `lseek` 的 proc 快照与 `SEEK_SET`/`SEEK_CUR` 重复元数据/inode 查询已彻底消除；LA `dio_truncate` 剩余 ~80s 耗时（超出原序 12s 单题限时）属于 16 并发读进程下的 LA 陷入返回/调度/数据拷贝开销，不属于 C 文件定位路径，按约定在此终止不继续扩张性能改动。
- **提交哈希**：`0dd1a5e`

## 与 A/B 最新 PR 的兼容性注意事项

1. **B #99（`codex/b-config-events`）**：集成时保留 B 的 `/boot/config-<release>` `seed_config` 与 C 的 procfs `/boot/config-<release>` 合并配置项（同时保留 `CONFIG_EVENTFD=y`、`CONFIG_DNOTIFY=y`、`CONFIG_EXT2_FS=y`、`CONFIG_EXT2_FS_XATTR=y` 等真实支持项），并保留 `/proc/<pid>/status` 中真实 `CapBnd`。
2. **A #101（`codex/a-la-float-io`）**：A 在 `vfs.rs`/`ram.rs` 新增 LA `resident_io` 小块读写快速路径，集成时注意该路径仅针对无监听、无映射、无标志的普通 RAM 文件（已校验 `inode >= FIRST_INODE` 与 `!inotifies.has_watches()`）；合入 C 第四阶段后须同时增加 `!self.fanotifies.has_marks() && !self.dnotifies.has_watches()` 保护，避免绕过 Dnotify/fanotify 事件分发，且不得作用于 ext2/overlay/设备节点。
3. **B #102（`codex/b-ltp-clock`）**：B 的 `needs_proc_snapshot` 对 `61..=70`（含 `lseek`）跳过快照，与 C 第三阶段 `begin_lazy_proc()` 同目标；集成时优先保留 C 的按需 `EPROC_STALE` 机制并叠加本 PR 的 `OpenFile::regular_seek` 快速路径。
4. **A #101 与 B #102 的 LA 页表复用集成风险**：C 本轮仅通过 `MappingSource::Snapshot` 为 ext2 只读/私有映射提供只读页缓冲，未修改两架构页表管理与 TLB 刷新代码；合入 A/B LA 页表复用后需由集成验证确认 `MappingSource` 映射失效与释放时序。
5. **B #77（`vfork`）与 B #92（`execveat`）**：集成时将 B #92 的 `load_exec_at` / `exec_target` 与 C 的 `check_exec_no_writers`（`FileObjectId` + overlay upper 别名 + `mapping_refs.opened_for_write`）及 `identity.fs_id` 合并，即可四组合全量解锁上述 7 项 LTP 用例。

## 剩余未完成与待集成事项

- **本轮指定四项任务（阶段 4D、阶段 4E、阶段 4F 七项目标 LTP、P1 `dio_truncate` 核查）均已完成并达到本轮终止条件**。
- **待团队集成验收项（不属 C 独立分支范围）**：
  1. 与 B #77（`vfork`）和 B #92（`execveat`）正式合入主线后，完成 glibc 四组合及 `execveat03` 的集成验收（本地临时组合已实测 28/28 通过）。
  2. 与 B #99、A #101、B #102 合入时，按上述兼容性清单核对 `/boot/config-*`、`resident_io` 事件监听守卫与 LA 页表映射失效时序。
  3. 历史测试盘中与本轮无关或外部依赖项：`getxattr04`（缺少 `mkfs.xfs`）、`getxattr05`（编译期缺少 `<sys/xattr.h>`/`<sys/acl.h>`）按约定不处理；LA `dio_truncate` 剩余调度/陷入耗时由后续整体性能工作评估。
