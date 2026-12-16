# LA 缓存取指异常与停止状态回归

## 原版 QEMU 9.2.1 的内核实验

`la-nx-guard` 是单核可选功能。无需重编 QEMU，不改变用户页表、磁盘和启动参数。默认比赛构建仍用 `la-nx-refill`。两者的差别如下。

| 模式 | 首次 NX 取指 | 读后跳转和相邻 NX 页 | 数据访问 |
|---|---|---|---|
| 默认填充 | PIF | 原版 9.2.1 有 PNX 递归风险 | 常规硬件访存 |
| 内核保护实验 | PIF | PIF，PLV3，BADV 和 ERA 均指向目标 | PLV0 解释或在受检 PLV3 窗口中执行 |

常规保护路径中，TLB 填充时两项分别检查，NX 项只在临时翻译里置为无效，不影响同对的可执行页。指令取页无效直接走现有异常处理。用户数据读写触发 PIL/PIS 时，从 BADI 取指令编码，核对有效地址、访问方向、页表用户权限及 RAM 归属。只读写入保留 PME，禁止读取保留 PNR，未映射页交还原有 VM 处理。跨页标量写先检查两页。自首条标量访存起，一次最多解释 4096 条指令，按原指令计数，每 16 条以内检查定时器中断。相邻访存间支持部分整数运算、PCADDU12I、B、BL、JIRL、BEQZ/BNEZ、BEQ/BNE 和有符号及无符号比较分支。未支持的指令、未确认权限或后续跨页数据访问都在下一条未执行的 PC 交还 PLV3。每个调度片只启动一次定时器，累计各段 PLV3 时间。

同一次陷入期间，单核上的用户映射保持不变。每次越出当前代码页，都按完整虚页号查找八槽缓存或重新核验 PLV3 执行权限。只缓存地址，按实际 PC 读取指令。间接跳转先读取旧基址，再提交链接寄存器，未对齐目标交还 PLV3 处理。读写翻译各四槽，以基址寄存器低两位分槽，使用完整虚页地址判断命中。后续读取允许已验证可读的代码页，写入仍要求可写的 NX 页。所有缓存都在本次陷入结束时丢弃。

重复字扫描只记录已经完成的连续非零区间、物理起始地址和符号扩展后的最大值。再次从相同地址开始、查找值严格大于该上界时，可复用整组四个字的比较结果。仍检查指令形状、当前页范围、剩余预算与中断，保留最后一个已读的值。终止字和不足一组的尾部重新读取。任何重叠标量写都按物理范围使记录失效，包括经另一虚拟地址写入的情形。批量写后直接结束本次解释。

支持常用整数、标量浮点、指针及索引寻址、对齐的字和双字 AMO。因为异常返回会丢失保留状态，对 LL 后最多八条内的部分寄存器运算、BEQ/BNE 和同地址同宽 SC 做有限处理。向前跳转到 SC 路径时继续核对，跳出时不写内存，匹配时用原子比较交换决定写入是否成功。未覆盖所有原子序列、向量或复杂访存。无法解码时停止并报告非法指令，不重试同一个访问。每次栈访问都可能陷入内核，原盘回归已确认有脚本超时，请保持默认构建。

```sh
# QEMU_LA 指向未改动的 9.2.1，LA_IMAGE 可省略。
make smoke-la-nx-guard TIMEOUT=8 LA_IMAGE="$la_image"
make lint-la FEATURES=la-nx-hit-probe,la-nx-guard
python3 -m unittest discover -s tests -p test_la_platform.py
# 可选的带脚本实验内核，产物和默认 kernel-la 分离。
make build-la FEATURES=official,ltp-job-groups,la-nx-guard \
    LA_TARGET_DIR=target/la-guard-official LA_KERNEL=build/kernels/la-guard-suite.elf
```

平台探针验证数据读取结果、权限、未对齐访存、跨页写失败不改变前页、AMO 和条件存储后再验证两种跳转。宿主分别要求两条 PIF 记录及后续解除映射和关机。原 `smoke-la-nx` 仍严格要求 PNX，不能拿两种结果互相替代。

### 从用户进程复跑

以下脚本只在临时目录中创建新盘。环境变量 `BB_ROOT` 应指向含有 `musl/busybox` 和 `glibc/busybox` 的 LA 历史盘提取目录。先按上面的方式生成实验内核。

```sh
out=$(mktemp -d)
PYTHONPATH=scripts python3 - "$out" <<'PY'
import os, shutil, sys
from pathlib import Path
from static_disk_probe import build_probe, root_image
out = Path(sys.argv[1])
build_probe("la", "a_la_nx_guard.rs", out / "user")
for lib in ("musl", "glibc"):
    root = out / "root" / lib
    root.mkdir(parents=True)
    shutil.copy(Path(os.environ["BB_ROOT"]) / lib / "busybox", root)
    shutil.copy(out / "user", root)
    (root / "nx_testcode.sh").write_text("./user\n")
root_image(out, out / "root")
PY
KERNEL_LA="$PWD/build/kernels/la-guard-suite.elf" timeout 95 sh scripts/qemu-la.sh \
  -drive "file=$out/root.img,format=raw,if=none,id=d0,readonly=on" \
  -device virtio-blk-pci,drive=d0,disable-legacy=on
```

两套 BusyBox 各启动同一份静态探针。子进程读取匿名 RW 页后立即跳转到该页，父进程校验相同 PID 和原始等待状态 11。应两次看到 `NX read+jump wait4 SIGSEGV verified`、两个脚本各退出 0、内核完成两项并关机。

### 2026-12-14 修复前对照（`552f99e`）

