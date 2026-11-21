# ch5迁移、背景复核与交接

日期：2026-11-17。用户指出实际工程是ch1，与背景最终选择不符，并要求改成ch5、重新阅读和持续遵循。本次完整重读了用户本机284行记录，按最后第5/6轮确认选择；没有上传私人对话或把旧指令当新授权。

## 纠正与保持

| 核对项 | 结论与实际处理 |
|---|---|
| 功能底座 | **此前有偏差**：默认RV是ch1。现默认build改为完整ch5 os/，真实运行用户程序，旧RV骨架删除；不是只改章节名称 |
| 两架构能力 | RV继承ch5程序/进程/页表；LA仍只有启动探路。make all两个ELF不能称为完整双架构ch5 |
| 第一周C任务 | Ubuntu打开EXT4镜像、查脚本/程序、选文件；内核读盘在第二周。此前最新核对已按此处理，本次再次固化 |
| B任务 | 复跑教学程序、选首题列需求并做比赛接口适配；导入ch5不等于B已完成这些工作 |
| 队友状态 | 无远程证据只能标待验收，不可断言没做；没有替队友认领任务或猜测reviewer |
| 规则 | 内核赛道26OS_ZXHNK；QEMU9.2.1、隐藏文件过滤和测试盘分支来自旧截图转述，仍需本届平台绑定，不能自动作为确认要求 |
| 系统/工具 | 使用现有Ubuntu和Rust1.99.1，不安装开发虚拟机；QEMU可用，容器是另行复现路径 |
| 协作 | PR2已合入bootstrap，尚未进main；从8cef46b新开个人迁移分支，不改共享分支 |

用户已确认的选择写入根AGENTS.md和project-contract.md，后续开发先读；真实回归拒绝仅开机RV日志。这里的“持续遵循”落实为仓库说明和可执行验收，不依赖本次聊天能否被完整保留。

## 选择与原版验证

[rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1](https://github.com/rcore-os/rCore-Tutorial-v3/tree/a55bd5598a19cd5878af9bd8211540cff48dd4d1)，提交2026-07-03。先在/tmp独立构建原版os/user，采用其TEST=1对应usertests入口，用现有QEMU8.2.2/OpenSBI1.7实际跑完11项正常、1项预期失败测试；全部运行正确并退出0。

因此沿用现有Rust1.99.1，未切换nightly或导入旧固件。65个上游源码/配置文件单独提交导入，22个依赖锁定并原样vendor，保留GPL和各依赖许可。原始文件哈希见tools/rcore-ch5-source.json，实际适配见THIRD_PARTY.md；这些能力均明确是复用，不作为团队原创。

## 实际工程

- os/：ch5的Sv39、物理页/堆、trap、上下文、ELF装载、进程和原有syscall。正常初始化后ch5 trap接管stvec，A的早期诊断不替代用户态trap。
- user/：上游全部教学程序。默认将forkexec作为initproc的嵌入别名，因此PID1 fork、子进程exec hello_world、父进程wait检查子退出0，再退出触发关机；原initproc/交互shell源文件和产物不覆盖。
- kernel/：仅LA启动探路；原ch1的RV entry/SBI/linker从默认工程删除。未做LA的ch5页表/用户态移植。
- os/build.rs：应用表写OUT_DIR；逐个ELF及入口环境变化触发重链，构建不生成/修改源码。共享根target但三个Cargo.lock独立固定，Cargo锁协调并行。
- Make：默认all生成两个ELF；build/apps/lint采用明确RV与输出路径，build-la采用明确LA。清空继承的Rust链接flags，正常验收/恢复明确FEATURES=、CH5_INIT_APP=forkexec。
- scripts/smoke.py：RV除了boot，还需有序的ch5标志、用户输出、父进程等待、init退出0；完整教学tests另有profile。只看编译、ready或QEMU退出0均不足。

```bash
make all
make check
make validate
make smoke-ch5-tests
# 完整教学测试改变入口后，恢复默认：
make smoke smoke-la FEATURES= CH5_INIT_APP=forkexec
# 可选交互：
make run CH5_INIT_APP=initproc
```

## 已定位的问题与修正

1. 原ch1默认内核真实启动只有ready，新的ch5运行测试与旧日志拒绝先失败；迁移后实际fork/exec/wait/exit通过。
2. 上游build.rs写src/link_app.S并依赖原user/target；改OUT_DIR、逐ELF追踪和入口别名，避免污染源码或覆盖initproc。用户程序修改须重新嵌入，有真实构建回归。
3. 管理工作区的.git是文件，旧源码指纹把该路径纳入；先用独立fixture复现，再排除Git元数据，保证源码导出/容器可对照。
4. 当前Clippy有18项上游风格/安全文档诊断；按来源表修正文档/contains等，并将schedule指针前提显式unsafe。只局部允许new_without_default教学风格，没有全局关闭警告。
5. 旧“在ELF中查字符串”的环境覆盖回归不适合ch5：LLVM把短的常量输出优化成指令，串口已真实更新但ELF没有连续字符串。隔离副本实证后改为执行两个ELF并核对更新日志，避免用错误的测试假设判断产物。
6. 原Docker镜像没有cc（已实际执行探针确认），ch5宿主过程宏需要C链接器；容器仅补gcc/libc6-dev，宿主已有13.3，不随意改系统工具。

## 交接与限制

A交付构建、平台与已验证教学链路；B可从os/trap/syscall/task及user/forkexec追调用链，再选真实比赛首题、列需求；C按原计划提供镜像来源/校验、脚本/程序路径及选定文件。本次没有EXT4、比赛盘ELF装载、官方测例成绩或团队独立复跑结论。

原生启动、完整教学测试、双架构故障矩阵和干净Docker的最终结果据实际日志写入PR与本地证据。历史week1/week1-quality只代表当时ch1，不据其旧能力清单解释当前ch5。二者的早期致命异常重复异常限制也未升级为生产级保证。

review重点为来源/许可、应用重建与入口切换、编译环境隔离、ch5 trap与早期向量/栈衔接、失败归因/正常恢复，以及文档是否过度声称LA或比赛能力。人工review通过前不自行合并。

## 独立审查后的修复

独立审查针对7027fb3复现6项Important。修复前将对应8项回归一起执行，观察到10个预期失败（包含生命周期表中的多个反例）；一次修复后8项全通过，再执行完整37项回归、两架构Clippy/实际启动及14项矩阵均通过。

| 复现问题 | 修复与验证 |
|---|---|
| 改用户链接基址仍发布旧ELF | 用户库include链接脚本加入dep-info；真实从0x10000改到0x20000，用户ELF入口与嵌入内核同时变化 |
| 矛盾/错误退出日志被接受 | 按唯一完整行核对init退出0、真实Hello子PID、PID1的wait与退出0；验证重复退出、code01、回收另一PID、退出7及错误顺序都拒绝 |
| 导出的入口/profile污染正常和故障构建 | Make默认忽略环境选择，保留显式命令行选择；validate/demo每个子构建/恢复都固定forkexec/profile。带invalid入口、错误profile及boot-fault父参数的完整14项仍PASS |
| 混合并行目标覆盖RV镜像 | smoke-ch5-tests/validate/demo在同一make内串行，普通make -j all仍可并行；带真实QEMU延迟/启动屏障的混合目标回归通过 |
| shell空闲把无输入-1当0xff | 正确识别usize::MAX；真实shell提示后空闲250ms再输入hello_world，正常执行和回收，无0xff或panic |
| 普通超时/Panicked被误归因为挂起注入 | 两架构只在显式boot-hang路径输出专属标记；要求ready→注入点顺序，拒绝任何大小写panic/fatal |

另修复应用目录README/说明文件被当ELF的问题，并验证Cargo main.rs子目录布局。该发现原标Minor；因会阻塞B正常添加说明文件的构建，按实际影响提升为需修的构建兼容问题。完整审查记录见reviews/ch5-baseline-2026-11-17.md。

同一个工作树不要在不同终端并发运行不同profile的构建/演示/验收；它们会替换根RV产物。独立流程使用独立worktree。同一make混合目标已经串行化，尚未提供跨进程发布事务或全局锁，不作这方面保证。Docker最终源码与运行报告以PR/导出证据为准。

最终环境核对还发现“已安装OpenSBI1.7”不等于“QEMU默认启动1.7”：容器内置默认实际为1.3。现Docker显式指定固定1.7文件，要求最终串口banner确认；AGENTS已增加该验证约定。迁移期间C分支新增881fa4f只读VirtIO/EXT4提交，基于无分页旧kernel目录；本次不覆盖该分支，后续由C的PR对齐os/与Sv39/MMIO/DMA接口，不宣称已集成。
