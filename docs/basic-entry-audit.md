# BASIC 入口与历史盘复核

## 何时进入兼容分支

[正式运行器](../os/src/disk/suite/official.rs)将脚本路径交给[启动脚本](../os/src/disk/suite/run-test-group.sh)。默认用盘内 Shell 运行原外层脚本。只有以下三个条件同时成立时才解释执行内层清单。

1. 入口是 `/musl/basic_testcode.sh` 或 `/glibc/basic_testcode.sh`。
2. `basic/run-all.sh` 是普通文件，且当前进程无权直接执行。
3. `cmp` 逐字节确认外层是历史盘的五行包装，依次用盘内 BusyBox 打印开始标记、进入 basic、直接执行清单、回到上级、打印结束标记。比较包括标签、空白和末尾换行。新增检查、前置命令或清理都会使匹配失败。工具不可用或读取失败也执行原入口。

兼容路径不运行外层文件本身。启动脚本按上述顺序调用盘内 BusyBox 输出两条标记并切换目录，只把直接执行清单换成用同一 Shell 读取它。没有改变文件权限、脚本内容或通用执行权限检查。标记输出和切换目录失败会退出 1。兼容路径返回内层清单的退出状态，常规路径返回外层脚本的退出状态。兼容路径未执行的外层检查不在验证范围内。

内层清单循环调用盘内程序，不汇总所有子程序的退出状态。组标记和组退出码均不能证明逐项通过。若外层有改动且仍直接调用不可执行的清单，可能出现清单未执行而末尾命令成功的情况，必须查验子程序记录。

## 已核对的范围

2026 年 12 月 26 日复核了 12 月 23 日两轮本地串口，版本为 [5a8035a5](https://github.com/Xujunteng/OSKernel2026nailong/tree/5a8035a5858bb98614fdc6190f54c95d6f5e0462) 和 [52737c43](https://github.com/Xujunteng/OSKernel2026nailong/tree/52737c4341183926c32497c9eaadb82f0ad3b15f)。两轮均使用 QEMU 9.2.1、`shift=3` 和 [pre-20250615 历史盘](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615)。

- [RV64](../tools/firstcase-fixture.json) 与 [LA64](../tools/loongarch-firstcase-fixture.json) 的镜像摘要均与记录相符。两端 musl、glibc 的四份内层清单权限均为 `0644`，内容一致。
- 两轮共 8 组。每组只有一对起止标记，32 条 `Testing` 记录与清单同序，组退出码为 0。再用[公开判分脚本](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge)核对各程序输出，每组均为 **102/102**。

两轮的启动脚本与 [12 月 25 日送测版本](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/blob/cc8148533923b457d0a1c8cb4d00a4f03c11d990/os/src/disk/suite/run-test-group.sh#L97-111) 相同。送测时内核版本和时钟参数不同，[平台记录](b-user-evidence.md)中的 BASIC 合计 408 分不能证明正式盘权限或实际走了哪条路径。

12 月 26 日使用 `shift=1` 在[首次整改版本](https://github.com/Xujunteng/OSKernel2026nailong/tree/9c28e0112fbfc45e5a90b998485ad97562b4934a)复跑了两个只读历史原盘。四组各 32 个程序与清单同序，各有一对标记，组退出 0，公开判分各 102/102。宿主在两组 BASIC 完成后停止对应虚拟机。

[评审反例](https://github.com/Xujunteng/OSKernel2026nailong/pull/165#issuecomment-8095400519)指出旧逻辑会忽略外层的 `echo outer; exit 7`。本次收窄后，[主机回归](../tests/test_disk_suite.py)覆盖两种 libc、内层权限 0644 和 0755、前置检查及尾部清理。内层只输出 inner 并返回 0 时，两种权限下均只输出 outer 并返回 7。匹配原五行包装时，另用返回 42 的清单验证了两条路径的返回值差异。

收窄后的正式构建在同样的 QEMU 9.2.1 和指令时钟下复跑。两个只读历史原盘的四组各有 32 条同序记录，逐项公开判分各 102/102，组退出 0。另在自制只读盘上将外层设为 `echo outer; exit 7`、清单设为 `echo inner; exit 0`，两个架构、两种 libc 和两种权限的八个组合均只输出 outer 并返回 7。没有替换历史盘中的文件。

## 只读复核

准备未分区的历史镜像、对应架构的完整串口和上述版本的公开判分仓库。将 `IMAGE`、`LOG`、`JUDGE_REPO` 分别设为这三个路径。对两个架构分别运行，检查外层调用方式、内层权限、清单和判分明细。

```bash
set -euo pipefail
sha256sum "$IMAGE"
for lib in musl glibc; do
    debugfs -R "cat /$lib/basic_testcode.sh" "$IMAGE"
    debugfs -R "stat /$lib/basic/run-all.sh" "$IMAGE"
    debugfs -R "cat /$lib/basic/run-all.sh" "$IMAGE"
    group=$(tr -d '\r' < "$LOG" | sed -n "/^#### OS COMP TEST GROUP START basic-$lib ####$/,/^#### OS COMP TEST GROUP END basic-$lib ####$/p")
    grep -E '^(#### OS COMP TEST GROUP|Testing )' <<< "$group"
    grep -aF "[contest] finished /$lib/basic_testcode.sh:" "$LOG"
    python3 "$JUDGE_REPO/kernel/judge/judge_basic-$lib.py" <<< "$group"
done
```

**待技术组确认**　请核实正式盘的外层脚本及内层清单权限，并确认能否用 Shell 解释执行不可执行的清单。如要求保留外层入口，应由制盘方修复权限或按技术组明确允许的方式准备环境，再通过原入口复验四组。
