#!/usr/bin/env python3
"""Package release binaries produced by `cargo build --release --all-targets`."""

import argparse
import os
import platform
import re
import shutil
import tarfile
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def version() -> str:
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    m = re.search(r'^version\s*=\s*"([^"]+)"', text, re.MULTILINE)
    if not m:
        raise SystemExit("cannot read package version from Cargo.toml")
    return m.group(1)


def add_common(dst: Path) -> None:
    for name in ("README.md", "LICENSE-MIT", "LICENSE-APACHE"):
        shutil.copy2(ROOT / name, dst / name)


def copy(src: Path, dst: Path) -> None:
    if not src.exists():
        raise SystemExit(f"missing release file: {src}")
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, dst)


def package_linux(stage: Path) -> None:
    rel = ROOT / "target/release"
    copy(rel / "rsre", stage / "rsre")
    copy(rel / "rsre-bench", stage / "rsre-bench")
    copy(rel / "librsre.so", stage / "librsre.so")
    copy(rel / "librsre.a", stage / "librsre.a")
    copy(ROOT / "include/rsre.h", stage / "include/rsre.h")
    add_common(stage)


def package_macos(stage: Path) -> None:
    rel = ROOT / "target/release"
    copy(rel / "rsre", stage / "rsre")
    copy(rel / "rsre-bench", stage / "rsre-bench")
    copy(rel / "librsre.dylib", stage / "librsre.dylib")
    copy(rel / "librsre.a", stage / "librsre.a")
    copy(ROOT / "include/rsre.h", stage / "include/rsre.h")
    add_common(stage)


def package_windows(stage: Path) -> None:
    rel = ROOT / "target/release"
    for name in ("rsre.exe", "rsre-gui.exe", "rsre-bench.exe", "rsre.dll", "rsre.lib"):
        copy(rel / name, stage / name)
    copy(ROOT / "include/rsre.h", stage / "include/rsre.h")
    for name in ("start-recorder.bat", "record-screen.bat", "WINDOWS-README.txt"):
        copy(ROOT / "scripts/windows" / name, stage / name)
    add_common(stage)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--os", required=True, choices=["linux", "windows", "macos"])
    parser.add_argument("--out", default=str(ROOT / "release-artifacts"))
    args = parser.parse_args()

    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    ver = version()
    machine = platform.machine().lower()
    arch = {"amd64": "x86_64", "x86_64": "x86_64", "arm64": "aarch64", "aarch64": "aarch64"}.get(
        machine, machine
    )

    with tempfile.TemporaryDirectory() as tmp:
        if args.os == "windows":
            base = f"rsre-windows-{arch}-v{ver}"
        elif args.os == "linux":
            base = f"rsre-linux-{arch}-v{ver}"
        else:
            base = f"rsre-macos-{arch}-v{ver}"
        stage = Path(tmp) / base
        stage.mkdir()
        if args.os == "windows":
            package_windows(stage)
            out = out_dir / f"{base}.zip"
            with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as zf:
                for p in sorted(stage.rglob("*")):
                    if p.is_file():
                        zf.write(p, str(Path(base) / p.relative_to(stage)))
        else:
            if args.os == "linux":
                package_linux(stage)
            else:
                package_macos(stage)
            out = out_dir / f"{base}.tar.gz"
            with tarfile.open(out, "w:gz") as tf:
                tf.add(stage, arcname=base)
        print(out)


if __name__ == "__main__":
    main()