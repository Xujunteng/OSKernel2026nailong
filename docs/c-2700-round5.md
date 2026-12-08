# C 第五轮文件系统扩展与 I/O 优化

从 C #47 的 `149055a`（第四轮收尾提交）接续，当前分支 `feat/c-2700-round1`。同步核对了 GitHub 上 ABC 全部相关 PR 与 Issue 状态：[C #47](https://github.com/Xujunteng/OSKernel2026nailong/pull/47)（OPEN）、[A #48](https://github.com/Xujunteng/OSKernel2026nailong/pull/48)（`deed3bcb`，RV 随机设备与 iperf）、[A #49](https://github.com/Xujunteng/OSKernel2026nailong/pull/49)（`a3f199c4`，RV 进程/文件表容量与 FDT 内存上界）、[B #51](https://github.com/Xujunteng/OSKernel2026nailong/pull/51)（`9cfb45d0`，RV musl LP64D 解释器装载）、[A #52](https://github.com/Xujunteng/OSKernel2026nailong/pull/52)（`45e9036c`，lmbench 独立整组预算）与 [Issue #50](https://github.com/Xujunteng/OSKernel2026nailong/issues/50)。合并预检确认本轮修改未触碰 A `#49` 与 B `#51` 的关键改动面（仅既有 `os/src/device_tree.rs` 在 #47 与 #49 之间存在相邻函数合并点，留待全队集成处理）。

验证环境沿用固定工具链与只读历史原盘：
- Rust：`rustc 1.99.1 (58cf8f9c3 2026-10-13)`，全部构建 `--locked --offline`。
- QEMU：`QEMU emulator version 9.2.1`（`qemu-system-riscv64` / `qemu-system-loongarch64`）。
- RV 固件：显式 `/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin`，串口实测 banner `OpenSBI v1.7`。
- 只读测试盘：
  - `sdcard-rv.img` SHA-256：`95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8`
  - `sdcard-la.img` SHA-256：`1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50`
- RV musl LP64D 解释器：`.tools/rv-musl/ld-musl-riscv64.so.1` SHA-256：`0e8d838333fb961d00f40ae687552640f69b98c7225f7d89d782982f4dcd4ac5`。

本轮代码提交：
- `5f87223`：P1 文件租约、动态管道容量与分组模式、`splice`、`readahead`、`O_PATH`、RAM 覆盖层 `statfs` 与 RV `KernelStack::drop` TLB 刷新修复。
- `1c41d04`：修复 `rv_socket.rs` 中 UNIX 流接收路径跨 `RefCell` 借用 `RamStorage` 的生命周期问题。
- `a0a96e6`：P3 VirtIO 64 KiB 合并读与预读、128 KiB 静态 BSS 扇区缓存、EXT4 连续 extent 合并、`FileState::io_scratch` 复用与 RV 直接 RAM 写入。

## P0 与 P2 外部依赖状态

- **P0（真实进程凭据与 `nobody` 账号）**：核查 `os/src/syscall/mod.rs` 与 B `#51`，B 尚未合入真实 UID/GID/附加组凭据接口与 `nobody` 账号来源（`#47` 上向 B 请求接口的评论尚待回复）。按职责边界不伪造账号或重复实现进程凭据；`access01–04`、`faccessat202`、`stat01`、`getegid01` 与 `fcntl35` 的 `getpwnam(nobody)` 阶段继续明确记为待联测依赖。
- **P2（真实辅助块设备与挂载）**：核查 A `#48/#49/#52`，A 尚未提供可写辅助 VirtIO 块设备接口或联测配置。按职责边界不伪造块设备，也不以扩大 RAM 容量替代真实块设备；`fallocate04–06`、`copy_file_range01/02`、`fsync01/04`、`mount*`/`umount*` 继续记为待 A 提供辅助块设备后联测。

## P1 文件系统功能扩展

