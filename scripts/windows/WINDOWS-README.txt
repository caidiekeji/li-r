RSRE / Li-r for Windows (portable)
==================================

Quick start
-----------
1. Extract the whole zip to a writable folder.
2. Double-click start-recorder.bat to open the graphical recorder.
3. Choose source (primary display / region / window), FPS, optional duration and audio.
4. Click "Start Recording"; use Pause/Resume and Stop at any time.
5. The output file path is editable; "Browse..." opens the Windows save dialog.

Graphical recorder features
---------------------------
- Native Win32 window built from our own Rust code (no third-party crate, no WebView).
- Source: any enumerated display (display:<id> / primary), virtual-desktop region (X/Y/W/H), or a visible top-level window.
- FPS 1..=120, optional auto-stop duration, MP4 or MKV container.
- Audio: none, system sound (WASAPI loopback), microphone (WASAPI capture), or both.
  Multi-channel WASAPI formats are downmixed to stereo/mono via WAVEFORMATEXTENSIBLE channel mask.
- Selecting audio switches the container to MKV (PCM S16LE audio tracks).
- Start / Pause / Resume / Stop; live elapsed time, FPS, frame and byte counters.
- "Screenshot" button captures the currently selected source (primary / region / window) via a save
  dialog in PNG, JPEG or BMP format (self-developed encoders, no third-party image library);
  available while idle and while recording.
- Save dialog and "Open folder" button.

Legacy batch recorder (CLI wrapper)
-----------------------------------
record-screen.bat prompts for seconds and FPS and calls:
  rsre.exe record --source primary --fps 20 --duration 10 --output rsre-recording.mp4

Command line
------------
rsre.exe capabilities
rsre.exe displays
rsre.exe windows
rsre.exe record --source primary --fps 20 --duration 10 --output demo.mp4
rsre.exe record --source region:0,0,640,360 --fps 20 --duration 5 --output region.mp4
rsre.exe record --source window:<id> --fps 20 --duration 5 --output window.mp4
rsre.exe record --source primary --fps 20 --duration 10 --audio system --output system.mkv
rsre.exe record --source primary --fps 20 --duration 10 --audio microphone --output mic.mkv
rsre.exe screenshot --source primary --output shot.png
rsre.exe screenshot --source region:0,0,640,360 --cursor hidden --jpeg-quality 90 --output region.jpg
rsre.exe screenshot --source window:<id> --output window.bmp
rsre.exe annotate --source primary --output annotated.png --op "rect:20,20,300,120,#FF3B30,4,false" --op "arrow:340,140,760,80,#FFCC00,6" --op "text:24,170,3,#FFFFFF,Hello RSRE!"
rsre-gui.exe --help
rsre-gui.exe --version

What works now
--------------
- Native Windows display capture through GDI BitBlt (BGRA8), enumerating all monitors (primary first).
- Virtual-desktop region capture and top-level window capture (PrintWindow PW_RENDERFULLCONTENT first, fallback PrintWindow(0)/BitBlt).
- Software cursor compositing when CursorMode::Visible is requested (CLI --cursor visible; GUI capture path as exposed).
- Built-in H.264 Baseline encoder and MP4/MKV muxers with no third-party runtime DLLs.
- WASAPI shared-mode system loopback and default microphone capture (PCM S16LE in MKV).
- Synthetic source and synthetic PCM audio for testing.
- Screenshot capture (PNG/JPEG/BMP) through CLI, C ABI (rsre_screenshot) and GUI.
- CLI/C/Python annotation pipeline (rect, ellipse, line, arrow, text, number, mosaic, highlight, redact) via `rsre annotate --op` / `rsre_annotate_screenshot`. ASCII text uses the built-in vector font; Chinese/non-ASCII text uses Windows GDI system fonts (Microsoft YaHei UI / SimSun). The GUI screenshot button saves the raw capture; interactive annotation editing in the GUI is not implemented yet.

Known limitations
-----------------
- Multi-monitor capture enumerates displays, but has not yet been manually verified on a real multi-monitor Windows desktop.
- Window capture relies on PrintWindow; if the target app ignores it, the fallback BitBlt captures the screen rectangle (may include occluding windows). Window resize stops recording instead of rebuilding the encoder.
- Audio uses the Windows default render/capture endpoints; selecting a specific device is not implemented.
- Audio tracks are PCM S16LE and require MKV; MP4 audio (AAC) is not implemented.
- DXGI Desktop Duplication / Windows Graphics Capture are not implemented; GDI is used.
- Cursor is software-composited in the capture bitmap; no hardware cursor metadata track.
- The GUI does not provide an on-screen region selection overlay; enter region coordinates manually.
- The binaries are not code-signed, so Windows SmartScreen may ask for confirmation.
- The GUI screenshot button saves raw captures; annotations are available from the CLI/API for
  now (no interactive GUI annotation canvas, color emoji font, scrolling capture, OCR,
  history manager or cloud sharing yet). `--font PATH` is rejected on Windows because GDI selects system fonts. Windows capture requires even region dimensions
  (GDI backend crops at most one edge pixel for 4:2:0-safe geometry; GUI validates this).
