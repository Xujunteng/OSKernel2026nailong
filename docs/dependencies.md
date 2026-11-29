# 锁定第三方依赖

2026-11-17。cargo vendor原样副本，来源crates.io；准确包SHA由os/Cargo.lock/user/Cargo.lock及每包.cargo-checksum.json固定。许可证文件随各包保留；未修改vendor内容。

| 包 | 版本 | 上游声明许可证 | 路径 |
|---|---|---|---|
| bitflags | 1.3.2 | MIT/Apache-2.0 | vendor/bitflags |
| buddy_system_allocator | 0.6.0 | MIT | vendor/buddy_system_allocator |
| critical-section | 1.2.0 | MIT OR Apache-2.0 | vendor/critical-section |
| embedded-hal | 1.0.0 | MIT OR Apache-2.0 | vendor/embedded-hal |
| fdt | 0.2.0-alpha3 | MPL-2.0 | vendor/fdt |
| lazy_static | 1.5.1 | MIT OR Apache-2.0 | vendor/lazy_static |
| log | 0.4.35 | MIT OR Apache-2.0 | vendor/log |
| pastey | 0.2.3 | MIT OR Apache-2.0 | vendor/pastey |
| proc-macro2 | 1.0.107 | MIT OR Apache-2.0 | vendor/proc-macro2 |
| quote | 1.0.47 | MIT OR Apache-2.0 | vendor/quote |
| riscv | 0.16.1 | MIT OR Apache-2.0 | vendor/riscv |
| riscv-macros | 0.4.1 | MIT OR Apache-2.0 | vendor/riscv-macros |
| riscv-types | 0.1.0 | MIT OR Apache-2.0 | vendor/riscv-types |
| sbi-rt | 0.0.2 | MulanPSL-2.0 OR MIT | vendor/sbi-rt |
| sbi-spec | 0.0.4 | MulanPSL-2.0 OR MIT | vendor/sbi-spec |
| spin | 0.9.9 | MIT | vendor/spin |
| spin | 0.7.2 | MIT | vendor/spin-0.7.2 |
| smoltcp | 0.12.0 | 0BSD | vendor/smoltcp |
| static_assertions | 1.1.0 | MIT OR Apache-2.0 | vendor/static_assertions |
| syn | 2.0.119 | MIT OR Apache-2.0 | vendor/syn |
| unicode-ident | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 | vendor/unicode-ident |
| xmas-elf | 0.7.0 | Apache-2.0 OR MIT | vendor/xmas-elf |
| zero | 0.1.3 | Apache-2.0 OR MIT | vendor/zero |

这些依赖被实际编译入ch5或用于宿主过程宏；不是本队独创代码。LA 的磁盘套件使用同一份 vendor 中的 fdt、smoltcp 和 buddy_system_allocator，根目录 Cargo.lock 固定这些依赖。首次固定锁文件后，正常构建无需网络或registry缓存。完整依赖文件保留原始校验；不得裁删后伪称仍是原包。