### 实现内容
1. **页池化动态管道、`F_GET/SETPIPE_SZ`、`pipe2(O_DIRECT)`、`FIONREAD` 与管道元数据**（`os/src/disk/vfs/{pipe.rs,ram.rs,rtc.rs}`、`os/src/disk/vfs.rs`）：
   - 将管道数据缓冲由固定 4 KiB 静态数组改为复用 40 MiB 共享 `RamStorage` 页池（`Owner::Pipe`），默认容量提升至 Linux 标准 64 KiB（16 页），同时减少双架构静态 BSS 约 4.1 MiB（避开 2 MiB 内核堆上限）。
   - 实现 `F_GETPIPE_SZ`（1032）与 `F_SETPIPE_SZ`（1031），按页对齐并向上取 2 的幂，低于已排队字节返回 `EBUSY`，越界返回 `EINVAL`，受页池容量约束返回 `ENOMEM`。
   - 实现 `pipe2(O_DIRECT)` 分组边界与短读截断语义、`ioctl(FIONREAD = 0x541b)`，以及管道、标准输入/控制台与套接字的 `fstat` 合成元数据（共享同一管道 inode，修复 `dup204`）。
   - 修复 `os/src/disk/vfs/rv_socket.rs` 中 `peek_stream(&self.ram.borrow(), ...).and_then(...)` 临时 `Ref` 跨 `consume(&mut self.ram.borrow_mut(), ...)` 导致的 `RefCell already borrowed` panic（`1c41d04`）。
2. **`/proc/sys/fs/` sysctl 接口**（`os/src/disk/vfs/procfs.rs`）：
   - 新增可读写 `/proc/sys/fs/pipe-max-size`（默认 `1048576`）、`/proc/sys/fs/pipe-user-pages-soft`（默认 `16384`）和 `/proc/sys/fs/lease-break-time`（默认 `45`），按用例隔离重置。
3. **文件租约与异步 I/O 通知**（新增 `os/src/disk/vfs/lease.rs`，接入 `os/src/disk/rv_vfs.rs`、`kernel/src/la_suite_process.rs`）：
   - 实现 `F_SETLEASE`（1024）、`F_GETLEASE`（1025）、`F_SETOWN`（8）、`F_GETOWN`（9）、`F_SETSIG`（10）、`F_GETSIG`（11）、`F_SETOWN_EX`（15）、`F_GETOWN_EX`（16）及 `O_ASYNC` 管道写通知。
   - 在 `open` 与 `truncate`（`syscall_may_block`）接入真实租约冲突检测、`SIGIO`/自定义信号投递、读/写降级与 `lease-break-time` 定时唤醒（RV `park_file_waiter` 与 LA `State::LeaseWait`）。
4. **`splice`、`readahead` 与 `O_PATH`**（`os/src/disk/vfs/file_copy.rs`、`os/src/disk/vfs.rs`）：
   - 实现 `splice`（系统调用 76），支持文件↔管道、管道→管道、管道↔UNIX 流及 `SPLICE_F_NONBLOCK`、`EBADF`/`EINVAL`/`ESPIPE`/`O_APPEND` 和 LA `SIGPIPE` 语义。
   - 实现 `readahead`（系统调用 213）的参数/描述符检查与有界 EXT4 预读，并补齐 `O_PATH`（`0o10000000`）打开与描述符拒绝语义。
5. **RAM 工作区 `statfs` 与 RV `KernelStack::drop` TLB 刷新**：
   - `os/src/disk/vfs/statfs.rs` 对可写 RAM 工作区节点返回真实页池容量而非 4 GiB 只读 EXT4 容量，修复 `fsync02` 在 `la/glibc` 上写入超过 40 MiB 触发 `ENOSPC` 的问题。
   - 定位并修复多用例批跑中 RV musl `readahead01` 确定性 `Exception(LoadPageFault)`（`bad addr = 0x22`）：`os/src/task/pid.rs` 的 `KernelStack::drop` 解除 `KERNEL_SPACE` 内核栈映射后未执行 `sfence.vma`，下一用例同 PID 复用释放物理页作用户 `.bss` 后，内核通过旧 TLB 写入破坏 `ld-musl` 的 `ldso.ctor_visitor`。在 `KernelStack::drop` 末尾补充 `sfence.vma` 后连续 49 题批跑零异常。
6. **`fcntl07` 根因核查**：
   - 基线与本轮四列均在 `fcntl07.c:128: exec failed` 报错（`rc=2, 4 TBROK`）。核查确认 `fcntl07` 通过 `execvp("fcntl07", ...)` 按 `$PATH` 自执行，而现有 `run_disk_suite.py` 与原盘脚本均未将 `ltp/testcases/bin` 纳入 `$PATH`；不伪造路径绕过，保留实测结果。

### 原题断言与退出状态（RV/LA × musl/glibc 四列）

