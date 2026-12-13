# C 第五阶段 · feat/c-codex-fs-stage5

共用 /home/xjt/OSKernel2026nailong，从 #65 ea9aeca 接续。账号和凭据独立在 #66 b4c2d4b，未合入本线。未合并 #61、#63、#64，未改赛事盘、脚本或预算。下文 VFS 指 os/src/disk/vfs.rs 及同名目录，宿主断言在 tests/ext4_host.rs。

## A 接口核对

对照 #63 dc17962 与 5cc5a95 的 rv_vfs、ext4、linux_vm_pages、memory_set、disk_suite 和 VFS。C 的 fd_events_in 已按原表查询，但 reset 清零及 fork 复制父表计数会使旧等待者命中新槽。改为槽位计数跨生命周期递增，管道和 Unix 流仍被引用时关闭编号也推动重查。RV 表容量对齐 512，单表仍为 1024，LA 沿用 SUITE_PROCESSES。宿主 wait_does_not_follow_reused_process_slot 通过，覆盖 fd 1023、复用、父退出和子持有。

合流时 #61 31606e0 与 #63 的 local_io_wait 只保留一份，LocalFdWait、local_fd_wait、local_poll_wait 的 cfg 要同时覆盖 RV、LA。保留 C 的分段表及 slot_events。A 的私有驻留页快照由 VM 持有，C 的 MappingSource 由最后的 MappedNode/drop 或 LA release_mapping 释放，关闭根表只递减共享打开描述引用。#64 fb31e4d 的共享/拆表需单独按实际表身份衔接。本轮未做调度或联合验证。

## 45 实现 fsopen 和独立文件系统上下文

VFS、fs_context.rs、procfs.rs 使用按需分配的上下文和共享打开描述，最后关闭时释放。stage45_fsopen 通过，覆盖未知类型、非法 flags、两个 tmpfs 上下文、CLOEXEC、dup 和 close_range。本线的传统挂载无凭据入口，接入 #66 时须统一校验 CAP_SYS_ADMIN。下一步配置和创建。

## 46 实现 fsconfig 与 tmpfs 创建状态转换

VFS、fs_context.rs、mount.rs 共用类型化选项和实际 RAM 根分配。支持 source、ro/rw、size、mode、uid、gid 与 CREATE/CREATE_EXCL。tmpfs 不支持二进制、路径、fd 参数和重配置，明确报错。stage46_fsconfig 通过，覆盖错误 fd、参数、容量溢出及连续十轮创建、重复创建拒绝和关闭。接续 fsmount。

## 47 实现 fsmount 和未附着挂载

VFS、fs_context.rs、mount.rs、mount_api.rs 使用独立 ID、无父挂载的 Instance 和 O_PATH fd。先预留资源再移交所有权，关闭上下文不销毁挂载。stage47_fsmount 十轮通过，覆盖提前挂载拒绝、冲突时间属性、关闭上下文、CLOEXEC、fstatfs、mountinfo 隐藏及末次关闭回收。下一步附着。

## 48 实现 move_mount 和 tmpfs 附着

VFS、mount.rs、mount_api.rs 共用传统移动校验及更新，支持两端 dirfd、空路径和独立链接跟随，当前无自动挂载触发器。stage48_move_mount_chain 通过，从 fsopen 到实际写入、路径回读、4 KiB 限额、移动、忙卸载及关闭后卸载。验证 mode、uid、gid、source 生效。下一步克隆。

## 49 实现 open_tree 挂载克隆

VFS、mount.rs 和 mount_api.rs 共用绑定实例构造。支持路径 fd、空路径、最后链接不跟随、CLOEXEC 和非递归普通文件/目录克隆。stage49_open_tree 通过，核对 statx 同 inode 不同挂载 ID、原实例卸载后仍可读。未支持 proc、特殊节点和需在末次关闭刷盘的 VFAT 克隆。下一步属性。

## 50 实现 mount_setattr 属性管理

VFS、mount_api.rs、mount.rs 解析四个 u64 和零扩展，按先清后设更新；递归操作在全部检查通过后提交，支持 MS_PRIVATE。stage50_mount_setattr_chain 通过，覆盖未附着克隆、冲突及尺寸错误、附着后只读、原实例写入、忙引用、按路径恢复和卸载。固定根和 proc 只支持私有传播，不支持 IDMAP 或共享传播。下一步执行属性。

## 51A 执行 nodev 并补齐只读文件操作

VFS、mount.rs 在打开设备前检查实例，允许 O_PATH，补齐普通写、ftruncate 和 fallocate 防线。stage51_nodev_readonly 通过，覆盖设备拒绝、普通读写、nosymfollow 开关、只读截断、删除、重命名和改权限。下一步执行与 VM。