未修改的 QEMU 9.2.1，单核 1 GiB，平台探针连续三轮无盘和只读带盘均通过。原 PNX 对照仍在已读页超时。另用只读定向 EXT4 盘（SHA-256 `90d83f056d0de61ab1822860c4cb6f507e6583109c184183e08b148a588f18f9`）运行两套 BusyBox 的 LTP 脚本和后续脚本。以下为各一次独立运行的宿主耗时，保留每个 LTP 子任务 15 秒预算。

| 内核 | 耗时 | musl crash01 / dup01 | glibc crash01 / dup01 |
|---|---:|---|---|
| 默认 | 11.557 s | 0 / 0 | 0 / 0 |
| 实验，逐条访存 | 61.927 s | 137 / 137 | 0 / 0 |
| 实验，连续访存 | 49.999 s | 137 / 137 | 0 / 0 |

这里的 137 来自子任务超时后收到 SIGKILL，外层脚本仍会退出 0。下节记录了该超时的定位和修复结果。

### musl 子进程超时复核（`d21e182`）

在 `552f99e` 上单独采样，两个用例反复回到 LA musl 解释器的 `pthread_mutex_lock`。该实现先用 LL.W 读取锁字，值为零时 BEQZ 向前跳到准备新值和 SC.W 的路径。旧实现遇到跳转便返回用户态，导致 SC.W 丢失保留状态，失败后重新尝试加锁。平台探针只尝试一次即可复现，旧实现的条件写入结果和锁字为 `[0, 0]`，修复后为 `[1, 16]`。

该版只在原有八条指令范围内跟随短前向条件分支。找到同地址、同宽度的 SC 后，仍检查写权限并用比较交换确定成功位。遇到其他指令、回跳或超出范围时，回到第一次已跳转的位置，丢弃其后的暂存寄存器。原有跳过 SC 时内存不变的对照保留。

下表为同一实验内核、同一只读定向盘连续三次独立启动的宿主串口时间。两题分别从脚本的 `RUN LTP CASE` 计到它记录实际退出码的一行，含脚本开销。内核仍从子进程创建开始执行原 15 秒预算。整轮还包含两套 BusyBox 启动和两个后续脚本。

| 冷启动 | musl crash01 | musl dup01 | glibc crash01 | glibc dup01 | 整轮 |
|---|---:|---:|---:|---:|---:|
| 1 | 1.487 s | 0.609 s | 2.419 s | 1.118 s | 20.959 s |
| 2 | 1.501 s | 0.716 s | 2.433 s | 1.125 s | 22.574 s |
| 3 | 1.306 s | 0.706 s | 2.439 s | 1.066 s | 21.025 s |

三轮均为 crash01 一条 TPASS、dup01 两条 TPASS，子任务退出码均为 0。LTP 脚本各有 15 次 fork 和 15 次回收，后续脚本各为 3 次，QEMU 均正常退出。两套 BusyBox 的独立 NX 子进程探针也通过。这里仅验证定向盘，实验配置仍比默认配置慢。

按上面的构建命令生成内核，`LTP_IMAGE` 指向相同布局的只读定向盘。脚本固定输出 `FAIL LTP CASE` 前缀，必须联合检查末尾的实际退出码、TPASS 数、子任务超时和回收日志。

```sh
KERNEL_LA="$PWD/build/kernels/la-guard-suite.elf" timeout 95 sh scripts/qemu-la.sh \
  -drive "file=$LTP_IMAGE,format=raw,if=none,id=d0,readonly=on" \
  -device virtio-blk-pci,drive=d0,disable-legacy=on
```

## 12 月 15 日保护模式的热点执行路径

### 机制和边界

之前的保护版在访问 NX 数据时逐条解释指令。长输入的初始化和扩容会跨过大量缺页边界。解析过程中，短循环又反复调用并返回到不同地址。只扩大解释预算无法同时解决这些开销。

- 仅在单核 `la-nx-guard` 已启动定时器时使用新路径。在一次调度内累计解释达到四个批次的工作量，或命中上次缺页的恢复提示时，在 PLV3 执行经过检查的基本块。恢复提示每次调度最多消费一次。无定时器、不能翻译的指令和不满足条件的映射仍走原路径。
- 只翻译有 PLV3 执行权限、没有可写 NX 数据别名的代码。新建可写映射、修改写权限或重建地址空间时失效对应缓存。每次进入窗口前重新检查源指令及映射，即使在同一调度片内也要复查。编译结果只有前四页指令映射为 PLV3 只读可执行，元数据留在内核。映射位于普通用户地址空间之外，进出时刷新 TLB。
- 分支仅能到达窗口内部或陷回内核。间接跳转按实际寄存器值比较后链接，未匹配时重新检查目标。临时寄存器 r21 在退出时恢复，使用该寄存器的原指令回到慢路径。显式访存检查高地址，数据页原有 NX、只读和写时复制属性保留，禁止读取的页面仍走慢路径。
- 针对原盘中已有的混合权限 ELF 段，窗口内所有可执行映射的临时 TLB 项都清除写权限。写入时先退出窗口，再按原 PC 与原映射重试，不改用户页表。这个限制使原本可写的代码在窗口运行时保持不变。未新增任何用户页的执行权限。
- 对两类逐字比较循环，每八轮共用一次地址上界检查，保留每次加载、比较及退出顺序。无提前读取。中断和故障通过槽位恢复原程序 PC，调度器继续按原定时器和用户态区间记账。

### 复核方式

`make test` 包含 `nx_step.rs` 和 `nx_block.rs` 的宿主回归。按上文运行带盘和无盘 `make smoke-la-nx-guard`。探针需先证明代码帧出现可写别名时缓存失效，再从热点循环返回，验证 r21、数据读值及本页、相邻页两次跳转的 PIF。定向清单与启动参数见下文“定向重跑”。单独执行原盘 runtest 仍会退出 1，核对同一用例的开始、结束、Pass! 和 FAIL，不能只看 QEMU 退出码。

