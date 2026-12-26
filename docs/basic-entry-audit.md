# BASIC 入口与历史盘复核

## 何时跳过外层脚本

[正式运行器](../os/src/disk/suite/official.rs)将脚本路径交给[内置启动脚本](../os/src/disk/suite/run-test-group.sh)。对 `/musl/basic_testcode.sh` 和 `/glibc/basic_testcode.sh`，如果 `basic/run-all.sh` 是普通文件且当前进程无权直接执行，启动脚本会跳过外层入口。清单可执行、缺失或入口位于盘根目录时，仍运行原入口。

| 步骤 | 历史盘的外层入口 | 兼容分支 |
| --- | --- | --- |
| 启动 | 打印开始标记，进入 `basic`，直接执行 `./run-all.sh` | 进入 `basic` 成功后自行打印开始标记，交给 Shell 读取盘内同一份清单 |
| 返回 | 返回上级目录，打印结束标记，通常返回末次输出命令的状态 | 保存内层脚本退出状态，打印结束标记，返回所保存的状态 |

内层清单循环调用盘内程序，不汇总所有子程序的退出状态。组标记和组退出码均不能证明逐项通过。两条路径也不完全等价，外层新增的检查在兼容分支中不会执行。

## 已核对的范围

2026 年 12 月 26 日复核了 12 月 23 日两轮本地串口，版本为 [5a8035a5](https://github.com/Xujunteng/OSKernel2026nailong/tree/5a8035a5858bb98614fdc6190f54c95d6f5e0462) 和 [52737c43](https://github.com/Xujunteng/OSKernel2026nailong/tree/52737c4341183926c32497c9eaadb82f0ad3b15f)。两轮均使用 QEMU 9.2.1、`shift=3` 和 [pre-20250615 历史盘](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615)。

- [RV64](../tools/firstcase-fixture.json) 与 [LA64](../tools/loongarch-firstcase-fixture.json) 的镜像摘要均与记录相符。两端 musl、glibc 的四份内层清单权限均为 `0644`，内容一致。
- 两轮共 8 组。每组只有一对起止标记，32 条 `Testing` 记录与清单同序，组退出码为 0。再用[公开判分脚本](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge)核对各程序输出，每组均为 **102/102**。

两轮的启动脚本与 [12 月 25 日送测版本](https://gitlab.eduxiji.net/T2026104869913052/oskernel2026/-/blob/cc8148533923b457d0a1c8cb4d00a4f03c11d990/os/src/disk/suite/run-test-group.sh#L97-111) 相同。送测时内核版本和时钟参数不同，[平台记录](b-user-evidence.md)中的 BASIC 合计 408 分不能证明正式盘权限或实际走了哪条路径。

12 月 26 日又在本次[整改构建](test-flow-review.md)上以 `shift=1` 启动两个只读历史原盘。每组 32 个程序顺序一致，各有一对标记，四组均返回 0，公开判分各 102/102。宿主在两组 BASIC 完成后停止对应虚拟机。本次没有改动 BASIC 启动分支、文件权限或测例。还用[主机回归](../tests/test_disk_suite.py)分别检查了不可执行清单返回 42、可执行清单走外层返回 7 的情形，验证不会把失败改成成功。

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
