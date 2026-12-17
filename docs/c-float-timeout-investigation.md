# C · 浮点运算超时专项排查、三项实验与预算分析

- **开发分支**：`c/float-timeout-fix`
- **基线 SHA**：`e3a97d57e6589c921bb536f6cfb2fb6941fa7d50`（`origin/main`，不含 C 挂载分支 `#109`）
- **测试环境**：Ubuntu VMware 虚拟机（`systemd-detect-virt=vmware`，AMD Ryzen 9 8945HX，`cpu MHz: 2495.264`），原版 QEMU 9.2.1，单核 1 GiB，只读 `pre-20250615` 历史盘，RV 串口 `OpenSBI v1.5.1`，正式构建特性 `official,ltp-job-groups`（RV）与 `official,ltp-job-groups,la-nx-refill`（LA），原始 LTP 单项预算 12 秒 / 整组 430 秒未修改。

## 1. 目标范围与基线问题定位

从 `pre-20250615` 原盘 `/glibc` 与 `/musl` 的 `ltp/testcases/bin/` 确认 5 个浮点主程序（均默认 `num_threads=20`, `num_loops=500`）：

| 程序 | 子生成器（函数数） | 并发线程数 |
| --- | --- | ---: |
| `float_iperb` | `gencosh`, `gensinh`, `gentanh`（3） | 60 |
| `float_bessel` | `genj0`, `genj1`, `geny0`, `geny1`, `genlgamma`（5） | 100 |
| `float_power` | `genceil`, `genfabs`, `genfloor`, `genfmod`, `genpow`, `gensqrt`（6） | 120 |
| `float_exp_log` | `genexp`, `genlog`, `genlog10`, `genfrexp`, `genldexp`, `genhypot`, `genmodf`（7） | 140 |
| `float_trigo` | `gencos`, `gensin`, `gentan`, `genatan`, `genatan2`, `genacos`, `genasin`（7） | 140 |

在 `origin/main`（`e3a97d5`）基线上，4 种组合 × 5 个程序共 20 项中 **0/20 通过**：
- **LA musl（5/5）**：0.026–0.029 s 即触发 `user fault ecode=4`（`SIGSEGV`，退出 139），根因为 5 个 LA musl 浮点主程序均含 `DT_TEXTREL`，而 `main` 尚未引入 `cec7243`。
- **LA glibc（3/5：`float_iperb`/`float_bessel`/`float_trigo`）及 RV glibc/musl（`float_iperb`）**：完成数据生成后在 `pthread_create` 处报 `Cannot allocate memory` / `Out of memory`（`ENOMEM`），根因为 `main` 尚未引入 `4ec7567` 的 1 GiB / 320-span 线程栈稀疏窗口。
- **其余 10 项**：在数据生成阶段即耗尽 12 秒限时（退出 137）。

## 2. 三项有证据支持的定向实验

1. **实验 1（`9a7c752`）—— 解除启动段错误与线程栈 `ENOMEM`**
   - 接入 `cec7243`（`third_party/la-musl/main-textrel.patch`，W^X 临时 RW 重定位并恢复原权限）与 `4ec7567`（`common/linux_vm.rs`、`common/linux_vm_reservations.rs` 共享 1 GiB / 320-span 稀疏窗口）。
   - 结果：20/20 均消除 `SIGSEGV` 与 `ENOMEM`，正常进入多线程计算阶段；但在 12 秒预算内仍全部退出 137。
