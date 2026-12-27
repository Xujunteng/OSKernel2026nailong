# OSKernel2026nailong

**最后的奶龙队**　2026 年全国大学生计算机系统能力大赛 · [操作系统设计赛中西部与华南区域赛](https://os.xtnl.org.cn/#/index?TYPE=26OS_ZXHNK) · OS 内核实现赛道

**[作品演示视频与 PPT（百度网盘）](https://pan.baidu.com/s/1Vyn_TdMKsFhIKjBNPA9Hzg?pwd=6x39)**　提取码：`6x39`

[设计与分析（Word）](docs/OSKernel2026-Design-and-Analysis.docx) · [在线阅读](docs/design.md) · [验证与成绩](docs/design.md#results) · [AI 使用与核验](docs/design.md#ai-tools) · [演示记录](docs/b-user-evidence.md) · [开发记录](CHANGELOG.md) · [技术文档索引](docs/README.md) · [来源与许可](THIRD_PARTY.md)

我们用 Rust 为 RISC-V 64 和 LoongArch 64 构建两个独立内核。两端各自管理页表、陷入现场和计时器，共用 ELF 校验、文件系统和部分 Linux 接口逻辑。正式配置从比赛盘根目录、`/musl` 和 `/glibc` 发现 `*_testcode.sh`，依次运行各组脚本，记录退出或超时后关机。

**12 月 27 日希冀评测通过（Accepted），团队总分 2767.6822 分。** 送测版本为赛事 [GitLab 46de3f8b](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/commit/46de3f8b604d5855a6b55ac0eeba76f71c735993)，对应 GitHub [30fddd9d](https://github.com/Xujunteng/OSKernel2026nailong/tree/30fddd9d41d9859a6ca35ba003b49f258d6d63ef)。详见[本轮分项成绩](docs/b-user-evidence.md#score-20261227)、[BASIC 入口说明](docs/basic-entry-audit.md)和[测例执行复核](docs/test-flow-review.md)。

**12 月 27 日基础四组得分**

| 测试组 | LA64 glibc | RV64 glibc | LA64 musl | RV64 musl | 合计 |
| --- | ---: | ---: | ---: | ---: | ---: |
| basic | 102 | 102 | 102 | 102 | 408 |
| busybox | 54 | 54 | 54 | 54 | 216 |
| libctest | — | — | 217 | 217 | 434 |
| lua | 9 | 9 | 9 | 9 | 36 |

四组共 **1094 分**。两种架构的 musl libctest 各得 217 分，表中「—」表示[平台明细](docs/b-user-evidence.md#score-20261227)未列出该项得分。

## 版本与验证范围

| 版本 | 用途 | 可复核的结论 |
| --- | --- | --- |
| [8057545c](https://github.com/Xujunteng/OSKernel2026nailong/tree/8057545c0fd03976a8bea736114dab5a93b81887) | 历史盘与原录像 | 两端各执行 24 个脚本。独立演示使用不同的 16 MiB 盘，仅覆盖动态 musl 与回环网络。 |
| [e295f004](https://github.com/Xujunteng/OSKernel2026nailong/tree/e295f0049c99185356e8bb6b9f0e39d308a24db8) | 12 月 24 日正式评测 | 团队核对的源码与赛事 GitLab `96f90188` 一致。平台启动参数为 `shift=1`。 |
| [4e480d20](https://github.com/Xujunteng/OSKernel2026nailong/tree/4e480d203e455994ef8112fdb009ee239e063c4c) | 12 月 24 日送测后改动 | #149 至 #151 涉及页表、映射与预读。[定向复查](docs/design.md#storage-tests)与整机成绩分开记录。 |
| [7744fd4b](https://github.com/Xujunteng/OSKernel2026nailong/tree/7744fd4bfb71aed305f0081cb13ce08a615d6a3f) | 12 月 25 日评测 | 与赛事 [GitLab cc814853](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/commit/cc8148533923b457d0a1c8cb4d00a4f03c11d990) 的文件树一致，包含 #149 至 #151。 |
| [30fddd9d](https://github.com/Xujunteng/OSKernel2026nailong/tree/30fddd9d41d9859a6ca35ba003b49f258d6d63ef) | 12 月 27 日正式评测 | 赛事 [GitLab 46de3f8b](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/commit/46de3f8b604d5855a6b55ac0eeba76f71c735993) 同步自该版本，已包含 #165 对 BASIC、lmbench 和 LTP 执行流程的调整。 |

## 阅读路线

| 想了解的内容 | 从这里开始 |
| --- | --- |
| 两套架构如何启动、处理异常并唤醒任务 | [启动与关机](docs/design.md#boot)、[页表与调度](docs/design.md#platform)、[串口节选](docs/a-platform-evidence.md) |
| 动态程序能启动，为何仍可能无法通过测试 | [Linux 兼容与进程行为](docs/design.md#userspace)、[双架构演示与正式评测记录](docs/b-user-evidence.md) |
| 文件删除后映射为何仍然有效 | [文件对象、挂载回收与共享页](docs/design.md#storage)、[存储回归命令](docs/design.md#storage-tests) |
| 工具参与范围、人工核验和成员分工 | 设计报告[第七章](docs/design.md#ai-tools)和[第八章](docs/design.md#sources) |

## 内核架构

![两条独立的执行路径，共用逻辑分别编入 RV64 和 LA64 内核](docs/figures/architecture.png)

| 模块 | 实现与边界 | 代码入口 |
| --- | --- | --- |
| RV64 | 以 [rCore-Tutorial-v3/ch5](https://github.com/rcore-os/rCore-Tutorial-v3/tree/a55bd5598a19cd5878af9bd8211540cff48dd4d1) 的 Sv39、陷入和进程机制为基础，扩展磁盘程序和 Linux 接口 | [启动](os/src/main.rs)、[盘内任务](os/src/task/disk_suite.rs)、[内存](os/src/mm/) |
| LA64 | 独立的 PLV3 用户态、硬件页表、寄存器恢复、PCI 与本地定时器 | [启动](kernel/src/main.rs)、[平台](kernel/src/la/)、[进程](kernel/src/la_suite_process.rs) |
| 执行与调度 | 动态解释器、线程、信号、等待向量、实时预算和组超时 | [共享逻辑](common/)、[脚本执行](os/src/disk/suite/official.rs) |
| 存储 | 只读 EXT4、RAM 工作区、独立可写 ext2、挂载和文件映射。可写卷测试使用专用介质 | [块访问](os/src/disk/block.rs)、[VFS](os/src/disk/vfs.rs)、[宿主测试](tests/ext4_host.rs) |
| 网络 | 基于 smoltcp 的 IPv4、TCP 和 UDP，已确认的本机连接可复用队列路径。演示覆盖回环 | [IPv4](os/src/ipv4.rs)、[本机连接](os/src/ipv4/tcp/local.rs) |

### 子进程在 execve 失败后重试

在[双架构 musl 演示](docs/b-user-evidence.md)中，子进程把私有页的值从 7 改成 42。第一次 `execve` 找不到文件，子进程仍能读回 42。第二次成功运行 `/child` 后，父进程收到了退出码 23，自己的页中仍是 7。

![父进程等待 PID 3，子进程第一次执行失败后重试成功，父进程回收同一个子进程](docs/figures/exec.png)

### 同名文件重建后，原映射仍独立有效

`dup` 得到的两个描述符共享读写位置，文件映射则独立持有文件页。[宿主测试](tests/ext4_host.rs)删除文件、关闭描述符，再用同一路径创建新文件。新文件映射到了另一页，旧映射仍能读到先前写入的字节 `Z`。

![两个描述符指向同一个打开文件描述，删除目录项和关闭描述符后，文件映射仍持有引用](docs/figures/vfs-lifetime.png)

## 验证结果

### 正式平台

| 北京时间 | 基础四组 | LTP 计入值¹ | 六项性能 | 团队总分 |
| --- | ---: | ---: | ---: | ---: |
| 2026-12-23 | 1090 | 1000 | 541.1100 | 2631.1100 |
| 2026-12-24 | 1094 | 1000 | 660.1138 | 2754.1138 |
| 2026-12-25 | 1094 | 1000 | 670.7238 | 2764.7238 |
| 2026-12-27 | 1094 | 1000 | 673.6822 | **2767.6822** |

¹ LTP 计入值由总分扣除基础和性能分推得。12 月 27 日的 [LTP 明细原值](docs/b-user-evidence.md#score-20261227)合计 31,410，比 25 日多 1，计入值仍约为 1,000 分。按平台未舍入总分计算，本轮提高 2.9585 分。六项性能中 lmbench 变化最大，单次分差不能证明代码提速。历史对照见[第六章](docs/design.md#results)。

**12 月 27 日六项性能合计 673.6822 分**

![六项性能合计 673.6822 分。lmbench 256.6991，IOzone 155.8913，libcbench 146.4570，iperf 44.5325，netperf 38.3208，cyclictest 31.7816。](docs/figures/nailong-performance.svg)

每项汇总 RV64、LA64 在 glibc 和 musl 下的得分，分项与合计分别舍入。[查看四种组合的明细](docs/b-user-evidence.md)

### 优化前后对比

以下是两项优化的[本地定向测试](docs/design.md#results)，均已纳入 12 月 27 日送测版本。

**RV64 文件映射耗时降低约 38%**。[批量分配文件页描述符](https://github.com/Xujunteng/OSKernel2026nailong/pull/150)后，musl 和 glibc 的 `lat_mmap` 耗时分别降低 37.9% 和 38.6%。图中为三轮中位数，单位为微秒，越短越好。

![RV64 文件映射耗时对比。musl 从 955 μs 降至 593 μs，glibc 从 961 μs 降至 590 μs。](docs/figures/nailong-mmap.svg)

**LA64 每轮少发 13 次读请求**。在指定缺页场景中，[复用对齐的 64 KiB 预读窗口](https://github.com/Xujunteng/OSKernel2026nailong/pull/151)后，每轮读请求从 381 次降至 368 次。

### 本地回归与限制

| 场景 | RV64 musl | RV64 glibc | LA64 musl | LA64 glibc |
| --- | --- | --- | --- | --- |
| [历史盘 8057545c](docs/a-platform-evidence.md)，futex_waitv02 | TCONF | TCONF | TPASS | TPASS |
| 同版 cyclictest P8 有样本线程 | 8/8 | 8/8 | 8/8 | 8/8 |
| 同版 LTP、UnixBench 整组 | 超时 | 超时 | 超时 | 超时 |
| [独立演示 4e480d20](docs/b-user-evidence.md)，动态程序与网络 | 10 个事件 | 未测 | 10 个事件 | 未测 |

TCONF 表示用例运行条件不满足。历史盘两端各有 20/24 个脚本退出 0，脚本状态不能代表每个子断言。独立演示记录了 `membarrier` 未实现、`MSG_WAITALL` 返回 `EOPNOTSUPP`，并验证后续普通读取仍能取回原数据。演示未覆盖 glibc 或外部网络。

## Ubuntu 快速复现

### 准备工具

建议使用 Ubuntu 24.04 x86_64。两种构建方式任选一种。

- **容器构建**　按[环境说明](docs/environment.md)从干净的 Git 提交制作镜像，然后在断网容器内生成并导出两份正式 ELF。工具版本见 [Dockerfile](Dockerfile)。
- **本机编译**　准备 Git、Make、Python 3、rustup、binutils、patch、宿主 GCC 与开发头文件。正式构建还需要 RV64 交叉 GCC 和 glibc 开发头，以及 LA64 交叉 GCC。Ubuntu 对应的包为 `gcc-riscv64-linux-gnu`、`libc6-dev-riscv64-cross` 和 `gcc-13-loongarch64-linux-gnu`。首次安装工具需要网络。依赖源码随仓库提供。

下列步骤使用本机环境。运行内核还需 QEMU 和 RV64 的 OpenSBI。

```bash
git clone https://github.com/Xujunteng/OSKernel2026nailong.git
cd OSKernel2026nailong
export LA_JITTER_CC=loongarch64-linux-gnu-gcc-13
rustup toolchain install nightly-2025-05-20 --profile minimal \
  --component rustfmt,clippy \
  --target riscv64gc-unknown-none-elf,loongarch64-unknown-none
```

### 生成正式内核

在干净检出的仓库根目录执行。构建无需比赛盘，默认 `make all` 选择正式配置。以下命令显式指定两个目标，便于保存提交和产物摘要。

```bash
set -eu
git rev-parse HEAD
export RUSTUP_TOOLCHAIN=nightly-2025-05-20
export CARGO_NET_OFFLINE=true
rustc -Vv
make -j2 official-rv official-la NAILONG_BUILD_PROFILE=official
readelf -h kernel-rv kernel-la
sha256sum kernel-rv kernel-la
```

核对 `kernel-rv` 的 Machine 为 RISC-V，`kernel-la` 为 LoongArch。构建日志中两端均应启用 `official,ltp-job-groups`，LA64 还应包含 `la-nx-refill`。比赛盘启动参数、计时模式和串口判据见[附录 A](docs/design.md#reproduce)。若要对照 12 月 24 日的成绩，使用上方指定的送测提交。

> **开发验收会覆盖同名内核。** `make check`、`make smoke`、`make validate` 等会写入根目录。建议在另一份检出中执行。如果复用了工作目录，交付前重新生成正式内核并记录摘要。仅看文件名和 ELF 架构无法区分构建配置。

### 不启动内核也能复查哪些结果

- 在[平台验证记录](docs/a-platform-evidence.md)末尾运行 Python 片段，可以从保存的 32 条线程输出复算表 6-4。四组各有 8 个线程产生样本，不代表每次唤醒的延迟都相同。
- 用[总报告附录 A](docs/design.md#reproduce)的宿主测试检查等待、预算、地址空间和时钟边界。用[附录 B](docs/design.md#storage-tests)的合成数据检查稀疏文件、共享偏移与截断。原盘启动、设备和整机成绩仍需各自的运行证据。

### 开发环境自检

已有可用的模拟器和固件时可跳过第一行。准备脚本校验工具包后解压至 `.tools`。

```bash
python3 scripts/setup_ubuntu.py
make check
make validate
```

RV64 教学配置应能看到 `[boot] ready`、用户输出、父进程回收子进程以及正常关机。若只看到启动行，继续检查用户程序入口与等待路径。LA64 开发自检和比赛盘执行的覆盖范围不同。故障注入后可用 `make smoke smoke-la FEATURES= CH5_INIT_APP=forkexec` 恢复正常开发配置。

## 常用命令

| 目标 | 用途 |
| --- | --- |
| `make fmt` | 按 [rustfmt.toml](rustfmt.toml) 检查根目录、os 和 user 三个 Cargo 工程，不写回源码 |
| `make test` | 宿主回归，包括 ELF 和 LA 定时器等检查 |
| `make check` | 格式、两架构 Clippy、测试和 QEMU 冒烟 |
| `make validate` | 故障与恢复矩阵，保存环境及运行证据，恢复开发内核 |
| `make test-platform-waits` | 以独立产物检查抢占、唤醒、校时和映射 I/O。需要 mke2fs、两套交叉 GCC |
| `make smoke-week2 SD_IMAGE=… LA_IMAGE=… TIMEOUT=30` | 只读挂载固定历史镜像，复验盘内双题。把省略号替换为镜像绝对路径 |
| `make demo` | 捕获实际运行并导出终端回放，依赖见环境说明 |

<details>
<summary>单架构、历史盘、调试与导出命令</summary>

| 命令 | 行为 |
| --- | --- |
| `NAILONG_BUILD_PROFILE=development make all` | 构建无盘教学启动内核 |
| `NAILONG_BUILD_PROFILE=historical-disk make all` | 在仓库根目录生成两架构历史盘双题 ELF，供公开脚本接口演练 |
| `make apps` | 构建全部原版ch5教学用户ELF到target，源码不被生成文件覆盖 |
| `make build` / `make build-la` | 分别构建RV ch5 / LA 开发配置，保留单架构入口 |
| `make smoke-la-platform` | 用独立 LA ELF 实测 PLV3 陷入、返回及无盘关机。附 `LA_IMAGE=/path/sdcard-la.img` 时再检查只读 VirtIO PCI 接盘 |
| `make smoke-disk SD_IMAGE=/path/sdcard-rv.img` | 在固定历史盘上核对 RV64 的只读设备与文件读取 |
| `make smoke-la-disk LA_IMAGE=/path/sdcard-la.img` | 用独立 LA ELF 读取 LBA 2 和三个 EXT4 文件，与宿主 `debugfs` 只读导出逐字节对照 |
| `make build-disk-kernels` | 在 `build/disk-kernels/` 构建 RV、LA 双题内核 ELF |
| `make smoke-disk-kernels SD_IMAGE=… LA_IMAGE=… TIMEOUT=30` | 直接启动 `build/disk-kernels/` 中的两个交付 ELF，验收盘内双题和关机 |
| `make run` / `make run-la` | 默认RV自动forkexec后关机；LA自检关机 |
| `make smoke` / `make smoke-la` | 真实运行、15秒超时、架构/顺序/PANIC/退出码核对；RV还要求用户执行/等待/退出 |
| `make smoke-b` | 用户程序的两次write、串行子进程和退出码0/7回归 |
| `make smoke-firstcase SD_IMAGE=/absolute/path/sdcard-rv.img` | 核对固定历史镜像SHA，真实读盘/装载/运行首题；显式 SBI 参数见[首题说明](docs/b-first-case.md) |
| `make smoke-ch5-tests` | 用独立的 `build/kernels/ch5-usertests.elf` 运行上游教学套件（11 项正常、1 项预期失败） |
| `make run CH5_INIT_APP=initproc` | 原版initproc+交互shell，手动输入程序名；手动停止QEMU |
| `python3 scripts/export_release.py` | 从干净 Git 提交导出开发源码、历史盘演练源码和校验清单。[四周交付](docs/four-week-release.md) |
| `make debug` / `make gdb` | RV暂停/连接GDB，127.0.0.1:1234 |
| `make debug-la` / `make gdb-la` | LA 开发配置调试，127.0.0.1:1235 |
| `make clean` | 清理本工程target/build和根ELF，保留vendor与.tools |

</details>

## 工程与协作

- A 负责启动、页表、调度和构建。B 负责用户程序、Linux 接口与网络。C 负责磁盘、VFS 与文件系统。各模块的交叉验证见[团队分工](docs/design.md#sources)。
- [scripts](scripts/) 保存构建与回归入口，[tests](tests/) 保存宿主测试及独立探针，[tools](tools/) 保存环境和来源清单。贡献前请查看[项目约定](docs/project-contract.md)和[协作说明](AGENTS.md)。
- 仓库许可见 [LICENSE](LICENSE)。上游基线、运行库补丁和参考实现见 [THIRD_PARTY.md](THIRD_PARTY.md)，第三方包及各锁文件收录范围见[依赖索引](docs/dependencies.md)。
- GitHub 用于协作，赛事平台按实际提交版本核验。演示过程可对照[演示事件记录](docs/b-user-evidence.md)。
