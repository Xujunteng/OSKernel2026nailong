# LA 缓存取指异常与停止状态回归

## 取指卡死发生在哪一步

在 #71 集成后的平台上，冷填充按页表权限把 NX 取指引到 PIF。已有 TLB 项不再执行填充代码。QEMU 9.2.1 的 `-d int` 日志中，相同 PC 反复出现异常 6，用户态没有返回内核，连定时器也不能打断。宿主超时必须保留。

本机 QEMU 的 `loongarch_cpu_do_interrupt` 在写入客体异常上下文前，尝试用 `cpu_ldl_code` 读取触发 PNX 的指令以更新 BADI。取指再次遇到同一 NX 权限。补丁使 PNX 和 PIF 一样跳过这次读取，保留 PNX 原因、异常地址和原有页表权限。以同一探针 ELF 对照，两个缓存场景都能进入 PLV0 并正常返回。

**适用范围**　这是本地 QEMU 9.2.1 的源码修正。提交内核本身无法更新平台的 QEMU。不能把本地修正版的结果写成平台成绩。禁止用给数据页增加执行权限的方式规避卡死。

## 复跑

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
