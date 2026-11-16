# 背景记录补齐：A 第一周 LoongArch 启动尝试

用户提供完整对话记录后，按原任务继续补齐第一周遗漏。记录只是历史背景，最后一轮四周表优先于较早的粗略建议；本届赛事规则仍以官方原始资料为准。

已确认边界：A 第一周跑通 RV64，并当周尝试 LoongArch 第一行日志，失败须保留命令/日志/卡点；第二周才统一双架构 make all。B 负责教学小程序及基础调用，C 第一周在 Ubuntu 检查 EXT4 镜像；不把这些工作转交 A。reviewer 账号仍未提供。

方案：保留已验证的 ch1 启动骨架，使用同一 Rust crate 和按架构选择的平台模块，新增可选 build-la/run-la/smoke-la/debug-la；默认 all 仍为 RV64，check 增加 LA 编译回归但只启动 RV QEMU。完整 ch5 的进程/用户态底座需与 B 集成，不在本次导入。LoongArch 不移植页表/任务/磁盘，先验证 QEMU 8.2.2 直接加载 ELF、PLV0 物理地址模式、UART 及 GED 关机；这是第一周探路，不能当成完整竞赛架构适配。

技术证据：Rust 1.99.1 已提供 loongarch64-unknown-none；既有 qemu-system-misc 包包含 qemu-system-loongarch64。核对 QEMU v8.2.2 官方 virt.c、cpu.c、tests/tcg/loongarch64/system/boot.S；采用物理入口 0x200000、至少 1 GiB、UART 0x1fe001e0、GED 0x100e001c 写 0x34。不下载往届完整内核或镜像。

- [x] 先写并观察失败：LoongArch ELF 的 e_machine/入口与布局变更重建；冒烟需要匹配架构标志。
- [x] 增加架构入口/平台/链接布局及可选 Make/运行入口，实际编译并运行。失败先定位，再修复；保留首次失败证据。
- [x] RV64 完整 check、LA 真机模拟启动/正常退出、panic/hang/缺工具拒绝路径；干净源码复现。
- [x] 提取背景职责，更新来源、README、交接及 PR 描述，不上传完整私人对话。
- [x] 独立 review，修复重要问题，个人分支提交/发布并更新现有 PR，禁止合并。
