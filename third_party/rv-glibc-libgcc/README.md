# RV64 glibc 用户态 GCC 运行库

本目录提供 GCC 11.4.0 中编译 RISC-V Linux LP64D 共享运行库所需的源文件。Cargo 的 `rv-glibc-runtime` 功能调用 `scripts/build-rv-glibc-runtime.py`，在构建临时目录从这些源码编译 110 个目标文件，按 GNU 版本映射表链接，生成 `OUT_DIR/libgcc_s.so.1`。依赖 GNU/Linux 交叉 GCC、glibc 开发头文件和启动目标文件、binutils、Python 3.9 或更高版本。最终共享库只动态依赖 `libc.so.6`。

## 来源与复核

- GNU 发布包 `gcc-11.4.0.tar.xz` 的 SHA-256 为 `3f2db222b007e8a4a23cd5ba56726ef08e8b1f1eb2055ee72c1402cea73a8dd9`，已核对 GNU 发布的 SHA-512。对应 GCC 标签提交为 `ff4bf326d03e750a8d4905ea49425fe7d15a04b8`。[发布包和校验清单](https://gcc.gnu.org/pub/gcc/releases/gcc-11.4.0/) · [固定源码](https://github.com/gcc-mirror/gcc/tree/ff4bf326d03e750a8d4905ea49425fe7d15a04b8)
- 在上游 `libgcc` 对 `riscv64-linux-gnu` 配置 GNU ELF 共享库和 POSIX 线程，再以配套的 RV64 GCC 11.4 执行 `make libgcc_s.so`。从实际编译依赖取出用到的源码和目标头文件，上游路径保存在归档中。归档含原始 `libgcc/Makefile.in`、RISC-V 目标片段和版本规则。`sources.json` 记录构建该共享库使用的源文件、`libgcc2.c` 函数选择和单独的异常展开编译选项。`libgcc.map` 是此次上游链接生成的版本脚本。
- 归档中 `config/` 保存固定目标配置。`gthr-default.h`、`md-unwind-support.h`、`sfp-machine.h`、`unwind.h` 和 `enable-execute-stack.c` 分别取自上游 `gthr-posix.h`、`config/riscv/linux-unwind.h`、`config/riscv/sfp-machine.h`、`unwind-generic.h` 和 `enable-execute-stack-empty.c`。`auto-target.h`、`libgcc_tm.h` 来自本次上游配置。`tconfig.h` 选择运行库目标配置及上述头。`auto-host.h`、`tm.h`、`options.h`、`insn-modes.h`、`insn-constants.h` 来自 Ubuntu `gcc-11-plugin-dev-riscv64-linux-gnu_11.4.0-9ubuntu1cross1_amd64.deb`，软件包 SHA-256 为 `b4c48dcf6cb485e9972379fa6b0179c392ec5107bf2fc490c41e8b1df2182bca`。[Ubuntu 软件包](https://launchpad.net/ubuntu/+source/gcc-11-cross-ports/18ubuntu2)
- 本仓归档 `gcc-11.4.0-rv64-src.tar.gz` 的 SHA-256 为 `57fb27e1d2857eb9a248117f12cf2ebecdb570c4548bbecd7d91e09b1469af46`。源码版权及许可证依各文件头和归档内 `COPYING*`。GNU 的运行库例外条款位于 `COPYING.RUNTIME`。
- 构建器对照映射表检查全部 161 个带版本导出，并检查导入的 glibc 符号版本须在原盘 2.35 范围内。在 WSL 中分别用交叉 GCC 11.4、13.3 构建验证。编译选择 GCC 11 的 RV64GC 浮点模式，后续编译器新加的半精度运行库不属于这个版本的 ABI。
