# C · 比赛盘与文件系统设计及分析

本文对应区域赛技术方案 §3.1.1，按主线 `8057545c` 说明 C 负责的存储路径。历史实验分别标注版本。[AI 使用说明](#ai-tools)与[来源说明](#sources)列在文末。

## 1. 从比赛盘读程序，到为程序提供可写文件

测试程序需要两种不同的保证。反复运行时，盘上的程序与脚本应保持原样。运行过程中，程序又要能创建、截断、映射和删除文件。我们把读盘、可写存储与进程看到的文件接口分开，让 RV64 和 LA64 共用同一套文件语义。

| 对象 | 设计与接口 | 数据边界 |
| --- | --- | --- |
| 比赛盘 | [块设备视图](../os/src/disk/block.rs)限制访问范围，[扇区缓存](../os/src/disk/sector_cache.rs)减少重复读。上层通过 `ReadAt` 请求字节区间 | 设备与分区先确定可见范围。写入可写介质时必须使相应旧缓存失效 |
| 盘内文件 | [Ext4](../os/src/disk/ext4.rs) 校验卷布局，按目录项找到 inode，再沿 extent 映射取数 | 支持只读子集，典型布局为 4 KiB 块、256 字节 inode。不回放日志，不向原盘写入 |
| 临时文件 | [RAM 工作区](../os/src/disk/vfs/ram.rs)按需分配数据页，文件长度与实际占用分开维护 | 空洞读零，容量受限。工作区释放后数据不持久 |
| 可写卷与合并视图 | [挂载管理](../os/src/disk/vfs/mount.rs)区分挂载实例和目录，支持独立可写卷及 overlay 视图 | 可写 ext2 在临时镜像上验证。overlay 修改下层普通文件时先复制到上层，删除可用白化标记遮住下层同名项 |

以历史样本 `/musl/basic/write` 为例，`Ext4::open` 先检查超级块，`resolve` 从根目录逐段解析路径，`read_file_at` 按文件偏移读取。文件跨越多个 extent 时，逻辑上相邻的字节可以来自不同物理块。未分配的逻辑区间需要填零，损坏的元数据应返回错误。宿主测试预先用非零字节填充缓冲区，可以识别漏填零的问题。核对文件内容只能证明读盘链路，程序退出还需要独立的用户态执行记录。

## 2. 名字、打开文件和映射各自活多久

[共享 VFS](../os/src/disk/vfs.rs) 将进程的 fd 指向打开文件描述。目录项决定能否按名找到文件，打开文件描述保存当前位置，映射另持文件引用。把这三者分开可以解释下面这组操作。

| 操作 | 必须保持的行为 | 设计原因 |
| --- | --- | --- |
| 打开文件得到 fd，再用 dup 得到 fd2 | 通过 fd 顺序读 16 字节，fd2 从偏移 16 继续。单独设置的 CLOEXEC 只影响指定描述符 | 当前位置属于打开文件描述，关闭执行标记属于 fd 表项 |
| 通过 fd2 定位读偏移 0 的 4 字节 | 顺序位置仍为 16 | 显式位置只适用于本次传输，向量操作也遵守此约束 |
| 建立共享映射后 unlink，再关闭两个 fd | 旧名字消失，映射仍可访问原文件的有效范围 | [映射引用](../os/src/disk/vfs/mapping.rs)有独立身份，避免 fd 槽复用后缺页读到新文件 |
| 另一次实验中，保留可写 fd，截短文件再扩展 | 被截去的数据不能重新出现。活跃共享页不能因清缓存而失去一致性 | 文件大小、页内容与映射可见范围必须一起更新 |

### 延迟卸载后，为什么有些挂载一直不能回收

[第 118 号 PR](https://github.com/Xujunteng/OSKernel2026nailong/pull/118)记录了两种容易混淆的故障。其一，挂载已从目录树移除，底层仍记录原挂点，导致目录不能及时删除。其二，一个实例的后端仍被 loop 设备持有，释放返回 `EBUSY` 后，其他本可释放的实例也一直滞留。

1. `detach_instance` 解除原挂点和传播关系。旧 fd、工作目录和映射可以继续持有旧实例，原路径则重新参与正常查找。
2. `instance_busy_excluding` 检查打开文件、cwd/root、映射及其他持有者。`reap_detached` 收集候选，遇到一个忙实例就继续尝试下一个。每释放一个便重新计算依赖，整轮无进展时退出，避免空转。
3. [loop 设备](../os/src/disk/vfs/loopdev.rs)解除后端绑定或自动清除后再次触发回收。这样最后一次释放无需等待新挂载请求。

该轮宿主回归包含 32 轮重复挂载和延迟卸载。复查时要同时观察原目录能否复用、旧引用能否继续访问、最终实例能否回收。只检查卸载返回值会漏掉后两个问题。

## 3. 普通文件 I/O 的优化与代价

短读写反复查找 fd、检查节点和定位页时，固定开销占比很高。[第 120 号 PR](https://github.com/Xujunteng/OSKernel2026nailong/pull/120)将普通 RAM 文件的常见操作集中处理，[第 129 号 PR](https://github.com/Xujunteng/OSKernel2026nailong/pull/129)进一步复用同一批次中已验证的描述符信息。

- **进入条件。** `populate_fast_ram_fd` 先查 fd 和打开对象。设备、非普通可定位文件以及带 O_PATH、O_DIRECT 等标志的对象不进入这条路径。需要处理监听、映射或写入限制时，仍须执行相应检查。
- **返回约定。** 以 `fast_ram_write_raw` 为例，负的定位偏移返回 `EINVAL`，`Ok(None)` 表示交还通用路径，`Ok(Some(n))` 表示已经完成 n 字节。误把回退当成写入 0 字节会让调用者丢掉本次写请求。部分写入后只按实际完成量更新顺序位置。
- **安全条件。** 批次开始清空缓存。期间改变 fd、挂载、映射、通知或文件标志后必须重新验证。读文件会写用户缓冲区，写文件会读用户缓冲区。同页交替读写也要分别验权，跨页不能沿用上一页权限。

### 用字节校验定位 LA 数据错误

优化初版出现大缓冲区校验失败。长度 65,495、页内起点 +1 时，偏移 31 应为 `0x1f`，实际为 `0x10`。把校验提前到发送之前仍失败，去掉套接字后仍能复现，错误间隔为 16 字节。这把排查范围缩小到用户向量状态的保存与恢复。修复版在进入 Rust 处理时保存并恢复全部 32 个 128 位 LSX 寄存器，再分别缓存同页读写权限，保留逐字节和边界检查。

修复有可测成本。LA 合成探针每组执行两次 seek、一次写和一次读，3 次启动各 7 轮，每轮 3000 组。21 轮中位数从有数据错误的初版 `abda1af0` 的 1630 ns/组变为独立修复版 `2e15df11` 的 2094 ns/组。保留完整状态恢复，因为初版无法保证结果正确。

### 历史盘复测记录

下表摘自第 129 号 PR 的最终联合版记录。使用 QEMU 9.2.1、单核、1 GiB、只读 pre-20250615 和参考判分器 `d1bb3a3c`。各组合原脚本退出 0，20 个计分项均有值。最后一轮只修改 LA，RV 沿用同源码的前一次结果。

| 架构 | 实测版本 | glibc 参考分 | musl 参考分 |
| --- | --- | ---: | ---: |
| RV64 | `194b8e93` | 39.5568 | 39.5489 |
| LA64 | `f967ef96` | 39.7575 | 39.6540 |

这些数据仅反映当时的本地 IOzone 实验。联合版含其他改动，宿主负载也有变化，不能由分差推算 C 单项贡献或当前平台成绩。

## 4. 工程规范与定向复核

按模块查阅源码注释时，[EXT4 文件头](../os/src/disk/ext4.rs)给出来源、许可证和支持范围，[映射模块](../os/src/disk/vfs/mapping.rs)解释映射键不能复用的原因，[挂载模块](../os/src/disk/vfs/mount.rs)解释分离后保留的对象。[VFS](../os/src/disk/vfs.rs) 中三个原始缓冲区接口的 `# Safety` 规定调用方前提。审查时应对照调用点的 `SAFETY` 注释，逐项核对缓存有效期、缓冲区驻留、无别名和读写方向。

在仓库根目录使用项目固定的 Rust 工具链。以下命令从[宿主测试](../tests/ext4_host.rs)选取独立用例，使用合成数据，无需启动 QEMU。

```bash
set -eu
mkdir -p build
rustc +nightly-2025-05-20 --edition=2024 --test tests/ext4_host.rs -o build/c-storage-tests
for case_name in \
  external_extent_node_and_sparse_file \
  dup_retains_shared_offset_and_uses_per_descriptor_cloexec \
  positional_vectors_write_real_bytes_without_changing_shared_offset \
  sparse_file_offsets_and_short_writes_preserve_pages_on_enospc \
  stage52_mount_lifetime \
  shared_mapping_consistency_truncate_drop_caches_and_unlink \
  ram_fast_raw_vector_lseek_sync_stat_and_deferred_partial_zeroing
do
  build/c-storage-tests --exact "$case_name" --test-threads=1
done
```

每次输出应为 1 passed、0 failed，若显示 0 tests 须检查名称。第一项从文件偏移 4090 读取 32 字节，前 6 字节应为零，第 7 字节来自下一个 4096 字节块。其余项目分别检查共享偏移、定位向量、空间不足时的短写、挂载生命周期、共享映射一致性和批量 I/O。

需要核对可写 ext2 时，先安装 e2fsprogs，再执行 `build/c-storage-tests --exact stage4b_ext2_writable_files_truncate_remount_and_e2fsck`。它会在 `build/c-stage4/ext2-4b/` 重建测试镜像，覆盖 1 KiB 和 4 KiB 块的写入、截断、重挂载和一致性检查。勿在该目录存放原盘。

实盘复核使用 [README](../README.md) 中的历史镜像配置，分别运行 `make smoke-disk SD_IMAGE="$RV_IMG"` 和 `make smoke-la-disk LA_IMAGE="$LA_IMG"`，两个变量指向相应架构的固定历史镜像绝对路径。核对镜像摘要、串口实读内容和宿主只读导出结果。宿主用例不能替代设备验证，读盘验证也不能替代赛方完整功能与性能记录。

<a id="sources"></a>

## 5. 来源和复用范围

- RV 的教学内核来自 [rCore-Tutorial-v3 ch5](https://github.com/rcore-os/rCore-Tutorial-v3/tree/a55bd5598a19cd5878af9bd8211540cff48dd4d1)。教学内核已有的进程和陷入机制属于上游。衍生代码沿用 GPL-3.0-only，详见 [LICENSE](../LICENSE) 与 [THIRD_PARTY](../THIRD_PARTY.md)。
- EXT4 读取器从队内提交 `881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b` 的 `kernel/src/ext4.rs` 迁移，依据 Linux 公开盘面格式实现。VirtIO 块请求参考 VirtIO 1.2 §5.2。共享 VFS、RAM 工作区和相关宿主测试沿用仓库团队实现。
- e2fsprogs 的 debugfs、mke2fs、e2fsck 分别用于宿主读取、制备临时卷和检查盘面。历史镜像和参考判分器仅用于实验，版本及外部资料见第三方清单。本次文档变更未引入依赖。

<a id="ai-tools"></a>

## 6. C 的 AI 工具使用说明

以下记录按 C 实际使用的工具和模型整理。模型名按使用者提供的标识记录，客户端版本单列。交互内容为任务摘要，未收录私人会话。

| 工具与版本 | 使用环节 | 主要交互方式 |
| --- | --- | --- |
| ChatGPT，GPT-6.2 Sol、GPT-6.3 Astra | 分析测试输出、规划文件系统任务、检查跨分支依赖 | 提供失败日志、相关 PR 和评审反馈，请模型区分读盘、权限、映射和运行时问题，列出 C 可独立修改的范围 |
| OpenAI Codex CLI，2026-12-15 记录为 0.177.4 | 终端开发、补充回归、核对差异及提交 | 指定分支与未覆盖的文件操作，要求先定位失败条件，再改共用实现，用针对性断言验证，逐阶段提交并报告未测项 |
| Gemini 4 Neon，终端入口 agy | 接续开发与 PR 反馈修订 | 读取当前工作区、已推提交和评审意见，区分已完成与中断部分。修订轮只处理已有反馈，保留原断言并说明剩余风险 |
| OpenAI Codex，GPT-6 系列 | 本文整理与文档审查 | 对照技术方案、主线源码、测试名称和历史 PR，区分上游能力、团队改动与本地实验，核对文档引用 |

**核验方法。** 对 AI 给出的解释，以可复现的失败条件和实际代码为准。例如第 129 号 PR 初期根据标量指令推断可以省略部分寄存器保存，随后字节级对照推翻了该判断。最终保留完整向量状态，分别报告正确性与耗时。工具生成的计划、预计分数或通过字样均不作为实测依据。
