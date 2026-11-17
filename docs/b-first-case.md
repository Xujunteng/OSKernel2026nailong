# B：两周首题计划与 C 读盘接口交接

更新：2026-11-17。依据本次用户明确的新指令：四周安排缩短为两周，功能基础采用 rCore-Tutorial-v3/ch5；当前只在 Windows 上搭建 Ubuntu/WSL 开发环境。本文替代 B 任务中原四周排期的相关部分。仓库其他历史文档里的旧时间表不代表本次要求。

**验收状态：Windows/WSL2 环境已就绪，ch5默认测试和B内嵌用户程序已在本机实跑；比赛盘首题正在集成，尚无本届官方评测成绩。** A/C 分支中的旧实测记录与本机新日志分别保留，详见 docs/b-user-programs.md。

## 1. 先区分三个已知对象

| 对象 | 已知事实 | B 的用途 |
|---|---|---|
| rCore ch5 | 团队功能基础；固定上游 a55bd5598a19cd5878af9bd8211540cff48dd4d1，来源和实际适配见 THIRD_PARTY.md | 复用已有 ELF、Sv39、用户态、进程和 syscall 链路；上游功能不计作本队新实现 |
| /musl/basic_testcode.sh | C 的 154 字节读盘样本，是 shell 脚本 | 验证内核取得的文件字节正确；不是交给 ELF 装载器运行的程序 |
| /musl/basic/write | 根据官方构建规则确定的首题候选路径 | 下一步在同一实际镜像中核验文件，再由 B 加载执行；目前没有本机读到该 ELF 的证据 |

