// Records PulseAudio monitors and notes when each frame leaves the sink.
// Usage: monrec SECONDS OUT_DIR SINK...
// NAME@SINK@LEFT,RIGHT records two channels of a sink with more channels.
// Writes SINK.f32 (stereo, 48 kHz) and SINK.idx with lines "frame now_us sink_us source_us".
// The clock is CLOCK_MONOTONIC_RAW, the one aiosendspin stamps audio with.
#include <pulse/pulseaudio.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

typedef struct { char name[128]; const char *sink, *map; FILE *raw, *idx; pa_stream *stream; } rec;

static pa_mainloop *loop;
static rec *recs;
static int count;
static const pa_sample_spec spec = {PA_SAMPLE_FLOAT32LE, 48000, 2};

static void on_read(pa_stream *s, size_t n, void *user) {
    static const char zeros[65536];
    rec *r = user;
    const void *data;
    while (pa_stream_readable_size(s) > 0) {
        if (pa_stream_peek(s, &data, &n) < 0 || n == 0) return;
        for (size_t done = 0, part; done < n; done += part) {
            part = data || n - done < sizeof zeros ? n - done : sizeof zeros;
            fwrite(data ? (const char *)data + done : zeros, 1, part, r->raw);
        }
        pa_stream_drop(s);
    }
}

// write_index is the next frame the server will deliver. For a monitor,
// sink_usec is how long after rendering that frame is heard.
static void on_timing(pa_stream *s, void *user) {
    rec *r = user;
    const pa_timing_info *t = pa_stream_get_timing_info(s);
    if (!t || t->write_index_corrupt) return;
    struct timeval now;
    pa_gettimeofday(&now);
    long long age = (long long)pa_timeval_diff(&now, &t->timestamp);
    struct timespec raw;
    clock_gettime(CLOCK_MONOTONIC_RAW, &raw);
    long long raw_us = raw.tv_sec * 1000000LL + raw.tv_nsec / 1000;
    fprintf(r->idx, "%lld %lld %llu %llu\n", (long long)(t->write_index / (int64_t)pa_frame_size(&spec)),
            raw_us - age, (unsigned long long)t->sink_usec,
            (unsigned long long)t->source_usec);
}

static void on_tick(pa_mainloop_api *a, pa_time_event *e, const struct timeval *tv, void *user) {
    for (int i = 0; i < count; i++) {
        pa_operation *o = NULL;
        if (pa_stream_get_state(recs[i].stream) == PA_STREAM_READY)
            o = pa_stream_update_timing_info(recs[i].stream, NULL, NULL);
        if (o) pa_operation_unref(o);
    }
    pa_context_rttime_restart(user, e, pa_rtclock_now() + 100000);
}

static void on_stream(pa_stream *s, void *user) {
    if (pa_stream_get_state(s) == PA_STREAM_FAILED) {
        fprintf(stderr, "stream %s failed\n", ((rec *)user)->name);
        pa_mainloop_quit(loop, 1);
    }
}

static void on_context(pa_context *c, void *user) {
    if (pa_context_get_state(c) == PA_CONTEXT_FAILED) pa_mainloop_quit(loop, 1);
    if (pa_context_get_state(c) != PA_CONTEXT_READY) return;
    for (int i = 0; i < count; i++) {
        char source[160];
        snprintf(source, sizeof source, "%s.monitor", recs[i].sink);
        pa_channel_map map;
        if (recs[i].map && !pa_channel_map_parse(&map, recs[i].map)) { pa_mainloop_quit(loop, 2); return; }
        pa_stream *s = pa_stream_new(c, recs[i].name, &spec, recs[i].map ? &map : NULL);
        pa_stream_set_read_callback(s, on_read, &recs[i]);
        pa_stream_set_latency_update_callback(s, on_timing, &recs[i]);
        pa_stream_set_state_callback(s, on_stream, &recs[i]);
        // 100 ms fragments; asking for less would shorten the players' own sink latency.
        pa_buffer_attr attr = {(uint32_t)-1, (uint32_t)-1, (uint32_t)-1, (uint32_t)-1, 38400};
        pa_stream_connect_record(s, source, &attr, PA_STREAM_DONT_MOVE | (recs[i].map ? PA_STREAM_NO_REMIX_CHANNELS : 0));
        recs[i].stream = s;
    }
    pa_context_rttime_new(c, pa_rtclock_now() + 100000, on_tick, c);
}

static void on_end(pa_mainloop_api *a, pa_time_event *e, const struct timeval *tv, void *user) {
    pa_mainloop_quit(loop, 0);
}

int main(int argc, char **argv) {
    if (argc < 4) return 2;
    count = argc - 3;
    recs = calloc(count, sizeof *recs);
    for (int i = 0; i < count; i++) {
        char path[512];
        char *sink = strchr(argv[3 + i], '@');
        if (sink) {
            *sink++ = 0;
            char *map = strchr(sink, '@');
            if (!map) return 2;
            *map++ = 0;
            recs[i].map = map;
        }
        recs[i].sink = sink ? sink : argv[3 + i];
        snprintf(recs[i].name, sizeof recs[i].name, "%s", argv[3 + i]);
        snprintf(path, sizeof path, "%s/%s.f32", argv[2], argv[3 + i]);
        recs[i].raw = fopen(path, "wb");
        snprintf(path, sizeof path, "%s/%s.idx", argv[2], argv[3 + i]);
        recs[i].idx = fopen(path, "w");
        if (!recs[i].raw || !recs[i].idx) return 2;
    }
    loop = pa_mainloop_new();
    pa_context *c = pa_context_new(pa_mainloop_get_api(loop), "monrec");
    pa_context_set_state_callback(c, on_context, NULL);
    pa_context_connect(c, NULL, PA_CONTEXT_NOFLAGS, NULL);
    pa_context_rttime_new(c, pa_rtclock_now() + atoi(argv[1]) * PA_USEC_PER_SEC, on_end, NULL);
    int ret = 1;
    pa_mainloop_run(loop, &ret);
    for (int i = 0; i < count; i++) { fclose(recs[i].raw); fclose(recs[i].idx); }
    return ret;
}
