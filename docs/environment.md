# 开发环境与排错

查阅及实测：2026-11-16，Ubuntu 24.04.5 LTS，x86_64，Git 2.43.0，初始可用磁盘约 128 GiB。未安装开发虚拟机；初次启动验收未使用 Docker，质量拓展时本机已有 Docker 29.9.3，随后另行验证容器。

| 组件 | 本周固定/实测版本 | 说明 |
|---|---|---|
| Rust / Cargo | 1.99.1 / 1.99.1 | rustc `58cf8f9c3`；与机器已有 stable 相同，额外安装明确版本名供 rustup 复现 |
| 目标 | riscv64gc-unknown-none-elf、loongarch64-unknown-none | Rust 自带 core 与 rust-lld，无需交叉 GCC、rust-src 或 cargo-binutils |
| QEMU | 8.2.2，Ubuntu `1:8.2.2+ds-0ubuntu1.18` | RV virt 128 MiB、LA virt 1 GiB、单 hart；仅本地基线，不声称是本届评测固定版本 |
| OpenSBI | 1.7，Ubuntu `1.7-1~24.04.1` | 使用 generic/fw_dynamic.bin；串口确认版本、SRST 与 legacy 可用 |
| GDB | gdb-multiarch 15.1 | Ubuntu `15.1-1ubuntu1~24.04.1`，命中 rust_main 断点 |
| Make / Python | GNU Make 4.3 / Python 3.12.3 | 标准库脚本，不需 pip |

内核构建无第三方 crate，Cargo.lock 随源码提交。上游 ch1 独立编译验证时才下载过 log/sbi-rt 等依赖，它们不是本工程构建前提。rustup 安装固定编译器时工具自身自动从 1.29.2 更新到 1.29.3；没有切换系统默认 stable 或升级编译器。

## 安装选择

优先复用已工作的 Rust、QEMU 与 OpenSBI。先运行 README 的 rustup 命令，再选一种宿主工具准备方式：

1. `python3 scripts/setup_ubuntu.py`：本次采用。版本与 SHA-256 来自实际下载的 Ubuntu 官方 `.deb`，在 tools/ubuntu-packages.lock。包仅解压到 `.tools/`；已有缓存仍逐包校验。仅支持 Ubuntu 24.04 amd64。依赖 apt 本地索引仍包含固定版本，且复用宿主已有基础动态库。
2. 团队机器允许系统安装时：`sudo apt-get update`，再 `sudo apt-get install --no-install-recommends make python3 git qemu-system-misc opensbi gdb-multiarch`。这会采用其软件源当时版本；用 `qemu-system-riscv64 --version` 与实际串口输出记录差异后跑 `make check`。

固定旧版被软件源清理时，helper 会明确失败，不静默换包；使用 Ubuntu 官方归档找相同 SHA 的包，或由团队另开 PR 更新版本与验证记录。新机器如仍缺动态库，可用 `ldd .tools/usr/bin/qemu-system-riscv64` 定位，优先采用上面的 apt 系统安装方式；不要盲目下载第三方固件。

`.tools/`、`target/`、`build/` 与 kernel-rv 均不提交。首次工具准备需网络，`make` 本身不联网。

## 容器配置

