.DEFAULT_GOAL := all
TARGET := riscv64gc-unknown-none-elf
LA_TARGET := loongarch64-unknown-none
TARGET_DIR := $(CURDIR)/target
RV_TARGET_DIR ?= $(TARGET_DIR)
RV_KERNEL ?= kernel-rv
LA_TARGET_DIR ?= $(TARGET_DIR)/la
LA_KERNEL ?= kernel-la
FIRSTCASE_KERNEL := $(CURDIR)/build/kernels/disk-firstcase.elf
RV_BATCH_KERNEL := $(CURDIR)/build/kernels/rv-two-cases.elf
DISK_KERNEL := $(CURDIR)/build/kernels/disk-readonly.elf
LA_DISK_KERNEL := $(CURDIR)/build/kernels/la-disk-readonly.elf
# Inherited flags must not replace the checked-in per-package linker scripts.
# Non-recursive recipes do not inherit Make's jobserver descriptors.
CARGO := env -u MAKEFLAGS -u MFLAGS -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS -u CARGO_BUILD_RUSTFLAGS -u CARGO_TARGET_RISCV64GC_UNKNOWN_NONE_ELF_RUSTFLAGS -u CARGO_TARGET_LOONGARCH64_UNKNOWN_NONE_RUSTFLAGS cargo
CH5_INIT_APP := forkexec
SMOKE_PROFILE := ch5-forkexec
FEATURES ?=
# The contest source filter removes hidden Cargo files. Restore those files
# without changing which kernel a plain make all publishes.
NAILONG_BUILD_PROFILE ?= official
JUDGE_CHECKOUT := $(if $(wildcard .gitignore),,$(wildcard tools/judge-cargo-files.json))
ifneq ($(JUDGE_CHECKOUT),)
# rustup checks development components before Cargo can honor --offline.
# Only the filtered judge checkout may reuse an equivalent local installation.
ifeq ($(strip $(RUSTUP_TOOLCHAIN)),)
JUDGE_LOCAL_RUST := $(shell sh scripts/judge_local_rust.sh $(TARGET) $(LA_TARGET))
ifneq ($(JUDGE_LOCAL_RUST),)
export RUSTUP_TOOLCHAIN := $(JUDGE_LOCAL_RUST)
$(info judge: using installed Rust toolchain $(JUDGE_LOCAL_RUST))
endif
endif
.PHONY: restore-judge-cargo
restore-judge-cargo:
	python3 scripts/restore_judge_cargo.py
endif
TIMEOUT ?= 15
LOG ?= build/boot.log
LA_LOG ?= build/boot-la.log
GDB ?= gdb-multiarch
CH5_ENV = CH5_INIT_APP="$(CH5_INIT_APP)" CH5_APP_DIR="$(TARGET_DIR)/$(TARGET)/release"

.PHONY: all apps build build-la run run-la smoke smoke-la smoke-la-platform smoke-ch5-tests smoke-b smoke-firstcase smoke-disk check test test-elf fmt lint lint-la validate demo debug debug-la gdb gdb-la env clean
# These workflows replace the RV image or change its user profile. Keep mixed
# goals sequential within one invocation; plain make -j all remains parallel.
ifneq ($(filter smoke-ch5-tests smoke-b smoke-firstcase smoke-disk smoke-la-disk smoke-rv-two-cases smoke-disk-kernels smoke-week2 validate demo,$(MAKECMDGOALS))$(filter historical-disk,$(NAILONG_BUILD_PROFILE)),)
.NOTPARALLEL:
endif

ifeq ($(NAILONG_BUILD_PROFILE),official)
.PHONY: official-rv official-la official-build-dir
# A standalone submission builds two independent kernels. Respect an explicit
# job limit (including -j1) and leave multi-goal workflows in the parent make.
ifeq ($(strip $(filter-out all,$(MAKECMDGOALS))),)
all:
	$(MAKE) $(if $(filter -j% --jobserver%,$(MAKEFLAGS)),,-j2) official-rv official-la
else
all: official-rv official-la
endif
official-rv official-la: export CARGO_PROFILE_RELEASE_DEBUG ?= 0
# Cargo stages each target directory next to its final path on a fresh checkout.
official-rv official-la: | official-build-dir
official-build-dir:
	mkdir -p "$(TARGET_DIR)"
