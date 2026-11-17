# C：RISC-V 只读读盘验证

实测日期：2026-11-17，分支 `feat/c-rv-ext4`。默认 `make smoke` 保留 A 的无盘启动与关机。读盘验证由显式 feature 启用，在 `bss/data ok`、`ready` 后执行，完成后沿用 SBI 正常关机。

```sh
make smoke
make smoke-disk-sector
make smoke-disk
```

默认镜像为 `$HOME/images/pre-20250615/sdcard-rv.img`。可覆盖 `DISK_IMAGE=/path/to/image`、`DISK_LOG=/path/to/local/log-directory`、`TIMEOUT=15`。文件不存在或格式不符合本实现支持范围时失败。镜像与默认 `build/` 产物不进入 Git。

`smoke-disk-sector` 构建 `disk-sector`，先验收 LBA 2（字节偏移 1024）的全部 512 字节；`smoke-disk` 构建 `disk-readonly`，再次验收该扇区，再读取 `/musl/basic_testcode.sh`，并检查缺失路径明确返回 `NotFound`。两个目标均使用原 `scripts/qemu.sh`，追加相同的只读接盘参数：

```sh
sh scripts/qemu.sh \
  -drive file="$HOME/images/pre-20250615/sdcard-rv.img",format=raw,if=none,id=rvdisk0,readonly=on \
  -device virtio-blk-device,drive=rvdisk0,id=rvdisk
```

保留原 `virt`、128 MiB、单 hart、`-bios default` 配置。本机实际为 QEMU 8.2.2、默认 OpenSBI v1.3。之前 QMP 实测设备为 VirtIO block，MMIO `0x10008000`，`force-legacy=true`；驱动扫描 QEMU virt 的八个 MMIO 窗口，按 magic、版本和 device ID 发现块设备，要求它提供只读特性。这里只实现 MMIO version 1 的 legacy split virtqueue，轮询完成，5 秒请求超时；只生成 `VIRTIO_BLK_T_IN` 请求，没有写请求 API。队列和请求缓冲区在静态、对齐、无分页的 RAM 中；`fence iorw, iorw` 排序 DMA 和 MMIO。尚不支持现代 MMIO、PCI、SMP、分页后的 DMA 或其他硬件。

镜像是无分区表的 EXT4，文件系统从字节 0 开始。宿主 `dumpe2fs -h` 和内核解析一致：4096 字节块、256 字节 inode、64 字节组描述符，特性位 `compat=0x3c`、`incompat=0x2c2`、`ro_compat=0x46b`。包括 `has_journal`、`filetype`、`extent`、`64bit`、`flex_bg`、`metadata_csum`。本实现要求干净文件系统，拒绝 journal recovery 和 orphan replay；按组描述符定位 inode 表，支持 64 位表地址，按目录项逐级查找路径，按 inode 中的 extent 读取文件。没有硬编码目标 inode 或数据块号。

读取时验证超级块、访问到的组描述符、inode 和线性目录块的 CRC32C。仅支持 inode 内深度 0 的 extent 叶子、线性目录、普通文件；拒绝 HTree 目录、符号链接、稀疏/未初始化 extent、外部 extent 树及未知特性。目录上限为 64 个块，验证入口的文件缓冲区为 4096 字节，超过容量返回错误。这是本样本的只读验证接口，尚未接入通用 VFS 或用户态。

内核将实际读取的扇区和文件逐字节编码为带长度、连续偏移和结束标记的 hex 串口记录。Ubuntu 的 `scripts/disk_smoke.py` 从这些记录恢复二进制，检查完整性，再核对：

- 扇区与 Ubuntu 使用只读文件句柄直接读取相同镜像偏移的 512 字节完全一致。
- 文件长度为 **154**，SHA-256 为 `640d684a236f2c72c5ff26bbe0a3872a508e98fb28faaa8e462edbc2813619f7`。
- `/musl/__nailong_missing_file__` 返回 `NotFound`，越界扇区返回 `OutOfRange`。
- 冒烟器检查内核标志、panic/fatal、超时和正常退出。文件内容仅来自内核串口，不从宿主提取结果填充。

默认完整验证输出在 `build/disk-readonly/`：`command.txt`、`command.json`、`serial.log`、`smoke.log`、`host-sector.bin`、`kernel-sector.bin`、`kernel-basic_testcode.sh`、`result.json`。扇区独立验证输出在 `build/disk-readonly-sector/`。`result.json` 中 `pass=true` 要求字节比对、文件长度/哈希、错误路径和内核退出全部通过。

本次首次独立扇区比对得到差异 **0** 字节，扇区 SHA-256 为 `29ad525c6fd84059d9783fa066f61261192b260e5070b283022a36492b153619`；完整文件验证得到上述 154 字节和预期 SHA-256。原始日志与恢复字节保存在本机 `/home/xjt/images/pre-20250615/rv-readonly-20261117-191212/`，没有加入 Git。

验证命令还包括 `make check`（保留默认无盘行为）以及：

```sh
cargo clippy --target riscv64gc-unknown-none-elf --target-dir target \
  --release --locked --offline --features disk-readonly -- -D warnings
```

新增测试覆盖串口导出截断/偏移错误/重复记录、EXT4 多块文件 EOF、路径及缓冲区错误、脏日志/未知特性拒绝、错误元数据边界。驱动与真实样本的端到端验收以 QEMU 日志和宿主重建结果为准。

实现依据原始格式资料独立编写，未引入第三方 crate：

- [OASIS VirtIO 1.2](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html)，legacy MMIO、split virtqueue、块设备请求 ABI。
- Linux EXT4 格式文档：[超级块](https://docs.kernel.org/filesystems/ext4/super.html)、[组描述符](https://docs.kernel.org/filesystems/ext4/group_descr.html)、[inode](https://docs.kernel.org/filesystems/ext4/inodes.html)、[extent](https://docs.kernel.org/filesystems/ext4/ifork.html)、[目录](https://docs.kernel.org/filesystems/ext4/directory.html)。