### 同一候选内核两次冷启动

使用未修改的 QEMU 9.2.1，默认时钟、单核、1 GiB，pre-20250615 的 `sdcard-la.img` 只读。定向 ELF 的 SHA-256 为 `1d78ba4681326bb9f3a896de1511f109d1d79eaaded1600ea0448a17445a2487`。下表为宿主记录的组 START 至 END 秒数，含装载及回收。原盘子项预算 5 秒，外层仍为 15 秒。两轮六项均由原程序打印 Pass!，QEMU 均退出 0。

| libc | 链接 | 用例 | 第一轮 | 第二轮 |
|---|---|---|---:|---:|
| musl | static | clocale_mbfuncs | 3.751 | 3.646 |
| musl | static | sscanf_long | 1.450 | 1.551 |
| musl | dynamic | clocale_mbfuncs | 4.043 | 3.925 |
| musl | dynamic | sscanf_long | 2.188 | 2.106 |
| glibc | static | sscanf_long | 4.531 | 4.456 |
| glibc | dynamic | sscanf_long | 4.130 | 4.402 |

定向清单两轮均为 18/20。另两项 glibc 的 clocale_mbfuncs 每次均在超时前打印 128 条 mbrtowc 和 128 条 btowc 转换错误。此前默认填充对照也有这些转换错误。仍保留可选实验开关，单核验证无法覆盖多核、全部指令和所有时序。

原盘单独复跑 crash01、dup01 和 gettimeofday，musl 分别为 3.110、2.366、2.041 秒，glibc 分别为 2.994、1.903、1.951 秒。每项限时 15 秒，六项均退出 0。两套 crash01 各一条 TPASS，dup01 各两条，gettimeofday 各有 success 和实测间隔。专项中间版曾因拒绝整个混合权限段而使两个 gettimeofday 超时，修复后才得到这组结果。

### 短命令回归

中间提交 `444d16c` 的定向清单同为 18/20，但原盘两套 BusyBox 都在 60 秒超时。改成一次调度内累计四个解释批次再构造执行窗口，避免为大量短命令提前翻译。调整后 musl 和 glibc 脚本分别在 33.277 和 35.659 秒退出 0。自建探针从 5000 轮增加到 8192 轮，确保三指令循环足以触发窗口，原有窗口断言与 8 秒限时保留。这段探针仅在 la-nx-hit-probe 下汇编。

前八组使用 `official,ltp-job-groups,la-nx-guard`，ELF SHA-256 为 `113abd6fdc6aa95297e97ba831af9d0fb8cf6731d7eec92360b6af05bfcaaf4e`。按下文方法在 iozone 入口由宿主停止，未计作自然关机。八个脚本均退出 0。用公开判分参考 `d1bb3a3` 重算原始串口，八组通过名单与历史默认对照逐项相同。BASIC 两套各 30/32，BusyBox 各 54/55，Lua 各 9/9。相对保护版 `1229b1f`，libctest musl 从 213 到 217，glibc 从 179 到 181，恢复项正是上表六项。glibc 的 clocale_mbfuncs 和 setvbuf_unget 各两种链接模式仍超时。该结果只覆盖历史盘的前八组。

## 上一版跨页调用与读写缓存（1229b1f）

本轮保留原版 QEMU 9.2.1、默认时钟、单核 1 GiB、只读 pre-20250615 LA 盘及原限时。只改变内核可选保护路径。默认构建继续使用 `la-nx-refill`。

### 实际完成情况

- 用下文 20 项清单冷启动，`la-nx-guard` 为 12/20，同一份源码改用 `la-nx-refill` 作对照为 18/20。两次 QEMU 都退出 0。子项要有对应的 START、END、单独一行 Pass! 且没有 FAIL。盘内 `runtest.exe -w` 的退出码本身不能作为子项通过依据。
- 静态、动态两种链接方式下，保护版两套 libc 的 sscanf_long、clocale_mbfuncs 都在原 5 秒子限时超时。默认版的四个 sscanf_long 均通过，用时约 0.52 至 1.04 秒，musl 两个 clocale_mbfuncs 约 2.04 秒通过。默认版 glibc 两个 clocale_mbfuncs 分别在 3.19、3.23 秒结束，报 `status 1` 和 wcsrtombs/mbsrtowcs 往返转换失败，与历史前八组的超时分开记录。两个构建的这两项各有 256 行单字节转换诊断。mbrtowc、btowc 分别对 0x80 至 0xff 的 128 个值报错。musl 没有这些诊断。
- 原盘前八组在 iozone 入口由宿主停止。以公开判分参考 `d1bb3a3` 对照 `859245e`，前八组通过项、异常码和超时项一致。两套 BASIC 各 30/32，BusyBox 各 54/55，Lua 各 9/9，libctest 为 musl 213/217、glibc 179/217。相比历史默认构建仍少 4 和 2 项。不能据此默认开启保护。
- 每项 15 秒的 crash01、dup01、gettimeofday 在两套 libc 均退出 0。另一次带载 P8 采样为 musl `337 269 199 162 118 123 98 93`，glibc `372 227 184 159 130 113 98 86`。两次 Hackbench 都创建并回收 400 个工作进程。
- 12 项宿主 Rust 测试、31 项 LA Python 测试、格式、保护版 Clippy、带盘和无盘探针均通过。另做 232,848 组字扫描与逐条执行对照，79,625 组复用和首次扫描对照。结束符位于第 16 个非零字之后时仍需再检查中断，已在仓库内保留回归测试。

### 采样对照

单独运行原盘 musl 静态版，用 QMP 约每 12 ms 取一次寄存器。以 `4f514f2` 作旧版，按旧新、新旧、旧新交替冷启动三轮。按下表 PC 闭区间筛选 PLV3 快照，取每轮观察到的最大循环索引，再取三轮中位数。地址仅用于这份 ELF 的宿主采样。计分复跑不采样。

