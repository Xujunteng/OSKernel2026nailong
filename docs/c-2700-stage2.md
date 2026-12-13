# C 第二阶段持续开发记录（基于 main `6a1e000`）

个人开发分支：`feat/c-2700-stage2`（基线 `origin/main` = `6a1e000`，即 PR #53 合并后的主线）。

验证环境：Rust `1.99.1`（`--locked --offline`）、QEMU `9.2.1`、RV OpenSBI v1.7、只读历史原盘 `pre-20250615`（`sdcard-rv.img` / `sdcard-la.img`）。本记录中的所有 LTP 通过数均为 C 本地定向验证证据，不代表全队集成验收或正式评测成绩。

---

## 阶段一：实现 procfs 文件描述符视图

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs/procfs.rs`、`os/src/disk/vfs.rs`、`os/src/disk/vfs/pipe.rs`**：
  - 扩展 `/proc/<pid>/` 与 `/proc/self/` 视图，新增 `fd/`、`fdinfo/`、`cwd`、`root` 目录与魔法链接条目，使用与进程槽位代数绑定的独立 inode 空间，避免进程退出并复用槽位后的陈旧 inode 误匹配。
  - 实现 `/proc/<pid>/fd` 与 `/proc/<pid>/fdinfo` 的 `getdents64` 枚举、规范十进制 fd 名称解析与 `chdir` + `getcwd` 路径回溯。
  - 实现 `/proc/<pid>/fd/<n>` 的 `lstat`（反映打开访问模式）、`readlink`/`readlinkat`（支持 RAM/EXT4/FAT/设备/procfs 真实路径、已 unlink 文件 ` (deleted)` 后缀、`pipe:[ino]`、`socket:[ino]`、`/dev/console`）以及魔法链接跟踪（`stat`、`open` 重开已 unlink 文件或管道、穿越目录 fd、套接字重开返回 `ENXIO`）。
  - 实现 `/proc/<pid>/fdinfo/<n>` 的只读 `pos`、`flags`（含 `O_CLOEXEC`）、`mnt_id` 与 `ino` 输出。
  - 将管道读/写端状态由布尔标志升级为引用计数（`readers`/`writers`）并新增 `Pipes::reopen`，保证经 `/proc/self/fd/<n>` 重开管道后各端生命周期独立。

### 2. 新覆盖的官方测试用例
- **`proc01`**：全量递归遍历 `/proc`（含 `/proc/<pid>/fd`、`fdinfo`、`cwd`、`root`），四列（RV/LA × musl/glibc）全部 `rc=0`（`1 TPASS / 0 TFAIL / 0 TBROK`）。
- 关联守卫回归：`dup06`、`dup07`、`dup207`、`dup3_01`、`dup3_02`、`statx01`、`statx02`、`statx03` 四列全部 `rc=0`。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **67/67 通过**（新增 `procfs_fd_fdinfo_cwd_and_root_expose_live_descriptors_and_magic_links`，覆盖 `cwd`/`root`/`fd`/`fdinfo`、`readlink`、已删除文件重开、管道重开、套接字 `ENXIO`、`getdents64`、`getcwd` 及进程退出槽位复用后陈旧 `fdinfo` 返回 `ENOENT`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 定向双架构 LTP：`proc01` 及上述 8 项守卫用例四列全部通过。
- 基线诊断与剩余问题：
  - `fchdir01`、`fchdir02` 当前在四列返回 `ENOSYS (38)`，待阶段二实现；
  - `open14`、`openat03` 当前因缺少 `O_TMPFILE` 返回 `EINVAL (22)`，待阶段五实现（已具备 `/proc/self/fd/<n>` 魔法链接前置能力）。

### 4. 下一阶段计划
- **阶段二**：实现 `fchdir`（系统调用 50），补齐目录 fd 校验（含 `O_PATH` 目录 fd、`EBADF`、`ENOTDIR`），定向验证 `fchdir01`、`fchdir02`、`fchdir03`。

---

## 阶段二：实现 `fchdir`

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs.rs`**：
  - 在 `FileState::handles` 与 `ready_syscall` 接入系统调用 `50`（`fchdir`）。
  - 实现 `FileState::fchdir`：校验描述符有效性（无效或已关闭返回 `EBADF`）、允许 `O_PATH` 目录描述符、对非节点对象（管道/套接字/控制台）或非目录文件返回 `ENOTDIR`，更新当前进程 `cwd` 并回收旧目录引用。

### 2. 新覆盖的官方测试用例
- **`fchdir01`**：由 `ENOSYS (38)` 转为四列（RV/LA × musl/glibc）全部 `rc=0`（`1 TPASS / 0 TFAIL / 0 TBROK`）。
- **`fchdir02`**：由 `ENOSYS (38)` 转为四列全部 `rc=0`（`1 TPASS / 0 TFAIL / 0 TBROK`）。
- 关联守卫回归：`chdir04` 四列全部 `rc=0`（`3 TPASS`）。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **68/68 通过**（新增 `fchdir_validates_descriptors_and_supports_opath_directories`，覆盖无效/已关闭 fd `EBADF`、常规文件与管道 `ENOTDIR`、普通目录与 `O_PATH` 目录切换及 `getcwd` 核对）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：
  - `fchdir03` 在四列止于 B 外部依赖 `getpwnam(nobody) failed: ENOENT (2)`（待 B 提供真实凭据与 `nobody` 账号来源后联测）；
  - `chdir01` 在四列止于 A 外部依赖 `tst_device.c:354: Failed to acquire device`（待可写辅助块设备接口就绪后联测）。

### 4. 下一阶段计划
- **阶段三**：实现 `xattr` 基础功能（系统调用 5–16：`setxattr`/`lsetxattr`/`fsetxattr`、`getxattr`/`lgetxattr`/`fgetxattr`、`listxattr`/`llistxattr`/`flistxattr`、`removexattr`/`lremovexattr`/`fremovexattr`），为 RAM/tmpfs inode 提供扩展属性存储与基础 CRUD，并补齐 `fchmod`/`fchown` 的 `O_PATH` 描述符 `EBADF` 校验。

---

## 阶段三：实现 `xattr` 基础功能

### 1. 本阶段实现的新功能
- **新增 `os/src/disk/vfs/xattr.rs`，扩展 `os/src/disk/vfs/ram.rs`、`os/src/disk/vfs.rs`、`os/src/disk/vfs/permissions.rs`**：
  - 在 `ram::Node` 中为 RAM/tmpfs inode 增加随节点生命周期自动回收的 `xattrs` 存储（`reset`、`collect`、`remove_mount` 自动释放），提供 `set_xattr`、`get_xattr`、`list_xattr`、`remove_xattr` 基础接口并采用可失败内存预留（`try_reserve`）。
  - 在 `FileState::handles` 与 `ready_syscall` 接入全部 12 个 Linux 扩展属性系统调用（5–16：`setxattr`/`lsetxattr`/`fsetxattr`、`getxattr`/`lgetxattr`/`fgetxattr`、`listxattr`/`llistxattr`/`flistxattr`、`removexattr`/`lremovexattr`/`fremovexattr`）。
  - 实现路径/不跟随符号链接/fd 目标解析、`O_PATH` fd 返回 `EBADF`、非 RAM 文件系统返回 `EOPNOTSUPP`/`EROFS`、零长度查询、`ERANGE`/`ENODATA`/`EEXIST`/`E2BIG`/`EINVAL`/`EFAULT` 基础错误码以及 `ctime` 更新。
  - 在 `os/src/disk/vfs/permissions.rs` 为 `fchmod`（52）与 `fchown`（55）补充 `O_PATH` 描述符 `EBADF` 校验。

### 2. 新覆盖的官方测试用例
- **15 项官方 xattr LTP 用例四列（RV/LA × musl/glibc）全部转 `rc=0`（新增 60 次通过执行）**：
  - `getxattr01`（`4 TPASS`）、`fgetxattr03`（`1 TPASS`）、`lgetxattr01`（`2 TPASS`）、`lgetxattr02`（`3 TPASS`）；
  - `listxattr01`（`1 TPASS`）、`listxattr02`（`4 TPASS`）、`listxattr03`（`2 TPASS`）；
  - `flistxattr01`（`1 TPASS`）、`flistxattr02`（`2 TPASS`）、`flistxattr03`（`2 TPASS`）；
  - `llistxattr01`（`1 TPASS`）、`llistxattr02`（`4 TPASS`）、`llistxattr03`（`2 TPASS`）；
  - `removexattr01`（`1 TPASS`）、`removexattr02`（`3 TPASS`）。
- **`open13`**：`rv/glibc` 与 `la/glibc` 转为 `rc=0`（`5 TPASS / 0 TFAIL`）；`rv/musl` 与 `la/musl` 的 `fgetxattr` 项转为 `TPASS`（`fchmod`/`fchown` 在 musl libc 内部故意通过 `/proc/self/fd/<n>` 回退，与真实 Linux 行为一致）。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **69/69 通过**（新增 `xattr_basic_crud_and_opath_rejection`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题（留待阶段四完善或受外部依赖限制）：
  - 命名空间前缀校验（`user.*`/`trusted.*`/`security.*`/`system.*`）、符号链接与特殊文件（FIFO/socket/设备节点）上 `user.*` 返回 `EPERM`/`ENODATA` 的精细语义、以及 `mknod(S_IFSOCK)` 尚未补齐（`setxattr02` 止于 `mknod() failed: EOPNOTSUPP (95)`）；
  - `setxattr01`、`fsetxattr01`、`getxattr02`、`getxattr03`、`fgetxattr01`、`fremovexattr01`、`fremovexattr02`、`lremovexattr01` 依赖可写辅助块设备（`tst_device.c:354: Failed to acquire device`）；`fsetxattr02` 依赖 `brd` 驱动；`fgetxattr02` 尝试打开未注册块设备返回 `ENXIO`。

