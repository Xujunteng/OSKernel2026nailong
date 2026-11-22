# C 第一周集成验收

2026-11-21，Ubuntu 24.04.4 LTS x86_64。本轮通过第一周集成验收，覆盖双架构构建与关机、RISC-V 只读磁盘回归和历史镜像中的 RISC-V 首题。LoongArch 验收到启动、串口和关机。

## 验收版本

`git fetch origin` 后从 `origin/main` 的 `1c8a8edabb50f059f124677525bde76a26b54697` 创建 `feat/c-week1-acceptance`。提交验收文档前再次 fetch，远程 main 仍为同一提交。正式复跑时工作树干净，`validate/report.json` 和首题报告记录了相同的源码提交。

| PR | 合入目标 | 合并提交 |
| --- | --- | --- |
| [#4](https://github.com/Xujunteng/OSKernel2026nailong/pull/4) A 的 ch5 基线 | `main` | `be70af7b2e345227b8f835e31f488a692707ce5a` |
| [#5](https://github.com/Xujunteng/OSKernel2026nailong/pull/5) B 的用户程序和首题 | `main` | `1c8a8edabb50f059f124677525bde76a26b54697` |
| [#6](https://github.com/Xujunteng/OSKernel2026nailong/pull/6) C 的只读磁盘回归 | `feat/b-week1-user-programs`，随 #5 进入 main | `77135843449ce0166f64a88ac6ef0e9e4aeacbcd` |

## 实测结果

| 负责方 | 命令 | 进程退出码 | 结果 |
| --- | --- | ---: | --- |
| A | `make all` | 0 | 两个 ELF64 均为可执行文件。RV 的 e_machine=243、入口 0x80200000，LA 的 e_machine=258、入口 0x200000。 |
| A | `make check` | 0 | 格式检查和两架构 Clippy 通过。56 个 Python 测试、19 个 Rust 测试（14 个 ELF/栈、1 个 SHA-256、4 个用户缓冲区）通过。默认 RV 和 LA 均正常关机。 |
| A | `make -j2 build smoke-ch5-tests smoke smoke-la` | 0 | `ch5-usertests.elf` 中 11 个正常用例退出 0，`stack_overflow` 按预期退出 -2。后续无盘 `smoke` 启动默认 `kernel-rv`，PID 2 在用户态打印 Hello，PID 1 回收 PID 2 的退出码 0，随后自身退出 0，QEMU 正常关闭。LA 串口输出架构、BSS/数据检查与 ready 后正常关闭。 |
| A | `make validate` | 0 | 14 项通过。每架构 3 次正常启动、1 次 panic、1 次非法指令、1 次挂起、1 次恢复后启动。注入 panic 和非法指令时 QEMU 退出 0 并有预期诊断，挂起分别在超时后被终止，退出码 -9。报告 `passed=true`、`restored=true`，两架构默认 ELF 在初建、恢复和最终冒烟后的 SHA-256 一致。 |
| C | `make build smoke-disk smoke SD_IMAGE="$image"` | 0 | `disk-readonly.elf` 只读挂盘，读盘 QEMU 退出 0。随后默认 `kernel-rv` 无盘运行 forkexec 并关机。 |
| C | `make smoke-disk SD_IMAGE="$missing"` | 2，预期 | 成功后复用 `build/disk-readonly/`。缺盘在 QEMU 启动前失败，`result.json` 改为 `pass=false`，旧串口、宿主及内核扇区导出和脚本导出均清除。 |
| B | `make smoke-b` | 0 | `b-user.elf` 中 `hello_b` 两次 write，串口确认缓冲区返回值，父进程依次回收 `hello_b` 的 0 和 `exit_b` 的 7，PID 1 退出 0 并关机。 |
| B | `make build smoke-firstcase smoke SD_IMAGE="$image"` | 0 | `disk-firstcase.elf` 只读挂盘并加载真实 ELF。用户态输出 `START test_write`、`Hello operating system contest.`、`END test_write`，随后用户进程和 PID 1 均报告退出 0，QEMU 退出 0。后续默认 `kernel-rv` 无盘运行 forkexec 并关机。 |
| B | `make smoke-firstcase SD_IMAGE="$missing"` | 2，预期 | 成功后复用 `build/firstcase/`。缺盘在 QEMU 启动前失败，目录中仅有 `pass=false` 的 `result.json`，旧串口和脚本导出已清除。 |
| B | `python3 scripts/test-firstcase-stack.py` | 0 | 独立内核 `build/kernels/stack-probe.elf` 启动合成盘中的用户态探针，探针输出 `STACK PROBE PASS`，用户进程退出 0，QEMU 正常关闭。 |
| A/B/C | `make smoke smoke-la` | 0 | 全部磁盘和用户程序测试结束后，默认 RV forkexec、LA 单核启动及两者的关机再次通过。 |

## 原盘和文件校验

输入为 `$HOME/images/pre-20250615/sdcard-rv.img`，4,294,967,296 字节。首题监督器实测全盘 SHA-256 为 `95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8`。两次真实盘测试均以 `readonly=on` 挂载。复跑前后的镜像设备号、inode、大小和修改时间一致。

| 对象 | 实测结果 | SHA-256 |
| --- | --- | --- |
| LBA 2 | 从偏移 1024 读取完整 512 字节，内核串口重建结果与 Ubuntu 的 `dd` 输出经 `cmp` 逐字节一致 | `29ad525c6fd84059d9783fa066f61261192b260e5070b283022a36492b153619` |
| `/musl/basic_testcode.sh` | 154 字节。读盘和首题的两份内核导出均与宿主 `debugfs` 导出逐字节一致 | `640d684a236f2c72c5ff26bbe0a3872a508e98fb28faaa8e462edbc2813619f7` |
| `/musl/basic/write` | 57,152 字节。内核装载记录与宿主 `debugfs` 导出及 `tools/firstcase-fixture.json` 一致。用户入口 0x1000，sp=0x5ef0，argc=1 | `aa0a6577d698fe1e3fa361f19d5f4abf0e944cb639e3cda3f4da380352883fb9` |

盘内不存在的文件返回 `NotFound`，越界读返回 `OutOfRange`，均有独立串口记录。

## 工具和产物

宿主使用 Rust 1.99.1（`58cf8f9c3`）、Cargo 1.99.1（`5f94df478`）、Python 3.12.3、GNU Make 4.3、GNU readelf 2.42 和 e2fsprogs 1.47.0。两架构 QEMU 实际均为 8.2.2（`1:8.2.2+ds-0ubuntu1.18`）。

RV 通过 `SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin` 显式启动，串口 banner 为 `OpenSBI v1.7`，包版本为 `1.7-1~24.04.1`，固件 SHA-256 为 `c9550c7dedc56fbc186c080d3005747260b24335b5f285ba359ce85540b79606`。LA 以 QEMU `virt` 直接加载 ELF。

| 实际启动的内核 | SHA-256 |
| --- | --- |
| `kernel-rv` | `f7a9f976207511983eed1acf9ffa74152ef4244abaf61a1b69b083977461bae5` |
| `kernel-la` | `f70c5edd8c62e2af8c5d9094abb0f5bc2f374c4679c16ba8f8a5a9c8082f6db6` |
| `build/kernels/ch5-usertests.elf` | `a629b76394cfe993e122fc0fbf8f4440c62085c8d416372f4df9e453f078eb74` |
| `build/kernels/b-user.elf` | `3fc2c9bb12423b0165fba6784d9007c9eaf1a52f2822569229603ae5f182b894` |
| `build/kernels/disk-readonly.elf` | `c778f3cf787a637c5f9d8111ffd31402824f54a5db9452003b47eab4277a3d76` |
| `build/kernels/disk-firstcase.elf` | `daf846565e86408b7ef369874febf9e5b157ba64d33c9e6da42391cbb622f90a` |
| `build/kernels/stack-probe.elf` | `daf846565e86408b7ef369874febf9e5b157ba64d33c9e6da42391cbb622f90a` |

栈探针与首题内核使用相同的 `disk-firstcase` feature，构建目录和启动路径独立。栈探针的用户态 ELF 为 `build/stack-probe/stack-probe.elf`，SHA-256 为 `b3b860cbbde61b4b7cf90f94fbdec55171774734be541a341d4cd3a6e371b8c6`。内核带调试信息，复跑可比较同一工作树中的构建、恢复和最终哈希。

## 失败排查和待验收功能

首轮把独立工作树放在原仓库 `build/` 下。Cargo 同时读取父子两份 `.cargo/config.toml`，`cargo build -vv` 显示 LoongArch 的 `-Tkernel/linker-loongarch64.ld` 出现两次。生成的 ELF 有重复的 `.bss` 输出段，RW `PT_LOAD` 的 `p_memsz` 为 `0xffffffffffffc000`。QEMU 报 `The image segments are too big to load` 并退出 1，`make check`、教学组合命令和 `make validate` 都退出 2。验证报告的恢复阶段还报 `ELF load address overflow`。

在原仓库之外用同一提交从干净工作树重跑，链接参数出现一次，RW 段大小为 `0x15008`，LA 启动与关机通过。根因消除后无需源码改动。另一次归档命令在生成宿主对照文件前就执行了 `cmp`，完成宿主提取和复跑后四项对照均退出 0。首轮与中间证据分别归档在 `initial-nested/` 和 `early-comparison/`。

本轮的功能范围为 RV 上游 ch5 教学程序、本队 B 用户实验、C 只读 VirtIO/EXT4 和 B 的历史盘首个 `write`。待第二周完成或验收的项目包括 LA 读盘与用户态首题、两架构自动发现并串行执行整组测例及结果汇总、正式评测入口和平台成绩。当前 EXT4 读取和 PIE 装载仅覆盖团队文档列明的子集。

## 完整复跑

在 Ubuntu 原仓库根目录执行。临时工作树放在原仓库之外，避免 Cargo 配置继承。脚本将命令、退出码和输出写入复跑工作树的 `build/week1-acceptance/`。

```bash
set -euo pipefail
git fetch origin
git rev-parse origin/main
for pr in 4 5 6; do
    gh pr view "$pr" --json number,state,mergedAt,mergeCommit,baseRefName,headRefName
done
base=1c8a8edabb50f059f124677525bde76a26b54697
worktree=$(mktemp -d /tmp/nailong-week1.XXXXXXXX)
git worktree add --detach "$worktree" "$base"
cd "$worktree"
unset KERNEL KERNEL_LA QEMU QEMU_LA FEATURES CH5_INIT_APP SMOKE_PROFILE RV_KERNEL RV_TARGET_DIR
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
image="$HOME/images/pre-20250615/sdcard-rv.img"
out=build/week1-acceptance
missing="$out/does-not-exist.img"
mkdir -p "$out"
test ! -e "$missing"

run() {
    local expected=$1 name=$2 status=0
    shift 2
    printf '%q ' "$@" > "$out/$name.command"
    printf '\n' >> "$out/$name.command"
    "$@" > "$out/$name.log" 2>&1 || status=$?
    printf '%s\n' "$status" > "$out/$name.exit"
    test "$status" -eq "$expected"
}

run 0 rustc rustc -Vv
run 0 cargo cargo -Vv
run 0 targets rustup target list --installed
run 0 python python3 -VV
run 0 qemu-rv qemu-system-riscv64 --version
run 0 qemu-la qemu-system-loongarch64 --version
run 0 packages dpkg-query -W opensbi qemu-system-misc
run 0 firmware sha256sum "$SBI"
run 0 filesystem-tools mke2fs -V
run 0 all make all
run 0 all-elf readelf -h -l -W kernel-rv kernel-la
run 0 all-sha256 sha256sum kernel-rv kernel-la
run 0 check make check
cp build/boot.log "$out/check-rv.serial.log"
cp build/boot-la.log "$out/check-la.serial.log"
run 0 teaching-combined make -j2 build smoke-ch5-tests smoke smoke-la
cp build/ch5-usertests.log "$out/ch5-usertests.serial.log"
cp build/boot.log "$out/teaching-followup-rv.serial.log"
cp build/boot-la.log "$out/teaching-followup-la.serial.log"
run 0 validate make validate
cp -a build/evidence "$out/validate"
run 0 restored-sha256 sha256sum kernel-rv kernel-la
run 0 restored-cmp cmp "$out/all-sha256.log" "$out/restored-sha256.log"

run 0 image-before stat -c '%d %i %s %y' "$image"
run 0 host-dd dd if="$image" of="$out/direct-lba2.bin" bs=512 skip=2 count=1 status=none
run 0 host-script debugfs -R "dump /musl/basic_testcode.sh $out/host-basic_testcode.sh" "$image"
run 0 host-write debugfs -R "dump /musl/basic/write $out/host-write.elf" "$image"
run 0 host-sizes wc -c "$out/direct-lba2.bin" "$out/host-basic_testcode.sh" "$out/host-write.elf"
run 0 host-sha256 sha256sum "$out/direct-lba2.bin" "$out/host-basic_testcode.sh" "$out/host-write.elf"
run 0 disk-combined make build smoke-disk smoke SD_IMAGE="$image"
cp -a build/disk-readonly "$out/disk-success"
cp build/boot.log "$out/disk-followup-rv.serial.log"
run 0 disk-sector-cmp cmp "$out/direct-lba2.bin" "$out/disk-success/kernel-sector.bin"
run 0 disk-script-cmp cmp "$out/host-basic_testcode.sh" "$out/disk-success/kernel-basic_testcode.sh"
run 2 disk-missing make smoke-disk SD_IMAGE="$missing"
cp -a build/disk-readonly "$out/disk-missing"

run 0 b-user make smoke-b
cp build/b-user.log "$out/b-user.serial.log"
run 0 firstcase-combined make build smoke-firstcase smoke SD_IMAGE="$image"
cp -a build/firstcase "$out/firstcase-success"
cp build/boot.log "$out/firstcase-followup-rv.serial.log"
run 0 firstcase-script-cmp cmp "$out/host-basic_testcode.sh" "$out/firstcase-success/kernel-basic_testcode.sh"
run 2 firstcase-missing make smoke-firstcase SD_IMAGE="$missing"
cp -a build/firstcase "$out/firstcase-missing"
run 0 stack-probe python3 scripts/test-firstcase-stack.py
cp build/stack-probe/stack-probe.log "$out/stack-probe.serial.log"

run 0 final-smoke make smoke smoke-la
cp build/boot.log "$out/final-rv.serial.log"
cp build/boot-la.log "$out/final-la.serial.log"
run 0 default-sha256 sha256sum kernel-rv kernel-la
run 0 final-default-cmp cmp "$out/all-sha256.log" "$out/default-sha256.log"
run 0 final-sha256 sha256sum kernel-rv kernel-la build/kernels/*.elf build/stack-probe/stack-probe.elf
run 0 image-after stat -c '%d %i %s %y' "$image"
run 0 image-stat-cmp cmp "$out/image-before.log" "$out/image-after.log"

python3 - "$out" <<'PY'
import hashlib
import json
from pathlib import Path
import sys

out = Path(sys.argv[1])
fixture = json.loads(Path("tools/firstcase-fixture.json").read_text())
validate = json.loads((out / "validate/report.json").read_text())
assert validate["passed"] and validate["restored"]
assert len(validate["cases"]) == 14 and all(case["passed"] for case in validate["cases"])
disk = json.loads((out / "disk-success/result.json").read_text())
assert disk["pass"] and disk["qemu_returncode"] == 0 and disk["image_stat_unchanged"]
assert disk["sector_length"] == 512 and disk["sector_equal"]
assert disk["file_length"] == 154 and disk["file_sha256"] == fixture["sample"]["sha256"]
assert (disk["missing_path_error"], disk["out_of_range_error"]) == ("NotFound", "OutOfRange")
first = json.loads((out / "firstcase-success/result.json").read_text())
assert first["pass"] and first["qemu_returncode"] == 0
assert first["elf_bytes"] == fixture["program"]["bytes"] == 57152
assert first["elf_sha256"] == fixture["program"]["sha256"]
assert first["elf_sha256"] == hashlib.sha256((out / "host-write.elf").read_bytes()).hexdigest()
for name in ("disk-missing", "firstcase-missing"):
    assert sorted(p.name for p in (out / name).iterdir()) == ["result.json"]
    failure = json.loads((out / name / "result.json").read_text())
    assert failure["pass"] is False and "does-not-exist.img" in failure["error"]
    assert "qemu_returncode" not in failure
assert "STACK PROBE PASS" in (out / "stack-probe.serial.log").read_text()
assert "OpenSBI v1.7" in (out / "final-rv.serial.log").read_text()
print("PASS: validate, disk checks, first case, missing-image cleanup and stack probe")
PY
```

本次原始归档位于原工作区的 `build/week1-acceptance/`。主要入口为 `*.command`、`*.exit`、`*.serial.log`、`validate/report.json`、`disk-success/result.json`、`firstcase-success/result.json` 和 `final-sha256.log`。
