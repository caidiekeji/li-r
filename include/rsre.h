/*
 * rsre.h — C ABI for the RSRE / Li-rp self-developed screen recording engine.
 *
 * Thread-safety: an rsre_engine handle is internally synchronized; calls on the same handle
 * from multiple threads are serialized. Last-error state is per-thread.
 * Lifetime: destroy each handle exactly once with rsre_engine_destroy. Using a handle after
 * destruction is undefined behavior. Strings passed in are copied during the call; they must
 * remain valid until the function returns.
 * Return convention: operation functions return 0 on success or a positive rsre_error_code
 * value (see RSRE_ERR_*). -1 indicates a NULL/panic-level misuse. String/data functions return
 * the number of bytes written including the trailing NUL, or a negative value -required when
 * the buffer is NULL or too small (retry with that many bytes).
 */
#ifndef RSRE_H
#define RSRE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define RSRE_OK 0

/* Error codes (stable numeric values, mirrored from Rust ErrorCode). */
#define RSRE_ERR_INVALID_CONFIG 1000
#define RSRE_ERR_CAPTURE_UNAVAILABLE 1001
#define RSRE_ERR_PERMISSION_DENIED 1002
#define RSRE_ERR_SOURCE_NOT_FOUND 1003
#define RSRE_ERR_DEVICE_LOST 1004
#define RSRE_ERR_TIMEOUT 1005
#define RSRE_ERR_BACKEND_UNSUPPORTED 1006
#define RSRE_ERR_INVALID_REGION 1007
#define RSRE_ERR_ENCODER_UNSUPPORTED 2000
#define RSRE_ERR_ENCODER_INIT 2001
#define RSRE_ERR_ENCODER_FAILED 2002
#define RSRE_ERR_MUX_UNSUPPORTED 3000
#define RSRE_ERR_MUX_IO 3001
#define RSRE_ERR_MUX_INVALID_TRACK 3002
#define RSRE_ERR_MUX_FINALIZED 3003
#define RSRE_ERR_DISK_FULL 3004
#define RSRE_ERR_INVALID_STATE 4000
#define RSRE_ERR_ALREADY_STARTED 4001
#define RSRE_ERR_NOT_STARTED 4002
#define RSRE_ERR_STOP_TIMEOUT 4003
#define RSRE_ERR_AUDIO_UNAVAILABLE 5000
#define RSRE_ERR_AUDIO_FORMAT 5001
#define RSRE_ERR_INVALID_FRAME 6000
#define RSRE_ERR_IO 7000
#define RSRE_ERR_INTERNAL 9000

/* rsre_config.container */
#define RSRE_CONTAINER_MP4 0
#define RSRE_CONTAINER_MKV 1
#define RSRE_CONTAINER_WEBM 2 /* accepted by config parsing, rejected at start with RSRE_ERR_MUX_UNSUPPORTED */

/* rsre_config.capture_kind */
#define RSRE_CAPTURE_PRIMARY 0
#define RSRE_CAPTURE_SYNTHETIC 1
#define RSRE_CAPTURE_DISPLAY 2
#define RSRE_CAPTURE_WINDOW 3
#define RSRE_CAPTURE_REGION 4         /* region on primary display */
#define RSRE_CAPTURE_REGION_DISPLAY 5 /* region on display_id */

/* rsre_config.cursor */
#define RSRE_CURSOR_VISIBLE 0
#define RSRE_CURSOR_HIDDEN 1

/* rsre_config.overflow_policy */
#define RSRE_POLICY_DROP_OLDEST 0
#define RSRE_POLICY_COALESCE_DIRTY 1
#define RSRE_POLICY_BACKPRESSURE 2

/* rsre_config.mp4_mode */
#define RSRE_MP4_FRAGMENTED 0
#define RSRE_MP4_FASTSTART 1

/* rsre_config.audio_mode */
#define RSRE_AUDIO_DISABLED 0
#define RSRE_AUDIO_SYNTHETIC 1
#define RSRE_AUDIO_SYSTEM 2
#define RSRE_AUDIO_MICROPHONE 3
#define RSRE_AUDIO_SYSTEM_AND_MICROPHONE 4

/* rsre_config.log_level */
#define RSRE_LOG_ERROR 0
#define RSRE_LOG_WARN 1
#define RSRE_LOG_INFO 2
#define RSRE_LOG_DEBUG 3
#define RSRE_LOG_TRACE 4

/* rsre_engine_state() */
#define RSRE_STATE_IDLE 0
#define RSRE_STATE_RECORDING 1
#define RSRE_STATE_PAUSED 2
#define RSRE_STATE_STOPPING 3
#define RSRE_STATE_ERROR 4

