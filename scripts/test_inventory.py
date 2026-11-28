#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Index the actual shell entry points and ELF files on historical EXT4 images."""
import argparse
import hashlib
import json
import re
import shlex
import subprocess
import tempfile
from pathlib import Path

GROUPS = ("basic", "busybox", "lua", "libctest", "libcbench", "cyclictest",
          "iozone", "lmbench", "iperf", "netperf", "ltp")
JUDGE_COMMIT = "d1bb3a3c4b27274e196a2648518525c1a304e339"
SAFE_PATH = re.compile(r"/[-a-zA-Z0-9_./+]+")
OWNERS = {
    "busybox": "C/B", "lua": "C/B", "libctest": "B", "libcbench": "B",
    "cyclictest": "A/B", "iozone": "C/B", "lmbench": "C/B",
    "iperf": "A/B", "netperf": "A/B", "ltp": "待按首错分派",
}
BASIC_FS = set("chdir close dup2 dup fstat getcwd getdents mkdir_ mount openat "
               "open pipe read umount unlink write".split())


def json_write(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")
    temporary.replace(path)


def verify_judge(directory):
    root = directory.resolve(strict=True)
    head = subprocess.check_output(["git", "-C", root, "rev-parse", "HEAD"], text=True).strip()
    dirty = subprocess.check_output(["git", "-C", root, "status", "--porcelain", "--untracked-files=no"])
    if head != JUDGE_COMMIT or dirty:
        raise ValueError(f"judge must be a clean checkout of {JUDGE_COMMIT}")
    return root


def judge_script(directory, name):
    return directory / "kernel" / "judge" / f"judge_{name}.py"


def score(directory, name, serial):
    import sys
    result = subprocess.run([sys.executable, str(judge_script(directory, name))],
                            input=serial, capture_output=True, check=True, timeout=30)
    return json.loads(result.stdout)


class Image:
    def __init__(self, path, arch):
        self.path = path.resolve(strict=True)
        self.arch = arch
        self.assets = {}

    def debugfs(self, flag, value):
        result = subprocess.run(
            ["debugfs", flag, str(value), str(self.path)],
            capture_output=True, check=True,
        )
        diagnostics = result.stderr.splitlines()
        if any(not line.startswith(b"debugfs ") for line in diagnostics):
            raise ValueError(result.stderr.decode(errors="replace"))
        return result.stdout

    def script(self, path):
        data = self.debugfs("-R", f"cat {path}")
        if not data:
            raise ValueError(f"empty script {path}")
        return data.decode(), {"path": path, "bytes": len(data),
                               "sha256": hashlib.sha256(data).hexdigest()}

    def files(self, path):
        listing = self.debugfs("-R", f"ls -p {path}").decode()
        entries = [line.split("/") for line in listing.splitlines() if line]
        if any(len(parts) != 8 for parts in entries):
            raise ValueError(f"unexpected debugfs directory record in {path}")
        # The script's shell glob skips dotfiles and expands in the shell locale.
        if any(parts[2].startswith("12") and not parts[5].startswith(".")
               for parts in entries):
            raise ValueError("LTP symlinks need the shell -f predicate resolved")
        return sorted(parts[5] for parts in entries
                      if parts[2].startswith("10") and not parts[5].startswith("."))

    def identities(self, paths):
        paths = list(dict.fromkeys(path for path in paths if path not in self.assets))
        # Keep the host working set bounded even for the full LTP tree.
        for start in range(0, len(paths), 64):
            batch = paths[start:start + 64]
            with tempfile.TemporaryDirectory(prefix="nailong-inventory-") as tmp:
                directory = Path(tmp)
                commands = directory / "commands"
                if not all(SAFE_PATH.fullmatch(path) and ".." not in path.split("/")
                           for path in batch):
                    raise ValueError("unsupported debugfs path")
                commands.write_text("".join(
                    f"dump {path} {directory / str(index)}\n"
                    for index, path in enumerate(batch)
                ))
                self.debugfs("-f", commands)
                for index, path in enumerate(batch):
                    data = (directory / str(index)).read_bytes()
                    header = data[:64]
                    elf = header.startswith(b"\x7fELF")
                    if elf and (len(header) < 64 or header[4:6] != b"\x02\x01"
                                or int.from_bytes(header[18:20], "little") !=
                                {"rv": 243, "la": 258}[self.arch]):
                        raise ValueError(f"invalid ELF architecture for {path}")
                    self.assets[path] = {
                        "kind": "elf" if elf else "file", "bytes": len(data),
                        "sha256": hashlib.sha256(data).hexdigest(),
                    }


def group_inventory(image, libc, group):
    root = f"/{libc}"
    ref = f"{group}-{libc}"
    source, entry = image.script(f"{root}/{group}_testcode.sh")
    if any(f"#### OS COMP TEST GROUP {edge} {ref} ####" not in source
           for edge in ("START", "END")):
        raise ValueError(f"unexpected group markers for {ref}")
    scripts = [entry]
    cases = []
    assets = [f"{root}/busybox"]
    cwd = root
    env = {}
    orchestration = []

    def auxiliary(path):
        body, metadata = image.script(f"{root}/{path}")
        scripts.append(metadata)
        return body

    def add(name, executable, args=(), *, shell=None, related=(), background=False):
        path = f"{cwd}/{executable.removeprefix('./')}"
        case_assets = [path, *(f"{cwd}/{item}" for item in related)]
        assets.extend(case_assets)
        cases.append({
            "order": len(cases) + 1, "name": name, "path": path, "argv": list(args),
            "cwd": cwd, "environment": dict(env), "shell_command": shell,
            "background": background, "related_paths": case_assets[1:],
            "owner": ("C" if name in BASIC_FS else "B") if group == "basic" else OWNERS[group],
            "status": "not_run", "exit_code": None, "elapsed_seconds": None,
            "timed_out": None, "raw_output": None, "judge_result": None,
            "first_failure": None, "required_interface": None,
        })

    if group == "basic":
        order = re.search(r'tests="\s*([\w\s]+)"', auxiliary("basic/run-all.sh"))
        if not order or "cd ./basic" not in source:
            raise ValueError("unrecognized basic script")
        cwd = f"{root}/basic"
        for name in order[1].split():
            add(name, name)
    elif group == "busybox":
        for line in auxiliary("busybox_cmd.txt").splitlines():
            if line.strip():
                add(line.strip(), "busybox", shell=f"./busybox {line}")
    elif group == "lua":
        helper = auxiliary("test.sh")
        if "./lua $1" not in helper:
            raise ValueError("unrecognized Lua script")
        for line in source.splitlines():
            if line.startswith("./test.sh "):
                _, name = shlex.split(line)
                add(name, "lua", [name], related=[name])
    elif group == "libctest":
        for path in ("run-static.sh", "run-dynamic.sh"):
            if f"./{path}" not in source:
                raise ValueError("unrecognized libctest driver")
            for line in auxiliary(path).splitlines():
                if line.startswith("./runtest.exe "):
                    binary, *args = shlex.split(line)
                    add(" ".join(args[1:]), binary, args, related=[args[1]])
    elif group in {"libcbench", "iozone", "lmbench"}:
        executable = {"libcbench": "libc-bench", "iozone": "iozone",
                      "lmbench": "lmbench_all"}[group]
        for line in source.splitlines():
            if line.startswith(f"./{executable}"):
                binary, *args = shlex.split(line)
                related = ("hello",) if group == "lmbench" and args[:1] == ["lat_proc"] else ()
                add(line, binary, args, related=related)
            elif line and not line.startswith("#"):
                orchestration.append(line)
    elif group == "cyclictest":
        for line in source.splitlines():
            if line.startswith("run_cyclictest "):
                _, name, args = shlex.split(line)
                add(name, "cyclictest", shlex.split(args))
            elif line.startswith("./hackbench "):
                binary, *args, ampersand = shlex.split(line)
                if ampersand != "&":
                    raise ValueError("unrecognized hackbench launch")
                add("hackbench", binary, args, background=True)
            elif line.strip() and not line.startswith("#"):
                orchestration.append(line)
    elif group in {"iperf", "netperf"}:
        values = {}
        for line in source.splitlines():
            assignment = re.fullmatch(r"(host|port|ip|iperf)=(.*)", line)
            if assignment:
                values[assignment[1]], = shlex.split(assignment[2])
            elif line.startswith(f"run_{group} "):
                _, name, extra = shlex.split(line)
                if group == "iperf":
                    args = ["-c", values["host"], "-p", values["port"], "-t", "2", "-i", "0"]
                    binary = values["iperf"]
                else:
                    args = ["-H", values["ip"], "-p", values["port"], "-t", name, "-l", "1", "--"]
                    binary = "netperf"
                add(name, binary, args + shlex.split(extra))
            elif line.startswith(("$iperf -s", "./netserver ")):
                tokens = [values.get(arg[1:], arg) if arg.startswith("$") else arg
                          for arg in shlex.split(line)]
                binary, *args = tokens
                background = args[-1] == "&"
                add("server", binary, args[:-1] if background else args,
                    background=background)
            elif line.strip() and not line.startswith("#"):
                orchestration.append(line)
        template = ("$iperf -c $host -p $port -t 2 -i 0 $args" if group == "iperf"
                    else "./netperf -H $ip -p $port -t $1 -l 1 -- $2")
        if template not in source:
            raise ValueError(f"unrecognized {group} command template")
    else:
        directory = re.search(r'^target_dir="([^"]+)"$', source, re.MULTILINE)
        if not directory or 'for file in "$target_dir"/*;' not in source:
            raise ValueError("unrecognized LTP glob")
        for name in image.files(f"{root}/{directory[1]}"):
            add(name, f"{directory[1]}/{name}")
        orchestration.append("Shell glob order recorded using LC_ALL=C; target shell locale may differ.")

    if not cases:
        raise ValueError(f"no invocations in {ref}")
    image.identities(assets)
    for case in cases:
        identity = image.assets[case["path"]]
        case.update(identity)
        case["related_files"] = [
            {"path": path, **image.assets[path]} for path in case.pop("related_paths")
        ]
    return {
        "arch": image.arch, "libc": libc, "group": group,
        "scripts": scripts, "orchestration": orchestration,
        "status": "not_run", "judge_result": None, "cases": cases,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rv-image", type=Path, required=True)
    parser.add_argument("--la-image", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--judge", type=Path, help="pinned public judge checkout")
    args = parser.parse_args()
    combinations, images = [], {}
    judge = verify_judge(args.judge) if args.judge else None
    judges = {}
    if judge:
        for libc in ("musl", "glibc"):
            for group in GROUPS:
                if group == "libctest" and libc == "glibc":
                    continue
                name = f"{group}-{libc}"
                path = judge_script(judge, name)
                judges[name] = {
                    "path": str(path.relative_to(judge)),
                    "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                    "names": [item["name"] for item in score(judge, name, b"")],
                }
    for arch, path in (("rv", args.rv_image), ("la", args.la_image)):
        image = Image(path, arch)
        with image.path.open("rb") as raw:
            digest = hashlib.file_digest(raw, "sha256").hexdigest()
        images[arch] = {"path": str(image.path), "bytes": image.path.stat().st_size,
                        "sha256": digest}
        for libc in ("musl", "glibc"):
            for group in GROUPS:
                if group != "libctest" or libc == "musl":
                    group_data = group_inventory(image, libc, group)
                    combinations.append(group_data)
                    print(arch, libc, group, len(group_data["cases"]), flush=True)
    json_write(args.output, {"schema": 1, "scope": "historical-image",
                             "public_judge_commit": JUDGE_COMMIT,
                             "images": images, "public_judge_catalog": judges,
                             "combinations": combinations})


if __name__ == "__main__":
    main()
