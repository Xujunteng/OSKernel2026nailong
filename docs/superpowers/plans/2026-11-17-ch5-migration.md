# ch5 Migration Implementation Plan

> **For agentic workers:** Use superpowers:executing-plans inline; one final independent whole-branch review. User authorized direct migration and retained PR workflow.

**Goal:** 默认RV工程真实采用固定ch5并能执行教学用户程序；纠正背景偏差并形成持久约定。

**Architecture:** os/user为ch5源码；kernel仅LA启动；根Make与宿主验证统一两架构但分开能力。

**Tech Stack:** Rust1.99.1、Python标准库、QEMU8.2.2/OpenSBI1.7、锁定并vendored的22个crate。

**Spec:** ../specs/2026-11-17-ch5-migration-design.md

## Global Constraints

- 固定ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1，不替换工具版本，不导入上游固件或获奖内核。
- 保留B/C责任，禁止把教学复用当比赛适配/队友已完成；LA只声明启动。
- all产出两个ELF，build=RV ch5，build-la=LA启动；正常/恢复显式FEATURES=和CH5_INIT_APP=forkexec。
- vendor原样保留校验/许可证；生成物只写target/build，不改源；个人分支→PR，不合并。

## Review Focus

- 原ch1开机不能通过ch5验收（真实VM红绿+旧日志拒绝）。
- 任一构建/入口选择/程序ELF改变须真实重建且禁用继承编译环境污染（构建回归）。
- 预期panic/fault/hang仍精确归因，恢复两架构正常产物（14项矩阵）。
- 教学程序输出/等待/退出顺序、非零init退出和缺标志须拒绝（监督器回归）。
- 第三方来源/依赖许可证、AGENTS约定和文档状态与实际实现一致（最终review）。

## Task 1: 导入固定基线与依赖

- [x] 运行新ch5回归，观察旧内核只有boot且错误被放行的RED。
- [x] 原样导入os/user、锁定依赖/vendor，记录源文件哈希与GPL；写AGENTS/contract及纠偏设计。
- [x] 单独提交上游来源与初始导入，保留原有历史，不覆盖共享分支。

## Task 2: 默认构建与运行迁移

- [x] 改造OUT_DIR应用表、默认forkexec入口、Make目标/编译环境；LA保留独立启动。
- [x] 加强RV冒烟用户生命周期要求，保留故障注入与恢复；先RED再GREEN。
- [x] 修正构建/故障回归，验证两ELF、用户ELF更新、链接变化和继承环境。
- [x] 更新README/来源/背景/环境/AI及历史文档说明；运行完整check、14项validate、usertests。

## Task 3: 交付

- [ ] 干净导出、空Cargo缓存与禁网Docker复现，原生/容器源码指纹一致。
- [x] 独立整分支review，修复Important/Critical并跑覆盖回归。
- [ ] 推送个人分支，PR写明ch1纠偏、ch5复用、实际结果和LA/B/C边界；不自行合并。
