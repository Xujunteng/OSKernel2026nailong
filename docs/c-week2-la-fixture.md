# C 第二周 LoongArch 读盘对照与首题样本

本轮验收 Ubuntu 宿主上的镜像完整性、EXT4 布局和首题原始字节。LoongArch 内核读盘、用户态执行与 2026 赛事平台成绩待各自验收。

输入为 `oscomp/testsuits-for-oskernel` 在 `pre-20250615` 发布的 `sdcard-la.img.xz`。[发行页](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615) · [附件及发布方 SHA-256](https://github.com/oscomp/testsuits-for-oskernel/releases/expanded_assets/pre-20250615) · [下载](https://github.com/oscomp/testsuits-for-oskernel/releases/download/pre-20250615/sdcard-la.img.xz)

## 宿主实测

`xz -t` 通过，压缩包 SHA-256 与发布方一致。原盘在导出前后的 SHA-256、设备号、inode、长度及修改时间一致。

| 对象 | 字节数 | SHA-256 |
| --- | ---: | --- |
| `sdcard-la.img.xz` | 293268140 | `3cbeae1095d788cd8255e4929bcc6dace96dbe4999b6eaec003ae6fe2cdba42b` |
| `sdcard-la.img` | 4294967296 | `1aa79d03cf41e2a80ae4ed43771101c1e67ec8db41c3c20b77792fe6b1b85b50` |
| `/musl/basic/write` | 60224 | `2c8f2f4ec7c5e0d8a9889001d738d8dc745ee11e778f3b9844e3779c2c7cd846` |
| `/musl/basic_testcode.sh` | 154 | `640d684a236f2c72c5ff26bbe0a3872a508e98fb28faaa8e462edbc2813619f7` |
| LBA 2 | 512 | `6feb01e7ca7820a4db2efa1a3138d9416f55caa8174dc59522db58cbc16b71cf` |

整盘为起始偏移 0 的 EXT4，无分区表。`wipefs --no-act` 在 `0x438` 找到 EXT4 签名，`blkid` 报告文件系统覆盖完整镜像。`dumpe2fs` 报告文件系统为 `clean`，有 1048576 个 4096 字节块、256 字节 inode 和 64 字节组描述符，使用 CRC32C。完整特性及兼容性位掩码见 `tools/loongarch-firstcase-fixture.json`。`debugfs stat` 确认两条路径均为普通文件，inode 记录的长度与导出文件一致。

## `write` 的 ELF 内容

样本为小端 ELF64，`e_machine=258`（LoongArch），`ET_DYN`（PIE），入口 `0x1000`，ELF flags 为 `0x43`（`DOUBLE-FLOAT, OBJ-v1`）。`PT_INTERP` 声明 `/lib64/ld-linux-loongarch-lp64d.so.1`。

| LOAD | 文件偏移 | 虚拟地址 | 物理地址 | `p_filesz` | `p_memsz` | 权限 | `p_align` |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | `0x0` | `0x0` | `0x0` | `0x2800` | `0x2800` | `RWE` | `0x4000` |

动态表无 `DT_NEEDED`，有 `DT_RELA=0x0`、`DT_RELASZ=0` 和 `DT_RELAENT=24`。`readelf -r` 与 `readelf -D -r` 均报告无重定位条目。动态符号表包含一个空项和三个本地段符号 `.text`、`.rodata.str1.8`、`.data`。

## 复跑

在 Ubuntu 的仓库根目录使用 Bash。实测工具为 XZ Utils 5.4.5、file 5.45、util-linux 2.39.3、e2fsprogs 1.47.0 和 GNU Binutils 2.42。下载及解压产物保存在 `$HOME/images/pre-20250615/`。每次导出使用 `build/c-la-fixture/` 下的新目录。

```bash
set -euo pipefail
export LC_ALL=C
image_dir="$HOME/images/pre-20250615"
archive="$image_dir/sdcard-la.img.xz"
image="$image_dir/sdcard-la.img"
asset='https://github.com/oscomp/testsuits-for-oskernel/releases/download/pre-20250615/sdcard-la.img.xz'
archive_sha=3cbeae1095d788cd8255e4929bcc6dace96dbe4999b6eaec003ae6fe2cdba42b
mkdir -p "$image_dir" build/c-la-fixture

if [ ! -e "$archive" ]; then
    curl --fail --location --retry 3 --continue-at - --output "$archive.part" "$asset"
    printf '%s  %s\n' "$archive_sha" "$archive.part" | sha256sum -c -
    mv -- "$archive.part" "$archive"
fi
printf '%s  %s\n' "$archive_sha" "$archive" | sha256sum -c -
xz -t -- "$archive"
if [ ! -e "$image" ]; then
    xz -dk -- "$archive"
fi

out=$(mktemp -d "$PWD/build/c-la-fixture/repro.XXXXXXXX")
(
    cd "$out"
    file "$image" | tee image.file.txt
    blkid -p -o export "$image" | tee image.blkid.txt
    wipefs --no-act "$image" | tee image.wipefs.txt
    dumpe2fs -h "$image" > image.dumpe2fs.txt 2>&1
    debugfs -R 'stat /musl/basic/write' "$image" > write.debugfs.txt 2>&1
    debugfs -R 'stat /musl/basic_testcode.sh' "$image" > script.debugfs.txt 2>&1
    debugfs -R 'dump /musl/basic/write write' "$image"
    debugfs -R 'dump /musl/basic_testcode.sh basic_testcode.sh' "$image"
    dd if="$image" of=lba2.bin bs=512 skip=2 count=1 status=none

    file write | tee write.file.txt
    readelf -h -l -d write | tee write.readelf.txt
    readelf -W -r --dyn-syms write > write.dynamic-details.txt
    readelf -W -D -r write > write.dynamic-relocs.txt
    wc -c write | tee write.bytes.txt
    sha256sum write | tee SHA256SUMS
    wc -c "$archive" "$image" write basic_testcode.sh lba2.bin | tee lengths.txt
    sha256sum "$archive" "$image" write basic_testcode.sh lba2.bin | tee checksums.txt
)
printf '复跑产物目录 %s\n' "$out"
```

逐项用 `tools/loongarch-firstcase-fixture.json` 核对长度、SHA-256 和 ELF 字段。`debugfs` 默认只读，导出时无需挂载镜像或执行盘内文件。`lba2.bin` 从偏移 `2 × 512 = 1024` 读取 512 字节。后续内核验收可将串口还原的扇区文件与它用 `cmp` 逐字节比对。

## B 的本地样本包

首轮样本包位于 `build/c-la-fixture/c-la-write-sample.tar.gz`。包内包含原始 `write`、来源、长度、SHA-256、`file` 和 `readelf` 输出。复跑后可在同一 Bash 会话执行以下命令生成副本。

```bash
(
    cd "$out"
    printf '%s\n' "$asset" /musl/basic/write > write.source.txt
    tar -czf c-la-write-sample.tar.gz write write.source.txt SHA256SUMS \
        write.bytes.txt write.file.txt write.readelf.txt write.dynamic-details.txt
)
```

收件人解包后可在包内目录运行 `sha256sum -c SHA256SUMS`，并用 `wc -c write` 核对 `write.bytes.txt`。镜像、样本和工具输出保存在本机。
