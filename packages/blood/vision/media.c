/* The two parts of OpenCV that the service needs for the same pixels as Python: `VideoCapture`
 * over FFmpeg (`cap_ffmpeg_impl.hpp` of 4.11) and `resize` with `INTER_LANCZOS4`. */
#define _POSIX_C_SOURCE 200809L

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/avutil.h>
#include <libswscale/swscale.h>
#include <limits.h>
#include <math.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define TIMEOUT_MS 30000
#define READ_ATTEMPTS 4096
#define DECODE_ATTEMPTS 64

typedef struct {
    AVFormatContext *format;
    AVCodecContext *codec;
    AVStream *stream;
    AVFrame *picture;
    AVFrame *bgr;
    AVPacket *packet;
    struct SwsContext *scaler;
    int index;
    int64_t picture_pts;
    int64_t frame_number;
    int64_t first_frame_number;
    int64_t deadline_ms;
} Video;

static int64_t now_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

/* A stream that stops sending must not hold its reader for ever. */
static int interrupted(void *opaque) {
    Video *video = opaque;
    return video->deadline_ms != 0 && now_ms() > video->deadline_ms;
}

static void set_up(void) {
    avformat_network_init();
    av_log_set_level(AV_LOG_ERROR);
}

static double ratio(AVRational r) { return r.num == 0 || r.den == 0 ? 0.0 : (double)r.num / (double)r.den; }

/* No video has so many frames. Pictures and streams without a time can give such numbers. */
static int64_t whole(double value) {
    if (value > -1e15 && value < 1e15) return (int64_t)value;
    return value < 0 ? -1000000000000000 : 1000000000000000;
}

static double fps_of(const Video *video) {
    double fps = ratio(video->stream->avg_frame_rate);
    if (fps < 0.000025) fps = ratio(av_guess_frame_rate(video->format, video->stream, NULL));
    if (fps < 0.000025) fps = 1.0 / ratio(video->stream->time_base);
    return fps;
}

static int64_t total_of(const Video *video) {
    int64_t frames = video->stream->nb_frames;
    if (frames == 0) {
        double seconds = (double)video->format->duration / (double)AV_TIME_BASE;
        if (seconds < 0.000025) seconds = (double)video->stream->duration * ratio(video->stream->time_base);
        frames = whole(floor(seconds * fps_of(video) + 0.5));
    }
    return frames;
}

static int64_t number_of(const Video *video, int64_t pts) {
    double seconds = ((double)pts - (double)video->stream->start_time) * ratio(video->stream->time_base);
    return whole(fps_of(video) * seconds + 0.5);
}

static void video_free(Video *video) {
    sws_freeContext(video->scaler);
    av_frame_free(&video->picture);
    av_frame_free(&video->bgr);
    av_packet_free(&video->packet);
    avcodec_free_context(&video->codec);
    avformat_close_input(&video->format);
    free(video);
}

static int open_decoder(Video *video, AVStream *stream) {
    const AVCodecParameters *parameters = stream->codecpar;
    const AVCodec *codec = avcodec_find_decoder(parameters->codec_id);
    if (!codec) return 0;
    video->codec = avcodec_alloc_context3(codec);
    if (!video->codec) return 0;
    /* Several clips are read at once. More threads for each cost processor time and memory. */
    video->codec->thread_count = 1;
    if (avcodec_parameters_to_context(video->codec, parameters) < 0) return 0;
    if (avcodec_open2(video->codec, codec, NULL) < 0) return 0;
    if (parameters->width) video->codec->width = parameters->width;
    if (parameters->height) video->codec->height = parameters->height;
    return 1;
}

uint64_t vs_open(const uint8_t *path, size_t length) {
    static pthread_once_t once = PTHREAD_ONCE_INIT;
    pthread_once(&once, set_up);

    char *name = malloc(length + 1);
    Video *video = calloc(1, sizeof(Video));
    if (!name || !video) goto fail;
    memcpy(name, path, length);
    name[length] = 0;
    video->first_frame_number = -1;
    video->picture_pts = AV_NOPTS_VALUE;
    video->picture = av_frame_alloc();
    video->bgr = av_frame_alloc();
    video->packet = av_packet_alloc();
    video->format = avformat_alloc_context();
    if (!video->picture || !video->bgr || !video->packet || !video->format) goto fail;
    video->format->interrupt_callback.callback = interrupted;
    video->format->interrupt_callback.opaque = video;
    video->deadline_ms = now_ms() + TIMEOUT_MS;
    if (avformat_open_input(&video->format, name, NULL, NULL) < 0) goto fail;
    if (avformat_find_stream_info(video->format, NULL) < 0) goto fail;

    for (unsigned i = 0; i < video->format->nb_streams; i++) {
        AVStream *stream = video->format->streams[i];
        if (stream->codecpar->codec_type != AVMEDIA_TYPE_VIDEO) continue;
        if (!open_decoder(video, stream)) goto fail;
        video->stream = stream;
        video->index = (int)i;
        break;
    }
    if (!video->stream) goto fail;
    video->deadline_ms = 0;
    free(name);
    return (uint64_t)(uintptr_t)video;

fail:
    free(name);
    if (video) video_free(video);
    return 0;
}