| 子项 | PC 与寄存器 | 旧版 | 本版 |
| --- | --- | ---: | ---: |
| sscanf_long | 0x1200384a8 至 0x120038574，s3 | 1,387,909 | 1,767,860 |
| clocale_mbfuncs | 0x12003142c 至 0x120031474，s2 | 51,921 | 487,194 |

采样进度受宿主负载和返回 PLV3 的时点影响。尤其跨页批处理会改变可观察到的 PC 分布。clocale_mbfuncs 需要遍历 1,114,112 个值，本轮仍没有完成。

## 12 月 15 日连续读取对照（859245e）

这轮只改 LA 单核可选保护模式和本地诊断，沿用下文的只读测试盘、原版 QEMU 9.2.1、默认时钟、1 核 1 GiB 以及原有预算。默认构建不启用保护模式。

- 对齐的 LDPTR.W 在同一可执行页上遇到等值、零值比较和指针自增时，可合并完整的四指令循环。核对分支方向和寄存器，拒绝影响循环不变量的别名。读取范围限定在本次通过 NX 用户读权限检查的数据页内。匹配项本身交由原路径，保留两种分支次序对指针的不同影响。单次最多 1024 条原指令，每 16 条以内检查一次定时器。
- 带盘、无盘 PLV3 探针均覆盖负数匹配时指针保留、零值退出时指针前进。八项 Rust 测试、31 项 LA Python 测试、格式和保护探针 Clippy 通过。另用临时宿主程序比对 232,848 组循环与逐指令执行结果。原盘定向 20 项仍为 12 项通过，见下方定向复跑命令。
- 另开 QEMU 只读采样，按旧新、新旧、旧新顺序交替运行三轮，观察 musl 静态 ELF 在原 5 秒子项时限内的进度。按对应循环 PC 筛选，取每轮最大循环索引的中位数。`clocale_mbfuncs` 的 `$s2` 从 51,666 到 259,342，循环上界为 1,114,112。`sscanf_long` 的 `$s3` 从 1,414,786 到 1,358,043，下降约 4%，三轮均偏低，需继续排查。这些值受采样时点和宿主负载影响，只用于定位，两项都未通过。
- 按下文原盘前八组方法运行，到 iozone 入口由宿主停止。八组均退出 0，与 `4f514f2` 的通过项逐项一致。musl / glibc 的 libctest 分别为 213/217 和 179/217，与默认版对比仍少 4 项和 2 项。前八组 ELF SHA-256 为 `06f10e3a18173251d28d19e9dd8d2f4d8b748a2e877e8fb71490ee61e55e7ce5`。
- 隔离六项均在每项 15 秒内退出 0。双 libc 的带载 P8 逐线程计数为 musl `299 227 177 153 127 110 97 90`、glibc `364 208 173 135 112 87 87 74`。两套 Hackbench 均创建和回收 400 个进程。

### 区分子项超时和超时前的诊断

```sh
python3 scripts/check_la_nx_prefix.py --judge "$JUDGE" --explain-timeouts \
  "$out/default.log" "$out/guard.log" > "$out/timeout-details.json"
```

`--explain-timeouts` 在 libctest 的 `timeouts` 数组中列出链接方式和用例名。仅统计 START、FAIL 超时及 END 三者匹配时，FAIL 前形如 `src/...c:行号:` 的诊断行数并截取首行前 256 字节。零行仅表示未见该格式输出。新字段不参与判分。两种输出方式对同一对串口的通过项和退出码应一致。

本轮使用干净的公开参考判分仓库 `d1bb3a3`。同上版对照退出 0，同历史默认对照退出 1。两种对照关闭诊断时均得到相同的通过项及退出码。glibc 静态和动态 clocale_mbfuncs 在默认版和本版均各有 256 行诊断。mbrtowc 和 btowc 对 0x80 至 0xff 的转换在超时前已经报错。musl 的 clocale_mbfuncs 和两套 sscanf_long 在超时前无此类诊断，不能仅靠延长时间推断结果。

## 12 月 15 日原盘 libctest 追踪

保护模式仍为可选。使用下文的只读原盘、原版 QEMU、单核默认时钟和相同判分口径。没有修改用户程序、脚本和超时。历史默认和 `e3086b9` 的串口用同一份参考脚本重算。只比较前八组，进入 iozone 后由宿主停止。

| 通过项（musl / glibc） | 历史默认 | 上版保护 | 本轮保护 |
|---|---|---|---|
| BASIC | 30 / 30 | 30 / 30 | 30 / 30 |
| BusyBox | 54 / 54 | 54 / 54 | 54 / 54 |
| Lua | 9 / 9 | 9 / 9 | 9 / 9 |
| libctest（各 217 项） | 217 / 181 | 210 / 176 | 213 / 179 |

八组均退出 0，标记完整。与上版逐项比较没有丢失通过项或新增异常码。两套均恢复静态和动态 string_memset，另恢复 musl 动态、glibc 静态 string_memcpy。相对默认仍少 musl 两种链接方式的 clocale_mbfuncs 和两套四种组合的 sscanf_long，均为子项超时。glibc 的 clocale_mbfuncs 在默认记录中也超时。glibc 的 fwscanf 与 fgetwc_buffering 仍出现异常码 3，与两个对照一致。该对照不能证明满足默认启用条件。