typedef struct rsre_config {
    uint32_t struct_size;       /* must be sizeof(rsre_config); set by rsre_config_init */
    const char *output_path;    /* NULL keeps default "recording.mp4" */
    int32_t container;          /* RSRE_CONTAINER_* */
    int32_t capture_kind;       /* RSRE_CAPTURE_* */
    uint32_t width;             /* synthetic width (0 -> 1280) */
    uint32_t height;            /* synthetic height (0 -> 720) */
    uint32_t display_id;
    uint64_t window_id;
    int32_t region_x;
    int32_t region_y;
    uint32_t region_w;
    uint32_t region_h;
    int32_t has_region;         /* non-zero turns any capture_kind into REGION on display_id */
    const char *display_name;   /* X11 DISPLAY override such as ":99.0", or NULL */
    uint32_t fps;               /* default 60 */
    uint32_t bitrate_bps;       /* default 8000000, allowed range 2–20 Mbps */
    uint32_t keyframe_ms;       /* default 2000 */
    int32_t cursor;             /* RSRE_CURSOR_* */
    int32_t queue_capacity;     /* default 3 */
    int32_t overflow_policy;    /* RSRE_POLICY_* */
    uint32_t max_frame_age_ms;  /* default 100 */
    int32_t mp4_mode;           /* RSRE_MP4_* */
    uint32_t fragment_ms;       /* default 500 */
    uint32_t interleave_ms;     /* default 200 (max 2000) */
    int32_t audio_mode;         /* RSRE_AUDIO_* (PCM S16LE only; MKV for audio) */
    uint32_t sample_rate;       /* default 48000 */
    int32_t channels;           /* default 2 */
    int32_t aec;                /* echo cancellation for SYSTEM_AND_MICROPHONE */
    int32_t separate_tracks;    /* separate system/microphone MKV tracks */
    float system_gain;
    float microphone_gain;
    uint64_t segment_max_ms;    /* 0 = no duration segmentation */
    uint64_t segment_max_bytes; /* 0 = no size segmentation */
    const char *title;
    int32_t log_level;          /* RSRE_LOG_* */
    const char *log_file;
    int32_t log_sensitive;
    const char *diagnostics_dir;
} rsre_config;

typedef struct rsre_summary {
    uint64_t frames_encoded;
    uint64_t duration_ms;
    uint64_t frames_dropped;
    uint64_t bytes_written;
    uint64_t segments;
    int32_t error_code;
} rsre_summary;

typedef struct rsre_engine rsre_engine;

int32_t rsre_config_init(rsre_config *cfg);
const char *rsre_version(void);

rsre_engine *rsre_engine_create(const rsre_config *cfg);
void rsre_engine_destroy(rsre_engine *engine);

int32_t rsre_engine_start(rsre_engine *engine);
int32_t rsre_engine_pause(rsre_engine *engine);
int32_t rsre_engine_resume(rsre_engine *engine);
int32_t rsre_engine_stop(rsre_engine *engine, rsre_summary *out_summary);
int32_t rsre_engine_state(rsre_engine *engine);

int64_t rsre_engine_metrics_json(rsre_engine *engine, char *buf, size_t cap);
int64_t rsre_engine_last_summary_json(rsre_engine *engine, char *buf, size_t cap);
int64_t rsre_engine_poll_event(rsre_engine *engine, char *buf, size_t cap);
int32_t rsre_engine_export_diagnostics(rsre_engine *engine, const char *dir);

/* One-shot screenshot: PNG/JPEG/BMP chosen by output_path extension. timeout_ms 0 -> 5000,
 * jpeg_quality 0 -> 90. Returns RSRE_OK or RSRE_ERR_*. Summary JSON is then available from
 * rsre_screenshot_last_summary_json (same -required buffer convention as other JSON getters). */
int32_t rsre_screenshot(const rsre_config *cfg, const char *output_path, uint32_t timeout_ms,
                        int32_t jpeg_quality);
/* Annotated screenshot: ops_text contains one annotation spec per line (rect:, arrow:, text:,
 * number:, mosaic:, highlight:, redact:, ellipse:, line:), same syntax as CLI --op. */
int32_t rsre_annotate_screenshot(const rsre_config *cfg, const char *output_path, uint32_t timeout_ms,
                                 int32_t jpeg_quality, const char *ops_text);
int64_t rsre_screenshot_last_summary_json(char *buf, size_t cap);

int32_t rsre_last_error_code(void);
const char *rsre_last_error_message(void);
const char *rsre_error_name(int32_t code);

#ifdef __cplusplus
}
#endif

#endif /* RSRE_H */
