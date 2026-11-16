# OSKernel2026nailong

第一周 A 的 Rust/rCore 启动基线：RISC-V64 主线，加上 LoongArch64 可选启动探路；均为单 hart、QEMU virt、串口输出后关机。
目前没有用户态、syscall、页表、调度器或文件系统，尚未运行比赛测试，也不代表已经满足全部赛事要求。

赛事为 **2026 中西部与华南区域赛**。原链接 `26OS_ZXHNF` 是功能挑战；与当前内核路线对应的入口是 [26OS_ZXHNK](https://os.xtnl.org.cn/#/index?TYPE=26OS_ZXHNK)。规则、历史参考和待确认事项见 [调研记录](docs/research.md)。GitHub 用于团队协作，正式赛事要求的 GitLab 提交需另行接入。

## 快速复现（Ubuntu 24.04）

```bash
git clone https://github.com/Xujunteng/OSKernel2026nailong.git
cd OSKernel2026nailong
git switch feat/a-week1-quality
rustup toolchain install 1.99.1 --profile minimal --component rustfmt,clippy --target riscv64gc-unknown-none-elf,loongarch64-unknown-none
python3 scripts/setup_ubuntu.py
make check
make lint-la smoke-la
```

私有仓库需使用团队已授权的 GitHub 认证。`setup_ubuntu.py` 仅下载并校验 Ubuntu 官方包到 `.tools/`，不需要 sudo、不升级系统；已有可用 QEMU/OpenSBI 时可跳过。首次准备环境需要网络，之后构建为 `--locked --offline`，没有 crates.io 依赖。其他安装方式、版本表和排错见 [环境说明](docs/environment.md)。

成功时应看到真实内核输出，然后 QEMU 退出且冒烟器显示 PASS：

```text
[boot] rust_main hart=0 dtb=0x87e00000
[boot] arch=riscv64
[boot] bss/data ok
[boot] ready
PASS: kernel booted and shut down; log: build/boot.log
```

DTB 地址可能随固件/内存配置变化；单纯看到 OpenSBI 标题不算内核启动成功。LoongArch 应输出 `arch=loongarch64`；冒烟器按架构核对，不能用另一个内核的日志充数。LoongArch 用直接 ELF 启动，不使用 OpenSBI。

## 常用入口

| 命令 | 行为 |
|---|---|
| `make` / `make all` / `make build` | 离线 release 编译，生成根目录 ELF `kernel-rv` |
| `make run` | 构建并直接运行 QEMU，内核自检后关机 |
| `make smoke` | 构建、15 秒超时、检查标志/顺序/panic/退出码，保存日志 |
| `make test` | 冒烟器、链接布局、故障诊断、ELF/证据与环境覆盖回归（28 项） |
| `make check` | rustfmt、Clippy、测试、真实 QEMU 冒烟 |
| `make validate` | 两架构 14 项运行矩阵、失败归因、恢复正常内核，生成 build/evidence 报告 |
| `make demo` | 捕获真实命令并导出终端回放视频（需可选 Pillow/FFmpeg/字体） |
| `make debug` | 构建并暂停 QEMU，GDB 只绑定 127.0.0.1:1234 |
| `make gdb` | 在另一终端连接，设置 rust_main 断点；输入 `continue` |
| `make env` | 打印 Rust、目标、Python 与 QEMU 路径信息 |
| `make clean` | 删除本工程构建产物和 build 日志，保留 `.tools/` |
| `make build-la` / `make run-la` | 可选 LA64 编译/直接运行，生成 ELF `kernel-la` |
| `make lint-la smoke-la` | LA64 Clippy、真实启动及关机，默认日志 build/boot-la.log |
| `make debug-la` / `make gdb-la` | LA64 暂停/调试，使用 127.0.0.1:1235 |

按背景最终四周表，本周先探路 LA；默认 `make all` 仍只生成 kernel-rv。第二周再按官方评测规格与团队接口统一双架构入口，不将本周可选探路宣称为完成该后续任务。

本机用户目录的调试器可用：

```bash
LD_LIBRARY_PATH="$PWD/.tools/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" make gdb GDB="$PWD/.tools/usr/bin/gdb-multiarch"
```

可覆盖 `QEMU=/path/to/qemu-system-riscv64`、`SBI=/path/to/fw_dynamic.bin`、`TIMEOUT=30`、`LOG=build/custom.log`；`SBI=default` 交由系统 QEMU 寻找固件。运行器固定单 hart；不支持以改一个参数声称支持 SMP。

## 验证失败路径

```bash
make smoke FEATURES=boot-fault LOG=build/fault.log
make smoke FEATURES=boot-panic LOG=build/panic.log
make smoke FEATURES=boot-hang TIMEOUT=1 LOG=build/hang.log
make smoke QEMU=/nonexistent/qemu LOG=build/missing-qemu.log
make smoke SBI=/nonexistent/firmware LOG=build/missing-firmware.log
make smoke-la FEATURES=boot-panic LA_LOG=build/la-panic.log
make smoke-la FEATURES=boot-hang TIMEOUT=1 LA_LOG=build/la-hang.log
make check FEATURES=
make lint-la smoke-la FEATURES=
```

前七条必须失败；最后两条恢复并验证正常内核。`ready` 后未正常退出仍判失败，超时会终止整个被监督进程组。失败注入 feature 不用于赛事提交。`boot-fault` 输出真实 cause/PC/addr/SP 后失败关机；这是早期致命异常诊断，不是用户态 trap。

新增的 [质量拓展与验收说明](docs/week1-quality.md) 包含评分依据、异常路径、失败修复与交接边界。`make validate` 自动清空继承的故障 FEATURES；报告核对源码/工具/ELF，任何失败仍保留日志。视频目前是本地第一周片段，尚未上传百度网盘，不虚构正式演示链接。

## 工程与协作

- `kernel/`：两架构入口/布局、RV SBI 或 LA UART/GED 平台、共用控制台和 rust_main。
- `scripts/`、`tests/`：宿主运行与冒烟监督；`tools/`：环境包版本和校验值。
- [上游声明](THIRD_PARTY.md)、[许可证](LICENSE)：固定基础版本与逐文件修改。
- [第一周交接](docs/week1.md)：完成证据、接口、限制和下一周建议。
- [背景对齐](docs/background-alignment.md)：从补充记录提取的 A/B/C 职责、ch5 调整与 LA 实际探路记录。
- [AI 使用说明](docs/ai-usage.md)：按本届区域赛技术方案要求留档。
- `Dockerfile`：固定官方 Ubuntu digest 与关键工具版本，容器复现及实际验证记录见环境说明；原生开发仍可独立使用。

所有改动走“个人任务分支 → PR → 队友 review → 合并”。禁止直接 push main、提交密钥/产物/镜像或自动合并。遵循已从背景核对的 A/B/C 边界；本周接口变更及待确认问题写在交接文档。
