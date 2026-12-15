# 单核等待与 LoongArch 页表复用

2026-12-15 在 B 的 #85 `187356b` 上独立验证，没有包含 #86。仅报告本地原盘子项，不能折算正式成绩。

## 变更范围

- RV 的 `disk-suite` 下，当前普通任务独占单核且没有就绪任务、睡眠任务、活动时间片或待回收工作时，可以在当前内核栈上 WFI。若有更早或同时到期的外层计时事件，仍按原路径入队。虚假唤醒不计入估计值。提前量取唤醒和重装定时器延迟的加权估计，单次样本上限 400 µs，提前量不超过剩余等待的三分之一。到真实截止时间才允许超时返回。继续检查信号和描述符，沿用目标任务的空闲记账与硬截止时间。
- LA 的 `la-tlb-reuse` 依赖 `la-nx-refill`，默认关闭。PLV0 用直接映射窗口，每次从 PLV3 返回仍清 PGDL。只在同一根表、未发生页表变更、时钟或等待系统调用原地重试或同页下一指令时，允许沿用原翻译。创建、清空、映射、改权限和解除映射均使缓存失效。保留 dbar 和 ibar。中断、异常、其他系统调用或跳转离开该位置，在下次进入用户态前全失效。只适用于单核启动，不能直接扩展至 SMP。
- 早期实验只检查根表与变更，前四项计时通过后卡在 musl `crash01`，宿主保护超时强制结束。已放弃该实现。当前两轮通过仍不足以证明 #72 的热 NX 取指问题已消失，保留 LA 原有的逐次刷新作为默认路径。

## 两次冷启动

Rust 1.99.1，未修改的 QEMU 9.2.1，virt 单核 1 GiB，默认时钟。RV 串口确认 OpenSBI v1.7。每轮使用相同架构的同一 ELF，串行运行，无并发编译，原盘只读。每程序上限 15000 ms。表中按 musl、glibc 顺序记录原题 TPASS。四次 QEMU 均退出 0。

| 架构 | 程序 | 第一轮 | 第二轮 |
|---|---|---|---|
| RV | epoll_wait02 | 7/7，7/7 | 7/7，7/7 |
| RV | clock_nanosleep02 | 6/7，7/7 | 7/7，6/7 |
| LA 开启复用 | epoll_wait02 | 7/7，7/7 | 7/7，7/7 |
| LA 开启复用 | clock_nanosleep02 | 7/7，7/7 | 7/7，7/7 |
| LA 开启复用 | crash01 | 1/1，1/1 | 1/1，1/1 |
| LA 开启复用 | dup01 | 2/2，2/2 | 2/2，2/2 |

RV 第一轮 musl 请求 25000 µs，截尾均值 25458.62 µs，容差 451.29 µs。第二轮 glibc 请求 10000 µs，截尾均值 10452.03 µs，容差 450.33 µs。两项程序均退出 1，验收脚本也应返回 1。原题、内核计时源与判分阈值均未修改。

| SHA-256 | 只读历史盘 | 实测 ELF |
|---|---|---|
| RV | `95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8` | `af1eac7353d54b52b7dad8df34937ad079ee58d2be4a3c3f34c4954b58a60f99` |
| LA | `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50` | `e0460b2bc776cfa716119aa73f0fdb735b88d43b68dbdc63bf3b795042bd91d9` |

## 复跑

在独立检出配置[交叉编译器和运行库](environment.md)，导出 QEMU、QEMU_LA、SBI 和 RV_GLIBC_CC。RV_IMG 和 LA_IMG 指向两张历史盘。以下使用 Bash。宿主的 timeout 保护整轮，单项上限在清单中单独设置。

```bash
set -eu
d=$(mktemp -d)
python3 scripts/a_wait_regression.py rv --image "$RV_IMG" >"$d/rv.rs"
python3 scripts/a_wait_regression.py la --image "$LA_IMG" >"$d/la.rs"
NAILONG_CASES_RS="$d/rv.rs" make build RV_KERNEL="$d/rv.elf" \
  FEATURES=disk-suite,rv-entropy,rv-glibc-runtime,rv-musl-lp64d
NAILONG_CASES_RS="$d/la.rs" make build-la LA_KERNEL="$d/la.elf" \
  FEATURES=la-suite,la-glibc-runtime,la-tlb-reuse
failed=0
for n in 1 2; do
  for a in rv la; do
    out="$d/$a-$n"
    mkdir "$out"
    rc=0
    if [ "$a" = rv ]; then
      timeout -k 3 85 "$QEMU" -machine virt -m 1G -smp 1 -nographic -monitor none \
        -no-reboot -bios "$SBI" -kernel "$d/rv.elf" -global virtio-mmio.force-legacy=true \
        -drive "file=$RV_IMG,format=raw,if=none,id=firstcase,readonly=on" \
        -device virtio-blk-device,drive=firstcase,bus=virtio-mmio-bus.0 -nic none \
        >"$out/serial.log" 2>&1 || rc=$?
    else
      KERNEL_LA="$d/la.elf" timeout -k 3 157 sh scripts/qemu-la.sh \
        -drive "file=$LA_IMG,format=raw,if=none,id=d0,readonly=on" \
        -device virtio-blk-pci,drive=d0,disable-legacy=on >"$out/serial.log" 2>&1 || rc=$?
    fi
    echo "$rc" >"$out/qemu.exit"
    python3 scripts/a_wait_regression.py "$a" --check "$out" || failed=1
  done
done
echo "$d"
test "$failed" = 0
```