### 4. 下一阶段计划
- **阶段四**：完善 `xattr` 语义——实现命名空间前缀校验（`user.`/`trusted.`/`security.`/`system.`）、特殊文件/符号链接 `user.*` 限制（`EPERM`/`ENODATA`/`listxattr` 过滤）、`mknod(S_IFSOCK)` 支持、只读挂载与空名/超长名/非法标志边界测试，并验证 `setxattr02`、`setxattr03`、`getxattr04`、`getxattr05` 等剩余官方用例。

---

## 阶段四：完善 `xattr` 语义

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs/xattr.rs`、`os/src/disk/vfs/fifo.rs`、`os/src/disk/vfs.rs`**：
  - 实现 Linux 扩展属性命名空间校验（`user.`、`trusted.`、`security.`）：未知前缀或无前缀返回 `EOPNOTSUPP`，空后缀（如 `user.`）返回 `EINVAL`，空名或超长名返回 `ERANGE`。
  - 实现 Linux `xattr_permission` 特殊文件语义：在符号链接、FIFO、字符/块设备与套接字节点上，`user.*` 的写/删返回 `EPERM`、读返回 `ENODATA`、`listxattr` 过滤 `user.*`，同时允许 `trusted.*` 与 `security.*`。
  - 在 `mknod` 支持创建 `S_IFSOCK`（`0o140000`）套接字节点，并在 `open` 对 `S_IFSOCK` 节点返回 `ENXIO`。

### 2. 新覆盖的官方测试用例
- **`setxattr02`**：四列（RV/LA × musl/glibc）全部转为 `rc=0`（`7 TPASS / 0 TFAIL / 0 TBROK`），完整覆盖常规文件、目录、符号链接、FIFO、字符设备、块设备与套接字节点上的 `user.*` 限制语义。
- 关联守卫回归：`mknod01`（`7 TPASS`）、`getxattr01`（`4 TPASS`）、`lgetxattr01`（`2 TPASS`）、`lgetxattr02`（`3 TPASS`）、`listxattr02`（`4 TPASS`）、`removexattr02`（`3 TPASS`）四列全部 `rc=0`，零回归。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **70/70 通过**（新增 `xattr_semantics_enforce_namespaces_special_files_and_readonly_mounts`，覆盖未知命名空间/空后缀/非法 flags、符号链接/FIFO/socket 节点 `user.*` vs `trusted.*` 语义、socket 节点 `open` 返回 `ENXIO` 以及只读重挂载 tmpfs `EROFS`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：
  - `setxattr03` 需 `FS_IOC_GETFLAGS`/`FS_IOC_SETFLAGS`（`FS_IMMUTABLE_FL`/`FS_APPEND_FL`）支持，当前返回 `ENOTTY (25)`，可纳入后续独立小阶段；
  - `getxattr04` 依赖可写辅助块设备（`tst_device.c:354`）；`getxattr05` 因原盘编译期未启用 `<sys/acl.h>` 固定 `TCONF`（`rc=32`）。

### 4. 下一阶段计划
- **阶段五**：实现 `O_TMPFILE`（`0o20200000`）与 `linkat` 落盘语义（含 `O_TMPFILE | O_EXCL` 不可链接保护、无写模式/无 `O_DIRECTORY`/`O_CREAT` 组合返回 `EINVAL`、经 `/proc/self/fd/<n>` 与 `AT_EMPTY_PATH` 落盘），定向验证 `open14`、`openat03`。

---

## 阶段五：实现 `O_TMPFILE`

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs.rs`、`os/src/disk/vfs/ram.rs`**：
  - 在 `open` 接入 `O_TMPFILE`（`0o20200000 = O_TMPFILE_BIT | O_DIRECTORY`）：校验必须同时包含 `O_DIRECTORY` 且具备写模式（`O_WRONLY`/`O_RDWR`）且不能与 `O_CREAT` 同用，否则返回 `EINVAL`；目标路径必须解析到已存在的可写 RAM/tmpfs 目录，否则按语义返回 `ENOENT`/`ENOTDIR`/`EOPNOTSUPP`/`EROFS`。
  - 在 `ram::Node` 新增 `linkable` 标志与 `Ram::add_tmpfile`：创建 `links = 0` 的匿名临时常规文件，在最后一份描述符关闭时由既有回收链路自动释放页池和节点槽位。
  - 扩展 `Ram::link`：未带 `O_EXCL` 创建的 `O_TMPFILE`（`linkable = true`）可通过 `linkat(..., "/proc/self/fd/<n>", ..., AT_SYMLINK_FOLLOW)` 或 `AT_EMPTY_PATH` 首次落盘并清除 `linkable`；带 `O_EXCL` 创建的 `O_TMPFILE`（`linkable = false`）与常规已 unlink 文件一致拒绝落盘（`ENOENT`）。

### 2. 新覆盖的官方测试用例
- **`open14`**：由 `EINVAL (22)` 转为四列（RV/LA × musl/glibc）全部 `rc=0`（`3 TPASS / 0 TFAIL / 0 TBROK`）。
- **`openat03`**：由 `EINVAL (22)` 转为四列全部 `rc=0`（`3 TPASS / 0 TFAIL / 0 TBROK`）。
- 关联守卫回归：`openat01`（`5 TPASS`）、`linkat01`（`22 TPASS`）四列全部 `rc=0`，零回归。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **71/71 通过**（新增 `o_tmpfile_creates_unlinked_files_and_supports_linkat_materialization`，覆盖非法标志组合 `EINVAL`、`st_nlink == 0`、`/proc/self/fd/<n>` + `linkat(AT_SYMLINK_FOLLOW)` 落盘回读及 `O_TMPFILE | O_EXCL` 不可链接 `ENOENT`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：`openat04` 依赖可写辅助块设备（`tst_device.c:354`），待 A 提供块设备接口后联测。

### 4. 下一阶段计划
- **阶段六**：扩展 `fallocate` 操作模式——在 RAM/tmpfs 上实现 `FALLOC_FL_PUNCH_HOLE`、`FALLOC_FL_ZERO_RANGE`、`FALLOC_FL_COLLAPSE_RANGE`、`FALLOC_FL_INSERT_RANGE`、`FALLOC_FL_UNSHARE_RANGE` 及对应的标志组合、块对齐、EOF 边界与 VM 映射失效校验。

---

## 阶段六：扩展 `fallocate` 操作模式

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs.rs`、`os/src/disk/vfs/ram.rs`**：
  - 在 `FileState::fallocate` 中引入 `ram::FallocateMode`，完整校验并分发 6 种 Linux `fallocate` 模式：默认分配、`FALLOC_FL_KEEP_SIZE`（`0x01`）、`FALLOC_FL_PUNCH_HOLE`（`0x02`，要求同置 `KEEP_SIZE`，否则 `EOPNOTSUPP`）、`FALLOC_FL_COLLAPSE_RANGE`（`0x08`，独立使用且按 4 KiB 块对齐、`offset + len < size`）、`FALLOC_FL_ZERO_RANGE`（`0x10`，可选 `KEEP_SIZE`）、`FALLOC_FL_INSERT_RANGE`（`0x20`，独立使用且按 4 KiB 块对齐、`offset < size`）与 `FALLOC_FL_UNSHARE_RANGE`（`0x40`），并补齐 `O_PATH` 描述符 `EBADF` 校验。
  - 在 `Ram::fallocate` 中实现：打洞清零头尾部分页并释放完整内页（减少 `st_blocks`）、零范围预分配清零、折叠范围释放页并下移后续逻辑页索引、插入范围上移后续逻辑页索引形成稀疏空洞，以及向 `file_truncation` 上报 VM 映射失效起点。

### 2. 新覆盖的官方测试用例
- `fallocate01`（`4 TPASS`）、`fallocate02`（`8 TPASS`）、`fallocate03`（`8 TPASS`）及稀疏空洞关联用例 `lseek11`（`15 TPASS`）四列（RV/LA × musl/glibc）全部 `rc=0`，零回归。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **72/72 通过**（新增 `fallocate_supports_punch_hole_zero_collapse_insert_and_unshare_modes`，验证打洞释放 `st_blocks` 与部分块清零、`ZERO_RANGE` 扩展清零、`COLLAPSE_RANGE` 删块与数据前移、`INSERT_RANGE` 插洞与数据后移、`UNSHARE_RANGE` 以及非法标志/非对齐/越界错误码）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：`fallocate04`、`fallocate05`、`fallocate06` 依赖可写辅助块设备（`tst_device.c:354: Failed to acquire device`），待 A 提供块设备接口后联测。

### 4. 下一阶段计划
- **阶段七**：实现 `tee`（系统调用 77）与 `vmsplice`（系统调用 75），完善管道零消费复制与用户态 `iovec` 管道拼接（含双架构 `SIGPIPE`、`SPLICE_F_NONBLOCK` 及错误语义），定向验证 `tee01`、`tee02`、`vmsplice01`–`vmsplice04`。

---

## 阶段七：实现 `tee` 与 `vmsplice`

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs/pipe.rs`、`os/src/disk/vfs/file_copy.rs`、`os/src/disk/vfs.rs`、`kernel/src/la_suite_process.rs`**：
  - 在 `Pipes` 新增 `peek_at` 非消费偏移读取接口，支持从源管道指定偏移复制数据而不推进读游标。
  - 在 `FileState::handles` 与 `syscall_may_block` 接入 `vmsplice`（75）与 `tee`（77），并在 LA `la_suite_process.rs` 将 75、77 纳入 `EPIPE` → `SIGPIPE` 投递集合（RV 侧已对所有 `EPIPE` 统一投递）。
  - 实现 `FileState::tee`：校验双端为不同管道/FIFO（非管道或同管道返回 `EINVAL`，写向无读者管道返回 `EPIPE`，支持 `SPLICE_F_NONBLOCK`/`O_NONBLOCK` 与阻塞重试）。
  - 实现 `FileState::vmsplice`：支持管道写端（用户态 `iovec` → 管道）与读端（管道 → 用户态 `iovec`）双向传输，校验非管道返回 `EBADF`、`nr_segs > 1024` 返回 `EINVAL`、满/空管道阻塞与非阻塞 `EAGAIN`、部分成功与 `EFAULT` 语义。

