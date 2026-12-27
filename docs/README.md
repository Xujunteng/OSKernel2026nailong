# 技术文档索引

[项目首页](../README.md) · [总报告（Word）](OSKernel2026-Design-and-Analysis.docx) · [在线阅读](design.md) · [变更日志](../CHANGELOG.md)

[12 月 27 日希冀评测明细](b-user-evidence.md#score-20261227) · Accepted · **2767.6822 分** · 送测源码 `30fddd9d` · 赛事 GitLab `46de3f8b`

查阅设计时从总报告进入。以下资料保留开发时的假设、失败样本和复跑参数。较早文档中的版本、成绩状态和路径仅适用于记录时点。当前构建命令见项目首页。

| 想核对的问题 | 报告与证据 |
| --- | --- |
| 如何定位大文件中的实现和测试，判断一次调用该返回还是重试 | [源码阅读与修改约定](project-contract.md#源码阅读与修改约定) |
| 两套内核如何从启动进入用户态 | [第二章](design.md#boot) · [第三章](design.md#platform) · [平台证据](a-platform-evidence.md) |
| 如何重放程序行为，怎样核对平台分数 | [第四章](design.md#userspace) · [第六章](design.md#results) · [程序与成绩记录](b-user-evidence.md) |
| 删除文件、共享页和挂载回收的边界 | [第五章](design.md#storage) · [附录 B](design.md#storage-tests) |
| 工具参与范围、来源和分工 | [第七章](design.md#ai-tools) · [第八章](design.md#sources) · [第三方来源](../THIRD_PARTY.md) |

## 从现象追到实现与断言

以下源码与测试链接固定到 `4408d353`，便于对照总报告。右栏列出核验入口，测试结果以对应版本的运行记录为准。宿主测试的编译方法见[附录 B](design.md#storage-tests)。

| 复核问题 | 关键入口与阅读顺序 | 怎样检查 |
| --- | --- | --- |
| 关闭一个描述符为什么不应重置另一端的偏移 | 先看 [dup](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/os/src/disk/vfs.rs#L2424) 怎样复用打开文件，再看 [close](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/os/src/disk/vfs.rs#L2248) 和 [release_reference](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/os/src/disk/vfs.rs#L2286) 何时减少引用。 | [共享偏移与独立标志](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/tests/ext4_host.rs#L1230) |
| RAM 文件短写后能否从头重试 | [populate_fast_ram_fd](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/os/src/disk/vfs.rs#L5723) 确认适用范围。[fast_ram_write_raw](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/os/src/disk/vfs.rs#L5849) 区分回退和完成量，[write_raw_fast_multi](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/os/src/disk/vfs/ram.rs#L2886) 处理跨页时的空间不足。 | [稀疏写入与空间耗尽](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/tests/ext4_host.rs#L3375) |
| 文件名消失后，映射为什么还能读 | 对照 [detach](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/os/src/disk/vfs/ram.rs#L2188) 和 [release_mapping](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/os/src/disk/vfs/ram.rs#L3993)。解除目录关系、释放页引用和截断文件是三件事。 | [截断、缓存失效与删除](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/tests/ext4_host.rs#L14339) |
| 首次写入时如何保留下层文件 | 看 [overlay_copy_up_file](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/os/src/disk/vfs/overlay.rs#L771) 何时复用上层节点，再对照复制失败的处理。 | [上层空间不足的断言](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/tests/ext4_host.rs#L7772) |
| 卸载为什么需要多轮处理 | [detach_mount](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/os/src/disk/vfs/mount.rs#L2193) 解除挂载关系。[reap_detached](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/os/src/disk/vfs/mount.rs#L2265) 跳过仍忙的实例，成功回收一个后重新计算候选。 | [挂载生命周期](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/tests/ext4_host.rs#L10082) |
| LA64 怎样处理用户态读写 | 从 [run](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/kernel/src/la_suite_process.rs#L2164) 的进程选择与时限进入，分别跟踪 [inline_rw_slow](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/kernel/src/la_suite_process.rs#L174) 和 [inline_iov](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/kernel/src/la_suite_process.rs#L236) 的用户页检查。 | [来宾映射回归](../scripts/test-b-vm-reap.sh)与 [向量读写的共享偏移](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/tests/ext4_host.rs#L1520) |
| 怎样区分特权状态测试与装载测试 | [verify_user](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/kernel/src/la/probe.rs#L76) 检查用户态往返，[verify_preemption](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/kernel/src/la/probe.rs#L140) 检查抢占。 | [动态解释器入口与辅助向量](https://github.com/Xujunteng/OSKernel2026nailong/blob/4408d35331f4d9b405a66dc466a0554ac1b9560b/kernel/src/la_user_elf_tests.rs#L174) 核对映像布局。 |

## 构建、依赖与联调

- [背景讨论与第一周范围对齐](background-alignment.md)
- [ch5迁移、背景复核与交接](ch5-migration.md)
- [Cargo 离线依赖与许可](dependencies.md)
- [当前开发环境与复现](environment.md)
- [四周交付与复验](four-week-release.md)
- [2700 分冲刺第一阶段集成](integration-2700-stage1.md)
- [项目约定：当前有效选择与验收边界](project-contract.md)
- [第一周调研：赛事、参考作品和基线](research.md)
- [A 第一周质量拓展与验收证据](week1-quality.md)
- [第一周 A 交接记录](week1.md)
- [第二周双架构联测与交付](week2-delivery.md)

## 平台、内存与调度

- [RV 陷入、信号安装及双架构稀疏文件并发回归](a-abc-trap-cost.md)
- [cyclictest 与 lmbench 定向复跑](a-cyclic-lmbench.md)
- [双架构辅助 VirtIO 块设备](a-dual-block.md)
- [LoongArch clock_nanosleep](a-la-clock-sleep.md)
- [LoongArch 原盘 Cyclictest 验收](a-la-cyclictest-acceptance.md)
- [LoongArch 单核 FIFO 与调度属性](a-la-fifo.md)
- [LoongArch 磁盘套件进程容量](a-la-image-pool.md)
- [A · LA 原盘 LTP 与 lmbench 对照](a-la-ltp-lmbench.md)
- [LA 缓存取指异常与停止状态回归](a-la-nx-wait.md)
- [LoongArch 时钟分辨率与 CPU 亲和性](a-la-platform-queries.md)
- [A 第二周 LoongArch 平台交接](a-la-platform.md)
- [LoongArch 管道等待与首次派发](a-la-poll-progress.md)
- [LoongArch 常驻私有映像](a-la-resident-image.md)
- [LA 镜像切换、fork 和原盘进度复核](a-la-workload-progress.md)
- [lmbench 短文件和实时属性复核](a-lmbench-file-lifecycle.md)
- [RV 与 LoongArch 的 LTP 定时器](a-ltp-alarm-tai.md)
- [LTP 作业与时钟复验](a-ltp-guards.md)
- [原盘 LTP 调度查询与 TCONF 核对](a-ltp-sched-queries.md)
- [双架构相对睡眠与 LA 排队信号](a-ltp-sleep-sigqueue.md)
- [A 的 LTP 调度与信号回归](a-nightly-ltp.md)
- [成员 A 的验证记录](a-platform-evidence.md)
- [A 的双架构调度、计时与网络接口](a-platform-sprint.md)
- [RV 单核大批量 fork、采样与后台回收](a-rv-fork-load.md)

## 用户程序、系统调用与网络

- [双架构 BASIC 的 brk、匿名映射与文件共享映射](b-basic-anonymous-vm.md)
- [盘内 execve 验收](b-basic-execve.md)
- [RV / LA 共享文件表与 close_range](b-clone-files.md)
- [B：第一周 RISC-V 首题与两周交接](b-first-case.md)
- [在 LoongArch 上运行盘内 write 和 getpid](b-la-firstcase.md)
- [LA musl iperf 原盘回环测试](b-la-musl-iperf.md)
- [LoongArch libctest](b-la-musl-libctest.md)
- [让官方 LTP 脚本使用独立测试盘](b-ltp-device.md)
- [RV 和 LA 的进程凭据接口](b-process-credentials.md)
- [B：RV 进程侧 RLIMIT_NOFILE](b-rlimit-nofile.md)
- [RV 动态 libctest](b-rv-dynamic-libctest.md)
- [RV lmbench 延迟组联调](b-rv-lmbench.md)
- [RV musl cyclictest 调度与计时联调](b-rv-musl-cyclictest.md)
- [RV musl 文件 LTP 的解释器与首次 VFS 错误](b-rv-musl-file-ltp.md)
- [iozone 原盘复跑](b-rv-musl-iozone.md)
- [七天冲刺第 1 天：进程与系统调用](b-seven-day1-process.md)
- [成员 B 的双架构验证记录](b-user-evidence.md)
- [B 的用户程序实验：从 write 到 exit](b-user-programs.md)
- [B 在 Windows 上开发和复跑](b-windows.md)

## 存储与联合回归

- [C 文件系统续作，2026-12-06](c-20261206-continuation.md)
- [C 文件系统专项，2026-12-06](c-20261206-filesystem.md)
- [C 第一轮文件系统冲刺](c-2700-round1.md)
- [C 第二轮文件系统冲刺](c-2700-round2.md)
- [C 第三轮文件系统冲刺](c-2700-round3.md)
- [C 第四轮文件系统冲刺](c-2700-round4.md)
- [C 第五轮文件系统扩展与 I/O 优化](c-2700-round5.md)
- [C 第二阶段持续开发记录（基于 main 6a1e000）](c-2700-stage2.md)
- [C 第三阶段持续开发记录（Gemini Neon 独立分支）](c-2700-stage3-neon.md)
- [c-2700-stage4-codex.md](c-2700-stage4-codex.md)
- [C 第五阶段 · feat/c-codex-fs-stage5](c-2700-stage5-codex.md)
- [C 的 ch5 只读磁盘回归](c-ch5-disk-regression.md)
- [C 文件系统与历史盘回归续作](c-full-test-filesystem-followup.md)
- [C 扩展验收](c-full-test-filesystem.md)
- [C 第二轮历史盘验收](c-round2.md)
- [C 第三轮文件系统与历史盘联调](c-round3.md)
- [第五轮共同候选复核](c-round5-integration.md)
- [C 文件系统与联调复验](c-round6-filesystem-integration.md)
- [C 第三阶段开发记录](c-stage3-development.md)
- [C 第四阶段开发记录](c-stage4-development.md)
- [C 第一周集成验收](c-week1-acceptance.md)
- [C 第二周双架构读盘回归](c-week2-dual-disk-regression.md)
- [C 第二周 LoongArch 读盘对照与首题样本](c-week2-la-fixture.md)

## 早期计划与复核

- [ch5迁移独立审查与修复记录](reviews/ch5-baseline-2026-11-17.md)
- [背景记录补齐：A 第一周 LoongArch 启动尝试](superpowers/plans/2026-11-16-background-followup.md)
- [第一周启动基线 Implementation Plan](superpowers/plans/2026-11-16-week1-bootstrap.md)
- [第一周质量拓展 Implementation Plan](superpowers/plans/2026-11-16-week1-quality.md)
- [ch5 Migration Implementation Plan](superpowers/plans/2026-11-17-ch5-migration.md)
- [第一周 A 启动基线设计](superpowers/specs/2026-11-16-week1-design.md)
- [第一周质量拓展设计](superpowers/specs/2026-11-16-week1-quality-design.md)
- [ch5基线纠偏设计](superpowers/specs/2026-11-17-ch5-migration-design.md)
