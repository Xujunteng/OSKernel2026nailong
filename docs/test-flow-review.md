# 12 月 26 日测例执行复核

本次从 [GitHub c39f3814](https://github.com/Xujunteng/OSKernel2026nailong/tree/c39f38149954ce692bdd413d45277cd78a999795) 出发。12 月 25 日的 [GitLab 送测版本](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/tree/cc8148533923b457d0a1c8cb4d00a4f03c11d990) 与这次改动前的三个相关执行路径一致。下文记录 12 月 26 日的本地验证。合入 #165 后，12 月 27 日希冀评测通过，团队总分为 [2767.6822 分](b-user-evidence.md#score-20261227)。

## BASIC 的入口差异

详见[入口、权限、退出码和逐项判分](basic-entry-audit.md)。仅当两种历史盘入口的内层清单不可执行且外层与原五行包装逐字节一致时，才由启动器代行包装步骤。外层有额外逻辑或无法确认内容时执行原入口。该分支仍需技术组确认。四组历史盘输出符合公开判分要求，不能据此推断正式盘的权限或规则认定。

## lmbench 由盘内脚本准备依赖

[双架构正式入口](../os/src/disk/suite/official.rs)统一使用[公共启动脚本](../os/src/disk/suite/run-test-group.sh)。删除原先专用于 lmbench 的启动器和[本地运行器](../scripts/run_disk_suite.py)对应的注入逻辑。保留通用的 BusyBox 命令安装和临时目录。内核不预建安装路径链接，不提前复制 `hello`，也不添加解释器或替换已有文件。本地运行器为经过 BusyBox 启动的脚本探针统一准备临时目录，原先只给 lmbench 探针准备。

历史盘的脚本先测 `lat_proc ... exec`，再执行 `cp hello /tmp`，最后测 `lat_proc ... shell`。盘内 `hello` 是 51 字节的无 shebang 文本，引用 `/code/lmbench_src/bin/build/lmbench_all`。若首次调用时文件尚不存在，或复制后解释器、绝对路径仍不可用，就让调用正常失败。即使程序打印耗时，或整组的最后一个命令返回 0，也不能据此声称辅助程序执行成功。

- 用独立探针检查 RV64、LA64 各自的 musl 和 glibc。四组在复制前都没有辅助文件和安装链接，直接调用返回 127。复制后逐字节比较通过，Shell 调用仍失败。探针主动返回的 23 在四组均原样保留。
- 单独运行历史盘的原版 lmbench 脚本时，按架构和 libc 各制作一张只读测试盘，仅含对应目录下的 `busybox`、`lmbench_testcode.sh`、`lmbench_all`、`lat_sig`、`hello` 和 `lib/`。逐字节核对前五个文件。这能检查执行顺序和后续项目是否继续，不覆盖整盘其他组的交互。

四次独立启动均执行到最后一个 96 进程上下文切换项目，原脚本和 QEMU 均返回 0。RV64 两组和 LA64 glibc 报安装目录下程序缺失，LA64 musl 报 `/tmp/hello` 格式错误。对照[公开判分脚本](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge)，每组 36 项中剔除 `fork+execve` 和 `fork+/bin/sh -c` 后，其余 34 项均有正数输出。这里只核对执行范围，不用失败路径耗时估分。

### 本地报告如何读取

[本地运行器](../scripts/run_disk_suite.py)保留脚本的 `raw_output`、`first_failure` 和原始 `judge_result`。在 `result.json` 的 lmbench 脚本探针中，`script_probe.lmbench_execution` 另列以下信息。

- 判分和诊断读取同一个测试组正文。只有对应 libc 的起止标记各出现一次且顺序正确时，才分析二者之间的输出。组外计时和报错留在原始串口，不参与阶段判断。缺少有效边界时不列组内错误或小计。
- `exec`、`copy` 和 `shell` 分别记录 `status` 与 `error_count`，只有两个计时项带 `raw_score`。复制和 Shell 执行都在后两条计时之间。带有 `cp:` 前缀、指向 `hello` 的复制错误单独归入 `copy`，不会因此判定 Shell 失败。没有观察到错误时仍记为 `unverified`，不能凭正数计时或组退出 0 认定执行成功。
- `errors` 的行号从 `raw_output` 首行算起，包含组前输出。组内计时缺行、重复或乱序时保留错误原文，阶段留空。首次复核的四份单组串口均显示 exec 缺独立证据、shell 明确失败。[评审的独立跟踪](https://github.com/Xujunteng/OSKernel2026nailong/pull/165#pullrequestreview-6515721766)观察到四组 exec 子进程均退出 1，LA64 musl 的 shell 退出 2，其他三组 shell 退出 127。八项计时均不作为成功执行的证据。
- `other_score` 仅在组标记完整、判分行完整且其余 34 项均有正分时列出这 34 项的分项和。缺判分或缺项则留空。这是本地复核信息，不改变公开判分、测试计划、串口或盘内程序。依赖准备方式仍需技术组确认。

## LTP 保留作业原定期限

原先在系统空闲、作业只剩根任务、没有已知定时唤醒且任务无限等待信号时，会把作业剩余时间压到最多 3 秒。空闲不能证明将来不会收到信号。本次同时移除 [RV64](../os/src/task/disk_suite/itimer.rs) 和 [LA64](../kernel/src/la_suite_process.rs) 的这项判定，以及[共用预算](../os/src/disk/suite/target_budget.rs)中对应的提前截止逻辑。

正式构建仍使用作业基础预算 12 秒，保留既有等待补偿、到期终止和回收。LTP 组上限 1200 秒、lmbench 组上限 1300 秒均未改。无限等待可能消耗更多组内时间，无法根据旧日志中所有退出 137 的记录推算受影响数量。

同一张自制测试盘上，分别启动改动前后的正式构建。用单调时钟在进入等待之前和父进程回收之后取样，表中包含 Shell 调度和取样开销。四个场景前后均收到 SIGKILL，Shell 报告 137，后续命令继续运行。

| 架构 | 无限等待调用 | 主线 c39f3814（秒） | 本次修改（秒） |
| --- | --- | ---: | ---: |
| RV64 | `rt_sigsuspend` | 3.00083 | 12.00034 |
| RV64 | `rt_sigtimedwait` | 3.00071 | 12.00020 |
| LA64 | `rt_sigsuspend` | 3.00064 | 12.00023 |
| LA64 | `rt_sigtimedwait` | 3.00053 | 12.00014 |

## 本地复验

使用项目固定的 `nightly-2025-05-20`，独立目录中离线构建。QEMU 9.2.1，单核、1 GiB，RV64 使用 `-bios default`，串口为 OpenSBI v1.5.1。历史盘、lmbench 单组盘和两种新增等待探针使用 `-icount shift=1,align=off,sleep=off -rtc base=utc,clock=vm`。原有五种作业探针沿用各自的时钟设置。

按[环境说明](environment.md)设置 QEMU 和两个交叉编译器，再运行以下命令。

```sh
make -j2 official-rv official-la
make fmt
PYTHONPATH=tests python3 -m unittest test_disk_suite test_lmbench_status test_firstcase
KERNEL="$PWD/kernel-rv" KERNEL_LA="$PWD/kernel-la" SBI=default sh scripts/test-a-ltp-guards.sh rv la
```

[作业回归](../scripts/test-a-ltp-guards.sh)在两个架构上各运行 7 个探针，均通过。新增的两个[等待探针](../tests/fixtures/a_ltp_guard.c)在父进程中检查子进程的终止信号、等待时长（至少 12 秒且不足 13 秒）和回收结果。该项为自编探针，不能代替全量 LTP。

### 复现 lmbench 单组盘

`IMAGE` 指向对应架构的未分区历史盘，`lib` 分别设为 `musl` 和 `glibc`。每次都使用新目录。不要对原盘执行格式化或写入操作。

```bash
set -euo pipefail
test -f "$IMAGE"
case "$lib" in musl|glibc) ;; *) exit 1 ;; esac
work=$(mktemp -d)
mkdir -p "$work/root/$lib"
for name in busybox lmbench_testcode.sh lmbench_all lat_sig hello lib; do
    debugfs -R "rdump /$lib/$name $work/root/$lib" "$IMAGE"
    if [ "$name" != lib ]; then
        test -x "$work/root/$lib/$name"
        debugfs -R "cat /$lib/$name" "$IMAGE" | cmp - "$work/root/$lib/$name"
    fi
done
test -d "$work/root/$lib/lib"
truncate -s 128M "$work/lmbench.img"
mke2fs -q -F -t ext4 -b 4096 -d "$work/root" "$work/lmbench.img"
```

选择对应架构的一条命令，在上述 Shell 中运行。使用本地只读测试盘，无辅助盘。

```bash
args=(-m 1G -nographic -smp 1 -no-reboot
      -drive "file=$work/lmbench.img,if=none,format=raw,id=x0,readonly=on"
      -netdev user,id=net -icount shift=1,align=off,sleep=off -rtc base=utc,clock=vm)

# RV64
"${QEMU:-qemu-system-riscv64}" -machine virt -bios default -kernel kernel-rv "${args[@]}" \
    -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 -device virtio-net-device,netdev=net

# LA64
"${QEMU_LA:-qemu-system-loongarch64}" -kernel kernel-la "${args[@]}" \
    -device virtio-blk-pci,drive=x0 -device virtio-net-pci,netdev=net
```
