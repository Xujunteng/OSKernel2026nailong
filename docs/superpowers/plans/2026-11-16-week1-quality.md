# 第一周质量拓展 Implementation Plan

> **For agentic workers:** 使用 superpowers:executing-plans 当前会话实施；用户已要求直接推进，结束前按 requesting-code-review 做独立审查。

**Goal:** 提升 A 启动基础的故障可诊断性和验收/演示证据质量，不声称获得官方加分。

**Architecture:** 共用致命异常Rust处理器，两架构只提供入口/CSR读取；宿主统一监督、ELF核验和证据导出，视频来自实际命令记录。

**Tech Stack:** 现有 Rust1.99.1/QEMU8.2.2、Python标准库；可选视频导出复用已有 Pillow/FFmpeg；Docker为额外验证路径。

**Spec:** ../specs/2026-11-16-week1-quality-design.md

## Global Constraints

- 不实现用户态/syscall/EXT4/SMP/分页，不改变默认make all的RV契约。
- 个人分支→PR→队友review；不合并/不更新main，不上传私人记录或二进制产物。
- 验证必须识别假成功、保留真实日志、标明源码脏状态、恢复正常内核。

## Review Focus

- 致命异常入口不能依赖损坏的启动栈或执行返回，LA EENTRY需对齐。
- 预期失败不能仅以退出非零判断，必须核对实际诊断或ready后超时。
- ELF机器/入口/可执行PC范围必须对应本次产物；文件损坏要拒绝。
- 报告遇到构建/启动失败仍保留失败证据，不能留下fault/hang内核。
- 视频只显示实际捕获输出；环境阻塞和未验证项不可称为完成。

## Task 1: 致命启动异常诊断

- [x] 写实际两架构非法指令验收，先观察缺失feature/诊断失败。
- [x] 增加独立应急栈、异常入口、共用boot_exception及互斥boot-fault。
- [x] 执行正常check、真实fault/PC核对，确认非预期ready和超时不能冒充成功。

## Task 2: 验收报告

- [x] 写ELF解析/监督/预期失败判定与源码指纹测试，观察失败。
- [x] 提取smoke可复用接口；实现scripts/validate.py及make validate。
- [x] 正常两架构3次启动及失败矩阵，干净源码复现；构建错误/缺工具时报告失败并恢复产物。

## Task 3: 演示与交付

- [x] 实际命令输出生成cast与MP4，检查可播放和关键内容；不上传或提交二进制。
- [x] 验证Docker路径，记录镜像/版本/实际结果或明确阻塞原因。
- [x] 补充评分映射、架构与失败分析、AI说明/复现文档；独立review并修复重要问题。
- 远程交付 gate：推送拓展个人分支并创建新 PR 指向原任务分支，保留源码和证据；实际结果以 GitHub PR 状态为准，不合并。
