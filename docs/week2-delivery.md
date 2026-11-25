# 第二周双架构联测与交付

同一源码可生成默认 RV ch5 和 LA 基础启动 ELF，也可显式构建从固定历史原盘运行 `write`、`getpid` 的双题内核。

## 设计与分工

| 路径 | 文件与验证 |
| --- | --- |
| RV | `os/src/task/disk_batch.rs` 在引导栈上复用 C 的 EXT4 读入两份已审计 ELF，校验长度和 SHA-256，再用 rCore ch5 的任务构造器准备两个地址空间。每次只入队一个任务。PID 1 退出 0 后才启动 PID 2，第二题退出 0 后关机。两个内核栈保持到关机，避免释放正在切换的栈。 |
| LA | `kernel/src/la/` 提供 4 KiB 页表、地址范围检查、同步 trap、BAR/MMIO 和 DMA。B 的装载、syscall 和串行退出策略沿用，其初始栈根据运行页大小写入 `AT_PAGESZ`。C 的 EXT4 仍经只读块设备读取。 |
| 宿主 | `scripts/firstcase.py` 和 `scripts/la_firstcase.py` 校验原盘和来宾读取的 ELF，匹配真实用户输出、两个退出码和最终关机。回归脚本分别保留串口和 JSON。 |

当前只运行两题固定样本。真实镜像验收覆盖单核、读盘、用户态运行和关机。Linux 完整 ABI、其他测例组和正式成绩按后续赛事评测确认。

## 构建和复跑

Ubuntu 原生环境使用仓库固定的 Rust 与 QEMU。历史原盘 `pre-20250615` 的来源与摘要分别记录在 `tools/firstcase-fixture.json` 和 `tools/loongarch-firstcase-fixture.json`。压缩包解压后各为 4 GiB。 [历史镜像发行页](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615)

```sh
make -j2 all
make build-disk-kernels
make validate
make smoke-week2 SD_IMAGE=/path/sdcard-rv.img LA_IMAGE=/path/sdcard-la.img TIMEOUT=30
```

`make all` 保留默认教学与平台启动入口。双题 ELF 位于 `build/disk-kernels/kernel-rv` 和 `build/disk-kernels/kernel-la`。`make smoke-disk-kernels` 直接启动这两个交付文件，并在报告中记录实际启动 ELF 的 SHA-256。`make smoke-week2` 同时复跑 RV 和 LA 独立读盘、两架构双题、LA 平台探针和默认启动。LA 读盘需要宿主 `debugfs`，参见 [C 的读盘回归](c-week2-dual-disk-regression.md)。团队容器可按环境说明建立。工具链预备完成后，Cargo 构建使用 vendor 与锁文件。 [容器与环境说明](environment.md)

两架构双题验收都应显示 PID 1 的 `write` 和 PID 2 的 `getpid`，各自退出 0 后再关机。RV 双题结果位于 `build/rv-two-cases/`。LA 双题命令输出该次独立目录 `build/la-two-cases-*/`。选择同一干净提交的两份报告制作本地演示。

源码归档和 Docker 镜像运行带盘联测时需要 QEMU、两张外部原盘及宿主 `debugfs`。无 Git 元数据时，验收报告记录实际源码 SHA-256，提交与工作区状态留空。演示脚本需要同一干净 Git 提交的两份原生报告。

```sh
python3 scripts/record_demo.py --rv-run build/rv-two-cases \
  --la-run build/la-two-cases-实际目录 --out build/disk-demo
```

演示目录包含 `demo.mp4`、`session.cast` 和元数据。视频展示真实串口选段和实测退出，字幕时间为回放时间。正式网盘链接由上传后生成。

## 合并演练

2026-11-23 以 `main@271e428`、#9 的 `fb607ee`、#11 的 `309aa4b` 和 #10 的 `99466ee` 做了本地演练。#9 和 #11 的合并树通过双架构默认启动、LA PCI/PLV3 和真实磁盘首题验收。加入 #10 后，LA 首题、双题和默认启动仍通过。保留提交祖先时，继续加入 #12 可得到现有集成分支的同一源码树。

另用相同源码模拟压缩上游提交。后续合并在 `Cargo.toml`、LA 平台及用户态相关文件出现冲突。团队确定合并方式后，应按新的上游提交重新核对差异并复跑。 [PR #9](https://github.com/Xujunteng/OSKernel2026nailong/pull/9) · [PR #10](https://github.com/Xujunteng/OSKernel2026nailong/pull/10) · [PR #11](https://github.com/Xujunteng/OSKernel2026nailong/pull/11) · [PR #12](https://github.com/Xujunteng/OSKernel2026nailong/pull/12)

## 本届区域赛材料

2026-11-23 核对公开入口 `26OS_ZXHNK`，对应中西部与华南区域赛内核实现初赛，公开页面显示提交期至 12 月 27 日。本仓库提供源代码、环境配置、设计、复用声明、AI 说明和本地演示。项目的正式 GitLab 地址、平台实际测试版本与成绩，以及演示网盘链接，依赖参赛账号和上传。 [赛事官网](https://os.xtnl.org.cn/#/index?TYPE=26OS_ZXHNK) · [希冀赛道页](https://course.educg.net/pages/contest/contest.jsp?contestCID=0&contestID=z0ZUSt-KKQQ&my=false&tabDocID=9365475)

## 公开脚本接口演练

公开仓库固定版本 `d1bb3a3c` 执行根目录的 `make all`，使用根目录的 `kernel-rv`、`kernel-la`。它挂载从测试镜像解出的可写后端，RV 采用 QEMU 的 `-bios default`。此接口用于本地演练，本届区域赛实际配置待参赛平台确认。 [构建入口](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/prework.py#L40-L62) · [QEMU 启动](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/run_qemu.py#L56-L135)

```sh
NAILONG_BUILD_PROFILE=historical-disk make all
```

这一构建配置把两份固定历史盘双题 ELF 发布到根目录。若在独立的源码导出目录中复现评测器的裸 `make all`，可在该目录添加以下 `GNUmakefile`。开发默认配置仍用 `make all NAILONG_BUILD_PROFILE=development`。

```make
NAILONG_BUILD_PROFILE ?= historical-disk
include Makefile
```

两种 VirtIO 驱动只发读请求，设备提供 `VIRTIO_BLK_F_RO` 时才协商该特性。`readonly=` 串口字段记录设备特性。两架构用公开脚本启动参数和历史原盘副本在断网 QEMU 8.2.2 环境中完成双题，启动前后整盘 SHA-256 一致。RV 的 `-bios default` 串口显示 OpenSBI 1.3。`make smoke-week2` 继续验证设备只读挂载。公开 LA 参数添加 VirtIO 网卡，精简 Ubuntu 环境需单独提供 `ipxe-qemu` 的 `efi-virtio.rom`。该 ROM 只供 QEMU 加载，源码包不包含它。 [Ubuntu ipxe-qemu](https://packages.ubuntu.com/noble/ipxe-qemu)

LA 双题按公开解析器的格式界定 `basic-musl` 组，内核的 `getpid` 陷入诊断在用户输出结束后记录。对两架构的真实分组串口运行固定版 BASIC 脚本，`write` 与 `getpid` 各自通过其检查，覆盖范围为已经执行的两个程序。 [分组解析](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/run.py#L221-L254) · [BASIC 判题脚本](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge/judge_basic-musl.py)