void vs_close(uint64_t handle) { video_free((Video *)(uintptr_t)handle); }

double vs_fps(uint64_t handle) { return fps_of((const Video *)(uintptr_t)handle); }

int64_t vs_frame_count(uint64_t handle) { return total_of((const Video *)(uintptr_t)handle); }

static int grab(Video *video) {
    int reads = 0, decodes = 0, valid;
    video->picture_pts = AV_NOPTS_VALUE;
    video->deadline_ms = now_ms() + TIMEOUT_MS;
    valid = avcodec_receive_frame(video->codec, video->picture) >= 0;

    while (!valid) {
        av_packet_unref(video->packet);
        if (interrupted(video)) break;
        int result = av_read_frame(video->format, video->packet);
        if (result == AVERROR(EAGAIN)) continue;
        if (result == AVERROR_EOF) {
            /* An empty packet drains the frames that the decoder still holds. */
            video->packet->data = NULL;
            video->packet->size = 0;
            video->packet->stream_index = video->index;
        }
        if (video->packet->stream_index != video->index) {
            av_packet_unref(video->packet);
            if (++reads > READ_ATTEMPTS) break;
            continue;
        }
        if (avcodec_send_packet(video->codec, video->packet) < 0) break;
        result = avcodec_receive_frame(video->codec, video->picture);
        if (result >= 0) valid = 1;
        else if (result != AVERROR(EAGAIN) && ++decodes > DECODE_ATTEMPTS) break;
    }

    if (valid) {
        int64_t pts = video->picture->pts;
        video->picture_pts = pts != AV_NOPTS_VALUE && pts != 0 ? pts : video->picture->pkt_dts;
        video->frame_number++;
        if (video->first_frame_number < 0) video->first_frame_number = number_of(video, video->picture_pts);
    }
    video->deadline_ms = 0;
    return valid;
}

void vs_seek(uint64_t handle, int64_t wanted) {
    Video *video = (Video *)(uintptr_t)handle;
    int64_t total = total_of(video);
    if (wanted > total) wanted = total;
    int delta = 16;
    if (video->first_frame_number < 0 && total > 1) grab(video);

    for (;;) {
        int64_t from = wanted - delta > 0 ? wanted - delta : 0;
        double seconds = (double)from / fps_of(video);
        int64_t stamp = video->stream->start_time + whole(seconds / ratio(video->stream->time_base) + 0.5);
        if (total > 1) av_seek_frame(video->format, video->index, stamp, AVSEEK_FLAG_BACKWARD);
        avcodec_flush_buffers(video->codec);
        if (wanted <= 0) {
            video->frame_number = 0;
            break;
        }
        grab(video);
        if (wanted == 1) {
            video->frame_number = 1;
            break;
        }
        video->frame_number = number_of(video, video->picture_pts) - video->first_frame_number;
        if (video->frame_number < 0 || video->frame_number > wanted - 1) {
            if (from == 0 || delta >= INT_MAX / 4) break;
            delta = delta < 16 ? delta * 2 : delta * 3 / 2;
            continue;
        }
        while (video->frame_number < wanted - 1) {
            if (!grab(video)) break;
        }
        video->frame_number++;
        break;
    }
}

/* OpenCV scales by the size of the decoder, which is that of the picture in whole blocks. When a
 * stream changes its resolution, the decoder can be ahead of the picture. Its size would then lead
 * out of the memory of the picture. */
static int scaled(int coded, int shown) { return coded >= shown && coded - shown < 16 ? coded : shown; }

/* `read` of OpenCV: decodes the next frame and converts it. Returns 0 at the end. */
int32_t vs_read(uint64_t handle, uint32_t *width, uint32_t *height) {
    Video *video = (Video *)(uintptr_t)handle;
    if (!grab(video) || !video->picture->data[0]) return 0;

    const AVFrame *picture = video->picture;
    int full_width = scaled(video->codec->coded_width, picture->width);
    int full_height = scaled(video->codec->coded_height, picture->height);
    /* This keeps the scaler as long as the size and the format stay the same. */
    video->scaler = sws_getCachedContext(video->scaler, full_width, full_height, picture->format, full_width,
                                         full_height, AV_PIX_FMT_BGR24, SWS_BICUBIC, NULL, NULL, NULL);
    if (!video->scaler) return 0;
    if (!video->bgr->data[0] || video->bgr->width != full_width || video->bgr->height != full_height) {
        av_frame_unref(video->bgr);
        video->bgr->format = AV_PIX_FMT_BGR24;
        video->bgr->width = full_width;
        video->bgr->height = full_height;
        if (av_frame_get_buffer(video->bgr, 32) != 0) return 0;
    }
    if (sws_scale(video->scaler, (const uint8_t *const *)picture->data, picture->linesize, 0, picture->height,
                  video->bgr->data, video->bgr->linesize) <= 0) return 0;
    const AVCodecParameters *parameters = video->stream->codecpar;
    *width = (uint32_t)(parameters->width < full_width ? parameters->width : full_width);
    *height = (uint32_t)(parameters->height < full_height ? parameters->height : full_height);
    return 1;
}

