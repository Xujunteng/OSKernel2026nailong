.DEFAULT_GOAL := all
TARGET := riscv64gc-unknown-none-elf
LA_TARGET := loongarch64-unknown-none
TARGET_DIR := $(CURDIR)/target
# Inherited flags must not replace the checked-in per-package linker scripts.
CARGO := env -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS -u CARGO_BUILD_RUSTFLAGS -u CARGO_TARGET_RISCV64GC_UNKNOWN_NONE_ELF_RUSTFLAGS -u CARGO_TARGET_LOONGARCH64_UNKNOWN_NONE_RUSTFLAGS cargo
CH5_INIT_APP := forkexec
SMOKE_PROFILE := ch5-forkexec
FEATURES ?=
TIMEOUT ?= 15
LOG ?= build/boot.log
LA_LOG ?= build/boot-la.log
GDB ?= gdb-multiarch
CH5_ENV = CH5_INIT_APP="$(CH5_INIT_APP)" CH5_APP_DIR="$(TARGET_DIR)/$(TARGET)/release"

.PHONY: all apps build build-la run run-la smoke smoke-la smoke-ch5-tests smoke-b smoke-firstcase smoke-disk check test test-elf fmt lint lint-la validate demo debug debug-la gdb gdb-la env clean
# These workflows replace the RV image or change its user profile. Keep mixed
# goals sequential within one invocation; plain make -j all remains parallel.
ifneq ($(filter smoke-ch5-tests smoke-b smoke-firstcase smoke-disk validate demo,$(MAKECMDGOALS)),)
.NOTPARALLEL:
endif
all: build build-la

apps:
	cd user && $(CARGO) build --target $(TARGET) --target-dir "$(TARGET_DIR)" --release --locked --offline

build: apps
	cd os && $(CH5_ENV) $(CARGO) build --target $(TARGET) --target-dir "$(TARGET_DIR)" --release --locked --offline $(if $(FEATURES),--features $(FEATURES))
	cp "$(TARGET_DIR)/$(TARGET)/release/os" kernel-rv

# LA remains a boot-only platform probe; full ch5 userspace is not ported yet.
build-la:
	$(CARGO) build --target $(LA_TARGET) --target-dir "$(TARGET_DIR)" --release --locked --offline $(if $(FEATURES),--features $(FEATURES))
	cp "$(TARGET_DIR)/$(LA_TARGET)/release/nailong-kernel" kernel-la

run: build
	sh scripts/qemu.sh
run-la: build-la
	sh scripts/qemu-la.sh
smoke: build
	python3 scripts/smoke.py --arch riscv64 --profile $(SMOKE_PROFILE) --timeout $(TIMEOUT) --log $(LOG) -- sh scripts/qemu.sh
smoke-la: build-la
	python3 scripts/smoke.py --arch loongarch64 --timeout $(TIMEOUT) --log $(LA_LOG) -- sh scripts/qemu-la.sh
smoke-ch5-tests:
	$(MAKE) smoke CH5_INIT_APP=usertests SMOKE_PROFILE=ch5-usertests LOG=build/ch5-usertests.log FEATURES=
smoke-b:
	$(MAKE) smoke CH5_INIT_APP=b_user_tests SMOKE_PROFILE=b-user LOG=build/b-user.log FEATURES=
smoke-firstcase:
	@test -n "$(SD_IMAGE)" || (echo 'Set SD_IMAGE to the pre-20250615 sdcard-rv.img path' >&2; exit 1)
	$(MAKE) build FEATURES=disk-firstcase CH5_INIT_APP=forkexec
	python3 scripts/firstcase.py --image "$(SD_IMAGE)" --timeout 30
smoke-disk:
	$(MAKE) build FEATURES=disk-readonly CH5_INIT_APP=forkexec
	KERNEL="$(CURDIR)/kernel-rv" python3 scripts/disk_smoke.py --image "$(SD_IMAGE)" --output "$(or $(DISK_OUTPUT),build/disk-readonly)" --timeout $(TIMEOUT)
test-elf:
	mkdir -p build
	rustc --edition=2024 --test os/src/mm/linux_elf.rs -o build/linux-elf-tests
	build/linux-elf-tests
test: test-elf
	python3 -m unittest discover -s tests -v
fmt:
	cargo fmt --all -- --check
	cargo fmt --manifest-path os/Cargo.toml --all -- --check
	cargo fmt --manifest-path user/Cargo.toml --all -- --check
lint: apps
	cd os && $(CH5_ENV) $(CARGO) clippy --target $(TARGET) --target-dir "$(TARGET_DIR)" --release --locked --offline $(if $(FEATURES),--features $(FEATURES)) -- -D warnings
lint-la:
	$(CARGO) clippy --target $(LA_TARGET) --target-dir "$(TARGET_DIR)" --release --locked --offline $(if $(FEATURES),--features $(FEATURES)) -- -D warnings
check: fmt lint lint-la test smoke smoke-la
validate:
	python3 scripts/validate.py
demo:
	python3 scripts/record_demo.py
debug: build
	sh scripts/qemu.sh -S -gdb tcp:127.0.0.1:1234
debug-la: build-la
	sh scripts/qemu-la.sh -S -gdb tcp:127.0.0.1:1235
gdb:
	$(GDB) kernel-rv -ex 'target remote 127.0.0.1:1234' -ex 'break rust_main'
gdb-la:
	$(GDB) kernel-la -ex 'target remote 127.0.0.1:1235' -ex 'break rust_main'
env:
	rustc --version --verbose
	cargo --version
	rustup target list --installed
	python3 --version
clean:
	cargo clean --target-dir "$(TARGET_DIR)"
	rm -f kernel-rv kernel-la
	rm -rf build
