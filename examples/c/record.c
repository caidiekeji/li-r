/* C example: record a synthetic desktop using the RSRE C ABI.
 * Build (from the repository root):
 *   cc -std=c11 -Iinclude examples/c/record.c -Ltarget/debug -lrsre \
 *      -Wl,-rpath,"$PWD/target/debug" -o rsre_record_c
 * Run:
 *   ./rsre_record_c /tmp/out.mp4 1.0
 */
#define _DEFAULT_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "rsre.h"

static void print_error(const char *what, int32_t code) {
    fprintf(stderr, "%s failed: %s (%d): %s\n", what,
            rsre_error_name(code), code,
            rsre_last_error_message());
}

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: %s OUTPUT [SECONDS]\n", argv[0]);
        return 2;
    }
    const char *output = argv[1];
    double seconds = argc > 2 ? atof(argv[2]) : 1.0;
    rsre_config cfg;
    if (rsre_config_init(&cfg) != 0) {
        fprintf(stderr, "rsre_config_init failed\n");
        return 1;
    }
    cfg.output_path = output;
    cfg.container = RSRE_CONTAINER_MP4;
    cfg.capture_kind = RSRE_CAPTURE_SYNTHETIC;
    cfg.width = 320;
    cfg.height = 180;
    cfg.fps = 20;
    cfg.title = "rsre C example";
    cfg.log_level = RSRE_LOG_INFO;

    rsre_engine *engine = rsre_engine_create(&cfg);
    if (!engine) {
        print_error("create", rsre_last_error_code());
        return 1;
    }
    int32_t status = rsre_engine_start(engine);
    if (status != 0) {
        print_error("start", status);
        rsre_engine_destroy(engine);
        return 1;
    }
    printf("state after start: %d\n", rsre_engine_state(engine));
    usleep((useconds_t)(seconds * 1e6));

    char event_buf[4096];
    int event_count = 0;
    while (rsre_engine_poll_event(engine, event_buf, sizeof(event_buf)) == 1) {
        event_count++;
    }
    rsre_summary summary;
    memset(&summary, 0, sizeof(summary));
    status = rsre_engine_stop(engine, &summary);
    if (status != 0) {
        print_error("stop", status);
        rsre_engine_destroy(engine);
        return 1;
    }
    printf("frames_encoded=%llu duration_ms=%llu dropped=%llu bytes=%llu segments=%llu events=%d\n",
           (unsigned long long)summary.frames_encoded,
           (unsigned long long)summary.duration_ms,
           (unsigned long long)summary.frames_dropped,
           (unsigned long long)summary.bytes_written,
           (unsigned long long)summary.segments,
           event_count);
    char metrics[8192];
    int64_t n = rsre_engine_metrics_json(engine, metrics, sizeof(metrics));
    if (n > 0) {
        printf("metrics: %s\n", metrics);
    }
    rsre_engine_destroy(engine);
    printf("version: %s\n", rsre_version());
    return 0;
}
