# C 第一轮文件系统冲刺

正式提交源码为 `4b2297803f05d304f1007e4c9964a8feb685539f`，团队提供的正式基线为 1252.99 分。正式任务的逐列原始串口、镜像摘要和启动参数未取得。下文的原题断言与退出状态来自本机专项，可用于复现代码行为。

从该提交单独建立 `feat/c-2700-round1`。B #45 合入的进程、信号和运行库，以及 A #46 合入的 LA 调度均在基线内。C 复核了同一版本已有的 chmod/chown、硬链接、记录锁、flock 和文件映射截断失效。 [阶段集成 #44](https://github.com/Xujunteng/OSKernel2026nailong/pull/44) · [B #45](https://github.com/Xujunteng/OSKernel2026nailong/pull/45) · [A #46](https://github.com/Xujunteng/OSKernel2026nailong/pull/46)

## LTP

- RV 和 LA 共用文件创建掩码。初始值为 `022`，fork 复制当前值，exec 保留当前值。RAM 文件和目录在创建时应用掩码，后续的 chmod 仍按请求修改权限。 [Linux umask](https://man7.org/linux/man-pages/man2/umask.2.html)
- `faccessat2` 支持从 dirfd 查找相对路径、忽略绝对路径的 dirfd、检查空路径关联的 fd，以及按标志保留末尾符号链接。访问权限检查沿用当前来宾的 root 身份模型，实际与有效身份变更由 B 接续。 [Linux faccessat2](https://man7.org/linux/man-pages/man2/access.2.html)
- RAM 目录被 rmdir 后，原有 fd 可继续 fstat，`getdents64` 返回 `ENOENT`。共享的路径末段解析对空路径同样返回 `ENOENT`，适用于 unlinkat、mkdirat 和 renameat。
- `copy_file_range` 共用现有文件读写后备，核对普通文件、访问方向、追加标志和同 inode 的重叠范围。显式偏移和描述符的位置分别更新，达到 EOF 或写入空间不足时保留实际复制的前缀。新建的普通文件和目录以调用时的实时时钟初始化时间戳，复制写入更新 RAM 目标的 mtime 和 ctime。 [Linux copy_file_range](https://man7.org/linux/man-pages/man2/copy_file_range.2.html)

本轮用只读 pre-20250615 双架构原盘、QEMU 9.2.1、Rust 1.99.1、RV 串口 OpenSBI v1.7 和固定公开判分器 `d1bb3a3c`。以下摘要用于复跑核对。

| 镜像 | SHA-256 |
| --- | --- |
| RV | `95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8` |
| LA | `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50` |

表格记录基线到 `2f5fd6d` 的原题 TPASS 数。五题在四组合中修复后均退出 0，合计新增 53 条 TPASS。RV musl 的 `getdents02` 仍有一条旧接口跳过，其余三组合各保留两条跳过。

| 原题 | RV musl | RV glibc | LA musl | LA glibc | 修复前首错 |
| --- | ---: | ---: | ---: | ---: | --- |
| umask01 | 0 → 1 | 0 → 1 | 0 → 1 | 0 → 1 | 166 返回 ENOSYS，退出 1 |
| faccessat201 | 0 → 7 | 0 → 7 | 0 → 7 | 0 → 7 | 439 返回 ENOSYS，退出 32 |
| getdents02 | 9 → 12 | 6 → 8 | 6 → 8 | 6 → 8 | 仍读取到被移除目录的条目，退出 1 |
| unlink07 | 5 → 6 | 5 → 6 | 5 → 6 | 5 → 6 | 空路径返回 EINVAL，退出 1 |
| copy_file_range03 | 0 → 2 | 0 → 2 | 0 → 2 | 0 → 2 | 285 返回 ENOSYS，退出 2 |

同轮比较了 48 个有基线的相邻 LTP 用例组合，原有通过项均保留。覆盖 `read01`、`fstat02`、`faccessat01`、`open01`、`flock01`、`mmap20` 和 `truncate02`。

`access01–03` 四组合均报 `getpwnam("nobody")` 的 `ENOENT`，两张历史盘的根目录下均无 `/etc/passwd`。在原题进入用户身份断言前，B 需核对账号文件来源和真实凭据切换，C 据真实凭据接续 VFS 的权限处理。`faccessat202` 同样在准备阶段受账号阻断。`access04` 在进入路径断言前尝试创建测试设备文件，收到 `EFBIG` 后无法取得设备。这与 Basic 固定请求 `/dev/vda2` 是两条不同路径。glibc `write01` 在两架构均触及现有 RAM 单文件 4 MiB 上限，musl `write01` 已通过。后续 C 可按内存预算扩展大文件后备，再验证真实辅助设备的接入。

## lmbench

四列分别从基线运行原脚本，采用本机 120 秒来宾时限。RV 和 LA 的 musl 均打印了 `null/read/write` 三项，glibc 均打印了 `null/read` 两项。四列都在超时前没有打印 stat 指标。后来以 BusyBox 的 `sh -x` 跟踪原脚本，四列的最后一条启动命令都为 `lat_syscall -P 1 read`，都未打印该项结果。跟踪轮与其它编译、回归存在并行，墙钟数据不宜用于比较内核性能。

第一批超时发生在原脚本的文件路径和映射项目开始之前。B 已记录 RV 各次校准的大量用户态 CPU 时间。此前 RV `lat_ctx` 的 16 进程最小复现命中 8 个子进程槽上的 `fork EAGAIN`，该限制在 `4b22978` 仍存在。本轮局部回放未运行到 `lat_ctx`，由 A、B 使用已有最小复现复核调度、进程容量和运行库行为。 [B 的计时诊断](b-rv-lmbench.md) · [C 的 lat_ctx 复现](c-20261206-continuation.md#lat_ctx-定位和交接)

分别运行原来的 musl `lat_syscall -P 1 stat /var/tmp/lmbench` 和 glibc `lat_syscall -P 1 write`。stat 使用原脚本中的 mkdir、touch 参数准备文件。四次单项均打印正值，来宾程序和 QEMU 都退出 0。实测 RV stat/write 为 893.09/166.74 微秒，LA 为 979.66/118.58 微秒，记录在 `lmbench-file-{rv,la}/`。这些单次测量只确认操作能够完成。已把组限位置与单项退出区分记录，待获得正式日志和可复现的文件系统首错后再优化。

## Basic mount 和 umount

`blkid -p` 将两张本地原盘识别为覆盖整个 4 GiB 的 EXT4，`sfdisk --json` 均报告找不到有效分区表。现有挂载路径按分区项寻找真实 VFAT 卷。四组合的原版 mount 和 umount 都在前置 `mount("/dev/vda2", ...)` 收到 `ENODEV`（-19），分别获得 0/5 条公开判分断言。umount ELF 返回 0，但日志中没有进入有效卸载。保留现有挂载判定，正式盘布局待平台记录确认。

## 复跑

针对性宿主断言在 `tests/ext4_host.rs`。正式配置编译与专项运行使用仓库已有入口。以下命令使用已校验的镜像清单、公开判分器和 B 已固定的 LP64D 运行库。

双架构正式配置、Clippy 和启动关机检查通过，产物均是对应架构的 ELF64。宿主 EXT4/VFS 54 项通过，RV 与 LA 的 VFS、进程文件表、硬链接、记录锁和文件映射来宾探针通过。基线与修复版的对应原题回放均完成，QEMU 退出 0。

`make check` 首次执行的 112 个 Python 测试中，两项冷构建触及各自的 120 秒宿主时限。将这两项单独复跑后均通过，RV 和 LA 的 smoke 入口也另外执行通过。日志见 `check.log`、`build-tests-retry.log` 和 `smoke.log`。

```sh
mkdir -p "$OUT"
INVENTORY="$OUT/inventory.json"
python3 scripts/test_inventory.py --rv-image "$RV_IMAGE" --la-image "$LA_IMAGE" \
  --judge "$JUDGE" --output "$INVENTORY"
make -j2 all NAILONG_BUILD_PROFILE=official
rustc --edition=2024 --test tests/ext4_host.rs -o "$OUT/ext4-host"
"$OUT/ext4-host"
python3 scripts/run_disk_suite.py "$INVENTORY" --judge "$JUDGE" \
  --rv-musl-lp64d --group ltp --group basic \
  --case ltp:umask01 --case ltp:faccessat201 --case ltp:faccessat01 \
  --case ltp:getdents02 --case ltp:unlink07 --case ltp:unlinkat01 \
  --case ltp:copy_file_range03 --case ltp:read01 --case ltp:fstat02 \
  --case basic:mount --case basic:umount --rv-user-timeout-ms 7000 \
  --la-user-timeout-ms 7000 --case-timeout 12 --timeout 250 --output "$OUT/originals"
```

本机证据保存在原工作区的 `build/c-2700-round1/`。基线在 `before/`、`before-more/`、`targeted-before/`、`unlink-before/`，修复版在 `release-cases/`。lmbench 的原脚本和跟踪分别在 `lmbench-before/`、`lmbench-la-before/`、`lmbench-trace-{rv,la}/`。其中的内核与磁盘摘要、命令和原始串口可与 `result.json` 或 `trace.json` 对照。
