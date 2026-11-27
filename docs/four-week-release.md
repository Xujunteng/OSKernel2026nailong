# 四周交付与复验

团队在 11/23–11/29 当周收尾。A 负责构建与平台、启动与关机、干净源码复现。B 负责用户程序与系统调用。C 负责只读磁盘和文件对照。

## 交付范围

| 原计划 | 共同验收 | 现有证据 |
| --- | --- | --- |
| 第一周 | RV 启动、首题选样和宿主镜像检查 | 默认 RV 使用固定 rCore ch5。B 的教学小程序和 C 的盘内文件对照均有记录。 |
| 第二周 | 两架构 `make all`、RV 用户程序和读盘 | 当前 `main` 已集成 LA 平台、RV 读盘和首题。默认启动与带盘运行分别验收。 |
| 第三周 | RV 运行盘内首题，LA 分别验证用户态和读盘 | LA 从 PLV3 运行首题的 #9 已合入。共享平台见 #12，LA 独立读盘的扇区和三个文件对照见 #14。 |
| 第四周 | 同一份候选在两架构读盘、跑题、输出结果并自动关机，从干净源码复验 | #13 与 #14 组合覆盖两架构历史盘里的 `write`、`getpid`。B 和 C 已复跑 #14，当前分支补齐可追溯源码导出。正式平台验收单独记录。 |

GitHub 上按 #12、#13、#14、收尾 PR 的依赖顺序集成。每次改目标分支后核对新合并预览和实际验证的源码树。 [平台集成 #12](https://github.com/Xujunteng/OSKernel2026nailong/pull/12) · [双题交付 #13](https://github.com/Xujunteng/OSKernel2026nailong/pull/13) · [读盘回归 #14](https://github.com/Xujunteng/OSKernel2026nailong/pull/14)

## 同一候选复现

在准备好固定工具链和 `pre-20250615` 历史盘后运行：

```sh
make -j2 all
make validate
make smoke-week2 SD_IMAGE=/path/to/sdcard-rv.img LA_IMAGE=/path/to/sdcard-la.img TIMEOUT=30
python3 scripts/export_release.py
```

导出目录为 `build/release/<完整提交>`。`manifest.json` 记录 Git 提交、源码树、两份包的 SHA-256。开发包使用默认启动配置。历史演练包额外包含一份选择 `historical-disk` 的 `GNUmakefile`。解压到独立目录后，裸 `make all` 会发布两份根目录带盘 ELF。两份包只从干净提交读取源码。镜像、固件和本机验收产物由复跑环境提供。

`make validate` 的运行矩阵与 `make smoke-week2` 的带盘结果分别留档。盘内运行以实际 ELF 摘要、PID、用户输出、退出码和关机为准。当前预设用例在每个架构覆盖 `write`、`getpid`。复验记录应注明失败项，以及未执行的其他测例。C 的独立磁盘字节对照和 B 的程序运行说明一并保留。 [环境说明](environment.md) · [A 的 LA 平台接口](a-la-platform.md) · [B 的 LA 用户程序](b-la-firstcase.md) · [C 的读盘回归](c-week2-dual-disk-regression.md)

## 评测环境核对

本地基线为 Rust 1.99.1、QEMU 8.2.2。RV 原生复跑以串口固件 banner 为准。公开评测仓库固定在 `d1bb3a3c`，其构建入口执行裸 `make all`，启动器读取根目录的两个 ELF。历史环境复现和参数见 [第二周交付](week2-delivery.md)。

本届核对入口是 2026 中西部与华南区域赛内核实现赛道。队伍实际评测配置、镜像版本和平台成绩待项目环境确认。当前阶段在 GitHub 完成评审与集成，GitLab 只核对环境。 [区域赛页面](https://course.educg.net/pages/contest/contest.jsp?contestCID=0&contestID=z0ZUSt-KKQQ&my=false&tabDocID=9365475) · [公开构建入口](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/prework.py)

### 11 月 27 日评测构建兼容

希冀提交说明指出，克隆时会过滤隐藏文件，随后在根目录运行 `make all`。本队线上日志显示 Rust 1.99.1 成功安装，Cargo 随即尝试从平台的 Aliyun 索引解析 `buddy_system_allocator`，在离线模式中失败。 [希冀提交页](https://course.educg.net/pages/contest/contest_submit.jsp?contestID=z0ZUSt-KKQQ&my=false&contestCID=0#contestSubAn)

评测副本保留恢复清单且缺少 `.gitignore` 时，根目录 `make all` 恢复被过滤的 Cargo 配置和依赖校验文件，并生成带盘的 `kernel-rv`、`kernel-la`。Cargo 仍使用锁文件及 vendor 中的源码离线构建。恢复过程保留包校验和、所有可见文件的校验和，以及实际仍在的隐藏文件校验和。完整开发检出仍默认构建 RV ch5 教学与 LA 基础启动内核。评测默认的带盘版本目前覆盖 `write`、`getpid` 两题。

修改 Cargo 配置或更新 vendor 后，在完整开发检出中运行 `python3 scripts/restore_judge_cargo.py --capture` 更新 `tools/judge-cargo-files.json`。用 `PYTHONPATH=tests python3 -m unittest -v test_build.BuildTests.test_filtered_judge_checkout_builds_offline_and_republishes_disk_kernels` 验证过滤后的空缓存构建及重试。
