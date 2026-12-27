# 变更日志

按北京时间记录进入 `main` 的变化，最新在前。每节链接到当日最后一次合入后的源码。分支工作按集成结果归并，避免把移植、重提和冲突解决重复计数。

**首次整理范围**　从初始提交到 [15704f92](https://github.com/Xujunteng/OSKernel2026nailong/tree/15704f923ce576e9fd50e08e54451e6938ab7db4)，核对主线可达的 804 个提交、58 个第一父链节点及当时全部 153 个 PR。96 个 PR 被合并到各自目标分支，53 个关闭未合并，4 个仍开放。是否进入主线以提交历史为准，关闭的提案可能已有替代实现。[#152](https://github.com/Xujunteng/OSKernel2026nailong/pull/152)、[#153](https://github.com/Xujunteng/OSKernel2026nailong/pull/153)、[#154](https://github.com/Xujunteng/OSKernel2026nailong/pull/154)、[#155](https://github.com/Xujunteng/OSKernel2026nailong/pull/155) 未列为当时已交付功能。

## 2026-12-27　希冀评测通过

团队总分 **2767.6822 分**，对应 GitHub [30fddd9d](https://github.com/Xujunteng/OSKernel2026nailong/tree/30fddd9d41d9859a6ca35ba003b49f258d6d63ef) 和赛事 [GitLab 46de3f8b](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/commit/46de3f8b604d5855a6b55ac0eeba76f71c735993)。基础四组 1094 分，六项性能 673.6822 分，LTP 明细合计 31,410，按总分反推计入约 1000 分。比 12 月 25 日提高 2.9585 分，详见[本轮明细](docs/b-user-evidence.md#score-20261227)。

送测源码包含 [#165](https://github.com/Xujunteng/OSKernel2026nailong/pull/165)。该改动收窄 BASIC 兼容条件，改由盘内脚本准备 lmbench 依赖，并调整 LTP 作业超时处理。[本地验证](docs/test-flow-review.md)单独记录执行路径与计时限制。

## 2026-12-25　希冀评测与送测版本

**希冀评测**　团队总分 **2764.7238 分**，对应 GitHub [7744fd4b](https://github.com/Xujunteng/OSKernel2026nailong/tree/7744fd4bfb71aed305f0081cb13ce08a615d6a3f) 和赛事 [GitLab cc814853](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/commit/cc8148533923b457d0a1c8cb4d00a4f03c11d990)。基础四组 1094 分，六项性能 670.7238 分，按总分反推 LTP 计入约 1000 分。详见[分项记录](docs/b-user-evidence.md)。

**版本核对**　当日后续版本 [643004ae](https://github.com/Xujunteng/OSKernel2026nailong/tree/643004ae54b5d9ae85a66288384863fd3e34a986) 与赛事 GitLab `160d5658` 仅更新 README，内核源码与送测版本一致。

## 2026-12-24　文档复核

- 根据保存的 32 行线程记录复算四组延迟，给出复算命令。把平台分项、时钟对照和待验证的边界写入总报告。
- 补全正式构建的工具要求、容器产物导出和启动失败检查。附录增加送测后映射与预读回归入口。未变更内核或产生新的平台成绩。

## 2026-12-24　[设计报告合稿与源码注释 #157](https://github.com/Xujunteng/OSKernel2026nailong/pull/157)

- 将平台、用户程序和存储分稿合为[一份设计报告](docs/design.md)，把 AI 使用与核验放在第七章。保留原始测试记录并增加[索引](docs/README.md)。
- 重写[构建和复现入口](README.md)，补齐[依赖清单](docs/dependencies.md)、Rust 格式配置、裸指针约束与跨模块注释。本次没有新增平台成绩。

## 2026-12-24　正式成绩、送测后的内存改动与报告汇合

**希冀评测**　12 月 24 日平台记录为 **2754.1138**，对应前一天合入 #148 后的 `e295f004`。该轮基础四组 1094 分，六项性能 660.1138 分，按总分反推 LTP 计入 1000 分。较 12 月 23 日高 123.0038 分。两次运行的计时条件有差异，不能将总分差额当作代码优化收益。详见[复核记录](docs/b-user-evidence.md)和[交叉实验](docs/design.md#results)。

- LA64 在进程退出时缩小页表失效范围，批量复制固定的私有页。回收时按映射位图处理连续页，单块对齐读取复用预读窗口。盘尾和写后失效仍按设备边界检查。
- RV64 分批分配 RAM 文件映射描述符，复用末级页表查询。批量分配失败时仍可逐页申请，每页独立持有引用。
- #156 补齐用户程序、Linux 兼容、网络与成绩验证材料。上述 #149 至 #151 的改动在送测之后合入，仍需单独验证。

[源码 15704f92](https://github.com/Xujunteng/OSKernel2026nailong/tree/15704f923ce576e9fd50e08e54451e6938ab7db4) · [#149](https://github.com/Xujunteng/OSKernel2026nailong/pull/149)、[#150](https://github.com/Xujunteng/OSKernel2026nailong/pull/150)、[#151](https://github.com/Xujunteng/OSKernel2026nailong/pull/151)、[#156](https://github.com/Xujunteng/OSKernel2026nailong/pull/156)

## 2026-12-23　双架构等待向量、文件生命周期和送测版本

- #134 至 #136 缩短创建、查询和删除文件的路径，修复 LA64 在指令时钟下的 RTC 等待，并为两端实现 `futex_waitv`。在 `8057545c` 历史盘中，LA64 两套库通过对应样例，RV64 两套库报告 TCONF。详见[平台原始记录](docs/a-platform-evidence.md)。
- #139 至 #145 依次改善短 I/O、本机网络、管道与线程等待、RAM 页复制、路径名检查和定位。#146 至 #148 减少信号操作的重复检查，并分别优化两端的内存填充和 RV64 大块复制。
- #137、#138 引入存储与平台设计、复现实验和源码说明。三个方向各自记录的实验版本见[总报告](docs/design.md)。

[源码 e295f004](https://github.com/Xujunteng/OSKernel2026nailong/tree/e295f0049c99185356e8bb6b9f0e39d308a24db8) · [#134](https://github.com/Xujunteng/OSKernel2026nailong/pull/134)、[#135](https://github.com/Xujunteng/OSKernel2026nailong/pull/135)、[#136](https://github.com/Xujunteng/OSKernel2026nailong/pull/136)、[#139](https://github.com/Xujunteng/OSKernel2026nailong/pull/139)、[#140](https://github.com/Xujunteng/OSKernel2026nailong/pull/140)、[#141](https://github.com/Xujunteng/OSKernel2026nailong/pull/141)、[#142](https://github.com/Xujunteng/OSKernel2026nailong/pull/142)、[#143](https://github.com/Xujunteng/OSKernel2026nailong/pull/143)、[#144](https://github.com/Xujunteng/OSKernel2026nailong/pull/144)、[#145](https://github.com/Xujunteng/OSKernel2026nailong/pull/145)、[#137](https://github.com/Xujunteng/OSKernel2026nailong/pull/137)、[#138](https://github.com/Xujunteng/OSKernel2026nailong/pull/138)、[#146](https://github.com/Xujunteng/OSKernel2026nailong/pull/146)、[#147](https://github.com/Xujunteng/OSKernel2026nailong/pull/147)、[#148](https://github.com/Xujunteng/OSKernel2026nailong/pull/148)

## 2026-12-21　匿名页、回环通信与实时调度

- LA64 在用户根与时限仍有效时重试私有匿名页首次访问，RV64 复用分配器借用检查零页分配条件。内存紧张时仍走常规缺页处理。
- 本机 TCP 减少分段复制和多余唤醒，UDP 调整接收缓冲复用。双架构同步调整 cyclictest 唤醒与 lmbench 路径。[实验条件与代价](docs/a-cyclic-lmbench.md)。

[源码 99018475](https://github.com/Xujunteng/OSKernel2026nailong/tree/99018475bdfafd043d9b3bca430ccda6b67ab548) · [#132](https://github.com/Xujunteng/OSKernel2026nailong/pull/132)、[#133](https://github.com/Xujunteng/OSKernel2026nailong/pull/133)、[#130](https://github.com/Xujunteng/OSKernel2026nailong/pull/130)

## 2026-12-20　文件、内存与网络联合回归

- 修正 RV64 glibc 文件复制脚本超时。补充零设备和空设备的跨页、权限与描述符复用测试，LA64 在满足映射条件时复用 TLB。
- 将本机网络收发、线程和文件 I/O 调整合入同一基线。#131 记录了 #127 和 #129 的联合处理，避免把同一轮计为两次独立提升。

[源码 9a149e31](https://github.com/Xujunteng/OSKernel2026nailong/tree/9a149e3155cc9ba9ae14733b5dc189822e2d4fb2) · [#123](https://github.com/Xujunteng/OSKernel2026nailong/pull/123)、[#128](https://github.com/Xujunteng/OSKernel2026nailong/pull/128)、[#125](https://github.com/Xujunteng/OSKernel2026nailong/pull/125)、[#126](https://github.com/Xujunteng/OSKernel2026nailong/pull/126)、[#131](https://github.com/Xujunteng/OSKernel2026nailong/pull/131)

## 2026-12-19　RV64 线程栈边界

- 在 RV64 线程栈保留保护页，并修正后续内存分配对该范围的处理。该次合入仅覆盖从较大改动中拆出的栈相关部分。

[源码 3b5da3dd](https://github.com/Xujunteng/OSKernel2026nailong/tree/3b5da3dd45c0910611f1ee33067bb9416edc2eab) · [#124](https://github.com/Xujunteng/OSKernel2026nailong/pull/124)

## 2026-12-18　挂载隔离、作业清理与整组时限

- 完善挂载命名空间、文件对象和共享页回收，调整 LTP 作业退出和后续资源复用。延长 LTP 与 lmbench 的整组预算，比较进度时需保留当轮限时。
- 减少 select、身份查询和信号安装的重复开销。[陷入成本记录](docs/a-abc-trap-cost.md)与[夜间回归](docs/a-nightly-ltp.md)分别记录局部开销和整组进展。

[源码 389aa8e3](https://github.com/Xujunteng/OSKernel2026nailong/tree/389aa8e34857cf5bbe4c775f5949853944675673) · [#109](https://github.com/Xujunteng/OSKernel2026nailong/pull/109)、[#119](https://github.com/Xujunteng/OSKernel2026nailong/pull/119)、[#116](https://github.com/Xujunteng/OSKernel2026nailong/pull/116)、[#122](https://github.com/Xujunteng/OSKernel2026nailong/pull/122)、[#121](https://github.com/Xujunteng/OSKernel2026nailong/pull/121)

## 2026-12-17　赛方容器离线构建

- 评测构建复用已安装的工具链，避免在构建时同步开发组件。随后适配赛方容器的离线环境。复现当前版本请使用[工具链文件](rust-toolchain.toml)和[环境说明](docs/environment.md)。

[源码 9ae67ed8](https://github.com/Xujunteng/OSKernel2026nailong/tree/9ae67ed8043dec7a1df5187dc50c851206ee9ccc) · [#108](https://github.com/Xujunteng/OSKernel2026nailong/pull/108)、[#111](https://github.com/Xujunteng/OSKernel2026nailong/pull/111)

## 2026-12-16　辅助卷写入与正式构建检查

- 第三批集成接入独立的可写 ext2、进程回收和更多 LTP 场景，并继续推进 LA64 的 LTP 与 lmbench。比赛盘仍以只读方式使用。
- 缩短双架构正式冷构建，增加 ELF 加载段验证。[LA64 进度与限制](docs/a-la-ltp-lmbench.md)。

[源码 a8ec139a](https://github.com/Xujunteng/OSKernel2026nailong/tree/a8ec139a8601b0ebc7296d4b1f5ed08d23cd8397) · [#103](https://github.com/Xujunteng/OSKernel2026nailong/pull/103)、[#105](https://github.com/Xujunteng/OSKernel2026nailong/pull/105)、[#106](https://github.com/Xujunteng/OSKernel2026nailong/pull/106)

## 2026-12-13　第二批集成与跨模块兼容

- 串联文件表、挂载与独立辅助块设备，修正两端联测中的兼容问题。RV64 扩展任务与内存容量，LA64 补充同步页故障的信号处理。[双块设备复现](docs/a-dual-block.md)。

[源码 8081ccdd](https://github.com/Xujunteng/OSKernel2026nailong/tree/8081ccddd8ee725ae9184b1a74bff585e638b028) · [#71](https://github.com/Xujunteng/OSKernel2026nailong/pull/71)

## 2026-12-09　进程与文件系统的第一批联合验证

- 进程、信号与运行库适配新 VFS 和调度。扩展 procfs、OFD 锁和设备节点，修复 RV64 随机设备读取和硬浮点程序装载，为 lmbench 增加独立预算。[集成记录](docs/integration-2700-stage1.md)。

[源码 6a1e0003](https://github.com/Xujunteng/OSKernel2026nailong/tree/6a1e000311958504e90531ddebdbf1b3ad0206f6) · [#53](https://github.com/Xujunteng/OSKernel2026nailong/pull/53)

## 2026-12-07　盘内脚本与平台等待

- 正式评测路径逐步接入盘上测试脚本、动态装载和线程支持。LA64 修正时钟睡眠、管道等待与单描述符唤醒，推进双库 cyclictest。[文件系统联调](docs/c-20261206-filesystem.md)。

[源码 4b229780](https://github.com/Xujunteng/OSKernel2026nailong/tree/4b2297803f05d304f1007e4c9964a8feb685539f) · [#44](https://github.com/Xujunteng/OSKernel2026nailong/pull/44)

## 2026-12-02　完整脚本运行入口

- 修复正式阶段全量测试运行入口，将单题演练与盘上脚本执行分开。当前发现顺序和脚本分组见[执行器](os/src/disk/suite/official.rs)。

[源码 aad700c1](https://github.com/Xujunteng/OSKernel2026nailong/tree/aad700c12a40c7972b1b5fa131e91e179e7caeef) · [#32](https://github.com/Xujunteng/OSKernel2026nailong/pull/32)

## 2026-12-01　第五轮协同基线

- 合并调度计时、网络底层、熵设备、描述符限制和文件系统工作。根目录的主线集成记录将此前分支工作归入同一快照。[资源限制](docs/b-rlimit-nofile.md)与[文件系统回归](docs/c-round5-integration.md)。

[源码 1554d537](https://github.com/Xujunteng/OSKernel2026nailong/tree/1554d53709c21fc379871ea2cbb5857c19973966) · [#30](https://github.com/Xujunteng/OSKernel2026nailong/pull/30)

## 2026-11-27　评测检出兼容

- 针对平台可能过滤隐藏文件的检出方式，补齐离线构建所需的 Cargo 配置与校验信息恢复。[恢复脚本](scripts/restore_judge_cargo.py)。

[源码 405db35e](https://github.com/Xujunteng/OSKernel2026nailong/tree/405db35ee14913dc031592989440f5babd7b430f) · [#16](https://github.com/Xujunteng/OSKernel2026nailong/pull/16)

## 2026-11-26　可复现源码交付

- 将教学启动、历史盘演练、源码导出与校验清单分开。[四周交付记录](docs/four-week-release.md)保留当时的验收边界。

[源码 c52fbf6e](https://github.com/Xujunteng/OSKernel2026nailong/tree/c52fbf6e5cf064b1b91c5348a28d5a48f2294400) · [#15](https://github.com/Xujunteng/OSKernel2026nailong/pull/15)

## 2026-11-25　双架构盘内双题

- LA64 从单个 write 程序扩展到串行运行 write 与 getpid，接入共享平台。两端以独立内核验证读盘、退出状态与关机。[交付记录](docs/week2-delivery.md)与[读盘复核](docs/c-week2-dual-disk-regression.md)。

[源码 1ddfa63e](https://github.com/Xujunteng/OSKernel2026nailong/tree/1ddfa63eef1a08ce8583be145db0d90103fee12b) · [#9](https://github.com/Xujunteng/OSKernel2026nailong/pull/9)、[#11](https://github.com/Xujunteng/OSKernel2026nailong/pull/11)、[#10](https://github.com/Xujunteng/OSKernel2026nailong/pull/10)、[#12](https://github.com/Xujunteng/OSKernel2026nailong/pull/12)、[#13](https://github.com/Xujunteng/OSKernel2026nailong/pull/13)、[#14](https://github.com/Xujunteng/OSKernel2026nailong/pull/14)

## 2026-11-23　固定 LA64 镜像与首题

- 确定只读历史盘、首题样本和比对方式，为后续两端复跑提供相同输入。[镜像与样本](docs/c-week2-la-fixture.md)。

[源码 271e428e](https://github.com/Xujunteng/OSKernel2026nailong/tree/271e428e185ff7808e8f074dcf26fc7fe6477d13) · [#8](https://github.com/Xujunteng/OSKernel2026nailong/pull/8)

## 2026-11-22　只读磁盘验收

- 在 ch5 基线上合入只读磁盘回归，用盘内字节与宿主导出对照核验读取结果。[验收记录](docs/c-week1-acceptance.md)。

[源码 ec72e63f](https://github.com/Xujunteng/OSKernel2026nailong/tree/ec72e63fe6599f3c269a278c5640c29fdc9470d4) · [#7](https://github.com/Xujunteng/OSKernel2026nailong/pull/7)

## 2026-11-21　RV64 切换到 ch5 并运行盘内首题

- 将 RV64 功能基线迁至 rCore-Tutorial-v3/ch5，运行内嵌教学用户程序并接入历史盘 write 首题。[迁移记录](docs/ch5-migration.md)和[首题边界](docs/b-first-case.md)。

[源码 1c8a8eda](https://github.com/Xujunteng/OSKernel2026nailong/tree/1c8a8edabb50f059f124677525bde76a26b54697) · [#4](https://github.com/Xujunteng/OSKernel2026nailong/pull/4)、[#5](https://github.com/Xujunteng/OSKernel2026nailong/pull/5)

## 2026-11-17　双架构启动

- 建立 RV64 与 LA64 的启动、串口和退出检查。该阶段只能证明早期启动链路，后来的用户程序能力需看后续版本。

[源码 761a5b1a](https://github.com/Xujunteng/OSKernel2026nailong/tree/761a5b1ac93ea7267c34c45869106ad0f9d24489) · [#1](https://github.com/Xujunteng/OSKernel2026nailong/pull/1)

## 2026-11-14　仓库初始化

- 建立仓库并确定项目名称。

[源码 e5846829](https://github.com/Xujunteng/OSKernel2026nailong/tree/e5846829283169a136849d49e98608ac44dbf203) · [初始提交](https://github.com/Xujunteng/OSKernel2026nailong/commit/25f89f1abf53ecb5e74b57d1fd084075bd993600)
