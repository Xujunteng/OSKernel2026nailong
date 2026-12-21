# lmbench 短文件和实时属性复核

基线为 [99018475](https://github.com/Xujunteng/OSKernel2026nailong/commit/99018475bdfafd043d9b3bca430ccda6b67ab548)，RV 延续 rCore ch5，LA 使用团队的独立单核实现。两边共用 VFS。以下均为本地原盘结果，官网得分需要另行送评。

## 发生了什么

- 创建时对同一叶名重复算哈希，删除已查到的文件还要遍历同一条冲突链。在同一次系统调用中复用桶和前驱，检查链接仍指向目标。硬链接别名仍走原有逻辑。父目录写权限只在同一不可抢占批次内复用，读查找不能授予写权限。
- 写入新页时用户页边界常落在文件页中间。原来首段写入新页时可能清零下一段即将覆盖的数据。现在只在新页前补空洞，并在本次连续写入结束时清掉实际剩余的尾部。保留配额、部分写入和已有数据。试过回收短文件的空页索引，独立探针中的收益不到 1%，已撤掉。
- 按名查询过去会离开常驻系统调用路径，按 fd 查询还要组装中间字段数组。现在先复制单页内有终止符的短路径，重新查找叶节点和实时属性，直接按 ABI 固定偏移编码。权限、设备号、时间戳、硬链接数和已删除文件的旧 fd 仍取自当前节点。遇到监听、挂载、特殊文件、复杂路径或跨页访问就交给原处理流程。
- 在 LA 上，初版使常规读写慢了约 3% 到 5%。检查符号表发现编译器把返回循环内联到了调度函数。隔离属性处理并保留独立的用户态返回循环后，重新验证普通读写。

## 三轮交替冷启动

每轮顺序为基线 LA、基线 RV、候选 LA、候选 RV。每次在同一个内核上用主线已有的 [启动器](../os/src/disk/suite/run-lmbench.sh) 顺序执行原盘 musl 和 glibc 的完整 lmbench 脚本。下表为三轮中位数，箭头左侧为基线。创建与删除单位为文件/秒，系统调用单位为微秒/次。

| 操作 | RV glibc | RV musl | LA glibc | LA musl |
| --- | ---: | ---: | ---: | ---: |
| 0 KiB 创建 | 35870 → 42177 | 32071 → 37233 | 30240 → 39643 | 29358 → 37789 |
| 0 KiB 删除 | 37644 → 46775 | 36447 → 44030 | 32199 → 43992 | 31643 → 41450 |
| 1 KiB 创建 | 21576 → 24103 | 21332 → 22437 | 18967 → 22415 | 18431 → 21766 |
| 1 KiB 删除 | 35252 → 43200 | 34252 → 38376 | 31197 → 40945 | 30306 → 39216 |
| 4 KiB 创建 | 17619 → 20624 | 17013 → 19811 | 15891 → 19513 | 15488 → 19148 |
| 4 KiB 删除 | 35252 → 43193 | 34252 → 37595 | 31197 → 40989 | 30300 → 39179 |
| 10 KiB 创建 | 11311 → 13381 | 10923 → 13038 | 10555 → 12357 | 10345 → 12391 |
| 10 KiB 删除 | 34057 → 41441 | 33137 → 36216 | 30404 → 39598 | 29558 → 37926 |
| `stat` | 70.74 → 14.05 | 72.01 → 15.41 | 92.26 → 18.53 | 92.00 → 18.73 |
| `fstat` | 9.85 → 6.56 | 11.05 → 6.68 | 18.00 → 11.49 | 18.26 → 11.75 |
| `open/close` | 33.38 → 19.46 | 33.56 → 19.79 | 37.69 → 21.28 | 37.02 → 21.62 |
| `read` | 21.14 → 21.15 | 21.25 → 21.26 | 8.74 → 8.28 | 8.86 → 8.38 |
| `write` | 21.00 → 21.00 | 21.11 → 21.12 | 8.44 → 7.93 | 8.55 → 8.05 |

12 次启动中，24 个脚本均退出 0。逐项核对共 864 个正读数，每组均为 36/36。按每个组合的中位数，16 项创建吞吐提高 5.2% 至 31.1%，16 项删除提高 9.3% 至 36.6%。`stat` 延迟下降 78.6% 至 80.1%，`fstat` 下降 33.3% 至 39.5%。

用[历史公开脚本](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge/judge_lmbench-glibc.py)复算，四个组合各自总和的中位数相加从 188.96 到 193.82（+4.87）。这个数只用来比较同一环境里的 lmbench，不能外推到本届正式得分。

另取 [#130 的父提交](https://github.com/Xujunteng/OSKernel2026nailong/commit/6d1dc6d8cfec146d4bb027b0483db9e95555bb42) 的本地记录作历史参照。按表中列序，原 `stat` 为 84.55、85.78、74.25、74.15 微秒，`fstat` 为 8.04、9.23、13.94、14.17 微秒。本次四个组合的三轮读数均低于各自的历史值。

RV 的 `read` 和 `write` 延迟略增，幅度小于 0.05%。LA 的两项延迟降低了 5.4% 至 6.0%。RV musl 的 1 KiB 创建和 10 KiB 删除收益最小。基线和候选均有系统调用 278 未实现的诊断，未影响这四组脚本退出或指标采集。

## 复现与边界

使用仓库的 nightly-2025-05-20 和离线依赖。先在原始检出上运行下列检查。合成盘探针使用脚本原有 15 秒看门狗。按本机安装位置设置 QEMU、QEMU_LA、SBI、RV_CC、LA_JITTER_CC。

~~~sh
make fmt && make lint && make lint-la
make test
mkdir -p build
rustc --edition=2024 --test tests/ext4_host.rs -o build/ext4-tests
build/ext4-tests
make -j2 official-rv official-la
for probe in fileset inodes resident trap
do
    PROBE="$probe" sh scripts/test-a-trap-cost.sh rv la
done
PROBE=lsx sh scripts/test-a-trap-cost.sh la
for i in $(seq 2 10)
do
    PROBE=trap sh scripts/test-a-trap-cost.sh rv
done
~~~

- `make fmt`、`make lint`、`make lint-la`、默认 `make -j2 official-rv official-la` 均完成。独立 VFS 测试 286/286。来宾探针 18/18，含 RV 陷入测试连续 10 次、LA LSX 一次。每端实际创建、读回并删除 36,000 个 10 KiB 文件，再测试重建、保留旧 fd 及 131,136 个节点。来宾探针使用独立测试盘，RV 显式固件串口为 OpenSBI v1.7。
- 这台 i7-8550U 的默认 `make test` 有三次冷构建超过宿主测试的 120 秒，涉及过滤隐藏文件、修改链接脚本和并行构建。原 `main` 单独复跑也在过滤隐藏文件的检查中超时。只对宿主测试执行 `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4 make test` 后，237 项 Rust 测试及 134 项 Python 测试全部通过，未放宽任何超时。性能对照和整盘联调均使用仓库默认发布配置。
- 在空 Cargo 缓存中模拟移除隐藏文件后直接运行 `make all`，首次用时 132.49 秒。删除两个发布副本后重建用时 0.34 秒，均通过架构、入口地址与重发布检查。固定相同绝对构建路径时，过滤前后的两个 ELF 均逐字节一致。不同目录可能因第三方依赖的源码路径嵌入而不同。
- 默认发布 ELF 的 SHA-256 分别为 RV `a144036069f8d1a5545866a60ff512e9a9a02b3232694eba0dc9a7923062434c`、LA `83f1cbff6995e6a0f3ecff6fc86b5863c4496af13114bad92a7b08bbc3f44af3`。LA 联调版额外叠加校时补丁，摘要不同。

原盘使用团队固定的 pre-20250615 镜像。两端均为 QEMU 9.2.1、单核、1 GiB。RV 使用默认固件，串口为 OpenSBI v1.5.1。两组保留每脚本 1300 秒和宿主进程 7200 秒保护。未改 QEMU、脚本、测试盘、组预算或调度参数。

- RV 盘 SHA-256 为 `95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8`。
- LA 盘 SHA-256 为 `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50`。
- LA 的基线和候选实验都叠加了交给 B 复核的 RTC 校时补丁，SHA-256 为 `e26f12d73269d2d967238a86fedadcf315cfd241c51bf68d7334bf9097e40404`。主线的固定轮数校时在指令时钟下可能只剩整秒精度。这份实验补丁留给 B 处理，未进入文件优化分支。未经校时的 LA 结果不可直接与表格对比。

为缩短对照周期，在两份独立诊断副本上只缩小启动脚本集合。在 [official.rs](../os/src/disk/suite/official.rs) 发现脚本之后、排序之前，加入下面一行。交付源码保留全部脚本。LA 先用 `sha256sum` 核对上面的实验补丁，再在两个诊断副本各执行一次 `git apply "$RTC_PATCH"`。单独验证文件分支时不叠加校时补丁。发布构建和诊断构建的输出目录要分开。

~~~rust
scripts.retain(|s| s.group == "lmbench" && matches!(s.cwd, "/musl" | "/glibc"));
~~~

在各自的构建目录运行。变量 RV_IMG、LA_IMG 指向只读原盘，两次启动分别保存串口和退出码，每次都应返回 0。

~~~sh
set -e
make -j2 official-rv official-la
timeout -k 4s 7200s qemu-system-riscv64 -machine virt -kernel kernel-rv \
  -m 1G -nographic -smp 1 -bios default \
  -drive file="$RV_IMG",if=none,format=raw,id=x0,readonly=on \
  -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 -no-reboot \
  -device virtio-net-device,netdev=net -netdev user,id=net \
  -icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm >rv.log 2>&1
timeout -k 4s 7200s qemu-system-loongarch64 -kernel kernel-la \
  -m 1G -nographic -smp 1 \
  -drive file="$LA_IMG",if=none,format=raw,id=x0,readonly=on \
  -device virtio-blk-pci,drive=x0 -no-reboot \
  -device virtio-net-pci,netdev=net0 -netdev user,id=net0 \
  -icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm >la.log 2>&1
~~~

核验四个完整脚本的起止、36 个正读数和退出码。下面的检查也适用于未筛选原盘的 lmbench 段。

~~~sh
PYTHONPATH=scripts python3 - <<'PY'
from pathlib import Path
from verify_a_perf import span, lmbench
for arch in ("rv", "la"):
    log = Path(arch + ".log").read_text(errors="replace")
    assert "[contest] finished all" in log
    assert "kernel panic" not in log and "panicked at" not in log
    for libc in ("musl", "glibc"):
        name = "lmbench-" + libc
        group, tail = span(log, f"#### OS COMP TEST GROUP START {name} ####",
                           f"#### OS COMP TEST GROUP END {name} ####")
        assert f"[contest] finished /{libc}/lmbench_testcode.sh: exit 0" in tail
        print(arch, name, lmbench(group))
PY
~~~
