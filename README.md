# OSKernel2026nailong

团队选择的功能基线为 **rCore-Tutorial-v3/ch5**，固定提交 [`a55bd5598a19cd5878af9bd8211540cff48dd4d1`](https://github.com/rcore-os/rCore-Tutorial-v3/tree/a55bd5598a19cd5878af9bd8211540cff48dd4d1)。默认RV内核现在实际来自完整ch5；此前默认ch1启动骨架已纠正，详见[迁移与背景复核](docs/ch5-migration.md)。

| 架构 | 当前实际能力 |
|---|---|
| RV64 | ch5的Sv39、trap、内嵌用户ELF、fork/exec/wait/exit；正式构建从比赛盘串行启动测试，教学构建可运行 forkexec |
| LA64 | 使用独立的 LoongArch 用户态执行路径，从比赛盘启动测试 |

**双架构平台设计与验证（成员 A）**

[Word 报告](docs/a-platform-design.docx) · [在线阅读](docs/a-platform-design.md) · [AI 工具使用说明](docs/a-platform-design.md#ai-tools) · [来源与许可](THIRD_PARTY.md)

报告以 `8057545c` 为基线，说明 RV64 与 LA64 的启动、地址转换、异常返回和调度。[验证记录](docs/a-platform-evidence.md) 收录历史盘串口节选、镜像与内核摘要及宿主测试，正式成绩以赛事平台记录为准。

B分支新增可选的真实磁盘首题：C只读VirtIO/EXT4接入ch5，加载pre-20250615盘内 /musl/basic/write，执行write/exit并关机；见[B首题与限制](docs/b-first-case.md)。这是历史镜像本地验证，尚无2026官方平台成绩。教学程序仍是上游复用。

赛事为2026中西部与华南区域赛；内核实现入口为[26OS_ZXHNK](https://os.xtnl.org.cn/#/index?TYPE=26OS_ZXHNK)。原26OS_ZXHNF是功能挑战。规则已确认/历史参考/待确认见[调研](docs/research.md)；GitHub协作不替代赛事GitLab接入。

## 操作系统设计与分析

- C · 比赛盘与文件系统（[Word 正文](docs/c-storage-design.docx) · [在线阅读](docs/c-storage-design.md)）涵盖只读 EXT4、可写工作区、挂载回收、共享映射、IOzone 实验与[AI 工具使用说明](docs/c-storage-design.md#ai-tools)。

## Ubuntu快速复现

```bash
git clone https://github.com/Xujunteng/OSKernel2026nailong.git
cd OSKernel2026nailong
rustup toolchain install nightly-2025-05-20 --profile minimal --component rustfmt,clippy --target riscv64gc-unknown-none-elf,loongarch64-unknown-none
python3 scripts/setup_ubuntu.py
make all
make check
make validate
```

私有仓库使用已有团队认证。已有可用QEMU/OpenSBI可跳过helper；helper仅解压校验后的Ubuntu包到.tools，不升级系统。工具准备需要网络，之后依赖源码已在vendor，构建locked/offline。ch5宿主过程宏还需要已有C链接器（Ubuntu可安装gcc/libc6-dev）；不需要cargo-binutils、rust-src或开发虚拟机。完整版本、Docker和排错见[环境说明](docs/environment.md)。

RV 教学配置的启动日志示例：

```text
[boot] arch=riscv64
[boot] baseline=rcore-ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1
[boot] ready
pid 2: Hello world from user mode program!
pid 1: got child info:: pid 2, exit code: 0
[ch5] init exited code=0
[kernel] Idle process exit with exit_code 0 ...
```

## 构建、运行和验证

| 命令 | 行为 |
|---|---|
| `make` / `make all` | 生成正式评测的 kernel-rv 和 kernel-la。启动后扫描比赛盘根目录、/musl、/glibc，依次运行盘上各组 *_testcode.sh，最后关机。构建时不需要比赛盘或用例清单。 |
| `NAILONG_BUILD_PROFILE=development make all` | 构建无盘教学启动内核 |
| `NAILONG_BUILD_PROFILE=historical-disk make all` | 在仓库根目录生成两架构历史盘双题 ELF，供公开脚本接口演练 |
| `make apps` | 构建全部原版ch5教学用户ELF到target，源码不被生成文件覆盖 |
| `make build` / `make build-la` | 分别构建RV ch5 / LA探路，保留单架构入口 |
| `make smoke-la-platform` | 用独立 LA ELF 实测 PLV3 陷入、返回及无盘关机。附 `LA_IMAGE=/path/sdcard-la.img` 时再检查只读 VirtIO PCI 接盘 |
| `make smoke-la-disk LA_IMAGE=/path/sdcard-la.img` | 用独立 LA ELF 读取 LBA 2 和三个 EXT4 文件，与宿主 `debugfs` 只读导出逐字节对照 |
| `make smoke-week2 SD_IMAGE=… LA_IMAGE=… TIMEOUT=30` | 只读挂载固定历史镜像，验收 RV/LA 独立读盘、盘内双题、退出码与关机 |
| `make build-disk-kernels` | 在 `build/disk-kernels/` 构建 RV、LA 双题内核 ELF |
| `make smoke-disk-kernels SD_IMAGE=… LA_IMAGE=… TIMEOUT=30` | 直接启动 `build/disk-kernels/` 中的两个交付 ELF，验收盘内双题和关机 |
| `make run` / `make run-la` | 默认RV自动forkexec后关机；LA自检关机 |
| `make smoke` / `make smoke-la` | 真实运行、15秒超时、架构/顺序/PANIC/退出码核对；RV还要求用户执行/等待/退出 |
| `make smoke-b` | B的两次write、串行子进程和退出码0/7回归 |
| `make smoke-firstcase SD_IMAGE=/absolute/path/sdcard-rv.img` | 核对固定历史镜像SHA，真实读盘/装载/运行首题；显式SBI路径见B文档 |
| `make smoke-ch5-tests` | 用独立的 `build/kernels/ch5-usertests.elf` 运行上游教学套件（11 项正常、1 项预期失败） |
| `make run CH5_INIT_APP=initproc` | 原版initproc+交互shell，手动输入程序名；手动停止QEMU |
| `make test-la-dispatch-timer` | 宿主验证 LA 单次定时器复用、取消、重装和截止时间边界，随 `make test` 执行 |
| `make test-platform-waits` | 用正式配置构建 `build/waits-rv` 和 `build/waits-la`，在两架构的合成只读盘上验证忙进程抢占、空闲唤醒、校时与映射 I/O。需要 `mke2fs` 和两套交叉 GCC，可用 `RV_CC`、`LA_JITTER_CC` 指定。每次 QEMU 限时 15 秒 |
| `make test` / `make check` | 回归；check另含格式、两架构Clippy和真实冒烟 |
| `make validate` | 两架构14项运行矩阵、源码/工具/ELF证据，恢复默认forkexec和LA正常内核 |
| `python3 scripts/export_release.py` | 从干净 Git 提交导出开发源码、历史盘演练源码和校验清单。[四周交付](docs/four-week-release.md) |
| `make demo` | 捕获实际命令，导出终端回放视频；可选依赖见环境文档 |
| `make debug` / `make gdb` | RV暂停/连接GDB，127.0.0.1:1234 |
| `make debug-la` / `make gdb-la` | LA探路调试，127.0.0.1:1235 |
| `make clean` | 清理本工程target/build和根ELF，保留vendor与.tools |

正常配置明确恢复：`make smoke smoke-la FEATURES= CH5_INIT_APP=forkexec`。boot-panic、boot-fault、boot-hang为互斥失败注入，只用于验收；不能用于比赛提交。挂起注入必须到达专属标记，普通超时或Panicked不会被算作预期挂起。validate会清空继承故障参数并固定默认入口；故障后只有两边正常启动/哈希核对通过才报告restored=true。

可组合运行 `make build smoke-ch5-tests smoke`，最后的 `smoke` 会使用默认 RV 内核。其他专用 RV 验收目标可通过 `RV_TARGET_DIR` 和 `RV_KERNEL` 分开指定 Cargo 输出和内核 ELF，并把同一 ELF 路径传给启动器。完整演示与故障矩阵会写根目录产物，独立运行这些流程时请使用各自的 worktree。

可覆盖QEMU、QEMU_LA、SBI、TIMEOUT、LOG、LA_LOG。RUSTFLAGS及编码版本在Make内清空以保护版本化链接配置；目标和输出目录显式固定。直接cargo构建RV时请从根Make进入，否则缺少应用ELF/入口选择会明确失败。LA 的构建目录、PCI、映射和 trap 接口见[平台交接说明](docs/a-la-platform.md)。

双架构盘内运行的设计、复跑和演示见[第二周联测与交付](docs/week2-delivery.md)。独立复审与读盘证据见 [C 的第二周读盘回归](docs/c-week2-dual-disk-regression.md)。

## 工程和协作

- os/、user/：完整ch5及明确适配；kernel/：LA启动探路。
- vendor/、各Cargo.lock：[依赖来源与许可证](docs/dependencies.md)。
- scripts/、tests/：宿主构建监督与真实回归；tools/：环境包锁、固定上游和原始文件哈希。
- [THIRD_PARTY](THIRD_PARTY.md)、[LICENSE](LICENSE)：来源、修改与许可。
- [项目约定](docs/project-contract.md)、[AGENTS](AGENTS.md)：后续开发必须持续遵循的基线/分工/验收边界。
- [B在Windows上复跑](docs/b-windows.md)、[B用户实验](docs/b-user-programs.md)、[首题设计与两周交接](docs/b-first-case.md)。
- [AI使用说明](docs/ai-usage.md)：本次工具、输入和实际修改范围。

A继续负责平台/构建，B负责首题需求和比赛程序/syscall适配，C负责比赛盘/文件；本次导入教学能力不重新分工。个人分支→PR→队友review→合并；不直接push共享分支、自批、自合并或猜测reviewer。

历史week1/week1-quality文档仅保留当时ch1验收。当前演示视频尚未代传百度网盘，正式测试、GitLab留痕与最终材料由团队继续完成。
