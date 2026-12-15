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