在基线 `149055a`（`build/c-2700-round5/ltp-before`）与本轮 P1+P3（`build/c-2700-round5/ltp-after`）上执行完全相同的 49 题 × 4 组合（196 次 LTP 执行），格式为 `退出码:TPASS/TFAIL/TBROK/TCONF`：

| 原题 | 改前四列（`149055a`） | 改后四列（`a0a96e6`） | 改前首错 → 改后状态 |
| --- | --- | --- | --- |
| `dup204` | `2:1/0/1/0` ×4 | `0:4/0/0/0` ×4 | `fstat(pipe) EBADF` → 四列全通过 |
| `fcntl23` / `fcntl23_64` | `1:0/1/0/0` ×4 | `0:1/0/0/0` ×4 | `F_SETLEASE EINVAL` → 四列全通过 |
| `fcntl24` / `fcntl24_64` | `1:0/1/0/0` ×4 | `0:1/0/0/0` ×4 | `F_SETLEASE EINVAL` → 四列全通过 |
| `fcntl25` / `fcntl25_64` | `1:0/1/0/0` ×4 | `0:1/0/0/0` ×4 | `F_SETLEASE EINVAL` → 四列全通过 |
| `fcntl26` / `fcntl26_64` | `1:0/1/0/0` ×4 | `0:1/0/0/0` ×4 | `F_SETLEASE EINVAL` → 四列全通过 |
| `fcntl27` / `fcntl27_64` | `1:0/2/0/0` ×4 | `0:2/0/0/0` ×4 | `F_SETLEASE EINVAL` → 四列全通过 |
| `fcntl30` / `fcntl30_64` | `2:0/0/1/0` ×4 | `0:4/0/0/0` ×4 | `/proc/sys/fs/pipe-max-size ENOENT` → 四列全通过 |
| `fcntl31` / `fcntl31_64` | `1:0/1/0/0` ×4 | `0:5/0/0/0` ×4 | `F_SETOWN_EX`/`F_GETOWN_EX` 缺失 → 四列全通过 |
| `fcntl32` / `fcntl32_64` | `1:0/9/0/0` ×4 | `0:9/0/0/0` ×4 | `F_SETLEASE` 冲突/降级缺失 → 四列全通过 |
| `fcntl33` / `fcntl33_64` | `6:0/0/1/0` ×4 | `0:7/0/0/0` ×4 | `/proc/sys/fs/lease-break-time ENOENT` → 四列全通过 |
| `fsync02` | `0:1/0/0/0` ×3, `la/glibc 2:0/0/1/0` | `0:1/0/0/0` ×4 | `la/glibc write ENOSPC` → 四列全通过 |
| `pipe12` | `2:0/0/1/0` ×4 | `0:6/0/0/0` ×4 | `F_GETPIPE_SZ EINVAL` → 四列全通过 |
| `pipe2_01` | `2:4/0/1/0` ×4 | `0:7/0/0/0` ×4 | `pipe2(O_DIRECT) EINVAL` → 四列全通过 |
| `pipe2_04` | `2:0/0/1/0` ×4 | `0:2/0/0/0` ×4 | `F_SETPIPE_SZ EINVAL` → 四列全通过 |
| `splice01` | `2:0/0/1/0` ×4 | `0:1/0/0/0` ×4 | `splice ENOSYS` → 四列全通过 |
| `splice02` | `2:0/0/1/0` ×4 | `0:1/0/0/0` ×4 | `splice ENOSYS` → 四列全通过 |
| `splice03` | `1:0/7/0/0` ×4 | `0:7/0/0/0` ×4 | `splice ENOSYS` → 四列全通过 |
| `splice04` | `2:0/0/1/0` ×4 | `0:1/0/0/0` ×4 | `splice ENOSYS` → 四列全通过 |
| `splice05` | `2:0/0/1/0` ×4 | `0:1/0/0/0` ×4 | `splice ENOSYS` → 四列全通过 |
| `fcntl35` | `36:0/0/0/1` ×4 | `2:0/0/1/0` ×4 | 越过 `pipe-max-size`，现止于 B 依赖 `getpwnam(nobody)` |
| `fcntl37` | `32:0/0/0/1` ×4 | `32:0/0/0/1` ×4 | 越过 `F_GET/SETPIPE_SZ`，现止于 B 依赖 `syscall(90) capget` |
| `pipe15` | `2:0/0/1/0` ×4 | `32:0/0/0/1` ×4 | 越过 `F_GETPIPE_SZ`，现止于 A 依赖 `NOFILE 256 < 1024` |
| `readahead01` | `32:0/0/0/1` ×4 | `2:5/0/1/0` ×4 | 5 项全通过，现止于 B 依赖 `/proc/self/maps ENOENT`（RV musl 无异常） |
| `splice07` | `3:0/1/1/0` ×4 | `2:4/0/1/0` ×4 | 4 项全通过，现止于 B 依赖 `/proc/self/maps ENOENT` |
| `fcntl07` | `2:0/0/4/0` ×4 | `2:0/0/4/0` ×4 | `execvp("fcntl07")` 依赖 `$PATH` 含 `ltp/testcases/bin` |

