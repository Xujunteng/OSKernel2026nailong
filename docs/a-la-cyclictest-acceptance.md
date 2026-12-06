# LoongArch 原盘 Cyclictest 验收

用同一份源码和只读 LA 历史盘分别运行 glibc、musl 原脚本。专项运行器保留脚本和 ELF 的来源摘要、内核摘要、来宾退出状态和串口。验收入口将 Hackbench 的成功 exec、400 个进程的创建与逐一回收及父进程退出绑定到同一进程和运行 ID。四个 Cyclictest 子项分别报告非零采样线程数。完整验收要求两项 P8 均为 8/8、原脚本退出 0 且 QEMU 正常关机。

在现有仓库目录之外建立独立检出，避免 Cargo 合并两层链接配置。使用 Rust 1.99.1 和 LoongArch 交叉 GCC 13。将 `QEMU_LA` 指向 QEMU 9.2.1 的 `qemu-system-loongarch64`，需要时用 `LA_JITTER_CC` 指定交叉编译器。将 `rv_image`、`la_image` 指向 `pre-20250615` 的两张原盘，`out` 指向本次新建输出目录。LA 原盘的 SHA-256 为 `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50`。

```sh
mkdir -p "$out"
inventory="$out/inventory.json"
python3 scripts/test_inventory.py --rv-image "$rv_image" --la-image "$la_image" --output "$inventory"
for libc in glibc musl; do
    NAILONG_LA_PROCESS_TRACE=$(python3 -c 'import secrets; print(secrets.token_hex(16))') \
        python3 scripts/run_disk_suite.py "$inventory" \
        --arch la --libc "$libc" --original-script cyclictest \
        --la-user-timeout-ms 180000 --case-timeout 195 --timeout 210 \
        --output "$out/$libc"
done
python3 scripts/check-la-cyclictest.py \
    --glibc "$out/glibc/result.json" --musl "$out/musl/result.json"
```

历史原盘的 musl 调度包装曾直接返回 `ENOSYS`。联调版本从固定 musl 源码离线构建解释器，在原盘缺少标准解释器的拆分布局中提供真实调度系统调用。glibc 侧复用 B 的写时复制与 C 的文件页、Unix IPC 适配。两条路径均用原盘里的 Cyclictest、Hackbench 和原脚本。

P8 的带载跟踪显示，首个 FIFO 线程先取得执行时间，普通创建线程在后台负载和频繁的定时唤醒中迟迟无法启动其余线程。LA 单核调度器缩小任务扫描范围，并在每 20 ms 周期为可运行的普通任务预留最后 4 ms。普通窗口的前 2 ms 优先在与实时任务共享地址空间的普通线程间轮转，随后恢复全局轮转。实时窗口内仍按 FIFO 优先级和顺序选择。没有可运行的普通任务时，实时任务可继续执行。用 `python3 scripts/test-a-la-sched.py --output /tmp/la-sched-probe` 复验持续运行的 FIFO 与两个独立地址空间的普通进程并存时，两个普通进程都能跨窗口推进。探针同时检查从 FIFO 切回时的首个普通进程是否按上次普通进程的后继轮转，并在 FIFO 与同组普通线程共用地址空间时验证两个独立普通进程都能在全局窗口推进。同组优先派发保留全局轮转位置，窗口切换时从上一次全局派发的后继任务开始。

在共同候选的 musl 对照中，400 个工作进程都发送了就绪通知，父进程在处理 SIGINT 前只读到了 171 个。单个本地 fd 的 `ppoll` 等待现在按该 fd 的事件决定是否唤醒。管道和 Unix 流只在可读、可写、关闭或错误状态变化时通知这类等待者。来宾期限与正式入口的 180 秒一致。运行 ID 用于检测混入另一轮冷启动的进程事件。

验收失败时，先查看对应输出目录的 `result.json` 和 `la/serial.log`。两份报告引用的串口文件须保留在原处。要同时计算公开判分，可给运行器传入 `--judge` 和固定的判分器检出目录。 [公开判分器 d1bb3a3c](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339)
