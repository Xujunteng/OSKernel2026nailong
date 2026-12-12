## 37 实现 MS_NOSYMFOLLOW 挂载限制

挂载和重挂载保存属性，跟随时返回 ELOOP，statfs 和 procfs 显示标志，卸载及重置清理。宿主 stage37_nosymfollow 通过，覆盖创建、readlinkat、lstat、O_PATH、两种 statfs 与重挂载。下一步分离路径身份。

修改 `os/src/disk/vfs.rs os/src/disk/vfs/mount.rs os/src/disk/vfs/statfs.rs tests/ext4_host.rs`。
