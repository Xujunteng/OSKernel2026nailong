# LoongArch glibc 用户态 GCC 运行库

历史盘的 LoongArch LP64D 程序以 GCC 13.2.0 编译。盘内 glibc 在线程取消时动态打开 `libgcc_s.so.1`，用其中的 GCC 异常展开例程执行线程清理。本目录提供从源码构建该共享库所需的文件。

## 构建与安装

正式 `make all` 为 LA 启用 `la-glibc-runtime`。按清单运行原盘测试的 `scripts/run_disk_suite.py` 在 LA 包含 glibc 测试组时也会启用它。使用原有 LoongArch GCC、Python 3.9+ 和宿主的 GNU readelf，构建过程离线。Cargo 生成的用户态共享库位于 `OUT_DIR/libgcc_s.so.1`。仅有 LA 交叉 GCC、缺少目标 libc 开发包的环境也能构建。

```sh
python3 scripts/build-la-glibc-runtime.py /path/to/loongarch64-linux-gnu-gcc /tmp/libgcc_s.so.1
readelf -W -h -d --version-info /tmp/libgcc_s.so.1
```

`libc.imports` 保存上游构建所引用的 glibc 函数名。构建器为这些符号生成仅供链接使用的 GNU ELF 导入库，赋予目标的 `GLIBC_2.36` 版本。运行时由盘上真实的 `libc.so.6` 提供实现。最终共享库具有 `PT_GNU_EH_FRAME`，直接依赖只有 `libc.so.6`，1674 个带版本导出与上游原生构建的版本映射逐项一致。`/glibc/lib` 中已有的同名文件或符号链接优先，只在匹配机型和 ABI 的拆分安装中提供缺少的运行库。glibc 从 `/usr/lib64/libgcc_s.so.1` 打开该文件。

## 来源与归档

- GCC 13.2.0 的 GNU 发布包 `gcc-13.2.0.tar.xz` 的 SHA-256 为 `e275e76442a6067341a27f04c5c6b83d8613144004c0413528863dc6b5c743da`，已和 GNU 发布的 SHA-512 校验清单核对。源码归档中的 `libgcc/`、`gcc/`、`include/` 及上游许可证按原路径保留。[上游发行包和校验](https://gcc.gnu.org/pub/gcc/releases/gcc-13.2.0/)
- 在 GCC 上游 `libgcc/configure` 中使用 `--host=loongarch64-linux-gnu --target=loongarch64-linux-gnu --enable-shared --enable-threads=posix --enable-gnu-indirect-function --disable-multilib`，并构建 `libgcc_s.so`。`sources.list` 记录此次共享构建中定义全局符号的 1709 个目标文件的源文件和专用编译开关，包含定点、浮点和异常展开支持。`libgcc.map` 取自该构建。归档中 `config/` 保留已配置的目标头、上游 POSIX 线程头、LoongArch 浮点与 Linux 展开头。目标配置头取自 Ubuntu 软件包 `gcc-13-plugin-dev-loongarch64-linux-gnu_13.3.0-6ubuntu2~24.04cross1`，SHA-256 为 `4090f3eae613c90a2593e5553d675fa860dc3cf46fd8184d48c626b36fbc92fc`。[Ubuntu 交叉编译器源码包](https://launchpad.net/ubuntu/+source/gcc-13-cross-ports)
- `sysinclude/` 收录上游编译依赖列表所列的 LoongArch 开发头文件，来自 Ubuntu `libc6-dev-loong64-cross_2.39-0ubuntu8.2cross1`（SHA-256 `a28ff0dcabd857e8a297afee67cf074807e7028cc94207479639e134d998851b`）和 `linux-libc-dev-loong64-cross_6.8.0-39.39cross1`（SHA-256 `234cefb79960a62dde2972fd082a29da4073d07cda95291043ed5fe75b1e591f`）。开发头的原始文件头、软件包版权和 GPL/LGPL 许可文本随归档提供。GCC 编译器自带的内置类型头在构建时从所用交叉 GCC 读取。[Ubuntu 交叉开发包](https://launchpad.net/ubuntu/+source/cross-toolchain-base-ports)
- 链接用的目标符号名和版本已与 glibc 2.39 标签的 LoongArch LP64 ABI 清单核对，清单 SHA-256 为 `da25b41bca88a1f65b504c6858880c11c24df8b49d117d5697ab3194622e531f`。[glibc LoongArch ABI](https://github.com/bminor/glibc/blob/glibc-2.39/sysdeps/unix/sysv/linux/loongarch/lp64/libc.abilist)
- 本仓归档 `gcc-13.2.0-la64-src.tar.gz` 的 SHA-256 为 `97f6c714f9261f5228556a2d8b83784bae0ec2d00d2c8073d443b6afe3290a26`。选择的输入均为源码、配置、头文件、许可证和构建清单。GCC 运行库适用各文件头的 GPL 条款及 GCC Runtime Library Exception 3.1。[GCC 运行库例外](https://www.gnu.org/licenses/gcc-exception-3.1.html)
