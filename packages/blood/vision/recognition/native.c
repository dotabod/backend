/* The calls into FreeType and Tesseract that need C: structures to fill and strings to end. */
#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_ADVANCES_H

#include <leptonica/allheaders.h>
#include <malloc.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <tesseract/capi.h>

/* A copy of `len` bytes that ends with a zero byte. */
static char *terminated(const uint8_t *text, size_t len) {
    char *copy = malloc(len + 1);
    if (copy) {
        if (len) memcpy(copy, text, len);
        copy[len] = 0;
    }
    return copy;
}

/* The next character of UTF-8 text that is known to be valid. */
static uint32_t next_character(const uint8_t *text, size_t len, size_t *at) {
    uint8_t first = text[(*at)++];
    if (first < 0x80) return first;
    int more = first >= 0xf0 ? 3 : first >= 0xe0 ? 2 : 1;
    uint32_t c = first & (0x3f >> more);
    while (more-- && *at < len) c = (c << 6) | (text[(*at)++] & 0x3f);
    return c;
}

/* The width of a glyph without hinting, in 64ths of a pixel. */
static long advance_of(FT_Face face, FT_UInt glyph) {
    FT_Fixed advance = 0;
    FT_Get_Advance(face, glyph, FT_LOAD_NO_HINTING, &advance);
    return (advance + 512) >> 10;
}

/* Draws `text` in white on black as Pillow's `ImageDraw.text` does at (20, 20), on a canvas 80
 * pixels wider than the text and `3 * size + 40` high. `length` is the width of the text in 64ths
 * of a pixel. Returns 0, or -1 if the font cannot be read or the canvas does not fit in `cap`. */
int32_t vr_text_render(const uint8_t *path, size_t path_len, int32_t size, const uint8_t *text,
                       size_t text_len, uint8_t *canvas, size_t cap, int32_t *width,
                       int32_t *height, int32_t *length) {
    FT_Library library;
    if (FT_Init_FreeType(&library)) return -1;
    char *file = terminated(path, path_len);
    FT_Face face;
    int32_t status = -1;
    if (file && !FT_New_Face(library, file, 0, &face) && !FT_Set_Pixel_Sizes(face, 0, size)) {
        long total = 0;
        for (size_t at = 0; at < text_len;) {
            total += advance_of(face, FT_Get_Char_Index(face, next_character(text, text_len, &at)));
        }
        int w = (int)(total / 64) + 80, h = size * 3 + 40;
        if ((size_t)w * h <= cap) {
            memset(canvas, 0, (size_t)w * h);
            int ascender = (face->size->metrics.ascender + 32) >> 6;
            long pen = 0;
            status = 0;
            for (size_t at = 0; at < text_len;) {
                FT_UInt glyph = FT_Get_Char_Index(face, next_character(text, text_len, &at));
                if (FT_Load_Glyph(face, glyph, FT_LOAD_DEFAULT | FT_LOAD_RENDER)) {
                    status = -1;
                    break;
                }
                FT_Bitmap *bitmap = &face->glyph->bitmap;
                int left = 20 + (int)((pen + 32) >> 6) + face->glyph->bitmap_left;
                int top = 20 + ascender - face->glyph->bitmap_top;
                for (unsigned r = 0; r < bitmap->rows; r++) {
                    for (unsigned c = 0; c < bitmap->width; c++) {
                        int x = left + c, y = top + r;
                        unsigned value = bitmap->buffer[r * bitmap->pitch + c];
                        if (x < 0 || x >= w || y < 0 || y >= h || !value) continue;
                        /* Pillow's blend of glyphs that overlap. */
                        unsigned below = canvas[y * w + x];
                        unsigned kept = below * (255 - value) + 128;
                        unsigned sum = value + (((kept >> 8) + kept) >> 8);
                        canvas[y * w + x] = sum > 255 ? 255 : sum;
                    }
                }
                pen += advance_of(face, glyph);
            }
            *width = w;
            *height = h;
            *length = (int32_t)total;
        }
    }
    free(file);
    FT_Done_FreeType(library);
    return status;
}

/* One engine reads the images of one batch, as one run of the `tesseract` program does. */
struct engine {
    TessBaseAPI *api;
    char *language;
    char *result;
    int failed;
    struct engine *next;
};

/* Engines that are not in use, at most one for each language. Loading the models costs more than
 * most reads, and a kept engine reads what a new one does. */
static struct engine *idle;
static pthread_mutex_t idle_lock = PTHREAD_MUTEX_INITIALIZER;

