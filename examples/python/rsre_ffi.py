"""Python ctypes binding for the RSRE C ABI (include/rsre.h).

Usage:
    python3 examples/python/rsre_ffi.py OUTPUT [SECONDS]

Environment:
    RSRE_LIB — optional explicit path to librsre.so / librsre.dylib / rsre.dll.
"""
from __future__ import annotations

import ctypes
import json
import os
import sys
import time
from pathlib import Path

CONTAINER_MP4 = 0
CONTAINER_MKV = 1
CAPTURE_PRIMARY = 0
CAPTURE_SYNTHETIC = 1
CAPTURE_DISPLAY = 2
CAPTURE_WINDOW = 3
CAPTURE_REGION = 4
CAPTURE_REGION_DISPLAY = 5
CURSOR_VISIBLE = 0
CURSOR_HIDDEN = 1
POLICY_DROP_OLDEST = 0
POLICY_COALESCE_DIRTY = 1
POLICY_BACKPRESSURE = 2
MP4_FRAGMENTED = 0
MP4_FASTSTART = 1
AUDIO_DISABLED = 0
AUDIO_SYNTHETIC = 1
AUDIO_SYSTEM = 2
AUDIO_MICROPHONE = 3
AUDIO_SYSTEM_AND_MICROPHONE = 4
LOG_ERROR, LOG_WARN, LOG_INFO, LOG_DEBUG, LOG_TRACE = range(5)
STATE_IDLE, STATE_RECORDING, STATE_PAUSED, STATE_STOPPING, STATE_ERROR = range(5)


class RsreConfig(ctypes.Structure):
    """Mirror of `rsre_config` in include/rsre.h. Keep field order/types identical."""

    _fields_ = [
        ("struct_size", ctypes.c_uint32),
        ("output_path", ctypes.c_char_p),
        ("container", ctypes.c_int32),
        ("capture_kind", ctypes.c_int32),
        ("width", ctypes.c_uint32),
        ("height", ctypes.c_uint32),
        ("display_id", ctypes.c_uint32),
        ("window_id", ctypes.c_uint64),
        ("region_x", ctypes.c_int32),
        ("region_y", ctypes.c_int32),
        ("region_w", ctypes.c_uint32),
        ("region_h", ctypes.c_uint32),
        ("has_region", ctypes.c_int32),
        ("display_name", ctypes.c_char_p),
        ("fps", ctypes.c_uint32),
        ("bitrate_bps", ctypes.c_uint32),
        ("keyframe_ms", ctypes.c_uint32),
        ("cursor", ctypes.c_int32),
        ("queue_capacity", ctypes.c_int32),
        ("overflow_policy", ctypes.c_int32),
        ("max_frame_age_ms", ctypes.c_uint32),
        ("mp4_mode", ctypes.c_int32),
        ("fragment_ms", ctypes.c_uint32),
        ("interleave_ms", ctypes.c_uint32),
        ("audio_mode", ctypes.c_int32),
        ("sample_rate", ctypes.c_uint32),
        ("channels", ctypes.c_int32),
        ("aec", ctypes.c_int32),
        ("separate_tracks", ctypes.c_int32),
        ("system_gain", ctypes.c_float),
        ("microphone_gain", ctypes.c_float),
        ("segment_max_ms", ctypes.c_uint64),
        ("segment_max_bytes", ctypes.c_uint64),
        ("title", ctypes.c_char_p),
        ("log_level", ctypes.c_int32),
        ("log_file", ctypes.c_char_p),
        ("log_sensitive", ctypes.c_int32),
        ("diagnostics_dir", ctypes.c_char_p),
    ]


class RsreSummary(ctypes.Structure):
    _fields_ = [
        ("frames_encoded", ctypes.c_uint64),
        ("duration_ms", ctypes.c_uint64),
        ("frames_dropped", ctypes.c_uint64),
        ("bytes_written", ctypes.c_uint64),
        ("segments", ctypes.c_uint64),
        ("error_code", ctypes.c_int32),
    ]


class RsreError(RuntimeError):
    def __init__(self, code: int, message: str, name: str = ""):
        self.code = code
        self.name = name or "ERROR"
        super().__init__(f"{self.name} ({code}): {message}")


def _find_library() -> str:
    env = os.environ.get("RSRE_LIB")
    if env:
        return env
    root = Path(__file__).resolve().parents[2]
    candidates = [
        root / "target" / "release" / "librsre.so",
        root / "target" / "debug" / "librsre.so",
        root / "target" / "release" / "librsre.dylib",
        root / "target" / "debug" / "librsre.dylib",
        root / "target" / "release" / "rsre.dll",
        root / "target" / "debug" / "rsre.dll",
    ]
    for c in candidates:
        if c.exists():
            return str(c)
    raise RsreError(-1, "librsre shared library not found; run `cargo build` or set RSRE_LIB", "LOAD")


