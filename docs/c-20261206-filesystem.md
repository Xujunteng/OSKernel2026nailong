# C 文件系统专项，2026-12-06

开发基线为 #35 的 `7f79bb8897c7d29303a233bd18c716baf84ce82f`，通过上轮本地 bundle 恢复。运行使用 Rust 1.99.1、QEMU 9.2.1、单核、1 GiB，RV 串口确认 OpenSBI 1.7。使用未修改的 pre-20250615 两张原盘，宿主在每次专项启动之前按固定清单校验整盘 SHA-256。公开评测器 checkout 为 `d1bb3a3c4b27274e196a2648518525c1a304e339`。

## EXT4 路径缓存

热点缓存保留 64 项，按两路查询并比较完整父 inode 和文件名。命中复用已验证的父目录与子项结果，跳过父 inode 读取。超过 48 字节的名称走完整 EXT4 查找，最长 255 字节。每个 case 开始清空缓存。解析始终查询 RAM 和虚拟覆盖层，挂载点按实时挂载状态解析。

`tests/ext4_host.rs` 共 49 项实跑通过。新增回归覆盖小目录、大目录、同名不同父目录、两个完全相同的 FNV-1a 哈希、255 字节名称、重复 open/stat/access、RAM 目录创建/移动/删除以及使用相同 inode 号换盘。热缓存的碰撞交替查询未产生任何 EXT4 `ReadAt` 调用。既有合成 VFAT 探针在 RV/LA 均通过，覆盖挂载路径遮盖、卸载与重新挂载。

原盘 BusyBox 在 shell 循环中执行 24 轮，每轮对 `/musl/busybox_cmd.txt`、`/musl/lmbench_testcode.sh`、`/musl/ltp/testcases/bin/open01` 和 `/musl/ltp/testcases/bin/preadv01` 执行 `test -r`、`test -s` 和打开读取首行。两版各架构的探针和 QEMU 均退出 0。统计 QEMU `virtio_blk_handle_read`，计入启动装载与正测试。表中时间为单次来宾启动到关机的宿主墙钟时间，包含启动和 I/O 波动。

| 架构 | VirtIO 读请求，前 → 后 | 宿主墙钟，前 → 后 |
| --- | ---: | ---: |
| RV | 29,257 → 28,372 | 18.689 s → 16.936 s |
| LA | 6,230 → 5,297 | 13.319 s → 12.642 s |

本地证据位于 `build/c-personal-20261206/{before-path,after-path}-{rv,la}/` 和 `path-mount-final/`，包括串口、生成的用例清单、QEMU 跟踪和结果。探针使用历史盘中的原 BusyBox，循环为定向工作负载。

## 私有 EXT4 文件映射

`mmap(MAP_PRIVATE)` 校验文件和 inode，保留已验证的只读 EXT4 来源。首次硬件访问、`mlock` 或内核用户缓冲区复制才分配页框和读取数据。文件来源独立于 fd，页框在读取成功后发布，读取失败时归还。LA fork 对已驻留私有页沿用 COW，RV 保留已驻留私有文件页的隔离复制，两边的未触页区域在 fork 时保持未触页。现有 RAM 文件及共享文件数据准备路径仍有待迁移。

双架构 locked/offline 官方配置构建成功。文件映射用户态探针在两架构核对了仅建立后卸载的映射、实际 EXT4 数据、关闭 fd 后读、跨页 `pread` copyout、同时存在的 RAM 文件共享映射、fork 私有写入隔离、`mprotect`、`mlock`、`msync`、部分末页填零、EOF 的 SIGBUS、`MAP_FIXED` 失败回滚与替换。使用每架构完全相同的探针 ELF 和只读合成 EXT4 盘，基线和候选来宾及 QEMU 都退出 0。

| 架构 | VirtIO 读请求，前 → 后 |
| --- | ---: |
| RV | 2,465 → 176 |
| LA | 2,410 → 121 |

同环境用原盘 BusyBox 准备工作目录并调用原版 lmbench 的三条文件命令。下表每项在两版均实际打印数值并退出 0。文件是 lmdd 新建的 RAM 文件，数值随来宾并行运行与宿主负载波动。

| 原盘指标 | RV，前 → 后 | LA，前 → 后 |
| --- | ---: | ---: |
| lmdd，KB/s | 127100 → 44890 | 41447 → 40710 |
| lat_pagefault，µs | 14.8094 → 15.6263 | 99.1729 → 114.4567 |
| lat_mmap，512 KiB 行的 µs | 501 → 560 | 1493 → 1222 |

对应证据位于 `{before-pager,after-pager}-{rv,la}/`、`pager-regression/` 和 `{before-lmbench,after-lmbench}-{rv,la}/`。

## RAM 文件预分配