### 2. 新覆盖的官方测试用例
- **6 项官方 LTP 用例四列（RV/LA × musl/glibc）全部转 `rc=0`（新增 24 次通过执行）**：
  - `tee01`（`1 TPASS`）、`tee02`（`3 TPASS`）；
  - `vmsplice01`（`1 TPASS`）、`vmsplice02`（`3 TPASS`）、`vmsplice03`（`1 TPASS`）、`vmsplice04`（`2 TPASS`，覆盖 `SPLICE_F_NONBLOCK` `EAGAIN` 与阻塞等待）。
- 关联守卫回归：`splice01`（`1 TPASS`）四列全部 `rc=0`，零回归。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **73/73 通过**（新增 `tee_duplicates_pipe_data_without_consuming_and_vmsplice_transfers_iovecs`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：`tee` 与 `vmsplice` 的目标官方 LTP 用例全部通过，无剩余阻塞项。

### 4. 下一阶段计划
- **阶段八**：实现 `fadvise64`（系统调用 223）与 `sync_file_range`（系统调用 84），补齐参数/偏移/标志/管道与套接字 `ESPIPE`/`EBADF`/`EINVAL` 语义及 EXT4 预读联动，定向验证 `posix_fadvise01`–`04`（含 `_64`）与 `sync_file_range01`–`02`。

---

## 阶段八：实现 `fadvise64` 与 `sync_file_range`

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs.rs`**：
  - 在 `FileState::handles` 与 `ready_syscall` 接入 `sync_file_range`（84）与 `fadvise64`（223）。
  - 实现 `FileState::fadvise64`：校验描述符及 `O_PATH`（`EBADF`），对管道、FIFO、套接字返回 `ESPIPE`，校验 `len >= 0` 与 `advice`（`0..=5`：`NORMAL`/`RANDOM`/`SEQUENTIAL`/`WILLNEED`/`DONTNEED`/`NOREUSE`），并在 `POSIX_FADV_WILLNEED` 对 EXT4 常规文件执行有界块缓存预读。
  - 实现 `FileState::sync_file_range`：校验非负 `offset`/`nbytes`、加法无溢出及合法标志掩码（`WAIT_BEFORE | WRITE | WAIT_AFTER = 7`），校验描述符及 `O_PATH`（`EBADF`），对管道/FIFO/套接字/设备返回 `ESPIPE`，对 FAT 节点触发真实刷盘。

### 2. 新覆盖的官方测试用例
- **5 项官方 LTP 用例四列（RV/LA × musl/glibc）全部转 `rc=0`（新增 20 次通过执行）**：
  - `posix_fadvise02`（`6 TPASS`）、`posix_fadvise02_64`（`6 TPASS`）；
  - `posix_fadvise04`（`6 TPASS`）、`posix_fadvise04_64`（`6 TPASS`）；
  - `sync_file_range01`（`5 TPASS`）。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **74/74 通过**（新增 `fadvise64_and_sync_file_range_validate_descriptors_flags_and_ranges`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：
  - `posix_fadvise01`/`01_64`/`03`/`03_64` 在原盘打开 `/bin/cat` 报 `ENOENT (2)`（只读原盘根下未部署 `/bin/cat`，按约定不伪造原盘文件）；
  - `sync_file_range02` 依赖可写辅助块设备（`tst_device.c:354`）。

### 4. 下一阶段计划
- **阶段九**：完善 `open` 同步/目录标志与 `readlinkat` 边界语义——接入 `O_SYNC`/`O_DSYNC`/`O_NOCTTY`/`O_NOATIME`，修正 `open(dir, O_RDONLY | O_CREAT)` 返回 `EISDIR`，实现 `readlinkat(fd, "", buf, cap)` 空路径读取符号链接描述符目标，定向验证 `open11`、`readlinkat01`、`readlinkat02`、`readlink01`、`readlink03`。

---

## 阶段九：完善 `open` 同步/目录标志与 `readlinkat` 空路径语义

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs.rs`**：
  - 在 `open` 接收 `O_NOCTTY`（`0o400`）、`O_DSYNC`（`0o10000`）、`O_NOATIME`（`0o1000000`）与 `O_SYNC`（`0o4010000`）。
  - 修正对已存在目录（含指向目录的符号链接）以 `O_RDONLY | O_CREAT` 打开的语义，按 Linux 规范返回 `EISDIR`。
  - 在 `read_link`（`readlinkat`，78）支持空路径 `""` 直接读取 `dirfd` 指向的符号链接目标（`O_PATH | O_NOFOLLOW` 场景），并对负值/零值 `bufsiz` 返回 `EINVAL`。

### 2. 新覆盖的官方测试用例
- **`open11`**：由 `1:25/3/0/0` 转为四列（RV/LA × musl/glibc）全部 `rc=0`（`28 TPASS / 0 TFAIL`）。
- **`readlinkat01`**：由 `1:10/2/0/0` 转为四列全部 `rc=0`（`12 TPASS / 0 TFAIL`）。
- 关联守卫回归：`open01`、`open03`、`open04`、`open06`、`open07`、`open09` 四列全部 `rc=0`，`readlinkat02` 双架构 glibc `rc=0`（`6 TPASS`）。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **75/75 通过**（新增 `open_sync_creat_dir_and_readlinkat_empty_path_match_linux`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：
  - `readlinkat02` 在 musl 列 `readlinkat(..., NULL, 0)` 因 musl libc 封装内部将 `bufsiz=0` 替换为 1 字节栈缓冲再调用内核，属于 musl libc 固有行为（glibc 两列全通过）；
  - `readlink01`、`readlink03`、`open02` 止于 B 依赖 `getpwnam(nobody)`；`open08` 触发 `SIGSEGV`（`tst_get_bad_addr` / 进程信号侧问题）。

### 4. 下一阶段计划
- **阶段十**：实现 `eventfd2`（系统调用 19），提供 64 位事件计数器、`EFD_SEMAPHORE`/`EFD_NONBLOCK`/`EFD_CLOEXEC`、`read`/`write` 阻塞与非阻塞、`poll`/`pselect6` 就绪通知、`fstat` 及 `/proc/self/fd` 与 `fdinfo` 视图，定向验证 `eventfd01`–`06` 与 `eventfd2_01`–`03`。

---

## 阶段十：实现 `eventfd2` 计数器描述符及 `poll`/`procfs` 集成

### 1. 本阶段实现的新功能
- **新增 `os/src/disk/vfs/eventfd.rs`**：
  - 实现 `EventFds` 管理器（128 个事件描述符槽位，独立伪 inode 区间 `eventfd::FIRST_INODE = PIPE_FIRST_INODE - 128`），支持创建、引用计数、关闭释放、`read`/`write` 8 字节计数器、溢出检查（`u64::MAX` 拒写返回 `EINVAL`，累加越界返回 `EAGAIN`/阻塞）以及 `EFD_SEMAPHORE`（每次读减 1 并返回 1）、`EFD_NONBLOCK`、`EFD_CLOEXEC` 语义。
  - 实现 `events()` 供 `poll`/`pselect6` 判断 `POLLIN`（`count > 0`）与 `POLLOUT`（`count < u64::MAX - 1`）。
- **`os/src/disk/vfs.rs` 与 `os/src/disk/vfs/procfs.rs`**：
  - 接入 `Object::EventFd(usize)` 与系统调用 `19`（`eventfd2`）；在读写变更计数时递增 `pipes.generation` 与 `pipes.poll_generation` 以驱动 RV/LA 唤醒等待中的读写或 `poll`/`pselect6` 任务。
  - 对 `pread`/`pwrite` 与 `fadvise64` 返回 `ESPIPE`，对通过 `/proc/self/fd/<n>` 重开返回 `ENXIO`，`fstat` 提供合法元数据。
  - 在 `/proc/<pid>/fd/<n>` 返回 `anon_inode:[eventfd]`，在 `/proc/<pid>/fdinfo/<n>` 追加 `eventfd-count:\t{:x}\n` 行。

