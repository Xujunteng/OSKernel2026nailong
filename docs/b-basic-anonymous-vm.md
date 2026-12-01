# 双架构 BASIC 的 brk、匿名映射与文件共享映射

RISC-V 的 `disk-suite` 与 LoongArch 的 `la-suite` 共用 `common/linux_vm.rs` 的地址布局。每进程预留 1 MiB 堆和 1 MiB 映射区；匿名和文件映射共用映射区，页大小 4096 字节。LoongArch 各进程的堆和匿名映射共用 512 个物理页。原始 `brk(0)` 返回当前堆顶，增长失败时保留原堆顶。堆顶按字节调整，只有跨过页边界才分配或释放物理页。

两端支持匿名 `MAP_PRIVATE`、`MAP_SHARED`、范围内的 `MAP_FIXED` 和 `MAP_FIXED_NOREPLACE`。新分配的物理页清零。`munmap` 可以只解除映射的中间几页。`fork` 时堆和私有页复制，共享页保留同一份物理内存。LoongArch 恢复进程时据此重建页表。

## 普通文件的 MAP_SHARED

在 RAM 工作区，文件描述符读写和用户页表映射访问同一物理页。同一文件的不同描述符可以映射同一个偏移，映射操作保留各描述符的当前文件位置。每个映射持有页引用，关闭 fd 或删除路径后仍能访问原文件。子进程继承映射，部分 `munmap` 只释放对应的引用。

历史 EXT4 镜像以只读方式挂载，文件映射使用按 inode 和页偏移索引的只读缓存。读写共享映射需要可读写描述符。文件末页的填充字节初始为零。当前实现提前装入映射范围，整页起点超出文件长度时返回 `-ENXIO`；RAM 文件截短若需移除仍有映射的整页，则返回 `-EBUSY`。文件 `MAP_PRIVATE` 尚未实现。

## 在 Windows 的 WSL 中复跑

在 B 工作树的根目录执行下列命令。两张历史盘取自 `pre-20250615`，使用 C 的盘内程序清单和公开判分器提交 `d1bb3a3c4b27274e196a2648518525c1a304e339`。

```bash
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
export CARGO_NET_OFFLINE=true
python3 scripts/run_disk_suite.py build/b-day1/inventory.json \
  --group basic --judge "$HOME/projects/b-d1-public-judge" \
  --timeout 90 --output build/b-vm/basic-replay
```

以 B 的提交 `895515c` 为对照，每组都执行 32 道题。RISC-V 的 musl、glibc 各由 22 题全部通过增至 23 题；LoongArch 的 musl、glibc 各由 23 题增至 24 题。每组新增的均为 `brk`，三个断言全部通过。其余题目没有减少已通过的断言。

在上一轮匿名映射提交 `d696afa` 中，BASIC 的 `mmap`、`munmap` 都停在文件共享映射。本轮接入普通文件后，与该提交的同盘结果逐项比较，RV 的 musl、glibc 各由 23/32 升至 25/32，LA 的两组各由 24/32 升至 26/32。每组新增 `mmap`（3/3）和 `munmap`（4/4），两题均退出 0，原先已通过的断言全部保留。这些数字来自历史盘本地判分。
