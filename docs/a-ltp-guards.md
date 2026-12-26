# LTP 作业与时钟复验

12 月 26 日[复核](test-flow-review.md)另移除了无限信号等待时的三秒提前截止。新增两个探针，分别进入 `rt_sigsuspend` 和无期限的 `rt_sigtimedwait`，父进程核对 SIGKILL 状态和至少 12 秒的单调时钟间隔。

在 #102 上同步 #111。两架构正式构建继续使用原来的作业预算、空闲补偿上限和组限时。高频创建进程、重复短睡或解释器暂时只计算都可能是有限工作，默认不据此缩短截止时间。保留实验特性 `ltp-early-stop` 用于复现旧策略，正式构建不选它。代价是相似的真死循环可能占用更多组内时间。作业成员仍共享截止时间，超时清理与任务组隔离继续生效。

绝对 CLOCK_REALTIME 的剩余墙钟时间需要按当前速率换算成硬件计数器间隔。重新设定唤醒时再换算，避免调速后仍用旧值。相对实时时钟和单调时钟保持单调时间语义。

在独立检出目录按 [环境说明](environment.md) 设置工具链和固件。探针还需要 mke2fs、GNU/Linux 交叉编译器 RV_CC 和 LA_JITTER_CC。

```sh
make fmt && make lint && make lint-la
make -j2 official-rv official-la
make test
sh scripts/test-a-ltp-guards.sh rv la
sh scripts/test-rv-waits.sh
sh scripts/test-la-waits.sh
```

探针在临时 EXT4 镜像中运行自编的父子程序。分别检查 180 个短命子进程回收、8 次一秒睡眠、持续忙循环被到期清理，以及加速、减速、运行中调速和不应跟随速率的定时器。每次单独冷启动，必须核对用户态断言、等待状态和脚本退出。正式原盘的 LTP 仍需分架构和 libc 另测。