2. **实验 2（`5ca0ee0`）—— LA 内联常驻 RAM 读写批处理与安全时钟返回 TLB 保留**
   - 瓶颈依据：LA 采样显示 `float_iperb` 数据生成阶段执行 120,004 次 8 字节 `write()`，耗时 `4.57s`，其中用户态仅 `~1.1s`，`~2.5s` 消耗在每次退出 `trap::resume_with` 的 `timer::stop/arm` + `dbar/ibar` + `csrwr PGDL`，`~0.9s` 消耗在外层调度循环；多线程计算阶段每 2 秒触发 `530+` 次 `invtlb`。
   - 修改：在 `os/src/disk/vfs/rtc.rs` 实现受完整权限/监听/`RLIMIT_FSIZE`/`write_preflight` 校验的 `resident_io`，在 `kernel/src/la_suite_vm.rs` 新增非修改式 `resident_chunk`，纳入 `kernel/src/la_suite_process.rs` 的 `resume_with` 内联批处理（上限 64，遇时钟中断立即返回调度）；在 `kernel/src/la/mm.rs` 与 `trap.rs` 保留未改页表且下一 PC 落在可执行用户页时的时钟返回 TLB。
   - 结果：LA 全部 10 组合的数据生成耗时缩短 **3.6×～4.6×**，但 12 秒预算内仍全部退出 137。
3. **实验 3（`6a29e3f`）—— RV 移除每陷入冗余 `fence.i` 与单锁小块 RAM 读写**
   - 瓶颈依据：RV `os/src/trap/mod.rs` 在每次 `trap_return()` 都执行 `fence.i`，且 `os/src/disk/rv_vfs.rs` 每次小块 `write()` 经历三次锁（`socket_call`、`with_files`、`deliver_pending_signals`）。
   - 修改：将 `fence.i` 移至 `MemorySet::activate`、`from_elf`、`load_segments`、可执行 `mmap`/`mprotect` 及取指缺页路径，并在 `rv_vfs.rs` 增加 `<=256B` 单锁 `try_fast_ram_io`（读路径先校验可写再推进偏移）。
   - 结果：RV `float_iperb` 数据生成从 `8.74s`/`8.71s` 降至 `7.50s`/`7.29s`，无限时总耗时减少 `2.22s`/`1.31s`，但 12 秒预算内仍退出 137。

## 3. 20 组合实测结果对照（原始 12 秒预算）

| 组合 | 基线 (`e3a97d5`) | 实验 1 (`9a7c752`) | 实验 2 (LA) / 实验 3 (RV) |
| --- | --- | --- | --- |
| LA glibc `float_bessel` | exit=1, gen=8.631s, ENOMEM | exit=137, gen=8.769s | exit=137, gen=**2.456s** |
| LA glibc `float_exp_log` | exit=137, gen>12s | exit=137, gen>12s | exit=137, gen=**3.198s** |
| LA glibc `float_iperb` | exit=1, gen=4.608s, ENOMEM | exit=137, gen=4.570s | exit=137, gen=**1.245s** |
| LA glibc `float_power` | exit=137, gen>12s | exit=137, gen>12s | exit=137, gen=**3.080s** |
| LA glibc `float_trigo` | exit=1, gen=10.521s, ENOMEM | exit=137, gen=10.547s | exit=137, gen=**2.627s** |
| LA musl `float_bessel` | exit=139 (SIGSEGV, 0.026s) | exit=137, gen=8.540s | exit=137, gen=**2.219s** |
| LA musl `float_exp_log` | exit=139 (SIGSEGV, 0.026s) | exit=137, gen>12s | exit=137, gen=**2.894s** |
| LA musl `float_iperb` | exit=139 (SIGSEGV, 0.027s) | exit=137, gen=4.563s | exit=137, gen=**1.051s** |
| LA musl `float_power` | exit=139 (SIGSEGV, 0.027s) | exit=137, gen>12s | exit=137, gen=**2.773s** |
| LA musl `float_trigo` | exit=139 (SIGSEGV, 0.029s) | exit=137, gen=10.636s | exit=137, gen=**2.303s** |
| RV glibc `float_iperb` | exit=134, gen=8.646s, ENOMEM | exit=137, gen=8.738s | exit=137, gen=**7.502s** |
| RV glibc 其余 4 项 | 4/4 exit=137, gen>12s | 4/4 exit=137, gen>12s | 4/4 exit=137, gen>12s |
| RV musl `float_iperb` | exit=1, gen=8.110s, ENOMEM | exit=137, gen=8.709s | exit=137, gen=**7.290s** |
| RV musl 其余 4 项 | 4/4 exit=137, gen>12s | 4/4 exit=137, gen>12s | 4/4 exit=137, gen>12s |

