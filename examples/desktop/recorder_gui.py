#!/usr/bin/env python3
"""Minimal desktop recorder GUI built on the RSRE Python binding (Tkinter).

Requires a Python build with Tk (python3-tk on Debian/Ubuntu) and a Rust build of
target/{debug,release}/librsre.so. Run from the repository root:

    python3 examples/desktop/recorder_gui.py

The GUI records the synthetic backend by default so it works on headless CI/Xvfb;
select "Primary display" to capture the real desktop through X11.
"""
from __future__ import annotations

import json
import os
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "examples" / "python"))
import rsre_ffi as rsre  # noqa: E402

try:
    import tkinter as tk
    from tkinter import filedialog, messagebox
except ImportError as exc:  # pragma: no cover - depends on system Tk
    print(f"Tkinter is required for the desktop example: {exc}", file=sys.stderr)
    raise SystemExit(2)


class RecorderApp:
    def __init__(self, root: tk.Tk):
        self.root = root
        self.engine: rsre.Engine | None = None
        self.started_at = 0.0
        root.title("RSRE Desktop Recorder (Li-rp)")
        root.geometry("460x300")

        self.output_var = tk.StringVar(value=str(Path.cwd() / "desktop_recording.mp4"))
        self.source_var = tk.StringVar(value="synthetic")
        self.fps_var = tk.IntVar(value=30)
        self.audio_var = tk.BooleanVar(value=False)
        self.status_var = tk.StringVar(value="idle")
        self.metrics_var = tk.StringVar(value="")

        form = tk.Frame(root, padx=12, pady=10)
        form.pack(fill="both", expand=True)
        tk.Label(form, text="Output file").grid(row=0, column=0, sticky="w")
        tk.Entry(form, textvariable=self.output_var, width=38).grid(row=0, column=1, columnspan=2, sticky="we")
        tk.Button(form, text="Browse…", command=self._browse).grid(row=0, column=3, padx=(6, 0))
        tk.Label(form, text="Source").grid(row=1, column=0, sticky="w", pady=6)
        tk.OptionMenu(form, self.source_var, "synthetic", "primary").grid(row=1, column=1, sticky="w")
        tk.Label(form, text="FPS").grid(row=2, column=0, sticky="w")
        tk.Spinbox(form, from_=1, to=120, textvariable=self.fps_var, width=6).grid(row=2, column=1, sticky="w")
        tk.Checkbutton(form, text="Synthetic audio (MKV/PCM)", variable=self.audio_var).grid(row=3, column=1, sticky="w", pady=6)

        buttons = tk.Frame(root, padx=12)
        buttons.pack(fill="x")
        self.start_btn = tk.Button(buttons, text="Start", command=self.start)
        self.pause_btn = tk.Button(buttons, text="Pause", command=self.toggle_pause, state="disabled")
        self.stop_btn = tk.Button(buttons, text="Stop", command=self.stop, state="disabled")
        self.start_btn.pack(side="left")
        self.pause_btn.pack(side="left", padx=6)
        self.stop_btn.pack(side="left")

        tk.Label(root, textvariable=self.status_var, anchor="w", padx=12, pady=6).pack(fill="x")
        tk.Label(root, textvariable=self.metrics_var, anchor="w", justify="left", padx=12, pady=6, wraplength=430).pack(fill="both", expand=True)
        self.root.after(500, self._tick)

    def _browse(self):
        path = filedialog.asksaveasfilename(defaultextension=".mp4", filetypes=[("MP4", "*.mp4"), ("MKV", "*.mkv")])
        if path:
            self.output_var.set(path)

    def start(self):
        if self.engine is not None:
            return
        try:
            output = self.output_var.get()
            cfg = rsre.default_config()
            cfg.output_path = os.fsencode(output)
            use_mkv = output.lower().endswith(".mkv") or self.audio_var.get()
            cfg.container = rsre.CONTAINER_MKV if use_mkv else rsre.CONTAINER_MP4
            if self.audio_var.get() and not use_mkv:
                messagebox.showerror("RSRE", "Audio output requires an .mkv output file (MP4 audio is not implemented).")
                return
            if self.source_var.get() == "primary":
                cfg.capture_kind = rsre.CAPTURE_PRIMARY
            else:
                cfg.capture_kind = rsre.CAPTURE_SYNTHETIC
                cfg.width, cfg.height = 1280, 720
            cfg.fps = max(1, min(120, int(self.fps_var.get())))
            cfg.audio_mode = rsre.AUDIO_SYNTHETIC if self.audio_var.get() else rsre.AUDIO_DISABLED
            cfg.title = b"rsre desktop recorder"
            self.engine = rsre.Engine(cfg)
            self.engine.start()
            self.started_at = time.monotonic()
            self.start_btn.config(state="disabled")
            self.pause_btn.config(state="normal", text="Pause")
            self.stop_btn.config(state="normal")
            self.status_var.set("recording")
        except rsre.RsreError as err:
            self.engine = None
            messagebox.showerror("RSRE start failed", str(err))

    def toggle_pause(self):
        if self.engine is None:
            return
        try:
            if self.engine.state == rsre.STATE_PAUSED:
                self.engine.resume()
                self.pause_btn.config(text="Pause")
                self.status_var.set("recording")
            elif self.engine.state == rsre.STATE_RECORDING:
                self.engine.pause()
                self.pause_btn.config(text="Resume")
                self.status_var.set("paused")
        except rsre.RsreError as err:
            messagebox.showerror("RSRE", str(err))

    def stop(self):
        if self.engine is None:
            return
        engine, self.engine = self.engine, None
        try:
            summary = engine.stop()
            metrics = engine.last_summary()
            self.status_var.set("stopped")
            self.metrics_var.set(json.dumps(summary, ensure_ascii=False, indent=2)[:900] + "\n" + str(metrics.get("metrics", {}).get("fps", "")))
        except rsre.RsreError as err:
            self.status_var.set("error")
            messagebox.showerror("RSRE stop failed", str(err))
        finally:
            engine.destroy()
            self.start_btn.config(state="normal")
            self.pause_btn.config(state="disabled")
            self.stop_btn.config(state="disabled")

    def _tick(self):
        if self.engine is not None:
            state = self.engine.state
            if state == rsre.STATE_ERROR:
                self.stop()
            else:
                elapsed = time.monotonic() - self.started_at if self.started_at else 0.0
                self.metrics_var.set(f"elapsed {elapsed:5.1f}s  state {state}")
                while self.engine.poll_event() is not None:
                    pass
        self.root.after(250, self._tick)


if __name__ == "__main__":
    root = tk.Tk()
    RecorderApp(root)
    root.mainloop()
