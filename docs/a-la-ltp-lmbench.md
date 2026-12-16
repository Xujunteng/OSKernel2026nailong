# A · LA 原盘 LTP 与 lmbench 对照

## 机制和边界

- 先校验 ELF、解释器、栈和内存预留，成功后按 PT_LOAD 直接写目标页，清零非文件区。移除 5 MiB 整镜像中转，保留栈暂存。LA suite 主盘缓存由 128 KiB 增至 8 MiB，辅助盘和 RV 保持 128 KiB，缓存标签和失效路径相互独立。回收和唤醒只扫描已使用的进程与线程区间。
- LA 的 171 和 266 号系统调用支持实时时钟查询、权限检查、频率与 tick 修正、微秒模式、单次正负渐调和状态回读。副本通过校验并成功写回用户空间之后才提交。没有 NTP 同步源，返回 TIME_ERROR 和 STA_UNSYNC。未启用 PLL，普通 ADJ_OFFSET 不改动单次渐调。PPS、纳秒模式和不支持的控制位返回错误。实现依据 [Linux timex ABI](https://man7.org/linux/man-pages/man2/adjtimex.2.html) 和 [Linux v6.12 时钟语义](https://github.com/torvalds/linux/blob/v6.12/kernel/time/ntp.c)，代码由本项目实现。
- 原定时器不重新装载，同一调度区间至多直接完成 32 个符合条件的调用。覆盖身份查询和单个驻留私有页上的零设备读、零设备或空设备写。待处理信号、POSIX 计时器、未完成的等待、跨页、虚拟内存缺页、访问方向不符、需通知时回到普通路径。PLV3 的各段时间独立累加。未改测试选择、预算、QEMU、浮点实现或 RV 调度。

## 原盘 LTP 对照

glibc。按名称取最后一次有退出码的记录。同一例的多个 Summary 累加。“干净通过”列只累计退出 0、未触发单任务超时且无 TFAIL、TBROK 的记录中的 passed 子项。

| 轮次 | 有退出码的用例 | 有 passed 子项的用例 | passed 子项 | 干净通过的子项 |
| --- | ---: | ---: | ---: | ---: |
| 基线 | 212 | 62 | 606 | 605 |
| 候选单独运行 | 213 | 67 | 631 | 630 |
| 同一候选并行跑宿主测试 | 180 | 63 | 538 | 537 |

| 用例 | 基线退出码 | 候选退出码（单独 / 并行） | 候选单独运行 passed |
| --- | ---: | ---: | ---: |
| adjtimex01 | 2 | 0 / 0 | 2 |
| adjtimex02 | 6 | 0 / 0 | 7 |
| adjtimex03 | 2 | 0 / 0 | 1 |
| clock_adjtime01 | 32 | 0 / 0 | 9 |
| clock_adjtime02 | 32 | 0 / 0 | 6 |

以上各轮均达到组限时，缺少 END 标记，QEMU 退出 0。并行编译会影响在预算内覆盖的范围。两轮候选均使用同一 LA 内核，建议空闲主机串行复跑。

基线 LA ELF SHA-256 为 `1ce7dca1aa998e5fafd18925d57e62809d2346f8760124c7a973899993032279`，候选为 `fbce754a1a17540b9964920d1bbabe2114ca58e39373a0844fb52e5d16b8425f`。

## 原盘 lmbench 对照

musl 两轮都到达组限时，模拟器退出 0。共同 11 项的历史脚本分值之和为 12.1789 → 13.5930。下表为单轮冷启动测量，单位为微秒，越低越好。宿主使用电池供电，绝对时间和频率有关。优化前后各取一轮，不能推断小幅变化的统计显著性。

| 项目 | 基线 | 候选 |
| --- | ---: | ---: |
| 简单系统调用 | 107.8381 | 5.6555 |
| 读 | 171.5830 | 8.5441 |
| 写 | 150.1955 | 8.4367 |
| stat | 214.2976 | 203.9317 |
| fstat | 161.8420 | 212.8077 |
| open/close | 383.5444 | 384.7859 |
| 100 fd select | 205.0717 | 229.8183 |
| 信号处理器安装 | 371.6739 | 333.5148 |
| 信号处理开销 | 168.4704 | 138.9565 |
| 管道延迟 | 1498.8650 | 1412.1258 |
| fork+exit | 2433.8069 | 2382.8319 |

前一轮候选的 fstat 和 select 也较慢，值得单独复测。这两条调用走普通路径，当前对照不能归因。候选额外打印 fork+execve 和 fork+shell 延迟，直接解析会得到 13 项、合计 16.4482。两条都从有效对照中排除。脚本在第一次 exec 后才复制 hello，原盘 /tmp 下没有该文件。复制源是 51 字节的无 shebang 文本，shell 阶段串口出现 Exec format error。参见 [执行路径复核](a-la-workload-progress.md) 和 [C 的文件检查](c-stage3-development.md)。未修改原程序或将失败的子进程计为成功。

## 复跑与判读

2026-12-16，基线取 GitHub `main` 的 `3eb9a1cc1e015415b243515b5a127a09ef4b76a5`。该版 LA 的 SIGPOLL 构造遗漏计时字段，原样会报 E0063。对照只给该字段补零。候选从同一棵源码树改起，未接入 #98 的浮点分支。部分任务扫描和内存设备处理复用了团队 A 在早期实验分支的实现，按集成版的信号、权限和文件监视逻辑重新接入。

- Rust 1.99.1，`make official-la` 使用 locked/offline。QEMU 9.2.1 的 LA 可执行文件 SHA-256 为 `f3ab4d15c4a6a294d60774e32ccb4d09bd33cf600a190a48217ae06f48dafab8`。沿用仓库 `scripts/qemu-la.sh`，单核、1 GiB、无网卡。
- pre-20250615 原盘 SHA-256 为 `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50`。只在独立副本上移除其他组入口，每组独立冷启动。保留目标脚本、程序、参数和顺序，QEMU 只读挂盘。没有附加辅助盘。
- 内核仍使用 LTP 单任务 12 秒基础预算和既有空闲补偿。整组限时 LTP 430 秒，lmbench 570 秒。下方宿主看门狗只负责回收卡死的模拟器。
- 公开历史判分器取 [oscomp/autotest-for-oskernel 的固定提交](https://github.com/oscomp/autotest-for-oskernel/tree/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge)。只比较本机日志，不推断正式平台总分。原脚本无论成败都输出 `FAIL LTP CASE`。核对行尾退出码和 Summary，保留超时、跳过和失败记录。

从仓库根目录运行。先按项目环境说明导出 `LA_JITTER_CC`、`QEMU_LA`、`IMG` 和指向上述公开仓库检出的 `JUDGE`。需 Bash、debugfs 和独立副本的磁盘空间。

```bash
set -euo pipefail
work=$(mktemp -d)
echo "1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50  $IMG" | sha256sum -c -
make official-la
make lint-la FEATURES=official,ltp-job-groups,la-nx-refill
python3 -m unittest tests.test_ltp_progress
rustc --edition=2024 --test kernel/src/la_timex.rs -o "$work/timex"
"$work/timex"
rustc --edition=2024 --test tests/ext4_host.rs -o "$work/disk"
"$work/disk" --test-threads=1
for pair in glibc/ltp musl/lmbench; do
    lib=${pair%/*}
    group=${pair#*/}
    keep="/${pair}_testcode.sh"
    disk="$work/$group.img"
    cp --reflink=auto --sparse=always "$IMG" "$disk"
    for dir in musl glibc; do
        debugfs -R "ls -p /$dir" "$IMG" |
            awk -F/ -v dir="$dir" -v keep="$keep" '
              $6 ~ /_testcode[.]sh$/ {
                path="/" dir "/" $6
                if (path != keep) print "rm " path
              }'
    done | debugfs -w -f - "$disk"
    cmp <(debugfs -R "cat $keep" "$IMG") <(debugfs -R "cat $keep" "$disk")
    limit=490
    if [[ $group == lmbench ]]; then limit=650; fi
    timeout -k 3 "$limit" sh scripts/qemu-la.sh \
        -drive "file=$disk,format=raw,if=none,id=d0,readonly=on" \
        -device virtio-blk-pci,drive=d0,disable-legacy=on >"$work/$group.log" 2>&1
    grep -F "[contest] finished $keep" "$work/$group.log"
    python3 "$JUDGE/kernel/judge/judge_$group-$lib.py" <"$work/$group.log" >"$work/$group.json"
done
python3 scripts/ltp_progress.py "$work/ltp.log" > "$work/progress.json"
echo "$work"
```
