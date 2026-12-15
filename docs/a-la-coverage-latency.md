# LA 系统调用延迟与 LTP 覆盖观察

2026-12-16 在 #98 的 `5db1746` 上比较。RV 仍走 os/ 的 ch5。LA 单核调度允许在同一次用户态派发内完成 getpid、getppid 和部分内存设备 I/O。getpid 取线程组 ID，gettid 仍取线程 ID。每次派发重新取父进程和线程组，沿用已有定时器、待处理信号和抢占检查。

只有经过权限校验、位于单个私有 ELF 或栈页的缓冲区才可能走内存设备快路径。读 /dev/zero 填零，写 /dev/null 或 /dev/zero 丢弃数据。它们不推进文件偏移，也无需读 RTC。读 /dev/null 的 EOF、跨页、映射页、受限文件大小、监视器、访问模式不匹配等继续交给原路径。普通文件仍走原实现。没有改动地址转换、浮点指令、比赛入口或计时策略。

## 复验环境

Rust 1.99.1、LA GCC 13、QEMU 9.2.1，默认时钟，virt、1 核、1 GiB、无网卡。使用 [历史盘记录](../tools/loongarch-firstcase-fixture.json) 的 pre-20250615 镜像。把 QEMU_LA、QEMU、SBI 和交叉编译器路径按开发环境设置好，la 和 rv 指向对应原盘。每次使用新的输出目录。

```bash
out=$(mktemp -d)
make official-la official-rv
python3 scripts/test-a-la-resident-io.py --kernel kernel-la --image "$la" --output "$out/probes"
python3 scripts/test-b-ltp-device.py --arch la --image "$la" --close-range --output "$out/la"
python3 scripts/test-b-ltp-device.py --arch rv --image "$rv" --close-range --output "$out/rv"
python3 -m unittest discover -s tests -p test_ltp_coverage.py -v
```

LA 九项用户探针通过，包括 FIFO 与两个普通进程并行推进时的线程身份检查，以及无效地址、打开模式和 EOF。双架构、双 libc 的 close_range01/02 分别通过 8 和 11 个断言，覆盖 VFAT 与 tmpfs。以上均为专项。

## lmbench 单次串行对照

在同一个只读副本上只保留两个 libc 的 lmbench 入口。各脚本保留组标记和原有三行 `./lmbench_all lat_syscall -P 1`，依次使用 null、read、write。没有改动程序或参数。先跑基线再跑候选，分别冷启动。表中为程序报告的微秒/次。

| libc | null 基线 → 候选 | read 基线 → 候选 | write 基线 → 候选 |
| --- | --- | --- | --- |
| musl | 21.1841 → 1.1911 | 99.3870 → 1.9473 | 86.5547 → 1.8707 |
| glibc | 21.0428 → 1.1966 | 91.4142 → 1.8010 | 86.8364 → 1.7599 |

两次启动均有两组 exit 0，QEMU 退出 0。宿主从启动到退出总耗时为 189.98 秒和 219.48 秒。基准会校准循环次数，单次操作延迟降低不能推出整组墙钟时间缩短。没有跑完整 lmbench，不能换算比赛得分。

## LTP 串行对照

只在本地诊断副本上改变顺序。每轮从同一原盘独立复制，只保留一个 libc 的 ltp_testcode.sh 入口。原序保留脚本原文。另一个副本把原遍历拆成两遍，第一遍执行除 float_bessel、float_exp_log、float_iperb、float_power、float_trigo 外的条目，第二遍只执行这五项，各自保持原相对顺序。未改二进制或返回值。两种顺序都用同一候选内核，每轮单独冷启动。保留原有单项预算及空闲补偿，组限 430 秒。后置实验只用于观察时间分配，未进入评测入口。

