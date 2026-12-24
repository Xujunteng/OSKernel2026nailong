# 项目约定：当前有效选择与验收边界

## 2026-12-24 交付范围

正式构建从仓库根目录执行 `make all`，生成 RV64 与 LA64 两份比赛内核。两端均已在历史盘运行用户程序，原有首题和开机记录只描述当时的进度。开发验收可能覆盖同名产物，送测前按[首页步骤](../README.md)重新生成正式内核。将本次送测源码与后续主线区别记录，见[验证与成绩](design.md#results)。

设计正文、AI 使用记录和分工汇入[同一份报告](design.md)。历史资料保留原始实验条件，按[技术索引](README.md)查阅。

## 源码阅读与修改约定

### 从现象定位实现与测试

大文件用函数名定位。下表的测试列给出可直接搜索的符号，便于在同一版本里核对实现和断言。

| 需要解释的现象 | 从哪里开始读 | 如何核对 |
| --- | --- | --- |
| `dup` 后两个 fd 共享偏移，却能分别设置 `FD_CLOEXEC` | [vfs.rs](../os/src/disk/vfs.rs) 的 `FdTable`、`try_clone`、`close_on_exec`。沿表项的 `slot` 找到打开文件，看偏移和关闭标志各存在哪一层 | [ext4_host.rs](../tests/ext4_host.rs) 的 `dup_retains_shared_offset_and_uses_per_descriptor_cloexec` |
| 第一次写入只返回 1，下一次才报空间不足 | [ram.rs](../os/src/disk/vfs/ram.rs) 的 `write_user`、`write_slices_fast`。从页内偏移算出当前页还能写多少，再看申请下一页失败时如何返回累计字节数 | [ext4_host.rs](../tests/ext4_host.rs) 的 `sparse_file_offsets_and_short_writes_preserve_pages_on_enospc` |
| 截断文件后，休眠的 LA64 任务也需要更新映射 | [la_suite_process.rs](../kernel/src/la_suite_process.rs) 搜索 `take_file_truncation`，再到 [la_suite_vm.rs](../kernel/src/la_suite_vm.rs) 查看 `invalidate_file` | [ext4_host.rs](../tests/ext4_host.rs) 的 `shared_mapping_consistency_truncate_drop_caches_and_unlink` 核对文件层，[b_vm_reap.c](../tests/fixtures/b_vm_reap.c) 的 `parked_roots` 覆盖任务恢复 |
| 等待期间共享文件表的子进程替换了 fd | 从 [rv_vfs.rs](../os/src/disk/rv_vfs.rs) 的 `wait_fds` 追踪就绪检查，再看 [la_suite_process.rs](../kernel/src/la_suite_process.rs) 的 `wake_waiters` 如何重查等待条件 | [b_socket_options.rs](../tests/fixtures/b_socket_options.rs) 的 `select_reuse` 使用共享文件表和 `dup3`，检查唤醒后实际读到的字节 |

### 同一个返回值在不同层的含义

| 接口 | 返回值 | 调用者的下一步 |
| --- | --- | --- |
| [RV64 文件调用分派](../os/src/disk/rv_vfs.rs) `file_syscall` | `None` | 当前分派器未处理，继续查找其他实现。 |
| [RAM 快速路径](../os/src/disk/vfs.rs) `fast_ram_read_raw` | `Ok(None)` | 这次请求不能走快速路径，转普通实现。`Ok(Some(0))` 已有结果，不能再次读取。 |
| [可阻塞调用](../os/src/disk/vfs.rs) `syscall_may_block` | `None` | 保留原参数，先检查 `take_needs_proc_retry()`。快照过期时刷新后立即重试，其余阻塞请求再按等待条件安排重试。 |
| 同一可阻塞调用 | `Some(n)` | 短读、短写和非阻塞的 `EAGAIN` 都有确定结果。重复执行可能再次推进偏移，或把非阻塞调用变成等待。 |

### 提交前检查

- **命名和单位**。区分用户可见的 `fd`、打开文件槽 `slot` 和文件节点 `inode`。跨层换算时写明扇区号、页号和字节偏移的单位。例如 [LA64 读窗口](../kernel/src/la_disk/window.rs) 中 `first` 按扇区计，`skip` 按字节计。
- **接口和实现**。模块开头用 `//!` 说明职责和共享状态。接口用 `///` 说明调用者需要遵守的条件、部分成功和错误返回。分支旁用 `//` 解释顺序约束，尤其是何时可以回退、何时已经产生副作用。
- **裸指针和借用**。在不安全函数的 `# Safety` 中写明调用条件，在操作点的 `// SAFETY:` 里说明当前路径怎样满足这些条件。优先核对长度、访问方向、页固定期限和重入条件。可对照 [user_copy.rs](../common/user_copy.rs) 的 `page_stream` 和 [processor.rs](../os/src/task/processor.rs) 的 `dispatch`。
- **验证范围**。在根目录用 `make fmt` 只读检查格式。修改行为时配套检查正常路径、失败后的剩余状态和最后一次释放。按[首页](../README.md)执行相应测试，分别记录宿主、RV64、LA64 的运行结果。`make check` 会覆盖同名构建产物。

## 2026-11-25 阶段约定

原计划在 11/23–11/29 当周完成四周工作。平台工作先核对评测环境，源码先在 GitHub 完成评审和集成。B 继续在 Windows/WSL2 开发，团队以固定的 rCore ch5 为 RV 功能底座。私人对话留在本地。

## 当时的选择与分工

- Rust/rCore路线；A/C 可沿用既有 Ubuntu，B 使用 Windows + WSL2 + Ubuntu 24.04，Mac 暂缓。功能底座为 `rCore-Tutorial-v3/ch5`，固定 `a55bd5598a19cd5878af9bd8211540cff48dd4d1`（2026-07-03）。A 的既有记录报告 Rust1.99.1、OpenSBI1.7/QEMU8.2.2 下原版教学测试11项成功+1项预期失败正确退出；该记录不是 B 本机复跑或官方赛题成绩。
- RV `os/` 保留 ch5 的内存、trap、进程、ELF 和用户程序链路。LA `kernel/` 默认构建验收平台启动，带盘配置单独验收 PLV3 程序。LA 使用独立实现的分页和陷入接口。固件从已核对的环境提供。
- 不整体搬用往届获奖内核。ch5及其依赖均声明为复用；本队贡献与上游功能分别说明。
- 赛事细节以本届区域赛官方平台为准。用户本轮提供了评分与交付截图：代码通过率40%、文档20%、文档/注释工程规范20%、AI说明10%、演示视频10%；具体交付核对见 docs/b-first-case.md，不能据此声称已取得平台有效成绩。

## 前两周分工（2026-11-17 记录）

| 时间 | A | B | C | 共同验收 |
|---|---|---|---|---|
| 11/16–11/22 | 从 main 集成双架构构建，make all 两个ELF；与C接RV镜像并确认LA接盘参数 | 前两天与C定首题路径/参数/预期；先验证内嵌程序write/exit，再接读文件接口运行RV盘中首题 | 内核读取154字节脚本并核对SHA-256，再用同一接口提供首题ELF | 同一集成提交生成两个正确ELF；RV真实读盘并运行首题，未完成项如实留痕 |
| 11/23–11/29 | 与C接通LA镜像，与B排查LA运行，测例后关机并记录启动命令 | LA运行同一首题；两架构启动后自动找题、串行运行、输出结果 | LA独立文件对照；从同一集成提交复跑两架构，汇总日志/设计文档 | 双架构完整链路及材料；官方平台成绩单独记录 |

采用ch5已有程序能力不等于B的分析、比赛接口适配或队友独立复跑已完成；缺少提交只能标待验收。导入教学测试不替C选择比赛镜像和文件。

## 11 月 25 日收尾范围

A 负责两架构构建、平台和自动关机、干净源码复现。B 负责盘内用户程序及系统调用，C 负责只读盘和文件系统验证及汇总。同一份候选应能为两个架构构建并真实运行历史盘内程序，分别记录成功、失败与未覆盖范围。该阶段 PR、复现命令和当时的平台待核对项见 [四周交付](four-week-release.md)。

## 本次复核纠正

1. **实际偏差：**之前A默认RV工程是ch1，而背景已选ch5；曾以“启动支线”保留，未落实功能基线。现迁移实际源码/默认构建/运行验证，不只是改README名称。旧启动与验收记录只代表历史时点。
2. **能力口径：**编译、开机、U-mode程序、比赛盘、正式成绩须分别证明。该阶段 LA 仅验证开机；不把两个ELF等同于双架构完整ch5。
3. **分工口径：**两周新计划已将 C 的 RV 内核读盘和 B 的 RV 首题集成提前到第一周。C PR #3 有脚本读取证据；B当前分支已复用固定C模块接入ch5并在本机读取脚本/运行盘内write；尚待A/C review与独立复跑。原C PR自身仍基于旧main，不能把B集成结果追溯宣称为原PR已提供的能力。
4. **规则口径：**原分享页不可读不再是信息缺失理由；本地完整记录已读取。QEMU9.2.1、EXT4镜像分支、隐藏文件过滤等截图转述保留待本届平台确认，不能覆盖实际官方资料。
5. **集成口径：**PR2合入bootstrap，并未进main；新迁移从8cef46b个人分支开始，PR由团队review集成，禁止绕过PR更新main。

## 持续遵循

仓库根AGENTS.md要求后续开发先读本约定；运行回归必须真实执行ch5用户程序，且拒绝只有boot日志的RV内核。以后变更基线必须有明确用户决定、来源记录与运行证据，不能静默换回ch1。新决定按日期更新本文，历史验收保留其当时范围。

2026-11-17 独立审查补充。保留用户与内核链接脚本的重建回归。RV 验收精确核对用户 PID、wait 与唯一的 init 退出 0。OpenSBI 无输入按 -1 处理，预期挂起须有专属标记且串口无 panic 或 fatal。

2026-11-17 B 本机准备：读取 A 的 ch5 分支固定提交 `243e9e7f38b401fff91d4235941b59eb6347fdf7`，建立本地 `feat/b-week1-user-programs`。重启后已安装 WSL2 / Ubuntu 24.04.5、固定 Rust 1.99.1 / QEMU 8.2.2 / OpenSBI 1.7；本机 make check（43项）、B用户实验、ch5教学测试及默认双架构恢复均实跑通过，日志见 docs/b-user-programs.md。这不代替官方赛题和队友复跑。main 与 C 分支不被本次准备工作覆盖。

2026-11-17 B后续实跑：Windows/WSL2读取与C相同pre-20250615原盘；154字节脚本串口重建SHA匹配；57152字节write为带解释器标记但无动态运行工作需求的PIE，加入严格受限自包含PIE校验后真实用户write/exit0/关机通过。默认仍教学入口；LA、整组、2026官方评测与队友复跑未完成。细节与复现见docs/b-first-case.md。

2026-11-18 A 更新 ch5 基线（`f7720f9`）。教学套件使用独立 ELF，A 的回归覆盖 `make -j2 build smoke-ch5-tests smoke`。RV 的 `read`、`write` 须先验证原始用户地址范围，并按方向核对每个叶页的有效位、用户位与读写权限。B 负责 syscall 的错误返回和用户程序复验。B、C 的磁盘目标可通过构建接口指定各自产物。两个架构由 `make all` 统一构建，LA 验收范围为启动、串口和关机。

2026-11-22，B 的第二周个人分支在团队 LoongArch 内核新增可选的单进程磁盘首题入口。固定 #8 的历史镜像，复用团队 ch5 工程的 EXT4、ELF 检查与初始栈逻辑。默认 LA 构建仍用于启动验证，首题构建通过 `make smoke-la-firstcase` 单独验收。命令、串口证据口径和当前范围见 `docs/b-la-firstcase.md`。

2026-11-27 新的七天冲刺从重新开工起算。沿用 RV ch5 和现有 LA 内核。B 负责进程、内存、Linux 系统调用与 libc 兼容；A 负责调度、架构和网络底层；C 负责磁盘、文件系统、运行入口与回归。团队按 11 组、42 个适用组合逐项记录真实断言和平台结果。第 1 天先对照历史盘跑 BASIC，B 的实现与复现见 [进程验收](b-seven-day1-process.md)。

2026-12-17 工具链切换：按赛方公开镜像 `zhouzhouyi/os-contest:20260510` 预装环境，将仓库默认 Rust 工具链由 `1.99.1` 切换为 `nightly-2025-05-20`（`rustc 1.89.0-nightly`，含 `riscv64gc-unknown-none-elf` 与 `loongarch64-unknown-none`），以实现断网冷构建 `make -j2 official-rv official-la`。所有新增代码与未合入分支需兼容该工具链，不得引入仅 Rust 1.90+ 可用的语法或 API。
