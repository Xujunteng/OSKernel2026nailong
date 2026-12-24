# Cargo 离线依赖与许可

以 2026-12-24 的主线为准。[根锁文件](../Cargo.lock)、[os](../os/Cargo.lock) 和 [user](../user/Cargo.lock) 分别记录 LA64 内核、RV64 内核与教学用户程序的依赖。下表按包名和版本去重，路径指向随仓库保存的上游声明。锁文件可包含可选依赖，实际参与编译的包取决于目标与特性。

| 包 | 版本 | 上游许可声明 | 所在锁文件 |
| --- | --- | --- | --- |
| [bitflags](../vendor/bitflags/Cargo.toml) | 1.3.2 | MIT/Apache-2.0 | 根、os |
| [buddy_system_allocator](../vendor/buddy_system_allocator/Cargo.toml) | 0.6.0 | MIT | 根、os、user |
| [byteorder](../vendor/byteorder/Cargo.toml) | 1.5.0 | Unlicense OR MIT | 根、os |
| [cfg-if](../vendor/cfg-if/Cargo.toml) | 1.0.5 | MIT OR Apache-2.0 | 根、os |
| [critical-section](../vendor/critical-section/Cargo.toml) | 1.2.0 | MIT OR Apache-2.0 | os |
| [defmt-macros](../vendor/defmt-macros/Cargo.toml) | 0.3.7 | MIT OR Apache-2.0 | 根、os |
| [defmt-parser](../vendor/defmt-parser/Cargo.toml) | 0.3.4 | MIT OR Apache-2.0 | 根、os |
| [defmt](../vendor/defmt/Cargo.toml) | 0.3.8 | MIT OR Apache-2.0 | 根、os |
| [embedded-hal](../vendor/embedded-hal/Cargo.toml) | 1.0.0 | MIT OR Apache-2.0 | os |
| [fdt](../vendor/fdt/Cargo.toml) | 0.2.0-alpha3 | MPL-2.0 | 根、os |
| [hash32](../vendor/hash32/Cargo.toml) | 0.3.1 | MIT OR Apache-2.0 | 根、os |
| [heapless](../vendor/heapless/Cargo.toml) | 0.8.0 | MIT OR Apache-2.0 | 根、os |
| [lazy_static](../vendor/lazy_static/Cargo.toml) | 1.5.1 | MIT OR Apache-2.0 | os |
| [log](../vendor/log/Cargo.toml) | 0.4.35 | MIT OR Apache-2.0 | os |
| [managed](../vendor/managed/Cargo.toml) | 0.8.0 | 0BSD | 根、os |
| [pastey](../vendor/pastey/Cargo.toml) | 0.2.3 | MIT OR Apache-2.0 | os |
| [proc-macro-error-attr](../vendor/proc-macro-error-attr/Cargo.toml) | 1.0.4 | MIT OR Apache-2.0 | 根、os |
| [proc-macro-error](../vendor/proc-macro-error/Cargo.toml) | 1.0.4 | MIT OR Apache-2.0 | 根、os |
| [proc-macro2](../vendor/proc-macro2/Cargo.toml) | 1.0.107 | MIT OR Apache-2.0 | 根、os |
| [quote](../vendor/quote/Cargo.toml) | 1.0.47 | MIT OR Apache-2.0 | 根、os |
| [riscv-macros](../vendor/riscv-macros/Cargo.toml) | 0.4.1 | MIT OR Apache-2.0 | os |
| [riscv-types](../vendor/riscv-types/Cargo.toml) | 0.1.0 | MIT OR Apache-2.0 | os |
| [riscv](../vendor/riscv/Cargo.toml) | 0.16.1 | MIT OR Apache-2.0 | os |
| [sbi-rt](../vendor/sbi-rt/Cargo.toml) | 0.0.2 | MulanPSL-2.0 OR MIT | os |
| [sbi-spec](../vendor/sbi-spec/Cargo.toml) | 0.0.4 | MulanPSL-2.0 OR MIT | os |
| [smoltcp](../vendor/smoltcp/Cargo.toml) | 0.12.0 | 0BSD | 根、os |
| [spin](../vendor/spin-0.7.2/Cargo.toml) | 0.7.2 | MIT | 根、os、user |
| [spin](../vendor/spin/Cargo.toml) | 0.9.9 | MIT | os |
| [stable_deref_trait](../vendor/stable_deref_trait/Cargo.toml) | 1.2.1 | MIT OR Apache-2.0 | 根、os |
| [static_assertions](../vendor/static_assertions/Cargo.toml) | 1.1.0 | MIT OR Apache-2.0 | os |
| [syn](../vendor/syn-1.0.109/Cargo.toml) | 1.0.109 | MIT OR Apache-2.0 | 根、os |
| [syn](../vendor/syn/Cargo.toml) | 2.0.119 | MIT OR Apache-2.0 | 根、os |
| [thiserror-impl](../vendor/thiserror-impl/Cargo.toml) | 1.0.56 | MIT OR Apache-2.0 | 根、os |
| [thiserror](../vendor/thiserror/Cargo.toml) | 1.0.56 | MIT OR Apache-2.0 | 根、os |
| [unicode-ident](../vendor/unicode-ident/Cargo.toml) | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 | 根、os |
| [version_check](../vendor/version_check/Cargo.toml) | 0.9.4 | MIT/Apache-2.0 | 根、os |
| [xmas-elf](../vendor/xmas-elf/Cargo.toml) | 0.7.0 | Apache-2.0 OR MIT | os |
| [zero](../vendor/zero/Cargo.toml) | 0.1.3 | Apache-2.0 OR MIT | os |

## 核对方法

1. 以包名和版本定位对应锁文件中的 registry 条目，对照 `checksum` 与包目录 `.cargo-checksum.json` 的 `package` 字段。同名多版本的目录应分别核对。
2. 保留原包许可证和文件摘要。若平台过滤隐藏文件，使用仓库[恢复脚本](../scripts/restore_judge_cargo.py)及[固定清单](../tools/judge-cargo-files.json)还原所需配置。
3. 在准备好工具链的干净检出中按[构建说明](../README.md)执行正式构建。构建使用 `--locked --offline`，不应重新解析成其他版本。

rCore 教学基线、musl、GCC 运行库、设备规范与团队修改范围见[来源记录](../THIRD_PARTY.md)。[设计报告第八章](design.md#sources)解释这些组件在执行路径中的位置。
