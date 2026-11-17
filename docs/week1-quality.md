# A 第一周质量拓展与验收证据

> 历史快照：本文记录2026-11-16的ch1启动/质量验收，**不是当前功能基线**。2026-11-17已迁移ch5；当前复现、能力和分工以README、project-contract.md和ch5-migration.md为准。

日期：2026-11-16。基于第一周启动 PR 的增量拓展，不改变 A/B/C 分工。用户要求继续对照比赛改进，因此选择能在本周实际验证的可靠性、材料与展示工作。

## 与本届评分的对应关系

重新读取官网 `26OS_ZXHNK` 的技术方案页签和公告接口。本次公开公告列表仍为空，不能据此排除群内通知。[20261010 版区域赛技术方案](https://gitlab.eduxiji.net/csc1/csc-os/os2026-regional/os2026-midwest-south-china-region/-/blob/main/2026年操作系统设计赛技术方案-中西部与华南区域赛-20261010.pdf?ref_type=heads) 与首次下载一致，SHA-256 为 `e57af507f7185d260efd669550bbad6c5108296e02f384c58fc0a58fedc8390f`。

| 官方 2.1 评分项 | 本次实际补强 | 边界 |
|---|---|---|
| 代码测试通过率 40% | 两架构非法指令诊断、严格的失败归因、可重复启动矩阵 | 仍无官方测例成绩，启动自检不计作通过系统调用测试 |
| 文档 20% | 本设计/问题分析、可追溯的源码与 ELF 证据、复现说明 | 后续仍需真实程序/进程/文件系统设计及创新说明 |
| 工程规范与注释 20% | 单命令验收、异常应急栈、独立审查和 Docker 实测 | 不承诺任一实现会直接获得分数 |
| AI 使用说明 10% | 更新工具、用途、交互和修改范围 | 团队须人工核对并补客户端可见版本 |
| 演示视频 10% | 从真实命令捕获 asciicast，并导出 MP4 | 只是第一周片段；正式视频需补实际测例，上传百度网盘后在 README 写真实链接 |

未发现“增加任意高级功能自动加分”的条款。第一周不为展示提前导入整套获奖内核，也不伪造测试分组标记。比赛身份、历史参考与待确认问题继续以 [research.md](research.md) 为准。

## 致命启动异常路径

```mermaid
flowchart LR
    A[平台入口：栈、中断、异常向量] --> B[rust_main / BSS 与数据自检]
    B --> C[ready 与正常关机]
    A --> D[同步异常]
    B --> D
    D --> E[切换独立 16 KiB 应急栈]
    E --> F[读取 cause / PC / addr / 原始 SP]
    F --> G[共用 boot_exception：PANIC 串口诊断]
    G --> H[失败关机，禁止返回]
```

- RV64：S-mode 使用 `stvec` 直接模式，读取 `scause/sepc/stval`；原 SP 作为第四参数。正常启动栈 64 KiB，应急栈另占 16 KiB，均 16 字节对齐。
- LA64：PLV0 直接地址模式，ECFG.VS=0，EENTRY 4 KiB 对齐；从 ESTAT 提取 Ecode，读取 ERA/BADV。使用独立应急栈，与普通启动栈不重叠。
- Rust 只格式化诊断并走当前平台的关机接口。两边 `boot-fault` 都执行真实全零非法指令；RV 原因为 2，LA 原因为 13。
- 应急栈不计入清零范围，避免正常栈/异常栈上的帧被清 BSS 破坏。此路径没有上下文恢复、用户态、系统调用、页表、外部中断或 SMP 能力。

硬件依据为 [RISC-V supervisor ISA](https://docs.riscv.org/reference/isa/v20260120/priv/supervisor.html) 和 [LoongArch Volume 1](https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html)（查阅日同上）；未复制获奖作品异常实现。

**当前限制：**异常输出/关机若自身再次异常，会再次使用应急栈；没有单独的重复异常停驻路径。当前已实测的非法指令及正常输出未触发此问题。该路径只保证已验证的早期致命异常诊断；B 接入正式 trap/上下文恢复时，应明确替换向量和栈的所有权，不能直接把它当完整 trap 子系统。

## 一条命令生成证据

```bash
make validate
# 自定义次数与超时，输出只能在 build/ 或仓库外：
python3 scripts/validate.py --repeat 3 --timeout 15 --out build/evidence
```

默认依次执行格式/静态检查/28 项回归、两架构构建，正常各启动三次，再各测 panic、非法指令、ready 后挂起，最后重新构建并启动两架构正常内核，共 **14 项运行验收**。输出：

- `build/evidence/report.json`：源码实际字节指纹、Git commit/dirty、工具版本、ELF 元信息/哈希、每项命令/退出码/耗时/结果。
- `build/evidence/report.md`：可读汇总；同目录保留每项串口与构建日志。
- ELF 检查涵盖架构、头和表的长度、段范围/对齐/地址溢出、入口在可执行文件段内、拒绝 W+X 段。它验证产物结构，不是通用 ELF 安全审计器。

预期失败必须匹配目标架构、到达 Rust 入口，并核对具体原因：panic 的显式提示；fault 的原因码及 PC 属于本次 ELF 可执行范围；hang 的 ready 输出、实际超时与被终止状态。不能只检查退出非零。缺少 QEMU、构建失败或源码中途变化都必须返回失败并保留报告。

所有正常检查/恢复明确传 `FEATURES=`，覆盖环境和父 make 继承的故障开关。恢复构建使用 make -k，某一架构失败仍尝试另一架构。只有重新构建、ELF 哈希核对及两架构正常启动均通过，`restored` 才为 true。无法恢复时保留 false 和错误；手动运行 `make smoke smoke-la FEATURES=` 后再继续开发。SIGKILL/断电无法执行 finally，不作恢复保证。

报告中的源码 SHA 覆盖实际源码文件字节（也包括未提交改动）；忽略 Git 元数据、工具缓存和构建目录，导出源码没有 `.git` 时仍有指纹。时长为宿主/QEMU 墙钟时间，不能用于声明内核性能提升。JSON 与日志是本地工程证据，不是防篡改签名或官方成绩。

## 真实输出演示

```bash
# 只需 Python 标准库：
python3 scripts/record_demo.py --cast-only
# 宿主另需 Pillow、FFmpeg/libx264、fontconfig 和 Noto Sans Mono CJK SC：
make demo
```

脚本实际执行两架构正常冒烟、构建非法指令内核并运行 QEMU、再恢复并启动两架构正常内核。故障核验与验收报告共用 `expected_failure`，错误原因码、错误架构、非法 PC 或超时均拒绝。失败也会尝试恢复正常内核。

`build/demo/session.cast` 为 [asciicast v2](https://docs.asciinema.org/manual/asciicast/v2/) 实际命令输出记录，含源码身份；MP4 为该输出的终端回放，12 fps / 1280×720 / H.264，并非桌面录屏。展示停留时间可用 `--hold` 调整，不把回放时长当作内核执行时间。渲染缺依赖时保留 cast 并返回失败；普通构建和验收不要求这些依赖。视频和日志均忽略，不提交二进制，也未代用户上传网盘。

## 容器与实际验证

容器不是日常开发前提。Dockerfile 使用 Canonical 官方 ECR Ubuntu 24.04 镜像并固定 digest，Rust1.99.1、QEMU8.2.2、OpenSBI1.7、GDB15.1 均固定；普通 apt 基础依赖仍随 Ubuntu 安全更新变化，不宣称镜像位级可重复。构建需要网络，内核运行验收禁用容器网络，见 [环境说明](environment.md)。本机 Docker29.9.3 已从干净 Git 导出实际构建，禁网容器 make validate 返回0：28项回归无跳过、两架构14项运行检查全PASS；恢复产物通过。inspect确认 NetworkMode=none、Mounts=[]；报告导出至 build/docker-evidence，关键版本与原生一致。

## 发现的问题与审查处理

独立审查在隔离源码副本实际复现以下问题：一是 `FEATURES=boot-fault` 会被正常恢复继承，报告过早写 restored=true；二是用真实 `ebreak` 替换非法指令后，演示曾错误接受 RV cause=3。现已显式清空正常构建的 FEATURES，恢复后核验启动，并将演示改为复用完整判据；回归以真实故障变体再次验证。复审又发现 RV 恢复启动失败会短路 LA 恢复，现使用 make -k 确保另一架构仍尝试恢复，且整体保留失败状态；隔离包装器令第三次 RV QEMU 退出 7 后，LA 已重新构建并正常启动。另用独立 ELF fixture 补齐头大小、非二次幂对齐与 64 位地址溢出拒绝测试。应急栈重复异常限制明确保留供后续 trap 工作接管。

## 实际执行记录

| 验证 | 结果 |
|---|---|
| `make check lint-la` | 28 项回归、格式、两架构 Clippy 与 RV 冒烟通过 |
| `make validate FEATURES=boot-fault` | 父 make 故障开关不污染正常流程；14 项全通过 |
| 隔离副本将 RV 非法指令换为真实 `ebreak`，执行 cast-only | cause=3 被拒绝，脚本返回失败，随后两架构正常恢复 |
| 隔离包装器仅令恢复时 RV QEMU 退出7 | 脚本失败但 LA 仍正常恢复，不留下 LA 故障内核 |
| QEMU 指向不存在路径后执行验收 | 返回失败，JSON保留错误，restored=false，不冒充已验证恢复 |
| 从 `/tmp` 以绝对路径执行 cast-only | 通过；runner 不依赖调用者工作目录 |
| Docker 干净导出构建 + 禁网 `make validate` | 退出0，28项测试无跳过、14项运行检查全通过 |

独立代理复审未发现剩余 Critical/Important；重复异常停驻列为上述明确限制。人工队友 review 仍是集成前置条件。最终原生/容器报告、cast/MP4 保留于本地构建目录及交付输出目录，不将生成物入 Git。

## 交接与下一周优先级

A 本次只增加启动可诊断性、验证工具和材料。B 仍负责教学用户程序与系统调用需求；C 仍负责 Ubuntu 检查 EXT4 镜像，本次没有实现或接管这些工作。`rust_main`、根产物名、默认 RV `make all` 和 LA 独立探路入口保持原契约。

下一周建议先由团队核实区域赛平台绑定的测试提交、两架构计分与工具版本；A 按确认后的接口完善双架构统一构建和正式 trap 交接，B/C 各自推进首个真实测例与磁盘接口。代码通过率占 40%，真正提升这部分需要真实程序与系统调用语义；本次报告/视频可持续复用来记录这些结果，不代替功能实现。

拓展分支 `feat/a-week1-quality` 的 PR 以 `feat/a-week1-bootstrap` 为基线，依赖第一周 PR。两者均需队友 review 后按顺序集成；不自行批准、合并或更新 main。reviewer 账号未知，未猜测指定。