`fallocate` 支持默认模式和 `FALLOC_FL_KEEP_SIZE`。调用先检查整个区间的容量，再分配和清零缺少的页。普通写入重用同一分配逻辑。区间不足时保留原内容、长度和页计数，文件偏移不变。用户态回归在 RV 和 LA 验证了 `st_blocks`、保留长度、已有数据、零填充、用尽页池时的失败回滚，以及页池满后仍可写入此前预分配范围。接口对照 Linux，未引入第三方代码。[Linux fallocate](https://man7.org/linux/man-pages/man2/fallocate.2.html)

| 原盘 musl LTP | RV，前 → 后 | LA，前 → 后 |
| --- | --- | --- |
| fallocate01 | ENOSYS / TCONF → 4 条 TPASS，退出 0 | ENOSYS / TCONF → 4 条 TPASS，退出 0 |
| fallocate02 | ENOSYS / TCONF → 8 条 TPASS，退出 0 | ENOSYS / TCONF → 8 条 TPASS，退出 0 |

四次修复后的原盘用例均由实际 ELF 执行，两次 QEMU 均退出 0。证据位于 `{before-fallocate,after-fallocate}-{rv,la}/` 及 `guest-preallocation-{rv,la}/`。

原盘 `lat_ctx -P 1 -s 32 2 4 8 16 24 32 64 96` 在本轮私有 EXT4 映射候选上，RV 输出 2、4、8 进程行并退出 0，但后续子进程在 `cleanup_overhead` 的 `0x1bedc` 读取管道描述数组时发生页异常。原 ELF 反汇编确认该地址在 `close` 前解引用数组。LA 输出 4、8、16、24 进程行，达到 120 秒来宾期限。暂未证明这些缺项由文件后备数据导致。日志位于 `after-ctx-{rv,la}/`。

## 4 KiB 块读取

RV 和 LA 的单 VirtIO 队列读取完整 4 KiB 时可用一个请求，短区间读写和 flush 继续使用原有协议。8 个扇区全命中时直接从现有 16 项扇区缓存复制。读缺失时发出一个块请求并更新各扇区条目，因而部分命中的块可能再读少量扇区。DMA 完成后直接复制到调用方缓冲区。

前后均以原盘 BusyBox 执行 `sha256sum /musl/lmbench_all`，来宾摘要和宿主 debugfs 对照一致。两架构来宾与 QEMU 均退出 0。统计覆盖引导、程序加载和原文件读取。

| 架构 | VirtIO 读请求，前 → 后 | 扇区数，前 → 后 | 墙钟，前 → 后 |
| --- | ---: | ---: | ---: |
| RV | 8,840 → 3,981 | 8,840 → 8,881 | 5.507 s → 1.642 s |
| LA | 11,606 → 4,443 | 11,606 → 11,667 | 3.079 s → 2.836 s |

相同路径循环的读请求也从 RV 28,372 降至 25,715、LA 5,297 降至 1,361。该循环的两次单轮墙钟分别为 RV 15.401 → 16.009 s 和 LA 10.910 → 12.733 s。单轮原盘 BusyBox 墙钟包含进程启动、文件装载和宿主负载变化。

宿主 EXT4 与 VFS 共 50 项通过。双架构官方配置 locked/offline 构建通过。独立 VFAT 合成盘的写入和重启后复读在两架构均通过。最终配置下原盘 glibc 的 `fallocate01`、`fallocate02` 在 RV 和 LA 各打印 4、8 条 TPASS 并退出 0。

原盘 iozone 顺序读写段 `-t 4 -i 0 -i 1 -r 1k -s 1m` 在预分配前后均打印四项正吞吐值，来宾和 QEMU 均退出 0。子进程累计吞吐中，RV 初次写入 22271.39 → 27966.28 KB/s、读取 26488.00 → 30383.68 KB/s，LA 初次写入 4044.55 → 6110.24 KB/s、读取 4295.63 → 6269.00 KB/s。这是单轮 RAM 文件结果。

证据路径为 `{before-bulk,final-bulk,before-batch,final-batch}-{rv,la}/`、`batch-vfat-verified/`、`final-fallocate-glibc-{rv,la}/` 及 `{before-iozone,after-iozone}-{rv,la}/`。

## preadv2 和 pwritev2

在共享 VFS 接入原生 64 位 `preadv2`、`pwritev2` 的默认模式。偏移 `-1` 使用并推进打开描述的当前偏移，显式偏移保留当前游标，非零 RWF 标志返回 EOPNOTSUPP。定位向量对不可定位的 fd 先返回 ESPIPE。向量数组在传输前一次读入内核并逐项校验有符号长度，允许读缓冲区覆盖原用户 iovec 数组。双架构用户态探针验证跨页数据、游标、错误返回、整组长度校验及覆盖 iovec 场景。双架构官方配置 Clippy 通过。接口对照 Linux，未引入第三方代码。[Linux 向量 I/O](https://man7.org/linux/man-pages/man2/readv.2.html)

| 原盘 musl LTP | RV，前 → 后 | LA，前 → 后 |
| --- | --- | --- |
| preadv201 | TCONF → 6/6 | 6/6 → 6/6 |
| preadv202 | TCONF → 8/8 | 6/8 → 8/8 |
| pwritev201 | TCONF → 6/6 | 6/6 → 6/6 |
| pwritev202 | TCONF → 7/7 | 4/7 → 7/7 |

候选八次原版 ELF 执行均退出 0。固定公开判分器对这组专项从 RV 0、LA 22 增至两架构各 27，合计增加 32 个公开判分点。判分输入以原盘脚本格式封装真实用例串口和真实退出码，保留在各专项的 `judge-input.log`。同一判分器对 `fallocate01/02` 的旧式 TPASS 日志给出零分，这两题记录实际通过和退出码。判分 JSON 为 `selected-ltp-d1bb3a3c.json`，综合评测总分待平台验收。
