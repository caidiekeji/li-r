#!/usr/bin/env bash
# Crash-safety check: SIGKILL recordings at varying points, then verify every surviving file
# is a playable fragmented MP4. Usage: scripts/chaos_kill9.sh [RUNS] [RSRE_BIN] [OUT_DIR]
set -u
RUNS="${1:-100}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${2:-$ROOT/target/release/rsre}"
OUT_DIR="${3:-/tmp/rsre_kill9_$$}"
if [[ ! -x "$BIN" ]]; then
  echo "rsre binary not found: $BIN (run cargo build --release)" >&2
  exit 2
fi
if ! command -v ffmpeg >/dev/null 2>&1; then
  echo "ffmpeg is required as the verification oracle" >&2
  exit 2
fi
rm -rf "$OUT_DIR" && mkdir -p "$OUT_DIR"
pass=0; fail=0; zero_frames=0
for ((i=0; i<RUNS; i++)); do
  out="$OUT_DIR/run_$(printf '%04d' "$i").mp4"
  "$BIN" record --source synthetic:320x180 --fps 20 --fragment-ms 200 --mp4-mode fragmented \
    --title "kill9 run $i" --output "$out" >/dev/null 2>"$OUT_DIR/run_$(printf '%04d' "$i").stderr" &
  pid=$!
  # Vary kill timing between ~0.30s and ~0.75s so kills land in different stages.
  delay=$(awk -v i="$i" 'BEGIN { printf "%.2f", 0.30 + (i % 10) * 0.045 }')
  sleep "$delay"
  kill -9 "$pid" 2>/dev/null
  wait "$pid" 2>/dev/null
  if [[ ! -s "$out" ]]; then
    echo "FAIL run $i: missing or empty output"; fail=$((fail+1)); continue
  fi
  err="$(ffmpeg -v error -xerror -i "$out" -f null - 2>&1)"
  if [[ $? -ne 0 || -n "$err" ]]; then
    echo "FAIL run $i: decode error: $err"; fail=$((fail+1)); continue
  fi
  frames="$(ffprobe -v error -count_packets -select_streams v:0 -show_entries stream=nb_read_packets -of csv=p=0 "$out" 2>/dev/null | tr -d '[:space:]')"
  if [[ -z "$frames" || "$frames" == "0" ]]; then
    zero_frames=$((zero_frames+1))
  fi
  pass=$((pass+1))
done
echo "{\"test\":\"kill9\",\"runs\":$RUNS,\"playable\":$pass,\"failed\":$fail,\"playable_but_empty\":$zero_frames,\"out_dir\":\"$OUT_DIR\"}"
[[ "$fail" -eq 0 ]]
