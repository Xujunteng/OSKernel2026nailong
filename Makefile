.DEFAULT_GOAL := all
TARGET := riscv64gc-unknown-none-elf
ELF := target/$(TARGET)/release/nailong-kernel
FEATURES ?=
TIMEOUT ?= 15
LOG ?= build/boot.log
GDB ?= gdb-multiarch
LA_TARGET := loongarch64-unknown-none
LA_LOG ?= build/boot-la.log
DISK_IMAGE ?= $(HOME)/images/pre-20250615/sdcard-rv.img
DISK_LOG ?= build/disk-readonly

.PHONY: all build run clean debug gdb smoke test check env fmt lint build-la run-la smoke-la debug-la gdb-la lint-la smoke-disk-sector smoke-disk
all: build

# Always let Cargo check its inputs; never trust a stale kernel-rv timestamp.
build:
	cargo build --target $(TARGET) --target-dir target --release --locked --offline $(if $(FEATURES),--features $(FEATURES))
	cp $(ELF) kernel-rv

run: build
	sh scripts/qemu.sh

smoke: build
	python3 scripts/smoke.py --arch riscv64 --timeout $(TIMEOUT) --log $(LOG) -- sh scripts/qemu.sh

smoke-disk-sector: FEATURES := disk-sector
smoke-disk-sector: build
	python3 scripts/disk_smoke.py --sector-only --image "$(DISK_IMAGE)" --output "$(DISK_LOG)-sector" --timeout $(TIMEOUT)

smoke-disk: FEATURES := disk-readonly
smoke-disk: build
	python3 scripts/disk_smoke.py --image "$(DISK_IMAGE)" --output "$(DISK_LOG)" --timeout $(TIMEOUT)

# Optional first-week probe; unified dual-architecture all is a week-two task.
build-la:
	cargo build --target $(LA_TARGET) --target-dir target --release --locked --offline $(if $(FEATURES),--features $(FEATURES))
	cp target/$(LA_TARGET)/release/nailong-kernel kernel-la

run-la: build-la
	sh scripts/qemu-la.sh

smoke-la: build-la
	python3 scripts/smoke.py --arch loongarch64 --timeout $(TIMEOUT) --log $(LA_LOG) -- sh scripts/qemu-la.sh

lint-la:
	cargo clippy --target $(LA_TARGET) --target-dir target --release --locked --offline -- -D warnings

debug-la: build-la
	sh scripts/qemu-la.sh -S -gdb tcp:127.0.0.1:1235

gdb-la:
	$(GDB) kernel-la -ex 'target remote 127.0.0.1:1235' -ex 'break rust_main'

test:
	python3 -m unittest discover -s tests -v

fmt:
	cargo fmt --all -- --check

lint:
	cargo clippy --target $(TARGET) --target-dir target --release --locked --offline -- -D warnings

check: fmt lint test smoke

debug: build
	sh scripts/qemu.sh -S -gdb tcp:127.0.0.1:1234

gdb:
	$(GDB) kernel-rv -ex 'target remote 127.0.0.1:1234' -ex 'break rust_main'

env:
	rustc --version --verbose
	cargo --version
	rustup target list --installed
	python3 --version
	@command -v qemu-system-riscv64 || test -x .tools/usr/bin/qemu-system-riscv64

clean:
	cargo clean --target-dir target
	rm -f kernel-rv kernel-la
	rm -rf build
