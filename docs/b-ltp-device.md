# 让官方 LTP 脚本使用独立测试盘

本改动以 C 的辅助卷分支 725341e 为基础。两架构均通过 A 的 open_block 接口打开 Auxiliary 整盘。VFS 对应 /dev/vdb，主盘 /dev/vda 始终排除。只给 LTP 组传递变量，不改变命令、工作目录、组顺序和时限。

## 运行约定

- LTP 可以格式化整块设备。只挂接可丢弃的独立镜像。主盘放在 RV MMIO 0 或 LA 第一个 PCI 块端点。辅助盘放在 RV MMIO 1 或 LA 第二个块端点，接线见 [双盘说明](a-dual-block.md)。
- 首次执行 LTP 前只读检查整块辅助卷，每次最多读 64 KiB。仅接受可写、非零容量、每个字节均为零的卷。缺盘、只读、读错、分区表、已有文件系统或任何非零数据均保留 LTP 原有设备发现逻辑。是否满足用例容量需求由 LTP 判断。
- 同次启动的两个 libc 复用首次检查结果，避免首组格式化后第二组无法接手。shell 在组内还要检查 /dev/vdb 是块设备。后续脚本不会收到该参数。重新启动会重新判断，请每次冷启动使用新的空白辅助镜像。全盘检查的耗时随容量增长，512 MiB 是本地验证规格。
- 仓库没有承诺正式平台会附加可写空白盘。单盘评测仍可能在获取设备时退出。

## 定向复验

先在仓库根目录 make all。将 IMAGES 指向包含两张历史镜像的目录，使用新的输出目录。脚本依赖 debugfs 和 mke2fs，仅读取源镜像。QEMU 与 QEMU_LA 可分别指定 RV 和 LA 的启动程序。

```sh
for arch in rv la; do
    python3 scripts/test-b-ltp-device.py --arch "$arch" \
        --image "$IMAGES/sdcard-$arch.img" --output "build/device-$arch"
done
```

此命令用正式运行器检查无辅盘、只读辅盘、仅末字节非零、空白可写四种情况。每个场景均检查 musl、glibc 的 LTP 组与两个后续脚本，输出串口、启动命令和镜像摘要。宿主测试 tests/ext4_host.rs 的 ltp_scratch 另查零长度、分区和中途读错。

整合文件表、高位 fd、tmpfs 容量支持后，再用以下命令检查真实用例。定向主镜像只装入原盘 BusyBox、相关运行库、原版 ltp_testcode.sh 和两个原版 ELF，保留文件权限，再加后续环境探针。以只读方式启动，脚本不会为客体手工设置 LTP_DEV。

```sh
for arch in rv la; do
    python3 scripts/test-b-ltp-device.py --arch "$arch" --close-range \
        --image "$IMAGES/sdcard-$arch.img" --output "build/device-close-$arch"
done
```

本地联调使用 #64 的 fb31e4d、C 的 725341e 和 c94d3c6、A 的 a406312 对应代码。两个架构的 musl 各为 8 和 11 条通过，glibc 各为 4 和 11 条通过，8 次退出均为 0。musl 实际格式化并挂载 VFAT，glibc 提示找不到 mkfs.vfat，仅覆盖 tmpfs。该结果仅说明定向运行，未作整盘或正式成绩推断。