- 20 个定向子项复跑得到 12 个 Pass!。两套 libc 的静态、动态 string_memcpy、string_memset 和 snprintf 均通过，clocale_mbfuncs 与 sscanf_long 的八个组合均超时。定向结果与全组分开统计。
- 六项隔离测试的单项预算为 15 秒，两套 crash01 各 1 条 TPASS，dup01 各 2 条 TPASS，gettimeofday 均输出 success。全部退出 0。
- 原盘两套 cyclictest 空载和带载 P1、P8 均全员采样。带载 P8 各线程计数为 musl `351 221 160 120 90 74 57 48`、glibc `367 205 160 127 86 63 51 39`。两套 Hackbench 各创建和回收 400 个进程。仅验证采样覆盖及回收，不以此判断实时延迟。三次定向运行的 QEMU 均退出 0。

前八组 ELF SHA-256 为 `e06e93ca75b77bfa4fe0948a0e4b710bfbdc80d78609834c4280efebc690e031`。

### 为什么改批处理

对旧保护版单独采样，musl 静态 clocale_mbfuncs 有 338/365 个快照的 ERA 落在 BEQZ。它位于一次读数据之后，旧批处理到此结束。另有字节写入循环频繁经过 STX.B、ADDI.D、BNE。采样只用于定位，判定通过与否时不采样。

新实现支持更多直接分支与整数操作。连续一到四个 STX.B 共享同一个递增寄存器且紧跟单位增量和回跳比较时，可复用一次解码。仅接受写值和上限不随迭代改变的形式。所有目标都要在同一张已经验证可写的 NX 页，且该物理页不能是当前代码页。逐字节保留原写入顺序，包括目标重叠时。按原指令数扣除预算，定时器待处理、下一轮将越页或预算不足时停在下一轮首条指令。条件不符则走原标量路径。

宿主执行 `rustc --edition=2024 --test kernel/src/la/nx_step.rs -o /tmp/la-step-tests && /tmp/la-step-tests`。六项测试覆盖分支编码、整数宽度、零寄存器、写入边界、回退和中断。带盘和无盘 `make smoke-la-nx-guard TIMEOUT=8` 均通过。PLV3 探针增加跨批次计数、连续字节写入和无符号比较。保护探针 Clippy、格式检查和 29 项 LA Python 测试通过。

### 定向重跑

复用下方六项隔离复跑的构建与启动命令。将生成 `cases.rs` 的 Python 部分替换为以下内容，宿主总超时设为 350 秒。每项外层 15 秒，原盘 runtest 的子项预算仍为 5 秒。逐项检查对应 START 和 END 之间唯一的 `Pass!` 及无 FAIL。直接执行的 runtest 即使通过也退出 1，不能用这个状态推断子项是否通过。

```python
from pathlib import Path
import sys
from test_inventory import Image
from run_disk_suite import manifest

img = Image(Path(sys.argv[1]), "la")
img.identities(["/musl/runtest.exe", "/glibc/runtest.exe"])
cases = []
for lib in ("musl", "glibc"):
    path = f"/{lib}/runtest.exe"
    for mode in ("static", "dynamic"):
        for name in ("clocale_mbfuncs", "sscanf_long", "string_memcpy", "string_memset", "snprintf"):
            group = f"probe-{mode}{name.replace('_', '')}-{lib}"
            args = ["-w", f"entry-{mode}.exe", name]
            cases.append((group, dict(path=path, cwd=f"/{lib}", argv=args,
                                      user_timeout_ms=15000, **img.assets[path])))
sys.stdout.write(manifest(cases))
```

## 上版保护模式回归（e3086b9）

本轮仅修改 `la-nx-guard` 的单核实验路径。沿用原版 QEMU 9.2.1、默认时钟、1 核 1 GiB 和同一只读历史盘，不链接 #87。单条标量访存后的继续执行受指令数、定时器、代码页及访问权限共同限制。增加两项宿主解码测试，覆盖符号扩展、零寄存器、分支方向及遇到其他指令时不改写状态。带盘、无盘平台探针均通过。新增用户态循环跨越多批次，另在只读页连续读两次后尝试写，核对 PME、故障 PC 和数据原值。29 项 LA Python 测试、格式检查及保护探针 Clippy 通过。

### 实测结果

- 单独运行前两个 BASIC 脚本。musl / glibc 各退出 0，均为 30/32，仍缺 mount、umount。由 running 至 finished 分别为 14.313、14.543 秒。此前 `9d7d249` 两套均在 gettimeofday 超时，各为 14/32。新版本两个 gettimeofday 均产生 success 和实际间隔。两份程序 SHA-256 均为 `1763b2967384d3435f7a858004032f1258ea0741a0c000f94ee7790ad112374b`。
- 独立开机执行两套 cyclictest 脚本，空载、带载 P1 与 P8 均全员采样。带载 P8 逐线程计数为 musl `326 205 157 113 95 76 57 55`，glibc `363 197 159 118 89 69 62 42`。两套 Hackbench 各核对到 400 次创建和 400 次回收。脚本和 QEMU 均退出 0。当时另有一台 QEMU 在跑前八组，带载 P8 最大延迟分别为 27258、13960 µs。不能由覆盖率推断实时性能符合要求。

- 用上文同一前八组运行方法，到 iozone 入口由宿主停止，这部分不计作自然关机。脚本各自退出 0、组标记完整。公开参考脚本在本机的副本对旧串口重算结果与存档逐项相同，随后用同一份脚本对新串口判定。该轮有并行编译和其他 QEMU 负载，未做吞吐比较。

| 原盘组 | 旧保护版 musl / glibc | 本次保护版 | 历史默认对照 |
|---|---|---|---|
| BASIC | 14 / 14 | 30 / 30 | 30 / 30 |
| BusyBox | 54 / 54 | 54 / 54 | 54 / 54 |
| Lua | 9 / 9 | 9 / 9 | 9 / 9 |
| libctest | 207 / 173 | 210 / 176 | 217 / 181 |

