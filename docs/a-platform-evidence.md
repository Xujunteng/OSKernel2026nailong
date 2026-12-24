# 成员 A 的验证记录

[返回总报告第三章](design.md#platform) · 复现命令见附录 A。

对应 GitHub `8057545c` 与 GitLab `658f313e` 共有文件树 `97413485768c242576efa9bd334742660ef2df4b`。2026-12-22 的联调为合并前等内容检出，对照的是 1,809 个版本化文件的内容。合并后在 12 月 23 日复核 Git 树、镜像和内核摘要，另跑宿主测试。以下只保留指定日志原行，行号按原始串口记录计。

## 原盘与产物 SHA-256

- sdcard-rv.img　`95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8`
- sdcard-la.img　`1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50`
- kernel-rv　`00bc04a66df43297e3e297378d9e5df0e298c7c6b5405bd98f2ff9d5a150043e`
- kernel-la　`4df413605900503648b8c36e3c7de996b371067a1e8931c095e16ae6388baf07`

## RV 原序串口

2026-12-22T22:50:18,390569667+08:00 至 2026-12-22T23:41:53,801327620+08:00，host_rc=0。

原日志 `rv-official.log` 的 SHA-256 为 `beb79a6e073e7399c523a484c1cb2448e91bf7af19c7670eb289b6fc1198bb53`。

```text
     2  OpenSBI v1.5.1
    62  [boot] rust_main hart=0 dtb=0xbfe00000
    63  [boot] arch=riscv64
    64  [boot] baseline=rcore-ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1
    65  [boot] ready
    66  [boot] RV suite RAM end=0xbfe00000
    68  [boot] monotonic ticks=2447551 frequency=10000000
    82  [disk] virtio-blk mmio=0x10001000 version=1 readonly=false sectors=8388608
   106  [contest] discovered 24 scripts
   108  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   110  [disk] read_file path=/musl/busybox inode=55 len=1387560
   113  [rv-suite] spawn pid=2 ppid=1 path=/musl/busybox
   297  [rv-suite] nanosleep pid=34 start=12605834 deadline=22605834 woke=22605958 frequency=10000000
   298  [rv-suite] reap pid=2 exit 0
   299  [contest] finished /musl/basic_testcode.sh: exit 0
   301  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   493  [contest] finished /glibc/basic_testcode.sh: exit 0
   495  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   525  [boot] rust_main hart=0 dtb=0xbfe00000
   526  [boot] arch=riscv64
   527  [boot] baseline=rcore-ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1
   528  [boot] ready
   529  [boot] RV suite RAM end=0xbfe00000
   531  [boot] monotonic ticks=2447551 frequency=10000000
   545  [disk] virtio-blk mmio=0x10001000 version=1 readonly=false sectors=8388608
   568  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   573  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   578  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   839  [contest] finished /musl/busybox_testcode.sh: exit 0
   841  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   871  [boot] rust_main hart=0 dtb=0xbfe00000
   872  [boot] arch=riscv64
   873  [boot] baseline=rcore-ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1
   874  [boot] ready
   875  [boot] RV suite RAM end=0xbfe00000
   877  [boot] monotonic ticks=2447551 frequency=10000000
   891  [disk] virtio-blk mmio=0x10001000 version=1 readonly=false sectors=8388608
   914  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   919  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   924  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   929  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  1189  [contest] finished /glibc/busybox_testcode.sh: exit 0
  1191  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  1209  [contest] finished /musl/lua_testcode.sh: exit 0
  1211  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  1230  [contest] finished /glibc/lua_testcode.sh: exit 0
  1232  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  1894  [contest] finished /musl/libctest_testcode.sh: exit 0
  1896  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  3220  [contest] finished /glibc/libctest_testcode.sh: exit 0
  3222  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  3629  [contest] finished /musl/iozone_testcode.sh: exit 0
  3631  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  4039  [contest] finished /glibc/iozone_testcode.sh: exit 0
  4041  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  4175  [contest] finished /musl/iperf_testcode.sh: exit 0
  4177  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  4312  [contest] finished /glibc/iperf_testcode.sh: exit 0
  4314  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  4404  [contest] finished /musl/libcbench_testcode.sh: exit 0
  4406  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  4497  [contest] finished /glibc/libcbench_testcode.sh: exit 0
  4499  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  4560  [contest] finished /musl/netperf_testcode.sh: exit 0
  4562  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  4624  [contest] finished /glibc/netperf_testcode.sh: exit 0
  4626  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  4658  ====== cyclictest STRESS_P8 begin ======
  4659  WARN: stat /dev/cpu_dma_latency failed: No such file or directory
  4660  WARN: High resolution timers not available
  4661  T: 0 (17196) P:99 I:1000 C:   1000 Min:     37 Act:  121 Avg:   74 Max:     173
  4662  T: 1 (17197) P:99 I:1500 C:    666 Min:     38 Act:  464 Avg:   98 Max:     464
  4663  T: 2 (17198) P:99 I:2000 C:    499 Min:     37 Act:  512 Avg:   86 Max:     512
  4664  T: 3 (17199) P:99 I:2500 C:    399 Min:     38 Act:  568 Avg:   89 Max:     568
  4665  T: 4 (17200) P:99 I:3000 C:    332 Min:     38 Act:  665 Avg:  107 Max:     665
  4666  T: 5 (17201) P:99 I:3500 C:    284 Min:     38 Act:  532 Avg:   80 Max:     532
  4667  T: 6 (17202) P:99 I:4000 C:    248 Min:     92 Act:  603 Avg:  142 Max:     603
  4668  T: 7 (17203) P:99 I:4500 C:    220 Min:     37 Act:  466 Avg:   63 Max:     466
  4669  ====== cyclictest STRESS_P8 end: success ======
  4674  Time: 2.962
  4675  ====== kill hackbench: success ======
  4679  [contest] finished /musl/cyclictest_testcode.sh: exit 0
  4681  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  4713  ====== cyclictest STRESS_P8 begin ======
  4714  WARN: stat /dev/cpu_dma_latency failed: No such file or directory
  4715  WARN: High resolution timers not available
  4716  T: 0 (17627) P:99 I:1000 C:   1000 Min:     37 Act:   72 Avg:   74 Max:     195
  4717  T: 1 (17628) P:99 I:1500 C:    666 Min:     40 Act:  504 Avg:   95 Max:     504
  4718  T: 2 (17629) P:99 I:2000 C:    499 Min:     37 Act:  430 Avg:   89 Max:     430
  4719  T: 3 (17630) P:99 I:2500 C:    399 Min:     38 Act:  548 Avg:   86 Max:     548
  4720  T: 4 (17631) P:99 I:3000 C:    332 Min:     76 Act:  574 Avg:  139 Max:     574
  4721  T: 5 (17632) P:99 I:3500 C:    284 Min:     38 Act:  476 Avg:   64 Max:     476
  4722  T: 6 (17633) P:99 I:4000 C:    248 Min:     38 Act:  665 Avg:  127 Max:     665
  4723  T: 7 (17634) P:99 I:4500 C:    220 Min:     38 Act:  526 Avg:   85 Max:     526
  4724  ====== cyclictest STRESS_P8 end: success ======
  4729  Time: 2.974
  4730  ====== kill hackbench: success ======
  4735  [contest] finished /glibc/cyclictest_testcode.sh: exit 0
  4737  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  4786  [contest] finished /musl/lmbench_testcode.sh: exit 0
  4788  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
  4838  [contest] finished /glibc/lmbench_testcode.sh: exit 0
  4840  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
 26502  RUN LTP CASE futex_waitv02
 26503  tst_test.c:913: TCONF: The test requires kernel 5.16 or newer
 26504  FAIL LTP CASE futex_waitv02 : 32
 39805  [contest] finished /musl/ltp_testcode.sh: timeout
 39807  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
 59748  RUN LTP CASE futex_waitv02
 59749  tst_test.c:913: TCONF: The test requires kernel 5.16 or newer
 59750  FAIL LTP CASE futex_waitv02 : 32
 68070  [contest] finished /glibc/ltp_testcode.sh: timeout
 68072  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
 68089  [contest] finished /musl/unixbench_testcode.sh: timeout
 68091  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
 68109  [contest] finished /glibc/unixbench_testcode.sh: timeout
 68110  [contest] finished all 24 scripts
```

## LA 原序串口

2026-12-22T22:50:18,959541413+08:00 至 2026-12-22T23:32:48,696127845+08:00，host_rc=0。

原日志 `la-official.log` 的 SHA-256 为 `570a411b0f0a94fd23aef586e7b4f752f618ef5ddbab6d28d31433e664e06a55`。

```text
     1  [boot] rust_main hart=0 dtb=0x100000
     2  [boot] arch=loongarch64
     3  [boot] bss/data ok
     6  [boot] ready
     7  [la-disk] virtio-blk-pci readonly=false sectors=8388608
     8  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
    10  [contest] discovered 24 scripts
    13  [c-suite] launch pid=2 parent=1 path=/musl/busybox
   197  [la-process] supervisor reaped=2 status=0x0
   199  [contest] finished /musl/basic_testcode.sh: exit 0
   389  [contest] finished /glibc/basic_testcode.sh: exit 0
   417  [boot] rust_main hart=0 dtb=0x100000
   418  [boot] arch=loongarch64
   419  [boot] bss/data ok
   422  [boot] ready
   423  [la-disk] virtio-blk-pci readonly=false sectors=8388608
   424  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   689  [contest] finished /musl/busybox_testcode.sh: exit 0
   717  [boot] rust_main hart=0 dtb=0x100000
   718  [boot] arch=loongarch64
   719  [boot] bss/data ok
   722  [boot] ready
   723  [la-disk] virtio-blk-pci readonly=false sectors=8388608
   724  [ext4] offset=0 block_size=4096 inode_size=256 descriptor_size=64 blocks=1048576
   989  [contest] finished /glibc/busybox_testcode.sh: exit 0
  1006  [contest] finished /musl/lua_testcode.sh: exit 0
  1024  [contest] finished /glibc/lua_testcode.sh: exit 0
  1688  [contest] finished /musl/libctest_testcode.sh: exit 0
  3009  [contest] finished /glibc/libctest_testcode.sh: exit 0
  3414  [contest] finished /musl/iozone_testcode.sh: exit 0
  3820  [contest] finished /glibc/iozone_testcode.sh: exit 0
  3956  [contest] finished /musl/iperf_testcode.sh: exit 0
  4091  [contest] finished /glibc/iperf_testcode.sh: exit 0
  4180  [contest] finished /musl/libcbench_testcode.sh: exit 0
  4270  [contest] finished /glibc/libcbench_testcode.sh: exit 0
  4342  [contest] finished /musl/netperf_testcode.sh: exit 0
  4415  [contest] finished /glibc/netperf_testcode.sh: exit 0
  4445  ====== cyclictest STRESS_P8 begin ======
  4446  WARN: stat /dev/cpu_dma_latency failed: No such file or directory
  4447  WARN: High resolution timers not available
  4448  T: 0 ( 7238) P:99 I:1000 C:   1000 Min:     74 Act:  196 Avg:  206 Max:     972
  4449  T: 1 ( 7239) P:99 I:1500 C:    666 Min:     86 Act:  111 Avg:  242 Max:    1339
  4450  T: 2 ( 7240) P:99 I:2000 C:    499 Min:     83 Act:  612 Avg:  238 Max:    1866
  4451  T: 3 ( 7241) P:99 I:2500 C:    399 Min:     99 Act:  416 Avg:  265 Max:    1576
  4452  T: 4 ( 7242) P:99 I:3000 C:    332 Min:     95 Act:  431 Avg:  212 Max:     818
  4453  T: 5 ( 7243) P:99 I:3500 C:    284 Min:     95 Act:  352 Avg:  292 Max:    1502
  4454  T: 6 ( 7244) P:99 I:4000 C:    248 Min:     99 Act:  708 Avg:  251 Max:    1331
  4455  T: 7 ( 7245) P:99 I:4500 C:    220 Min:    103 Act:  243 Avg:  368 Max:    1450
  4456  ====== cyclictest STRESS_P8 end: success ======
  4580  ====== kill hackbench: success ======
  5265  Time: 10.145
  5269  [contest] finished /musl/cyclictest_testcode.sh: exit 0
  5299  ====== cyclictest STRESS_P8 begin ======
  5300  WARN: stat /dev/cpu_dma_latency failed: No such file or directory
  5301  WARN: High resolution timers not available
  5302  T: 0 ( 7669) P:99 I:1000 C:   1000 Min:     77 Act:  411 Avg:  246 Max:     684
  5303  T: 1 ( 7670) P:99 I:1500 C:    666 Min:     99 Act:  257 Avg:  258 Max:     705
  5304  T: 2 ( 7671) P:99 I:2000 C:    499 Min:     83 Act:  513 Avg:  285 Max:     664
  5305  T: 3 ( 7672) P:99 I:2500 C:    399 Min:     99 Act:  103 Avg:  284 Max:     765
  5306  T: 4 ( 7673) P:99 I:3000 C:    331 Min:     95 Act:  112 Avg:  266 Max:     794
  5307  T: 5 ( 7674) P:99 I:3500 C:    283 Min:    104 Act:  471 Avg:  317 Max:     826
  5308  T: 6 ( 7675) P:99 I:4000 C:    248 Min:    100 Act:  349 Avg:  370 Max:    1089
  5309  T: 7 ( 7676) P:99 I:4500 C:    220 Min:    105 Act:  111 Avg:  293 Max:     803
  5310  ====== cyclictest STRESS_P8 end: success ======
  5425  ====== kill hackbench: success ======
  6119  Time: 14.576
  6123  [contest] finished /glibc/cyclictest_testcode.sh: exit 0
  6175  [contest] finished /musl/lmbench_testcode.sh: exit 0
  6228  [contest] finished /glibc/lmbench_testcode.sh: exit 0
 30026  RUN LTP CASE futex_waitv02
 30027  tst_memutils.c:152: TINFO: oom_score_adj does not exist, skipping the adjustment
 30028  tst_test.c:1733: TINFO: LTP version: 20240524
 30029  tst_test.c:1617: TINFO: Timeout per run is 0h 00m 30s
 30030  tst_memutils.c:152: TINFO: oom_score_adj does not exist, skipping the adjustment
 30031  futex_waitv02.c:34: TINFO: Testing variant: syscall with old kernel spec
 30032  tst_buffers.c:57: TINFO: Test is using guarded buffers
 30033  futex_waitv02.c:84: TPASS: futex_waitv returned correctly
 30035  Summary:
 30036  passed   1
 30037  failed   0
 30038  broken   0
 30039  skipped  0
 30040  warnings 0
 30041  FAIL LTP CASE futex_waitv02 : 0
 43226  [contest] finished /musl/ltp_testcode.sh: timeout
 62895  RUN LTP CASE futex_waitv02
 62896  tst_memutils.c:152: TINFO: oom_score_adj does not exist, skipping the adjustment
 62897  tst_test.c:1733: TINFO: LTP version: 20240524
 62898  tst_test.c:1617: TINFO: Timeout per run is 0h 00m 30s
 62899  tst_memutils.c:152: TINFO: oom_score_adj does not exist, skipping the adjustment
 62900  futex_waitv02.c:34: TINFO: Testing variant: syscall with old kernel spec
 62901  tst_buffers.c:57: TINFO: Test is using guarded buffers
 62902  futex_waitv02.c:84: TPASS: futex_waitv returned correctly
 62904  Summary:
 62905  passed   1
 62906  failed   0
 62907  broken   0
 62908  skipped  0
 62909  warnings 0
 62910  FAIL LTP CASE futex_waitv02 : 0
 69967  [contest] finished /glibc/ltp_testcode.sh: timeout
 69985  [contest] finished /musl/unixbench_testcode.sh: timeout
 70004  [contest] finished /glibc/unixbench_testcode.sh: timeout
 70005  [contest] finished all 24 scripts
 70006  qemu-system-loongarch64: warning: icount sleep disabled and no active timers
```

## LA64 前序诊断

2026-12-22，`5d28483a` 叠加 #135，`la-resume.log`，只读盘。原始 ELF SHA-256 为 `c0c891723df09ed189420bad9304d79250ee97f6e6b04ad98b9776f7454635bb`。

```text
 30088  RUN LTP CASE futex_waitv02
 30089  tst_memutils.c:152: TINFO: oom_score_adj does not exist, skipping the adjustment
 30090  tst_test.c:1733: TINFO: LTP version: 20240524
 30091  tst_test.c:1617: TINFO: Timeout per run is 0h 00m 30s
 30092  tst_memutils.c:152: TINFO: oom_score_adj does not exist, skipping the adjustment
 30093  futex_waitv02.c:34: TINFO: Testing variant: syscall with old kernel spec
 30094  tst_buffers.c:57: TINFO: Test is using guarded buffers
 30095  futex2test.h:42: TCONF: syscall(449) __NR_futex_waitv not supported on your arch
 30097  Summary:
 30098  passed   0
 30099  failed   0
 30100  broken   0
 30101  skipped  1
 30102  warnings 0
 30103  FAIL LTP CASE futex_waitv02 : 32
 64911  RUN LTP CASE futex_waitv02
 64912  tst_memutils.c:152: TINFO: oom_score_adj does not exist, skipping the adjustment
 64913  tst_test.c:1733: TINFO: LTP version: 20240524
 64914  tst_test.c:1617: TINFO: Timeout per run is 0h 00m 30s
 64915  tst_memutils.c:152: TINFO: oom_score_adj does not exist, skipping the adjustment
 64916  futex_waitv02.c:34: TINFO: Testing variant: syscall with old kernel spec
 64917  tst_buffers.c:57: TINFO: Test is using guarded buffers
 64918  futex2test.h:42: TCONF: syscall(449) __NR_futex_waitv not supported on your arch
 64920  [la-firstcase] user fault ecode=1 pc=0x35070f8 badv=0x6efff0
 64921  [la-signal] wait4 parent=118408 reaped=118409 status=0xb
 64922  tst_test.c:1677: TBROK: Test killed by SIGSEGV!
 64924  Summary:
 64925  passed   0
 64926  failed   0
 64927  broken   1
 64928  skipped  1
 64929  warnings 0
 64930  FAIL LTP CASE futex_waitv02 : 34
```

## 2026-12-23 宿主复查

按 rt_window、linux_waitv、suite_root、rtc 的顺序执行，命令见正文附录 A.2。

```text
running 4 tests
test tests::continuous_and_fragmented_fifo_leave_ordinary_turns ... ok
test tests::long_runnable_or_blocked_intervals_do_not_accumulate_debt ... ok
test tests::dispatch_guard_preserves_competing_deadlines_and_budget ... ok
test tests::idle_time_does_not_throttle_a_new_wakeup ... ok

test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s


running 3 tests
test tests::descriptor_validation_precedes_word_resolution ... ok
test tests::preserves_index_and_private_flag_and_rejects_mismatch ... ok
test tests::vector_bounds_and_clocks ... ok

test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

warning: constant `WARM_STACKS` is never used
 --> os/src/mm/suite_root.rs:7:18
  |
7 | pub(crate) const WARM_STACKS: usize = 16;
  |                  ^^^^^^^^^^^
  |
  = note: `#[warn(dead_code)]` on by default

warning: 1 warning emitted


running 3 tests
test tests::collisions_or_invalid_supervisor_subtrees_leave_scratch_untouched ... ok
test tests::preserves_user_subtrees_and_does_not_alias_low_devices_or_contexts ... ok
test tests::stack_slots_stop_before_device_window_even_on_large_machines ... ok

test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s


running 6 tests
test tests::a_torn_new_year_sample_retries_all_registers ... ok
test tests::calendar_and_epoch_agree_on_the_utc_leap_day_and_new_year ... ok
test tests::corrupt_calendar_words_are_rejected ... ok
test tests::timestamps_clamp_skew_and_keep_whole_seconds_on_failure ... ok
test tests::invalid_frequency_or_a_stopped_clock_cannot_block_boot ... ok
test tests::calibrates_on_a_real_edge_across_both_counter_wraps ... ok

test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s
```

## 复算总报告表 6-4

以下脚本直接读取本文的原始行号与线程值。在仓库根目录执行，无需 Rust 或测试盘。四组顺序与总报告相同。每组必须恰好包含线程 0 至 7，且每个线程都有正样本。任意一行缺失都会中止，避免把不完整的平均值用于比较。

```bash
python3 - <<'PY'
from pathlib import Path
import re

text = Path("docs/a-platform-evidence.md").read_text(encoding="utf-8")
row = re.compile(r"^\s*(\d+)\s+T:\s*(\d+).*?C:\s*(\d+).*?Max:\s*(\d+)\s*$")
data = [tuple(map(int, m.groups())) for line in text.splitlines()
        if (m := row.match(line))]
for name, start in [("RV64 musl", 4661), ("RV64 glibc", 4716),
                    ("LA64 musl", 4448), ("LA64 glibc", 5302)]:
    group = sorted(r for r in data if start <= r[0] < start + 8)
    if [(r[0], r[1]) for r in group] != [(start + i, i) for i in range(8)]:
        raise SystemExit(f"{name}: incomplete thread set")
    if min(r[2] for r in group) <= 0:
        raise SystemExit(f"{name}: empty sample")
    peaks = [r[3] for r in group]
    print(name, sum(r[2] for r in group), f"{sum(peaks)/8:.3f}", max(peaks))
PY
```

| 组别 | C 合计 | 线程 Max 均值（µs） | 全组最高 Max（µs） |
| --- | ---: | ---: | ---: |
| RV64 musl | 3648 | 497.875 | 665 |
| RV64 glibc | 3648 | 489.750 | 665 |
| LA64 musl | 3648 | 1356.750 | 1866 |
| LA64 glibc | 3646 | 791.250 | 1089 |

这里复算的是保存的日志，不能据此判断新提交的调度表现。线程周期并不相同，样本合计也不是平均值的分母。
