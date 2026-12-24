# 成员 B　用户程序与 Linux 兼容

2026 年全国大学生计算机系统能力大赛　操作系统设计赛<br>
中西部与华南区域赛　OS 内核实现赛道

最后的奶龙队　成员 B　　2026 年 12 月 24 日　　主线 [4e480d20](https://github.com/Xujunteng/OSKernel2026nailong/tree/4e480d203e455994ef8112fdb009ee239e063c4c)

父进程写入 7。子进程把它改成 42，父进程读到的仍是 7。换成同一进程的线程加 5，主线程却读到了 12。区别在于它们是否共享地址空间。

我用同一份程序，在 RISC-V 64（RV64）和 LoongArch 64（LA64）上核对从装载到退出的行为。两端共享接口约定，各自处理页表、陷入和返回。

**表 B-1　两端使用相同的可观察结果验证接口**

| 观察对象 | 内核负责的约定 | 演示中的证据 |
| --- | --- | --- |
| 动态装载 | 保留主程序入口，先运行解释器。 | 比对 ELF 入口与串口地址。 |
| 进程和线程 | 区分私有内存与线程共享内存，按身份回收。 | 子进程退出码 23，父进程读到 7，线程修改后读到 12。 |
| 信号与网络 | 延迟投递被屏蔽的信号，保留未被消费的字节。 | 解除屏蔽后处理 1 次。窥读 PI 后仍能取回 PING。 |

两端各记录 10 条事件，主进程均退出 0。第 6 节对照录像与主线，第 7 节分析团队正式成绩。

**目录**

- [1　从 ELF 到运行库入口](#part1)
- [2　系统调用、进程创建与回收](#part2)
- [3　线程共享与私有内存](#part3)
- [4　信号投递与等待计时](#part4)
- [5　本机 TCP 与 UDP 通信](#part5)
- [6　双架构演示与验证结果](#part6)
- [7　正式评测与结果分析](#part7)
- [8　AI 工具使用与核验](#part8)
- [9　实现来源、协作与复现](#part9)

<a id="part1"></a>

## 1　从 ELF 到运行库入口

文件存在，执行时却报 `not found`。排查这类问题时，我先读可执行文件（ELF）的程序头。动态程序还要打开 `PT_INTERP` 指定的解释器。主文件和解释器只要有一个无法装载，应用就没有机会运行自己的第一条指令。

### 为什么 RV64 的 82 个程序启动失败

12 月 7 日的正式记录中，RV64 musl 的 LTP 脚本执行到 110 个目标，其中 84 个以 127 退出。逐个对照历史盘，发现其中 82 个 ELF 请求硬浮点解释器 `/lib/ld-musl-riscv64.so.1`。盘内现有库使用软浮点调用约定，默认构建又漏启了匹配的解释器。

我用同一份内核源码、历史盘副本和 QEMU 9.2.1 运行 `abort01`，只切换 `rv-musl-lp64d`。关闭时退出 127，开启后出现两条 TPASS，退出 0。随后将这个特性接入默认构建。

**表 B-2　[PR #51](https://github.com/Xujunteng/OSKernel2026nailong/pull/51) 的本地历史盘对照，整组时限均为 120 秒**

| RV64 musl LTP | 修复前 | 修复后 | 如何解释 |
| --- | --- | --- | --- |
| 脚本轮到的目标数 | 110 | 107 | 分母变化，不能直接算通过率。 |
| 退出码为 127 的目标数 | 84 | 2 | 剩余两个脚本要求盘上缺失的 Bash。 |
| 判分器计入的通过断言数 | 0 | 32 | 82 个程序启动并不代表 82 个通过。 |

### 解释器和主程序有两个不同的入口

两端共用 ELF 检查和初始栈布局。内核先检查目标架构、装载段范围和解释器，再把参数、环境与辅助向量放到用户栈。解释器取得控制权后完成符号解析、重定位和线程局部存储初始化。

本次 RV64 样本中，解释器基址为 `0x16000`，它的 ELF 入口偏移为 `0x4fe84`。相加得到 `0x65e84`，与串口记录的首次用户入口一致。辅助向量中的 `AT_ENTRY` 仍为主程序的 `0x10c00`。

![图 B-1　RV64 的控制权转移。地址取自演示程序和内核串口。](figures/elf.png)

*图 B-1　RV64 的控制权转移。地址取自演示程序和内核串口。*

源码　[ELF 校验与初始栈](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/mm/linux_elf.rs#L188-L218)、[RV64 装载](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/mm/memory_set.rs#L580-L618)、[LA64 装载](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la_user_elf.rs#L238-L270)。解释器由预编译改为从固定源码离线构建。

<a id="part2"></a>

## 2　系统调用、进程创建与回收

用户程序依照 Linux 应用二进制接口（ABI）请求内核服务。RV64 的磁盘程序由 `linux_syscall` 分派调用号和六个参数，LA64 在进程执行循环中分派。两端共用参数解析逻辑，分别检查用户地址并写回结果。

### 先把输入从旧地址空间取完

执行 `execve` 时，文件名、参数向量和环境向量都在旧地址空间里。过早换掉页表，剩余指针就失去了含义。[ExecInput::capture_call](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/common/linux_exec.rs#L236-L295) 逐项读取指针和以零结尾的字符串，只对路径要求 UTF-8，保留参数及环境的原始字节。

**表 B-3　装载入口的检查顺序与错误返回**

| 输入或状态 | 接口结果 | 对应处理 |
| --- | --- | --- |
| 用户指针不可读 | EFAULT（14） | 停止复制，不把未读完的字符串交给新映像。 |
| 参数或环境超限 | E2BIG（7） | 两组向量合计最多 32 项。路径与全部字符串共用 4,096 字节。 |
| 路径指向缺失文件 | ENOENT（2） | 向旧程序返回错误，原程序仍能继续调用 execve。 |
| 新映像准备完成 | 从新入口开始 | 安装新映像和栈，按执行时关闭标志更新文件表。 |

### 同一个子进程的两次执行请求

子进程先改写私有页，再执行一个缺失的文件。原程序读回 42，记录错误码 2。第二次执行 `/child`，新映像核对参数 `resume` 和环境项 `B_STAGE=exec`，以 23 退出。

![图 B-2　父子进程的等待关系。子进程替换程序后仍是 PID 3。](figures/exec.png)

*图 B-2　父子进程的等待关系。子进程替换程序后仍是 PID 3。*

回收时，父进程比较 `waitpid` 的返回值与创建时取得的 PID，再检查完整状态字 `23 << 8`。在两端的 wait4 路径中，状态字写回先于回收。若地址无效，父进程还有机会重试。这个顺序只针对状态字，不能据此推断所有附加输出都先写后收。

源码　[RV64 系统调用](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/syscall/mod.rs#L50-L63)、[映像替换](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite.rs#L72-L145)、[LA64 执行入口](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la_suite_process.rs#L660-L742)、[RV64 等待](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/wait.rs#L63-L122)、[LA64 等待](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la_suite_wait.rs#L89-L130)。RV64 仅允许线程组长替换映像。

<a id="part3"></a>

## 3　线程共享与私有内存

创建任务时要分别回答三个问题。它是否共享地址空间，是否属于同一线程组，文件描述符表是否共享。把三者绑在一个判断上，会让本应独立的进程错误地共享资源。

### 同一个虚拟地址的两次写入

RV64 的 [clone_process](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/process.rs#L14-L158) 检查 `CLONE_VM`、`CLONE_SIGHAND` 和 `CLONE_THREAD` 等标志，单独检查文件表共享。LA64 在自己的任务槽中保存执行上下文和组信息。线程共享进程地址空间，仍分别保存寄存器、线程局部存储指针和信号掩码。

**表 B-4　演示程序对同一块匿名内存的观察**

| 操作 | 进程或线程读取的值 | 验证的语义 |
| --- | --- | --- |
| mmap 后写入 | 新页初读为 0，父进程写入 7。 | 应用可见的匿名页初值为零。 |
| fork 后改写 | 子进程读到 7，写入 42。父进程等待后仍读到 7。 | 私有写入相互隔离。单凭结果无法区分预先复制和写时复制。 |
| pthread_join 后 | 线程在原值上加 5，主线程读到 12，返回指针也相同。 | 线程切实修改了同一地址空间。 |

线程退出时，若登记了清零地址，RV64 先清除用户态线程编号，再唤醒对应的 futex 等待者。这个同步过程与父进程回收子进程分开处理。

### 首次写入触发缺页后，原指令要重试

RV64 只为符合条件的私有零页走快速处理。分配并更新映射后，`RETRY_STORE = 3` 让汇编刷新该地址的翻译，保留原程序计数器。若误走普通系统调用返回路径，程序计数器会前进 4 字节，刚才的写入就会丢失。

LA64 在单次驻留执行中最多就地处理 32 次符合条件的数据缺页。修复后使旧的硬件地址翻译失效，并在后续内联系统调用前作废已缓存的翻译。共享映射、权限错误等仍由常规路径处理。

### 线程栈预留为什么会失败

早期 RV64 的高地址区只容纳 64 段，带保护页的线程栈常被拆成两段。有些运行库还省略了 MAP_STACK。[PR #124](https://github.com/Xujunteng/OSKernel2026nailong/pull/124) 将段数上限提高到 320，优先在高区安放符合条件的大块私有匿名保护区，给普通分配保留低区空洞。代价是每个独立地址空间约多用 3 KiB 元数据。

历史探针同时保留 8 个 64 MiB 区域，再建立 144 个带保护页的栈，最后申请 40 MiB 可写映射。修改前 RV64 失败，修改后两端均通过。

源码　[RV64 零页判断](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/mm/page_table/private.rs#L277-L282)、[缺页分支](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/trap/resident.rs#L201-L213)、[汇编返回](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/trap/trap.S#L158-L173)、[LA64 重试](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la/trap.rs#L239-L271)、[线程退出](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/threads.rs#L15-L30)。另见 [PR #132](https://github.com/Xujunteng/OSKernel2026nailong/pull/132)。

<a id="part4"></a>

## 4　信号投递与等待计时

线程没有立即响应，可能是因为信号仍被屏蔽，也可能是等待期限尚未到达。调试时我先核对掩码和待决信号，再核对等待操作选用的时钟，避免把延迟投递误判成计时异常。

### 屏蔽期间收到的信号去了哪里

两个架构都先读取新掩码，按请求写回旧掩码后才更新线程状态。这一顺序允许调用者用同一个缓冲区传入和取回掩码，也让写回失败时保留原来的屏蔽状态。两端都要求信号集长度为 8 字节。RV64 还会在同一次调用内复用已检查的用户地址。

演示程序只让处理函数增加计数。主线程屏蔽 `SIGUSR1`，再用 `raise` 发送一次，计数仍为 0。恢复旧掩码后，计数变为 1。这个顺序同时排除了提前执行和解除屏蔽后丢失信号两种情况。

### 一次等待使用哪一种时间

普通 `FUTEX_WAIT` 接收相对时长。带掩码的 `FUTEX_WAIT_BITSET` 接收绝对截止时间，默认使用单调时钟，显式指定后可用实时时钟。唤醒时要匹配同一个 futex 键，且唤醒掩码与等待掩码须有交集。若把相对时长误当绝对时间，线程可能一入队就超时。

### LA64 为什么会把短操作记成零秒

A 定位到 LS7A 启动校时环节，我在 [PR #135](https://github.com/Xujunteng/OSKernel2026nailong/pull/135) 中修订等待条件。旧实现轮询 800 万次等待日历跨秒。在指令时钟下，轮询次数可能先耗尽，时间戳便只剩整秒。

新实现用 RDTIME 控制最长两秒的等待，并限制单次等待读数推进的次数。只有日历跨秒且 32,768 Hz 计数器确实推进才计算相位。UTC 仍由 LS7A 提供，异常时保留整秒回退。

**表 B-5　LA64 历史时钟探针，各 3 轮，每轮 512 次采样**

| 版本 | 报告的时钟分辨率 | 指令时钟下的观察 |
| --- | --- | --- |
| 旧版 99018475 | 1 秒 | 3 轮均未观察到亚秒推进。 |
| 修订版 39162033 | 30,518 纳秒 | 3 轮均有推进，无倒退。 |

两版在默认时钟下均报告 30,518 纳秒。该值描述时钟分辨率，不能当作每次调用的耗时。

源码　[RV64 掩码](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/child_signal.rs#L25-L64)、[LA64 掩码](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la_signals.rs#L344-L376)、[futex 等待](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/task/disk_suite/futex.rs#L21-L77)、[LS7A 校时](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/kernel/src/la/rtc.rs#L119-L168)。校时探针取自历史记录，本次演示未重测。

<a id="part5"></a>

## 5　本机 TCP 与 UDP 通信

我把回环优化限制在已经确认的本机连接。建连、关闭和外部设备仍由原协议栈处理。即使两端同处一台虚拟机，应用仍可能遇到部分读写、缓冲区已满和对端只关闭一个方向的情况。

### 一条连接如何进入本机队列

服务端接受连接后，`pair_after_accept` 检查两端都处于已建立状态，并核对本地与远端地址是否相互对应。它保存连接标识 SocketId。描述符数字和数组下标都可能复用，单独用它们寻找对端可能把数据交给后来的连接。

发送时，只有协议栈的本端发送队列和对端接收队列都为空，才尝试写入对端的有界接收队列。环形缓冲区可能跨越末端，写入的所有片段复制成功后才推进写指针。读取只按已复制的字节数推进，窥读保留队首。

![图 B-3　同一条 TCP 流中，前两次接收均保留四个字节。](figures/tcp.png)

*图 B-3　同一条 TCP 流中，前两次接收均保留四个字节。*

**表 B-6　同一条 TCP 连接的四次观察，两端结果一致**

| 操作 | 实际返回 | 能说明什么 |
| --- | --- | --- |
| 发送 PING 后窥读 | MSG_PEEK 得到 PI。 | 最前面两个字节可以查看。 |
| 请求一次读满 | MSG_WAITALL 返回 −1，errno 为 95。 | 当前接收接口拒绝此标志。拒绝发生在出队之前。 |
| 改用普通 recv | 每次最多读 2 字节，拼回 PING。 | 窥读和失败的调用均未消费原来的数据。 |
| 客户端关闭写端 | 服务端读到 EOF，反向发送 OK 成功。 | 一个方向结束后，反向仍可传递数据。 |

### UDP 要保留每个报文的边界

客户端依次发送 A 和 BC。接收方用足够大的缓冲区读取两次，分别得到 1 字节和 2 字节。内核按报文入队，同时限制总字节和包数。即使发送空报文，队列也不能无限增长。

默认接收额度为 131,014 字节，单包上限为 65,507 字节，每个接收队列最多 64 包。排队与可复用载荷合计受架构预算限制，RV64 为 2 MiB，LA64 为 512 KiB。

源码　[接收标志检查](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/disk/vfs/rv_socket.rs#L166-L183)、[连接配对与收发](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/ipv4/tcp/local.rs#L49-L251)、[UDP 默认额度](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/ipv4.rs#L34-L39)、[UDP 入队](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/os/src/ipv4/udp_rx.rs#L129-L170)。变更见 [PR #128](https://github.com/Xujunteng/OSKernel2026nailong/pull/128) 和 [PR #133](https://github.com/Xujunteng/OSKernel2026nailong/pull/133)。

<a id="part6"></a>

## 6　双架构演示与验证结果

2026 年 12 月 23 日，我用主线 [8057545c](https://github.com/Xujunteng/OSKernel2026nailong/tree/8057545c0fd03976a8bea736114dab5a93b81887) 已构建的两个内核运行同一份 C 演示程序。脚本分别链接匹配的 musl，制作两个独立的 16 MiB 只读 EXT4 演示盘。QEMU 9.2.1 采用单核、1 GiB 内存和关闭网卡的配置。

原录像编号 2e69b6fa。内核使用 nightly-2025-05-20。RV64 固件横幅为 OpenSBI 1.5.1，LA64 直接启动。演示的时钟选项为下列两项。

~~~text
-icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm
~~~

**表 B-7　动态 musl 的用户态入口和退出记录**

| 核对项 | RV64 | LA64 |
| --- | --- | --- |
| 演示程序编译器 | GCC 11.4.0 | GCC 13.3.0 |
| 主程序 AT_ENTRY | 0x10c00 | 0x120000d00 |
| 解释器基址 AT_BASE | 0x16000 | 0x120010000 |
| 首次进入用户态的地址 | 0x65e84 | 0x12007f31c |
| 父进程收回的子进程 | PID 3，退出 23 | PID 3，退出 23 |
| 主进程退出码与事件数 | 0 / 10 条 | 0 / 10 条 |

### 为什么要同时检查内核和应用

每次运行都有独立编号。宿主从 ELF 读取真实入口，从串口核对父子进程身份、每条事件的顺序与内容，最后检查内核回收、脚本退出和模拟器返回码。只出现开机信息、成功字样或进程退出码 0 都不足以通过。

在原始记录的内存副本上，两端各构造 18 种异常，包括缺行、顺序颠倒、错误 PID 和非零退出。校验器拒绝全部 36 份异常副本。原始串口保留在演示包的 `demo/sample/rv.log` 和 `la.log`。

### 验证范围

串口里的 `first enosys 283` 说明两端都未实现 `membarrier`。LA64 在结束时另有无活动计时器的模拟器提示。此次演示只验证所列的 musl 行为，不覆盖 glibc、外部网卡、完整测试盘或平台得分。

在原演示包根目录执行 `python3 -B demo/run.py --replay` 可核对录像留样。12 月 24 日，我在两个空构建目录分别执行 `make -j1 official-rv official-la`。主线 4e480d20 与注释版 1810fb05 在两架构上各产生 10 条事件，结果与表 B-7 一致。运行编号见 [b-user-evidence.md](b-user-evidence.md)。

<a id="part7"></a>

## 7　正式评测与结果分析

希冀平台显示，最后的奶龙队在 2026 年 12 月 24 日 01:24:19 提交，09:57:34 开始，12:00:44 完成。本次内核实现赛道的团队总分为 **2754.1138 分**。时间均为北京时间。

从该次记录下载的源码包指向 [GitLab 96f90188](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/commit/96f90188742b5d6d69cd756f2d43d25dc1f91f03)。除 Git 元数据外，包内全部 1,838 个文件与 [e295f004](https://github.com/Xujunteng/OSKernel2026nailong/tree/e295f0049c99185356e8bb6b9f0e39d308a24db8) 的跟踪文件逐一比对，路径、内容和可执行标记均一致。本次评测对应 #148，成绩不包含第 6 节主线后来合入的 #149 至 #151。

**表 B-8　12 月 24 日正式评测的三个性能组，单位为分**

| 测试组 | LA glibc | RV glibc | LA musl | RV musl | 合计 |
| --- | --- | --- | --- | --- | --- |
| libcbench | 38.7628 | 38.4733 | 34.9276 | 34.0846 | 146.2482 |
| netperf | 9.4708 | 9.6264 | 9.4629 | 9.6286 | 38.1887 |
| iperf | 10.9131 | 11.0764 | 10.9039 | 11.0745 | 43.9678 |
| 三组合计 | 59.1466 | 59.1760 | 55.2944 | 54.7877 | 228.4047 |

LA、RV 分别代表 LA64 和 RV64。各行各列均从平台原值独立舍入。三组合计已计入平台总分，不能额外累加，也不能分摊为个人得分。

### 怎样读这份成绩

基础四组由 basic 408、busybox 216、libctest 434 和 lua 36 组成，共 1094 分。六个性能组合计 660.1138 分。LTP 在明细表的原始数是 30,080，按本轮总分扣除前两部分，实际计入约 1000 分。

按两架构的正式串口复算，这三个性能组的 152 个子项均有正分。libcbench 的 108 项中有 49 项恰得 1 分，netperf 的 20 项和 iperf 的 24 项均高于 1 分。两份串口均在约 1 MiB 处截断，LTP 原始数以平台明细为准。

### 总分提高了 123.0038 分，怎样区分代码和环境的影响

我用同一历史盘交叉运行 [8057545c](https://github.com/Xujunteng/OSKernel2026nailong/tree/8057545c0fd03976a8bea736114dab5a93b81887) 与 [e295f004](https://github.com/Xujunteng/OSKernel2026nailong/tree/e295f0049c99185356e8bb6b9f0e39d308a24db8) 两个版本。12 月 23 日团队成绩为 2631.1100 分。按 24 日正式串口的 shift=1 运行，换代码后，六个性能组的合计分中位数提高 9.13 分。固定新版代码，把 shift 从 3 改为 1，中位数增加 101.09 分。各条件均测三轮。两项都是本地对照，不能把总分涨幅全归给代码。

依据　[希冀本队评测记录](https://course.educg.net/pages/contest/contest_submit.jsp?contestID=z0ZUSt-KKQQ&my=false&contestCID=0#contestSubAn)及两架构正式串口。对照使用 QEMU 9.2.1，单核、1 GiB。验证记录附有两种参数下的完整对照表。

<a id="part8"></a>

## 8　AI 工具使用与核验

我使用 OpenAI Codex 辅助阅读源码、分析日志、实现局部修改和整理演示。使用环境为 Windows、WSL 2 和 Ubuntu 24.04。交互内容按任务归纳，省略私人对话、账号信息和机器路径。

**表 B-9　成员 B 的工具与版本记录**

| 记录日期 | 客户端或命令行版本 | 模型与依据 |
| --- | --- | --- |
| 12 月 13 日 | Codex 0.177.4 | 项目会话元数据记录 gpt-6.3-astra。 |
| 12 月 16 至 18 日 | Codex 0.178.0-alpha.5 | 项目会话元数据记录 gpt-6.3-astra。 |
| 12 月 18、20 日 | Codex 0.179.0-alpha.5.1 | 项目会话元数据记录 gpt-6.3-astra。 |
| 12 月 23 日 | Codex 桌面端 26.1215.9514.0，随附 CLI 0.179.0 | 本次使用 Codex（GPT-6 系列）。客户端版本据应用包与命令行核验，未指定模型小版本。 |
| 12 月 24 日 | Codex 桌面端 26.1218.6710.0，随附 CLI 0.180.0-alpha.5.1 | Codex（GPT-6 系列）。对照主线修订文档，逐项复核引用、注释差异和双架构演示。 |

### 开发时如何提问，怎样决定是否采用

处理线程问题时，我要求工具把创建次数、返回码和执行时间分别列出，再沿着线程栈与匿名映射追查失败点。若旧版在创建时就返回 EAGAIN，完成工作量随之减少。这样的较短耗时不能作为性能优势。[PR #132](https://github.com/Xujunteng/OSKernel2026nailong/pull/132) 的独立计数内核与用于计时的内核分开记录。

处理网络问题时，我要求工具按连接建立、首次收发、阻塞和关闭的顺序检查调用路径，并说明什么时候必须回到原协议栈。核验时将本机队列与 [PR #133](https://github.com/Xujunteng/OSKernel2026nailong/pull/133) 的半关闭、复位、队列压力和重连记录对照，分别检查返回值及收到的字节。

### 本次文档与演示的取舍

我提供了技术方案和团队分工，要求按提交区分平台成绩与本地验证。工具编写的第一版演示假定 `MSG_WAITALL` 能读满 4 个字节。实际调用在两端均返回 −1，`errno` 为 95。核对接收标志后，演示保留这次错误，再检查普通读取能否取回完整数据。

自动检查覆盖事件顺序、错误码和退出路径。人工复核时可对照 `guest.c` 的接收断言、表 B-6 的四次观测和串口第 07、08 条事件，再检查文档与字幕是否准确保留失败原因。

<a id="part9"></a>

## 9　实现来源、协作与复现

RV64 沿用 rCore-Tutorial-v3/ch5 的程序链路，LA64 使用团队单独实现的用户态入口和分页接口。我的工作集中在装载、系统调用、进程线程、信号、运行库和套接字对应用可见的行为。

**表 B-10　直接复用的组件与适配范围**

| 组件 | 固定版本与许可 | 复用和改动 |
| --- | --- | --- |
| [rCore 教学内核](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/tools/rcore-ch5-source.json) | ch5，a55bd5598a19，GPL-3.0-only | RV64 沿用页表、陷入和进程骨架，扩展盘内程序装载与 Linux 接口。固定清单保留原文件标识。 |
| [musl（RV64）](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/third_party/musl-rv64/COPYRIGHT) | b76f37fd5625，MIT | 离线构建硬浮点解释器，应用参数检查、消息接口等补丁。 |
| [musl（LA64）](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/third_party/la-musl/COPYRIGHT) | 1.2.5，MIT | 离线构建匹配解释器，保留线程、消息和主程序重定位补丁。 |
| [smoltcp](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/vendor/smoltcp/Cargo.toml) | 0.12.0，0BSD | 沿用 IPv4、TCP、UDP 及环形缓冲接口，团队实现本机配对、接收预算和等待。 |

完整版本、其他依赖和许可保留在 [THIRD_PARTY.md](https://github.com/Xujunteng/OSKernel2026nailong/blob/1810fb05fc39d659c704aa86986ed1e45cd9e7bb/THIRD_PARTY.md)、锁文件及各组件的版权文件中。Linux 接口资料用于核对行为。cips-1 的页表失效与本机数据传递、SapientOS 的时钟设计用于思路对照，具体参考记录和改动范围见仓库来源清单。

### 协作与可复查的改动

A 提供平台启动、陷入、调度与设备支持，C 提供比赛盘和虚拟文件系统（VFS）。B 在这些接口上接入用户程序。校时一项沿用 A 的定位，B 实现带上界的等待并补充回归。联合版本的整机成绩属于团队。

线程栈见 [PR #124](https://github.com/Xujunteng/OSKernel2026nailong/pull/124)，小块 I/O、线程与匿名内存见 [PR #127](https://github.com/Xujunteng/OSKernel2026nailong/pull/127)、[PR #132](https://github.com/Xujunteng/OSKernel2026nailong/pull/132)，本机通信见 [PR #128](https://github.com/Xujunteng/OSKernel2026nailong/pull/128)、[PR #133](https://github.com/Xujunteng/OSKernel2026nailong/pull/133)。演示程序和脚本为团队新增辅助材料，按 GPL-3.0-only 提供，未替换比赛盘上的任何文件。

原录像使用 GitHub 提交 [8057545c](https://github.com/Xujunteng/OSKernel2026nailong/tree/8057545c0fd03976a8bea736114dab5a93b81887)。正文源码链接固定到 [1810fb05](https://github.com/Xujunteng/OSKernel2026nailong/tree/1810fb05fc39d659c704aa86986ed1e45cd9e7bb)，较主线 4e480d20 仅增加普通中文注释。演示包内的 rv.json、la.json 保存原录像的内核与解释器摘要。

编写依据　《2026 年全国大学生计算机系统能力大赛操作系统设计赛中西部与华南区域赛技术方案》2026 年 10 月 10 日版，第 2.1、3.1.1、3.2 节。
