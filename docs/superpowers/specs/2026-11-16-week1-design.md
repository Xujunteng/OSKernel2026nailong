# 第一周 A 启动基线设计

依据：用户明确要求直接实施可运行、可复现、可 review 的 Rust/rCore 基线；背景分享页多次只能读到外壳，无法确认原讨论分工。以下仅覆盖用户授权的公共基础，不推断 B/C 职责。

方案比较：整仓导入 rCore 后续章节会带入进程、内存和文件系统实现，越过本周边界；直接采用获奖内核会隐藏大量团队尚未验证的实现。采用固定 ch1 的入口、链接布局和控制台骨架，缩减为无第三方 crate 的独立启动内核。后续子系统保留给团队按原约定实现。

技术选择（实施者判断）：rCore-Tutorial-v3/ch1 固定 `85fe952a04c4b671fef1beb2f470591ae7ea5123`；沿用 GPL-3.0 并逐文件标注来源；Rust 1.99.1 与本机已有 stable 编译器一致；RISC-V64 `riscv64gc-unknown-none-elf`；QEMU virt、单 hart、128 MiB；OpenSBI 加载 ELF 到 `0x80200000`。本周不宣称覆盖全部赛事架构或评测。

根 Makefile 提供 all/build、run、clean、debug/gdb、smoke、test、check/env。`make all` 生成根目录 `kernel-rv` ELF，名称参考历史官方入口。本届公开技术方案未明确架构、测试分支及版本，需平台补充确认；不生成伪装的 kernel-la。

验收：串口依次包含 `[boot] rust_main`、`[boot] ready`，QEMU 正常关机、返回 0；冒烟器必须拒绝缺标志、panic、非零退出、启动错误及超时，保存真实日志；实际内核注入 panic/hang 验证拒绝路径。原生 Ubuntu 路径为默认；提供必需的 Dockerfile 材料，但未运行的容器不称为已验证。

范围外：页表、用户态、syscall、调度、磁盘/文件系统、LoongArch 移植、正式比赛提交、报名或队友职责分配。完成后只更新个人分支并创建 PR，等待队友 review，不合并。
