#!/usr/bin/env bash
# Local CI entry point: fmt, clippy, rustdoc, feature matrix, tests, CLI/FFI smoke, release build.
# On Linux, X11 tests need an X server; if DISPLAY is unset and Xvfb exists, one is started.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
XVFB_PID=""
cleanup() { [[ -n "$XVFB_PID" ]] && kill "$XVFB_PID" 2>/dev/null || true; }
trap cleanup EXIT
if [[ -z "${DISPLAY:-}" ]] && command -v Xvfb >/dev/null 2>&1; then
  # -noreset is required: otherwise the X server resets when the last client
  # disconnects, racing the concurrently running X11 integration tests.
  Xvfb :97 -screen 0 1280x720x24 -noreset >/dev/null 2>&1 &
  XVFB_PID=$!
  export DISPLAY=:97
  sleep 0.5
fi
if command -v cargo-fmt >/dev/null 2>&1 || cargo fmt --version >/dev/null 2>&1; then
  cargo fmt --all -- --check
fi
if cargo clippy --version >/dev/null 2>&1; then
  cargo clippy --all-targets --all-features -- -D warnings
fi
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo build --all-targets
cargo test
# Feature trimming smoke checks: ever feature must build standalone; disabled
# backends/codecs/containers must fail with explicit errors instead of failing to build.
cargo check --all-targets --no-default-features
cargo test --no-default-features --lib
for feature in x11 h264 mp4 mkv ffi; do
  cargo check --all-targets --no-default-features --features "$feature"
  cargo test --no-default-features --features "$feature" --lib
done
cargo build --release
if command -v cc >/dev/null 2>&1; then
  cc -std=c11 -Wall -Wextra -Werror -Iinclude examples/c/record.c -Ltarget/debug -lrsre \
     -Wl,-rpath,"$ROOT/target/debug" -o target/rsre_record_c
  target/rsre_record_c "$ROOT/target/ci_c.mp4" 0.4 >/dev/null
  cc -std=c11 -Wall -Wextra -Werror -Iinclude examples/c/screenshot.c -Ltarget/debug -lrsre \
     -Wl,-rpath,"$ROOT/target/debug" -o target/rsre_screenshot_c
  target/rsre_screenshot_c "$ROOT/target/ci_c_shot.png" >/dev/null
  test -s "$ROOT/target/ci_c_shot.png"
  target/rsre_screenshot_c "$ROOT/target/ci_c_annot.png" \
    "rect:8,8,80,40,#FF3B30,4,false" "text:16,60,2,#FFFFFF,C demo" >/dev/null
  test -s "$ROOT/target/ci_c_annot.png"
fi
if command -v python3 >/dev/null 2>&1; then
  python3 examples/python/rsre_ffi.py "$ROOT/target/ci_py.mkv" 0.4 >/dev/null
  python3 - "$ROOT/target/ci_py_shot.jpg" <<'PYEOF'
import sys
sys.path.insert(0, "examples/python")
import rsre_ffi
summary = rsre_ffi.screenshot_synthetic(sys.argv[1])
assert summary["format"] == "jpeg" and summary["width"] == 320, summary
cfg = rsre_ffi.default_config()
cfg.capture_kind = rsre_ffi.CAPTURE_SYNTHETIC
cfg.width, cfg.height = 160, 90
cfg.cursor = rsre_ffi.CURSOR_HIDDEN
annotated = rsre_ffi.annotate_screenshot(
    sys.argv[1].replace(".jpg", "_annot.png"),
    ["redact:10,10,40,20,#000000", "number:120,45,12,#007AFF,1"],
    cfg,
)
assert annotated["annotations"] == 2 and annotated["format"] == "png", annotated
PYEOF
fi
"$ROOT/target/release/rsre" screenshot --source synthetic:160x90 --cursor hidden \
  --timeout-ms 5000 --jpeg-quality 85 -o "$ROOT/target/ci_cli_shot.bmp" >/dev/null
test -s "$ROOT/target/ci_cli_shot.bmp"
"$ROOT/target/release/rsre" annotate --source synthetic:160x90 --cursor hidden \
  --op "rect:8,8,80,40,#FF3B30,4,false" --op "text:16,60,2,#FFFFFF,RSRE annotate" \
  -o "$ROOT/target/ci_cli_annot.png" >/dev/null
test -s "$ROOT/target/ci_cli_annot.png"
if [[ -f /usr/share/fonts/truetype/wqy/wqy-zenhei.ttc || -f /usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc ]]; then
  "$ROOT/target/release/rsre" annotate --source synthetic:160x90 --cursor hidden \
    --op "text:12,45,2,#FFFFFF,中文标注" -o "$ROOT/target/ci_cli_annot_zh.png" >/dev/null
  test -s "$ROOT/target/ci_cli_annot_zh.png"
fi
echo "CI_OK"