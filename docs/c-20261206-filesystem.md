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
