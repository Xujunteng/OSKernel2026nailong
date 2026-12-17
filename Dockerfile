# Optional reproducibility material required by the regional technical plan.
# Canonical's official ECR image; fixed digest avoids mutable base tags.
ARG BASE_IMAGE=public.ecr.aws/ubuntu/ubuntu:24.04@sha256:c7961894220d8080d1cfe3e885299049fe90eed4715f78ff9a9a784e5d800359
FROM ${BASE_IMAGE}
ARG DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl make python3 git \
    qemu-system-misc=1:8.2.2+ds-0ubuntu1.18 \
    qemu-system-common=1:8.2.2+ds-0ubuntu1.18 \
    qemu-system-data=1:8.2.2+ds-0ubuntu1.18 \
    opensbi=1.7-1~24.04.1 gdb-multiarch=15.1-1ubuntu1~24.04.1 \
    && rm -rf /var/lib/apt/lists/*
ENV PATH="/root/.cargo/bin:${PATH}"
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o /tmp/rustup-init.sh \
    && sh /tmp/rustup-init.sh -y --profile minimal --default-toolchain nightly-2025-05-20 \
       --component rustfmt,clippy --target riscv64gc-unknown-none-elf,loongarch64-unknown-none \
    && rm /tmp/rustup-init.sh
WORKDIR /work
# ch5 host procedural macros require a C linker, unlike the old boot-only crate.
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev patch \
    gcc-riscv64-linux-gnu libc6-dev-riscv64-cross \
    gcc-13-loongarch64-linux-gnu=13.3.0-6ubuntu2~24.04cross1 \
    && rm -rf /var/lib/apt/lists/*
ENV LA_JITTER_CC=loongarch64-linux-gnu-gcc-13
# QEMU's bundled default is OpenSBI 1.3; use the explicitly pinned 1.7 package.
ENV SBI=/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin
COPY . .
ARG SOURCE_REV=unknown
LABEL org.opencontainers.image.revision=${SOURCE_REV}
CMD ["make", "check"]
