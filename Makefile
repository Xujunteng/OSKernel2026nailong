.DEFAULT_GOAL := all
TARGET := riscv64gc-unknown-none-elf
ELF := target/$(TARGET)/release/nailong-kernel
FEATURES ?=
TIMEOUT ?= 15
LOG ?= build/boot.log
GDB ?= gdb-multiarch

.PHONY: all build run clean debug gdb smoke test check env fmt lint
all: build

# Always let Cargo check its inputs; never trust a stale kernel-rv timestamp.
build:
	cargo build --target $(TARGET) --target-dir target --release --locked --offline $(if $(FEATURES),--features $(FEATURES))
	cp $(ELF) kernel-rv

run: build
	sh scripts/qemu.sh

smoke: build
	python3 scripts/smoke.py --timeout $(TIMEOUT) --log $(LOG) -- sh scripts/qemu.sh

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
	rm -f kernel-rv
	rm -rf build