## 4. 真实瓶颈剖析（临时诊断无限时测量）

仅在本地临时诊断构建中测得最轻量程序 `float_iperb` 完整通过（`exit=0`, `TPASS=2`, `TFAIL=0`）的真实耗时（正式代码仍保持 `target_seconds: 12` 不变）：

| 组合 | 数据生成阶段 | 计算阶段（60 线程） | 完整总耗时 |
| --- | ---: | ---: | ---: |
| LA glibc（实验 2） | 1.150–1.205 s | 20.69–21.31 s | **21.90–22.46 s** |
| LA musl（实验 2） | 0.951 s | 31.04 s | **31.99 s** |
| RV glibc（实验 1 → 实验 3） | 8.864 s → 7.615 s | 21.47 s → 20.50 s | **30.33 s → 28.11 s** |
| RV musl（实验 1 → 实验 3） | 8.351 s → 7.535 s | 19.94 s → 19.45 s | **28.29 s → 26.98 s** |

- **LA glibc 全程精确占比（实验 2，总墙钟 `22,159 ms`）**：
  - 纯用户态 PLV3 执行：**`20,751 ms`（93.6%）**，计算阶段各 4 秒窗口均达 **97.3%–97.9%**。
  - 全部内核开销合计（`resume_with` 697 ms + VFS 147 ms + 调度/缺页/clone/futex ~564 ms）：仅 **`1,408 ms`（6.4%）**，0 次浮点异常。
- **根因结论**：内核开销已被压至 6.4%，剩余瓶颈为 QEMU 9.2.1 TCG 单核软浮点翻译吞吐（叠加本机 VMware 虚拟化损耗，较 B 此前原生 WSL2 宿主慢约 2.5×–2.8×）及 LA musl `-Os` 编译的 `libm` 较 glibc `-O2` 慢 1.46×。

## 5. 为什么当前预算是 12 秒，以及调整预算的量化评估

- **12 秒来源**：评测平台总时长 7200 秒，团队在 `docs/integration-2700-stage1.md` 为 4 组合 LTP 合计分配 1800 秒（每组合来宾组限 **430 秒**）。`8ed56a3b`（12-13）最初设单项 15 秒以防单个卡死用例吞掉整组 430 秒；`83904a99`（12-15）进一步拆分为 **12 秒基础上限 + 最多 8 秒实测空闲睡眠补时**，减少约 16–20 个真正卡死/超时用例的空耗，从而在 430 秒内覆盖更多后续可得分 LTP 用例。
- **能完成浮点运算的预算参考值**：
  - 仅完成最轻量的 `float_iperb`（3 函数 / 60 线程）：
    - **原生高主频宿主（对照 B `#98`/`#99` 速度）**：叠加本分支实验 2/3 后，LA glibc / RV musl / RV glibc 约 `7–11s`（12 秒内可完成），LA musl 约 `11–14s` → 约 **`15–16 秒`** 可覆盖 `float_iperb` 四组合。
    - **本机 VMware 宿主**：LA glibc 需 **`>= 25 秒`**，RV musl/glibc 需 **`>= 30–32 秒`**，LA musl 需 **`>= 35 秒`**。
  - 完成其余 4 项更大规模程序（5–7 函数 / 100–140 线程）：原生宿主估算需 **`20–45 秒`**，本机 VMware 估算需 **`45–90+ 秒`**。
- **全局放宽预算的代价**：在固定 430 秒整组预算下，全局提高 `target_seconds` 会同步拉长所有真正卡死用例的等待时间（每增加 1 秒约多耗 16–20 秒整组窗口），且历史公开判分器对 5 个浮点主程序本身记 0；因此本分支**保持 `target_seconds: 12` 不变**，是否调整需由团队结合官方平台实测速度与整组得分权衡决定。
