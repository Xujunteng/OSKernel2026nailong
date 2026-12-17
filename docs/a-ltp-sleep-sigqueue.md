# 双架构相对睡眠与 LA 排队信号

基于 #113，和 #112 可独立评审。RV 沿用 os/ 的 rCore ch5 任务切换，LA 沿用 kernel/ 的单核调度器。没有修改 QEMU、原盘程序、来宾时钟速率、作业上限或 LTP 阈值。

## 实现和边界

- 相对睡眠从本次系统调用进入内核时开始计时。RV 在跳板保存整数寄存器后立即读取 rdtime，通过已保存的 a0 将计数传给 Rust。保存浮点状态、切换页表和进入 Rust 的时间计入内核耗时。LA 取最后一次离开 PLV3 的计数。读取用户参数仍须成功，正的不足一 tick 的请求向上取整。绝对墙钟等待继续在到期时重新采样。
- 只在无任务可运行时，根据最近一次性定时器的唤醒偏差设置提前量。预留四分之一的偏差用于抖动。长等待额外预留剩余时间的 1/256，最多增加一个平滑偏差值。为应对连续抖动，同时记住已截断的近期峰值，每次有效采样将旧峰值衰减 1/8（向上取整）后与新延迟取大值。峰值与上述平滑预测取大值，不累加。提前唤醒不更新估计。总提前量不超过 750 微秒和剩余时间的一半。代价是空闲尾段可能增加轮询耗时。提前量不改变用户截止时间。
- RV 只为就绪队列为空、队首是可调度的普通相对睡眠任务且没有同刻或更早事件的情况预置下一次 SBI 定时器。实际到期后才能出队。错过下一事件则回到常规调度。该路径依赖单核及内核中断屏蔽，不适用于多核共用队列。
- LA 的 nanosleep 和 clock_nanosleep 复用已有的 TLB 检查。再次进入用户态时，只有同一页表根、映射未变、PC 恰为原系统调用的下一条指令才允许复用。异常、信号跳转和 la-nx-guard 仍走原有刷新路径。
- LA 的 rt_sigqueueinfo 使用 RV 已有的 LP64 记录解码。用调用者凭据做权限判断，不能信任用户填写的 si_uid。正 TID 指向所属进程的共享队列。信号 0 只检查目标，实时信号保留 FIFO、完整 sigval 和配额错误。该改动不扩展其他发送系统调用的权限模型。
- 测试用 LA 进程组 ELF 单独移至 0x100000，避开栈保护页。内核映射策略和其他探针的默认链接位置不变。

## 复跑

按 [环境说明](environment.md) 配置 nightly-2025-05-20、QEMU、SBI 和交叉编译器。使用新的输出目录，历史盘路径分别设为 RV_IMG 和 LA_IMG。下列定向命令直接运行两个原盘 ELF，使用与正式单作业相同的 12 秒数值。直接运行不经过脚本的作业组管理。

```sh
make fmt && make lint && make lint-la
make -j2 official-rv official-la
make test-la-dispatch-timer
sh scripts/test-rv-waits.sh
sh scripts/test-la-waits.sh
sh scripts/test-a-ltp-guards.sh rv la
out=$(mktemp -d)
python3 scripts/test-b-la-process.py --output "$out/process"
python3 scripts/test_inventory.py --rv-image "$RV_IMG" --la-image "$LA_IMG" --output "$out/inventory.json"
for i in 1 2 3; do
  python3 scripts/run_disk_suite.py "$out/inventory.json" --rv-musl-lp64d \
  --group ltp --case clock_nanosleep02 --case rt_sigqueueinfo01 \
  --rv-user-timeout-ms 12000 --la-user-timeout-ms 12000 --timeout 60 --output "$out/ltp-$i" || exit 1
done
```

逐轮检查四组用户态输出，每组睡眠 7 条 TPASS、信号 2 条 TPASS，两程序和 QEMU 均退出 0。计时失败保留具体睡眠档位、截尾均值、阈值及对应内核摘要。避免和编译或其他 QEMU 争用宿主 CPU。

正式内核的补充回归使用核对过镜像摘要的历史盘副本，只保留 musl、glibc 的 LTP 入口并将脚本通配符展开为下面的固定名单。逐个比较副本和原盘 ELF，再将副本以 readonly=on 挂载。使用 `python3 scripts/ltp_progress.py serial.log` 检查组尾、逐题退出码、断言和超时。退出 0 的题目仍可能含有 TCONF，不能据此折算比赛分数。

```text
adjtimex01 adjtimex02 adjtimex03 clock_adjtime01 clock_adjtime02
clock_nanosleep01 clock_nanosleep02 fork01 fork09 rt_sigprocmask01
rt_sigprocmask02 rt_sigqueueinfo01 sched_getparam01 sigpending02 sigprocmask01
timer_delete01 timer_gettime01 timer_settime01 timer_settime02 timer_settime03
```

语义核对使用 [Linux v6.12 信号实现](https://github.com/torvalds/linux/blob/v6.12/kernel/signal.c) 和 LTP 20240524 的 [排队信号](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/rt_sigqueueinfo/rt_sigqueueinfo01.c)、[睡眠计时](https://github.com/linux-test-project/ltp/blob/20240524/testcases/kernel/syscalls/clock_nanosleep/clock_nanosleep02.c) 源码。未引入外部代码。