**仍不满足默认启用条件。** 两套 libctest 各恢复静态和动态 snprintf，另恢复 musl 静态和 glibc 动态 string_memcpy。与默认记录相比，仍少两套的静态和动态 sscanf_long、string_memset，以及 musl 静态和动态 clocale_mbfuncs、musl 动态 string_memcpy、glibc 静态 string_memcpy。后续需隔离复测其子项超时，并衡量逐指令处理成本。此处没有改变脚本、定时预算、权限或默认特性。

### 六项隔离复跑

同一原盘由内置 BusyBox 顺序执行两套 crash01、dup01 和 BASIC 的 gettimeofday。每个启动项包含环境准备在内均使用 15000 ms 预算。对照保护版使用 `9d7d249` 和相同清单。结果按实际 TPASS、退出状态及完成标记核对。

两轮 musl 和 glibc 的 crash01 均为 1/1，dup01 均为 2/2，全部退出 0。第二轮串行时，按宿主串口 begin 至 end 计时，musl 分别为 1.620 和 1.252 秒，glibc 为 1.877 和 1.355 秒。旧保护版两轮的两个 gettimeofday 启动项均超时。新保护版并发编译期间 musl 通过、glibc 仍超时，串行复跑分别在 9.254 和 9.161 秒退出 0。新旧各两轮 QEMU 均退出 0，不能单凭模拟器退出码判通过。

本轮 SHA-256 如下。

| ELF | SHA-256 |
|---|---|
| 保护版前八组 | `0e410a09bca5c031615fcd47b87817b8ef6377a49b46ac249e28f1324a4af277` |
| 保护版六项 | `e5492d0ecedf7814820fdadc70371c14da7a8a17e5bb6e227c0e31b6134853f2` |
| 旧保护版六项 | `b4a9d3afcaf52036aad7633ed414aab6b50d4ee6f09413c2404413fbe297bf22` |

```sh
out=$(mktemp -d)
PYTHONPATH=scripts python3 - "$LA_IMAGE" >"$out/cases.rs" <<'PY'
from pathlib import Path
import sys
from test_inventory import Image
from run_disk_suite import manifest

img = Image(Path(sys.argv[1]), "la")
img.identities(["/musl/busybox", "/glibc/busybox"])
setup = ('export PATH=/bin:/sbin:/usr/bin:/usr/sbin; '
         '"$0" mkdir -p /bin /sbin /usr/bin /usr/sbin /tmp || exit 1; '
         '"$0" --install -s || exit 1; ')
cases = []
for lib, app in [(lib, name) for lib in ("musl", "glibc")
                 for name in ("crash01", "dup01")] + [
                     ("musl", "gettimeofday"), ("glibc", "gettimeofday")]:
    path = f"/{lib}/busybox"
    root = "basic" if app == "gettimeofday" else "ltp/testcases/bin"
    args = ["sh", "-c", setup + f"exec ./{root}/{app}", path]
    cases.append((f"probe-{app}-{lib}", dict(path=path, cwd=f"/{lib}",
                  argv=args, user_timeout_ms=15000, **img.assets[path])))
sys.stdout.write(manifest(cases))
PY
NAILONG_CASES_RS="$out/cases.rs" make build-la \
  FEATURES=la-suite,la-glibc-runtime,la-nx-guard \
  LA_TARGET_DIR=target/la-guard LA_KERNEL="$out/nx.elf"
KERNEL_LA="$out/nx.elf" timeout -k 3 125 sh scripts/qemu-la.sh \
  -drive "file=$LA_IMAGE,format=raw,if=none,id=d0,readonly=on" \
  -device virtio-blk-pci,drive=d0,disable-legacy=on >"$out/serial.log" 2>&1
grep -E 'TPASS|TFAIL|TBROK|interval:|\[c-suite\] (end|complete)' "$out/serial.log"
```

## 只读 LA 原盘扩大回归（2026-12-14）

**保留默认的 `la-nx-refill`，不要在比赛入口默认启用 `la-nx-guard`。** 前者在原版 QEMU 9.2.1 上仍有缓存命中时 PNX 递归的风险。后者通过了取指保护探针，但代价是高频用户态数据访问反复进入内核，原盘出现可复现的超时和子项退化。

### 锁竞争路径

`d21e182` 的 musl 动态 `pthread_cond` 和 `pthread_cond_smasher` 均在 PC `0x1200b7618` 报异常 13，父进程取到状态 4。主程序与解释器按 16 KiB 对齐，运行时解释器基址为 `0x120058000`。对应本次构建安装的 LP64D musl 解释器中 `pthread_mutex_lock+0x20` 的 LL.W。锁字非零时 BEQZ 不跳转，后面是 DBAR 0 和无条件 B，路径上没有 SC。原逻辑仅为已跳转分支保存回退点，因而在 DBAR 处误报非法指令。

只识别屏障后跟无条件跳转的中间版仍在两个用例的 `pthread_mutex_timedlock`（PC `0x1200b78dc`）报异常 13。此处 BEQ 不跳转时进入屏障和参数准备，跳转时跨过 88 字节到达写回路径。最终实现保存第一条已判定条件分支的下一 PC 和寄存器，包括未跳转的情况。按实际跟随的指令数限制 LL 后最多八条，每次仍核对取指权限。遇到回跳、解码失败或达到限额且没有匹配的 SC 时，回到已保存的位置交还 PLV3，不提交后续推算。SC 成功与否仍由同地址、同宽度、可写检查后的原子比较交换决定。

新增锁已占用、顺序进入屏障、远处 SC 的单次尝试。修复前实得 `(PLV, ecode) = (3, 13)`，修复后到达预期断点 `(3, 12)`，读值和锁字均为 16。原有成功 SC、跳过 SC、权限、跨页和两种 PIF 检查同时保留。原盘两项动态用例都打印了 `Pass!`，musl libctest 未再出现异常 13。

### 对照口径