_lib = ctypes.CDLL(_find_library())
_lib.rsre_config_init.argtypes = [ctypes.POINTER(RsreConfig)]
_lib.rsre_config_init.restype = ctypes.c_int32
_lib.rsre_version.argtypes = []
_lib.rsre_version.restype = ctypes.c_char_p
_lib.rsre_engine_create.argtypes = [ctypes.POINTER(RsreConfig)]
_lib.rsre_engine_create.restype = ctypes.c_void_p
_lib.rsre_engine_destroy.argtypes = [ctypes.c_void_p]
_lib.rsre_engine_destroy.restype = None
for _name in ("rsre_engine_start", "rsre_engine_pause", "rsre_engine_resume", "rsre_engine_state"):
    getattr(_lib, _name).argtypes = [ctypes.c_void_p]
    getattr(_lib, _name).restype = ctypes.c_int32
_lib.rsre_engine_stop.argtypes = [ctypes.c_void_p, ctypes.POINTER(RsreSummary)]
_lib.rsre_engine_stop.restype = ctypes.c_int32
for _name in ("rsre_engine_metrics_json", "rsre_engine_last_summary_json", "rsre_engine_poll_event"):
    getattr(_lib, _name).argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_size_t]
    getattr(_lib, _name).restype = ctypes.c_int64
_lib.rsre_engine_export_diagnostics.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
_lib.rsre_engine_export_diagnostics.restype = ctypes.c_int32
_lib.rsre_last_error_code.argtypes = []
_lib.rsre_last_error_code.restype = ctypes.c_int32
_lib.rsre_last_error_message.argtypes = []
_lib.rsre_last_error_message.restype = ctypes.c_char_p
_lib.rsre_error_name.argtypes = [ctypes.c_int32]
_lib.rsre_error_name.restype = ctypes.c_char_p
_lib.rsre_screenshot.argtypes = [
    ctypes.POINTER(RsreConfig),
    ctypes.c_char_p,
    ctypes.c_uint32,
    ctypes.c_int32,
]
_lib.rsre_screenshot.restype = ctypes.c_int32
_lib.rsre_screenshot_last_summary_json.argtypes = [ctypes.c_char_p, ctypes.c_size_t]
_lib.rsre_screenshot_last_summary_json.restype = ctypes.c_int64
_lib.rsre_annotate_screenshot.argtypes = [
    ctypes.POINTER(RsreConfig),
    ctypes.c_char_p,
    ctypes.c_uint32,
    ctypes.c_int32,
    ctypes.c_char_p,
]
_lib.rsre_annotate_screenshot.restype = ctypes.c_int32


def _raise_last_error(code: int | None = None):
    err_code = _lib.rsre_last_error_code() if code is None else code
    message = (_lib.rsre_last_error_message() or b"").decode("utf-8", "replace")
    name = (_lib.rsre_error_name(err_code) or b"UNKNOWN").decode("ascii", "replace")
    raise RsreError(err_code, message, name)


def _read_string(call) -> str:
    """Call a string function with the size-probe convention and return UTF-8 text."""
    needed = call(None, 0)
    if needed >= 0:
        return ""
    size = int(-needed)
    buf = ctypes.create_string_buffer(size)
    written = call(buf, size)
    if written < 0:
        size = int(-written)
        buf = ctypes.create_string_buffer(size)
        written = call(buf, size)
        if written < 0:
            _raise_last_error()
    return buf.value.decode("utf-8", "replace")


class Engine:
    """Owns one native rsre_engine handle. Use as a context manager or call destroy()."""

    def __init__(self, config: RsreConfig):
        self._handle = _lib.rsre_engine_create(ctypes.byref(config))
        if not self._handle:
            _raise_last_error()

    def __enter__(self) -> "Engine":
        return self

    def __exit__(self, exc_type, exc, tb):
        self.destroy()

    def destroy(self):
        if getattr(self, "_handle", None):
            _lib.rsre_engine_destroy(self._handle)
            self._handle = None

    def _check(self, status: int):
        if status != 0:
            _raise_last_error(status if status > 0 else None)

    def start(self):
        self._check(_lib.rsre_engine_start(self._handle))

    def pause(self):
        self._check(_lib.rsre_engine_pause(self._handle))

    def resume(self):
        self._check(_lib.rsre_engine_resume(self._handle))

    @property
    def state(self) -> int:
        return int(_lib.rsre_engine_state(self._handle))

    def stop(self) -> dict:
        summary = RsreSummary()
        status = _lib.rsre_engine_stop(self._handle, ctypes.byref(summary))
        if status != 0:
            _raise_last_error(status if status > 0 else None)
        return {
            "frames_encoded": summary.frames_encoded,
            "duration_ms": summary.duration_ms,
            "frames_dropped": summary.frames_dropped,
            "bytes_written": summary.bytes_written,
            "segments": summary.segments,
            "error_code": summary.error_code,
        }

    def metrics(self) -> dict:
        text = _read_string(
            lambda buf, cap: _lib.rsre_engine_metrics_json(
                self._handle, ctypes.cast(buf, ctypes.c_char_p) if buf is not None else None, cap
            )
        )
        return json.loads(text)

    def last_summary(self):
        text = _read_string(
            lambda buf, cap: _lib.rsre_engine_last_summary_json(
                self._handle, ctypes.cast(buf, ctypes.c_char_p) if buf is not None else None, cap
            )
        )
        return json.loads(text)

    def poll_event(self):
        """Return the next event dict, or None when the queue is empty."""
        needed = _lib.rsre_engine_poll_event(self._handle, None, 0)
        if needed == 0:
            return None
        if needed < 0:
            size = int(-needed)
            buf = ctypes.create_string_buffer(size)
            r = _lib.rsre_engine_poll_event(self._handle, buf, size)
            if r == 1:
                return json.loads(buf.value.decode("utf-8", "replace"))
            if r == 0:
                return None
            _raise_last_error()
        return None

    def export_diagnostics(self, directory: str | os.PathLike):
        status = _lib.rsre_engine_export_diagnostics(self._handle, os.fsencode(str(directory)))
        if status != 0:
            _raise_last_error(status if status > 0 else None)