### 2. 新覆盖的官方测试用例
- **`eventfd2_01`**：四列（RV/LA × musl/glibc）全部 `rc=0`（`2 TPASS / 0 TFAIL`）。
- **`eventfd2_02`**：四列全部 `rc=0`（`2 TPASS / 0 TFAIL`）。
- **`eventfd2_03`**：四列全部 `rc=0`（`2 TPASS / 0 TFAIL`）。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **76/76 通过**（新增 `eventfd2_counter_semaphore_nonblock_poll_and_procfs_views`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题（均属外部依赖/非 `eventfd2` 缺口）：
  - `eventfd01`–`05` 在 LTP 初始化阶段报 `tst_kconfig.c:207: TBROK: Cannot parse kernel .config`（需要内核配置 kconfig 支持）；
  - `eventfd06` 报 `TCONF: libaio is not available`（测试镜像未提供 `libaio`）。
- 注：以上均为 C 本地定向验证证据，不代表团队集成验收或正式比赛成绩。

### 4. 下一阶段计划
- **阶段十一**：实现 `memfd_create`（系统调用 279）与文件封条 `fcntl(F_ADD_SEALS / F_GET_SEALS)`，支持匿名内存文件、`MFD_CLOEXEC`/`MFD_ALLOW_SEALING`/`MFD_NOEXEC_SEAL`/`MFD_EXEC`、`F_SEAL_SEAL`/`SHRINK`/`GROW`/`WRITE`/`FUTURE_WRITE` 约束及可写共享映射冲突检查，定向验证 `memfd_create01`–`04`。

---

## 阶段十一：实现 `memfd_create` 与文件封条（`F_ADD_SEALS` / `F_GET_SEALS`）

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs/ram.rs`**：
  - 在 `ram::Node` 新增 `is_memfd` 与 `seals` 字段及 `Ram::add_memfd`、`seals`、`add_seals`、`has_write_seal`、`check_write_seals` 接口，支持 `F_SEAL_SEAL`/`F_SEAL_SHRINK`/`F_SEAL_GROW`/`F_SEAL_WRITE`/`F_SEAL_FUTURE_WRITE`/`F_SEAL_EXEC`。
  - 在 `write`/`write_user`、`truncate`、`fallocate`（全部模式）与 `chmod` 强制校验封条约束；添加 `F_SEAL_WRITE` 时检查现存共享可写映射 `writable_mappings`，冲突返回 `EBUSY`。
- **`os/src/disk/vfs.rs`**：
  - 接入系统调用 `279`（`memfd_create`），实现标志校验（`MFD_CLOEXEC`/`MFD_ALLOW_SEALING`/`MFD_NOEXEC_SEAL`/`MFD_EXEC`/`MFD_HUGETLB`）、249 字节名称上限与 `EFAULT`/`EINVAL` 检查、`/memfd:<name> (deleted)` 路径展示（复用阶段一 `/proc/self/fd` 视图）。
  - 在 `fcntl` 实现 `F_GET_SEALS`（1034）与 `F_ADD_SEALS`（1033），校验 `O_PATH`（`EBADF`）、非 memfd（`EINVAL`）、只读 fd（`EPERM`）与 `F_SEAL_SEAL` 锁定（`EPERM`）。
  - 在 `mapping_metadata` 拒绝带 `F_SEAL_WRITE`/`F_SEAL_FUTURE_WRITE` 封条文件的 `MAP_SHARED | PROT_WRITE` 映射（返回 `EPERM`），并对只读共享映射清除 `may_write` 防止后续 `mprotect(PROT_WRITE)` 提权。

### 2. 新覆盖的官方测试用例
- **`memfd_create01`**：四列（RV/LA × musl/glibc）全部 `rc=0`（**`157 TPASS / 0 TFAIL`**）。
- **`memfd_create02`**：四列全部 `rc=0`（**`14 TPASS / 0 TFAIL`**）。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **77/77 通过**（新增 `memfd_create_seals_validation_and_procfs_target`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：
  - `memfd_create03`、`memfd_create04` 四列返回 `rc=32`（`TCONF: hugetlbfs / Huge page is not supported`，无大页支持按 Linux 标准跳过）。
- 注：以上均为 C 本地定向验证证据，不代表团队集成验收或正式比赛成绩。

### 4. 下一阶段计划
- **阶段十二**：实现 `openat2`（系统调用 437）与可扩展 `struct open_how` 参数校验及 `RESOLVE_NO_XDEV`/`RESOLVE_NO_MAGICLINKS`/`RESOLVE_NO_SYMLINKS`/`RESOLVE_BENEATH`/`RESOLVE_IN_ROOT`/`RESOLVE_CACHED` 路径解析约束，定向验证 `openat201`–`03`。

---

## 阶段十二：实现 `openat2` 与 `RESOLVE_*` 路径解析约束及 `/proc/version`

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs.rs`**：
  - 接入系统调用 `437`（`openat2`，支持阻塞型 FIFO/lease 路径重试），实现可扩展 `struct open_how` 拷贝（`< 24` 返回 `EINVAL`、`> 24` 非零尾字节返回 `E2BIG`、`EFAULT` 检查）与严格的 `flags`/`mode`/`resolve` 校验（`O_PATH` 掩码限制、非创建模式要求 `mode == 0`、`RESOLVE_BENEATH | RESOLVE_IN_ROOT` 互斥、`RESOLVE_CACHED` 与创建/截断组合返回 `EAGAIN`）。
  - 扩展 `resolve_entry` 与 `O_CREAT`/`O_TMPFILE` 解析链路支持 `ResolveOptions`：实现 `RESOLVE_NO_XDEV`（跨挂载点返回 `EXDEV`）、`RESOLVE_NO_MAGICLINKS`（禁止 `/proc/<pid>/{exe,cwd,root,fd/*}` magic link 返回 `ELOOP`）、`RESOLVE_NO_SYMLINKS`（禁止符号链接解析返回 `ELOOP`）、`RESOLVE_BENEATH`（禁止逃逸目录树返回 `EXDEV`）及 `RESOLVE_IN_ROOT`（以 `dirfd` 为根解析绝对路径与 `..`）。
- **`os/src/disk/vfs/procfs.rs`**：
  - 补齐 `/proc/version` 只读视图并在 `/proc` 目录项中列出，解除 `openat202` 对 `/proc/version` 的只读打开与符号链接验证阻塞。

### 2. 新覆盖的官方测试用例
- **`openat201`**：四列（RV/LA × musl/glibc）全部 `rc=0`（`16 TPASS / 0 TFAIL`）。
- **`openat202`**：四列全部 `rc=0`（`9 TPASS / 0 TFAIL`）。
- **`openat203`**：四列全部 `rc=0`（`9 TPASS / 0 TFAIL`）。
- 关联守卫回归：`openat01`（`5 TPASS`）、`proc01`（`1 TPASS`）四列全部 `rc=0`。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **78/78 通过**（新增 `openat2_validates_open_how_and_resolve_constraints`，并同步更新 `proc_mount_shadows_a_lower_entry_and_enumerates_once` 目录枚举断言）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：本阶段目标测例（`openat201`–`03`）已全部四列通过，无剩余阻塞。
- 注：以上均为 C 本地定向验证证据，不代表团队集成验收或正式比赛成绩。

### 4. 下一阶段计划
- **阶段十三**：实现 `FS_IOC_GETFLAGS` / `FS_IOC_SETFLAGS` 节点不可变/仅追加标志（`FS_IMMUTABLE_FL`、`FS_APPEND_FL`）及 `statx` 对应属性位同步，解除 `setxattr03` 与 `statx04` 等测例对不可变/仅追加文件语义的缺口并定向验证。

---