ifneq ($(JUDGE_CHECKOUT),)
official-rv official-la: | restore-judge-cargo
endif
official-rv:
	$(MAKE) build JUDGE_CHECKOUT= FEATURES=official,ltp-job-groups RV_TARGET_DIR="$(TARGET_DIR)/official-rv" RV_KERNEL="$(RV_KERNEL)"
official-la:
	$(MAKE) build-la JUDGE_CHECKOUT= FEATURES=official,ltp-job-groups,la-nx-refill LA_TARGET_DIR="$(TARGET_DIR)/official-la" LA_KERNEL="$(LA_KERNEL)"
# Separate diagnostic artifacts. Never overwrite the two submission images.
.PHONY: ltp-long-waits
ltp-long-waits: export CARGO_PROFILE_RELEASE_DEBUG ?= 0
ltp-long-waits: | official-build-dir
ifneq ($(JUDGE_CHECKOUT),)
ltp-long-waits: | restore-judge-cargo
endif
ltp-long-waits:
	$(MAKE) build JUDGE_CHECKOUT= FEATURES=ltp-long-waits RV_TARGET_DIR="$(TARGET_DIR)/waits-rv" RV_KERNEL=build/ltp-long-waits/kernel-rv
	$(MAKE) build-la JUDGE_CHECKOUT= FEATURES=ltp-long-waits,la-nx-refill LA_TARGET_DIR="$(TARGET_DIR)/waits-la" LA_KERNEL=build/ltp-long-waits/kernel-la
else ifeq ($(NAILONG_BUILD_PROFILE),historical-disk)
all: build-disk-kernels
	cp build/disk-kernels/kernel-rv build/disk-kernels/kernel-la .
else ifeq ($(NAILONG_BUILD_PROFILE),development)
all: build build-la
else
$(error NAILONG_BUILD_PROFILE must be official, development or historical-disk)
endif

apps:
	cd user && $(CARGO) build --target $(TARGET) --target-dir "$(TARGET_DIR)" --release --locked --offline

build: apps
	rv_target_dir=$$(realpath -ms -- "$(RV_TARGET_DIR)") && cd os && \
		$(CH5_ENV) $(CARGO) build --target $(TARGET) --target-dir "$$rv_target_dir" --release --locked --offline $(if $(FEATURES),--features $(FEATURES))
	mkdir -p "$$(dirname -- "$(RV_KERNEL)")"
	cp "$(RV_TARGET_DIR)/$(TARGET)/release/os" "$(RV_KERNEL)"

# Default LA boot image. Keep the disk-firstcase variant in its own target directory.
build-la:
	mkdir -p "$(LA_TARGET_DIR)"
	$(CARGO) build --target $(LA_TARGET) --target-dir "$(LA_TARGET_DIR)" --release --locked --offline $(if $(FEATURES),--features $(FEATURES))
	mkdir -p "$$(dirname -- "$(LA_KERNEL)")"
	cp "$(LA_TARGET_DIR)/$(LA_TARGET)/release/nailong-kernel" "$(LA_KERNEL)"

# Separate Cargo artifacts let both guest profiles run in one make invocation.
.PHONY: build-la-firstcase build-la-two-cases smoke-la-firstcase smoke-la-two-cases
build-la-firstcase build-la-two-cases: build-la-%:
	$(CARGO) build --target $(LA_TARGET) --target-dir "$(TARGET_DIR)/la-$*" --release --locked --offline --features la-$*

ifneq ($(JUDGE_CHECKOUT),)
apps build-la build-la-firstcase build-la-two-cases lint-la: | restore-judge-cargo
endif

smoke-la-firstcase smoke-la-two-cases: smoke-la-%: build-la-%
	KERNEL_LA="$(TARGET_DIR)/la-$*/$(LA_TARGET)/release/nailong-kernel" python3 scripts/la_firstcase.py --image "$(LA_IMAGE)" --timeout $(TIMEOUT) $(if $(filter two-cases,$*),--two-cases)

run: build
	KERNEL="$${KERNEL:-$(RV_KERNEL)}" sh scripts/qemu.sh
run-la: build-la
	KERNEL_LA="$${KERNEL_LA:-$(LA_KERNEL)}" sh scripts/qemu-la.sh
smoke: build
	KERNEL="$(RV_KERNEL)" python3 scripts/smoke.py --arch riscv64 --profile $(SMOKE_PROFILE) --timeout $(TIMEOUT) --log "$(LOG)" -- sh scripts/qemu.sh
smoke-la: build-la
	KERNEL_LA="$(LA_KERNEL)" python3 scripts/smoke.py --arch loongarch64 --timeout $(TIMEOUT) --log "$(LA_LOG)" -- sh scripts/qemu-la.sh