- 合计新增通过：**27 个原题四列全部转为 `rc=0` + `fsync02` 在 `la/glibc` 修复 = 109 次新增通过的 LTP 执行**（四列每列 +27 题，LA glibc +28 题）。
- 15 个第四轮回归守卫用例（`mknod01`、`fcntl34`、`fcntl36`、`linkat01`、`dup05`、`sendfile03`、`fallocate01–03`、`copy_file_range03`、`write01`、`lseek11`、`access04`、`statx01`、`statx02`）四列全部与基线一致，零回归。

## P3 文件 I/O 性能优化

### 优化实现
1. **VirtIO 64 KiB 合并读、预读与 128 KiB 静态 BSS 扇区缓存**（`os/src/disk/{sector_cache.rs,virtio_blk.rs,mod.rs}`、`kernel/src/la_disk.rs`）：
   - 将共享 `SectorCache` 从 16 槽（8 KiB）扩展至 256 槽（128 KiB = 32 个 4 KiB 块），静态放置于 `.bss`（通过 `&'static mut SectorCache` 持有，避免超过 LA 64 KiB `boot_stack`）。
   - 将 RV/LA VirtIO DMA 数据缓冲扩大至 64 KiB（`MAX_TRANSFER_BYTES = 16 * 4096`），`read_blocks` 在缓存缺失时单次请求读取最多 64 KiB 并按磁盘容量裁剪预读窗口，同步填充扇区缓存。
2. **EXT4 连续 extent 合并读取**（`os/src/disk/ext4.rs`）：
   - 新增 `Ext4::physical_run` 解析已校验 extent 叶中的连续物理块/空洞长度，使 `Ext4::read_data` 跨连续块单次向下层发起读取。
3. **小块读写与 RAM 文件写路径降开销**（`os/src/disk/vfs.rs`、`os/src/disk/vfs/ram.rs`）：
   - 在 `FileState` 复持 `io_scratch: RefCell<[u8; IO_BYTES]>`，消除常规文件、管道、控制台每次读写在内核栈上初始化 4 KiB 零缓冲的开销；在 `FileState::io` 为 RAM 节点增加 `Ram::regular_size` 快速路径。
   - 在 RV（及宿主测试）新增 `Ram::write_user`，对未映射 RAM 文件直接从用户页写入页池并在跨页部分缺页写入空洞时清零未覆盖尾部，保留第四轮已验证的 RV 直接读收益；**LA 严格保持缓冲写/读路径，不重新引入已确认退化的直接用户页复制**。

### 成对性能对照（基线 `149055a` vs 本轮 `a0a96e6`）

全部对照固定宿主 CPU 2、同原盘同 QEMU 参数，采用交替次序（`before→after`、`after→before`、`before→after`）各 3 对取中位数。

#### 1. EXT4 1 MiB 冷读与 VirtIO 请求数（复用第三轮固定夹具 + QEMU `-trace`）

| 架构 | 1 MiB 冷读中位数 ms | 200 页热读中位数 ms | VirtIO 读请求数 |
| --- | ---: | ---: | ---: |
| RV | 64.34 → **13.10**（-79.6%，4.91×） | 14.88 → **12.99**（-12.7%） | 477 → **42**（-91.2%） |
| LA | 54.21 → **16.33**（-69.9%，3.32×） | 16.47 → **15.88**（-3.6%） | 473 → **40**（-91.5%） |

#### 2. 原盘 `iozone 3.506`（`-t 4 -i 0 -i 1 -r 1k/-r 64k -s 1m`，四进程合计中位数，kB/s）

