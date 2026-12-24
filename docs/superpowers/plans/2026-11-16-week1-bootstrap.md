# 第一周启动基线 Implementation Plan

> **For agentic workers:** 使用 superpowers:executing-plans 在当前会话直接实施。用户已要求持续执行，常规可逆决策无需再次确认。

**Goal:** 建立可验证启动的 Rust/rCore 第一周基线并创建待队友 review 的 PR。

**Architecture:** 小型 no_std RISC-V 内核，入口与链接脚本源自固定 rCore ch1；Python 监督 QEMU 并检查串口与退出状态。

**Tech Stack:** Rust 1.99.1、QEMU 8.2.2、OpenSBI 1.7、GNU Make、Python 3。

**Spec:** ../specs/2026-11-16-week1-design.md

## Global Constraints

- 固定上游 `85fe952a04c4b671fef1beb2f470591ae7ea5123`，保留 GPL-3.0 和来源。
- 仅个人分支 `feat/a-week1-bootstrap`；不更新 main、不合并。
- 本周仅 RISC-V64 单 hart 启动，不承诺比赛功能测试或多架构合格。
- 无构建期联网、无第三方 crate、无大型镜像；提供原生复现与可选 Docker 配置。

## Review Focus

- 成功标志后出现 panic 或非零退出必须拒绝。
- 超时必须杀死被监督的进程组并保留部分日志。
- 缺 QEMU/固件/编译目标时必须清楚失败。
- 清理不能删除源码或外部文件，构建不依赖旧 kernel-rv。
- 不能把历史全国赛版本当成本届区域赛已确认要求。

## Task 1: 最小内核与构建

Files: Cargo.toml、Cargo.lock、rust-toolchain.toml、.cargo/config.toml、kernel/*、Makefile、LICENSE、THIRD_PARTY.md。

接口：`make all` 产生 kernel-rv；`make run` 串口输出两条 boot 标志后关机。

- [x] 先执行缺失入口的 `make smoke` 记录失败。
- [x] 适配固定上游入口/布局，实现 SBI 输出与 reset，清 BSS、显式单 hart。
- [x] `make all`、readelf、实际 QEMU 启动，必须同时验证输出与退出码。

## Task 2: 冒烟与失败路径

Files: scripts/smoke.py、scripts/qemu.sh、tests/test_smoke.py、Makefile。

接口：`python3 scripts/smoke.py --timeout 15 --log build/boot.log -- COMMAND...`；返回 0 仅在正常退出且标志完整时。

- [x] 写真实子进程测试，验证成功、缺标志、panic、非零退出、缺命令、超时；先观察失败。
- [x] 实现进程监督、日志、超时清理，执行 unittest 至通过。
- [x] 用真实 QEMU 注入内核 panic/hang，确认失败，然后恢复正常构建。

## Task 3: 交付与复现

Files: README.md、docs/environment.md、docs/research.md、docs/week1.md、[AI 使用记录（现汇入设计报告）](../../design.md#ai-tools)、Dockerfile、.gitignore。

- [x] 记录本届原始资料、两个获奖作品代码阅读结果、版本与职责边界。
- [x] `make clean && make check`；独立干净源码导出后再次 smoke。
- [x] 独立代码 review，修复重要问题，检查 diff/无产物后提交。
- [x] 通过已授权 GitHub 连接器更新个人分支、创建 PR，保留完整正文；不猜 reviewer。

执行中的补充：增加链接脚本依赖追踪、固定 Cargo 目标与输出目录，均有先失败后通过的构建回归。重要 review 问题已关闭。PR 与人工 review 状态见 docs/week1.md；计划完成不等于赛事正式提交或 PR 已合并。