# This diagnostic deliberately exercises a PNX path that hangs on stock 9.2.1.
.PHONY: smoke-la-nx
smoke-la-nx:
	$(MAKE) build-la FEATURES=la-nx-hit-probe LA_TARGET_DIR="$(TARGET_DIR)/la-nx" LA_KERNEL=build/kernels/la-nx.elf
	KERNEL_LA="$(CURDIR)/build/kernels/la-nx.elf" python3 scripts/la_platform.py --nx-hit --timeout $(TIMEOUT) $(if $(LA_IMAGE),--image "$(LA_IMAGE)")

# Kernel-only control. Leave the PNX diagnostic above unchanged.
.PHONY: smoke-la-nx-guard
smoke-la-nx-guard:
	$(MAKE) build-la FEATURES=la-nx-hit-probe,la-nx-guard LA_TARGET_DIR="$(TARGET_DIR)/la-guard" LA_KERNEL=build/kernels/la-guard.elf
	KERNEL_LA="$(CURDIR)/build/kernels/la-guard.elf" python3 scripts/la_platform.py --nx-guard --timeout $(TIMEOUT) $(if $(LA_IMAGE),--image "$(LA_IMAGE)")

smoke-la-platform:
	$(MAKE) build-la FEATURES=la-platform LA_TARGET_DIR="$(TARGET_DIR)/la-platform" LA_KERNEL=build/kernels/la-platform.elf
	KERNEL_LA="$(CURDIR)/build/kernels/la-platform.elf" python3 scripts/la_platform.py --timeout $(TIMEOUT) $(if $(LA_IMAGE),--image "$(LA_IMAGE)")

.PHONY: build-net smoke-net smoke-net-peer
build-net:
	$(MAKE) build FEATURES=net-platform RV_TARGET_DIR="$(TARGET_DIR)/rv-net" RV_KERNEL=build/kernels/rv-net.elf
	$(MAKE) build-la FEATURES=net-platform LA_TARGET_DIR="$(TARGET_DIR)/la-net" LA_KERNEL=build/kernels/la-net.elf

smoke-net: build-net
	KERNEL=build/kernels/rv-net.elf python3 scripts/net_platform.py --arch riscv64 --timeout $(TIMEOUT)
	KERNEL_LA=build/kernels/la-net.elf python3 scripts/net_platform.py --arch loongarch64 --timeout $(TIMEOUT)

smoke-net-peer: build-net
	KERNEL=build/kernels/rv-net.elf KERNEL_LA=build/kernels/la-net.elf python3 scripts/net_peer.py --timeout $(TIMEOUT)
smoke-ch5-tests:
	$(MAKE) smoke CH5_INIT_APP=usertests SMOKE_PROFILE=ch5-usertests \
		RV_TARGET_DIR="$(TARGET_DIR)/ch5-usertests" RV_KERNEL=build/kernels/ch5-usertests.elf \
		LOG=build/ch5-usertests.log FEATURES=
smoke-b:
	$(MAKE) smoke CH5_INIT_APP=b_user_tests SMOKE_PROFILE=b-user \
		RV_TARGET_DIR="$(TARGET_DIR)/b-user" RV_KERNEL=build/kernels/b-user.elf \
		LOG=build/b-user.log FEATURES=
smoke-firstcase:
	@test -n "$(SD_IMAGE)" || (echo 'Set SD_IMAGE to the pre-20250615 sdcard-rv.img path' >&2; exit 1)
	$(MAKE) build FEATURES=disk-firstcase CH5_INIT_APP=forkexec \
		RV_TARGET_DIR="$(TARGET_DIR)/disk-firstcase" RV_KERNEL="$(FIRSTCASE_KERNEL)"
	KERNEL="$(FIRSTCASE_KERNEL)" python3 scripts/firstcase.py --image "$(SD_IMAGE)" --timeout 30
smoke-disk:
	$(MAKE) build FEATURES=disk-readonly CH5_INIT_APP=forkexec \
		RV_TARGET_DIR="$(TARGET_DIR)/disk-readonly" RV_KERNEL="$(DISK_KERNEL)"
	KERNEL="$(DISK_KERNEL)" python3 scripts/disk_smoke.py --image "$(SD_IMAGE)" --output "$(or $(DISK_OUTPUT),build/disk-readonly)" --timeout $(TIMEOUT)