使用 [pre-20250615 历史盘](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615)，摘要见 `tools/loongarch-firstcase-fixture.json`，单盘只读，无辅助盘。原版 QEMU 9.2.1，SHA-256 `f3ab4d15c4a6a294d60774e32ccb4d09bd33cf600a190a48217ae06f48dafab8`，virt、1 核、1 GiB、默认时钟、无网卡。未改盘内脚本、用户程序、QEMU 或时间预算。默认构建重编前后入口及三个 PT_LOAD 段一致。下表用 [公开判分参考 d1bb3a3](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge) 按组统计全部断言通过的名称。libctest 的公开列表有 220 项，盘内实际启动静态 107、动态 110 项，表中分母按盘内 217 项。超时行只列已取得的通过数。各组耗时受并发和宿主负载影响，本地结果不代表线上成绩。

| 原盘脚本 | 默认 refill | 保护实验 `d21e182` | 本次保护实验 |
|---|---:|---:|---:|
| BASIC musl | 30/32 | 14/32 超时 | 14/32 超时 |
| BASIC glibc | 30/32 | 14/32 超时 | 14/32 超时 |
| BusyBox musl | 54/55 | 52/55 超时 | 54/55 |
| BusyBox glibc | 54/55 | 40/55 超时 | 54/55 |
| Lua musl | 9/9 | 9/9 | 9/9 |
| Lua glibc | 9/9 | 9/9 | 9/9 |
| libctest musl | 217/217 | 191/217 | 207/217 |
| libctest glibc | 181/217 | 146/217 超时 | 173/217 |

本次保护版 ELF SHA-256 为 `f64a05d0722c435d8fd124bc8d4c6dc513359cf0dbfeb220a810794be7300e58`。相对默认版，新丢失的 libctest 项均为静态、动态两种模式下的子项超时。两套 libc 都有 `snprintf`、`sscanf_long`、`string_memcpy`、`string_memset`，musl 另有 `clocale_mbfuncs`。两套脚本本身仍退出 0。额外串行冷启动，仅跑 BASIC，按 running 到 finished 计时，默认 musl/glibc 为 2.868/3.276 秒，保护版为 60.144/60.179 秒，均停在 test_gettimeofday。

内核发现 24 个脚本，按原顺序采到第九个脚本 musl iozone 的启动行后由宿主停止。这里只验收前八个脚本，不计入 iozone，也不据此判断整盘关机。单盘默认 BASIC 的 mount 和 umount 已返回 -19，BusyBox 参考列表的 kill 10 也未得分。glibc libctest 的两次 PC=0、ecode=3 在默认版已存在。

musl BASIC 额外只读诊断中，从 `Testing gettimeofday` 起 441 个寄存器样本有 438 个 ERA 位于 `0x11074..0x11084`，BADV 均为同一栈地址。盘内程序在此执行 1250 万次递减，每轮两次读栈、一次写栈，被整数运算和分支分开。连续标量访存合并无法跨过这些指令。这里的采样描述热点，不把样本数当作陷入总次数。后续若继续优化，需兼顾权限、计时和抢占，避免对特定 ELF 或循环做特判。

### 调度与定向回归

另用 `la-suite,la-glibc-runtime` 加各自的 refill 或 guard 特性，按 [Cyclictest 验收](a-la-cyclictest-acceptance.md) 的原脚本和进程跟踪口径，在同一张只读盘上依次执行 musl、glibc 两项，每项 180 秒。用 `check-la-cyclictest.py` 的 `check_serial` 分段核对，每个线程只有 C 大于 0 才计入采样。两版各两轮，首轮与其他测试有重叠，第二轮串行。两版均正常关机，每项都创建并回收相同的 400 个 Hackbench 工作 PID。空载 P8 均为 8/8。

| 带载 P8 有采样的线程 | 默认首轮 | 保护首轮 | 默认串行 | 保护串行 |
|---|---:|---:|---:|---:|
| musl | 8/8 | 3/8 | 8/8 | 4/8 |
| glibc | 4/8 | 4/8 | 8/8 | 4/8 |

保护版串行的带载 P8 计数分别为 `386 126 41 18 0 0 0 0` 和 `468 97 31 4 0 0 0 0`。默认版也观察到波动，不能把所有零采样都归因于 NX。两套脚本退出 0 仍不足以证明每个线程都有采样。

另用前述只读定向盘复跑，musl crash01 / dup01 分别为 0.956 / 0.474 秒，glibc 为 1.842 / 0.829 秒，每题的退出码为 0，分别有一条和两条 TPASS，均在原 15 秒限额内。两份 LTP 脚本各回收 15/15 个子进程。独立 NX 用户进程探针在两套 BusyBox 下均验证 SIGSEGV。以上定向盘与原盘结果分开统计。

### 复跑前八个脚本

`LA_IMAGE`、`QEMU_LA` 和 `JUDGE` 分别指向上述原盘、原版二进制和固定提交的干净公开判分仓库。先按摘要核对输入。两个 ELF 分开构建，串行运行。宿主的 1250 秒只是收集上限，来宾 BASIC、BusyBox、Lua 各 60 秒，libctest 各 360 秒。

```sh
out=$(mktemp -d)
make official-la LA_KERNEL="$out/default"
make build-la FEATURES=official,ltp-job-groups,la-nx-guard \
    LA_TARGET_DIR=target/la-guard-official LA_KERNEL="$out/guard"
sha256sum "$LA_IMAGE" "$QEMU_LA" "$out/default" "$out/guard"
export QEMU_LA
python3 - "$out" "$LA_IMAGE" <<'PY'
from pathlib import Path
import os, subprocess, sys
out, image = sys.argv[1:]
cmd = ["timeout", "-k", "3", "1250", "sh", "scripts/qemu-la.sh",
       "-drive", f"file={image},format=raw,if=none,id=d0,readonly=on",
       "-device", "virtio-blk-pci,drive=d0,disable-legacy=on"]
for mode in ("default", "guard"):
    env = dict(os.environ, KERNEL_LA=str(Path(out) / mode))
    with (Path(out) / (mode + ".log")).open("xb") as log, subprocess.Popen(
            cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env) as run:
        for line in run.stdout:
            log.write(line)
            if line.strip() == b"[contest] running /musl/iozone_testcode.sh":
                run.terminate()
                break
        else:
            raise SystemExit(f"{mode}: missing iozone boundary")
PY
python3 scripts/check_la_nx_prefix.py --judge "$JUDGE" \
    "$out/default.log" "$out/guard.log" > "$out/comparison.json"
```

