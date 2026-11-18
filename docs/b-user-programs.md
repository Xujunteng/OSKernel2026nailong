# B 的用户程序实验：从 write 到 exit

2026-11-17；基于 A 的 ch5 分支 `243e9e7f38b401fff91d4235941b59eb6347fdf7`。
已在用户这台 Windows 11 的 WSL2 / Ubuntu 24.04.5 中实际编译与运行。2026-11-17：make check 的 43 项测试通过，make smoke-b、make smoke-ch5-tests 和默认 RV/LA 恢复均通过。实际启动 banner 为 OpenSBI v1.7。

## 要证明什么

1. `hello_b` 在用户态执行两次 write，分别检查返回长度。第二行出现表示第一次系统调用已经返回到用户代码。
2. `hello_b` 的 main 返回0，经上游用户库 `_start -> exit(main())` 正常退出。
3. `exit_b` 显式调用 exit(7)，父程序 `b_user_tests` 等待并检查真实退出码7。
4. 父程序串行运行两个子程序，核对返回PID和状态后才打印完成标记；最后PID1退出0使QEMU关机。

这里测试的是已有ch5机制和新增用户程序。不是新实现了全部内核机制，也不是比赛官方测试成绩。

## 运行方式（均在仓库根目录的Ubuntu终端）

先复现底座，再运行新增实验：

```sh
export SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
make check
make smoke-b
```

`make smoke-b` 固定入口 `b_user_tests`，使用独立 `b-user` profile，日志保存 `build/b-user.log`。
不要直接以 `make smoke CH5_INIT_APP=hello_b` 验收：默认profile要求A的forkexec日志，二者不同。
测试后恢复默认构建与运行：

```sh
make smoke smoke-la FEATURES= CH5_INIT_APP=forkexec
```

交互学习可以使用 `make run CH5_INIT_APP=initproc`，在QEMU里的 `>>` 依次输入hello_b、exit_b。
这与Ubuntu终端不是同一个shell。手动停止QEMU用Ctrl+A，松手后按X；手动退出不算自动关机验收。

## 阅读路线

`user/src/bin/hello_b.rs -> user/src/lib.rs::write -> user/src/syscall.rs::syscall`
把64和参数放入a7/a0/a1/a2，执行ecall；`os/src/trap/mod.rs`识别UserEnvCall，
进入`os/src/syscall/mod.rs -> fs.rs::sys_write`，将返回值写入保存的a0，恢复用户现场。
main结束后通过93号调用进入`process.rs::sys_exit -> task::exit_current_and_run_next`。
trap的sepc加4仅用于跳过该ecall，不是所有异常统一加4。

教学子程序本身只要求write/exit；验收父程序还使用fork/exec/wait，不能说整个内核只需两个调用。

## 目前已验证与尚未验证

- 已执行：Windows上6项B日志判定单元测试，覆盖boot-only、缺第二次write、错误退出码/PID、重复/乱序、父进程失败和默认profile隔离。
- 测试日志为合成fixture，不是QEMU实跑记录。
- 本机实跑：Rust 1.99.1 / QEMU 8.2.2 / OpenSBI 1.7；格式、Clippy、43项测试和双架构默认 smoke 通过。B 日志真实记录两次 write、hello_b exit=0、exit_b exit=7、父进程 exit=0 与自动关机。原版教学测试亦通过。
- 证据：build/b-environment.log、build/b-check.log、build/b-user.log、build/ch5-usertests.log、build/b-restore-command.log（本地保存，构建产物不提交）。
- 尚待队友独立复跑。
- 已集成并实跑：C的ch5只读桥接、真实历史镜像write程序和初始栈；见b-first-case.md。LA用户态、整组赛题和官方平台成绩仍待完成。

## 给初学者的三个检查点

先打开hello_b看两次write如何判断结果；再追用户库ecall到内核分发；最后看exit_b的7如何被父程序waitpid读出。
每次只改一个点并重新编译，保留实际命令、源码版本和日志。出现错误先记录第一条报错，不把错误输出改成PASS。

## read / write 的地址错误（2026-11-18）

B 使用 A 的 #4（f7720f9）提供的 translated_byte_buffer 和 writable_user_byte 做方向和页权限检查，失败时返回 -14。零长度和长于一字节的控制台请求在系统调用入口处理。

| 系统调用 | 缓冲区要求 | 成功行为 |
|---|---|---|
| write(1, buf, len) | 整段允许用户读取 | 逐字节输出，返回写入长度 |
| read(0, buf, len) | 整段允许用户写入 | 等到一个控制台字节后写入，返回 1 |

有效 fd 下，长度为 0 直接返回 0。非空缓冲区若范围溢出、超出低半 Sv39 用户区、存在未映射页或权限不符，返回 -14（EFAULT）。教学程序的地址 0 未映射；对于映射第 0 页的历史 ELF，沿用 A 的页权限规则。错误 fd 返回 -9（EBADF）。write 先检查所有页再输出。read 先验证再等输入，调度期间释放地址空间的借用，写入时重新检查该字节。make smoke-b 打印用户程序观察到的返回值，make check 还会通过交互式 shell 验证正常输入。
