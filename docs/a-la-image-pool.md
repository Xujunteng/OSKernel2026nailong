# LoongArch 磁盘套件进程容量

磁盘套件在 QEMU virt 高内存区按 ELF 实际占用分配物理页，栈和页权限随进程组保留。1 GiB 单核配置提供最多 416 个地址空间与另外 24 个线程槽。并发容量仍受 ELF 页数、共享 VM 页和文件资源限制。`fork` 出错释放新占用，`exec` 先准备新 ELF，找到足够物理页再提交。文件描述符表容量与 LA 地址空间槽一致，每进程 NOFILE 仍使用当前共享 VFS 约定。

FDT 找不到适用高内存，或可用区不足七个最大映像时，沿用八个静态地址空间。高区仅供本模块的用户映像使用，设备 DMA 地址范围保持原样。

## 复现

使用独立目录检出，在 Bash 中配置 QEMU 9.2.1、Rust 1.99.1 和 LA 交叉 GCC。

```sh
make -j2 all
make lint-la FEATURES=official
python3 scripts/test-a-la-capacity.py --output /tmp/nailong-la-capacity
python3 scripts/test-b-la-process.py --output /tmp/nailong-la-process
python3 scripts/test-a-la-sched.py --output /tmp/nailong-la-sched
```

容量专项在 1 GiB、256 MiB 和 257 MiB 三种配置上启动。在 1 GiB 配置中，两轮各创建并回收 415 个子进程，触顶的下一次 fork 返回 `EAGAIN`。子进程并发映射同一匿名页，验证超过 255 个引用时仍能读取和回收。两种小内存配置各运行两轮 7 个子进程。

盘内 Hackbench 依赖 C 的 Unix 流式 socketpair。联调时合成 #35，并保留 C 的每进程 NOFILE 与 RV 系统文件表设置。原盘测试应使用 `run_disk_suite.py --arch la --libc musl --original-script cyclictest` 和相同的只读历史盘。Hackbench 退出与 Cyclictest 子项分别记录。