def default_config() -> RsreConfig:
    cfg = RsreConfig()
    if _lib.rsre_config_init(ctypes.byref(cfg)) != 0:
        _raise_last_error()
    return cfg


def record_synthetic(
    output: str,
    seconds: float = 1.0,
    width: int = 320,
    height: int = 180,
    fps: int = 20,
    audio: bool = False,
    title: str = "rsre python demo",
    diagnostics_dir: str | None = None,
) -> dict:
    """Record a synthetic desktop to `output` (MP4 video-only or MKV video+PCM)."""
    cfg = default_config()
    cfg.output_path = os.fsencode(output)
    cfg.container = CONTAINER_MKV if audio or output.lower().endswith(".mkv") else CONTAINER_MP4
    cfg.capture_kind = CAPTURE_SYNTHETIC
    cfg.width = width
    cfg.height = height
    cfg.fps = fps
    cfg.title = title.encode("utf-8")
    cfg.audio_mode = AUDIO_SYNTHETIC if audio else AUDIO_DISABLED
    if diagnostics_dir:
        cfg.diagnostics_dir = os.fsencode(diagnostics_dir)
    with Engine(cfg) as engine:
        engine.start()
        events = []
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            ev = engine.poll_event()
            if ev is not None:
                events.append(ev)
            time.sleep(0.02)
        while True:
            ev = engine.poll_event()
            if ev is None:
                break
            events.append(ev)
        summary = engine.stop()
        summary["metrics"] = engine.metrics()
        summary["events"] = len(events)
        return summary


def take_screenshot(
    output: str,
    config: RsreConfig | None = None,
    timeout_ms: int = 5000,
    jpeg_quality: int = 90,
) -> dict:
    """Capture one frame and save it as PNG/JPEG/BMP (inferred from `output` extension)."""
    cfg = config if config is not None else default_config()
    status = _lib.rsre_screenshot(
        ctypes.byref(cfg), os.fsencode(output), timeout_ms, jpeg_quality
    )
    if status != 0:
        _raise_last_error(status if status > 0 else None)
    text = _read_string(
        lambda buf, cap: _lib.rsre_screenshot_last_summary_json(
            ctypes.cast(buf, ctypes.c_char_p) if buf is not None else None, cap
        )
    )
    return json.loads(text)


def annotate_screenshot(
    output: str,
    ops: list[str],
    config: RsreConfig | None = None,
    timeout_ms: int = 5000,
    jpeg_quality: int = 90,
) -> dict:
    """Capture one frame, apply CLI-style annotation specs in order, and save PNG/JPEG/BMP."""
    if not ops:
        raise ValueError("ops must contain at least one annotation spec")
    cfg = config if config is not None else default_config()
    text = "\n".join(ops).encode("utf-8")
    status = _lib.rsre_annotate_screenshot(
        ctypes.byref(cfg), os.fsencode(output), timeout_ms, jpeg_quality, text
    )
    if status != 0:
        _raise_last_error(status if status > 0 else None)
    payload = _read_string(
        lambda buf, cap: _lib.rsre_screenshot_last_summary_json(
            ctypes.cast(buf, ctypes.c_char_p) if buf is not None else None, cap
        )
    )
    return json.loads(payload)


def screenshot_synthetic(output: str, width: int = 320, height: int = 180) -> dict:
    """Convenience wrapper: capture a synthetic desktop frame."""
    cfg = default_config()
    cfg.capture_kind = CAPTURE_SYNTHETIC
    cfg.width = width
    cfg.height = height
    cfg.cursor = CURSOR_HIDDEN
    return take_screenshot(output, cfg)


if __name__ == "__main__":
    if len(sys.argv) < 2:
        print(__doc__)
        sys.exit(2)
    out_path = sys.argv[1]
    wait_s = float(sys.argv[2]) if len(sys.argv) > 2 else 1.0
    try:
        result = record_synthetic(out_path, seconds=wait_s, audio=out_path.lower().endswith(".mkv"))
        print(json.dumps({"ok": True, **result}))
    except RsreError as err:
        print(json.dumps({"ok": False, "error": str(err), "code": err.code, "name": err.name}))
        sys.exit(1)
