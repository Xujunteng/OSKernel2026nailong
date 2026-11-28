# C 第三轮文件系统与历史盘联调

## 候选与来源

2026-11-28 在 GitHub 核对 24 个 PR 的讨论以及 25 个远程分支的提交。远程 main 为 `405db35`，本轮基线为 #24 的 `2fb400d45daf17b9abce4e8d5c7e87e119b340f9`，祖先包含 #22 的 `1037b2620069ad966e0d342a6dbff1f5c328d8fe` 和 #23 的 `bd0d1e9`。独立 C 续作分支为 `feat/c-filesystem-persistence`，评审入口为 [草稿 PR #25](https://github.com/Xujunteng/OSKernel2026nailong/pull/25)。 [#22](https://github.com/Xujunteng/OSKernel2026nailong/pull/22) · [#24](https://github.com/Xujunteng/OSKernel2026nailong/pull/24)

B 的 #21 远程头为 `8e4fb9c9de2a6e676c9ef7bf8e59574d2f3220aa`。GitHub 无法解析 `d465bca71bf1667843300804e18d479bf07bb1df` 或之前四个候选，最新评论也确认 RTC 候选仍在本地，只移植了 #24 的 RTC。B 报告的 RV musl 53/55 来自其 WSL 两次冷启动。本文实际复跑的是含 A #22、B 公开 #21 和 C #24 的续作版本。B 新候选的 VFAT、VFS 时间戳、`/dev/null`、文件系统及运行器合并情况待取得提交后核对。 [B 的报告](https://github.com/Xujunteng/OSKernel2026nailong/pull/21#issuecomment-7238083392)

宿主 Rust 1.99.1、QEMU 8.2.2、RV 串口 OpenSBI 1.7。读盘回归使用只读的 `pre-20250615` 历史盘或其既有 MBR 副本。虚拟机套件日志记录读盘参数、ELF 摘要、用例状态和原始串口。判分固定 `d1bb3a3c4b27274e196a2648518525c1a304e339`。本届评测平台构建一致性留到最终交付阶段。 [历史盘](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615) · [公开判分器](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339)

## 挂载、元数据与持久化