/* Copies the frame of the last `vs_read` into `pixels`, without gaps between the rows. */
void vs_copy(uint64_t handle, uint8_t *pixels, size_t length, uint32_t width, uint32_t height) {
    const Video *video = (const Video *)(uintptr_t)handle;
    size_t stride = (size_t)width * 3;
    if (!video->bgr->data[0] || length < stride * height) return;
    for (size_t row = 0; row < height; row++)
        memcpy(pixels + row * stride, video->bgr->data[0] + row * (size_t)video->bgr->linesize[0], stride);
}

/* The weights of the eight pixels around a position `x` between the fourth and the fifth. */
static void lanczos4(float x, short *weights) {
    static const double s45 = 0.70710678118654752440084436210485;
    static const double cs[8][2] = {{1, 0}, {-s45, -s45}, {0, 1}, {s45, -s45}, {-1, 0}, {s45, s45}, {0, -1}, {-s45, s45}};
    float coefficients[8], sum = 0;
    double y0 = -(x + 3) * 3.1415926535897932384626433832795 * 0.25, s0 = sin(y0), c0 = cos(y0);
    for (int i = 0; i < 8; i++) {
        float near = x + 3 - i;
        if (fabsf(near) >= 1e-6f) {
            double y = -near * 3.1415926535897932384626433832795 * 0.25;
            coefficients[i] = (float)((cs[i][0] * s0 + cs[i][1] * c0) / (y * y));
        } else {
            coefficients[i] = 1e30f;
        }
        sum += coefficients[i];
    }
    sum = 1.f / sum;
    for (int i = 0; i < 8; i++) {
        float scaled = coefficients[i] * sum * 2048;
        long value = lrintf(scaled);
        weights[i] = (short)(value < SHRT_MIN ? SHRT_MIN : value > SHRT_MAX ? SHRT_MAX : value);
    }
}

/* For each target position, the first of its eight source pixels and their weights. */
static void axis(int source, int target, int *first, short *weights) {
    double scale = 1. / ((double)target / source);
    for (int at = 0; at < target; at++) {
        float position = (float)((at + 0.5) * scale - 0.5);
        int whole = (int)floorf(position);
        lanczos4(position - whole, weights + at * 8);
        first[at] = whole - 3;
    }
}

static int within(int index, int length) { return index < 0 ? 0 : index >= length ? length - 1 : index; }

/* `cv2.resize(..., interpolation=cv2.INTER_LANCZOS4)` of packed pixels of three bytes. */
void vs_resize(const uint8_t *source, size_t source_length, uint32_t source_width, uint32_t source_height,
               uint8_t *target, size_t target_length, uint32_t width, uint32_t height) {
    int sw = (int)source_width, sh = (int)source_height, dw = (int)width, dh = (int)height;
    if (source_length < (size_t)sw * sh * 3 || target_length < (size_t)dw * dh * 3 || sw <= 0 || sh <= 0) return;
    int *columns = malloc(sizeof(int) * dw), *rows = malloc(sizeof(int) * dh);
    short *across = malloc(sizeof(short) * 8 * dw), *down = malloc(sizeof(short) * 8 * dh);
    /* One horizontally scaled row for each of the eight that a target row mixes. */
    int *lines = malloc(sizeof(int) * (size_t)dw * 3 * 8);
    int held[8];
    if (columns && rows && across && down && lines) {
        axis(sw, dw, columns, across);
        axis(sh, dh, rows, down);
        for (int k = 0; k < 8; k++) held[k] = -1;
        for (int y = 0; y < dh; y++) {
            const int *mixed[8];
            for (int k = 0; k < 8; k++) {
                int row = within(rows[y] + k, sh), slot = row % 8;
                int *line = lines + (size_t)slot * dw * 3;
                if (held[slot] != row) {
                    const uint8_t *pixels = source + (size_t)row * sw * 3;
                    for (int x = 0; x < dw; x++) {
                        int values[3] = {0, 0, 0};
                        for (int j = 0; j < 8; j++) {
                            const uint8_t *pixel = pixels + within(columns[x] + j, sw) * 3;
                            for (int c = 0; c < 3; c++) values[c] += pixel[c] * across[x * 8 + j];
                        }
                        for (int c = 0; c < 3; c++) line[x * 3 + c] = values[c];
                    }
                    held[slot] = row;
                }
                mixed[k] = line;
            }
            uint8_t *out = target + (size_t)y * dw * 3;
            for (int x = 0; x < dw * 3; x++) {
                int value = 0;
                for (int k = 0; k < 8; k++) value += mixed[k][x] * down[y * 8 + k];
                value = (value + (1 << 21)) >> 22;
                out[x] = (uint8_t)(value < 0 ? 0 : value > 255 ? 255 : value);
            }
        }
    }
    free(columns);
    free(rows);
    free(across);
    free(down);
    free(lines);
}
