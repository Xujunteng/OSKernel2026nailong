# B：第一周 RISC-V 首题与两周交接

更新：2026-11-17。Windows/WSL2 本机已完成内嵌用户实验，并将 C 的只读磁盘模块接入实际 rCore ch5，运行同版历史镜像中的首个 write 程序。**这是本地首题验证，不是 2026 官方平台成绩，也不是全部 basic 测例通过。**

## 复跑

在 Ubuntu 终端、B 分支仓库根目录运行：

```sh
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
make smoke-b
make smoke-firstcase SD_IMAGE="$HOME/images/pre-20250615/sdcard-rv.img"
make smoke smoke-la FEATURES= CH5_INIT_APP=forkexec
```

内核在调用 ELF 装载器前对实读的同一段字节计算 SHA-256，并在串口报告路径、长度和摘要。宿主从 tools/firstcase-fixture.json 的 program 项读取期望值，三项须完全一致。通过时 result.json 的 elf_bytes 和 elf_sha256 记录串口实测值。

首题日志、机器可读结果和内核读出的脚本分别保存为 build/firstcase/serial.log、result.json、kernel-basic_testcode.sh。监督器先核对整张镜像 SHA-256，再挂为只读；从串口重建脚本字节、核对154字节及SHA-256，要求真实用户输出和唯一退出码0，拒绝超时、panic、缺失/重复/乱序输出。

默认 make all 仍构建教学 forkexec 入口和 LA 启动探路；磁盘首题是显式 disk-firstcase 配置。正式评测入口/接盘参数尚须 A/C 结合本届平台集成，不能直接把当前默认教学输出当作比赛成绩。

## 真实镜像和程序

固定输入来自 [pre-20250615 官方历史发行页](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615)，与 C 样本完全相同。文件不提交到源码仓库。完整下载地址、大小、哈希和 ELF 信息已记入 tools/firstcase-fixture.json。

| 对象 | 实测结果 |
|---|---|
| sdcard-rv.img.xz | 284247048 字节；SHA-256 2b59aee4d26681b2d78a8faa615ac216f723a8ea157544e7867bbc8c77aac087 |
| sdcard-rv.img | 4294967296 字节；SHA-256 95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8 |
| /musl/basic_testcode.sh | 154 字节；SHA-256 640d684a236f2c72c5ff26bbe0a3872a508e98fb28faaa8e462edbc2813619f7 |
| /musl/basic/write | 57152 字节；SHA-256 aa0a6577d698fe1e3fa361f19d5f4abf0e944cb639e3cda3f4da380352883fb9 |
| 用户入口与栈 | entry=0x1000；sp=0x5ef0；argc=1；argv[0]=/musl/basic/write |
| 结束 | 程序真实 exit(0)，PID1关机；原盘只读，内容不替换 |

154字节文件是 shell 脚本，不能送入 ELF 装载器。它包含 basic-musl 组边界和 ./basic/run-all.sh。首题实验直接启动盘内 ELF，不运行 BusyBox，也未实现完整 shell。

## 一次实际发现与修复

源码分析曾建议优先支持静态 ET_EXEC；实际从原盘提取文件后，readelf 发现 write 是 ET_DYN，并声明 /lib/ld-linux-riscv64-lp64d.so.1。初版装载器实际拒绝了它，失败日志保留为 build/b-firstcase-initial.log。

进一步核对动态表、符号表和反汇编：没有 DT_NEEDED、导入符号、重定位、TLS 或初始化函数。程序的 _start 读取初始栈，直接调用本地代码，最后执行 write(64) 和 exit(93)。因此新增**受限自包含 PIE**模式：