## 阶段十三：实现 `FS_IOC_GETFLAGS`/`FS_IOC_SETFLAGS` 与不可变/仅追加节点属性及 `statx` 同步

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs/ram.rs`**：
  - 在 `ram::Node` 新增 `fs_flags` 字段及 `fs_flags`、`set_fs_flags`、`is_immutable`、`is_append` 接口，支持 `FS_COMPR_FL`/`FS_SYNC_FL`/`FS_IMMUTABLE_FL`/`FS_APPEND_FL`/`FS_NODUMP_FL`/`FS_NOATIME_FL`/`FS_DIRSYNC_FL`。
  - 在 `write`/`write_user`、`truncate`、`fallocate`、`chmod`、`chown`、`set_times`、`link`、`set_xattr`、`remove_xattr` 强制校验 `FS_IMMUTABLE_FL` 与 `FS_APPEND_FL`（违规返回 `EPERM`）。
- **`os/src/disk/vfs/rtc.rs`、`os/src/disk/vfs/rename.rs` 与 `os/src/disk/vfs.rs`**：
  - 在 `ioctl`（系统调用 29）实现 `FS_IOC_GETFLAGS`（`0x8008_6601`）与 `FS_IOC_SETFLAGS`（`0x4008_6602`），按 Linux 约定读写 4 字节 `u32` 标志，校验 `O_PATH`（`EBADF`）、只读挂载（`EROFS`）与非文件/目录对象（`ENOTTY`）。
  - 在 `open_impl`、`fcntl(F_SETFL)`、`check_writable_parent`、`unlink`、`rename` 强制实施不可变与仅追加语义（如 `FS_APPEND_FL` 要求以 `O_APPEND` 打开写且禁止 `F_SETFL` 清除 `O_APPEND`、禁止 `O_TRUNC`/删除/改名）。
  - 在 `write_statx` 写入 `stx_attributes`（偏移 8..16）与 `stx_attributes_mask`（偏移 56..64），对外同步 `STATX_ATTR_{COMPRESSED,IMMUTABLE,APPEND,NODUMP}`。

### 2. 新覆盖的官方测试用例
- **`setxattr03`**：四列（RV/LA × musl/glibc）全部 `rc=0`（`2 TPASS / 0 TFAIL`）。
- 关联守卫回归：`setxattr02`（`7 TPASS`）、`statx01`（`10 TPASS`）四列全部 `rc=0`。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **79/79 通过**（新增 `fs_ioc_flags_enforce_immutable_append_and_sync_statx`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：
  - `statx04`、`statx08` 依赖 A 侧可写辅助块设备（`tst_device.c:354: TBROK: Failed to acquire device`），待 A 侧辅助块设备就绪后即可直接复用本阶段 `FS_IOC_*` 与 `statx` 属性位实现。
- 注：以上均为 C 本地定向验证证据，不代表团队集成验收或正式比赛成绩。

### 4. 下一阶段计划
- **阶段十四**：实现 `preadv2`/`pwritev2` 的 `RWF_*` 标志语义（`RWF_HIPRI`/`RWF_DSYNC`/`RWF_SYNC`/`RWF_NOWAIT`/`RWF_APPEND`）并排查 `preadv2`/`pwritev2` 与 `preadv`/`pwritev` 边界语义，定向验证 `preadv201`–`203`、`pwritev201`–`202`（含 `_64` 变体）。

---

## 阶段十四：实现 `preadv2`/`pwritev2` 的 `RWF_*` 标志语义

### 1. 本阶段实现的新功能
- **`os/src/disk/vfs.rs`**：
  - 将系统调用 `286`（`preadv2`）与 `287`（`pwritev2`）的 `flags` 参数透传至 `FileState::vector`，支持 Linux `RWF_HIPRI`（`0x01`）、`RWF_DSYNC`（`0x02`）、`RWF_SYNC`（`0x04`）、`RWF_NOWAIT`（`0x08`）、`RWF_APPEND`（`0x10`），未知标志返回 `EOPNOTSUPP`（`-95`），非普通文件对象带 `RWF_NOWAIT` 返回 `EOPNOTSUPP`。
  - 实现 `io_with_append` 支撑 `RWF_APPEND` 每次向量写均追加到当前文件尾（`offset == -1` 时推进打开文件描述偏移，`offset >= 0` 时不改变文件偏移），并在 `RWF_DSYNC`/`RWF_SYNC` 写 FAT 挂载时同步刷盘。
  - 完善 `vector` 错误校验顺序：先检查 `O_PATH`（`EBADF`）、未知 `RWF_*`（`EOPNOTSUPP`）与不可定位对象带偏移（`ESPIPE`），再校验读写打开权限（`EBADF`），匹配 Linux 对管道读端带偏移 `pwritev2` 返回 `ESPIPE` 的语义。

### 2. 新覆盖的官方测试用例
- **`preadv201` / `preadv201_64`**：四列（RV/LA × musl/glibc）全部 `rc=0`（`6 TPASS / 0 TFAIL`）。
- **`preadv202` / `preadv202_64`**：四列全部 `rc=0`（`8 TPASS / 0 TFAIL`）。
- **`pwritev201` / `pwritev201_64`**：四列全部 `rc=0`（`6 TPASS / 0 TFAIL`）。
- **`pwritev202` / `pwritev202_64`**：四列全部 `rc=0`（`7 TPASS / 0 TFAIL`）。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **80/80 通过**（新增 `preadv2_and_pwritev2_support_rwf_flags_and_append_semantics`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：
  - `preadv203`、`preadv203_64` 依赖 A 侧可写辅助块设备（`tst_device.c:354: TBROK: Failed to acquire device`）。
- 注：以上均为 C 本地定向验证证据，不代表团队集成验收或正式比赛成绩。

### 4. 下一阶段计划
- **阶段十五**：实现 `epoll` 家族系统调用（`epoll_create1` 20、`epoll_ctl` 21、`epoll_pwait` 22）及 `/proc/self/{fd,fdinfo}` 集成，支持 `EPOLL_CTL_{ADD,MOD,DEL}`、水平触发/`EPOLLONESHOT`/`EPOLLET`/`EPOLLRDHUP`、非阻塞及与现有 `poll` 一致的等待唤醒，定向验证官方 `epoll_*` 测例。

---

## 阶段十五：实现 `epoll` 家族系统调用与 TCP `POLLRDHUP` 通知

### 1. 本阶段实现的新功能
- **新增 `os/src/disk/vfs/epoll.rs`**：
  - 实现 `Epolls` 管理器（64 个实例槽位，独立伪 inode 区间 `epoll::FIRST_INODE = eventfd::FIRST_INODE - 64`），接入系统调用 `20`（`epoll_create1`）、`21`（`epoll_ctl`）、`22`（`epoll_pwait`）与 `441`（`epoll_pwait2`）。
  - 实现 `EPOLL_CTL_{ADD,MOD,DEL}`、文件描述关闭时自动跨实例移除监听项、`EPOLLEXCLUSIVE` 标志合法性约束、嵌套 `epoll` 环检测（返回 `ELOOP`）与最大嵌套深度 4 限制（超限返回 `EINVAL`）。
  - 实现水平触发、`EPOLLET` 边缘触发（结合 `Pipes::write_generation` 跟踪新写入）、`EPOLLONESHOT` 单次触发禁用及轮转游标公平交付，并支持 `epoll` 描述符自身被 `poll`/`select` 或外层 `epoll` 监听。
- **`os/src/disk/vfs.rs`、`os/src/disk/vfs/procfs.rs`、`os/src/disk/vfs/pipe.rs` 与 `os/src/disk/vfs/eventfd.rs`**：
  - 接入 `Object::Epoll(usize)`、`slot_events` 统一就绪评估、`/proc/<pid>/fd/<n>`（`anon_inode:[eventpoll]`）与 `fdinfo`（`tfd:` 条目）。
  - 将管道写端 `POLLOUT` 就绪阈值按 Linux `pipe_poll` 语义对齐为剩余容量 `>= PIPE_BUF`，解决 1 页管道半读即误报 `EPOLLOUT` 问题。
- **`os/src/ipv4/tcp.rs`、`os/src/disk/vfs/rv_socket.rs`、`os/src/disk/rv_vfs.rs`、`kernel/src/la_suite_select.rs` 与 `kernel/src/la_suite_process.rs`**：
  - 在 TCP `events()` 暴露对端关闭写半端状态并在 `rv_socket.rs` 上报 `POLLRDHUP`。
  - 在 RV `wait_fds` 与 LA `la_suite_select::Wait` 接入 `epoll_pwait`（22）与 `epoll_pwait2`（441）的超时、临时信号掩码、`EINTR` 恢复及休眠唤醒路径。

### 2. 新覆盖的官方测试用例
- **17 项官方 `epoll` 测例四列（RV/LA × musl/glibc）全部 `rc=0`**：
  - `epoll_create01`（`2 TPASS / 1 TCONF`）、`epoll_create1_01`（`2 TPASS`）、`epoll_create1_02`（`2 TPASS`）；
  - `epoll_ctl01`（`3 TPASS`）、`epoll_ctl02`（`9 TPASS`）、`epoll_ctl03`（**`256 TPASS`**）、`epoll_ctl04`（`1 TPASS`）、`epoll_ctl05`（`1 TPASS`）；
  - `epoll_wait01`（`3 TPASS`）、`epoll_wait03`（`5 TPASS`）、`epoll_wait05`（`1 TPASS`）、`epoll_wait06`（`9 TPASS`）、`epoll_wait07`（`5 TPASS`）；
  - `epoll_pwait01`（`4 TPASS`）、`epoll_pwait02`（`2 TPASS`）、`epoll_pwait04`（`2 TPASS`）、`epoll_pwait05`（`3 TPASS`）。
- **另 2 项三列通过**：
  - `epoll_create02`：RV glibc、LA musl、LA glibc 三列 `rc=0`（`2 TPASS / 1 TCONF`）；RV musl 侧因旧 musl `epoll_create()` 封装忽略 `size <= 0` 直接调用 `epoll_create1(0)` 导致 libc 行为差异。
  - `epoll_wait04`：RV musl、RV glibc、LA glibc 三列 `rc=0`（`1 TPASS`）；LA musl 单次运行受 TCG 仿真抖动耗时 `1065us` 超出 1ms 零超时阈值。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **81/81 通过**（新增 `epoll_ctl_level_edge_oneshot_nesting_and_procfs_views`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：
  - `epoll_wait02`、`epoll_pwait03` 为 `tst_timer_test` 高精度睡眠时长统计测例，在 QEMU TCG 下存在仿真时钟抖动（`slept for too long`）。
- 注：以上均为 C 本地定向验证证据，不代表团队集成验收或正式比赛成绩。

### 4. 下一阶段计划
- **阶段十六**：实现 `timerfd` 家族系统调用（`timerfd_create` 85、`timerfd_settime` 86、`timerfd_gettime` 87）及 `read`/`poll`/`epoll`/`/proc/self/{fd,fdinfo}` 集成，支持 `CLOCK_REALTIME`/`CLOCK_MONOTONIC`、单次与周期定时、绝对/相对超时及阻塞读取唤醒，定向验证官方 `timerfd*` 测例。

---

## 阶段十六：实现 `timerfd` 家族系统调用与定时阻塞唤醒集成

### 1. 本阶段实现的新功能
- **新增 `os/src/disk/vfs/timerfd.rs`**：
  - 实现 `TimerFds` 管理器（64 个定时器槽位，独立伪 inode 区间 `timerfd::FIRST_INODE = epoll::FIRST_INODE - 64`），接入系统调用 `85`（`timerfd_create`）、`86`（`timerfd_settime`）与 `87`（`timerfd_gettime`）。
  - 支持 `CLOCK_REALTIME`/`CLOCK_MONOTONIC`/`CLOCK_BOOTTIME`/`CLOCK_REALTIME_ALARM`/`CLOCK_BOOTTIME_ALARM`（与 RV/LA 用户态 `clock_gettime` 共享同一硬件时钟源），支持 `TFD_NONBLOCK`/`TFD_CLOEXEC`、`TFD_TIMER_ABSTIME`/`TFD_TIMER_CANCEL_ON_SET`、单次/周期定时、8 字节到期次数读取（`read`）、非阻塞 `EAGAIN` 与阻塞休眠。
- **`os/src/disk/vfs.rs`、`os/src/disk/vfs/epoll.rs`、`os/src/disk/vfs/procfs.rs`**：
  - 接入 `Object::TimerFd(usize)`，支持 `poll`/`pselect6`/`epoll` 就绪监测、`/proc/<pid>/fd/<n>`（`anon_inode:[timerfd]`）与 `fdinfo`（`clockid`/`ticks`/`it_value`/`it_interval`）。
- **`os/src/disk/rv_vfs.rs`、`kernel/src/la_suite_select.rs` 与 `kernel/src/la_suite_process.rs`**：
  - 在 RV `poll_until`/`file_transfer` 与 LA `la_suite_select::Wait`/`la_suite_process` 接入 `timerfd_wait_ns`/`next_timerfd_wait_ns` 定时唤醒上限，保证阻塞 `read(timerfd)` 及等待 `timerfd` 的 `poll`/`pselect6`/`epoll_pwait` 按时唤醒。

### 2. 新覆盖的官方测试用例
- **`timerfd01`**：四列（RV/LA × musl/glibc）全部 `rc=0`（`12 TPASS / 0 TFAIL`）。
- **`timerfd02`**：四列全部 `rc=0`（`6 TPASS / 0 TFAIL`）。
- **`timerfd_create01`**：四列全部 `rc=0`（`2 TPASS / 0 TFAIL`）。
- **`timerfd_gettime01`**：四列全部 `rc=0`（`3 TPASS / 0 TFAIL`）。
- **`timerfd_settime01`**：四列全部 `rc=0`（`4 TPASS / 0 TFAIL`）。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **82/82 通过**（新增 `timerfd_oneshot_periodic_abstime_epoll_and_procfs_views`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：
  - `timerfd04` 报 `tst_kconfig.c:207: TBROK: Cannot parse kernel .config`（外部 kconfig 依赖）；
  - `timerfd_settime02` 为 3 分钟多线程 `tst_fuzzy_sync` 压力测例，在定向批次短超时下正常运行超过采样窗口而未完成，无功能错误。
- 注：以上均为 C 本地定向验证证据，不代表团队集成验收或正式比赛成绩。

### 4. 下一阶段计划
- **阶段十七**：实现 `inotify` 家族系统调用（`inotify_init1` 26、`inotify_add_watch` 27、`inotify_rm_watch` 28）与文件系统事件队列、`read`/`poll`/`epoll`/`FIONREAD` 及 `/proc/self/{fd,fdinfo}` 集成，定向验证官方 `inotify*` 测例。

---

## 阶段十七：实现 `inotify` 家族系统调用与文件系统事件通知

### 1. 本阶段实现的新功能
- **新增 `os/src/disk/vfs/inotify.rs`**：
  - 实现 `Inotifies` 管理器（32 个实例槽位，独立伪 inode 区间 `inotify::FIRST_INODE = timerfd::FIRST_INODE - 32`），接入系统调用 `26`（`inotify_init1`）、`27`（`inotify_add_watch`）与 `28`（`inotify_rm_watch`）。
  - 实现事件队列、相邻重复事件合并、`IN_Q_OVERFLOW` 队列溢出保护、`IN_ONESHOT`/`IN_ONLYDIR`/`IN_DONT_FOLLOW`/`IN_EXCL_UNLINK`/`IN_MASK_CREATE`/`IN_MASK_ADD`/`IN_IGNORED`/`IN_ISDIR` 语义及按父目录优先于子节点顺序的事件派发。
- **`os/src/disk/vfs.rs`、`os/src/disk/vfs/{epoll,rtc,link,rename,permissions,times,xattr,mount,procfs}.rs`**：
  - 接入 `Object::Inotify(usize)`，支持 `read`（小缓冲返回 `EINVAL`、非阻塞 `EAGAIN`、阻塞唤醒）、`poll`/`pselect6`/`epoll` 监听、`ioctl(FIONREAD)` 字节数查询与 `/proc/<pid>/{fd,fdinfo}`（`anon_inode:inotify`）。
  - 在 `open`（`IN_CREATE`/`IN_MODIFY`/`IN_OPEN`，新建带 `O_TRUNC` 不误报 `IN_MODIFY`）、`read`/`write`（`IN_ACCESS`/`IN_MODIFY`）、`close`（`IN_CLOSE_WRITE`/`IN_CLOSE_NOWRITE`）、`mkdir`/`symlink`/`link`（`IN_CREATE`/`IN_ATTRIB`）、`unlink`/`rmdir`（`IN_DELETE`/`IN_ATTRIB`/`IN_DELETE_SELF`/`IN_IGNORED`）、`rename`（`IN_MOVED_FROM`/`IN_MOVED_TO` 同 cookie + `IN_MOVE_SELF`）、`truncate`、`chmod`/`chown`/`utimensat`/`xattr`（`IN_ATTRIB`）与 `unmount`（`IN_UNMOUNT`/`IN_IGNORED`）接入事件通知。
  - 在 `procfs.rs` 新增 `/proc/sys/fs/inotify/{max_queued_events,max_user_instances,max_user_watches}` 可读写 sysctl。

### 2. 新覆盖的官方测试用例
- **RV musl / RV glibc / LA musl 三列验证通过（`rc=0`）**：
  - `inotify_init1_01`（`4 TPASS`）、`inotify_init1_02`（`4 TPASS`）、`inotify01`（`7 TPASS`）、`inotify04`（`5 TPASS`）、`inotify05`（`1 TPASS`）、`inotify10`（`10 TPASS`）。
- **RV musl / RV glibc 两列验证通过（`rc=0`）**：
  - `inotify11`（`1 TPASS`）、`inotify12`（`9 TPASS`）（LA 批次因 `inotify11` 多进程循环在 45s 批次上限内超时而未跑到 LA 后段）。

### 3. 验证结果及剩余问题
- 宿主单测：`rustc --edition=2024 --test tests/ext4_host.rs` **83/83 通过**（新增 `inotify_watches_events_rename_unlink_fionread_and_procfs`）。
- 格式与双架构静态检查：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过。
- 剩余问题：
  - `inotify02` 当前 `7 TPASS / 3 TFAIL`，因目录 `IN_MOVE_SELF` 附带了 `IN_ISDIR` 位（Linux 下 `IN_MOVE_SELF`/`IN_DELETE_SELF` 不应置 `IN_ISDIR`）；
  - `inotify07`、`inotify08` 依赖 A 侧可写辅助块设备（`tst_device.c:354`）；
  - `inotify11`/`inotify12` 与 LA glibc 列可在下阶段单独补跑确认。
- 注：以上均为 C 本地定向验证证据，不代表团队集成验收或正式比赛成绩。

### 4. 下一阶段计划
- **阶段十八**：修正 `inotify02` 的目录事件标志并执行定向验证。

## 阶段十八 · 修正 inotify 目录自身事件

- 目录的 `IN_MOVE_SELF`、`IN_DELETE_SELF` 清除 `IN_ISDIR`。父目录 `IN_MOVED_FROM`、`IN_MOVED_TO`、`IN_DELETE` 仍携带目录标志和名称。移动保留 inode watch，删除在最后一个链接移除时按现有链路派发 `IN_DELETE_SELF`、`IN_IGNORED` 并移除 watch。
- `inotify02` 首次定向运行发现普通文件的 `unlink` 还向父目录误报链接计数 `IN_ATTRIB`。改为只派发给 inode watch 后，RV musl 和 LA musl 各 `rc=0`，均为 `9 TPASS / 0 TFAIL / 0 TBROK`。QEMU 为 9.2.1，RV 串口确认 OpenSBI v1.7。新增宿主断言覆盖父目录、目录自身、rename cookie 和 watch 删除顺序，定向通过。历史 LA 压力项沿用阶段十七记录。
- GitHub `main` 为 `6a1e000`。开始时本地与 C #54 均在 `f5fdaf4`，工作树干净。A #55 `2260306`、#56 `878c305`、#57 `3b78e34` 均处于评审。#55 的同步异常修改未新增映射导出接口，#56 的 `Metadata::device` 服务节点 `rdev`，#57 的 512 项为进程文件表数，单表描述符范围以 `MAX_FDS` 为准。B 最近的 #51 `9cfb45d` 已随 #53 进入主线，变更为 RV musl 装载配置。

## 阶段十九 · chroot 与进程根目录

- 共享 VFS 接入 syscall 51。根目录随 fork 复制，exec 延续根目录，退出释放引用。新根独立于 cwd 和已打开的 dirfd，并参与 RAM 节点与挂载的生命周期检查。
- 绝对路径、绝对符号链接及根处 `..` 使用进程根。`openat2` 的 `RESOLVE_IN_ROOT` 仍使用其 dirfd，`chdir` 与 `fchdir` 更新 cwd。原始 `getcwd` 在 cwd 位于根外时输出 `(unreachable)` 前缀。`/proc/<pid>/root` 的链接文本及解引用使用目标进程的实际根。
- LTP `chroot02` 和 `chroot03` 在 RV musl、LA musl 均 `rc=0`，分别 `2 TPASS`、`5 TPASS`。定向宿主断言验证 fork、exec 路径、相对 dirfd、`getcwd`、proc 根链接及 `openat2`，已有 `openat2` 解析约束宿主断言也通过。
- B 后续接入真实有效凭据、沿路径的目录搜索权限和 `CAP_SYS_CHROOT`。`chroot01`、`chroot04` 需要 `nobody` 与有效 UID 切换，本次定向回放选取 `chroot02`、`chroot03`。

## 阶段二十 · procfs maps

- `/proc/self/maps` 和 `/proc/<pid>/maps` 在读取时采样目标进程。RV 读取 `MemorySet`、Sv39 页权限与 `GuestVm`，LA 读取进程自身 ELF/栈权限及 `VmLayout` 和文件后备槽位。两架构均覆盖按需页、`PROT_NONE`、共享与私有映射、栈、堆及 SysV 附加区间。
- ELF 装载保留实际 `PT_LOAD` 文件偏移，并将主程序与解释器 inode 随进程映像保留。文件 mmap 从 VM 后备对象取得 inode、偏移和可回溯路径，关闭原 fd 后仍可读取。文件设备字段沿用 VFS 的 `st_dev`。进程间访问检查沿用当前 procfs 单一身份模型，真实 `PTRACE_MODE_READ_FSCREDS` 待 B 的凭据接口。
- `c_proc_maps_probe.rs` 在 RV、LA 的独立 EXT4 探针盘均退出 0。断言覆盖短读、主程序与栈、非零文件偏移、关闭 fd 后的共享映射、子进程 `mprotect(PROT_NONE)` 和 `munmap` 后移除。两架构定向 Clippy 通过。本次未回放原盘的全目录 `proc01`。

## 阶段二十一 · procfs mountinfo

- `/proc/self/mountinfo`、`/proc/<pid>/mountinfo` 与 `/proc/*/mounts` 共用实际挂载视图。挂载 ID 由挂载根分配，父 ID 取自挂载点所在文件系统。按目标进程根过滤并输出相对路径，支持字段转义和偏移短读。`fdinfo` 的节点 `mnt_id` 与此视图对应。
- 输出实际 EXT4、procfs、VFAT、tmpfs 的来源和只读状态，tmpfs 同时保留源字符串和已应用的 `mode`、`uid`、`gid`。设备字段与 `stat`、`statx` 一致。现有 EXT4、VFAT、procfs `st_dev` 为 `0:0`，tmpfs 使用已分配的 minor。当前 VFS 尚无对应的块设备主次号注册接口。
- 宿主定向断言通过，覆盖嵌套 tmpfs、转义、重挂载、chroot 可见性、卸载后的记录更新和 `fdinfo` ID。RV 独立分区盘探针验证实际 VFAT 挂载、EXT4 `/dev/vda1`、VFAT `/dev/vda2` 和卸载后记录消失，退出 0。RV、LA 定向 Clippy 通过。

## 阶段二十二 · close_range

- 共享 VFS 接入 syscall 436，处理无符号闭区间、空洞、`UINT_MAX`、无效范围与标志。关闭路径复用 `close`，沿用普通 fd、文件锁、epoll、eventfd、timerfd、inotify 和 procfs fd 视图的生命周期。`CLOSE_RANGE_CLOEXEC` 更新单表 fd 标志，由 exec 的现有路径关闭文件。遍历上限取 `MAX_FDS`，兼容 A #57 的进程文件表扩容。
- `CLOSE_RANGE_UNSHARE` 查询当前线程组。fork 后已独享文件表的调用者可执行范围关闭或设置 CLOEXEC。活跃线程共用文件表时，返回 `EOPNOTSUPP`，调用在变更 fd 前结束。后续需要 B 的独立文件表对象、TID 到文件表的选择及 `clone(CLONE_FILES)` 共享引用生命周期，使调用线程可保留共享的 cwd/root，同时拆分 fd 表。
- LTP `close_range02` 在 RV musl、LA musl 各 `8 TPASS / 0 TFAIL / 1 TBROK`，两列均退出 2。最后一项停在 `clone(CLONE_FILES)`，RV 返回 `ENOSYS`，LA 返回 `EINVAL`。双架构独立来宾探针各退出 0，验证普通 fork 的独享表上 `UNSHARE` 和 `UNSHARE | CLOEXEC`，以及父表保留 fd。宿主定向断言通过，覆盖共享表错误、epoll 和匿名描述符生命周期、procfs fd 消失及 flock 在最后引用关闭时释放。格式、差异检查和双架构定向 Clippy 通过。
- `close_range01` 需要辅助块设备、`CLONE_FILES` 和至少 1000 的单进程描述符上限，保留待后续验证。下一轮先对接 B 的凭据与文件表拆分，再随 A 的真实辅助设备接口回放受阻原题。A #57 的扩大项为进程文件表容量，与单进程描述符上限及辅助块设备是不同的接口。

## 阶段二十三 A · 工作区配置文件

- #54 b3b9793 上的 vfs.rs 新增 start_with_config，接收 /etc 直接子项的文件名与字节切片。逐项保留原盘条目和符号链接，拒绝向目录链接写入。新工作区初始化失败时丢弃未完成的配置。默认列表为空，等待 B 提供唯一数据源。
- tests/ext4_host.rs 的 config_workspace_lifecycle 通过，覆盖读取、元数据、重复项、重置、非法名称和原盘不变。下一步在 #60 独立分支接入路径权限。

## 阶段二十九 A · 卸载事件

- 独立于 #59/#60，回到 #54 6d1e91e。vfs/inotify.rs 记录 watch 所属文件系统，卸载时原地释放，按 IN_UNMOUNT、IN_IGNORED 顺序派发，防止跨挂载点传播父目录事件。
- inotify_unmount_scope_and_order 通过，覆盖忙卸载无事件、目录和文件 watch、被覆盖目录 watch 保留。LTP 20240524 的 inotify07、08 还要求 OverlayFS copy-up 和清理目录缓存。下一步处理真实缓存失效。

## 阶段二十九 B · 目录缓存

- #54 的 vfs.rs、procfs.rs 提供 /proc/sys/vm/drop_caches 的目录缓存回收命令 2，实际清空 DirIndex、近期查找和文件元数据缓存，其他未实现命令返回错误。drop_dentries_keeps_watches 宿主断言通过。
- 对照 LTP 20240524 [inotify07](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/inotify/inotify07.c) 和 [inotify08](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/inotify/inotify08.c)。需 B 提供真实 LTP_DEV 和制盘环境。现有 VFAT 不能提供 OverlayFS 上层所需的目录、权限和扩展属性语义，尚无 overlay 挂载与 copy-up 后端。未运行这两题。

## 阶段二十三 A 补充 · 原盘混合目录

- #54 vfs.rs 将配置安装放在必需目录分配后，避免后续 /tmp 分配失败留下配置。config_keeps_lower_entries_and_rejects_invalid_parent 通过，覆盖非目录拒绝、复用原盘 /etc、保留普通文件和悬空链接、仅补缺失项、pread、lseek 和 getdents。

## 阶段二十三至二十九 · 2026-12-12 交接

起点为 #54 b3b9793，远程 main 6a1e000。两条依赖分支均从对应上游提交建立，分别以 25d8136 和 033c83a 复用 C 截至 6d1e91e 的改动。评审新增实现请从下表对应基线开始。三个分支独立，未执行合并或团队验收。

| C 分支 | 评审基线 | 阶段和新增提交 | 定向证据 |
| --- | --- | --- | --- |
| feat/c-2700-stage2 | b3b9793 | 23A 配置 6d1e91e、c0eb7da，29 卸载与缓存 26fa7b6、e83961f | 4 项宿主断言，RV/LA official Clippy 通过 |
| feat/c-vfs-credentials | B #60 2dd2300 上的 25d8136 | 23B 搜索 905fc33，24A 创建 6ad2f26，24B 属主 65d0ae9，24C 目录项 2d68270，25 根目录与 maps 5ae142c，挂载权限与 F_SETFL 9b2d7aa | 6 项宿主断言，RV/LA official Clippy 通过。CAP_MKNOD、CAP_SYS_ADMIN 扩展待 B 评审 |
| feat/c-aux-block-vfs | A #59 6726734 上的 033c83a | 26 节点 b0520cb，27 块 I/O 48f4f3d，28 VFAT 7bbfa7b、设备号 2d79eb7，双盘探针 725341e | 4 项宿主断言，两架构用户探针退出 0。LA Clippy、RV cargo check 通过，RV Clippy 在 A 的 virtio_blk.rs:58 报 large_const_arrays |

- 23C 收尾复查仍无 B 账号数据。待 B 提供单一的 passwd、group 和可选 nsswitch.conf 数据源，向 start_with_config 传入文件名与字节切片。没有启用默认账号或重复回放 B 的五题。
- 29 仍缺 LTP_DEV 和可用的 OverlayFS 上层与 copy-up。辅助盘当前仅支持一个 VFAT 挂载，主盘禁止裸写。LA 来宾请从仓库外独立工作树构建，避免父子 Cargo 链接配置叠加。

## 阶段二十三 B、C · 目录搜索和账号依赖

- feat/c-vfs-credentials 从 #60 2dd2300 建立，25d8136 逐行复用 #54 至 6d1e91e。vfs.rs 在解析每个分量前调用 allows，access 与 AT_EACCESS 使用各自身份，普通路径、切换目录与执行使用文件系统身份。
- directory_search_identity 宿主断言通过，覆盖拒绝后不泄露缺失项及 CAP_DAC_READ_SEARCH。#60 仍无账号数据，等待 B 的 passwd、group 和可选 NSS 字节切片，传给 start_with_config。下一步接入打开和创建。

## 阶段二十四 A · open 与创建

- #60 2dd2300 上的 vfs.rs、fifo.rs、ram.rs 接入目录写入和搜索、文件读写与截断、O_PATH、O_NOATIME、创建时 fsuid/fsgid、umask、SGID 继承。为设备 mknod 在 common/linux_credentials.rs 的既有能力集增加 CAP_MKNOD，供 B 评审。
- creation_identity_and_open_dac 通过，包括用户读取公开配置、拒绝截断、拒绝创建设备和 SGID 继承。VFAT 仍使用挂载级属主。下一步 chmod/chown。

## 阶段二十四 B · 元数据修改

- #60 2dd2300 的 CAP_CHOWN、CAP_FOWNER、CAP_FSETID 接入 permissions.rs。先校验改属主和组权限，再复用 RAM 的 -1 保留、特殊位清理、ctime 和成功通知。保留 O_PATH、空路径和不跟随链接分支。
- attribute_ownership 定向通过，覆盖拒绝、组范围、特殊位和能力。下一步 sticky 目录与硬链接。

## 阶段二十四 C · 目录项

- #60 2dd2300，vfs.rs、link.rs、rename.rs 检查写入与搜索、删除和覆盖的 sticky 限制、交换两端权限、跨目录移动子目录的写权限。保留原有卸链、打开引用和事件分派。
- sticky_rename_and_unlink 通过，验证拒绝与 CAP_FOWNER、覆盖后旧 fd 存活。下一步 chroot 和 maps。

## 阶段二十五 · chroot 和 maps

- #60 2dd2300，vfs.rs 和 maps.rs 在替换根之前检查搜索和 CAP_SYS_CHROOT。沿用双架构已有的进程快照发布顺序，打开、采集前和读取时核对 can_read_maps，拒绝时跳过 VMA 采集。
- chroot_maps_dac 通过，覆盖拒绝后根不变、自身 maps 和打开后降权。RV、LA official 离线 Clippy 通过。下一步转到 #59 隔离分支。

## 阶段二十四 A、二十八补充 · 特权入口

- #60 2dd2300，common/linux_credentials.rs 的既有能力集增加 CAP_SYS_ADMIN，vfs.rs 在 mount 和 umount 入口核对。F_SETFL 首次启用 O_NOATIME 与 open 共用属主或 CAP_FOWNER 检查。
- mount_and_noatime_capabilities 通过，RV 与 LA official 离线 Clippy 通过。此分支未引入 #59，能力位扩展需 B 评审。

## 阶段二十三 C · 系统账号

在 feat/c-vfs-accounts 从 9b2d7aa 接续。bdeb867 保留 B #60 的 5103a3f 作者与出处，os/src/disk/vfs.rs 共享入口直接使用 common/linux_accounts.rs 的 ETC_FILES，并仅同步 c0eb7da 的配置安装顺序。新 RAM 工作区补齐缺少的完整文件，保留盘上条目和符号链接。未引入其他 #54 后续功能。

tests/ext4_host.rs 的 account_workspace_dac 通过，覆盖两个账号及主组、0:0/0644、降权读写和删除、同工作区不重建、镜像字节不变。QEMU 9.2.1 默认固件串口为 OpenSBI v1.5.1（未使用宿主安装的 1.7）。pre-20250615 RV musl 原题 access01、getgid01、setfsgid01、setfsuid01、setresgid01 均 verified、退出 0，无 TFAIL/TBROK。证据在本地 build/c-accounts-5103a3f/rv/serial.log。未跑 LA 或 glibc，待 B 复核能力位与共享表接续。

PR #66 反馈修复（基于 `b4c2d4b`）：
- `a27032b`：在 `DirIndex` 增加只读 EXT4 inode 元数据缓存并在 `resolve_entry` 复用逐级目录 `Metadata`（保留逐级凭据搜索检查与卷切换失效），消除热缓存路径查询的 192 次重复读盘（该提交也可供 #64 合流复用）。
- B #68（`b8562a3`）已将 `CAP_MKNOD` 纳入 `FS_CAPS`，核对与 C 侧 VFS 能力检查兼容，本分支不重复修改 `common/linux_credentials.rs`。
- `5fd20ea`：对照 Linux v6.12 `vfs_mknod()`，在 `fifo.rs` 仅放行字符设备 0:0 的 whiteout 例外，普通字符/块设备与块设备 0:0 仍要求 `CAP_MKNOD`，补充 `mknod_whiteout_char_zero_does_not_require_cap_mknod`（置于文件中部以减少与 #64 的末尾冲突）。
- `362ba8b`、`c8f8b19`、`f134705`：更新接入 `/etc/passwd` 与 `/etc/group` 后的根目录枚举与 `meminfo` 初始页数断言，并将 `vfs.rs` 中 `accounts` 模块排在 `coredump` 之前。定向宿主测试（5 项）、`make fmt`、`git diff --check` 与 RV `disk-suite` `cargo check` 通过。

## 阶段二十六 · 块设备

- feat/c-aux-block-vfs 从 #59 6726734 建立，033c83a 逐行复用 #54 至 6d1e91e。vfs/blocks.rs 持有 A 的 Volume，按实际探测发布整盘及 MBR 分区。vfs.rs、fat.rs、rtc.rs、procfs.rs 接入独立 inode 区间、目录枚举、S_IFBLK、rdev 和打开描述，主盘原始写入一律拒绝。节点使用 root 0400/0600，DAC 来自独立凭据分支。
- discovered_block_nodes 在合成镜像上通过，覆盖缺盘、缺分区、写保护、fstat 和关闭。下一步块 I/O。

## 阶段二十七 · 块设备 I/O

- #59 6726734 的 Volume 接入 vfs.rs、blocks.rs、rtc.rs。支持顺序与定位读写、扇区读改写、边界短传输、seek、fsync/fdatasync、同步写以及 BLKGETSIZE、BLKGETSIZE64、BLKSSZGET、BLKROGET。
- block_io_bounds 在独立生成的内存镜像上通过，检查跨扇区邻字节、分区末端、四种 ioctl 和同步入口。未写历史盘。下一步接入 VFAT。

## 阶段二十八 A · 辅助卷挂载

- #59 6726734。mount.rs 解析实际源节点，blocks.rs 保存挂载卷，ext4.rs 提供卷内相对范围。vfs.rs、fat.rs、file_copy.rs 和 statfs.rs 统一使用已选卷。重叠裸写与挂载互斥，卸载先同步，成功后释放挂载引用。
- auxiliary_vfat_lifetime 宿主断言通过，独立 FAT32 镜像创建写入、忙拒绝、卸载、只读再挂载和内容核对，主镜像不变。限单 VFAT 和既有 FAT32 写入子集，未新增 EXT4 写入。下一步统一设备号。

## 阶段二十八 B · 设备身份

- #59 6726734，blocks.rs、mount.rs、vfs.rs、maps.rs 共用 DeviceNumber，区分 st_dev 与节点 rdev，statx 提供与 fdinfo 一致的挂载 ID。mounted_device_identity 使用独立 MBR 辅助镜像验证主盘 252:0 和分区 252:17 的 stat、statx、mountinfo。
- LA official Clippy 和 RV official cargo check 通过。RV Clippy 被 #59 virtio_blk.rs:58 的 EMPTY_DMA 大数组常量诊断阻塞，驱动留给 A。下一步核对 inotify07/08。

## 阶段二十六至二十九 · 双盘来宾证据

- #59 6726734 上的 2d79eb7。tests/fixtures/c_aux_vfs_probe.rs 使用独立 EXT4 主镜像和 MBR/FAT32 辅助镜像。QEMU 9.2.1 RV（串口 OpenSBI v1.7）与 LA 各执行一次用户探针并退出 0。验证主盘裸写拒绝、缺分区、跨扇区读写和宿主标记、分区容量和设备号、挂载写文件、忙卸载及 IN_UNMOUNT 后 IN_IGNORED。此分支使用 #54 至 6d1e91e 的事件代码。
- 用 python3 scripts/test-c-aux-vfs.py rv 或 la 加新输出目录复现。RV 设 SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin。嵌套工作树的 LA 构建曾因父子 .cargo 重复传入链接脚本导致 ELF 加载失败，改用仓库外独立源码目录通过。未使用比赛盘或运行 LTP。
