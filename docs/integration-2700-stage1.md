# 2700 分冲刺第一阶段集成

## 集成基线

集成分支为 `integration/2700-stage1`。基线和五个 PR 的 head 均从 GitHub 同步。保留各 PR 的提交历史，按表中顺序合并。

| 来源 | 精确 SHA | 范围 |
| --- | --- | --- |
| `origin/main` | `4b2297803f05d304f1007e4c9964a8feb685539f` | #44 合并后的主线 |
| [#48](https://github.com/Xujunteng/OSKernel2026nailong/pull/48) | `deed3bcb7e8f79a620b6c6ab5023a11d47c57201` | RV 启动熵源和 iperf 随机设备 |
| [#49](https://github.com/Xujunteng/OSKernel2026nailong/pull/49) | `a3f199c4c6c5ef84d38e75c771f3561cd3c39abd` | RV 任务、文件表与 RAM 容量 |
| [#51](https://github.com/Xujunteng/OSKernel2026nailong/pull/51) | `9cfb45d01fc4923e517b1c0736a510351b4d3aab` | RV 正式构建启用 musl LP64D 装载 |
| [#47](https://github.com/Xujunteng/OSKernel2026nailong/pull/47) | `6c5c85327ef0ee81876c268573ddb9b4aa6c05ba` | C 五轮文件系统、LTP 功能及 I/O 更新 |
| [#52](https://github.com/Xujunteng/OSKernel2026nailong/pull/52) | `45e9036c2d1ff6394d8dfb34787b70a7f4cb3a53` | lmbench 独立组期限 |

#48 的无种子回归和 #51 的 Docker 下载清理已出现在最新 head。#49 最新记录已补齐低负载原参数 `lat_ctx` 和原 120 秒整组的复验，采样与整组验收继续跟踪。 [#48 复审](https://github.com/Xujunteng/OSKernel2026nailong/pull/48#pullrequestreview-6219518057) · [#49 复审](https://github.com/Xujunteng/OSKernel2026nailong/pull/49#pullrequestreview-6234533057) · [#51 复审](https://github.com/Xujunteng/OSKernel2026nailong/pull/51#pullrequestreview-6244532713)

唯一的文本冲突在 #47 的 `os/src/device_tree.rs`，合并提交为 `587b5f94fdb67513a3354000e06ee89ca8f74761`。冲突段同时保留 A 的 `memory_end` 和保留区处理，以及 C 的 `write_cpuinfo`。合并后的 FDT 初始化保留时间频率、启动随机种子、RAM 边界和 CPU 信息。检查了自动合并的 `rv_vfs.rs`、`disk/mod.rs`、`disk/vfs.rs` 和 `THIRD_PARTY.md`。其中保留了 A 的 RV 熵源优先级与 128 个文件表、C 的共享 VFS 和进程视图，以及 B 随仓库解释器的版本、哈希和许可记录。

## 审核修复

- 管道在切换到 packet mode 前一次性预留并准备全部未读数据的包元数据。分配失败直接返回 `ENOMEM`，现有数据、模式和 `F_GETFL` 标志仍可用。成功后再提交队列模式及 `F_SETFL` 标志。关闭 packet mode 时，余下数据可继续按字节流读取。
- 文件租约先为所有新通知预留队列容量，再逐个进入 breaking 状态。分配失败返回 `ENOMEM`，此次待解除的租约可重试。RV 在释放 VFS 借用后于同一次系统调用内递送全部通知，LA 沿用完整队列的递送路径。宿主回归检查了 12 个不同持有者、定制信号、分配失败、重试和解锁，双架构来宾确认同一次 writer open 触发的 12 个 SIGIO 均由持有进程收到。
- lmbench 的组期限从 #52 所提的 2500 秒调整为 **430 秒来宾时间**。正式组序与 main 一致，lmbench 位于 cyclictest 之后、LTP 之前。其他组期限、盘内脚本、参数和判分规则沿用现有版本。LTP 的实施由 B 继续处理。 [#52 评审](https://github.com/Xujunteng/OSKernel2026nailong/pull/52#pullrequestreview-6244523617)

## 共享墙钟预算

组长确认 RV/LA × musl/glibc 共用 7200 秒宿主墙钟。计划运行 6000 秒，其中测试 5600 秒、启动关机和流程 400 秒，另预留固定 1200 秒。

| 测试组 | 宿主秒／组合 | 四组合合计（秒） |
| --- | ---: | ---: |
| Basic | 40 | 160 |
| BusyBox | 30 | 120 |
| cyclictest | 60 | 240 |
| iozone | 100 | 400 |
| iperf | 50 | 200 |
| libcbench | 65 | 260 |
| libctest | 150 | 300（两个 musl） |
| lmbench | 450 | 1800 |
| LTP | 450 | 1800 |
| Lua | 15 | 60 |
| netperf | 65 | 260 |
| 测试小计 | | 5600 |

A 在 QEMU 9.2.1 下使用 1 GiB 和同一 RV 原盘做过串行对照。原参数 glibc `lat_ctx` 的来宾时间为 156.685 秒，QEMU 启停墙钟为 157.208 秒，取到 8 档正值。A 的另一轮原脚本测到 120.517 秒来宾超时时仍处于第三条 `lat_syscall write`。独立运行的前三条用时合计 135.500 秒。430 秒先按 450 秒宿主目标留出约 20 秒余量，再用本轮正式内核的原盘数据核对。 [#49 原盘记录](https://github.com/Xujunteng/OSKernel2026nailong/pull/49) · [#52 定向记录](https://github.com/Xujunteng/OSKernel2026nailong/pull/52) · [#50 跟踪](https://github.com/Xujunteng/OSKernel2026nailong/issues/50)

## 验证环境

Rust 1.99.1、GNU/Linux 双架构交叉 GCC 13.3.0、QEMU 9.2.1。正式 RV/LA 内核由 `make -j2 all` 生成，Cargo 构建使用 `--locked --offline`。两架构各以单核、1 GiB 运行正式配置，串行固定在宿主 CPU 2，未启用 `-icount`。两张历史原盘 `pre-20250615` 经只读 VirtIO 挂载，从 QEMU 启动到退出使用宿主单调时钟计时。RV 串口核对到 OpenSBI v1.7，LA 直接引导 ELF。

| 只读镜像 | SHA-256 |
| --- | --- |
| RV | `95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8` |
| LA | `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50` |

```sh
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
make fmt
make -j2 all
rustc --edition=2024 --test tests/ext4_host.rs -o build/ext4-host
build/ext4-host
python3 -m unittest discover -s tests -p 'test_disk_suite.py' -v
python3 scripts/test-c-process-vfs.py --checkout "$PWD" --expect-execve --file-leases --output build/lease-guest
python3 scripts/test-c-vfs.py --rv-entropy --output build/rv-entropy
python3 scripts/test-b-task-limits.py --output build/rv-task-limits
```

### 工程及定向回归

| 检查 | 本轮结果 |
| --- | --- |
| Git 与格式 | 五个 PR 的 head 均为候选祖先，无未解决冲突和 diff check 错误。`make fmt` 及两份独立 Rust 测试源码的 rustfmt 检查通过。 |
| 正式构建 | `make -j2 all` 通过，`readelf` 确认为 RV 和 LA 的 ELF64。编译日志有既有 Make jobserver 警告。 |
| 共享文件系统 | 66 项宿主测试通过，含未读管道双向切换、`ENOMEM` 回滚、12 租约通知及重试。RV、LA 各自通过真实 SIGIO 探针，两个来宾和 QEMU 均退出 0。 |
| RV 随机设备 | 启动种子、无源 `ENODEV` 且缓冲区不变、实际 VirtIO RNG、限速设备短读四个冷启动探针通过。 |
| RV 容量 | 128 MiB 诊断启动的 RAM 上界为 `0x87e00000`，任务探针通过，覆盖 126 并发子进程、127 并发线程、越界 `EAGAIN` 和槽位复用。1 GiB 的正式原盘启动上界为 `0x90000000`。FDT 注入保留区的实测复用 #49 的证据。 |
| RV musl LP64D | 随仓库解释器的双浮点 ABI 与 SHA-256 已复核，正式 RV ELF 含有一份逐字节匹配的 874,864 字节解释器。14 项 disk-suite 宿主测试通过。 |

用于原盘验证的候选源码提交为 `abafde20ca0edc31a3073a2fd75fe184788dcb56`。

| 正式 ELF | SHA-256 |
| --- | --- |
| `kernel-rv` | `3ea3764b6f471141ba58ddee7b53a814655ad49f2e26bb350d446ace37093196` |
| `kernel-la` | `da119a817d74e655c6765da7da5606a595d482a33fd9b0b9e76a12cd77239c81` |

### 原盘重点组对照

使用固定公开判分器 `d1bb3a3c4b27274e196a2648518525c1a304e339` 核对串口。表内为原盘本地断言次数，顺序为 main 对照 → 本轮整轮。main 对照使用此前已构建且经 SHA-256 验证的 ELF，其构建树与 `4b22978` 一致。短对照固定在宿主 CPU 6，在 glibc libctest 自然结束后停止。候选 RV 和 LA 都通过正式入口完成整轮，墙钟预算使用宿主 CPU 2 的串行记录。

| 原盘组 | RV musl | RV glibc | LA musl | LA glibc |
| --- | ---: | ---: | ---: | ---: |
| Basic（102 项断言） | 92 → 89 | 92 → 92 | 92 → 92 | 92 → 92 |
| BusyBox（55 项） | 54 → 54 | 54 → 54 | 54 → 54 | 54 → 54 |
| libctest（220 项） | 217 → 217 | 181 → 181 | 217 → 217 | 182 → 183 |
| Lua（9 项） | 9 → 9 | 9 → 9 | 9 → 9 | 9 → 9 |

四列上述各组均有脚本结束标记且退出 0。Basic 的挂载和卸载断言继续受原盘设备布局限制。RV musl Basic 的整轮和部分短复跑出现 `test_pipe` 父、子进程的 `cpid:` 文本交错，未满足逐行匹配。串口仍有原题的成功传输行。三次附加短启动中，main 为 92、92、92，候选为 92、88、89。该断言存在复现波动，当前仍需关注。RV glibc libctest 整轮与本机 main 的未通过项一致，其中静态 `setvbuf_unget` 超时。候选一次短复跑中动态 `setvbuf_unget` 也超时，结果为 180/220。B #51 在其宿主的记录为 182 次通过断言。

#48 集成后的正式原盘 RV iperf，两套 libc 均有完整结束标记、脚本退出 0 和 6/6 个正值。#51 的正式 RV musl LTP 段中，原盘硬浮点 `abort01` 实际启动，报告两条 TPASS 和退出码 0。原盘外层脚本对每个子项统一打印 `FAIL LTP CASE` 文本，此处以数值退出码和用例输出为准。

### 整轮墙钟

RV 和 LA 按原顺序各调度 24 个脚本，随后均正常关机，QEMU 退出 0。RV QEMU 启停用时 1754.585 秒，LA 为 2130.629 秒。两次启动及外层流程的共享墙钟为 **3885.35 秒**。距 6000 秒计划上限余 2114.65 秒，平台总限时内的固定 1200 秒预留仍完整。起停和组间开销按共享墙钟扣除组耗时计约 1.28 秒。

表内为宿主秒数，从运行器开始处理脚本到报告结果，含该组的准备、执行和清理。标有「超时」的组触发了各自的来宾期限。

| 组 | RV musl | RV glibc | LA musl | LA glibc |
| --- | ---: | ---: | ---: | ---: |
| Basic | 2.082 | 2.133 | 2.008 | 2.139 |
| BusyBox | 6.334 | 7.656 | 7.818 | 9.266 |
| Lua | 1.630 | 2.124 | 1.804 | 2.441 |
| libctest | 16.333 | 43.333 | 14.237 | 41.989 |
| iozone | 102.420 | 108.980 | 118.716 | 117.664 |
| iperf | 15.447 | 15.708 | 15.629 | 16.099 |
| libcbench | 12.778 | 60.055（超时） | 16.335 | 60.055（超时） |
| netperf | 0.908 | 1.570 | 1.053 | 1.992 |
| cyclictest | 6.992 | 7.452 | 180.060（超时） | 180.080（超时） |
| lmbench | 430.071（超时） | 430.059（超时） | 430.058（超时） | 430.067（超时） |
| LTP | 120.049（超时） | 120.087（超时） | 120.056（超时） | 120.070（超时） |
| UnixBench | 120.066（超时） | 120.049（超时） | 120.061（超时） | 120.059（超时） |

四个 lmbench 脚本的来宾期限均为 430 秒，宿主合计 1720.255 秒。每个脚本原始结束标记缺失，固定公开判分器都能从截止前的串口识别 9/36 个正值。四列的首批 syscall、文件及信号延迟测量均有结果，原脚本的完整测量和采样稳定性仍待验收。

四列 iozone 和两列 LA cyclictest 超过表中的初步分组预算。历史原盘还调度了预算表未单列的两套 glibc libctest 及四套 UnixBench，耗时已计入本轮。
LTP 沿用每组 120 秒来宾期限，四组合计实耗 480.262 秒。保持本轮其余实测耗时，仅将该项替换为预留的 1800 秒，预算账面约 5205.09 秒。B 的 LTP 时间预算实施后仍需按相同口径复跑整轮。

### 原盘复现参数

以下两条命令依次执行。使用同一宿主单调时钟覆盖两条命令的启停，并为接收的串口行打时间戳。日志中的 `[contest] running` 和 `[contest] finished` 给出各组的宿主耗时边界。

```sh
taskset -c 2 qemu-system-riscv64 -machine virt -smp 1 -m 1G -nographic \
  -monitor none -no-reboot -bios "$SBI" -kernel kernel-rv \
  -drive "file=$RV_DISK,format=raw,if=none,id=x0,readonly=on" \
  -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 \
  -device virtio-net-device,netdev=net -netdev user,id=net -rtc base=utc

taskset -c 2 qemu-system-loongarch64 -machine virt -smp 1 -m 1G -nographic \
  -monitor none -no-reboot -kernel kernel-la \
  -drive "file=$LA_DISK,if=none,format=raw,id=x0,readonly=on" \
  -device virtio-blk-pci,drive=x0 -device virtio-net-pci,netdev=net0 \
  -netdev user,id=net0 -rtc base=utc
```

本机验收日志和摘要保存在原工作区的忽略目录 `build/integration-2700-stage1/`。

## 待完成及未复跑

- B 的真实用户凭据、`nobody` 及账号来源，A/C 的可写辅助块设备接口，以及 B 的 LTP 共享时间预算仍待协作实施。
- lmbench 四列仍需补齐完整原脚本的有效测量与采样稳定性。LA 两套 cyclictest 和双架构 glibc libcbench 在现有期限下仍有超时。RV musl Basic 的串口交错和 RV glibc libctest 的偶发超时需继续核对。
- 本阶段复用 #47 的前五轮专项性能和大批量 LTP 证据，以及 #49 的注入 FDT 保留区验收。追加复跑范围限于本页所列的定向探针、短组对照和正式原盘整轮。
- 赛事平台复评待团队审核后的候选版本。这里的断言次数和有效性能输出仅作为历史盘本地验收证据。
