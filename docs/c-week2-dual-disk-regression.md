# C 第二周双架构读盘回归

基线为 A 的 #13 `93a89f29cc6b1345f65bccc7da5e041c5781f1e5`。C 在 Ubuntu 24.04.4、Rust 1.99.1、QEMU 8.2.2 和 e2fsprogs 1.47.0 下使用仓库目录外的独立 worktree。验收输入是 `pre-20250615` 的两张本地历史原盘。范围覆盖所列文件、两道固定样本及默认启动。2026 区域赛平台成绩待验收。

## B 的独立复审

| PR 提交 | 内核实测 | GitHub Review |
| --- | --- | --- |
| #9 `fb607ee489fcbae9526df1528cb735b01d668ec8` | `write` 60224 字节，SHA-256 与 #8 和宿主独立导出一致。PLV3 打印 `Hello operating system contest.`，程序退出 0，QEMU 返回 0，未超时。 | [Approved](https://github.com/Xujunteng/OSKernel2026nailong/pull/9#pullrequestreview-6022913646) |
| #10 `99466ee7adf77bde4a714d073fd4b9ef98c519e8` | 一次开机中，PID 1 在 PLV3 运行 `write` 并退出 0，回收后加载 60064 字节的 `getpid`。PID 2 从 PLV3 陷入并打印 `pid = 2`，从 PLV3 退出 0 后 QEMU 返回 0，未超时。两个 ELF 与宿主独立导出一致。 | [草稿 Review Comment](https://github.com/Xujunteng/OSKernel2026nailong/pull/10#pullrequestreview-6022914976) |

#9 的源码沿 `read_write`、`&buffer[..size]`、SHA-256、`la_user_cpu::run`、`la_user_elf::prepare` 核对。装载器复制同一切片中 `PT_LOAD` 指定的 `0x2800` 字节，段在文件内的偏移为 0。#10 复用一次 EXT4 挂载，前一个程序的退出码返回并记录后才加载下一个 ELF，每题分别初始化映像与栈。

两次 `make` 均退出 0，原始串口及 `result.json` 保留在本机。#9 串口 SHA-256 为 `b739d3a37d96761e366c8c9e1bd83603af9e3ea419a3ef98d55662a61e855c2d`。#10 串口 SHA-256 为 `6f8a730b7404b0de91062337f61220d7b9f1a7748014c8ecf841f5cbb3bcee59`。最初采用仓库子目录作为 worktree，Cargo 合并两层配置并传入两份同一链接脚本，QEMU 在启动前拒绝 ELF。移到仓库外对两个原提交重新构建后通过。

## C 的 LA 读盘入口

```sh
image_dir="$HOME/images/pre-20250615"
make smoke-la-disk LA_IMAGE="$image_dir/sdcard-la.img" TIMEOUT=30
make check
make smoke-week2 SD_IMAGE="$image_dir/sdcard-rv.img" LA_IMAGE="$image_dir/sdcard-la.img" TIMEOUT=30
make validate
```

`smoke-la-disk` 使用 `target/la-disk-readonly/` 和 `build/kernels/la-disk-readonly.elf`。探针复用 A 的 LA 设备窗口、PCI BAR 和 DMA 地址接口、集成后的 VirtIO 只读传输及 C 的 EXT4 解析器。探针先从块设备读取 LBA 2，再挂载一次 EXT4 并按路径读取三个文件。串口导出完整数据，之后检查不存在的 `/musl/__nailong_missing_file__` 返回 `NotFound` 并关机。

宿主直接只读读取偏移 1024 处的 512 字节，并用 `debugfs` 独立只读导出三个文件。脚本按连续偏移从串口恢复客体字节，与四份宿主导出逐字节比较并对照 fixture 的长度和 SHA-256。QEMU 的 file 与 raw 层均以只读方式打开。每次运行后重新计算原盘完整 SHA-256，并核对设备号、inode、长度与修改时间。参数为空或路径不存在时退出失败并保留 JSON，QEMU 不会启动。

| LA 对象 | 字节 | 宿主与来宾一致的 SHA-256 |
| --- | ---: | --- |
| LBA 2 | 512 | `6feb01e7ca7820a4db2efa1a3138d9416f55caa8174dc59522db58cbc16b71cf` |
| `/musl/basic_testcode.sh` | 154 | `640d684a236f2c72c5ff26bbe0a3872a508e98fb28faaa8e462edbc2813619f7` |
| `/musl/basic/write` | 60224 | `2c8f2f4ec7c5e0d8a9889001d738d8dc745ee11e778f3b9844e3779c2c7cd846` |
| `/musl/basic/getpid` | 60064 | `8735f3f51abec63453f712056bd6c4905e16580ab077863809442d95167568ce` |

## 联测证据位置

- LA 独立读盘在 `build/la-disk/run-*/` 留下 `serial.log`、`result.json`、`debugfs.log` 及 `host-*`、`guest-*`。JSON 记录实际内核路径、内核 SHA-256、QEMU 状态和前后整盘哈希。
- RV 独立读盘使用 `build/kernels/disk-readonly.elf`，证据位于 `build/disk-readonly/`。两架构双题使用 `build/disk-kernels/kernel-rv` 和 `build/disk-kernels/kernel-la`，证据分别位于 `build/rv-two-cases/` 和 `build/la-two-cases-*/`。
- 默认 `kernel-rv` 由 `os/` 的 ch5 构建，默认 `kernel-la` 为无盘启动。各自串口为 `build/boot.log` 和 `build/boot-la.log`。LA 平台探针使用 `build/kernels/la-platform.elf`。故障矩阵和恢复结果位于 `build/evidence/`。

A 负责平台、启动与产物发布。B 负责用户态执行、系统调用和测例。C 负责镜像、文件系统与独立验收。镜像、样本、ELF 和原始日志留在本机。
