// PROTOTYPE: libmpv for main.blood, set up as src/player.rs does it: the same options, the same
// in-memory pictures at the window's size, drawn on a thread of their own.
#include <mpv/client.h>
#include <mpv/render.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <threads.h>

// Blood's `ui`: queues an event for the window from any thread, which wakes its loop.
uint64_t blood_ui_post_event(uint64_t host, uint64_t kind, uint64_t mods, int64_t a, int64_t b);
enum { PICTURE_READY = 1000 };

typedef struct { uint8_t *rgba; size_t cap; uint32_t w, h; } Picture;

typedef struct {
    mpv_handle *mpv;
    mpv_render_context *render;
    thrd_t painter;
    mtx_t lock;
    cnd_t changed;
    uint64_t host;
    bool due, stop, fresh;
    uint32_t w, h;
    Picture painting, newest, showing;
} Video;

static Video *of(uint64_t v) { return (Video *)(uintptr_t)v; }

static void picture_due(void *ctx) {
    Video *v = ctx;
    mtx_lock(&v->lock);
    v->due = true;
    cnd_signal(&v->changed);
    mtx_unlock(&v->lock);
}

static int paint(void *ctx) {
    Video *v = ctx;
    uint32_t drawn_w = 0, drawn_h = 0;
    for (;;) {
        mtx_lock(&v->lock);
        while (!v->due && !v->stop) cnd_wait(&v->changed, &v->lock);
        if (v->stop) { mtx_unlock(&v->lock); return 0; }
        v->due = false;
        uint32_t w = v->w, h = v->h;
        mtx_unlock(&v->lock);

        bool fresh = mpv_render_context_update(v->render) & MPV_RENDER_UPDATE_FRAME;
        if (!fresh && w == drawn_w && h == drawn_h) continue;
        drawn_w = w; drawn_h = h;
        size_t stride = (size_t)w * 4, len = stride * h;
        if (v->painting.cap < len) {
            free(v->painting.rgba);
            v->painting.rgba = malloc(len);
            if (!v->painting.rgba) abort();
            v->painting.cap = len;
        }
        int size[2] = { (int)w, (int)h };
        mpv_render_param params[] = {
            { MPV_RENDER_PARAM_SW_SIZE, size },
            { MPV_RENDER_PARAM_SW_FORMAT, "rgb0" },
            { MPV_RENDER_PARAM_SW_STRIDE, &stride },
            { MPV_RENDER_PARAM_SW_POINTER, v->painting.rgba },
            { 0 },
        };
        if (mpv_render_context_render(v->render, params) < 0) continue;
        // mpv leaves the fourth byte undefined; Blood reads it as alpha.
        for (size_t i = 3; i < len; i += 4) v->painting.rgba[i] = 255;
        v->painting.w = w; v->painting.h = h;

        mtx_lock(&v->lock);
        Picture done = v->painting; v->painting = v->newest; v->newest = done;
        bool waiting = v->fresh;
        v->fresh = true;
        mtx_unlock(&v->lock);
        if (!waiting) blood_ui_post_event(v->host, PICTURE_READY, 0, 0, 0);
    }
}

void video_close(uint64_t video) {
    Video *v = of(video);
    mtx_lock(&v->lock);
    v->stop = true;
    cnd_signal(&v->changed);
    mtx_unlock(&v->lock);
    thrd_join(v->painter, NULL);
    mpv_render_context_free(v->render);
    mpv_terminate_destroy(v->mpv);
    free(v->painting.rgba); free(v->newest.rgba); free(v->showing.rgba);
    free(v);
}

uint64_t video_open(const char *path, uint64_t host) {
    Video *v = calloc(1, sizeof *v);
    if (!v) return 0;
    mtx_init(&v->lock, mtx_plain);
    cnd_init(&v->changed);
    v->w = 1280; v->h = 800;
    v->host = host;
    v->mpv = mpv_create();
    if (!v->mpv) return 0;
    const char *options[][2] = {
        { "vo", "libmpv" }, { "hwdec", "auto-copy-safe" }, { "audio-client-name", "Blood player" },
        { "osd-level", "0" }, { "ytdl", "no" }, { "volume-max", "100" }, { "volume", "100" },
    };
    for (size_t i = 0; i < sizeof options / sizeof *options; i++)
        mpv_set_option_string(v->mpv, options[i][0], options[i][1]);
    mpv_render_param params[] = { { MPV_RENDER_PARAM_API_TYPE, MPV_RENDER_API_TYPE_SW }, { 0 } };
    int code = mpv_initialize(v->mpv);
    if (code >= 0) code = mpv_render_context_create(&v->render, v->mpv, params);
    if (code < 0) { fprintf(stderr, "libmpv: %s\n", mpv_error_string(code)); return 0; }
    mpv_render_context_set_update_callback(v->render, picture_due, v);
    thrd_create(&v->painter, paint, v);
    mpv_command_async(v->mpv, 0, (const char *[]){ "loadfile", path, NULL });
    return (uint64_t)(uintptr_t)v;
}

void video_size(uint64_t video, uint32_t w, uint32_t h) {
    Video *v = of(video);
    mtx_lock(&v->lock);
    if (w && h && (w != v->w || h != v->h)) {
        v->w = w; v->h = h; v->due = true;
        cnd_signal(&v->changed);
    }
    mtx_unlock(&v->lock);
}

// The newest picture not taken yet, or NULL. It stays valid until the next call.
const uint8_t *video_frame(uint64_t video, uint32_t *size, size_t n) {
    (void)n;
    Video *v = of(video);
    mtx_lock(&v->lock);
    bool fresh = v->fresh;
    if (fresh) {
        Picture taken = v->newest; v->newest = v->showing; v->showing = taken;
        v->fresh = false;
    }
    mtx_unlock(&v->lock);
    size[0] = v->showing.w; size[1] = v->showing.h;
    return fresh ? v->showing.rgba : NULL;
}

void video_toggle(uint64_t video) {
    mpv_command_async(of(video)->mpv, 0, (const char *[]){ "cycle", "pause", NULL });
}

void video_skip(uint64_t video, int32_t seconds) {
    char by[16];
    snprintf(by, sizeof by, "%d", seconds);
    mpv_command_async(of(video)->mpv, 0, (const char *[]){ "seek", by, NULL });
}