本届技术方案要求提供 Docker 配置文件，原生开发仍独立可用。基础镜像来自 [Canonical 官方 ECR](https://gallery.ecr.aws/ubuntu/ubuntu)，参见 [官方 registry 说明](https://ubuntu.com/docs/oci-registries/oci-how-to/getting-started/)。固定摘要为 `public.ecr.aws/ubuntu/ubuntu:24.04@sha256:c7961894220d8080d1cfe3e885299049fe90eed4715f78ff9a9a784e5d800359`（2026-11-16 拉取核对）；关键工具版本见 Dockerfile。apt 基础库仍随安全更新变化，不保证整个镜像位级一致。

从干净提交导出源码作为上下文，避免缓存或宿主工具混入：

```bash
git archive HEAD -o /tmp/nailong-context.tar
docker build --build-arg SOURCE_REV="$(git rev-parse HEAD)" -t nailong-week1 - < /tmp/nailong-context.tar
docker run --rm --network=none nailong-week1 make validate
```

默认 CMD 为 `make check`；`make validate` 额外执行 LA 和完整失败矩阵。构建镜像需网络，测试容器无须联网或挂载宿主目录/设备。镜像内没有宿主 `.tools/`、Cargo 缓存或 `.git`；报告以源码指纹识别导出内容，commit 显示不可用，镜像 revision 标签单独记录导出提交。

本机 DockerHub 镜像代理曾对 `ubuntu:24.04` 返回 `insufficient_scope`；因此使用上面的 Canonical 官方 ECR 地址，未更改 daemon mirror 或账户权限。首次无代理容器构建在 Rust 下载处停滞，本机官方服务器可经已有 localhost 代理访问；构建时使用下列临时选项，代理值不写入文件或镜像 ENV：

```bash
# 仅当已有代理绑定宿主 localhost 且 Docker 为 Linux 时：
docker build --network=host --build-arg HTTPS_PROXY --build-arg HTTP_PROXY --build-arg ALL_PROXY \
  --build-arg SOURCE_REV="$(git rev-parse HEAD)" -t nailong-week1 - < /tmp/nailong-context.tar
```

没有代理的正常网络不需要这些附加参数。测试仍使用 `--network=none`。如 apt 固定版本已被清理或官方 Rust 不可达，应保留错误并更新团队环境记录，不静默替换到镜像中未知版本。2026-11-16 已实际构建并运行：Docker29.9.3，容器 `make validate` 返回0，28项回归无跳过，RV/LA共14项运行检查全PASS，正常产物恢复通过。`docker inspect` 确认 NetworkMode=none、Mounts=[]；工具版本为 Rust/Cargo1.99.1、QEMU8.2.2。报告和构建日志已导出到本地 build/docker-evidence，未提交缓存或镜像。首次无代理构建实际在600秒被终止；复用已有代理后成功。

## 可选演示依赖

普通 `make`、`make check`、`make validate` 只需 Python 标准库。`--cast-only` 同样不需视频库。当前宿主已有 Pillow、FFmpeg/libx264、fontconfig 以及 Noto CJK 字体，`make demo` 复用它们；新机需要时可通过 Ubuntu 软件源安装 `python3-pil ffmpeg fontconfig fonts-noto-cjk`。Dockerfile 不要求或安装视频渲染工具。

## 常见问题

- **只有 OpenSBI、没有 boot 标志**：确认 `kernel-rv` 是 RISC-V ELF，`readelf -h kernel-rv` 的入口为 0x80200000。用 `make clean && make smoke`；保留 build/boot.log 和错误，不把固件输出当成功。
- **找不到 QEMU**：准备环境，或设置 QEMU 路径。默认脚本先找 PATH，缺失时找 `.tools/`。自定义绝对路径到解压包时需同时设置 LD_LIBRARY_PATH。
- **找不到固件**：系统 QEMU 可用 `SBI=default`；解压工具路径默认使用 `.tools/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin`，也可显式设置 SBI。
- **LA 首次报 efi-virtio.rom 缺失**：启动实验不使用网络，qemu-la.sh 已带 `-nic none`，无需额外 ROM；这不表示竞赛网络测例已支持。LA 采用 `-m 1G`，较小内存会被 QEMU 8.2.2 拒绝；直接 ELF 路径不传 `-bios`。
- **目标 core 缺失**：执行 `rustup target add --toolchain 1.99.1 riscv64gc-unknown-none-elf loongarch64-unknown-none`，同时补齐 RV 与 LA。避免修改团队统一版本来绕过安装错误。
- **下载连接 localhost 代理失败 / DNS 失败**：检查本机代理是否运行、执行环境是否允许联网。不要把代理凭据写入仓库。本次沙箱不能联网，环境准备在获准的宿主网络执行。
- **GDB Operation not permitted**：本次沙箱禁止本机 socket；在已授权宿主终端连接 127.0.0.1:1234 即可。端口被占用时停止自己的旧调试实例，不杀其他成员进程。
- **LA 调试**：使用 `make debug-la` 与 `make gdb-la`，端口为 1235。本机 GDB 15.1 会提示 target-description 被拒绝，但实测 rust_main 断点、PC 和恢复退出可用；不宣称完整寄存器描述已验证。解压版 GDB 的 LD_LIBRARY_PATH 设置同 README。
- **运行不退出**：冒烟超时会保留串口并返回失败。`boot-hang` 是显式测试选项；用 `make check FEATURES=` 明确恢复正常配置。调试运行手动停止可 Ctrl+C。
- **私有 GitHub 克隆被要求认证**：配置团队已有的 HTTPS 凭据或 GitHub CLI。连接器认证不会自动变成本机 Git 凭据；禁止把 token 写进远程 URL 或文档。

清理只针对本工程产物，`make clean` 保留下载工具。需要回收工具占用时在确认路径后自行删除本仓库 `.tools/`。