| libc 和顺序 | 完成 / 启动 | 退出 0 | Summary passed | 有预算到期记录 | 组限时正在执行 |
| --- | ---: | ---: | ---: | ---: | --- |
| musl 原序 | 513 / 514 | 248 | 1185 | 13 | float_exp_log |
| musl 后置 | 473 / 474 | 220 | 1121 | 13 | fcntl26_64 |
| glibc 原序 | 214 / 215 | 65 | 542 | 12 | cpuhotplug_do_spin_loop |
| glibc 后置 | 223 / 224 | 67 | 542 | 14 | cpuset_hierarchy_test.sh |

四轮都达到组限，均完成清理，QEMU 都退出 0。历史判分脚本与本地分析器对已完成项数和 Summary passed 合计的统计一致。这些值不能直接用作比赛分数。

- musl 原序约 408.17 秒到 float_bessel，约 12.10 秒后退出 137。另一轮在到达浮点段前已用完组限。两轮共同完成的前 473 项中，单项耗时中位数从 0.1891 变为 0.2889 秒。只有 epoll-ltp 退出码变化，从 0 变为 137，后一次有明确预算到期记录。epoll_pwait03 和 epoll_wait02 两轮均退出 0。
- glibc 两轮都停在 c 开头的用例，共同完成的 214 项退出码一致。宿主中途采样为电池供电、CPU 约 900 MHz，未更改电源策略。没有控制所有宿主波动，无法将完成数差异归因于顺序。保持原有执行顺序。

### 超时专项

另取副本，把两库原脚本的 glob 缩到指定原程序，逐个比对原盘 ELF 字节，以原参数运行。epoll-ltp 按基线、候选、候选、基线的顺序冷启动。两库共 8 次均在 epoll_ctl 段触发预算，退出 137。原序 musl 曾完成 13824 项 epoll_ctl 检查、0 失败。基线也能复现超时，仍需在供电和频率稳定时复核 fork / wait 路径的耗时分布。

候选的五项浮点程序在 musl 和 glibc 各跑一次，10 次均记录预算到期并退出 137，耗时 12.18–12.29 秒。两组脚本和 QEMU 最终均退出 0，不能据此认定测试成功。没有解决浮点超时。

### 记录与核对

用 Bash 运行。fixture 指向已准备好的只读诊断副本，log 是每次新建的输出目录。对两种顺序分别保存串口和 QEMU 状态。宿主 490 秒保护独立于来宾的组限。

```bash
set -o pipefail
mkdir "$log"
KERNEL_LA=kernel-la timeout -k 3 490 sh scripts/qemu-la.sh \
  -drive "file=$fixture,format=raw,if=none,id=d0,readonly=on" \
  -device virtio-blk-pci,drive=d0,disable-legacy=on 2>&1 |
  tee "$log/serial.log" |
  python3 -u -c 'import sys,time
start=time.monotonic()
for line in sys.stdin.buffer:
    sys.stdout.buffer.write(("%.4f " % (time.monotonic()-start)).encode()+line)' > "$log/time.log"
rc=( "${PIPESTATUS[@]}" )
printf '%s\n' "${rc[0]}" > "$log/qemu.exit"
test "${rc[*]}" = "0 0 0"
```

确认两轮 QEMU 均退出 0、内核 SHA-256 一致后，传入同一 libc 的两个 time.log。

```bash
python3 scripts/ltp_coverage.py "$orig/time.log" "$late/time.log" > "$out/comparison.json"
```

只解析独立启动的一组 LTP。时间为宿主收到整行的时刻，含串口延迟。原脚本无论成功与否都打印 FAIL LTP CASE，按末尾数字取退出码。completed 只算收到结束行的用例。summary_passed 只累计这些用例 Summary 下的 passed。TCONF、TFAIL、TBROK 按含该标记的行计数。expired_cases 只认预算日志，不能从 137 反推原因。gained / lost 统计完成集合的差，changed_exit 记录共同完成项的退出码变化。脚本组超时与宿主异常退出分别判断，解析器本身不能验证 QEMU 退出码。
