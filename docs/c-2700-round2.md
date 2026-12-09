# C 第二轮文件系统冲刺

以 C #47 的 `b902589` 为专项对照。原题来自只读 pre-20250615 双架构原盘，沿用第一轮的镜像 SHA-256。专项使用 Rust 1.99.1、QEMU 9.2.1、单核 RV 128 MiB 和 LA 1 GiB，RV 串口显示 OpenSBI v1.7。平台基线仍为 1252.99，目标为 2700。 [第一轮镜像与成绩记录](c-2700-round1.md) · [C #47](https://github.com/Xujunteng/OSKernel2026nailong/pull/47) · [A #48](https://github.com/Xujunteng/OSKernel2026nailong/pull/48) · [A #49](https://github.com/Xujunteng/OSKernel2026nailong/pull/49) · [B #45](https://github.com/Xujunteng/OSKernel2026nailong/pull/45)

## RAM 文件容量

`write01` 创建 `test_file`，从 `BUFSIZ` 递减到 1 字节顺序写入。盘中 glibc 的 `BUFSIZ` 为 8192，累计需要 33,558,528 字节（32 MiB 加 4 KiB）。musl 为 1024，累计 524,800 字节。基线的路径是 `write → FileState::io → transfer_file → Ram::write`。在文件偏移 4,193,912 发起的 7663 字节写入返回 392。诊断内核在 RAM 层首次报错时记录偏移 4,194,304，RV 的下一个分片为 848 字节，LA 为 712 字节。两者均在旧的 `end > 1024 * 4096` 检查返回 `EFBIG`。后续调用从同一偏移开始，再次返回 `EFBIG`。 [LTP write01 原题](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/write/write01.c)

