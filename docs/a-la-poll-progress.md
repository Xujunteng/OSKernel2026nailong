# LoongArch 管道等待与首次派发

盘内 LA glibc BusyBox 通过管道读取 `busybox_cmd.txt`。在 QEMU 9.2.1 的只读历史盘复跑中，父 shell 等待子进程，管道读端反复执行 `ppoll`。切换地址空间需要保存和恢复用户映射，可能耗过 1 毫秒的 poll 刷新周期。刷新到期后旧调度路径可能在写端进程首次返回 PLV3 前就切回读端。一次带计数的 15 秒复现中，写端所在槽位共 728 次提前切换和 94 次用户态派发，原脚本未打印第一项结果。

调度器区分本轮已派发的槽位和新切入的槽位。等待者在切换期间到期时，先给当前任务一次有界的 PLV3 派发机会，然后在陷入后重新选择就绪任务。该次派发至多约 100 微秒，仍受其他任务的期限和用例总期限约束。直接 clone 后的子任务根据自身槽位判断首次派发。

用预先校验的历史盘 inventory 和 QEMU 9.2.1 复跑。

```sh
python3 scripts/run_disk_suite.py "$inventory" --arch la --libc glibc \
    --case busybox_testcode.sh --busybox-script --install-busybox-applets \
    --la-user-timeout-ms 150000 --case-timeout 160 --timeout 170 \
    --output /tmp/nailong-la-glibc-busybox
```

以 guest 退出状态、BusyBox 测试组 END 和 QEMU 退出状态共同判断完成。QEMU 退出 0 时，guest 仍可能因用例时限终止。
