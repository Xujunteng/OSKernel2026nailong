# LoongArch clock_nanosleep

On the official runner's LoongArch suite, glibc BusyBox was observed to call syscall 115. It returned ENOSYS even though the suite already had a constant-clock timer and scheduled ordinary nanosleep. A targeted PLV3 probe now covers the ABI without changing the historical disk or its programs.

The suite supports CLOCK_REALTIME, CLOCK_MONOTONIC and CLOCK_BOOTTIME, relative and TIMER_ABSTIME. Relative waits use the constant clock. Absolute realtime waits convert an RTC deadline to the constant clock at entry; this guest does not expose a clock-setting syscall. A past deadline returns immediately. The scheduler arms its existing timer for the earliest waiting task. A caught signal delivered before the deadline returns EINTR regardless of SA_RESTART. For a relative sleep the handler observes the remaining interval copied into the active task's writable user memory. A signal withdrawn before delivery leaves the sleep pending. At expiry the sleep returns success. Absolute and uninterrupted sleeps leave the remainder pointer untouched. CPU-clock sleeps return EOPNOTSUPP.

Set up the toolchain and QEMU paths in [the development environment notes](environment.md). Run the focused test with QEMU 9.2.1 and `e2fsprogs` available.

```sh
export CARGO_NET_OFFLINE=true
python3 scripts/test-a-la-clock-sleep.py --output /tmp/nailong-la-clock-sleep
```

The probe boots a real LoongArch user process. It verifies no early wake, expired absolute deadlines, error returns, signal delivery and remainder copyout, and the QEMU exit result. [Linux v6.12 POSIX timers](https://github.com/torvalds/linux/blob/v6.12/kernel/time/posix-timers.c).