## 51B 执行 noexec

VFS、mount.rs、mapping.rs、rv_vfs.rs、os/src/mm/linux_vm_pages.rs、kernel/src/la_suite_vm.rs 检查 X_OK、exec 查找及缓存读取、mmap 和 mprotect。映射按建立时的 may_exec 限制提权，不修改私有页复制或调度。stage51_noexec 和 RV official 离线检查通过。NOSUID 保存于挂载，当前 exec 无 set-ID 或文件能力提权，未模拟身份转换。下一步访问时间。

## 51C 实现挂载访问时间策略

VFS、mount.rs、mount_api.rs、times.rs、ram.rs、file_copy.rs 接入普通读取、目录枚举和内核文件传输的 RAM atime。只读、O_NOATIME、inode 禁用、目录禁用、严格及相对时间分开处理，读取 EXT4 下层不触发复制。stage51_atime 通过，核对相对时间的 24 小时规则、ctime 不变及目录读取。51B 的 LA official 离线检查也已通过。下一步导出。

## 51D 完善挂载属性和 procfs 信息

VFS、fs_context.rs、mount_api.rs、statfs.rs、procfs.rs 区分匿名上下文、未附着根和已附着路径。statx 标明挂载根，statfs/fstatfs 按实例导出，fdinfo 保留真实 ID。stage51_mount_views 通过，覆盖上下文链接和匿名文件系统、挂载前后 fd 链接、数字 PID mountinfo、时间及访问标志。下一步最后引用与退出。

## 52A 完善挂载对象最后引用释放

VFS、mapping.rs、fifo.rs、overlay.rs、mount.rs、procfs.rs 在 VM、目录、进程映像、FIFO 和叠加后备引用消失时检查未附着实例。禁止在未附着树下遗留不可达挂载。stage52_mount_lifetime 通过，覆盖父进程独占上下文回收、子表继续使用、CLOEXEC、dup、close_range、克隆和映射延迟回收、进程退出及同工作区重置。下一步核对描述符失败路径。

## 52B 修正挂载描述符错误码及失败回滚验证

VFS、fs_context.rs、mount.rs、mount_api.rs 补齐 O_PATH 的 I/O 限制和无后端时的 EINVAL，校验不支持的参数类型，拒绝已删除目标。stage52_descriptor_failures 以四个 fd 的受限表覆盖 EMFILE 后上下文保留、腾出名额后挂载、dup3 替换和坏地址，断言通过。对照 [Linux fsconfig](https://codebrowser.dev/linux/linux/fs/fsopen.c.html) 和 [fsmount](https://codebrowser.dev/linux/linux/fs/namespace.c.html)。最后核对真实来宾分发。

## 52C 双架构来宾验证与接续

新增 tests/fixtures/c_mount_api.rs，沿用本队 c_vfs_probe.rs 的系统调用包装和 scripts/static_disk_probe.py 的合成盘工具。核对 [Linux v6.12 UAPI](https://github.com/torvalds/linux/blob/v6.12/include/uapi/linux/mount.h) 及 asm-generic/unistd.h，未引入第三方实现。

ec68f4e 上使用 Rust 1.99.1、locked/offline、QEMU 9.2.1，RV 串口为 OpenSBI v1.7。RV disk-suite 和 LA la-suite 各运行一次独立静态 ELF。两端均 verified、通过程序内断言、退出 0 且 complete 1。覆盖六个调用、创建后关闭上下文、挂载后关闭 fd、先卸原实例、克隆读回、只读拒写、noexec 拒绝 mmap 和 mprotect、关 fd 后映射保持忙引用以及 munmap 后卸载。日志位于本地 build/c5-mount-api/{rv,la}/c_mount_api/serial.log。复现时用新输出目录，在项目根设置已有交叉编译器 PATH 和 SBI，调用：

```python
from static_disk_probe import ROOT, verify_probes  # PYTHONPATH=scripts
for arch in ("rv", "la"):
    assert verify_probes(arch, [("c_mount_api", b"mount API verified")],
                         ROOT / "build" / "mount-api-replay" / arch)
```

本线到此止于阶段 52。新式创建仅接 tmpfs，非递归克隆复用可支持的目录与普通文件，未接 fspick、IDMAP、共享传播、完整命名空间或可写 EXT4。新挂载原题未跑。后续评审时先核对 #66 的挂载权限和 #64 的共享表生命周期，再按具体原题的设备要求对接 A 辅助盘和 B 运行器。无官方成绩推算。
