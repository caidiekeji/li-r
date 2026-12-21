/* C example: capture one screenshot using the RSRE C ABI.
 * Build (from the repository root):
 *   cc -std=c11 -Iinclude examples/c/screenshot.c -Ltarget/debug -lrsre \
 *      -Wl,-rpath,"$PWD/target/debug" -o rsre_screenshot_c
 * Run:
 *   ./rsre_screenshot_c /tmp/shot.png
 */
#define _DEFAULT_SOURCE
#include <stdio.h>
#include <stdlib.h>

#include "rsre.h"

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: %s OUTPUT.png|jpg|bmp\n", argv[0]);
        return 2;
    }
    rsre_config cfg;
    if (rsre_config_init(&cfg) != 0) {
        fprintf(stderr, "rsre_config_init failed\n");
        return 1;
    }
    cfg.capture_kind = RSRE_CAPTURE_SYNTHETIC;
    cfg.width = 320;
    cfg.height = 180;
    cfg.cursor = RSRE_CURSOR_HIDDEN;

    int32_t status = rsre_screenshot(&cfg, argv[1], 5000, 90);
    if (status != RSRE_OK) {
        fprintf(stderr, "screenshot failed: %s (%d): %s\n", rsre_error_name(status),
                status, rsre_last_error_message());
        return 1;
    }
    char summary[1024];
    int64_t n = rsre_screenshot_last_summary_json(summary, sizeof(summary));
    if (n < 0) {
        fprintf(stderr, "summary buffer too small, need %lld bytes\n", (long long)-n);
        return 1;
    }
    printf("%s\n", summary);
    return 0;
}
