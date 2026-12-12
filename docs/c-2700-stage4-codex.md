## 37 实现 MS_NOSYMFOLLOW 挂载限制

挂载和重挂载保存属性，跟随时返回 ELOOP，statfs 和 procfs 显示标志，卸载及重置清理。宿主 stage37_nosymfollow 通过，覆盖创建、readlinkat、lstat、O_PATH、两种 statfs 与重挂载。下一步分离路径身份。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/mount.rs os/src/disk/vfs/statfs.rs tests/ext4_host.rs`。

## 38A 建立独立挂载实例及路径身份管理

实例表保存单调 ID、根和覆盖位置。解析、进程目录、fork、fd、FIFO 等待及 proc 魔术链接携带挂载引用，跨挂载检查按实例执行。宿主测试目标 metadata 编译及 diff 检查通过。下一步接入信息接口。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/coredump.rs os/src/disk/vfs/fifo.rs os/src/disk/vfs/link.rs os/src/disk/vfs/mount.rs os/src/disk/vfs/overlay.rs os/src/disk/vfs/procfs.rs os/src/disk/vfs/rename.rs os/src/disk/vfs/statfs.rs os/src/disk/vfs/xattr.rs`。
