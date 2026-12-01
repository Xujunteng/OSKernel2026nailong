# 盘内 execve 验收

B 分支从 #19 的 `b5eb5f8` 开始。在 RV 的 `disk-suite` 和 LA 的 `la-suite` 中，系统调用 221 先从原用户地址空间复制路径、参数和环境，再以当前进程的工作目录解析目标。读到完整可执行文件并验证 ELF、初始栈后，内核替换当前进程的用户映像，保留 PID、父子关系、工作目录和普通 fd，关闭带 `FD_CLOEXEC` 的 fd。失败时调用者从原映像继续执行。

新栈包含 `argc`、以空指针结尾的 `argv` 与 `envp`，以及辅助向量。`AT_EXECFN` 记录执行路径，`argv[0]` 保留调用者传入的名字。当前捕获上限是参数和环境合计 32 项，路径和所有字符串（含终止符）合计 4096 字节。装载范围沿用既有 ELF 校验器，尚未接入通用动态链接器。

## RISC-V musl 首组

原盘 `/musl/basic/execve` 以相对路径 `test_echo` 调用系统调用。只读盘上的目标程序打印 `  I am test_echo.` 和 `execve success.`，公开判分器三个断言全部通过，程序及 QEMU 都退出 0。

用 GDB 在同一台 QEMU 的旧映像调用点和新映像入口观察。原盘 `test_echo` 的入口位于 `0x1000`，`main` 位于 `0x1004`。在 `main` 入口读到 `argc=1`、`argv[0]="test_echo"` 和 `argv[1]=NULL`。换映像前后观察到的任务控制块和 PID 相同，此次单题启动的 PID 为 2。另用自编用户程序直接调用 `getpid`，并从新映像的入口栈检查多个参数和环境变量。该程序还验证了失败的 exec 保留旧映射与 fd，成功的 exec 对普通 fd 与带 `FD_CLOEXEC` 的 fd 作相应处理。

## 四组完整 BASIC

与 `b5eb5f8` 对照，各组都运行 32 道原盘题。RV musl、RV glibc 各由 25 道满分增至 26 道，LA musl、LA glibc 各由 26 道增至 27 道。每组新增 `execve`（3/3），其余题目已通过的断言数没有减少。

在 Windows/WSL 中进入该分支的 Linux 工作树，使用 `pre-20250615` 的两张只读历史镜像，公开判分器固定为 `d1bb3a3c4b27274e196a2648518525c1a304e339`。以下命令先跑 RV musl 单题，再用同一清单跑全部组合。

```bash
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_NET_OFFLINE=true
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
judge="$HOME/projects/b-d1-public-judge"
disks="$HOME/images/pre-20250615"
mkdir -p build
out=$(mktemp -d "$PWD/build/execve-replay-XXXXXX")
python3 scripts/test_inventory.py --rv-image "$disks/sdcard-rv.img" \
  --la-image "$disks/sdcard-la.img" --judge "$judge" --output "$out/inventory.json"
python3 scripts/run_disk_suite.py "$out/inventory.json" --group basic \
  --arch rv --libc musl --case execve --judge "$judge" --timeout 90 --output "$out/first"
python3 scripts/run_disk_suite.py "$out/inventory.json" --group basic \
  --judge "$judge" --timeout 90 --output "$out/full"
```

在 `result.json` 中核对 `judge_result`、用例退出码和 QEMU 完成状态。此记录使用本地历史盘，平台成绩需另行评测。
