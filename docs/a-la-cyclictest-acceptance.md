# LoongArch 原盘 Cyclictest 验收

用同一份源码和只读 LA 历史盘分别运行 glibc、musl 原脚本。专项运行器保留脚本和 ELF 的来源摘要、内核摘要、来宾退出状态和串口。验收入口同时核对四个 Cyclictest 子项的线程输出、Hackbench 的 400 次回收、脚本退出和 QEMU 关机。各线程的采样计数单独输出，便于发现 P8 下仍未采样的线程。

在现有仓库目录之外建立独立检出，避免 Cargo 合并两层链接配置。使用 Rust 1.99.1 和 LoongArch 交叉 GCC 13。将 `QEMU_LA` 指向 QEMU 9.2.1 的 `qemu-system-loongarch64`，需要时用 `LA_JITTER_CC` 指定交叉编译器。将 `rv_image`、`la_image` 指向 `pre-20250615` 的两张原盘，`out` 指向本次新建输出目录。LA 原盘的 SHA-256 为 `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50`。

```sh
mkdir -p "$out"
inventory="$out/inventory.json"
python3 scripts/test_inventory.py --rv-image "$rv_image" --la-image "$la_image" --output "$inventory"
for libc in glibc musl; do
    python3 scripts/run_disk_suite.py "$inventory" \
        --arch la --libc "$libc" --original-script cyclictest \
        --la-user-timeout-ms 240000 --case-timeout 255 --timeout 270 \
        --output "$out/$libc"
done
python3 scripts/check-la-cyclictest.py \
    --glibc "$out/glibc/result.json" --musl "$out/musl/result.json"
```

历史原盘的 musl 调度包装曾直接返回 `ENOSYS`。联调版本从固定 musl 源码离线构建解释器，在原盘缺少标准解释器的拆分布局中提供真实调度系统调用。glibc 侧复用 B 的写时复制与 C 的文件页、Unix IPC 适配。两条路径均用原盘里的 Cyclictest、Hackbench 和原脚本。

在共同候选的 musl 对照中，400 个工作进程都发送了就绪通知，父进程在处理 SIGINT 前只读到了 171 个。单个本地 fd 的 `ppoll` 等待现在按该 fd 的事件决定是否唤醒。管道和 Unix 流只在可读、可写、关闭或错误状态变化时通知这类等待者。较长的外部运行预算用于让来宾完成回收，原脚本自己的睡眠和发信号时序保持原样。

验收失败时，先查看对应输出目录的 `result.json` 和 `la/serial.log`。两份报告引用的串口文件须保留在原处。要同时计算公开判分，可给运行器传入 `--judge` 和固定的判分器检出目录。 [公开判分器 d1bb3a3c](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339)
