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
- **下一步接续位置**：进入第二阶段（Dnotify 目录事件通知：`fcntl(F_NOTIFY)`、目录事件分发、信号投递与 `CONFIG_DNOTIFY=y`）。
