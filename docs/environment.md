# 当前开发环境与复现

更新2026-11-17，原生Ubuntu24.04.5 x86_64。沿用已有环境，不安装开发虚拟机；现有Docker29.9.3仅用于独立复现。

| 组件 | 固定/实测版本 | 说明 |
|---|---|---|
| Rust/Cargo | nightly-2025-05-20 (`rustc 1.89.0-nightly`) | 2026-12-17 切换以对齐赛方官方镜像 `zhouzhouyi/os-contest:20260510` 预装工具链，实现正式构建完全离线；过渡期仍兼容 `1.99.1` |
| Rust目标 | riscv64gc-unknown-none-elf、loongarch64-unknown-none | 自带 core 与 rust-lld，LA 用户程序的 CPU 抖动采集器另用交叉 GCC |
| QEMU | 8.2.2，Ubuntu1:8.2.2+ds-0ubuntu1.18 | RV128MiB、LA1GiB、单hart；本地基线，不冒称本届官方固定版本 |
| OpenSBI | 1.7，Ubuntu1.7-1~24.04.1 | RV generic/fw_dynamic.bin；LA直接ELF，无SBI |
| C链接器 | Ubuntu gcc13.3（宿主已有） | ch5依赖中的宿主过程宏需要cc；裸机链接仍用rust-lld |
| RV 交叉 C 编译器 | riscv64-linux-gnu-gcc 与目标 glibc 开发头文件 | 正式跑分和 RV glibc 定向构建会离线编译用户态 libgcc_s，可用 RV_GLIBC_CC 指定工具链 |
| LA 交叉 C 编译器 | Ubuntu GCC 13.3.0，binutils 2.42 | LA 的 CPU 抖动采集器按上游要求使用 `-O0`，与 Rust 内核链接 |
| GDB | gdb-multiarch15.1 | RV/LA基本断点已验证，LA完整寄存器描述有历史警告 |
| Make/Python | 4.3 / 3.12.3 | Python监督器为标准库 |

## 准备

README 的 rustup 命令安装明确 `nightly-2025-05-20` 及两个目标（赛方官方镜像 `zhouzhouyi/os-contest:20260510` 已预装该工具链，可直接离线构建），保留系统默认配置。已有QEMU/OpenSBI可跳过helper；否则`python3 scripts/setup_ubuntu.py`从Ubuntu官方源下载固定版本/校验包到.tools，普通构建不下载。首次工具准备需要网络，vendor和三个Cargo.lock已固定实际依赖源码，后续构建locked/offline，不需要registry缓存。

helper仅支持Ubuntu24.04 amd64并复用宿主基本动态库。缺工具可在团队授权系统安装时使用Ubuntu的make/python3/git/qemu-system-misc/opensbi/gdb-multiarch/gcc/libc6-dev；先复用已有可用版本，不自动升级。固定旧包被归档后helper明确失败，不能静默换到未知固件或镜像。

LA 用户程序套件优先从 VirtIO RNG 取得 `AT_RANDOM`。按公开参数启动时没有这个设备，QEMU 9.2.1 在设备树 `/chosen/rng-seed` 提供宿主生成的种子。WSL 现有的 QEMU 8.2.2 缺少该字段，此时使用 Jitterentropy 测量执行时间抖动。采集器通过启动与连续健康检查后，内核才用该密钥为每次装载派生 16 字节。用 `python3 scripts/test-b-exec-random.py --arch la --no-la-rng --output build/exec-random-la` 可以比较两次冷启动和各自再次 exec 的结果。

Ubuntu 24.04 可安装 `gcc-13-loongarch64-linux-gnu` 并设置 `export LA_JITTER_CC=loongarch64-linux-gnu-gcc-13`。公开工具链提供 `loongarch64-linux-gnu-gcc`，可以直接构建。

## 根构建接口

默认 `make all` 生成两份正式比赛内核。`make build` 和 `make build-la` 单独使用时是开发入口。`make check` 和 `make validate` 会替换根目录同名 ELF，准备提交时请在干净检出中按[正式构建步骤](../README.md)重新生成并记录摘要。

os/user有各自RV链接配置，根Cargo只用于LA。Make显式目标/target-dir并清空RUSTFLAGS、CARGO_ENCODED_RUSTFLAGS和对应target flags，防止继承环境替换链接脚本。应用表只写target的OUT_DIR，每个用户ELF/CH5_INIT_APP变化会重链；不沿用上游安装工具或覆盖initproc产物的做法。

正常配置为`FEATURES= CH5_INIT_APP=forkexec`。完整教学套件用`make smoke-ch5-tests`，交互shell用`make run CH5_INIT_APP=initproc`；交互不自动关机，不能拿它跑默认15秒冒烟。验证/演示显式固定入口和SMOKE_PROFILE；Make默认选择使用版本化赋值，环境export不会静默改默认，命令行CH5_INIT_APP仍可选交互。validate固定默认入口，故障结束后重建并实际核对两边正常启动/哈希，才写restored=true；断电/SIGKILL不能保证finally执行。

## 容器

