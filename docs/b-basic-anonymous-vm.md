# 双架构 BASIC 的 brk 和匿名映射

RISC-V 的 `disk-suite` 与 LoongArch 的 `la-suite` 共用 `common/linux_vm.rs` 的地址布局。每进程预留 1 MiB 堆和 1 MiB 匿名映射区，页大小 4096 字节。LoongArch 的套件进程合计使用 512 个物理页。原始 `brk(0)` 返回当前堆顶，增长失败时保留原堆顶。堆顶按字节调整，只有跨过页边界才分配或释放物理页。

两端支持匿名 `MAP_PRIVATE`、`MAP_SHARED`、范围内的 `MAP_FIXED` 和 `MAP_FIXED_NOREPLACE`。新分配的物理页清零。`munmap` 可以只解除映射的中间几页。`fork` 时堆和私有页复制，共享页保留同一份物理内存。LoongArch 恢复进程时据此重建页表。文件映射需要接入文件描述符及文件数据，目前返回 `-EOPNOTSUPP`。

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

这两张盘的 BASIC `mmap`、`munmap` 都先用文件描述符请求 `MAP_SHARED`，因此仍未通过。双架构匿名映射另用用户程序验证，覆盖清零、部分解除及地址复用、只读权限、父子进程共享和隔离。判断 BASIC 时使用公开判分器逐题结果，独立探针单独记录。