.PHONY: smoke-la-disk
smoke-la-disk:
	$(MAKE) build-la FEATURES=la-disk LA_TARGET_DIR="$(TARGET_DIR)/la-disk-readonly" LA_KERNEL="$(LA_DISK_KERNEL)"
	KERNEL_LA="$(LA_DISK_KERNEL)" python3 scripts/la_disk_smoke.py --image "$(LA_IMAGE)" --timeout $(TIMEOUT)
.PHONY: build-rv-two-cases smoke-rv-two-cases build-disk-kernels smoke-disk-kernels smoke-week2
build-rv-two-cases:
	$(MAKE) build FEATURES=disk-two-cases CH5_INIT_APP=forkexec \
		RV_TARGET_DIR="$(TARGET_DIR)/disk-two-cases" RV_KERNEL="$(RV_BATCH_KERNEL)"
smoke-rv-two-cases: build-rv-two-cases
	KERNEL="$(RV_BATCH_KERNEL)" python3 scripts/firstcase.py --two-cases --image "$(SD_IMAGE)" --timeout $(TIMEOUT)
build-disk-kernels: build-rv-two-cases build-la-two-cases
	mkdir -p build/disk-kernels
	cp "$(RV_BATCH_KERNEL)" build/disk-kernels/kernel-rv
	cp "$(TARGET_DIR)/la-two-cases/$(LA_TARGET)/release/nailong-kernel" build/disk-kernels/kernel-la
smoke-disk-kernels: build-disk-kernels
	KERNEL=build/disk-kernels/kernel-rv python3 scripts/firstcase.py --two-cases --image "$(SD_IMAGE)" --timeout $(TIMEOUT)
	KERNEL_LA=build/disk-kernels/kernel-la python3 scripts/la_firstcase.py --two-cases --image "$(LA_IMAGE)" --timeout $(TIMEOUT)
smoke-week2: smoke-disk smoke-la-disk smoke-disk-kernels smoke-la-platform smoke smoke-la
test-elf:
	mkdir -p build
	rustc --edition=2024 --test kernel/src/la_user_elf.rs -o build/linux-elf-tests
	build/linux-elf-tests
	rustc --edition=2024 --test os/src/sha256.rs -o build/sha256-tests
	build/sha256-tests
.PHONY: test-la-dispatch-timer test-platform-waits
test-la-dispatch-timer:
	mkdir -p build
	rustc --edition=2024 --test tests/la_dispatch_timer_host.rs -o build/la-dispatch-timer-tests
	build/la-dispatch-timer-tests

# Run both probes against one build of the official kernels. Cross GCC is
# required only for this guest regression, never for make all or make test.
test-platform-waits: test-la-dispatch-timer
	$(MAKE) all NAILONG_BUILD_PROFILE=official RV_KERNEL=build/waits-rv LA_KERNEL=build/waits-la
	KERNEL="$(CURDIR)/build/waits-rv" sh scripts/test-rv-waits.sh
	KERNEL_LA="$(CURDIR)/build/waits-la" sh scripts/test-la-waits.sh

