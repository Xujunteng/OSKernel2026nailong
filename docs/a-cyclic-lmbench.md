# cyclictest 与 lmbench 定向复跑

## 比较口径

[2026-12-19 公开评测对照表](https://gitlab.eduxiji.net/T2026104869913133/oskernel2026-t2026104869913133/-/blob/main/evidence/official-eval-24-20261219/README.md)中，总分超过 2700 的第 2 到第 5 名的两组中位数分别是 27.37 和 250.80。该表只给组分，不能据此推断某个实现必有多少收益。本地用同一台机器、同一时钟复跑，公开历史判分器的结果仅用于估计方向，不能替代正式评测。慢机器、CPU 降频、后台编译以及串口输出尤其影响最大延迟。比较时分开冷启动，禁止同时跑另一个 QEMU 或编译任务。

## 变更边界

- 在 RV ch5 和现有 LA 单核调度器中，按实际占用计 FIFO 带宽。每 20 ms 为一个窗口，RV 和 LA 的 FIFO 预算分别为 14 和 16 ms。保留普通任务的轮转机会。按当前的最早期限唤醒。短等待保留栈时，仍受排在前面的事件、信号和任务期限约束。负载下最多 125 µs 的尾段也扣预算。独立测试让 FIFO 持续运行，检查两个普通任务各自取得进展。
- RV 将用户子树与仅限 S 态的 RAM、栈和设备映射组合到交替的临时根。无法组合时仍走原路径。访问用户内存只认原用户页表，写时复制、页表变动、地址空间切换和回收必须失效或退出常驻路径。只调整 MMIO 虚拟地址，设备收到的仍是物理 DMA 地址。LA 保留有限个备用地址空间，跟踪页表和 ASID 的有效性。信号、故障与等待回退必须保留原始 PC、掩码、寄存器和超时语义。
- LA 在高编号进程 fork 时，把少量私有数据和栈顶放在同一个连续区间，减少批量创建进程时首次触碰的物理内存跨度。每个进程仍预留全部栈和解除只读共享所需的页，文件页借用共用一张分配位图。空间不足时沿用原连续布局。exec 必须先取得完整的新布局，重分配失败保留旧映射。高内存压力下，剩余页总数够用也可能因缺少连续区间返回 ENOMEM。
- 两端仅对可一次完成的匿名字节管道使用整页传输。先保留队列语义，再逐段检查最多 17 个用户页，确认后才复制。写时复制未解除、权限不足、半页队首、包模式或监控等情况走原路径。一次传完并填满或排空管道时允许普通进程让出处理器，不主动轮转 FIFO。单测检查逆序物理页、首尾越界字节与末页不可访问，来宾 resident 覆盖 fork 后跨页读写与部分成功。
- 两端共用 VFS。短管道保存未读后缀，增长时转到普通队列，分包模式和通知保留原语义。常驻路径仅处理能完整核查的操作，复杂权限、映射、监听和锁回到完整实现。RAM 文件节点每 16 个一批，命名空间上限 262,144 个。前 8,192 个从内核堆分配，此后按需借用有 VM 保留量的物理页。若无可借页，仅允许在前 65,536 个范围内回退到堆。目录链接数内部用 32 位保存，向现有 16 位元数据接口报告时饱和。长文件名按需分配。文件页上限 640 MiB，按实际可借内存和 VM 保留量限制，未预分配 640 MiB。目录条目计数包含硬链接。文件页编号和管道页编号能跨过 65,535。
- [lat_fs](https://github.com/intel/lmbench/blob/master/src/lat_fs.c#L99-L115) 的循环没有用每个创建结果过滤计数。原来实际遇到过 ENOSPC。必须另测写入、读回和复用，不能把创建失败后的高吞吐当提升。独立客体测试写入 36,000 个 10 KiB 文件、核对各页标记、删除并再建 1,024 个。另用独立的 `inodes` 回归逐项创建和删除 131,136 个文件，抽样校验重复创建、数据读回和编号复用。
- **历史实现，已[移除](test-flow-review.md)。** 历史盘的 `hello` 是引用安装目录的文本启动器，脚本执行 `lat_proc` 的时点早于复制。在每组独立的临时工作区补齐安装路径、解释器和 `/tmp/hello`，链接到当前 libc 目录的真实 `lmbench_all`。不覆盖已有入口，不改盘内脚本、二进制、测量时长、时钟、测试组顺序或输出。

## 快速回归

使用仓库工具链、[环境准备](environment.md)和两端对应的交叉编译器。使用 QEMU 9.2.1、RV OpenSBI 1.7、1 核 1 GiB、默认时钟和仓库固定的 pre-20250615 两张原盘。使用绝对路径设置 `QEMU`、`QEMU_LA`、`SBI`、`RV_IMG`、`LA_IMG`。先在根目录执行以下命令。

```sh
set -eu
make fmt lint lint-la
make -j2 official-rv official-la
for arch in rv la; do
    for probe in resident fifo trap fileset inodes fork-image; do
        PROBE="$probe" sh scripts/test-a-trap-cost.sh "$arch"
    done
done
PROBE=lsx sh scripts/test-a-trap-cost.sh la
rustc --edition=2024 --test os/src/sbi_alarm.rs -o build/test-sbi-alarm
build/test-sbi-alarm
python3 -m unittest discover -s tests -p test_a_perf.py
```

`fork-image` 用自建小盘做三轮验证。先阻塞 11 个子进程，令下一个子进程改写解除只读映射的页、访问九页栈、再次 fork 并 exec，随后逐个核对退出码和父进程内容。两端都应输出 `fork image checks passed`，脚本退出 0。

### 信号与唤醒专项

- RV 返回原任务时，新出现的普通就绪任务只能缩短已设定的期限。单测在休眠截止前、恰好到期和过期后分别尝试设置新时间片。用 `for i in $(seq 1 30); do PROBE=trap sh scripts/test-a-trap-cost.sh rv || exit 1; done` 串行冷启动，保留原来的 5 ms 休眠和 50,000 次循环上限。
- LA 的 `lsx` 探针分别使用 tkill、同进程 kill 和跨页栈上的 kill。处理函数改写全部 32 个向量寄存器、FCC 与 FCSR。返回后逐位对照高低两半和栈上保存的值，检查 16 字节对齐、扩展头和结束标记。第三次投递的栈顶位于页内偏移 960，扩大的 1,136 字节帧必须跨页。
- 双架构 `inodes` 在创建超过 65,535 个文件后保留已删除文件的描述符，重建同名文件，检查旧描述符能读到原内容且写入不会改变新文件。

## 原盘复现

下列命令只在临时副本里缩小发现范围，两组仍在同一次启动中按原顺序执行。不要把定向内核作为提交产物。两张盘启动前、后分别比对 `tools/{,loongarch-}firstcase-fixture.json` 的 `image_sha256`。退出码和日志要同时核对，保留临时目录以便复审。

```sh
set -eu
: "${RV_IMG:?}" "${LA_IMG:?}" "${SBI:?}"
"$QEMU" --version
"$QEMU_LA" --version
dir=$(mktemp -d)
echo "$dir"
git archive HEAD | tar -xf - -C "$dir"
cd "$dir"
sha256sum "$RV_IMG" "$LA_IMG" > images.sha256
python3 - <<'PY'
import json, pathlib
for line, prefix in zip(pathlib.Path("images.sha256").read_text().splitlines(), ("", "loongarch-")):
    fixture = pathlib.Path("tools") / (prefix + "firstcase-fixture.json")
    if not line.startswith(json.loads(fixture.read_text())["image_sha256"] + " "):
        raise SystemExit("unexpected disk")
p = pathlib.Path("os/src/disk/suite/official.rs")
s = p.read_text()
mark = "    scripts.sort_by_key"
if s.count(mark) != 1:
    raise SystemExit("check the discovery order")
p.write_text(s.replace(mark, '    scripts.retain(|s| s.cwd=="/" || matches!(s.group.as_str(), "cyclictest" | "lmbench") && matches!(s.cwd, "/musl" | "/glibc"));\n' + mark))
PY
make -j2 official-rv official-la
sha256sum kernel-rv kernel-la
timeout -k 5 7200 sh scripts/qemu.sh -m 1G -nic none \
    -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0 \
    -drive "file=$RV_IMG,format=raw,if=none,id=d0,readonly=on" >rv.log 2>&1
python3 scripts/verify_a_perf.py rv rv.log
timeout -k 5 7200 sh scripts/qemu-la.sh \
    -device virtio-blk-pci,drive=d0,disable-legacy=on \
    -drive "file=$LA_IMG,format=raw,if=none,id=d0,readonly=on" >la.log 2>&1
python3 scripts/verify_a_perf.py la la.log
sha256sum -c images.sha256
```

核对脚本按每个 libc 独立检查空载和带载 P1、P8 的线程号、优先级、间隔和非零采样，并打印每个场景各线程最大延迟的均值，单位 µs。Hackbench 要能看到 400 任务、终止、计时和脚本退出。LA 可能先打印组结束，再由仍受监督的子进程输出计时，边界最迟到该脚本返回。精确的逐 PID 回收需另开跟踪，不能仅由这份串口推断。lmbench 要看到全部 36 项正值，包括 96 进程切换。这些是结果完整性检查，没有用时间快慢判定功能正确性。