检查器只比较这八项，要求只读设备、按序启动、脚本退出 0、完整分组、非空判分、旧通过项保留且没有新增异常码计数。当前预期非零退出，查看 JSON 的 `failures`。后续即使返回 0 也仍需另验调度、LTP、取指保护与整盘关机。

## 早期对照实验与取指卡死原因

在 #71 集成后的平台上，冷填充按页表权限把 NX 取指引到 PIF。已有 TLB 项不再执行填充代码。QEMU 9.2.1 的 `-d int` 日志中，相同 PC 反复出现异常 6，用户态没有返回内核，连定时器也不能打断。宿主超时必须保留。

本机 QEMU 的 `loongarch_cpu_do_interrupt` 在写入客体异常上下文前，尝试用 `cpu_ldl_code` 读取触发 PNX 的指令以更新 BADI。取指再次遇到同一 NX 权限。补丁使 PNX 和 PIF 一样跳过这次读取，保留 PNX 原因、异常地址和原有页表权限。以同一探针 ELF 对照，两个缓存场景都能进入 PLV0 并正常返回。

**适用范围**　这是本地 QEMU 9.2.1 的源码修正。提交内核本身无法更新平台的 QEMU。不能把本地修正版的结果写成平台成绩。禁止用给数据页增加执行权限的方式规避卡死。

## 早期本地模拟器对照的复跑步骤

在独立目录解开 [固定源包](../THIRD_PARTY.md#loongarch-本地模拟器对照)，使用项目现有 QEMU 构建依赖。以下命令假定当前目录为仓库根目录，QEMU_SRC 指向新解开的源码，QEMU_LA 指向未修改的 QEMU 9.2.1。

```sh
# 原版应由宿主超时中止，非零退出。可加 LA_IMAGE 复核只读带盘路径。
make smoke-la-nx TIMEOUT=8

patchfile="$PWD/tools/qemu-9.2.1-la-pnx.patch"
test -n "$QEMU_SRC" && (
    set -e
    cd "$QEMU_SRC"
    echo "13f607bb969f1a4b5501fcc43abe2b59cf77f840feaa865ac623628d5ae4f15c  target/loongarch/cpu.c" | sha256sum -c -
    git apply --check "$patchfile"
    git apply "$patchfile"
    mkdir build-pnx
    cd build-pnx
    ../configure --target-list=loongarch64-softmmu --disable-docs --disable-werror
    ninja qemu-system-loongarch64
)
QEMU_LA="$QEMU_SRC/build-pnx/qemu-system-loongarch64" make smoke-la-nx TIMEOUT=8
```

`smoke-la-nx` 使用独立的内核 ELF。正向对照先读相邻数据页再在代码页执行到断点。之后在同一次用户态运行中先读数据再跳到该页，最后测试与取指页同对的相邻 NX 页。每次都断言 PLV3、异常码 6、BADV 等于目标地址。宿主必须依次收到 read、neighbor 两项 PNX 记录以及 ready，且 QEMU 正常退出。常规 `make smoke-la-platform` 和 `make all` 不开启这个诊断探针。

## B 联调的 wait4 口径

`tests/fixtures/b_job_control.rs` 复用两架构进程组探针。父进程以 WUNTRACED 消费一次 SIGSTOP 后，非阻塞等待不能重复报告停止。随后 SIGKILL 必须返回同一 PID、原始状态 9，再次等待为 ECHILD。LA 可用 `python3 scripts/test-b-la-process.py --output <新目录>` 验证。

LA 只读定向盘的前台任务先停止再被 LTP 截止时间终止。临时诊断中，BusyBox 的三次阻塞等待分别拿到 `0x137f`、`0x9` 和 `-ECHILD`。直接 SIGKILL 的对照输出 137。异步后台 wait 的 147 对应先看到了停止事件，不能用它充当终止状态。内核不能丢弃已请求的停止事件，也不能把原始 wait 状态改成 shell 的退出码。

### Linux 对照

使用只读历史盘 LA musl BusyBox（SHA-256 `1cde097a9adadcd58be1afcc4f78dfac9c4ed6349f8513fe1cfe93aad58e1d94`）作为父 shell，Linux 的 `/bin/sh` 作为前台子进程。这里用 QEMU 9.2.1 linux-user 运行同一 ELF，等待操作由宿主 Linux 处理。在测试目录中运行，BB 指向提取的 busybox。

```sh
qemu-loongarch64 -strace "$BB" sh -c '/bin/sh -c "$1"; echo RESULT=$?' sh \
  'pid=$$; (sleep 0.3; kill -KILL "$pid") & kill -STOP "$pid"; exit 33'
qemu-loongarch64 -strace "$BB" sh -c '/bin/sh -c "$1"; echo RESULT=$?' sh \
  'kill -KILL $$'
```

三轮均为先停止再终止输出 4294967295、直接终止输出 137。前者可见 SIGCHLD 的 si_status 依次为 19 和 9，接下来 wait4 返回 ECHILD。盘内 shell 的显示差异在 Linux 上也能复现。本次仍以子 PID 和原始等待状态作为内核验收依据。没有改动任何盘内程序或超时限制。