- `/proc/mounts` 实时读取挂载表，裸 EXT4 显示 `/dev/vda`，分区根显示 `/dev/vda1`。VFAT 显示实际设备、挂载点及只读或读写状态，成功卸载后消失。输出转义挂载路径中的空白和反斜线，分段读取保留正确的文件偏移。
- RV 继续使用 VirtIO MMIO v1，LA 继续使用 VirtIO PCI。合规的可写设备协商 `VIRTIO_BLK_F_FLUSH`，执行 `OUT` 和 `FLUSH`。扇区写使两架构的缓存失效。VFAT 有显式 `rw` 选项时才启用写入，写入范围限定在独立 MBR 分区。 [VirtIO 1.2](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html)
- 已验证短文件名创建、写入、追加、截断、位置向量写、补零与跨簇读回。FAT 及空间统计随簇分配和释放更新，属性和块数来自挂载卷。重复创建返回 EEXIST、空间不足返回 ENOSPC，仍有 fd 或 cwd 时卸载返回 EBUSY，只读回挂后写入访问返回 EROFS。两个架构均执行 `fsync`、`fdatasync` 和卸载 flush，并从同一镜像冷启动重新核对持久字节。宿主 `fsck.fat -n` 检查通过，EXT4 第一分区与创建时的 SHA-256 相同。
- 当前可写范围为 FAT32 常规文件及既有目录空槽。长名仍可读取。可写 EXT4、目录增长、创建和删除目录、VFAT unlink/rename、长名创建、写入时的时间戳更新、FAT mmap 和崩溃恢复仍待实现。带缓存的多扇区更新需要正常同步，本轮验证了正常运行和重启读回。iozone 和文件 LTP 尚未在这个可写卷上实际获得成绩。
- 新增双架构 `/dev/zero`，提供零流读取、写入丢弃、字符设备属性和目录枚举。lmbench 的 `lat_syscall read` 使用该设备。 [lmbench 原项目说明](https://lmbench.sourceforge.net/man/lat_syscall.8.html)
- 双架构 VFS、VFAT 和 fd/cwd/共享映射/execve 探针通过，RV 管道阻塞和超时探针通过。宿主 EXT4/VFS 35 项和运行器 9 项通过。现有 RAM 测试覆盖同步接口、截断、向量 I/O、权限、目录和 `utimensat`。双架构的历史盘 `write/getpid` 原程序复跑通过。B 的加载器可用现有共享 `FileState::read_exec` 读取可执行文件完整字节。该接口按调用者 cwd 解析、跟随链接，并校验执行位、文件类型及缓冲容量。解释器路径映射、shebang 参数、PT_INTERP 装载与 TLS 仍由加载器处理。

## BusyBox 和 BASIC

musl 原脚本默认时钟，两架构脚本和 QEMU 均退出 0。

| 架构 | 固定判分 | 后台 `sleep` 的 `kill $!` |
| --- | ---: | --- |
| RV | 51/55 | 已无 `/dev/null` 打开错误，`kill` 返回 ENOSYS 129 |
| LA | 54/55 | 原脚本实际打印成功标记 |

RV 另外失去 `dmesg`、`free`。两个架构的原始 `busybox_cmd.txt` 都含后台 `kill $!`，均不含 `kill 10`。后者由固定判分器预置，原脚本均没有对应执行或成功标记。RV 的 `/dev/null` 支持能通过重定向阶段，B 新信号候选与 C 的端到端组合尚未取得。一次用 180 秒来宾超时的基线尝试在两架构均未闭合原脚本，随后按下列较长期限取得最终成绩。

| BASIC | 历史裸盘，默认时钟 | MBR/VFAT 副本，默认时钟 | MBR/VFAT 副本，RV 指令时钟 |
| --- | ---: | ---: | ---: |
| RV musl | 30/32 | 31/32 | 32/32 |
| RV glibc | 30/32 | 31/32 | 32/32 |
| LA musl | 30/32 | 32/32 | — |
| LA glibc | 30/32 | 32/32 | — |

裸盘没有第二分区，真实 `mount`、`umount` 未过。MBR 副本四组的两题均为 5/5。RV 默认时钟两组 `pipe` 实际退出 0，串口 `cpid:` 输出交错，在设备补齐后的复验中，公开判分分别为 0/4 和 1/4。保留 `final-basic-mbr/rv/0022.serial`、`0054.serial`，以及 `final-basic-mbr-icount` 对照。设备补齐前的 `basic-mbr` 分别为 1/4 和 0/4，两个用例同样退出 0。

## 高级组和 42 个适用组合

运行器新增 `--original-script`。在盘内对应 libc 目录执行未经修改的原脚本，由实际 BusyBox 安装 applet、设置 PATH 并执行原脚本。lmbench 额外准备 `/tmp`，原脚本自身负责 `/var/tmp` 和测试命令。独立来宾文件准备探针在两架构完成 `mkdir`、`touch`、`cp hello /tmp` 和逐字节 `cmp`。之后原组仍各自实际运行，RV 输出 `latency measurements` 后故障，LA 在该组到达来宾期限。套件复用看门狗、进程清理、逐用例日志与公开判分器，只对有序且完整的原组起止标记区间判分。网络测试 VM 均使用 `-nic none`，脚本只尝试来宾回环。

新台账从原盘提取 42 个适用组合、12,342 条调用和 8,804 条 ELF 调用。下表的 LTP 数字为实际抽样量，性能组的 `0` 表示完整原组输出经公开判分没有非零测量。libctest 复跑一个已知入口；B 的 102/107 对应的 5 个失败名和原始日志仍待提供。

| 组 | RV musl | RV glibc | LA musl | LA glibc |
| --- | --- | --- | --- | --- |
| BASIC | 裸盘 30/32，副本 31/32，指令时钟 32/32 | 裸盘 30/32，副本 31/32，指令时钟 32/32 | 裸盘 30/32，副本 32/32 | 裸盘 30/32，副本 32/32 |
| BusyBox | 51/55 | shell TLS 拒绝 | 54/55 | shell TLS 拒绝 |
| Lua | 0/9，`./test.sh` 无法执行 | shell TLS 拒绝 | 0/9，`./test.sh` 执行格式错误 | shell TLS 拒绝 |
| libctest | 1/217 个入口样本，先报 `sigtimedwait` ENOSYS | 不适用 | 1/217 个入口样本，`getrlimit` ENOSYS | 不适用 |
| libcbench | 访存异常，0/27 个测量 | ELF TLS 拒绝 | 13/27 个测量 | ELF TLS 拒绝 |
| cyclictest | 原组 0，`./cyclictest` 无法执行 | shell TLS 拒绝 | 原组 0，`./cyclictest` 执行格式错误 | shell TLS 拒绝 |
| iozone | 原组 0，`./iozone` 无法执行 | shell TLS 拒绝 | 原组 0，`./iozone` 执行格式错误 | shell TLS 拒绝 |
| lmbench | 原组故障，未形成判分区间 | shell TLS 拒绝 | 原组来宾超时，未形成判分区间 | shell TLS 拒绝 |
| iperf | 原组访存异常，未形成判分区间 | shell TLS 拒绝 | 原组 0，六项均缺 `/dev/urandom` | shell TLS 拒绝 |
| netperf | 原组 0，`./netserver` 无法执行 | shell TLS 拒绝 | 原组 0，`./netserver` 执行格式错误 | shell TLS 拒绝 |
| 文件 LTP | 8/2820，PIE 解释器标记 | 8/2840，动态 PIE | 8/2820，带解释器的 ET_EXEC | 8/2840，动态 PIE |

iozone 的 32 个命令另外直接启动。两架构各 8 项 musl 的首错均为 interpreted ET_EXEC，两架构各 8 项 glibc 的首错均为动态 PIE 依赖，均未到达文件 I/O。证据为 `iozone-direct`。

抽样 LTP 为 `fsync01`、`ftruncate01`、`open01`、`preadv01`、`pwritev01`、`read01`、`renameat201` 和 `utimensat01`。32 个样本均在 ELF 装载被拒。Lua helper `/musl/test.sh` 在盘中存在，需 B 的 shebang 支持。Shell 退出 0 只说明原脚本走到退出点，组内失败仍按原串口和固定判分报告。

## 接口交接

- A 侧块设备接口已由本分支接通现有 RV/LA VirtIO，后续若把持久卷挂到独立第二个设备，需要多设备识别、独立队列/DMA 与 flush 能力。请帮忙用两条 RV `pipe` 串口和指令时钟对照检查调度与串口时序。cyclictest 联调需要计时、亲和性与调度策略接口。网络组需回环网络路径和唤醒约定。LA iperf 的第一处可见错误为无法打开 `/dev/urandom`，请提供由真实熵设备支撑的填充接口，供 C 接入 VFS。
- B 请发布 `d465bca` 或后续可获取提交，并提供 RV 静态 libctest 102/107 的逐项失败清单、`result.json` 与串口。C 续作已验证 `/dev/null` 将 RV 后台任务推进到 `kill`。取得候选后，以 #24 完整 VFS、VFAT、RTC 和运行器核对合并，再复跑两架构。Lua、iozone 与文件 LTP 需要 shebang、PT_INTERP、动态依赖和 TLS。cyclictest 需要线程、futex 和信号终止，网络组需要 socket/bind/listen/connect 及 fd/poll 就绪接口。C 可在现有 VFS 上联调 socket fd 和 poll。

## 复现和日志

本轮证据根目录为 `build/c-round3`。每组目录内留存 `result.json`、原始串口 `serial.log`、单用例串口及 manifest。持久化验证还保留独立盘、两次冷启动和 `fsck.log`。QEMU 与宿主证据使用本地 `6872165`、`49ca68f`、`ca7ec61` 和 `ddb53db`，各报告注明对应源码。复验目录以 `final-` 或 `verified-` 开头。GitHub 上对应提交 `eaa0259`、`4b0de0c`、`352b71c` 和 `cf8031a`，经树摘要核对源码完全一致。

在独立检出执行以下命令。历史盘目录和固定判分器路径按本机调整。

```sh
rv=/home/xjt/images/pre-20250615/sdcard-rv.img
la=/home/xjt/images/pre-20250615/sdcard-la.img
judge=/home/xjt/OSKernel2026nailong/build/c-round2/judge
out=$(mktemp -d /tmp/nailong-c-round3-evidence-XXXXXX)
export CARGO_NET_OFFLINE=true
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin

python3 scripts/test_inventory.py --rv-image "$rv" --la-image "$la" --judge "$judge" --output "$out/inventory.json"
python3 scripts/test-c-vfat.py --history-inventory "$out/inventory.json" --output "$out/mbr"
python3 scripts/test-c-vfat.py --output "$out/vfat-ro"
python3 scripts/test-c-vfat.py --persistent --output "$out/vfat-persistent"
python3 scripts/test-c-vfs.py --output "$out/vfs"
python3 scripts/test-c-process-vfs.py --checkout "$PWD" --expect-execve --output "$out/process-vfs"
rustc --edition=2024 --test tests/ext4_host.rs -o "$out/ext4-host"
"$out/ext4-host"
python3 -m unittest discover -s tests -p test_disk_suite.py
make smoke-disk-kernels SD_IMAGE="$rv" LA_IMAGE="$la" TIMEOUT=50

suite() { python3 scripts/run_disk_suite.py "$out/inventory.json" --judge "$judge" "$@"; }
suite --group basic --case-timeout 20 --rv-user-timeout-ms 10000 --la-user-timeout-ms 10000 --timeout 170 --output "$out/basic-bare"
python3 scripts/run_disk_suite.py "$out/mbr/inventory.json" --judge "$judge" --group basic --case-timeout 20 --rv-user-timeout-ms 10000 --la-user-timeout-ms 10000 --timeout 180 --output "$out/basic-mbr"

cat > "$out/qemu-rv-icount" <<'SH'
#!/bin/sh
exec qemu-system-riscv64 -icount shift=3,align=off,sleep=off -rtc clock=vm "$@"
SH
chmod +x "$out/qemu-rv-icount"
QEMU="$out/qemu-rv-icount" python3 scripts/run_disk_suite.py "$out/mbr/inventory.json" --judge "$judge" --arch rv --group basic --case-timeout 32 --rv-user-timeout-ms 15000 --timeout 180 --output "$out/basic-mbr-icount"

suite --arch rv --libc musl --group busybox --case busybox_testcode.sh --busybox-script --install-busybox-applets --case-timeout 450 --rv-user-timeout-ms 300000 --timeout 470 --output "$out/busybox-rv"
suite --arch la --libc musl --group busybox --case busybox_testcode.sh --busybox-script --case-timeout 450 --la-user-timeout-ms 400000 --timeout 470 --output "$out/busybox-la"
suite --libc glibc --group busybox --case busybox_testcode.sh --busybox-script --case-timeout 50 --rv-user-timeout-ms 45000 --la-user-timeout-ms 45000 --timeout 110 --output "$out/busybox-glibc"
suite --original-script lmbench --original-script cyclictest --original-script iperf --original-script netperf --original-script iozone --case-timeout 80 --rv-user-timeout-ms 70000 --la-user-timeout-ms 70000 --timeout 850 --resume-timeouts --output "$out/advanced"
suite --group libctest --case 'entry-static.exe argv' --case-timeout 25 --rv-user-timeout-ms 20000 --la-user-timeout-ms 20000 --timeout 60 --output "$out/libctest-entry"
suite --group iozone --case-timeout 20 --rv-user-timeout-ms 10000 --la-user-timeout-ms 10000 --timeout 190 --output "$out/iozone-direct"
suite --group libcbench --case-timeout 140 --rv-user-timeout-ms 125000 --la-user-timeout-ms 125000 --timeout 320 --output "$out/libcbench"
suite --group lua --case lua:lua_testcode.sh --lua-script --group ltp --case ltp:fsync01 --case ltp:ftruncate01 --case ltp:open01 --case ltp:preadv01 --case ltp:pwritev01 --case ltp:read01 --case ltp:renameat201 --case ltp:utimensat01 --case-timeout 60 --rv-user-timeout-ms 45000 --la-user-timeout-ms 45000 --timeout 220 --output "$out/lua-file-ltp"
```

独立 lmbench 文件准备探针从相同盘读取 BusyBox 和 `hello`，不调用判分器。

```sh
PYTHONPATH=scripts python3 - "$out/inventory.json" "$out/lmbench-setup" <<'PY'
import json
import sys
from pathlib import Path
from run_disk_suite import installed_busybox_argv, run
from source_identity import source_identity
from test_inventory import json_write

inventory = json.loads(Path(sys.argv[1]).read_text())
out = Path(sys.argv[2])
report = {"source": source_identity(Path.cwd()), "arches": {}}
for arch in ("rv", "la"):
    busybox = next(g["cases"][0] for g in inventory["combinations"]
                   if (g["arch"], g["libc"], g["group"]) == (arch, "musl", "busybox"))
    case = {**busybox, "argv": ["sh", "-c",
            './busybox mkdir -p /var/tmp && ./busybox touch /var/tmp/lmbench && '
            'cp hello /tmp && ./busybox cmp hello /tmp/hello && '
            './busybox test -f /var/tmp/lmbench'], "user_timeout_ms": 60_000}
    case["launch_argv"] = installed_busybox_argv(case, prepare_tmp=True)
    group = {"group": "lmbench", "libc": "musl", "cases": [case]}
    boot = run(arch, [(group, [case])], inventory["images"][arch], out / arch, 100, None, 80)
    report["arches"][arch] = {"boot": boot, "case": case}
    json_write(out / "result.json", report)
sys.exit(not all(r["case"]["status"] == "exit_ok" and r["boot"]["completed"]
                 for r in report["arches"].values()))
PY
```