static void release(struct engine *engine) {
    if (engine->result) TessDeleteText(engine->result);
    if (engine->api) TessBaseAPIDelete(engine->api);
    free(engine->language);
    free(engine);
}

/* Takes the idle engine of a language, if there is one. */
static struct engine *take_idle(const uint8_t *language, size_t len) {
    pthread_mutex_lock(&idle_lock);
    struct engine **at = &idle;
    while (*at && (strlen((*at)->language) != len || memcmp((*at)->language, language, len))) {
        at = &(*at)->next;
    }
    struct engine *found = *at;
    if (found) *at = found->next;
    pthread_mutex_unlock(&idle_lock);
    return found;
}

/* Drops the warnings that the program writes to its own error output, which the service drops too.
 * The setting belongs to the whole process, so two threads must not write it at once. */
static void silence(TessBaseAPI *api) {
    static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
    static int done;
    pthread_mutex_lock(&lock);
    if (!done) done = TessBaseAPISetVariable(api, "debug_file", "/dev/null");
    pthread_mutex_unlock(&lock);
}

static struct engine *load(const uint8_t *language, size_t len) {
    struct engine *engine = calloc(1, sizeof *engine);
    if (!engine) return NULL;
    engine->language = terminated(language, len);
    engine->api = TessBaseAPICreate();
    if (!engine->language || !engine->api ||
        TessBaseAPIInit2(engine->api, NULL, engine->language, OEM_DEFAULT)) {
        release(engine);
        return NULL;
    }
    silence(engine->api);
    return engine;
}

static int set_list(struct engine *engine, const char *name, const uint8_t *text, size_t len) {
    char *list = terminated(text, len);
    int set = list && TessBaseAPISetVariable(engine->api, name, list);
    free(list);
    return set;
}

/* Returns 0 if the models cannot be loaded. */
uint64_t vr_ocr_open(const uint8_t *language, size_t language_len, const uint8_t *allowed,
                     size_t allowed_len, const uint8_t *refused, size_t refused_len,
                     int32_t page_mode) {
    setMsgSeverity(L_SEVERITY_ERROR);
    struct engine *engine = take_idle(language, language_len);
    if (!engine) engine = load(language, language_len);
    if (!engine) return 0;
    /* An engine that was used before still has the lists of that time, so empty ones are set too. */
    if (!set_list(engine, "tessedit_char_whitelist", allowed, allowed_len) ||
        !set_list(engine, "tessedit_char_blacklist", refused, refused_len)) {
        release(engine);
        return 0;
    }
    TessBaseAPISetPageSegMode(engine->api, (TessPageSegMode)page_mode);
    return (uint64_t)(uintptr_t)engine;
}

/* Reads one grey image and keeps the text, or the table of words if `table`. Returns its length in
 * bytes, or -1 on failure. */
int64_t vr_ocr_read(uint64_t handle, const uint8_t *pixels, size_t len, int32_t width,
                    int32_t height, int32_t table) {
    struct engine *engine = (struct engine *)(uintptr_t)handle;
    if (engine->result) TessDeleteText(engine->result);
    engine->result = NULL;
    if (width <= 0 || height <= 0 || len != (size_t)width * (size_t)height) return -1;
    TessBaseAPISetImage(engine->api, pixels, width, height, 1, width);
    if (!TessBaseAPIRecognize(engine->api, NULL)) {
        engine->result = table ? TessBaseAPIGetTsvText(engine->api, 0)
                               : TessBaseAPIGetUTF8Text(engine->api);
    }
    engine->failed = !engine->result;
    return engine->result ? (int64_t)strlen(engine->result) : -1;
}

void vr_ocr_take(uint64_t handle, uint8_t *out, size_t cap) {
    struct engine *engine = (struct engine *)(uintptr_t)handle;
    if (engine->result && cap) memcpy(out, engine->result, cap);
}

/* Keeps the engine for the next batch in its language. One that failed is closed, and so is a
 * second one, which was opened while the first was in use. */
void vr_ocr_close(uint64_t handle) {
    struct engine *engine = (struct engine *)(uintptr_t)handle;
    if (engine->result) TessDeleteText(engine->result);
    engine->result = NULL;
    TessBaseAPIClear(engine->api);
    pthread_mutex_lock(&idle_lock);
    struct engine *held = idle;
    while (held && strcmp(held->language, engine->language)) held = held->next;
    int keep = !held && !engine->failed;
    if (keep) {
        engine->next = idle;
        idle = engine;
    }
    pthread_mutex_unlock(&idle_lock);
    if (!keep) release(engine);
    /* The next read may be minutes away. */
    malloc_trim(0);
}
