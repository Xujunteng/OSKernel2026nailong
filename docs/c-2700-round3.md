# C 第三轮文件系统冲刺

由 [C #47](https://github.com/Xujunteng/OSKernel2026nailong/pull/47) 的 `36b43cf` 接续。远程 `main` 核对为 `4b22978`。本轮对照采用 Rust 1.99.1、QEMU 9.2.1、单核 RV 128 MiB、LA 1 GiB 和未改动的 pre-20250615 只读原盘。RV 串口为 OpenSBI v1.7。镜像摘要沿用[第一轮记录](c-2700-round1.md)。正式评测基线 1252.99 分，目标 2700 分。本文数据来自 C 专项回放。

[A #49](https://github.com/Xujunteng/OSKernel2026nailong/pull/49) 保留在独立 PR，整组 lmbench 和采样波动仍在 [#50](https://github.com/Xujunteng/OSKernel2026nailong/issues/50) 跟踪。[B #45](https://github.com/Xujunteng/OSKernel2026nailong/pull/45) 的集成已在基线中。

## tmpfs 与只读重挂载

- 在共享 RAM 页池上建立独立 tmpfs 根 inode 和挂载实例。挂载覆盖原目录，路径跟随符号链接，从挂载根解析 `..` 回到外部父目录。已打开的底层目录 fd 继续引用原目录。卸载后恢复原内容并回收该卷的 RAM 页。持有 cwd、打开的 fd、文件映射、可执行文件或子挂载时返回 `EBUSY`。
- `MS_REMOUNT | MS_RDONLY` 更新挂载状态并保留数据。打开写入描述符或有可写共享映射时返回 `EBUSY`。切到只读后限制普通文件写入及截断、创建、unlink、rename、link、权限和时间修改，并使 `faccessat(..., W_OK)` 返回 `EROFS`。允许读出原内容，也可重挂载为可写。tmpfs 实例有独立文件系统标识，link/rename 跨实例返回 `EXDEV`。
- `statfs` 报告 tmpfs 类型、只读状态和实际可用的共享页池、inode 额度，`/proc/mounts` 显示当前挂载及状态。支持初次挂载的 `mode`、`uid`、`gid`。当前每个 VFS 状态最多八个实例，沿用 40 MiB 驻留预算，根文件系统替换、同一挂载点叠挂、lazy unmount 和 `size=` 配额待扩展。现有 VFAT 挂载和真实设备检查继续由原路径处理。 [mount(2)](https://man7.org/linux/man-pages/man2/mount.2.html) · [Linux tmpfs](https://docs.kernel.org/filesystems/tmpfs.html)
- `access04` 基线四列先报 tmpfs `ENODEV`，然后在 300 MiB 后备文件 `test_dev.img` 返回 `ENOSPC`。修复版四列退出准备阶段，进入原题 `access04.c:92` 后因 `getpwnam("nobody")` 的 `ENOENT` 停止。四列均为 0 TPASS。账号来源和真实 setuid 由 B 处理。双架构来宾专项检查了路径覆盖、相对路径、跨卷操作、忙卸载、只读访问与修改错误、恢复挂载和文件字节。 [LTP access04](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/access/access04.c)

## 命名 FIFO 和同步接口

- RV/LA 的 asm-generic `mknodat` 创建 FIFO 与普通文件节点。musl/glibc 的 `mknod` 经同一 ABI，初始权限应用 umask。FIFO 的每个 inode 共用一条现有管道队列，多个独立 open 管理各自端点。阻塞 open 等对端接入，非阻塞写端无读者返回 `ENXIO`，`O_RDWR` 可以立即打开。数据经过队列传输，保留 `PIPE_BUF` 原子写和 EOF、`EAGAIN`、`EPIPE`、poll 就绪语义。unlink 后已有 fd、dup/fork 引用和正在等待的 open 保留 inode，最后引用消失才回收。
- LA VFS 写端在 `EPIPE` 时向调用线程送达 `SIGPIPE`，沿用现有信号递送。RV 保留已有行为。来宾探针覆盖跨进程阻塞 open 与实际数据传输、unlink 后 fstat/EOF。宿主测试另检查多开、关闭后 `POLLHUP`、初始无写者状态和 `O_RDWR`。
- 补齐 `sync` 和 `syncfs` 的共享入口。RAM 文件直接写入内存。已有 VFAT 可写挂载通过 VirtIO 原有 flush 路径提交。全局 `sync` 沿用 Linux 无错误返回的接口，`syncfs` 校验 fd 并传递设备错误。 [fifo(7)](https://man7.org/linux/man-pages/man7/fifo.7.html) · [LTP write04](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/write/write04.c)

## 文件系统原题的剩余依赖

| 原题 | 实际下一步所需接口 |
| --- | --- |
| `fallocate04` | 真实辅助卷，创建、格式化、挂载并检查各文件系统的预分配、挖洞、清零、折叠和插入语义。 [LTP](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/fallocate/fallocate04.c) |
| `fallocate05/06` | 真实辅助卷的空间耗尽、预分配及挖洞回收。06 请求至少 1024 MiB 的设备。 [LTP 05](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/fallocate/fallocate05.c) · [LTP 06](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/fallocate/fallocate06.c) |
| `copy_file_range01/02` | 01 需要挂载辅助卷并比对跨卷数据和偏移。02 需要辅助卷和普通、FIFO、字符及块设备 fd 等边界条件，还探测不可变属性及 swap。 [LTP 01](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/copy_file_range/copy_file_range01.c) · [LTP 02](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/copy_file_range/copy_file_range02.c) |
| `fsync01/04` | 01 在辅助卷核对真实文件写入和 fsync。04 写 32 MiB 并从设备写扇区计数检查已提交字节，明确跳过 tmpfs。 [LTP 01](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/fsync/fsync01.c) · [LTP 04](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/fsync/fsync04.c) |
| `sendfile07/07_64` | 首错为 `socketpair(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK)` 的 `ESOCKTNOSUPPORT`。共享 Unix socketpair 目前仅支持流式，现有网络数据报不覆盖 Unix 域报文。后续由 B 的 Socket 路线处理。 [LTP](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/sendfile/sendfile07.c) |

设备类原题仍在申请辅助盘时遇到 `ENOSPC`。选择沿用 B #33 的独立可写测试盘路线。`LTP_DEV` 要指向可打开的真实块节点，`BLKGETSIZE64` 至少要满足该题指定容量。之后还要验证原盘的格式化工具，提供对应的可写文件系统，`fsync04` 还需从 `/sys/block/.../stat` 读取真实扇区计数。纯 RAM loop 不能提供当前用例所需容量。Basic 的 `/dev/vda2` 仍依赖正式盘布局。 [B #33](https://github.com/Xujunteng/OSKernel2026nailong/pull/33) · [LTP 设备准备](https://github.com/linux-test-project/ltp/blob/20240524/lib/tst_device.c)

`fsync03` 四列通过 `mkfifo`，下一步 `socket(AF_UNIX, SOCK_STREAM)` 返回 `EAFNOSUPPORT`，原题报告 TCONF。当前共享 Unix 实现提供流式 socketpair，单独的 Unix socket 仍由 B 跟踪。`mknod01` 的普通文件和 FIFO 子项各通过一条，首个字符设备子项仍失败。`mknod02–05` 中受影响的账号及凭据测试与 `mknod08` 留待 B 的能力接入后再验收。

## 原题通过数

选取 38 个原题，RV/LA × musl/glibc 共 152 个可对照组合。每列为基线 → 修复版的串口 TPASS 数。所有原有 TPASS 保留，新增 **62 条**。原题 `write04`、`mknod06`、`mknod09`、`mknodat01` 和 `pipe02` 的四列均退出 0。`mknod01` 的子项通过数计入增量，整题保留失败状态。两架构 QEMU 都正常关机。

| 原题 | RV musl | RV glibc | LA musl | LA glibc |
| --- | ---: | ---: | ---: | ---: |
| write04 | 0 → 1 | 0 → 1 | 0 → 1 | 0 → 1 |
| mknod01 | 0 → 2 | 0 → 2 | 0 → 2 | 0 → 2 |
| mknod06 | 0 → 6 | 0 → 6 | 0 → 6 | 0 → 6 |
| mknod09 | 0 → 1 | 0 → 1 | 0 → 1 | 0 → 1 |
| mknodat01 | 0 → 5 | 0 → 5 | 0 → 5 | 0 → 5 |
| pipe02 | 1 → 1 | 1 → 1 | 0 → 1 | 0 → 1 |
| access04 | 0 → 0 | 0 → 0 | 0 → 0 | 0 → 0 |
| **新增** | **15** | **15** | **16** | **16** |

## I/O 对照

RAM 密集和连续偏移优先按逻辑页号直接读取页记录，稀疏页仍按二分查找。写入复用一次已确认的连续页记录区间。完整覆盖的预留页在写入前省去一次 4 KiB 清零。部分写入、映射缺页和预分配继续初始化新页，释放仍走原有页池。对照从已含 tmpfs/FIFO 和同步接口的 `2d7aac8` 开始。

只读合成 EXT4 夹具以同一 ELF 连续读 1 MiB，从来宾冷缓存开始，再测同一 4 KiB 热页 200 次。RV 使用 64 KiB 缓冲区，LA 使用 16 KiB 缓冲区。每个版本每架构三次，固定同一宿主 CPU。QEMU 的 `virtio_blk_handle_read` 按文件 extent 过滤后，每次有 257 次真实 8 扇区请求，覆盖 256 个顺序数据块和一次热身，随后 200 次热读命中现有缓存。两边均无 VirtIO 写请求。客体冷读取中位数从 RV 62.39 到 58.21 ms、LA 56.66 到 58.06 ms。热读中位数每页 RV 67.28 → 70.33 µs、LA 80.15 → 86.27 µs。本轮没有更改 VirtIO 数据路径，冷读时间仍包含来宾拷贝、排队和设备完成。RV 的约 0.23 ms/4 KiB 与 LA 的约 0.23 ms/4 KiB 是冷读总耗时按请求数量平摊。主机页缓存未清空。

原盘 iozone 3.506 使用同一个 `-t 4 -i 0 -i 1 -r 1k -s 1m` 吞吐子命令。另以 64 KiB 记录诊断，在相同宿主 CPU 串行交替运行。RV 两对、LA 三对，四列共 40 个来宾命令均完成并退出 0。下表取 iozone 报告的工作进程合计中位数，单位为 kB/s。

| 平台与运行库 | 1 KiB 首写 | 1 KiB 读取 | 64 KiB 首写 | 64 KiB 读取 |
| --- | ---: | ---: | ---: | ---: |
| rv musl | 10848 → 13260 | 11605 → 15995 | 226000 → 263938 | 212625 → 225016 |
| rv glibc | 13820 → 15129 | 10010 → 14002 | 213028 → 239149 | 302784 → 210954 |
| la musl | 7204 → 6897 | 7291 → 7458 | 178458 → 188515 | 199727 → 199727 |
| la glibc | 7614 → 7861 | 8314 → 8465 | 185366 → 197341 | 187437 → 168614 |

64 KiB 首写四列提高约 6%–17%。1 KiB 首写在 LA musl 的中位数下降约 4%，其基线各轮在 3,604–21,046 kB/s 之间波动。64 KiB 读取的 RV 和 LA glibc 中位数分别下降约 30% 和 10%。这组测量无法确认普遍的读吞吐提升。两种记录大小的差距说明该 iozone 子项受每次调用及用户缓冲区搬运开销影响，测试数据文件使用 RAM 后备。冷读的请求开销需要单独量化，整组 iozone 成绩待正式复测。

## 复现与证据

```sh
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
make fmt
make -j2 lint lint-la FEATURES=official
make -j2 all NAILONG_BUILD_PROFILE=official
rustc --edition=2024 --test tests/ext4_host.rs -o "$OUT/ext4-host"
"$OUT/ext4-host"
python3 scripts/test-c-vfs.py --output "$OUT/vfs"
python3 scripts/test-c-vfat.py --persistent --output "$OUT/vfat"
python3 scripts/test-c-process-vfs.py --checkout . --expect-execve \
  --hard-links --record-locks --output "$OUT/process-vfs"
python3 scripts/run_disk_suite.py "$INVENTORY" --group ltp --rv-musl-lp64d \
  --case access04 --case write04 --case mknod01 --case mknod06 \
  --case mknod09 --case mknodat01 --case pipe02 --case fsync03 \
  --case fallocate04 --case fallocate05 --case fallocate06 --case copy_file_range01 \
  --case copy_file_range02 --case fsync01 --case fsync04 --case sendfile07 \
  --rv-user-timeout-ms 16000 --la-user-timeout-ms 16000 \
  --case-timeout 20 --timeout 280 --output "$OUT/ltp"
```

宿主 EXT4/VFS 56 项、双架构合成 tmpfs/FIFO 探针、双架构文件映射、Unix 流式 socketpair 和文件表探针通过。双架构 VFAT 写入、冷启动回读及 `fsck.fat -n` 通过，夹具中的原 EXT4 分区摘要保持一致。VFAT 写回使用可丢弃的合成介质，历史盘以只读模式挂接。双架构正式配置采用 locked/offline 构建。原题串口、ELF 校验、内核与镜像 SHA-256、QEMU 参数、退出记录和性能对照脚本保存在本地 `build/c-2700-round3/`。
