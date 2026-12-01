# RV musl 文件 LTP 的解释器与首次 VFS 错误

## 给 C 的交接

八个样本取自只读历史盘 `/musl/ltp/testcases/bin`，工作目录为 `/musl`，使用盘内原始参数。基线 `2b1c2cc` 在八个 ELF 进入用户态之前都报 `initial ELF interpreter not found`。接入匹配的解释器后，八项都执行到 LTP 自身的准备代码。

| 样本 | 已经成功的操作 | 首个阻断样本的文件操作 |
| --- | --- | --- |
| fsync01、ftruncate01、open01、preadv01、pwritev01、read01、utimensat01 | 访问 `/dev/shm`，通过 `openat` 新建 `/dev/shm/ltp_<样本>_<pid>`，取得 fd 3 | LTP 的 `chmod(path, 0666)` 经 musl 调用 `fchmodat`（53），返回 `-ENOSYS`。准备阶段在 `tst_test.c:116` 报 `TBROK` |
| renameat201 | 在 `/tmp` 下创建 `LTP_ren*` 临时目录，`getgid()` 取得进程的真实组 ID 0 | 旧版 LTP 准备代码调用 `chown(path, -1, 0)`，经 `fchownat`（54）返回 `-ENOSYS`，在 `tst_tmpdir.c:287` 报 `TBROK` |

请先在 RV VFS 的 syscall 分派和 RAM inode 元数据中接入 `fchmodat(AT_FDCWD, path, 0666)` 和 `fchownat(AT_FDCWD, path, -1, 0, 0)`。前者改权限位并保留文件类型，后者保留原 UID、设置 GID。可用 stat 读回元数据，再跑同一组样本。两者都发生在 LTP 执行被测系统调用之前。串口较早出现的调度或时钟接口告警没有中止这两条准备路径。[原版 LTP 的权限设置](https://github.com/oscomp/testsuits-for-oskernel/blob/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/ltp-full-20240524/lib/tst_test.c#L116) · [旧版临时目录准备](https://github.com/oscomp/testsuits-for-oskernel/blob/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/ltp-full-20240524/lib/tst_tmpdir.c#L287)

## 解释器来源

官方 `pre-20250615` 制盘时从 Bootlin 2020.08 工具链复制了软浮点 `/musl/lib/libc.so`。LTP 的构建脚本单独指定 `riscv64-linux-musl-gcc -march=rv64gc`。八个原 ELF 的浮点 ABI 都是 LP64D（`e_flags=0x5`），均请求 `/lib/ld-musl-riscv64.so.1`，唯一的 `DT_NEEDED` 是 `libc.so`。检查原盘目录后，盘内只有软浮点 musl 和另一套 glibc。[制盘 Makefile](https://github.com/oscomp/testsuits-for-oskernel/blob/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/Makefile) · [赛事 LTP 构建脚本](https://github.com/oscomp/testsuits-for-oskernel/blob/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/ltp-full-20240524/build-oscomp.sh)

使用 musl.cc 的 `riscv64-linux-musl-cross` SDK。GCC 版本 11.2.1 20211120 与样本的编译标记相符，sysroot 中的 `riscv64-linux-musl/lib/libc.so` 本身就是 LP64D 解释器。SDK 压缩包与发布方的 SHA-512 清单吻合。构建脚本对提取的解释器逐字节计算 SHA-256，要求为 `0e8d838333fb961d00f40ae687552640f69b98c7225f7d89d782982f4dcd4ac5`。源码版本和许可证见 [第三方记录](../THIRD_PARTY.md)。[工具链发布包](https://musl.cc/riscv64-linux-musl-cross.tgz) · [发布方校验清单](https://musl.cc/SHA512SUMS)

RV 磁盘内核在分离安装的 musl 根目录中补上缺失的硬浮点解释器，作为可读取、可映射的只读文件。已有盘内路径优先。首次启动和后续 `execve` 均通过 VFS 读取解释器，装载时检查它和主 ELF 的浮点 ABI，重定位由用户态 musl 完成。原盘的软浮点程序继续使用同盘的软浮点 libc。旧 LTP 的 `chown` 参数直接使用 `getgid()`，RV 现在为 syscall 176 返回进程真实 GID，与 ELF 辅助向量中的 `AT_GID` 一致。

## 离线复跑

普通 `disk-suite` 离线构建无需预装硬浮点运行库。复跑下面的 LTP 样本时，传入 `--rv-musl-lp64d` 以启用 RV 的 `rv-musl-lp64d` Cargo 特性。

已有匹配的比赛工具链时，把 `riscv64-linux-musl-gcc` 加入 PATH。也可将验证过的 SDK 运行库放到仓库忽略目录 `.tools/rv-musl/ld-musl-riscv64.so.1`，或通过 `RV_MUSL_LIBC` 指定其绝对路径。使用 [Dockerfile](../Dockerfile) 复跑时，可在构建容器镜像时传 `--build-arg RV_MUSL_LP64D=1`，在容器内设置 `RV_MUSL_LIBC=/opt/rv-musl/libc.so`。Cargo 只读取并校验本地运行库。

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_NET_OFFLINE=true
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
python3 scripts/run_disk_suite.py "$INVENTORY" --judge "$JUDGE" \
  --arch rv --libc musl --group ltp --rv-musl-lp64d \
  --case ltp:fsync01 --case ltp:ftruncate01 --case ltp:open01 --case ltp:preadv01 \
  --case ltp:pwritev01 --case ltp:read01 --case ltp:renameat201 --case ltp:utimensat01 \
  --rv-user-timeout-ms 45000 --case-timeout 60 --timeout 540 --output "$OUT"
```

判分器固定于 `d1bb3a3c`。逐题检查 `result.json` 中的 ELF 摘要及 `rv/serial.log` 中 LTP 自己输出的断言、TBROK 和进程退出状态；QEMU 正常关机只说明本轮运行结束。
