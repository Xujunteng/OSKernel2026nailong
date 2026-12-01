# A 的双架构调度、计时与网络接口

## 调度与地址空间

- RV 的 `timer::get_time()` 和 `timer::frequency()` 提供同一个硬件时钟的计数和频率。频率来自设备树。 `task::sleep_until(deadline)` 使用绝对 tick。每次派发任务时将 SBI 定时器设到最早的睡眠截止或本次 10 ms 时间片结束。在定时中断中先将到期任务加入就绪队列，再将被抢占的任务放回队尾。没有就绪任务时，hart 等待最早的睡眠截止。
- RV 的 `task::WaitQueue::park_if(predicate)` 和 `wake_one()` 提供 FIFO 阻塞与唤醒。调用方在单 hart、内核中断屏蔽状态下先检查事件，发布事件后再唤醒。恢复时重新检查条件。等待期间保留队列与任务上下文，调用方不得持有跨切换的可变借用。
- LA 的 `la::timer::frequency()` 与 `ticks()` 提供 CPUCFG 常量计时频率和 RDTIME 硬件读数。`trap::resume_for(space, context, quantum)` 用一次性定时器返回 PLV3 中断，保留实际 PC、SP、TP 与浮点状态。调度者可在两个保存的上下文及独立页表之间轮换。 `AddressSpace::protect_user`、`unmap_user` 在空间未激活时调用，下一次恢复前刷新 TLB。真实用户数据访问异常终止当前 LA 盘内任务，并将退出状态交还批次。

RV 当前仍为 rCore ch5 单 hart 调度。LA 提供上下文切换原语，当前历史盘入口仍由串行调度器管理。B 可用这些原语接入线程、TLS 及 Linux 时间和同步调用。进程创建、信号和 libc 测试的完整语义由对应接口实现后验收。

## 网络设备与协议

可选的 `net-platform` 提供 RV VirtIO MMIO v1/v2 和 LA VirtIO PCI。LA 使用统一的 BAR 分配记录，重复查询同一设备返回原分配。DMA 缓冲区在驱动释放前保持固定，驱动只在确认设备已复位后允许再次打开。

`net::open()`（RV）和 `la::net::open()`（LA）返回独占 `Link`（缺少网卡时返回 `Ok(None)`）。启动完成地址映射后在启动 hart 调用，保留句柄直到驱动关闭。用 `Link::mac()` 初始化 smoltcp 的以太网地址，把句柄接给 `common/net_wire.rs` 的 `Device`。接口维护方提供持久的 `Interface`、`SocketSet`、`DeviceBuffers` 和单调时间，并在接口轮询后检查 `take_error()`。C 的文件描述符与 poll 接入使用 socket 的可读、可写状态。当前单 hart 驱动通过轮询收发。

```sh
PYTHONPATH=tests python3 -m unittest -v test_a_platform test_a_net_device test_a_net_wire
make smoke-net
make smoke-net-peer
make validate
make smoke-week2 SD_IMAGE=/path/to/sdcard-rv.img LA_IMAGE=/path/to/sdcard-la.img TIMEOUT=30
```

RV 短睡眠回归用 QEMU 的指令计时模式运行 fork 测例。子进程持续占用 CPU 时，父进程请求睡眠 2 ms，必须在 8 ms 内恢复。测试同时检查子进程仍在运行阶段、父子正常退出和 QEMU 正常关机。

`smoke-net` 验证双架构无设备分支，以及 RV 两种 MMIO 和 LA PCI 的 ARP、ICMP 收发。`smoke-net-peer` 用一对匿名 Unix 数据报套接字直连 RV 和 LA 两台 QEMU，验证 TCP 双向有效载荷、UDP 双向有效载荷与来源，以及正常关机。执行环境须允许创建本地 Unix 套接字。两个探针使用独立 ELF，不覆盖评测的带盘输出。

历史盘里的 cyclictest、lmbench、iperf、netperf 在两架构的 musl 和 glibc 目录都有测试脚本。要获得这些程序的真实分数仍需 B 的 Linux 线程、时钟、socket 调用以及 C 的 fd/poll 与运行器接入。这里的计时和数据收发结果用于平台回归，各正式基准需按脚本另行测量。

## LoongArch VirtIO 熵源

`la-entropy` 为 LoongArch QEMU virt 提供现代 PCI 熵设备接口。它复用平台 BAR 分配与 DMA 地址转换，在启动 hart 使用一条轮询队列。设备缺失、初始化失败、超时和无效完成分别返回错误，超时或无效完成后本次启动不再使用该设备的 DMA 队列。

C 接入 VFS 时启用 `la-suite,la-entropy`，在平台初始化后、启动 hart 中断屏蔽且调用不重入时调用 `unsafe { crate::la::entropy::fill(buffer) }`，传入内核缓冲区。非空请求每次返回 1 至 256 个实际字节，允许短读。检查返回值，仅将已完成的前缀复制到用户空间。设备不可用和错误由调用方映射到文件接口的错误返回。此层未注册 `/dev/urandom` 或实现 `getrandom`。

```sh
PYTHONPATH=tests python3 -m unittest -v test_a_entropy
make build-la FEATURES=la-entropy
sh scripts/qemu-la.sh -object rng-random,id=entropy,filename=/dev/urandom \
  -device virtio-rng-pci,rng=entropy,disable-legacy=on
```

回归分别启动无设备、默认配额和限速到 16 字节的虚拟机。限速用例验证短读、250 ms 硬件计时超时、未写入的缓冲区后缀及超时后的队列隔离。设备协议按 [VirtIO 1.2 §5.4](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html) 实现。

## RISC-V VirtIO 熵源

`rv-entropy` 在 rCore ch5 内核启用 QEMU virt 的 VirtIO MMIO 熵设备。支持旧版 MMIO v1 和现代 MMIO v2，原历史盘用的 legacy 参数可以继续使用。协议参照 [VirtIO 1.2 §4.2、§5.4](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html)。

C 接入 VFS 时启用 `disk-suite,rv-entropy`，在启动 hart 完成内存映射和定时器初始化后、内核中断屏蔽的上下文中调用 `unsafe { crate::entropy::fill(buffer) }`，其中 `buffer` 位于内核。与 LA 接口一致，每次最多读 256 字节，允许短读。只将实际完成的前缀复制给用户；空缓冲区返回 0。没有设备、设备初始化失败、超时和异常完成分别可辨。请求限时约 250 ms；失败后执行有界复位，固定的 DMA 区留到本次启动结束。此变更交付底层设备，VFS 节点由 C 接入。

```sh
PYTHONPATH=tests python3 -m unittest -v test_a_rv_entropy
make build FEATURES=rv-entropy
sh scripts/qemu.sh -nic none -object rng-random,id=entropy,filename=/dev/urandom \
  -device virtio-rng-device,rng=entropy
```