C 的已核实交接分支为 feat/c-rv-ext4，固定提交 881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b，见 [PR #3](https://github.com/Xujunteng/OSKernel2026nailong/pull/3)。这些代码来自旧启动骨架上的读盘工作，不能仅凭该 PR 的读盘成功推定它已经接入 ch5。集成时必须检查双方实际提交和接口。

## 2. 154 字节脚本的内容与恢复证据

用户提供的 C 样本记录：

- 镜像版本：pre-20250615。
- 镜像文件：sdcard-rv.img，无分区表 EXT4。
- 镜像 SHA-256：95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8。
- 样本路径：/musl/basic_testcode.sh。
- 样本长度：154 字节。
- 样本 SHA-256：640d684a236f2c72c5ff26bbe0a3872a508e98fb28faaa8e462edbc2813619f7。

本次没有下载整张镜像或直接读取 C 的本机文件。读取了官方测试仓库 pre-2025 分支固定提交 **8b58dd16d26d30f7c74d48d5832d870d3051b703** 的 scripts/basic/basic_testcode.sh，并按照同提交 Makefile 的规则，将组标记中的 basic 替换为 basic-musl。保留 LF 换行、最后一行末尾换行和 UTF-8 无 BOM 后，实际计算得到长度 154 字节及上述相同 SHA-256。

核对后的内容为：

    ./busybox echo "#### OS COMP TEST GROUP START basic-musl ####"
    cd ./basic
    ./run-all.sh
    cd ..
    ./busybox echo "#### OS COMP TEST GROUP END basic-musl ####"

这说明它是整组测试的 shell 入口。C 的脚本读盘验证与 B 的 ELF 执行验证应分开记录。首个 ELF 可以由内核测试管理代码直接加载；首题阶段不必为了运行这个脚本同时实现 BusyBox、shell 和全部基础测例。

来源：[官方源脚本](https://github.com/oscomp/testsuits-for-oskernel/blob/8b58dd16d26d30f7c74d48d5832d870d3051b703/scripts/basic/basic_testcode.sh)、[镜像构建与标记替换](https://github.com/oscomp/testsuits-for-oskernel/blob/8b58dd16d26d30f7c74d48d5832d870d3051b703/Makefile)。该源码提交的日期/内容不自动证明它就是 pre-20250615 镜像的全部构建来源；本次只对这个脚本完成了精确字节哈希匹配。

## 3. 首题候选：write

官方 Makefile.sub 将 basic 程序复制到目标目录的 basic 子目录；musl 镜像构建的目标目录对应盘内 /musl。basic/user/src/oscomp/run-all.sh 中包含 ./write。因此 **/musl/basic/write** 是有源码布局依据的候选，而不是已经在用户镜像中验证的路径。

运行约定建议先采用：

| 项目 | 初步约定 | 待确认事项 |
|---|---|---|
| ELF 路径 | /musl/basic/write | C 在相同镜像中查找并读出 |
| 参数 | 无额外业务参数；argv[0] 可为 write | 初始化栈与 argv 指针实际正确 |
| 工作目录 | /musl/basic | 当前 write 程序本身不访问相对文件；后续测例需单独核对 |
| 退出码 | 0 | 必须来自真实用户进程退出 |
| 系统调用 | write=64、exit=93 | 仅指该程序自身正常路径；通过 shell 启动另有依赖 |

write.c 先输出测试开始标记，再执行 write(1, 字符串地址, 长度)，断言返回值等于长度，然后输出结束标记并返回。这个测试使用自带的简化用户库，puts 也通过 write 输出。预期程序自身输出：

    ========== START test_write ==========
    Hello operating system contest.
    ========== END test_write ==========

以上是源码定义的**预期结果**，不是本机运行日志。若不经原脚本执行整组，应由测试管理代码按对应规则输出真实的 basic-musl 组边界，组内文字仍由实际用户程序产生；不能用内核打印这些预期文字冒充通过。

来源：[布局规则](https://github.com/oscomp/testsuits-for-oskernel/blob/8b58dd16d26d30f7c74d48d5832d870d3051b703/Makefile.sub)、[run-all.sh](https://github.com/oscomp/testsuits-for-oskernel/blob/8b58dd16d26d30f7c74d48d5832d870d3051b703/basic/user/src/oscomp/run-all.sh)、[write.c](https://github.com/oscomp/testsuits-for-oskernel/blob/8b58dd16d26d30f7c74d48d5832d870d3051b703/basic/user/src/oscomp/write.c)、[输出标记定义](https://github.com/oscomp/testsuits-for-oskernel/blob/8b58dd16d26d30f7c74d48d5832d870d3051b703/basic/user/include/stdio.h)。

## 4. C 的实际接口和适用范围

固定 C 提交的接口是：

    BlockDevice::discover() -> Result<BlockDevice, virtio_blk::Error>
    Ext4::open(&mut disk) -> Result<Ext4<_>, ext4::Error>
    fs.read_file(path: &str, output: &mut [u8])
        -> Result<(u32, usize), ext4::Error>

read_file 成功返回 (inode 编号, 文件长度)，有效文件字节为 output[..length]。接口会跨 4096 字节文件系统块读取整个文件，文件大于调用者缓冲区时返回 BufferTooSmall。**4096 字节只是 C 的样本验证函数中分配的缓冲区容量，不是 read_file 的固定最大文件大小。** ELF 缓冲区应依据实际文件大小和内核内存预算安排，不能把大型数组直接放到小内核栈上。

当前限制：

- VirtIO 只支持 QEMU virt 的 legacy MMIO v1、只读设备、单个同步请求；使用轮询，没有写请求接口。C 的接盘参数带 readonly=on，驱动会拒绝没有只读特性的设备。
- 设备发现只允许初始化一次。先跑样本验证再读 ELF 时要共用设备对象，不能再次调用 discover 并期待成功。
- EXT4 只支持已核实的布局和特性组合：4096 字节块、256 字节 inode、线性目录、普通文件、inode 内深度 0 extent；目录至多 64 块。
- 不支持 HTree、符号链接、稀疏/未初始化 extent、外部 extent 树、需要 journal/orphan 恢复的脏文件系统。一个 154 字节脚本成功，不能证明目标 ELF 的布局也受支持。
- 当前 BlockDevice 到 ReadAt 的适配放在 disk_validation.rs 中，并受 disk-readonly feature 控制。正式供 B 调用时应由 C 将可复用适配放到清楚的模块边界，避免依赖一次性验证入口。

来源：[接口源码](https://github.com/Xujunteng/OSKernel2026nailong/blob/881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b/kernel/src/ext4.rs)、[块驱动](https://github.com/Xujunteng/OSKernel2026nailong/blob/881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b/kernel/src/virtio_blk.rs)、[验证入口](https://github.com/Xujunteng/OSKernel2026nailong/blob/881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b/kernel/src/disk_validation.rs)、[C 验收说明](https://github.com/Xujunteng/OSKernel2026nailong/blob/881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b/docs/rv-readonly.md)。

### 接入 ch5 的 Sv39 前要核对

C 的 DMA 队列、请求头、数据和状态位使用静态内存，描述符直接写入内核指针的数值；原实现假设裸机恒等地址。ch5 开启 Sv39 后必须检查：

1. 内核页表映射实际发现的 VirtIO MMIO 窗口；驱动会扫描 0x10001000 至 0x10008000，不能只映射 UART 就开始扫描。
2. 描述符提供给设备的是物理地址。如果沿用内核 RAM 恒等映射，应以实际页表和链接布局证明这一点；若换成高地址映射，就必须进行虚实地址转换。
3. 静态 DMA 区保持页对齐、在请求完成或超时后仍有效，且页表/内存回收不会破坏它。
4. 单核、轮询和同时只能有一个请求的边界保持明确；暂不把已有代码宣称为支持多核或中断驱动。
5. 用 ch5 内核重新运行 154 字节样本校验，再读 ELF。旧 ch1 分支的日志不能代替这次集成验证。

A 负责平台、映射/异常入口衔接；C 负责块设备及文件接口；B 消费完整文件字节并准备用户进程。具体内存映射修改要与 A/C 的当前代码对齐，避免重复初始化。

## 5. B 需要补齐和验证的程序契约

### ELF 和初始栈

- 核验盘内文件是对应架构的 ELF64，读取入口、program headers 和各 PT_LOAD 段；检查文件范围、地址范围、filesz 不大于 memsz、入口可执行及用户栈不重叠。
- 将文件中的段字节装入用户地址空间，剩余 BSS 清零，按需要设置用户可读/可写/可执行权限；保留 ch5 的用户/内核隔离。
- 检查是否有 PT_INTERP 或动态装载要求。首题优先验证实际的静态可执行文件，不能仅凭 .c 源码就认定盘内文件一定符合。
- 测试程序 RISC-V _start 将 sp 传给 __start_main，后者从栈读取 argc/argv，再执行 exit(main(argc, argv))。至少构造有效的 argc、argv 指针数组及终止项、字符串，满足 16 字节栈对齐；后续兼容完整 libc 时再依据其 ABI 补环境变量与辅助向量。

来源：[程序入口](https://github.com/oscomp/testsuits-for-oskernel/blob/8b58dd16d26d30f7c74d48d5832d870d3051b703/basic/user/lib/arch/riscv/crt.S)、[启动库](https://github.com/oscomp/testsuits-for-oskernel/blob/8b58dd16d26d30f7c74d48d5832d870d3051b703/basic/user/lib/main.c)。

### write 和 exit

- RISC-V：a7 放调用号，a0/a1/a2 放 fd/地址/长度，通过 ecall 进入内核，a0 接收返回值。
- write(1, buf, len) 应从用户地址空间读取恰好 len 字节，输出后返回实际写入长度。ch5 的教学 UTF-8 输出和错误处理不应被描述成完整 Linux write 兼容。
- 正常返回的系统调用要跳过当前 ecall 并恢复用户现场；exit 不返回原程序，应保留退出码并交给父进程或测试管理器。
- 先用内嵌 B 小程序验证输出、写入返回值和非零退出码，再用 C 的实际文件字节替换程序来源。两种实验分别保留日志。
- 最后一题结束后交由 A 的关机路径结束 QEMU；单个进程退出与整机关闭不是同一个操作。

## 6. B 的两周安排

| 时间 | B 工作 | 验收证据 |
|---|---|---|
| 第 1 周 11/16–11/22，前半段 | 复现 ch5；运行内嵌小程序；与 C 核对 /musl/basic/write 候选的盘内存在性、ELF 属性、参数和预期输出 | 提交号、工具版本、真实用户态输出、write 返回值和退出码；目标 ELF 的大小/哈希/header |
| 第 1 周后半段 | 接入 C 的完整文件读取结果，准备初始用户栈，在 RISC-V 加载运行首题；保留内嵌实验作回归 | ch5 下样本长度/哈希通过；从盘获得的 ELF 经实际用户执行输出测试标记并 exit(0) |
| 第 2 周 11/23–11/29 | 与 A 衔接 LoongArch 用户态/异常返回，与 C 接入对应架构镜像，运行同一基础题；自动按顺序运行、输出结果、正常结束 | 同一集成提交分别记录 RV/LA 的实际能力和结果；两架构日志、命令、已知限制、队友干净复跑 |

两周是团队目标，不是已完成承诺。LoongArch 当前启动探路不能等同于支持 ch5 用户程序。若遇到依赖阻塞，应记录具体的缺失接口、错误和负责模块；不以改日志或跳过关键步骤替代验收。

## 7. 与评分对应的材料清单

以下权重来自用户本次提供的区域赛截图：代码通过率 40%，文档 20%，文档和代码注释的工程规范 20%，AI 工具说明 10%，演示视频 10%。这是材料规划依据，不是预估得分；正式得分只能由赛事评测给出。

- **代码与测试：** B 的用户程序、必要适配、真实回归日志和失败边界；仓库地址、提交号、复现命令；官方平台实际运行记录与有效成绩。截图要求自动测试平台有完整功能/性能测试记录，不能用本地启动成功代替。
- **设计分析：** 画清 ELF 来源、装载、用户栈、trap、syscall、退出和测试串行执行路径；记录一次实际问题、假设、验证和修复；区分上游 ch5、A/C 提供部分和 B 的新增部分。
- **工程与注释：** 输入输出和错误约定、地址/权限/DMA假设、接口边界、工具与依赖锁定、Docker 构建说明、源码来源与许可证；未运行的配置明确标注待验收。
- **AI 工具说明：** 填写实际使用工具名称与可核实版本/型号、用途、关键提示词或交互方式、哪些内容由人核对、谁实际运行。界面未提供精确版本时写“界面未提供”，不得编造。
- **演示视频：** 展示固定提交、实际命令、内嵌实验、盘内首题和退出/关机；记录失败或当前缺口。按用户截图，最终视频上传百度网盘并把分享链接放 README；实际上传、共享权限和团队提交由后续明确执行，本文不代表已上传。

## 8. 当前结论与接下来的证据

已经完成：C 接口/限制源码核对；154 字节脚本内容恢复并精确哈希匹配；write 首题候选路径与需求分析。

已完成本机 Rust/QEMU 环境和 B 实验实际运行；尚未完成：实际镜像中的 write 文件核验、ch5 与 C 的分页/读盘集成、从盘执行首题、LoongArch 用户程序、队友复跑、官方得分和视频提交。后续每完成一项，应追加真实提交与日志位置；不要把本文预期输出复制为运行证据。
