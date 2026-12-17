# RV 与 LoongArch 的 LTP 定时器

## 时钟语义

RV 沿用 ch5 任务队列与 SBI 定时器，LA 使用单核调度器和硬件定时器。两者共用 POSIX 定时器表，单次、周期、信号合并、超期计数、删除与进程退出均走已有路径。没有改动 QEMU、RTC、盘内 ELF 或作业限时。

| Linux 时钟 | 绝对截止时间 | 权限 |
| --- | --- | --- |
| CLOCK_REALTIME_ALARM (8) | 按来宾墙钟采样，校时后重新计算剩余时间 | 创建定时器和睡眠需要 CAP_WAKE_ALARM |
| CLOCK_BOOTTIME_ALARM (9) | 按启动以来的计数器采样，单核空闲期间计数仍前进 | 同上 |
| CLOCK_TAI (11) | 来宾墙钟加上当前 TAI 偏移，ADJ_TAI 后重新投影 | 不需要唤醒权限 |

相对请求使用单调计数器。绝对墙钟及 TAI 定时器将剩余时间按当前校时速率换算为硬件 tick，重新采样确认到期后才投递信号。测试范围包括运行时和单核空闲时唤醒。当前两平台没有整机挂起到内存的电源管理路径，未验证从系统挂起恢复。

CAP_WAKE_ALARM 是第 35 位。capget/capset 的 V2 和 V3 分别读写两组 32 位字，V1 只传低字。PR_CAPBSET_DROP 影响后续 exec 的能力上限，不直接撤销当前 effective。读取时钟及分辨率不要求闹钟权限。

## 复跑

使用仓库固定 nightly、原版 QEMU 9.2.1、RV OpenSBI v1.7 和两个历史原盘。先按 [环境说明](environment.md) 设置交叉编译器和固件路径。下列定向清单使用 12 秒来宾单题预算和 60 秒宿主单次启动上限。正式内核的脚本回归与定向清单分开验收。

```sh
make fmt && make lint && make lint-la
make -j2 official-rv official-la
sh scripts/test-rv-waits.sh && sh scripts/test-la-waits.sh
sh scripts/test-a-ltp-guards.sh rv la
out=$(mktemp -d)
rustc --edition=2024 --test tests/time_host.rs -o "$out/time" && "$out/time"
rustc --edition=2024 --test common/linux_credentials.rs -o "$out/credentials" && "$out/credentials"
python3 scripts/test_inventory.py --rv-image "$RV_IMG" --la-image "$LA_IMG" --output "$out/inventory.json"
python3 scripts/run_disk_suite.py "$out/inventory.json" --rv-musl-lp64d --group ltp \
  --case timer_delete01 --case timer_gettime01 --case timer_settime01 \
  --case timer_settime02 --case timer_settime03 --rv-user-timeout-ms 12000 \
  --la-user-timeout-ms 12000 --timeout 60 --output "$out/run"
```

新增用户态探针在独立临时盘上检查三个时钟的相对与绝对睡眠、SIGALRM 实际到达、单次定时器到期解除、TAI 跳变和权限撤销。原盘验收同时核对 ELF、题目退出码与 TPASS/TCONF/TFAIL/TBROK。timer_settime02 包含故意传入非法参数的测试，需要逐项确认预期错误。

接口依据为 [Linux v6.12 alarmtimer](https://github.com/torvalds/linux/blob/v6.12/kernel/time/alarmtimer.c)、[POSIX 时钟分派](https://github.com/torvalds/linux/blob/v6.12/kernel/time/posix-timers.c) 和 [能力编号](https://github.com/torvalds/linux/blob/v6.12/include/uapi/linux/capability.h)。仅核对接口，未引入外部实现。
