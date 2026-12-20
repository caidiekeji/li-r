#!/usr/bin/env bash
# Stability soak: records synthetic video + synthetic audio (MKV, two PCM tracks) for N seconds
# and samples RSS/threads from /proc. Usage: scripts/soak_test.sh [SECONDS] [OUT_DIR] [RSRE_BIN]
set -u
SECONDS_TO_RUN="${1:-60}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${3:-$ROOT/target/release/rsre}"
OUT_DIR="${2:-/tmp/rsre_soak_$$}"
if [[ ! -x "$BIN" ]]; then echo "rsre binary not found: $BIN" >&2; exit 2; fi
rm -rf "$OUT_DIR" && mkdir -p "$OUT_DIR"
CSV="$OUT_DIR/rss_threads.csv"
echo "elapsed_s,rss_kb,threads" > "$CSV"
out="$OUT_DIR/soak.mkv"
start_ts=$(date +%s)
"$BIN" record --source synthetic:640x360 --fps 20 --audio synthetic --sample-rate 48000 --channels 2 \
  --separate-tracks --keyframe-ms 2000 --fragment-ms 500 --title "soak test" \
  --log-level info --diagnostics "$OUT_DIR/diag" --duration "$SECONDS_TO_RUN" --output "$out" \
  > "$OUT_DIR/summary.json" 2> "$OUT_DIR/stderr.log" &
pid=$!
peak_rss=0; peak_threads=0; samples=0
while kill -0 "$pid" 2>/dev/null; do
  if [[ -r "/proc/$pid/status" ]]; then
    rss=$(awk '/^VmRSS:/{print $2}' "/proc/$pid/status" 2>/dev/null)
    thr=$(awk '/^Threads:/{print $2}' "/proc/$pid/status" 2>/dev/null)
    now=$(date +%s); elapsed=$((now-start_ts))
    if [[ -n "$rss" ]]; then
      echo "$elapsed,$rss,$thr" >> "$CSV"
      [[ "$rss" -gt "$peak_rss" ]] && peak_rss="$rss"
      [[ -n "$thr" && "$thr" -gt "$peak_threads" ]] && peak_threads="$thr"
      samples=$((samples+1))
    fi
  fi
  sleep 2
done
wait "$pid"; status=$?
summary="$(tail -n 1 "$OUT_DIR/summary.json" 2>/dev/null)"
decode_ok=false
if [[ -s "$out" ]] && [[ -z "$(ffmpeg -v error -xerror -i "$out" -f null - 2>&1)" ]]; then decode_ok=true; fi
streams="$(ffprobe -v error -show_entries stream=codec_name,codec_type,sample_rate,channels -of compact=p=0 "$out" 2>/dev/null | tr '\n' ';')"
echo "{\"test\":\"soak\",\"requested_seconds\":$SECONDS_TO_RUN,\"exit_code\":$status,\"decode_ok\":$decode_ok,\"peak_rss_kb\":$peak_rss,\"peak_threads\":$peak_threads,\"samples\":$samples,\"streams\":\"$streams\",\"csv\":\"$CSV\",\"out_dir\":\"$OUT_DIR\"}"
echo "SUMMARY:$summary"
[[ "$status" -eq 0 && "$decode_ok" == true ]]
