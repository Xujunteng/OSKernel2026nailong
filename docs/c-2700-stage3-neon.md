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
- 下一步进入 **阶段三十 B**（`os/src/disk/vfs.rs`、`os/src/disk/vfs/procfs.rs`、`os/src/disk/vfs/select.rs`、`os/src/disk/vfs/epoll.rs`）：完善高编号描述符在 `dup`/`dup2`/`dup3`/`F_DUPFD`/`F_DUPFD_CLOEXEC`/`F_GETFD`/`F_SETFD`/`close_range`/`CLOEXEC`/`exec`/`RLIMIT_NOFILE`/procfs/poll/select/epoll 下的完整语义与边界处理。
