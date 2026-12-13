# RV 单核大批量 fork、采样与后台回收

基线是 PR #58 的 5cc5a95。以下仅适用于 RV 的 disk-suite 配置。沿用 ch5 的任务、切换与页表框架，以及团队的匿名页写时复制、文件页缺页处理和本地描述符就绪检查。共享的 local_io_wait 与主机回归来自团队 #61 的 31606e0，合并两条分支时保留一份跨架构可用的实现。

## 处理路径

- 装载的 ELF 段在 fork 时按私有叶子共享，保留逻辑写权限。首次用户写或内核写回时拆分。只读的私有文件驻留页共享快照，修改映射权限后仍须先拆分才能写。可写文件页沿用原来的复制路径，陷阱上下文独立。
- 单描述符本地 ppoll、管道读和 Unix 流等待按调用者的描述符表与事件唤醒。原子管道写仍等待排空量变化。跨进程 kill 对正 PID 只检查目标的可见性。退出或 exec 后再检查失去父进程的任务。
- FIFO 持续就绪且有竞争时，每 20 ms 留 4 ms 给同组普通任务、2 ms 给全局普通任务。普通时间片随队列长度缩至 2–10 ms。超过 8 个排队任务且当前只有普通任务能运行时，交替保留队首轮转机会和睡眠 FIFO 的同组任务或其他父进程的子任务机会。单核策略没有硬实时保证。
- 根进程成功退出时，若还有后台进程持有子进程，先关闭根进程的文件并解除父子关系，让剩余可运行任务继续处理信号和 wait。最长 3 秒，受原用例总期限限制。无可运行任务就停止，不为守护进程空等。超时和故障仍按原流程处理。后台输出可能在原脚本 END 之后、下一用例之前出现。
- 脚本退出 0 只能说明根进程成功。还要逐一看各线程的 C 值、Hackbench 的终止数、Time 和内核回收证据。

## 复跑

使用项目固定工具链、QEMU 9.2.1、OpenSBI 1.7 与 pre-20250615 只读历史 RV 盘。准备好项目的 RV glibc 交叉工具、LP64D 运行库和 inventory，设置 SBI、RV_GLIBC_CC、inventory。以下包装器只调整本地 QEMU 的内存为 1 GiB。

```sh
out=$(mktemp -d)
make fmt lint FEATURES=official
make check
python3 scripts/test-b-rv-vm-shm.py --output "$out/vm"
python3 scripts/test-b-rv-sched.py --output "$out/sched"
export NAILONG_QEMU_RV="${QEMU:-qemu-system-riscv64}"
printf '%s\n' '#!/bin/sh' 'exec "$NAILONG_QEMU_RV" "$@" -m 1G' > "$out/qemu"
chmod +x "$out/qemu"
QEMU="$out/qemu" python3 scripts/run_disk_suite.py "$inventory" --arch rv \
  --original-script cyclictest --rv-musl-lp64d --rv-user-timeout-ms 180000 \
  --case-timeout 205 --timeout 420 --output "$out/live"
```

检查 `live/result.json` 和 `live/rv/serial.log`。两种 libc 均应完成四段，P1 的线程 0 和 P8 的线程 0–7 各出现一次且 C 为正。带载段之后应出现 Signal 2、400 个 worker 的终止行和正的 Time。调度专项中的 a_rv_drain 额外验证根进程退出关闭唯一写端，16 个孙进程读到 EOF，后台父进程逐 PID 等到全部成功退出后才能打印标记。

## 本地证据与范围

2026-12-12，原盘 SHA-256 为 `95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8`。额外的本地诊断构建在 fork、wait4、exit 缓存事件，在 exec 和用例收尾输出，并在最终销毁前检查存活任务。按每次 Hackbench exec 至其退出之间的父 PID 匹配 400 个不同子 PID 和对应的 400 次回收，排除后续 PID 复用。三次冷启动共六组均匹配，父进程退出 0，未强制清理存活任务。带载 P8 每组均 8/8 有采样。诊断代码未进入交付内核，常规串口没有逐 PID 事件。

该测量使用默认时钟，宿主负载和串口开销会影响结果。未更改镜像、脚本和测试时长。未覆盖 SMP、官方在线成绩或全部测试组。

无诊断构建的两组原脚本均退出 0，QEMU 退出 0，无主机超时。内核 SHA-256 为 `6ccb937d0c16eebe8fe07a853c0a5d01d3377c61de4d3ddaefeb3e87e2bf9413`。同次冷启动的带载结果如下。

| libc | P8 的 C 值，按线程 0–7 排列 | Hackbench 终止数 | Time |
| --- | --- | ---: | ---: |
| musl | 253, 223, 185, 175, 162, 159, 134, 137 | 400 | 2.796 s |
| glibc | 261, 202, 146, 128, 147, 131, 120, 108 | 400 | 3.945 s |

日志仍有高分辨率定时器不可用、缺少 /dev/cpu_dma_latency 的提示以及 ENOSYS 233、236、278。此次验证限于线程采样覆盖与进程回收，不据此推断延迟达标或上述系统调用已实现。
