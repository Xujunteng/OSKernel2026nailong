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
- **下一步接续位置**：进入阶段 4D（设备挂载、`/proc/filesystems`、`/proc/mounts` 与完整 VFS 系统调用接入）。
