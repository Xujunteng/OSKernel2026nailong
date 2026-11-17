# B 在 Windows 上开发和复跑

2026-11-17 已在本机完成：WSL2、Ubuntu 24.04.5、普通用户 osdev、Rust 1.99.1、QEMU 8.2.2、OpenSBI 1.7、GDB 15.1。Mac 暂不配置。

## 每次从哪里开始

在 Windows PowerShell 输入：

```powershell
wsl -d Ubuntu-24.04
```

进入后是 Ubuntu 终端；以下命令在 Ubuntu 中运行：

```sh
cd ~/projects/OSKernel2026nailong
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
make smoke-b
```

出现两次 write、退出码0和7、all cases passed以及最后PASS，且QEMU自动退出，才算B的内嵌实验通过。真实输出存在 build/b-user.log。

要复跑真实磁盘首题，再运行：

```sh
make smoke-firstcase SD_IMAGE="$HOME/images/pre-20250615/sdcard-rv.img"
```

最后会看到用户程序输出 Hello operating system contest.、user exited code=0，以及主机验收PASS。镜像已下载并校验，首次无需再次下载。详情见docs/b-first-case.md。测试结束可运行默认恢复命令。

项目位于 Linux 文件系统 `/home/osdev/projects/OSKernel2026nailong`，便于编译。Windows 资源管理器可以访问 `\\wsl.localhost\Ubuntu-24.04\home\osdev\projects\OSKernel2026nailong`。不要同时编辑历史 Windows 导入副本和这个工作目录。

## 你需要读懂的五个概念

1. **QEMU** 模拟一台 RISC-V 计算机；Ubuntu 是开发环境，你们的 Rust 内核在 QEMU 里面运行。
2. **ELF** 是编译后的程序文件。装载器按文件记录把代码和数据放进用户地址空间，然后跳到入口。
3. **用户态** 程序不能直接操作内核硬件，需通过系统调用请求服务。
4. **write/exit** 分别请求输出字节和结束进程。RISC-V 把调用号放a7、参数放a0等寄存器，ecall触发异常进入内核。
5. **waitpid** 让父进程取得子进程的结束状态；子程序退出不等于整个系统关机。

先读 `user/src/bin/hello_b.rs` 两次调用，再读 `exit_b.rs` 的7，最后读 `b_user_tests.rs` 如何逐个等待。调用路径详见 `docs/b-user-programs.md`。

## 修改和检查

```sh
git status
git diff
make smoke-b
```

需要完整检查时运行 `make check`。同一工作目录不要开两个终端同时编译不同启动入口。临时实验后用 `make smoke smoke-la FEATURES= CH5_INIT_APP=forkexec` 恢复默认产物。

`make run CH5_INIT_APP=initproc` 启动教学交互shell；屏幕出现 `>>` 后才是在你们的内核里。此时可输入 `hello_b`。要手动停止QEMU，按Ctrl+A，松开，再按X；手动停止不算自动关机验收。

## Git 与团队协作

本机 Linux 仓库复用 Windows Git Credential Manager 读取既有GitHub登录；不在脚本或仓库中存令牌。Git提交身份使用已连接GitHub账号对应的noreply邮箱，仅配置当前仓库。

B工作在 `feat/b-week1-user-programs`；A的ch5基线仍要团队review合并。不要直接push main，不自合并PR。GitHub是当前开发仓库；赛事GitLab地址和正式平台成绩是另一项交付，尚未替团队提交。

普通Linux用户没有由助手设置的密码。若你需要自行sudo安装软件，可以在PowerShell运行 `wsl -d Ubuntu-24.04 -u root -- passwd osdev` 并自行输入密码；日常编译不需要sudo。
