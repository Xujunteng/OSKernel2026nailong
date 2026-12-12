## 37 实现 MS_NOSYMFOLLOW 挂载限制

挂载和重挂载保存属性，跟随时返回 ELOOP，statfs 和 procfs 显示标志，卸载及重置清理。宿主 stage37_nosymfollow 通过，覆盖创建、readlinkat、lstat、O_PATH、两种 statfs 与重挂载。下一步分离路径身份。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/mount.rs os/src/disk/vfs/statfs.rs tests/ext4_host.rs`。

## 38A 建立独立挂载实例及路径身份管理

实例表保存单调 ID、根和覆盖位置。解析、进程目录、fork、fd、FIFO 等待及 proc 魔术链接携带挂载引用，跨挂载检查按实例执行。宿主测试目标 metadata 编译及 diff 检查通过。下一步接入信息接口。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/coredump.rs os/src/disk/vfs/fifo.rs os/src/disk/vfs/link.rs os/src/disk/vfs/mount.rs os/src/disk/vfs/overlay.rs os/src/disk/vfs/procfs.rs os/src/disk/vfs/rename.rs os/src/disk/vfs/statfs.rs os/src/disk/vfs/xattr.rs`。

## 38B 完善挂载信息及 fdinfo 身份

stat/fstat 沿用后端设备和 inode，statx 增加 STATX_MNT_ID，statfs/fstatfs 与 proc 视图使用路径所在实例。反向路径按挂载关系和进程根遍历。宿主 stage38_mount_identity 验证 statx、数字 PID mountinfo、转义和 fdinfo 一致。下一步添加绑定实例。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/mount.rs os/src/disk/vfs/overlay.rs os/src/disk/vfs/procfs.rs os/src/disk/vfs/statfs.rs tests/ext4_host.rs`。

## 39A 实现 MS_BIND 绑定挂载

绑定目录、普通文件及目录自身，按目标目录项进入同一后端，禁止递归和类型错配，卸载恢复原内容。宿主 stage39_bind 验证 tmpfs 双向可见、独立 ID、EXT4 文件绑定和自绑定。文件端点暂受 OpenName 长度限制。下一步独立只读重挂载。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/mount.rs os/src/disk/vfs/overlay.rs tests/ext4_host.rs`。

## 39B 支持绑定挂载独立只读属性

MS_BIND | MS_REMOUNT 按实例调整只读和 nosymfollow，保留后端只读约束。宿主 stage39_ro 验证 dirfd 写打开、截断、创建、目录操作、权限、xattr、statfs、mounts、原路径可写和恢复读写。下一步私有挂载。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/link.rs os/src/disk/vfs/mount.rs os/src/disk/vfs/overlay.rs os/src/disk/vfs/permissions.rs os/src/disk/vfs/rtc.rs os/src/disk/vfs/statfs.rs os/src/disk/vfs/times.rs os/src/disk/vfs/xattr.rs tests/ext4_host.rs`。

## 40A 实现 MS_PRIVATE 挂载属性

仅在挂载根接受私有传播设置，可递归处理已有子挂载。宿主 stage40_private 验证绑定路径新子挂载不传播、非挂载点和非法组合拒绝。未引入共享传播组。下一步移动挂载。

修改 `os/src/disk/vfs/mount.rs tests/ext4_host.rs`。

## 40B 实现 MS_MOVE 挂载移动

移动时保留实例、文件和子挂载引用，检查源、类型、私有属性及目标环路后再切换父挂载和覆盖点。宿主 stage40_move 按自绑定、私有化、移动 tmpfs 顺序验证失败原子性、旧 fd 写入、目录保留、mountinfo 和卸载。下一步完善生命周期。

修改 `os/src/disk/vfs/mount.rs tests/ext4_host.rs`。

## 41 完善挂载引用及卸载生命周期

fd、cwd、root、可执行文件、等待中的 FIFO、子挂载与 OverlayFS 后备挂载保留引用。卸载原实例后绑定仍有效，最后一个实例才回收后端和通知 watch。目录枚举和反向路径考虑挂载根，端点名扩到 255 字节。宿主 stage41_refs 验证先卸原实例、EBUSY、..、NO_XDEV、chroot。映射引用留到 44B，下一步硬链接。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/mount.rs os/src/disk/vfs/overlay.rs os/src/disk/vfs/procfs.rs tests/ext4_host.rs`。

## 42 实现 OverlayFS 硬链接

复用 copy-up 和 RAM alias，保留 whiteout 至别名分配成功，按最后一个链接回收逻辑节点及投递删除通知，支持匿名临时文件。宿主 stage42_links 验证跟随链接、AT_EMPTY_PATH、EXDEV、nlink、共享写入、下层不变和最后删除后的 fd。按打开名称分派事件后增量编译通过。下一步复制范围。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/link.rs os/src/disk/vfs/overlay.rs os/src/disk/vfs/inotify.rs tests/ext4_host.rs`。

## 43A 接入 OverlayFS copy_file_range

保留逻辑对象做同文件重叠、跨文件系统及事件判断，读复用 read_node，写取真实上层。宿主 stage43_copy 验证显式和隐式偏移、EOF、短复制、重叠拒绝、EXDEV、目标 copy-up 和原下层不变。下一步 sendfile/splice。

修改 `os/src/disk/vfs/file_copy.rs tests/ext4_host.rs`。

## 43B 接入 OverlayFS sendfile 和 splice

普通文件和管道传输共用真实后备写入、队列和阻塞重试路径，保留容量与唤醒机制。宿主 stage43_stream 验证两向传输、sendfile 到管道、显式偏移、短传输、非阻塞 EAGAIN 和 EOF。下一步接入文件映射。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/file_copy.rs tests/ext4_host.rs`。

## 44A 实现 OverlayFS 文件映射

映射源区分逻辑 inode 与 RAM、EXT4 实体，按打开模式、挂载和封条校验共享写，按真实实体固定页和偏移。宿主 stage44_backing 通过，验证合成 EXT4 下层末页补零、EOF、MAP_PRIVATE、只读共享、copy-up 后共享写可见和旧映射仍读下层。下一步跟踪映射引用和 maps。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/mapping.rs os/src/disk/vfs/ram.rs tests/ext4_host.rs`。

## 44B 完善 OverlayFS 映射对象生命周期

为每个 VM 映射源分配不可复用键，保存挂载、路径与共享写状态。复用 RV MappedNode::drop 和 LA release_mapping，释放最后引用后回收。映射参与卸载、重挂载、缓存及工作区检查。宿主 stage44_lifetime 验证关 fd、双映射、重命名、删除、maps、忙卸载和末次释放。RV 与 LA 的 official cargo check --release --locked --offline 通过。未运行来宾 munmap、进程退出或官方原题。本轮止于 44B。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/mapping.rs os/src/disk/vfs/maps.rs os/src/disk/vfs/mount.rs os/src/disk/vfs/overlay.rs os/src/disk/vfs/procfs.rs tests/ext4_host.rs`。