- 保留原有 ET_EXEC 校验；ET_DYN 必须通过单独的解释器标记、动态表白名单、空动态字符串表和完整动态符号检查。
- 任何外部依赖、重定位、初始化器、TLS或不支持的元数据均拒绝；不只是跳过 PT_INTERP。
- 装载偏移固定为0，保持文件中已有地址值；此历史样本确实包含用户零页和RWE段。本模式不提供ASLR、通用W^X或完整Linux动态链接能力。
- 保持原镜像与原ELF字节，不重新编译一个替代 write，也不由内核伪造测试文本。

## 执行链路和分工

```text
A 的 ch5 启动/分页
  → C 的 VirtIO 只读块设备 → EXT4 完整文件读取
  → B 的 ELF 校验/段装载/BSS清零/初始栈
  → 用户态 _start → write ecall → ch5 trap/sys_write → 返回用户态
  → 用户态 exit ecall → PID1退出 → A 的关机路径
```

C 代码固定来源为 [881fa4f](https://github.com/Xujunteng/OSKernel2026nailong/tree/881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b)。桥接新增 os/src/disk/mod.rs，将原块驱动和EXT4模块移入 ch5，映射全部8个VirtIO MMIO窗口。A 的功能基线固定为243e9e7，rCore上游为a55bd55；完整来源见 THIRD_PARTY.md。复用的进程/syscall机制不算B重新实现。

当前接口：

```rust
disk::init() -> Result<(), disk::Error>
disk::validate_sample() -> Result<(), disk::Error>
disk::read_file(path: &str, output: &mut [u8]) -> Result<usize, disk::Error>
```

仅在 mm::init 后、调度和中断开启前的单核启动阶段调用，使用64KiB启动栈。DMA静态区位于恒等映射RAM。设备只初始化一次；失败时忽略输出缓冲区，容量不足明确报错。ELF输入上限1MiB、用户映射上限16MiB，段和入口范围先检查再分配；初始栈写入argc/argv、空env和有限auxv，保持16字节对齐。教学ELF装载流程保持原行为。

## 已验证及明确限制

- 内嵌 hello_b 两次write检查返回长度；hello_b退出0、exit_b退出7；父程序串行waitpid并检查真实退出码。
- 默认RV forkexec和LA启动、ch5原版教学测试均实际通过。
- ELF解析/初始栈主机单测和日志反例测试通过；另有独立用户态栈探针，实际检查argc、argv字符串、终止项和栈对齐。合成盘/探针与真实历史镜像结果分别记录。
- 真实 ch5 在分页后读到脚本和 write，用户程序输出 START test_write、Hello operating system contest.、END test_write，退出0并关机。

限制：VirtIO legacy MMIO v1、readonly、单核轮询；EXT4为C的受限只读子集（4KiB块、256字节inode、线性目录、深度0 extent等）；无完整VFS/动态链接器，未知ELF和文件系统布局拒绝。首题只启动一个PID1，不是自动扫描和串行执行整组赛题。LA仍只启动，尚未移植用户态链路。当前镜像是历史样本，本届正式镜像/参数与平台有效成绩尚需确认。

## 两周交接

| 时间 | B | A/C协作 |
|---|---|---|
| 第一周11/16–11/22 | 小程序、真实RV首题和复现文档已形成可review实现；自己读懂系统调用链，队友从相同提交复跑 | A审映射/启动/关机及ch5合并；C审只读桥接/完整文件读取和镜像一致性 |
| 第二周11/23–11/29 | 接LA用户态与同一首题，扩展真实测例串行运行和结果输出 | A接LA分页/trap上下文；C接LA读盘；共同整理平台记录、设计分析和视频 |

团队review/合并、LA首题、整组自动执行、2026平台有效成绩、视频百度网盘链接及GitLab正式提交仍待完成。GitHub开发分支不替代赛事GitLab交付。

用户截图评分为代码40%、文档20%、工程规范20%、AI说明10%、视频10%。本次准备源码注释、设计与实际问题分析、测试证据、AI使用记录；这些材料不构成分数承诺。Docker沿用团队已有文件，本轮未在B本机重新运行容器。
