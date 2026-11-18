# C 的 ch5 只读磁盘回归

读盘回归最初基于 PR #5 的 `b779321c6c54d28deafd0c6b6576047c9dd2ea69`，产物隔离沿用目标分支 `feat/b-week1-user-programs` 的 `7d79356d93f341b43e78abdee90fce3571c6bb93`。EXT4 宿主测试从 PR #3 的 `881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b` 迁入，经 `#[path]` 编译 `os/src/disk/ext4.rs`。磁盘验收沿用 #5 的 legacy VirtIO MMIO `virtio-mmio-bus.0` 只读挂盘方式、串口 hex 解析和 QEMU 监督器。测试和脚本沿用仓库的 GPL-3.0-only。

## 复跑

在 Ubuntu 的仓库根目录用 Bash 顺序运行。三个入口共用 `target/riscv64gc-unknown-none-elf/release` 下的用户程序，内核构建目录和 QEMU 启动路径如下。

| 启动目标 | Cargo 内核构建目录 | QEMU 启动的 ELF | 用户入口 |
|---|---|---|---|
| `smoke` | `target/` | `kernel-rv` | 无盘 `forkexec` |
| `smoke-disk` | `target/disk-readonly/` | `build/kernels/disk-readonly.elf` | 读盘验收后运行 `forkexec` |
| `smoke-firstcase` | `target/disk-firstcase/` | `build/kernels/disk-firstcase.elf` | 盘内 `/musl/basic/write` |

`make check` 中的宿主测试检查组合命令的构建、复制和启动路径。QEMU 回归在同一次 Make 调用中运行 `build smoke-disk smoke`，末尾的无盘启动必须完成 `forkexec` 并关机。

```bash
(
set -eu
unset KERNEL QEMU QEMU_LA FEATURES CH5_INIT_APP SMOKE_PROFILE
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
image="$HOME/images/pre-20250615/sdcard-rv.img"
out=build/ch5-disk-repro
missing="$out/does-not-exist.img"
mkdir -p "$out"
test ! -e "$missing"

make check > "$out/check.log" 2>&1
make -n build smoke-disk smoke SD_IMAGE="$image" DISK_OUTPUT="$out/disk" \
    LOG="$out/no-disk-serial.log" > "$out/combined-dry-run.log" 2>&1
make build smoke-disk smoke SD_IMAGE="$image" DISK_OUTPUT="$out/disk" \
    LOG="$out/no-disk-serial.log" > "$out/combined.log" 2>&1
mkdir -p "$out/disk-success"
cp "$out/disk/"* "$out/disk-success/"
dd if="$image" of="$out/direct-lba2.bin" bs=512 skip=2 count=1 status=none
cmp "$out/direct-lba2.bin" "$out/disk-success/kernel-sector.bin"
wc -c "$out/disk-success/kernel-basic_testcode.sh"
sha256sum "$out/disk-success/kernel-basic_testcode.sh"

if make smoke-disk SD_IMAGE="$missing" DISK_OUTPUT="$out/disk" > "$out/disk-missing.log" 2>&1; then
    echo '缺失镜像意外通过' >&2
    exit 1
fi
python3 - "$out" <<'PY'
import json
from pathlib import Path
import sys

out = Path(sys.argv[1])
success = json.loads((out / 'disk-success/result.json').read_text())
failure = json.loads((out / 'disk/result.json').read_text())
assert success['pass'] is True
assert failure['pass'] is False and 'does-not-exist.img' in failure['error']
assert sorted(path.name for path in (out / 'disk').iterdir()) == ['result.json']
PY

make smoke-firstcase SD_IMAGE="$image" > "$out/firstcase.log" 2>&1
)
```

C 的通过报告记录镜像、实际 QEMU 命令、内核 SHA-256 和逐字节比对结果。`serial.log` 保留原始串口，`kernel-sector.bin` 和 `kernel-basic_testcode.sh` 从串口还原，`host-sector.bin` 从镜像偏移 1024 直接读取。文件应为 154 字节，SHA-256 应为 `640d684a236f2c72c5ff26bbe0a3872a508e98fb28faaa8e462edbc2813619f7`，缺失文件应返回 `NotFound`，越界扇区应返回 `OutOfRange`。缺失镜像在 QEMU 启动前失败，同一目录的 `result.json` 会被覆盖为 `pass: false`，旧串口和二进制会被清理。

B 的首题证据保存在 `build/firstcase/serial.log` 和 `build/firstcase/result.json`。默认无盘启动应看到 `forkexec` 子进程的 Hello、PID 1 成功回收子进程和 `init exited code=0`。

组合命令的读盘串口归档在 `$out/disk-success/serial.log`，末尾无盘串口保存在 `$out/no-disk-serial.log`。

首次迁移的本机联调记录位于 `build/ch5-disk-regression/`。启动命令、标准输出和退出码分别存为 `*.command`、`*.log`、`*.exit`，当时发布的 `kernel-rv` 哈希存为 `*.kernel-sha256`。镜像、构建产物和日志保存在本地。
