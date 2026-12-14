# LA 缓存取指异常与停止状态回归

## 原版 QEMU 9.2.1 的内核实验

`la-nx-guard` 是单核可选功能。无需重编 QEMU，不改变用户页表、磁盘和启动参数。默认比赛构建仍用 `la-nx-refill`。两者的差别如下。

| 模式 | 首次 NX 取指 | 读后跳转和相邻 NX 页 | 数据访问 |
|---|---|---|---|
| 默认填充 | PIF | 原版 9.2.1 有 PNX 递归风险 | 常规硬件访存 |
| 内核保护实验 | PIF | PIF，PLV3，BADV 和 ERA 均指向目标 | NX 页访存由 PLV0 处理 |

TLB 填充时两项分别检查，NX 项只在临时翻译里置为无效，不影响同对的可执行页。指令取页无效直接走现有异常处理。用户数据读写触发 PIL/PIS 时，从 BADI 取指令编码，核对有效地址、访问方向、页表用户权限及 RAM 归属。只读写入保留 PME，禁止读取保留 PNR，未映射页交还原有 VM 处理。跨页标量写先检查两页。同一代码页内最多连续处理 8 条标量访存，遇到其他指令、未确认的权限或后续跨页访问立即交还 PLV3。每个调度片只启动一次定时器，累计各段 PLV3 时间。

支持常用整数、标量浮点、指针及索引寻址、对齐的字和双字 AMO。因为异常返回会丢失保留状态，对 LL 后最多八条内的部分寄存器运算、BEQ/BNE 和同地址同宽 SC 做有限处理。向前跳转到 SC 路径时继续核对，跳出时不写内存，匹配时用原子比较交换决定写入是否成功。未覆盖所有原子序列、向量或复杂访存。无法解码时停止并报告非法指令，不重试同一个访问。每次栈访问都可能陷入内核，未完成全盘兼容性和耗时评估前请保持默认构建。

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

### musl 子进程超时复核

在 `552f99e` 上单独采样，两个用例反复回到 LA musl 解释器的 `pthread_mutex_lock`。该实现先用 LL.W 读取锁字，值为零时 BEQZ 向前跳到准备新值和 SC.W 的路径。旧实现遇到跳转便返回用户态，导致 SC.W 丢失保留状态，失败后重新尝试加锁。平台探针只尝试一次即可复现，旧实现的条件写入结果和锁字为 `[0, 0]`，修复后为 `[1, 16]`。

现在只在原有八条指令范围内跟随短前向条件分支。找到同地址、同宽度的 SC 后，仍检查写权限并用比较交换确定成功位。遇到其他指令、回跳或超出范围时，回到第一次已跳转的位置，丢弃其后的暂存寄存器。原有跳过 SC 时内存不变的对照保留。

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
