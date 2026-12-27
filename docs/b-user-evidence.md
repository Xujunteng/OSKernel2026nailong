# 成员 B 的双架构验证记录

[总报告第四章](design.md#userspace)说明程序行为，[第六章](design.md#results)分析团队成绩。两章均收录在[同一份 Word 报告](OSKernel2026-Design-and-Analysis.docx)中。最终送测日期为 2026 年 12 月 27 日，时间均为北京时间。

## 1　版本与证据

| 用途 | GitHub 版本 | 可核对的结果 |
| --- | --- | --- |
| 12 月 23 日录像 | [8057545c](https://github.com/Xujunteng/OSKernel2026nailong/tree/8057545c0fd03976a8bea736114dab5a93b81887) | 原演示 `2e69b6fa`。另从空目录构建后运行 `e7389501`，两架构内核摘要分别与原录像一致。 |
| 12 月 24 日主线复核 | [4e480d20](https://github.com/Xujunteng/OSKernel2026nailong/tree/4e480d203e455994ef8112fdb009ee239e063c4c) | 合入第 151 号 PR 后的主线。功能演示编号 `b50b6f7e`。 |
| 12 月 24 日中文注释复核 | [1810fb05](https://github.com/Xujunteng/OSKernel2026nailong/tree/1810fb05fc39d659c704aa86986ed1e45cd9e7bb) | 仅在 14 个 Rust 文件的 18 处新增 19 行普通注释。功能演示编号 `f1f92137`。 |
| 12 月 27 日希冀最终评测 | [30fddd9d](https://github.com/Xujunteng/OSKernel2026nailong/tree/30fddd9d41d9859a6ca35ba003b49f258d6d63ef) | 对应赛事 [GitLab 46de3f8b](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/commit/46de3f8b604d5855a6b55ac0eeba76f71c735993)，团队总分 2767.6822。 |

录像与两次复核使用同一份用户态演示程序，分别在 RV64 和 LA64 上建立只读的 16 MiB EXT4 演示盘。演示只覆盖动态 musl 和本机回环。录像、演示脚本与原始记录由团队另行保存。下文列出复核所需的关键输出，未将测试盘、内核或独立演示包放入仓库。

## 2　主线与注释版的功能对照

两个版本都从空构建目录执行 `make -j1 official-rv official-la`，使用 `nightly-2025-05-20`（rustc 1.89.0-nightly）和仓库锁文件，构建期间网络隔离。QEMU 9.2.1 使用单核、1 GiB 内存、无虚拟网卡。RV64 串口报告 OpenSBI 1.5.1，LA64 直接启动。两端沿用录像的时钟选项。

~~~text
-icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm
~~~

原演示工具固定了录像对应的提交。复核时在独立调用入口传入待验提交并启用已有的 `--rebuilt` 模式，分别核对实际 Git 提交、工作区、内核摘要和内嵌解释器。来宾程序、事件次序、错误码与退出断言均沿用原版。去除每次独立生成的运行编号后，两个版本在每种架构上的 10 条事件逐条一致。

| 核对项 | RV64 | LA64 |
| --- | --- | --- |
| 主程序入口 | `0x10c00` | `0x120000d00` |
| 解释器基址与入口偏移 | `0x16000 + 0x4fe84` | `0x120010000 + 0x6f31c` |
| 内核首次进入用户态 | `0x65e84` | `0x12007f31c` |
| 主线与注释版各自的事件数 | 10 / 10 | 10 / 10 |
| 两次主进程退出码 | 0 / 0 | 0 / 0 |

### 注释版的串口节选

**RV64** 的事件 02 至 05 可同时检查失败的执行请求、替换映像、父子隔离和线程共享。

~~~text
[B:RV64:f1f92137] 02 private=42 missing=2 old_image=alive
[B:RV64:f1f92137] 03 exec=/child pid=3 arg=resume env=B_STAGE=exec
[B:RV64:f1f92137] 04 wait_pid=3 exit=23 parent=7
[B:RV64:f1f92137] 05 pthread_join=0 shared=12
~~~

**LA64** 的事件 06 至 10 覆盖信号屏蔽、TCP 错误返回、队列读取、半关闭和 UDP 报文边界。

~~~text
[B:LA64:f1f92137] 06 SIGUSR1 blocked=0 restored=1
[B:LA64:f1f92137] 07 WAITALL rc=-1 errno=95 fallback=recv
[B:LA64:f1f92137] 08 TCP peek=PI read=PING eof=0 reply=OK
[B:LA64:f1f92137] 09 UDP first=A/1 second=BC/2
[B:LA64:f1f92137] 10 complete
~~~

两端均保留 `first enosys 283`。本次内核未实现 `membarrier`，接收接口也未实现 `MSG_WAITALL`。第 07 步要求返回 `EOPNOTSUPP`，第 08 步再检查原数据未被消耗。若以后支持该标志，应同步修订演示预期。原录像的校验器另对两架构各 18 个异常副本进行反向验证，全部拒绝。

### 源码与构建产物

按新增位置去除 19 行普通注释后，14 个源码文件均逐字节还原到主线。两个版本的指令段和可写初始化数据段逐字节相同。只读数据段中 RV64 有 70 个、LA64 有 63 个源码位置字段发生变化。逐条核对文件、行号和列号后，前后均指向同一行源代码，因此完整 ELF 的摘要会变化。

| 文件或指令段 | SHA-256 |
| --- | --- |
| 演示用户程序源码 | `42b0fc463a710a9d65495dc5ec38e8c6ee52add47cec9fc263895890410fcd91` |
| 主线 RV64 | `ada3bbffb5bcfa9bc8f2b7f529d2ccca4d00b5ac93b07768e55e283901be96f4` |
| 主线 LA64 | `a0f7c3aed843e27e6fe52987d7d73a8d6d4315c1c2505ef219891bb8e879a173` |
| 注释版 RV64 | `c6f5de06a9e1810ceef25fe944ffa8e23be5ffe2b1f5d2713c6b9b341664aed8` |
| 注释版 LA64 | `163b3f8562ad904e25b5db5134cdc3704280ffced21a8556dec241cdea7fe1f3` |
| RV64 两版指令段 | `e78a275e1abfcc7b1e31608bd3046c04c4a822cb6e8192d4bcff9b18ad192d7e` |
| LA64 两版指令段 | `21b729c27215c7b064b06f3f22d92c4ce2498cdee685f43dec2f03e7c9ffea56` |

在注释版执行 `make fmt`、`make lint`、`make lint-la` 与 `make test`。格式检查和两端 lint 通过。make test 中的 248 项 Rust 测试、135 项 Python 测试均通过。另行运行 tests/ext4_host.rs 的 290 项测试也通过，两套检查有重叠，分别报告。

## 3　希冀最终送测成绩

<a id="score-20261227"></a>

### 12 月 27 日最终有效成绩

北京时间 2026 年 12 月 27 日 03:03:34 至 05:16:45，希冀平台评测通过（Accepted）。团队总分为 **2767.6822201976347 分**。送测版本为赛事 [GitLab 46de3f8b](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/commit/46de3f8b604d5855a6b55ac0eeba76f71c735993)，对应 GitHub [30fddd9d](https://github.com/Xujunteng/OSKernel2026nailong/tree/30fddd9d41d9859a6ca35ba003b49f258d6d63ef)。

| 测试组 | LA glibc | RV glibc | LA musl | RV musl | 合计 |
| --- | ---: | ---: | ---: | ---: | ---: |
| basic | 102 | 102 | 102 | 102 | 408 |
| busybox | 54 | 54 | 54 | 54 | 216 |
| cyclictest | 7.9266 | 7.9611 | 7.9331 | 7.9607 | 31.7816 |
| iozone | 39.0498 | 39.0870 | 38.8946 | 38.8600 | 155.8913 |
| iperf | 11.1954 | 11.0752 | 11.1890 | 11.0730 | 44.5325 |
| libcbench | 38.8558 | 38.4671 | 35.0593 | 34.0748 | 146.4570 |
| libctest | — | — | 217 | 217 | 434 |
| lmbench | 63.5828 | 64.5814 | 64.0011 | 64.5338 | 256.6991 |
| LTP 明细原值 | 7881 | 7873 | 7840 | 7816 | 31410 |
| lua | 9 | 9 | 9 | 9 | 36 |
| netperf | 9.5387 | 9.6258 | 9.5307 | 9.6256 | 38.3208 |
| 平台底行 | 8216.1491 | 8208.7975 | 8388.6078 | 8364.1279 | **2767.6822** |

基础四组合计 1094 分，六项性能合计 673.6822 分。前四列含 LTP 明细原值，团队总分中 LTP 计入约 1000 分，由总分扣除基础和性能分推得。各项按原值汇总后独立舍入。「—」表示平台未列出该项得分。

## 4　中文注释定位

下表的链接固定在注释提交，供逐行核对。A 和 C 的设计分别见[平台与调度](design.md#platform)和[存储与文件系统](design.md#storage)。

| 源文件 | 注释所在行 | 核对内容 |
| --- | --- | --- |
| `common/linux_exec.rs` | [255](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/common/linux_exec.rs#L255)、[281](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/common/linux_exec.rs#L281) | 先保存旧地址空间中的输入，参数与环境合用条数上限。 |
| `kernel/src/la/rtc.rs` | [125](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la/rtc.rs#L125)、[153](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la/rtc.rs#L153) | 区分等待上限、日历跨秒与计数器推进。 |
| `kernel/src/la_signals.rs` | [373](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la_signals.rs#L373) | 写回失败时保留旧掩码。 |
| `kernel/src/la_user_elf.rs` | [252](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la_user_elf.rs#L252) | 解释器与主程序的地址范围互不重叠。 |
| `os/src/disk/vfs/rv_socket.rs` | [174](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/disk/vfs/rv_socket.rs#L174) | 不支持的接收标志在取走数据之前失败。 |
| `os/src/ipv4/tcp/local.rs` | [69](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/ipv4/tcp/local.rs#L69)、[102](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/ipv4/tcp/local.rs#L102)、[230](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/ipv4/tcp/local.rs#L230) | 环形队列分段写入、窥读与对端身份。 |
| `os/src/ipv4/udp_rx.rs` | [137](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/ipv4/udp_rx.rs#L137) | 零长度报文同样占用队列槽。 |
| `os/src/mm/linux_elf.rs` | [194–195](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/mm/linux_elf.rs#L194-L195) | 区分解释器基址和主程序入口。 |
| `os/src/task/disk_suite.rs` | [120](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite.rs#L120) | 文件表准备成功后才停止同组线程。 |
| `os/src/task/disk_suite/child_signal.rs` | [40](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/child_signal.rs#L40) | 输入和输出掩码重叠时的复制次序。 |
| `os/src/task/disk_suite/process.rs` | [52](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/process.rs#L52) | 地址空间、线程组和文件表分别判断。 |
| `os/src/task/disk_suite/threads.rs` | [20](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/threads.rs#L20) | 清零成功后再唤醒等待者。 |
| `os/src/task/disk_suite/wait.rs` | [92](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/wait.rs#L92) | 写回状态字失败时保留事件。 |
| `os/src/trap/resident.rs` | [208](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/trap/resident.rs#L208) | 补页后重试原写指令，保留用户 PC。 |