Dockerfile使用[Canonical官方ECR](https://gallery.ecr.aws/ubuntu/ubuntu)的Ubuntu24.04固定摘要：`sha256:c7961894220d8080d1cfe3e885299049fe90eed4715f78ff9a9a784e5d800359`。Rust/QEMU/OpenSBI/GDB固定，基础库/宿主gcc按Ubuntu安全更新，不宣称整镜像位级一致。镜像提供过程宏所需的 gcc/libc6-dev 和编译 LA 抖动采集器的交叉 GCC。另实测QEMU默认固件banner是OpenSBI1.3，虽然已安装1.7包；Docker现用SBI环境变量显式指定1.7的generic/fw_dynamic.bin，最终版本以串口banner核对。此前1.3的通过记录只作额外兼容证据，不与最终固定环境混称。

### 从指定提交导出正式内核

以下命令从 Git 对象读取源码，不包含工作区改动。请在仓库根目录使用 Bash。构建镜像时允许下载工具，容器执行正式编译时关闭网络。容器中的工作目录是 `/work`，只挂载新的输出目录，避免宿主开发内核遮住镜像中的内容。

```bash
set -euo pipefail
rev=$(git rev-parse HEAD)
image="nailong-build:${rev:0:12}"
out=$(mktemp -d /tmp/nailong-elf.XXXXXXXX)
git archive "$rev" | docker build --build-arg SOURCE_REV="$rev" -t "$image" -
docker run --rm --network=none --mount "type=bind,src=$out,dst=/out" \
  "$image" sh -ec '
    rustc -Vv
    make -j2 official-rv official-la NAILONG_BUILD_PROFILE=official
    cp kernel-rv kernel-la /out/
  '
printf '%s\n' "$rev" > "$out/COMMIT"
(cd "$out" && sha256sum kernel-rv kernel-la > SHA256SUMS && sha256sum -c SHA256SUMS)
printf 'ELF directory: %s\n' "$out"
```

产物位于独立临时目录，需长期保存时请将整个目录归档。对照实际日志核实两个目标与特性，`COMMIT` 仅记录源码版本。若还需要开发故障矩阵，在同一 Bash 会话另起临时容器执行 `docker run --rm --network=none "$image" make validate`，不要把它的产物当作本次正式内核。

镜像构建需网络，开发验收容器不需要网络、宿主挂载或额外设备。源码导出无.git、.tools和target，以源码指纹及镜像revision标签识别；vendor提供全部依赖，空registry缓存仍应离线构建。

本机DockerHub镜像代理此前返回insufficient_scope，故采用Canonical官方ECR，未修改daemon配置或权限。已有localhost代理用于Rust下载时可仅在构建附加：

```bash
set -euo pipefail
rev=$(git rev-parse HEAD)
git archive "$rev" | docker build --network=host \
  --build-arg HTTPS_PROXY --build-arg HTTP_PROXY --build-arg ALL_PROXY \
  --build-arg SOURCE_REV="$rev" -t "nailong-build:${rev:0:12}" -
```

代理值不写文件/镜像ENV，正常网络无需这些附加选项；测试仍--network=none。实际容器结果以本次PR/导出报告为准，不沿用旧ch1镜像成绩。

## 常见问题

- **只有OpenSBI或ready**：不是ch5程序验收通过。默认RV必须出现用户Hello、父进程wait及init退出0；保留build/boot.log。旧ch1内核会被拒绝。
- **找不到QEMU/库/固件**：helper解压后先检查ldd；默认运行器能发现.tools并设置库路径。自定义QEMU需自行配置LD_LIBRARY_PATH，SBI可指定固件或default。Ubuntu包hash见tools/ubuntu-packages.lock。
- **cc/linker not found**：先检查`cc --version`；这是宿主过程宏链接依赖，安装gcc/libc6-dev即可，不应改成另一套裸机内核编译器。
- **LA缺efi-virtio.rom**：探路没有网络需求，运行器固定-nic none；不代表已支持竞赛网络。LA8.2.2最低1GiB，直接ELF不使用OpenSBI。
- **build.rs缺用户ELF/入口**：运行根make build；不要绕过apps步骤直接cargo构建os。错误入口明确失败，不复制旧initproc冒充。
- **私有Git认证**：本地Git与连接器认证分开；用团队已有凭据，不把token写URL或仓库。
- **GDB受沙箱socket限制**：获准宿主终端连接127.0.0.1:1234/1235，不开放公共监听，不杀其他成员进程。

可选make demo需要已有Pillow/FFmpeg/libx264/fontconfig/Noto CJK字体，cast-only仅标准库。视频是实际输出回放，不是桌面录屏或官方跑分。make clean只清本工程target/build/ELF；vendor是源码，.tools是环境，不删除。

正式构建单独执行 `make` 或 `make all` 时，默认让 RV 和 LA 两个独立目标并行。显式 `make -j1 all` 可串行构建这两个目标，Cargo 和运行库内部仍各自管理编译任务。混合目标和其他构建配置沿用原来的依赖关系。正式构建默认关闭 Rust 的调试信息，保留 release 优化。需要调试信息时用 `CARGO_PROFILE_RELEASE_DEBUG=true make all`。

教学套件使用独立的内核构建目录和 ELF，适用于 `make build smoke-ch5-tests smoke`。故障矩阵和演示会检查并恢复根目录 ELF，两者显式固定产物路径。不同终端运行共享根产物的工作流时，请使用独立 worktree。

将独立检出放在其他 Rust 仓库之外。Cargo 会合并祖先目录中的 `.cargo/config.toml`，嵌套两份本项目会给 LA 链接器重复传入 `-Tkernel/linker-loongarch64.ld`。若 QEMU 提示 `The image segments are too big to load`，可用 `readelf -lW kernel-la` 检查 LOAD 的 MemSiz，并在独立目录重新构建。

### 双架构正式构建的本地回归时限

`tests/test_build.py` 在独立临时目录测试隐藏文件过滤后的离线构建、并行构建和链接脚本更新。每次正式 `make all` 默认最多等待 120 秒。交叉编译运行库耗时较长的宿主可执行 `NAILONG_OFFICIAL_BUILD_TIMEOUT=360 make check`。该变量只调整这三项本地测试等待构建子进程的秒数，必须为正整数。正式构建命令、ELF 检查、历史盘构建、QEMU 和评测平台的时限均不受影响。
