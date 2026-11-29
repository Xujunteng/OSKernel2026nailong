# LA musl iperf 原盘回环测试

## 监听首错

在 B 基线 `9ec853d` 的历史盘上单独前台运行 `/musl/iperf3 -s -p 5001`，跟踪到 IPv6 socket 返回 `EAFNOSUPPORT`，iperf 随即按自身逻辑回退到 IPv4，并取得 fd 3。第一次阻断监听的调用是 `setsockopt(3, SOL_SOCKET, SO_REUSEADDR, &one, 4) = -ENOPROTOOPT`，即 syscall 208、level 1、选项 2、值 1。当时程序尚未调用 bind 或 listen。修复后该调用以及后续 bind、listen 均返回 0。原盘脚本还使用 `-D`，基线在 daemon 创建新会话时也会因缺少 `setsid(157)` 而提前退出。[赛事 iperf 的监听代码](https://github.com/oscomp/testsuits-for-oskernel/blob/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/iperf/src/net.c#L310)

## 从监听到实际收发

- 两个架构共用的 IPv4 socket 实现支持设置和读取 SO_REUSEADDR。TCP bind 检查双方的复用标志，两个冲突的监听仍返回 EADDRINUSE。TCP_NODELAY 控制底层 smoltcp 的 Nagle 设置，缓冲区容量可由 getsockopt 读取。
- iperf 将已收到报文的 UDP socket 连接到该对端，然后在同一端口绑定下一个接收 socket。内核按本地目的地址、端口和来源端点选择接收者，优先匹配已连接的流。五路并行时各流可单独读取报文和来源地址。
- LA 提供会话和进程组查询、setsid，以及基于真实 fd 就绪状态、信号掩码和期限的 pselect6、ppoll。BusyBox 用 ppoll 等待管道的写端送来数据；管道暂空时，读端保持等待。调度时间片从任务获得 CPU 时起算，频繁调用 select 或读时钟的客户端也会按时让服务端运行。原脚本退出后，批次监督器释放已脱离会话的守护进程。
- 普通 QEMU 配置下，LA 的 `/dev/urandom` 可从现有启动密钥按唯一计数派生数据。此机型的启动密钥来自 QEMU 注入的 FDT 随机种子。在有 VirtIO RNG 时优先读取设备，并保留设备短读和错误。iperf 的 cookie 和传输缓冲区均由程序自己的随机数读取路径初始化。

## 六项验收

工作目录为 `/musl`。使用原盘 BusyBox 执行原始 `iperf_testcode.sh`，后台服务端监听 5001。基本模式和反向模式各使用一个数据流，并行模式使用五个流；六项均在同一来宾的 IPv4 回环地址 127.0.0.1 上测试 2 秒。检查每项的开始/结束、sender 和 receiver 行，并另行运行固定的公开判分器。并行项取总计 receiver 行。公开判分器只提取 Mbits/sec 或 Gbits/sec，较慢的运行可能产生实际正吞吐但不在其提取范围内。[原脚本](https://github.com/oscomp/testsuits-for-oskernel/blob/4b40ee92e8b594fb20e3957ebc2f79ad43aca538/scripts/iperf/iperf_testcode.sh) · [公开判分器](https://github.com/oscomp/autotest-for-oskernel/blob/d1bb3a3c4b27274e196a2648518525c1a304e339/kernel/judge/judge_iperf-musl.py)

基线的普通配置在客户端打开随机数设备时失败。额外挂 RNG 可以越过该步，但客户端随后连接被拒。修复后的主验使用默认时钟、只读历史盘、无额外 RNG，并用额外挂 RNG 的配置单独对照。串口中 TCP 汇总阶段仍可能报告 `getsockopt - Protocol not available`：该调用查询 `TCP_INFO`，发生于数据传输之后。TCP 重传、拥塞窗口和可选 CPU 百分比不作验收数据。

```sh
python3 scripts/run_disk_suite.py "$INVENTORY" --judge "$JUDGE" \
  --arch la --libc musl --original-script iperf \
  --la-user-timeout-ms 160000 --case-timeout 175 --timeout 195 --output "$OUT"
python3 scripts/test-b-socket-options.py --arch la --output "$SOCKET_OUT"
python3 scripts/test-b-la-process.py --output "$PROCESS_OUT"
```

`$OUT/result.json` 和 `$OUT/la/serial.log` 记录源码、内核与镜像摘要、QEMU 参数、脚本状态和公开判分明细。比较两轮时同时核对内核 SHA-256、六项接收速率及五路并行的逐流结果。
