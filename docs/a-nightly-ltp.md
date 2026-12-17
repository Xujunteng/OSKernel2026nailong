# A 的 LTP 调度与信号回归

基于 #111 的 nightly-2025-05-20。保留 #105 的映射、等待和设备访问逻辑，仅从 #87 移植普通进程轮转及待处理信号检查，从 #104 提取身份断言与离线对比工具。旧分支包含已经变化的进程与文件接口，请勿叠加整包。

## 验证

从独立检出目录运行，避免上层项目的 Cargo 配置重复传入链接脚本。工具链、交叉编译器与固件路径见 [环境说明](environment.md)。

```sh
make fmt && make lint && make lint-la
make -j2 official-rv official-la
make test
python3 scripts/test-a-la-sched.py --output build/a-la-sched-fresh
python3 scripts/test-b-rv-sched.py --output build/a-rv-sched-fresh
```

后两项分别使用新的输出目录。LA 在真的进入用户态后才记一次普通轮次。同一 FIFO 任务的局部工作线程占完窗口时，允许一次受限的全局补偿。看两个普通进程是否各有进展，也检查线程看到的 PID、PPID 和 TID。RV 在信号信息配额为零时仍需处理只有位图的标准信号，包含私有和共享两处同时挂起的情形。

## 对比两轮 LTP

多组原始串口继续用 `python3 scripts/ltp_progress.py serial.log`。若每次仅运行一个 libc 的一组 LTP，且每行以单调递增或相等的秒数和一个空格开头，可运行

```sh
python3 scripts/ltp_coverage.py before.log after.log > comparison.json
```

对比前固定同一架构、libc、镜像、设备、时钟与预算。输入要包含脚本结果和内核收尾，缺少正常组尾时只接受明确报告的脚本超时。查看 gained、lost、changed_exit 和 changed_passed。最后一项能发现退出码相同但通过断言数改变的情况。TCONF、TBROK 和预算到期需单查。退出零数和断言数均不能直接换算赛事分数。
