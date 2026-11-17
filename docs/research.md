# 第一周调研：赛事、参考作品和基线

查阅日期统一为 **2026-11-16（Asia/Shanghai）**。只为第一周环境与启动决策收集证据。下面的“待确认”不是已放宽的规则。

## 赛事身份与原始资料

原始入口 [TYPE=26OS_ZXHNF](https://os.xtnl.org.cn/#/index?TYPE=26OS_ZXHNF) 的官方公开 getmatch 响应显示 **功能挑战赛道**。内核路线对应 [TYPE=26OS_ZXHNK](https://os.xtnl.org.cn/#/index?TYPE=26OS_ZXHNK)，其公开响应显示 **2026 年、中西部与华南区域赛、内核实现赛道、stage=初赛**，并指向 [希冀比赛页面](https://course.educg.net/pages/contest/contest.jsp?contestCID=0&contestID=z0ZUSt-KKQQ&my=false)。没有操作报名或切换用户赛道；正式参赛选择请团队在平台核对。

官网是 Vue 应用，文本抓取只得到 noscript。为避免套用搜索摘要，直接读取官网页面所用的公开接口：POST `/index.do`（`op=getmatch&type=26OS_ZXHNK`）、POST `/news.do`（`op=tablist`，title 为上述完整赛名）。只读取公开资料，不使用账户凭据；技术方案链接来自其“章程与技术方案”页签。`op=indexnews` 当次返回空公告列表，不能据此断言不存在群内补充通知。

- [区域赛章程，20261010 版](https://gitlab.eduxiji.net/csc1/csc-os/os2026-regional/os2026-midwest-south-china-region/-/blob/main/2026年操作系统设计赛章程-中西部与华南区域赛-20261010.pdf?ref_type=heads)：下载文件 7 页；该 PDF 文本层不可提取，时间安排与对象由希冀对应页面的可读章程和官网字段交叉核对。
- [区域赛技术方案，20261010 版](https://gitlab.eduxiji.net/csc1/csc-os/os2026-regional/os2026-midwest-south-china-region/-/blob/main/2026年操作系统设计赛技术方案-中西部与华南区域赛-20261010.pdf?ref_type=heads)：已下载并读取全部 3 页，渲染核对第 2 页提交与开源条款。
- [对应区域赛可读章程页面](https://course.educg.net/pages/contest/contest.jsp?contestCID=0&contestID=z0ZUSt-KKQQ&my=false&tabDocID=9365475)：区域赛独立于全国赛。报名自 2026-10-10 至 12-27；题目/指标 10-16 发布；作品于 12-27 前提交，12-28 至 2027-01-15 评审，2027-01-18 公布。官网字段的期间亦为 10-10 至 12-27。本周属于开发提交期，不采用全国赛六月截止日。
- 官网内核页签直接给出的 [内核报名及提交指南](https://gitlab.eduxiji.net/csc1/csc-os/os2026/-/blob/main/2024操作系统内核赛报名及提交指南.pdf)：文件名为 2024，当前页仍引用，流程性内容可参考；没有把文件年份当成本届技术版本。

## 已确认要求

| 项目 | 本届区域赛原始资料的结论 | 本周处理 |
|---|---|---|
| 编程语言 | 技术方案 4.2 不限制语言 | Rust/rCore，非绑定 C 工具链 |
| 工程提交 | 3.1.1 要完整源码、注释、编译辅助文件和 Docker 环境配置，要求平台有效测试成绩 | 提供完整最小工程与 Dockerfile；本周没有平台成绩，不宣称完成正式提交 |
| 设计文档 | 设计、重点、问题及解决方法、AI 工具名称/版本/用途/主要提示或交互方式 | docs/week1.md、ai-usage.md、环境/来源文档 |
| 演示 | 视频上传百度网盘并在 README 给链接 | 质量拓展已提供真实命令回放生成器，本地视频待团队补正式测例/上传；不伪造网盘链接 |
| 开源复用 | 3.2 允许参考/使用 GPL 等代码；设计文档和源文件头必须明确来源并遵守许可证；成绩公布后公开代码、文档、视频 | LICENSE、THIRD_PARTY.md、逐文件来源头；仓库目前私有，后续公开由团队处理 |
| 平台 | 官网要求 GitLab 项目开发/链接评测，HTTPS 推拉，不支持 SSH | 现在只做用户指定 GitHub PR；尚未接入赛事 GitLab |
| 评分 | 2.1：代码通过率 40%、文档 20%、工程规范与注释 20%、AI 说明 10%、视频 10% | 第一周同步记录文档与验证，不只交代码 |

## 评测资料：历史参考与待确认项

实际检查了官方 [testsuits-for-oskernel](https://github.com/oscomp/testsuits-for-oskernel)、[自动评测仓库](https://github.com/oscomp/autotest-for-oskernel) 和 [测例说明协作文档](https://github.com/oscomp/oskernel-testsuits-cooperation)。不能仅凭“官方组织下的最新分支”就判定它属于本届区域赛。

| 资料 | 实际读到的要求 | 适用性 |
|---|---|---|
| [pre-2025 README](https://github.com/oscomp/testsuits-for-oskernel/blob/8b58dd16d26d30f7c74d48d5832d870d3051b703/README.md) | `make all` 生成 ELF `kernel-rv` 和 `kernel-la`；RV64 + LoongArch64；QEMU 9.2.1；EXT4 无分区镜像、测试脚本和分组标记；12 组测例；Rust nightly-2025-01-18；主动关机 | 明确为 **2025**，仅历史接口参考。采用 root Makefile、ELF 名称、串口判定和主动关机；LA 是本周可选启动探路，未宣称满足该完整评测要求 |
| [testsuits main README](https://github.com/oscomp/testsuits-for-oskernel/blob/02ed4fcb056d114f8e3d8b39106b0f79fc2f9170/README.md) | RV64/K210、FAT32 与早期 syscall 测例 | 旧资料，不能将它当 2026 默认测试集 |
| [final-2026](https://github.com/oscomp/testsuits-for-oskernel/tree/b5ec6ef8497e1818cbdec3b54bb722f036e57972) | 存在该全国决赛分支；官方分支列表中没有 pre-2026 | 分支存在不等于区域赛采用，不下载其大型镜像或提前实现决赛功能 |
| [autotest README](https://github.com/oscomp/autotest-for-oskernel/blob/main/README.md) | 容器 `zhouzhouyi/os-contest:20260510`，却仍链接 `pre-20250615` 的 rv/la 镜像；从提交目录构建并监督串口 | 日期混用，未建立本区域赛绑定；本周不执行，也不默认安装 Docker |

**待通过本届比赛平台/官方技术支持确认：**实际评测任务/测试仓库固定分支与提交；是否必须 RV64+LoongArch64、各架构计分方式；make 产物名与全套 QEMU 参数；固件、Rust、QEMU 版本；磁盘镜像格式/发布地址/校验值；是否联网构建、时限/内存/SMP 配置，以及最新公告覆盖关系。公开技术方案的 4.1 只描述托管、生成和加载基准程序，没有给出以上细节。官方支持入口见官网，QQ群 1043068079；本次未代用户发消息。

本周实际覆盖 RV64 单 hart 主线，以及补充背景后 A 完成的 LA64 单核直接 ELF 启动探路（见 docs/background-alignment.md）。原讨论最后安排将统一双架构 make all 放在第二周；目前采用独立 build-la/smoke-la。官方是否强制双架构仍待平台确认，不能用本周启动 PASS 代替完整架构适配或系统调用/性能分数；kernel-la 是真实 LoongArch ELF，并非重命名 RV 文件。

## 两个可访问的优秀作品

选择依据是用户指定的 [官方获奖作品汇总](https://github.com/oscomp/os-competition-info/blob/main/os-kernel-winners.md)。部分 2024/2025 获奖 GitLab 地址跳转登录或无法访问，因此最终阅读下面两个项目。获奖身份依据官方列表，代码内容依据作者可访问仓库；没有声称所有镜像 HEAD 与当年获奖提交完全相同，也没有在本周尝试构建这些完整内核。

### Maturin，清华大学，2022 一等奖

官方条目指向 [scPointer-812](https://gitlab.eduxiji.net/educg-group-14239-914332/scPointer-812)，当次无法读取；作者仓库 [scPointer/maturin](https://github.com/scPointer/maturin) 的队名、学校、初赛文档一致。阅读固定 HEAD `989b54188ae91c7d44105aa4025bc79438019066` 的 README、`doc/操作系统设计赛 - 初赛文档.md`、`doc/依赖库和引用文件说明.md`、根/内核 Makefile、`kernel/src/main.rs`、`kernel/src/arch/riscv/mod.rs` 与 workflow。

工程把原样依赖、修改依赖和自写模块分开；设计文档具体解释 rCore trap、页表和文件系统的继承与变化。README 还直接指出根 Makefile/内核 Makefile 的能力不同，及离线构建缺库的排错方法。其入口建立 hart 栈和初始页表后进入 start_kernel，属于比教学 ch1 完整得多的内核。

**本周采用：**所有常用入口统一放根目录，避免队友猜工作目录；无 crate 依赖使离线构建可验证；逐文件记录来源和改动。**不采用：**现成页表、内核态中断、syscall 或文件系统实现，避免越界及理解债。

### UMI / PLNTRY，西安交通大学，2023 特等奖

[官方条目仓库](https://gitlab.eduxiji.net/PLNTRY/OSKernel2023-umi) 明确说明 GitHub 镜像为 js2xxx/umi。阅读 [作者镜像](https://github.com/js2xxx/umi) 固定 HEAD `da57a57c52d695348051e7306103f620ed6010bc` 的 README、最终 `设计文档.pdf`（尤其架构/代码组织）、Makefile、`mizu/kernel/src/main.rs` 与 CI 配置。

设计把 dev、lib 和 kernel 的模块边界写入文档；内核入口依次初始化设备、FS 并运行测例。Makefile 将 ROOTFS/SBI/BOARD 作为运行输入，串口日志独立存入 debug；CI 把格式、静态检查、编译和测试分别运行。这些组织方式帮助定位固件、内核和测试失败分别发生在哪一层。异步调度、SMP、VFS 和网络设计超出本周。

**本周采用：**构建/运行分层、SBI 可替换、保留串口和 GDB 证据，fmt/lint/test/smoke 的统一检查入口。**不采用：**整套异步框架、任务窃取或大量外部模块。两项目的任何源码均未复制。

## rCore 教学基线选择与差距

上游 [rCore-Tutorial-v3/ch1 固定提交](https://github.com/rcore-os/rCore-Tutorial-v3/tree/85fe952a04c4b671fef1beb2f470591ae7ea5123)，提交日期 2026-07-03。先阅读完整的入口、链接脚本、main、console、SBI、panic，再在 `/tmp` 对该提交独立编译并用相同 OpenSBI/QEMU 启动，实际看到 `[kernel] Hello, world!` 并正常关机。随后仅适配最小骨架到团队仓库，实际再次验证。没有直接依赖会漂移的 `ch1` 或 `master`。

选择 ch1 是因为本周 A 目标是 boot 链和工程基础；完整后续章节/获奖内核会提前引入队友模块。补充记录显示历史最终建议团队从 ch5 发展程序功能，本次保留已验证的 ch1 启动支线，并明确与 B 的程序运行工作衔接，不伪称已导入或运行完整 ch5。上游稳定编译器已可工作，故固定到本机现有 Rust 1.99.1；移除 log/sbi-rt 依赖并按 [SBI 原始 ABI](https://github.com/riscv-non-isa/riscv-sbi-doc/blob/master/src/ext-sys-reset.adoc) 实现两个调用。修改明细见 THIRD_PARTY.md。

教学 ch1 只有 S-mode 入口、段初始化和输出/关机。竞赛仍需补齐用户态 ELF/ABI、异常与系统调用、地址空间/页帧、任务/进程、文件与设备、测试集要求的语义和 LA 后续完整平台适配。教学 easy-fs 也不能未经核对就替代历史评测的 EXT4 镜像。本周不把高级功能提前导入，不输出冒充官方评分标记的假测例结果。

同日质量拓展再次读取官网页签/公告及技术方案，PDF 与首次下载一致（SHA 见 docs/week1-quality.md）。未找到任意功能自动加分条款；依据上述实际权重补强材料与可靠性，不把本地异常测试当官方通过率。