| 架构与运行库 | 1 KiB 首写 | 1 KiB 重写 | 1 KiB 读取 | 1 KiB 重读 | 64 KiB 首写 | 64 KiB 重写 | 64 KiB 读取 | 64 KiB 重读 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| RV musl | 14824 → **17614** (+18.8%) | 15152 → **17677** (+16.7%) | 16954 → **18274** (+7.8%) | 17462 → **18409** (+5.4%) | 244035 → **319519** (+30.9%) | 212582 → **249882** (+17.5%) | 287335 → 287251 (-0.0%) | 262356 → **303570** (+15.7%) |
| RV glibc | 16011 → **16336** (+2.0%) | 15701 → **17414** (+10.9%) | 17213 → **17670** (+2.7%) | 17668 → **18017** (+2.0%) | 255811 → **300832** (+17.6%) | 197383 → **235354** (+19.2%) | 245671 → **291659** (+18.7%) | 290424 → 268285 (-7.6%) |
| LA musl | 7335 → **7385** (+0.7%) | 7390 → **7825** (+5.9%) | 7425 → **8050** (+8.4%) | 7815 → **8012** (+2.5%) | 192840 → **199727** (+3.6%) | 145271 → **155338** (+6.9%) | 190657 → **215080** (+12.8%) | 197378 → 189555 (-4.0%) |
| LA glibc | 8140 → 8089 (-0.6%) | 7895 → **8051** (+2.0%) | 8490 → **8912** (+5.0%) | 8626 → 8259 (-4.3%) | 195084 → **213689** (+9.5%) | 134226 → 131067 (-2.4%) | 177559 → **181368** (+2.1%) | 152542 → **186414** (+22.2%) |

#### 3. 原盘 `lmbench_all lmdd`（1 MiB 写 + `fsync=1`，musl 三对中位数，kB/s）

| 架构 | 改前三次样本 | 改后三次样本 | 中位数变化 |
| --- | --- | --- | ---: |
| RV musl | 80388 / 77192 / 75874 | 98236 / 95769 / 96350 | 77192 → **96350**（**+24.8%**） |
| LA musl | 75350 / 67109 / 63163 | 62932 / 67238 / 67109 | 67109 → 67109（0.0%，无退化） |

## 工程回归与声明

- 宿主单测：`rustc --test --edition 2024 -O tests/ext4_host.rs` **64/64 通过**（新增管道容量/`O_DIRECT`/`FIONREAD`/`fstat`、`splice`、文件租约、`readahead`/RAM `statfs`、`Ram::write_user` 跨页缺页与空洞清零、多块 `SectorCache` 及 EXT4 连续 extent 合并断言）。
- 代码检查与官方双架构构建：`make fmt`、`make -j2 lint lint-la FEATURES=official` 零警告通过；`make -j2 all NAILONG_BUILD_PROFILE=official` 生成 `kernel-rv` 与 `kernel-la`（`kernel-la` 3 个 `LOAD` 段完整，`ekernel = 0x0c806000`）。
- 专项回归：`scripts/test-c-vfs.py` 7/7 全部 PASS（`rv`、`la`、`rv-pipe`、`rv-unix`、`la-unix`、`rv-file-mapping`、`la-file-mapping`）；`scripts/test-c-vfat.py --persistent` 双架构 PASS 且 `fsck.fat 4.2` 零错误；`scripts/test-c-process-vfs.py --checkout . --expect-execve --hard-links --record-locks` 双架构 PASS。
- 与 AB 协作提示：
  - **给 A**：`os/src/task/pid.rs` 的 `KernelStack::drop` 缺少 `sfence.vma` 会导致多用例批跑 PID 复用后用户页被旧内核栈 TLB 踩写，本轮已修复；`pipe15` 需要 `NOFILE >= 1024`（与 `#49` 相关）；P2 块设备原题待辅助块设备接口就绪后联测。
  - **给 B**：P0 权限类原题与 `fcntl35` 待真实凭据接口和 `nobody` 来源；`fcntl37` 待 `capget`（90）；`readahead01`（已 5 TPASS）与 `splice07`（已 4 TPASS）待 `/proc/self/maps`；`fcntl07` 待原运行环境 `$PATH` 核对。
- **成绩边界声明**：本轮全部 LTP 通过数与性能对照均为 C 个人本地专项验证证据，不代表全队集成验收，也不等同于正式评测成绩（当前团队正式得分基线仍为 `1252.99`）。
