# A 第二周 LoongArch 平台交接

从团队 `main` 的 `ec72e63` 分出 `feat/a-week2-la-platform`。默认 `make all` 仍生成 RV ch5 的 `kernel-rv` 和 LA 基础启动的 `kernel-la`。平台验收使用 `target/la-platform/` 和 `build/kernels/la-platform.elf`，默认 LA Cargo 目录为 `target/la/`。其他 LA 构建可以通过 `LA_TARGET_DIR` 和 `LA_KERNEL` 指定各自路径。

## 复现

```sh
make -j2 all
make smoke-la-platform
sha256sum /path/to/sdcard-la.img
make smoke-la-platform LA_IMAGE=/path/to/sdcard-la.img
make build smoke-ch5-tests smoke smoke-la
make validate
```

历史样本为 2025 年 `pre-20250615` 的 `sdcard-la.img`，原盘 4,294,967,296 字节，SHA-256 为 `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50`。该盘用于此项历史回归，本届区域赛绑定仍以赛事平台为准。下载与解压步骤及压缩包摘要见 [C 的镜像记录](https://github.com/Xujunteng/OSKernel2026nailong/pull/8) 和 [发行附件](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615)。

每次运行在 `build/la-platform/run-*` 保存独立串口。提供 `LA_IMAGE` 时顺序启动两次，第二次在 QEMU 中通过只读 file/raw 层和 `virtio-blk-pci,disable-legacy=on` 挂盘。验收核对 PCI 结果、两次 PLV3 同步陷入及正常关机，并依赖监督器捕获 panic、非零进程退出和超时。串口的 `common_mmio` 来自内核实际分配的 BAR。从盘读扇区、EXT4、ELF 和比赛程序分别由后续集成验证。

## B 的用户上下文接口

- 启动后在 boot hart 调用 `la::init()`，使能分页、PLV0 RAM 窗口、PLV0 设备窗口和 TLB refill 入口。对最终 LA 构建只运行一次，`la::verify()` 是验收探针。
- `mm::AddressSpace::new` 需要调用方提供常驻低地址 RAM 的 4 KiB 对齐 `Table` 切片。用 `map_user` 指定虚拟页地址、独占物理页的内核指针和写入／执行权限。映射覆盖低 39 位虚址，支持稀疏 4 KiB 页。内核保留低地址直接映射，应用页由三层页表和软件 refill 翻译。
- 用 `trap::Context::new(entry, sp)` 创建零初始化用户上下文。`trap::resume` 在 PLV3 执行直到同步异常，回到原 Rust 调用点并保留通用、浮点寄存器和 `pc`。Linux LoongArch 的 `a0` 是 `regs[4]`，`a7` 是 `regs[11]`。处理完 syscall 后由调用者推进 `pc` 4 字节并设置 `a0`，随后可恢复同一上下文。
- 探针在偶页 `0x10000` 取指，在奇页 `0x201000` 写入并读回栈上的值 `17`。第二次陷入核对内核写回寄存器和跨陷入保留的用户浮点寄存器。当前覆盖单核、同步异常和单 ASID。抢占、信号、LSX/LASX 和 ELF 加载由上层按需实现。

## C 的设备接口

- `pci::root_devices()` 枚举总线 0 的设备及多功能 PCI function。`Function::read32` 通过 ECAM 读对齐配置寄存器。`Resources::assign` 在设备空闲时一次配置 32/64 位内存 BAR，分配范围为 `0x4000_0000..0x8000_0000`。当前面向 QEMU virt 的根总线，I/O BAR 保持禁用。
- 从返回的 `Bar::region` 得到经 DMW1 转换的 MMIO 指针，驱动须按寄存器宽度做 volatile 访问。`pci::virtio_common` 验证 capability 和 BAR 边界。探针只读共同配置中的设备状态。驱动准备好 DMA 后可经 `Function::write_command` 启用 bus mastering。
- `mm::dma_address` 接受低地址 RAM 下连续缓冲区的内核指针和长度，返回 PCI 可用的物理总线地址。当前采用无 IOMMU 的 QEMU virt 低 RAM，设备 MMIO、空范围和越界会被拒绝。驱动负责持有实际缓冲区、描述符和队列直到设备结束 DMA，并处理顺序屏障。

平台寄存器依据 [LoongArch Volume 1](https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html)、[QEMU v8.2.2 地址表](https://github.com/qemu/qemu/blob/v8.2.2/include/hw/pci-host/ls7a.h) 和 [VirtIO 1.2 规范](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html)。接入 [B 的首题分支](https://github.com/Xujunteng/OSKernel2026nailong/pull/9) 时，B 可保留 ELF 与 syscall 逻辑并改用 `trap::resume`，C 可通过 BAR/DMA 接口接管磁盘驱动。

## 本地平台接入预览

预览基于 A 的 `3754e60` 与 B 的 `99466ee`。真实盘测例通过共享的 4 KiB 用户映射和 `trap::resume` 执行。原样本的单个 RWE 装载段仍按 B 的 ELF 约定映射，用户栈单独映射为可写且不可执行。磁盘驱动使用共享的 PCI 枚举与 BAR 分配，通过 MMIO 访问 VirtIO 寄存器，DMA 环和缓冲区均经低 RAM 地址检查。B/C 的测例、退出条件和串口验收保持原样。

```sh
make lint-la FEATURES=la-two-cases
make smoke-la-platform smoke-la-firstcase smoke-la-two-cases smoke-la \
  LA_IMAGE=/path/to/sdcard-la.img TIMEOUT=30
```
