#!/usr/bin/env python3
"""Record every X11 display reported by `rsre displays` in parallel (one engine per display).

Usage (from repository root, with an X11 display available):
    DISPLAY=:99.0 python3 examples/multi_monitor/record_all_displays.py OUT_DIR [SECONDS] [FPS]

Each display gets its own `rsre record` process and `<OUT_DIR>/display_<id>.mp4` file.
The engine is single-instance per recording; this example demonstrates running several
independent engines concurrently.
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


def list_displays(rsre: str) -> list[dict]:
    proc = subprocess.run([rsre, "displays"], capture_output=True, text=True, timeout=30)
    if proc.returncode != 0:
        raise SystemExit(f"displays failed: {proc.stderr.strip()}")
    displays = []
    for line in proc.stdout.splitlines():
        cols = line.split("\t")
        if not cols or not cols[0].strip():
            continue
        displays.append({"id": cols[0].strip(), "name": cols[1] if len(cols) > 1 else ""})
    return displays


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        sys.exit(2)
    out_dir = Path(sys.argv[1])
    seconds = float(sys.argv[2]) if len(sys.argv) > 2 else 2.0
    fps = sys.argv[3] if len(sys.argv) > 3 else "15"
    out_dir.mkdir(parents=True, exist_ok=True)
    rsre = find_rsre()
    displays = list_displays(rsre)
    if not displays:
        raise SystemExit("no displays found")
    procs = []
    for d in displays:
        out = out_dir / f"display_{d['id']}.mp4"
        cmd = [rsre, "record", "--source", f"display:{d['id']}", "--fps", fps,
               "--duration", str(seconds), "--output", str(out), "--title", f"display {d['name']}"]
        print("starting:", " ".join(cmd))
        procs.append((d, out, subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)))
    failed = False
    for d, out, proc in procs:
        stdout, stderr = proc.communicate(timeout=seconds + 30)
        ok = proc.returncode == 0 and out.exists()
        print(json.dumps({"display": d["id"], "output": str(out), "ok": ok,
                          "returncode": proc.returncode, "stderr": stderr.strip()[:200]}))
        if not ok:
            failed = True
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
