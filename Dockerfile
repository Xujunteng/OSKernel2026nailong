# Optional reproducibility material required by the regional technical plan.
# Not yet built locally; see docs/environment.md for the native verified path.
FROM ubuntu:24.04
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
    && sh /tmp/rustup-init.sh -y --profile minimal --default-toolchain 1.99.1 \
       --component rustfmt,clippy --target riscv64gc-unknown-none-elf,loongarch64-unknown-none \
    && rm /tmp/rustup-init.sh
WORKDIR /work
COPY . .
CMD ["make", "check"]