新增探针通过八次 fork 检查只读 ELF、父子权限变更、子进程只读写入触发 SIGSEGV、内核 clock_gettime 写回私有匿名页及父进程原值。测试镜像独立生成。用以下命令在实验配置复现，去掉 MAKEFILES 可复核默认配置。

```bash
out=$(mktemp -d)
printf '%s\n' 'ifneq ($(filter build-la,$(MAKECMDGOALS)),)' \
  'override FEATURES := $(FEATURES),la-tlb-reuse' 'endif' >"$out/feature.mk"
MAKEFILES="$out/feature.mk" python3 scripts/test-a-la-fork-reuse.py --output "$out/probe"
```

## 12 月 15 日追加回归

上表是 `8703d1e` 的记录。本轮在同一基线上继续，未将 #86、#72 或 B 尚未进入 #85 的改动带入提交。

### 轮转与进程回收

第一版只在实际进入 PLV3 返回后更新全局普通队列游标。并发编译时四次冷启动仍有三次在含同组普通线程的场景退出 65、64、64。这两个码表示第二个或第一个普通子进程在至少一次 125 ms 观察区间内没有推进。第二版加了错过窗口的补偿，五轮仍有一轮退出 64。最后又排除了刚得到局部轮次的线程连续占用全局轮次的情况。三批宿主负载不同，轮数只说明本地复现情况。

- 保留 20 ms 周期和原本的局部优先、全局轮转顺序。普通线程被选中但地址空间换入耗尽了剩余窗口时，不提前推进全局游标。
- 刚运行过局部普通线程，且错过整个全局机会时，仅同一 FIFO 线程仍领先且只跨过一个周期才补一次派发，用户态定时预算上限为 100 µs，不累计。任务切换开销另计。致命信号、唤醒截止、用例期限仍然有效。若另有就绪普通任务，刚执行过的局部线程让出本次全局机会。仅剩它可运行时不空转。
- 保留原调度探针与所有断言。四项新宿主测试覆盖换入耗尽窗口、游标推进、补偿过期与重复服务。组合盘内依次运行时钟、调度、进程、进程组四个探针，用原有成功消息、退出状态、完成数及 QEMU 退出码共同验收。标准 `la-nx-refill` 三轮、`la-tlb-reuse` 五轮，各轮四项全过。另用 B 的低槽实现做本地叠加测试，未写入 B 的分支。
- 启用 `la-tlb-reuse` 及进程跟踪，运行两套原盘 `cyclictest_testcode.sh`。两套空载和带载 P1 均有采样、P8 均为 8/8。带载 P8 按线程编号，musl 为 `693 484 339 261 220 172 130 115`，glibc 为 `679 450 345 266 209 163 124 109`。按 PID 验证两次 Hackbench 均创建并回收 400 个子进程，两脚本和 QEMU 均退出 0。此轮宿主另有编译和 QEMU 负载，只验功能，不据此给出尾延迟改善比例。

单项复现用 `python3 scripts/test-a-la-sched.py --output "$out/sched"`。按上文的 MAKEFILES 参数可打开复用。带载跟踪见 [LA Cyclictest 验收](a-la-cyclictest-acceptance.md)，本轮额外启用 `la-tlb-reuse`。

### RV 时钟路径

时钟读取与睡眠不需要文件描述符查找，提前分发这四个调用。只有线程与进程两组事件、无记录信号位图都为空，才跳过信号选择。仅当就绪和睡眠队列都为空，才跳过返回用户态时的同伴调度检查。没有提前结束用户请求、改变时钟频率或放宽判定阈值。RV 六项用户态探针覆盖后台回收、FIFO、futex、时钟与信号中断、进程组和驻留页隔离，均按退出 0 和原标记通过。

### 本轮验收边界

`8703d1e` 的干净副本使用 `NAILONG_OFFICIAL_BUILD_TIMEOUT=1800 make check`，113 项 Python 测试通过，RV 与 LA 均正常启动及关机。调整的是宿主的编译等待。最终改动另跑 `make fmt`、双架构 Clippy、91 项既有宿主测试、4 项轮转测试、等待结果校验和下述整机回归，未把基线整套检查算在新提交上。

```sh
out=$(mktemp -d)
make lint FEATURES=official,ltp-job-groups TARGET_DIR="$PWD/target/lint"
make lint-la FEATURES=official,ltp-job-groups,la-tlb-reuse LA_TARGET_DIR=target/lint
rustc --edition=2024 --test kernel/src/la_suite_turns.rs -o "$out/la-turns"
"$out/la-turns"
python3 -m unittest discover -s tests -p test_wait_regression.py
python3 scripts/test-b-rv-sched.py --output "$out/rv-sched"
```

更新后的等待回归沿用上面的只读盘、15 秒来宾预算及判定命令。两次串行冷启动分别使用同一对 ELF。RV SHA-256 为 `158cc2220429c8b78ba95484b3cd641e43de8f13dc7425e3510a329890b5e4a5`，LA 开启复用的 SHA-256 为 `2c3018ab7445ad9063a36b13a1b7848ce61d49055bf790c48bfe3400b087f3fb`。RV 串口确认 OpenSBI v1.7。

两轮 RV、LA 的 musl 与 glibc 均为 epoll_wait02 7/7、clock_nanosleep02 7/7，LA 两套另有 crash01 1/1、dup01 2/2。全部程序退出 0，四次 QEMU 退出 0。此前两组短等待偶发越限，本次未重现。两轮不足以证明不同宿主负载下均稳定。

本地叠加 B 的 `cba6708` 相关文件后，在上述四项用户态探针外增加重复 fork 和 128 页 VM 分段探针。三轮有其他任务运行、三轮串行，每轮六个程序均退出 0，原标记齐全。该叠加不属于本 PR 的文件树。
