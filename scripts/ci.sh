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
fi
if command -v python3 >/dev/null 2>&1; then
  python3 examples/python/rsre_ffi.py "$ROOT/target/ci_py.mkv" 0.4 >/dev/null
fi
echo "CI_OK"