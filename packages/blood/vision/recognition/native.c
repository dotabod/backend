/* The calls into FreeType and Tesseract that need C: structures to fill and strings to end. */
#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_ADVANCES_H

#include <leptonica/allheaders.h>
#include <malloc.h>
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
    char *result;
};

static void release(struct engine *engine) {
    if (engine->result) TessDeleteText(engine->result);
    if (engine->api) TessBaseAPIDelete(engine->api);
    free(engine);
}

/* Returns 0 if the models cannot be loaded. */
uint64_t vr_ocr_open(const uint8_t *language, size_t language_len, const uint8_t *allowed,
                     size_t allowed_len, const uint8_t *refused, size_t refused_len,
                     int32_t page_mode) {
    setMsgSeverity(L_SEVERITY_ERROR);
    struct engine *engine = calloc(1, sizeof *engine);
    if (!engine) return 0;
    engine->api = TessBaseAPICreate();
    char *name = terminated(language, language_len);
    int ready = engine->api && name && !TessBaseAPIInit2(engine->api, NULL, name, OEM_DEFAULT);
    free(name);
    if (!ready) {
        release(engine);
        return 0;
    }
    /* The program writes these warnings to its own error output, which the service drops. */
    TessBaseAPISetVariable(engine->api, "debug_file", "/dev/null");
    if (allowed_len) {
        char *list = terminated(allowed, allowed_len);
        TessBaseAPISetVariable(engine->api, "tessedit_char_whitelist", list);
        free(list);
    }
    if (refused_len) {
        char *list = terminated(refused, refused_len);
        TessBaseAPISetVariable(engine->api, "tessedit_char_blacklist", list);
        free(list);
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
    if (TessBaseAPIRecognize(engine->api, NULL)) return -1;
    engine->result = table ? TessBaseAPIGetTsvText(engine->api, 0)
                           : TessBaseAPIGetUTF8Text(engine->api);
    return engine->result ? (int64_t)strlen(engine->result) : -1;
}

void vr_ocr_take(uint64_t handle, uint8_t *out, size_t cap) {
    struct engine *engine = (struct engine *)(uintptr_t)handle;
    if (engine->result && cap) memcpy(out, engine->result, cap);
}

void vr_ocr_close(uint64_t handle) {
    release((struct engine *)(uintptr_t)handle);
    /* The models are large, and the next read may be minutes away. */
    malloc_trim(0);
}
