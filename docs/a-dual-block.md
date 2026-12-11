# 双架构辅助 VirtIO 块设备

RV 按 MMIO 地址枚举块设备。将历史测试盘接到 `virtio-mmio-bus.0`，将辅助盘接到 `virtio-mmio-bus.1`。LoongArch 按 PCI 枚举顺序选择前两个 VirtIO 块端点，启动时先声明历史测试盘。两个端点分别持有自己的队列、DMA 请求内存和扇区缓存。

RV 的 `crate::disk::open_block` 和 LoongArch 的 `crate::la_disk::open_block` 接受 `block::Unit::{Primary, Auxiliary}` 和分区号。0 打开整盘，1–4 使用已有 MBR 解析器打开实际存在的主分区。返回值实现 `ext4::ReadAt`，提供容量、字节读、扇区写和 flush。分区内访问以分区首字节为零。缺盘和缺分区返回 `NotFound`，越界在提交给设备前失败。

`Volume::info()` 提供设备号、起始扇区、扇区数和可写状态。主盘和辅助盘的整盘号分别是 252:0 和 252:16。各自的主分区 minor 依次递增，例如辅助盘分区 1 为 252:17。设备及分区校验后才返回编号。VFS 可以从同一个 `DeviceNumber` 取 major/minor 生成 mountinfo，调用 `encoded()` 写入设备节点的 `rdev`。随后可在 C 的 VFS 接入中共用设备身份，并由 B 的运行器把 `LTP_DEV` 指向辅助设备。

在已配置 QEMU 9.2.1 和 OpenSBI 的环境中，使用两张固定的 `pre-20250615` 历史原盘复跑。

```sh
python3 scripts/test-a-dual-block.py --rv-image "$RV_DISK" --la-image "$LA_DISK" \
  --output build/a-dual-block
```

探针为每个架构生成独立的可写辅助镜像，检查设备号、分区边界和主盘写入被拒绝的结果，在辅助分区写入并 flush 一个扇区。宿主核对原盘摘要及辅助盘全部字节。第二次冷启动读取已落盘的标记。输出目录保存串口、命令和内核及镜像的 SHA-256。
