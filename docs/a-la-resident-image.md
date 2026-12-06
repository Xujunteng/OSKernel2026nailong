# LoongArch 常驻私有映像

LA 磁盘套件原来在不同进程间切换时，把活动 ELF、栈和权限数组复制到备份区，再复制目标进程的快照回来。现在每个进程组拥有固定的内核页地址。切换只重建目标进程的页表叶子。用户态缓冲区访问和 mprotect 与硬件映射使用同一组物理页。fork 保留一次私有内容复制，同线程组继续共享地址空间。

在 QEMU 9.2.1 的只读历史盘上用原 Hackbench ELF 执行 `-g 1 -f 20 -l 100`。对照与候选都使用 48 进程槽的独立联调配置。旧内核在 110 秒内只回收 6 个工作进程。候选用 25 秒测试预算回收了全部 40 个进程，Hackbench 报时 20.356 秒，来宾和 QEMU 均退出 0。临时容量配置没有进入此补丁。

```sh
make all
make lint-la FEATURES=official
python3 scripts/test-b-la-process.py --output /tmp/nailong-la-resident-process
python3 scripts/test-a-la-sched.py --output /tmp/nailong-la-resident-sched
```

本补丁保留现有磁盘套件的默认进程容量。全规模运行仍需要扩充私有页分配、文件表和就绪等待机制。