test: test-elf test-la-dispatch-timer
	rustc --edition=2024 --test --cfg 'feature="la-firstcase"' --cfg 'feature="la-suite"' tests/la_mm_host.rs -o build/la-mm-tests
	build/la-mm-tests
	rustc --edition=2024 --test kernel/src/la_signals.rs -o build/la-signals-tests
	build/la-signals-tests
	rustc --edition=2024 --test kernel/src/la_suite_turns.rs -o build/la-turns-tests
	build/la-turns-tests
	rustc --edition=2024 --test common/rt_window.rs -o build/rt-window-tests
	build/rt-window-tests
	rustc --edition=2024 --test common/user_copy.rs -o build/user-copy-tests
	build/user-copy-tests
	rustc --edition=2024 --test os/src/mm/suite_root.rs -o build/rv-suite-root-tests
	build/rv-suite-root-tests
	rustc --edition=2024 --test os/src/sbi_alarm.rs -o build/rv-sbi-alarm-tests
	build/rv-sbi-alarm-tests
	rustc --edition=2024 --test kernel/src/la_suite_parked.rs -o build/la-parked-tests
	build/la-parked-tests
	rustc --edition=2024 --test kernel/src/la_high_ram.rs -o build/la-high-ram-tests
	build/la-high-ram-tests
	rustc --edition=2024 --test kernel/src/la_root_cache.rs -o build/la-root-cache-tests
	build/la-root-cache-tests
	rustc --edition=2024 --test kernel/src/la_fork_layout.rs -o build/la-fork-layout-tests
	build/la-fork-layout-tests
	rustc --edition=2024 --test common/klog.rs -o build/kernel-log-tests
	build/kernel-log-tests
	rustc --edition=2024 --test kernel/src/la/nx_step.rs -o build/la-nx-step-tests
	build/la-nx-step-tests
	rustc --edition=2024 --test kernel/src/la/nx_block.rs -o build/la-nx-block-tests
	build/la-nx-block-tests
	rustc --edition=2024 --test kernel/src/la/rtc.rs -o build/la-rtc-tests
	build/la-rtc-tests
	rustc --edition=2024 --test kernel/src/la_timex.rs -o build/la-timex-tests
	build/la-timex-tests
	rustc --edition=2024 --test common/linux_accounts.rs -o build/linux-accounts-tests
	build/linux-accounts-tests
	rustc --edition=2024 --test common/linux_exec.rs -o build/linux-exec-tests
	build/linux-exec-tests
	rustc --edition=2024 --test common/linux_process_abi.rs -o build/linux-process-abi-tests
	build/linux-process-abi-tests
	rustc --edition=2024 --test tests/priority_host.rs -o build/priority-host-tests
	build/priority-host-tests
	rustc --edition=2024 --test common/linux_time_abi.rs -o build/linux-time-abi-tests
	build/linux-time-abi-tests
	rustc --edition=2024 --test common/linux_times.rs -o build/linux-times-tests
	build/linux-times-tests
	rustc --edition=2024 --test common/linux_sleep.rs -o build/linux-sleep-tests
	build/linux-sleep-tests
	rustc --edition=2024 --test tests/time_host.rs -o build/time-host-tests
	build/time-host-tests
	rustc --edition=2024 --test common/linux_vm.rs -o build/linux-vm-tests
	build/linux-vm-tests
	rustc --edition=2024 --test common/linux_waitv.rs -o build/linux-waitv-tests
	build/linux-waitv-tests
	rustc --edition=2024 --test --cfg 'feature="ltp-job-groups"' os/src/disk/suite/target_budget.rs -o build/ltp-budget-tests
	build/ltp-budget-tests
	rustc --edition=2024 --test --cfg 'feature="ltp-job-groups"' --cfg 'feature="ltp-early-stop"' os/src/disk/suite/target_budget.rs -o build/ltp-early-tests
	build/ltp-early-tests
	python3 -m unittest discover -s tests -v
fmt:
	cargo fmt --all -- --check
	cargo fmt --manifest-path os/Cargo.toml --all -- --check
	cargo fmt --manifest-path user/Cargo.toml --all -- --check
lint: apps
	cd os && $(CH5_ENV) $(CARGO) clippy --target $(TARGET) --target-dir "$(TARGET_DIR)" --release --locked --offline $(if $(FEATURES),--features $(FEATURES)) -- -D warnings
lint-la:
	$(CARGO) clippy --target $(LA_TARGET) --target-dir "$(LA_TARGET_DIR)" --release --locked --offline $(if $(FEATURES),--features $(FEATURES)) -- -D warnings
check: fmt lint lint-la test smoke smoke-la
validate:
	python3 scripts/validate.py
demo:
	python3 scripts/record_demo.py
debug: build
	KERNEL="$${KERNEL:-$(RV_KERNEL)}" sh scripts/qemu.sh -S -gdb tcp:127.0.0.1:1234
debug-la: build-la
	KERNEL_LA="$${KERNEL_LA:-$(LA_KERNEL)}" sh scripts/qemu-la.sh -S -gdb tcp:127.0.0.1:1235
gdb:
	$(GDB) "$(RV_KERNEL)" -ex 'target remote 127.0.0.1:1234' -ex 'break rust_main'
gdb-la:
	$(GDB) "$(LA_KERNEL)" -ex 'target remote 127.0.0.1:1235' -ex 'break rust_main'
env:
	rustc --version --verbose
	cargo --version
	rustup target list --installed
	python3 --version
clean:
	cargo clean --target-dir "$(TARGET_DIR)"
	rm -f kernel-rv kernel-la
	rm -rf build

.PHONY: test-user-buffer
test: test-user-buffer
test-user-buffer:
	mkdir -p build
	rustc --edition=2024 --test os/src/mm/user_buffer.rs -o build/user-buffer-tests
	build/user-buffer-tests
