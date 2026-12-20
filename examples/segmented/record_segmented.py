#!/usr/bin/env python3
"""Segmented recording example: records an MKV with synthetic audio, rotating every 0.5s.

Usage (from repository root):
    python3 examples/segmented/record_segmented.py OUT_PREFIX [SECONDS]

Produces OUT_PREFIX_000001.mkv, OUT_PREFIX_000002.mkv, ... (first segment index is 1).
"""
from __future__ import annotations

import json
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def find_rsre() -> str:
    env = shutil.which("rsre")
    if env:
        return env
    for profile in ("release", "debug"):
        candidate = ROOT / "target" / profile / "rsre"
        if candidate.exists():
            return str(candidate)
    raise SystemExit("rsre binary not found; run `cargo build --release`")


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        sys.exit(2)
    prefix = sys.argv[1]
    seconds = float(sys.argv[2]) if len(sys.argv) > 2 else 1.6
    cmd = [
        find_rsre(), "record",
        "--source", "synthetic:320x180",
        "--fps", "20",
        "--audio", "synthetic",
        "--sample-rate", "48000",
        "--channels", "2",
        "--separate-tracks",
        "--segment-seconds", "0.5",
        "--duration", str(seconds),
        "--output", prefix + ".mkv",
    ]
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=seconds + 30)
    if proc.returncode != 0:
        print(proc.stderr, file=sys.stderr)
        sys.exit(proc.returncode)
    result = json.loads(proc.stdout.strip().splitlines()[-1])
    print(json.dumps(result, indent=2))
    files = list(Path(prefix).parent.glob(Path(prefix).name + "_*.mkv"))
    print("segments on disk:", [str(p) for p in sorted(files)])


if __name__ == "__main__":
    main()
