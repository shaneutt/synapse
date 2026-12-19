"""Run one candidate process with a private filesystem view and no network."""

import hashlib
import json
import math
import os
import shutil
import subprocess
import tempfile
from functools import cache
from pathlib import Path

from .protocol import ROOT


@cache
def _tools():
    """Use the same active Rust installation for pinning and compilation."""
    rustc = shutil.which("rustc")
    bwrap = shutil.which("bwrap")
    if not (rustc and bwrap and Path("/usr/bin/prlimit").is_file()):
        raise RuntimeError("the runner needs rustc, bubblewrap and /usr/bin/prlimit")
    sysroot = Path(subprocess.check_output([rustc, "--print", "sysroot"], text=True).strip()).resolve()
    target = ROOT / os.environ.get("CARGO_TARGET_DIR", "target") / "debug"
    return bwrap, sysroot, {
        name: (target / "examples" / name).resolve()
        for name in ("benchmark", "compare")
    }


def pins() -> dict:
    """Version and digest the executables mounted for the experiment."""
    bwrap, sysroot, helpers = _tools()
    compiler = sysroot / "bin/rustc"
    files = {**helpers, "rustc": compiler, "bwrap": Path(bwrap)}
    digests = {}
    for name, path in files.items():
        with path.open("rb") as source:
            digests[name] = hashlib.file_digest(source, "sha256").hexdigest()
    return {
        "rustc": subprocess.check_output([compiler, "-vV"], text=True).strip(),
        "bubblewrap": subprocess.check_output([bwrap, "--version"], text=True).strip(),
        "binaries_sha256": digests,
    }


def run(
    argv: list[str], cwd: Path, *, timeout: float, env: dict[str, str] | None = None,
    writable: bool = False,
) -> subprocess.CompletedProcess[str]:
    """Mount a disposable task directory. Only compiler processes need write access."""
    if not math.isfinite(timeout) or timeout <= 0:
        raise subprocess.TimeoutExpired(argv, timeout)
    bwrap, sysroot, helpers = _tools()
    cwd = cwd.resolve(strict=True)
    if cwd.is_relative_to(ROOT) or ROOT.is_relative_to(cwd):
        raise ValueError("use a disposable directory outside the checkout and its parents")
    if writable and argv[0] not in ("rustc", "/tools/benchmark", "/tools/compare"):
        raise ValueError("write access is reserved for compilation")
    args = [
        bwrap, "--unshare-all", "--unshare-user", "--unshare-net", "--unshare-pid",
        "--disable-userns", "--die-with-parent", "--new-session", "--cap-drop", "ALL",
        "--hostname", "benchmark", "--clearenv", "--proc", "/proc", "--dev", "/dev",
        "--size", "268435456", "--tmpfs", "/tmp", "--ro-bind", "/usr", "/usr",
    ]
    for name in ("bin", "lib", "lib64"):
        path = Path("/") / name
        if path.is_symlink():
            args.extend(["--symlink", str(path.readlink()), str(path)])
        elif path.is_dir():
            args.extend(["--ro-bind", str(path), str(path)])
    # Some distributions resolve cc and ld via /etc/alternatives.
    for name in ("cc", "ld"):
        path = Path("/etc/alternatives") / name
        if path.is_file():
            args.extend(["--ro-bind", str(path.resolve()), str(path)])
    if writable:
        args.extend(["--ro-bind", str(sysroot), "/rust"])
    if argv[0].startswith("/tools/"):
        tool = helpers[Path(argv[0]).name]
        args.extend(["--ro-bind", str(tool), argv[0]])
    args.extend(["--bind" if writable else "--ro-bind", str(cwd), "/work", "--chdir", "/work"])
    for key, value in {"PATH": "/rust/bin:/usr/bin", "LANG": "C.UTF-8", **(env or {})}.items():
        args.extend(["--setenv", key, value])
    args.extend([
        "--", "/usr/bin/prlimit", "--core=0", "--nofile=256", "--nproc=128",
        "--as=4294967296", "--fsize=134217728" if writable else "--fsize=1048576",
        f"--cpu={math.ceil(timeout)}", "--", *argv,
    ])
    # File-backed capture avoids pipe deadlocks, with the child file limit above.
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err, tempfile.TemporaryFile() as status:
        fd = status.fileno()
        args[1:1] = ["--json-status-fd", str(fd)]
        result = subprocess.run(
            args, stdin=subprocess.DEVNULL, stdout=out, stderr=err, timeout=timeout, env={}, pass_fds=(fd,),
        )
        status.seek(0)
        started = any("child-pid" in json.loads(line) for line in status)
        out.seek(0)
        err.seek(0)
        stdout, stderr = out.read(1048577), err.read(1048577)
    if len(stdout) > 1048576 or len(stderr) > 1048576:
        return subprocess.CompletedProcess(argv, 1, "", "output exceeds one MiB")
    if not started:
        raise RuntimeError("sandbox unavailable: " + stderr.decode(errors="replace"))
    return subprocess.CompletedProcess(argv, result.returncode, stdout.decode(), stderr.decode())
