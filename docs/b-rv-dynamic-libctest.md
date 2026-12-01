# RV musl 动态 libctest

历史盘的 `/musl/entry-dynamic.exe` 在 ELF 的 `PT_INTERP` 中请求 `/lib/ld-musl-riscv64-sf.so.1`。库实际安装在 `/musl/lib`。RV 磁盘内核在易失工作区提供对应的库目录和解释器链接，分别映射主程序和解释器。内核从解释器入口开始执行，`AT_BASE` 指向解释器的装载基址，`AT_ENTRY` 和 `AT_PHDR` 指向主程序。重定位、符号查找及动态 TLS 初始化均由盘内 musl 执行。

`dlopen` 使用文件私有映射装入共享库。RV 读取指定偏移的数据并分配进程私有页，最后一个不满页的尾部补零。整页位于 EOF 后时只预留地址，允许后续用 `MAP_FIXED` 把另一段映射到那里。

原盘的 `run-static.sh` 和 `run-dynamic.sh` 有执行位，开头都是 `./runtest.exe`。BusyBox ash 收到 `ENOEXEC` 后会执行 `/proc/self/exe` 并解释该脚本。RV 记录成功装入的可执行文件，fork 继承，exec 成功后替换。对于有 `PT_INTERP` 的程序，该文件是主 ELF。

## 原盘复跑

在仓库根目录使用历史盘生成的 inventory 和固定在 `d1bb3a3c` 的公开判分器。选择一个新的输出目录。

```sh
export CARGO_NET_OFFLINE=true
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
python3 scripts/run_disk_suite.py "$INVENTORY" --judge "$JUDGE" \
  --arch rv --libc musl --original-script libctest \
  --rv-user-timeout-ms 180000 --case-timeout 210 --timeout 240 \
  --output "$OUT"
```

完整串口位于 `$OUT/rv/serial.log`，原脚本的判分位于 `$OUT/result.json` 对应组合的 `script_probe.judge_result`。对照原盘每题的 START、END 和 Pass! 可区分真实运行、失败及缺题。当前历史盘静态 107 项、动态 110 项。固定公开判分器另列静态 `crypt`、`pleval` 及动态 `crypt`，需单列为原盘缺项。

静态和动态的 `rlimit_open_files` 共用进程软上限接口，分配时由 C 在各 fd 入口执行上界。[进程资源限制接口](b-rlimit-nofile.md)