- 节点按逻辑页号保存有序的已分配页，64 位逻辑长度与实际驻留量分开。稀疏增长只更新长度，读洞返回零，`st_blocks` 按实际分配页计数。单次分配以全局可用页数为边界，巨大的 `fallocate` 请求可以在分配前返回 `ENOSPC`。
- 40 MiB 驻留预算覆盖 glibc 原题的完整 8193 页，并留出同场 RAM 文件和共享映射空间。RV 沿用原有 8 MiB 静态后备，超出部分从现有页分配器按需借用，保留 32 MiB 可用页给 VM，释放后归还原分配器。LA 从已有低地址静态后备保留 40 MiB，正式配置的可写段结束于约 204 MiB，低 RAM 上界为 256 MiB。架构的进程和 VM 配额沿用各自基线。
- 常规写入在页边界保留实际进度，首次无可用页时返回 `ENOSPC`。`fallocate` 整段预留失败时保留原文件内容、长度、分配和映射。空洞与未写入的预分配页可用 `SEEK_DATA` 和 `SEEK_HOLE` 区分，已写入页按 4 KiB 粒度判定。
- 截断清除末页尾部并释放越界页。失效的共享页在最后一个映射引用释放前保留物理后备。硬链接、打开后 unlink 和 `copy_file_range` 仍通过同一 inode 读写。宿主测试覆盖 1 TiB 稀疏偏移、`st_blocks`、容量耗尽后的短写、`KEEP_SIZE` 回收和 `off_t` 上界。 [Linux shmem 的寻洞及截断语义](https://github.com/torvalds/linux/blob/v6.12/mm/shmem.c)

## 原题回放

各列为基线 → 修复版的实际 TPASS 数。`sendfile` 对普通文件复用内核分段复制，分别推进显式偏移和文件描述符位置，并保留完成前缀。RAM/FAT 普通文件和已有的内存设备可作为受支持的输出。表中 `sendfile` 的普通和 `_64` ELF 分别执行，各自退出 0。 [Linux sendfile](https://github.com/torvalds/linux/blob/v6.12/fs/read_write.c#L1240-L1387) · [LTP lseek11](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/lseek/lseek11.c)

| 原题 | RV musl | RV glibc | LA musl | LA glibc |
| --- | ---: | ---: | ---: | ---: |
| write01 | 1 → 1 | 0 → 1 | 1 → 1 | 0 → 1 |
| lseek11 | 0 → 15 | 0 → 15 | 0 → 15 | 0 → 15 |
| sendfile02、02_64 | 0 → 4 | 0 → 4 | 0 → 4 | 0 → 4 |
| sendfile03、03_64 | 0 → 8 | 0 → 8 | 0 → 8 | 0 → 8 |
| sendfile04、04_64 | 0 → 10 | 0 → 10 | 0 → 10 | 0 → 10 |
| sendfile05、05_64 | 0 → 2 | 0 → 2 | 0 → 2 | 0 → 2 |
| sendfile06、06_64 | 0 → 2 | 0 → 2 | 0 → 2 | 0 → 2 |
| sendfile08、08_64 | 0 → 2 | 0 → 2 | 0 → 2 | 0 → 2 |

212 个原题组合完成基线与候选对照，两架构的 QEMU 均完成并退出 0，原有 TPASS 全部保留。表内新增 174 条 TPASS。其中 glibc `write01` 新增 2 条，四列 `lseek11` 新增 60 条，普通和 `_64` 的六对 `sendfile` 新增 112 条。RV 的 `ftest01` 在 12 秒回放中另有 5 条 TPASS 变化，25 秒的基线复跑已重现相同断言，归为时限差异。LA glibc 的 25 秒候选轮也曾超时。固定同一宿主 CPU、使用 60 秒来宾时限单独复跑，基线和最终版均有 3 条 TPASS，来宾和 QEMU 都退出 0。复跑证据见 `ftest-la-before/` 和 `ftest-la-release/`。

## 设备与账号准备

- `access04` 先尝试可写 tmpfs，创建目录和文件，再以 `MS_REMOUNT | MS_RDONLY` 重挂载。原盘在第一次 `mount` 得到 `ENODEV` 后走设备后备，尝试写满 300 MiB 的 `test_dev.img`，然后才会寻找 `/dev/loop-control` 或真实 loop 块设备。容量修复后，四列的后备文件创建报告 `ENOSPC`，均停在分配阶段。原题随后还要解析 `nobody` 并切换真实凭据，待 B 提供账号与切换能力后可联测。 [LTP access04](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/access/access04.c) · [LTP 挂载准备](https://github.com/linux-test-project/ltp/blob/20240524/lib/tst_test.c#L950-L970) · [LTP 设备后备](https://github.com/linux-test-project/ltp/blob/20240524/lib/tst_device.c#L273-L316)
- `fallocate04–06`、`copy_file_range01/02` 和 `fsync01/04` 同样在申请辅助设备时受阻。其中 `fsync04` 要在真实块设备上核对已写扇区。另有 `sendfile07` 需要 UNIX 数据报 socketpair，`sendfile09` 和 `sendfile09_64` 的原盘 ELF 检查 5 GiB 可用空间，`write04` 首错为命名 FIFO 的 `mknod`。
- `access01–03`、`faccessat202` 与 `stat01` 的账号准备交 B 的真实凭据路径。Basic 的 `/dev/vda2` 等待真实评测盘布局或新的可复现证据。 [第一轮挂载定位](c-2700-round1.md#basic-mount-和-umount)

## 文件路径性能

短路径查找原先复制路径并初始化两个 4 KiB 缓冲区。RAM 查找未命中时扫描 512 个节点，关闭仍有目录项的文件也会检查进程和描述符引用。现在只在跟随符号链接时准备展开缓冲区，目录扫描到最后一个仍存活的节点，仍有硬链接的 inode 在 close 时跳过回收扫描。文件页计数直接使用节点的已分配页数，分配从空闲页提示位置继续，避免为每个扩展页重扫整个池。低层 EXT4 读取和映射共用 16 槽的已验证 inode 缓存。对同一只读卷，其 inode、extent 根和大小可跨后续读、`fstat` 及 mmap 装载复用，切换用例时与目录索引同步清除。宿主计数验证了热读加 `fstat` 只发出一次文件数据 `ReadAt`，并验证同编号 inode 切换镜像后返回新内容和长度。VirtIO 驱动沿用当前队列和扇区缓存。

同一只读 EXT4 夹具、同一来宾 ELF，固定到同一宿主 CPU 顺序回放基线与候选。每项预热 32 次，统计 5 轮的单操作耗时中位数，常规系统调用每轮 1000 次，映射每轮 400 次。RV 独立跑三轮成对启动，表中取三轮中位数。LA 跑一轮成对启动。各次 ELF 校验、来宾退出和 QEMU 退出均通过。下表单位为 µs。

| 操作 | RV 基线 → 候选 | LA 基线 → 候选 |
| --- | ---: | ---: |
| stat，路径穿过两个 EXT4 目录 | 239.68 → 83.92 | 284.68 → 206.60 |
| fstat，已打开 RAM 文件 | 53.55 → 48.27 | 63.39 → 53.47 |
| open + close | 286.39 → 123.92 | 365.16 → 268.19 |
| RAM pwrite，4 KiB | 64.36 → 60.22 | 74.08 → 65.04 |
| RAM pread，4 KiB | 64.30 → 58.44 | 68.10 → 64.50 |
| EXT4 pread，4 KiB 热读 | 618.91 → 66.00 | 563.45 → 71.21 |
| RAM mmap + 首读缺页 + munmap | 153.54 → 138.11 | 194.90 → 182.84 |

这些是局部 QEMU 计时。RAM 读写及 mmap 的探索轮数据有波动。最终 RV 三轮的热 `pwrite` 候选中位数分别为 115.62、59.94 和 60.22 µs。EXT4 热读两次实验方向一致，冷盘吞吐和单次 VirtIO 延迟仍待专项计数。原盘 lmbench 的 `lmdd label='File /var/tmp/XXX write bandwidth:' of=/var/tmp/XXX move=1m fsync=1 print=3` 保留原版 ELF 和参数，在同一宿主 CPU 顺序执行，每个版本各五次。RV 中位数从 80,871 到 92,885 KB/s，LA 从 60,597 到 68,858 KB/s。RV 全部按需借页的中间版本曾从 80,344 降到 41,462 KB/s。只切换 RAM 后备策略的对照恢复了 1 MiB 顺序写入的带宽，因此最终保留原 8 MiB 快速后备。组级校准和时限由 A/B 继续跟踪。

## 复现与证据

`build/c-2700-round2/` 本地保存旧版容量跟踪 `baseline-trace/`、基线 `baseline/`、`sendfile-before/` 和 `extra-before/`，以及双架构候选 `final/`。增加 EXT4 inode 缓存后的 `cache-regression/` 复跑 64 个原题组合，最终版在 `release/` 复跑 112 个组合，与前一版本共有的 108 个组合保持相同的 TPASS 和来宾退出状态。性能夹具、宿主驱动与实测数据见 `fs-perf-short.rs`、`perf-repeat-release.py`、`perf-repeat-la.py`、`steady-release*/`、`steady-la-release/` 和 `lmdd-release/`。各轮保留内核与原盘摘要、ELF 校验结果、串口、QEMU 命令和退出状态。离线正式配置、格式和 Clippy 检查通过。宿主 EXT4/VFS 55 项和双架构来宾 VFS、文件映射、硬链接、记录锁与进程文件表探针通过。来宾探针使用各自只读的合成 EXT4 夹具。

```sh
make -j2 all NAILONG_BUILD_PROFILE=official
make lint lint-la FEATURES=official
rustc --edition=2024 --test tests/ext4_host.rs -o "$OUT/ext4-host"
"$OUT/ext4-host"
python3 scripts/test-c-vfs.py --output "$OUT/vfs-probe"
python3 scripts/test-c-process-vfs.py --checkout . --expect-execve \
  --hard-links --record-locks --output "$OUT/process-vfs"
python3 scripts/run_disk_suite.py "$INVENTORY" --group ltp --rv-musl-lp64d \
  --case ltp:write01 --case ltp:access04 --case ltp:lseek11 \
  --case ltp:sendfile02 --case ltp:sendfile03 --case ltp:sendfile04 \
  --case ltp:sendfile05 --case ltp:sendfile06 --case ltp:sendfile08 \
  --case ltp:copy_file_range03 --rv-user-timeout-ms 12000 \
  --la-user-timeout-ms 12000 --case-timeout 15 --timeout 150 --output "$OUT/ltp"
```
