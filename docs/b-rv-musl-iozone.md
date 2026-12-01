# RV musl iozone 原盘复跑

在第五轮集成提交 `19815e0` 上，原盘 `/musl/iozone_testcode.sh` 的八条命令都能进入盘内动态程序 iozone 3.506。跟踪记录显示 `brk` 初始化成功。随后每条命令都向内核请求 `mmap(NULL, 0x1201000, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)`。这一笔是 18 MiB 加 4 KiB，已超过 RV 的 16 MiB mmap 窗口，因此内核返回 ENOMEM。把窗口暂调至 32 MiB 的独立诊断内核允许第一笔申请，但紧接着的第二笔等大申请仍失败。

修复后 RV 提供 64 MiB 的 mmap 窗口，按已使用的地址范围增长内核元数据。私有匿名映射先引用只读零页，首次写入时才分配物理页。fork 共享已驻留的私有页并在写入时分离。内核往用户缓冲区写数据也遵循相同规则。共享匿名页和共享文件保持原有共享语义。LoongArch 使用原有的 16 MiB 固定窗口。

单进程 automatic 测量通过分配后会读写文件。后续七条命令各启动四个工作进程。它们需要两个 System V 共享内存段（8192 字节和 40960 字节），各自以 IPC_PRIVATE 创建并挂载，随后立即 IPC_RMID，工作进程通过 fork 继承。新 RV 路径支持 shmget、shmat、shmctl、shmdt，已标记删除的段由仍然挂载它的进程维持，最后解除挂载后释放。临时改动程序参数会改变这条执行路径。

## 核对原盘与独立探针

历史盘按只读模式挂载，测试文件经过现有 RAM 工作区。吞吐值反映本机模拟环境和工作区读写。请保留每条命令的完成行、判分明细、完整串口、内核和镜像摘要。

```sh
export CARGO_NET_OFFLINE=true
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
python3 scripts/run_disk_suite.py "$INVENTORY" --judge "$JUDGE" \
  --arch rv --libc musl --original-script iozone --rv-user-timeout-ms 240000 \
  --case-timeout 270 --timeout 300 --output "$OUT"
python3 scripts/test-b-rv-vm-shm.py --output "$PROBE_OUT"
```

固定公开判分器 `d1bb3a3c` 从七条吞吐命令提取 4、4、3、3、2、2、2 个有效测量。首条 automatic 单独检查真实命令是否完成。20 项是有输出的测量数，跑分时还应保留每项实际的 kB/s 及判分器的性能分值。独立探针另用合成镜像核验内存与 fork/exec 语义。
