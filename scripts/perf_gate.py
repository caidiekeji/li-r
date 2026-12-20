#!/usr/bin/env python3
"""Compare rsre-bench JSON-lines output against a baseline.

Fails if any recorded resolution regresses by more than 5% in frame time,
encoded bytes, or bitrate. Run on a stable benchmark host; numbers are
hardware-dependent. Usage:
  ./target/release/rsre-bench --out current.json
  python3 scripts/perf_gate.py reports/performance_baseline.json current.json
"""
import json
import sys


def load(path):
    rows = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            row = json.loads(line)
            rows[(row["width"], row["height"])] = row
    return rows


def main():
    if len(sys.argv) != 3:
        print(__doc__)
        return 2
    base, cur = load(sys.argv[1]), load(sys.argv[2])
    failed = False
    for key, b in base.items():
        c = cur.get(key)
        if c is None:
            print(f"MISSING {key[0]}x{key[1]}")
            failed = True
            continue
        checks = [
            ("frame_ms.avg", b["frame_ms"]["avg"], c["frame_ms"]["avg"]),
            ("output_bytes", b["output_bytes"], c["output_bytes"]),
            ("avg_bitrate_mbps", b["avg_bitrate_mbps"], c["avg_bitrate_mbps"]),
        ]
        for name, bv, cv in checks:
            delta = (cv - bv) / bv * 100 if bv else 0.0
            ok = delta <= 5.0
            print(f"{key[0]}x{key[1]} {name}: {bv} -> {cv} ({delta:+.2f}%) {'OK' if ok else 'REGRESSION'}")
            if not ok:
                failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
