/*
 * Test-only state and callbacks for code extracted from the verified
 * foot source archive by build_oracle.py.
 */
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <uchar.h>

#define likely(value) (value)
#define unlikely(value) (value)
#define IGNORE_WARNING(warning)
#define UNIGNORE_WARNINGS
#define xassert assert

enum charset { CHARSET_ASCII, CHARSET_GRAPHIC };
enum cursor_style { CURSOR_BLOCK, CURSOR_HOLLOW, CURSOR_UNDERLINE, CURSOR_BEAM };

struct config {
    struct {
        enum cursor_style style;
        struct { int enabled; } blink;
    } cursor;
};

struct terminal {
    struct {
        enum state state;
        char32_t utf8;
    } vt;
    struct {
        enum charset set[1];
        size_t selected;
    } charsets;
    const struct config *conf;
    enum cursor_style cursor_style;
    struct { int deccsusr; } cursor_blink;
    uint8_t header[256];
    size_t header_len;
};

static void action_clear(struct terminal *term)
{
    term->header_len = 0;
}

static void action_execute(struct terminal *term, uint8_t byte)
{
    printf("execute %02x\n", byte);
}

static void action_ignore(struct terminal *term)
{
}

static void term_process_and_print_non_ascii(struct terminal *term, char32_t ch)
{
    printf("print %06x\n", (unsigned)ch);
}

static void action_print(struct terminal *term, uint8_t byte)
{
    term_process_and_print_non_ascii(term, byte);
}

static void action_collect(struct terminal *term, uint8_t byte)
{
    if (term->header_len == sizeof(term->header))
        abort();
    term->header[term->header_len++] = byte;
}

static void action_param(struct terminal *term, uint8_t byte)
{
    action_collect(term, byte);
}

static void action_param_new(struct terminal *term, uint8_t byte)
{
    action_collect(term, byte);
}

static void action_param_new_subparam(struct terminal *term, uint8_t byte)
{
    action_collect(term, byte);
}

static void print_header(struct terminal *term, uint8_t final)
{
    for (size_t i = 0; i < term->header_len; ++i)
        printf("%02x", term->header[i]);
    printf("%02x", final);
}

static void action_esc_dispatch(struct terminal *term, uint8_t final)
{
    /* ST is an ESC no-op after the upstream OSC and DCS unhook actions. */
    if (term->header_len == 0 && final == '\\')
        return;
    printf("escape ");
    print_header(term, final);
    puts("");
}

static void action_csi_dispatch(struct terminal *term, uint8_t final)
{
    printf("csi ");
    print_header(term, final);
    puts("");
}

static void action_osc_start(struct terminal *term, uint8_t byte)
{
    printf("osc ");
}

static void action_osc_put(struct terminal *term, uint8_t byte)
{
    printf("%02x", byte);
}

static void action_osc_end(struct terminal *term, uint8_t byte)
{
    puts(byte == '\a' ? " BEL" : " ST");
}

static void action_hook(struct terminal *term, uint8_t final)
{
    printf("dcs ");
    print_header(term, final);
    putchar(' ');
}

static void action_put(struct terminal *term, uint8_t byte)
{
    printf("%02x", byte);
}

static void action_unhook(struct terminal *term, uint8_t byte)
{
    puts("");
}

void vt_from_slave(struct terminal *term, const uint8_t *data, size_t len);

static char32_t dec_special_graphics(const struct terminal *term, char32_t wc)
{
    const int width = 1;
    /* FOOT_DEC_SPECIAL_GRAPHICS */
    return wc;
}

static void term_cursor_blink_update(struct terminal *term)
{
}

static void term_to_slave(struct terminal *term, const char *bytes, size_t len)
{
    if (fwrite(bytes, 1, len, stdout) != len)
        exit(EXIT_FAILURE);
}

static void set_cursor_style(struct terminal *term, int parameter)
{
#define vt_param_get(term, index, fallback) parameter
#define UNHANDLED() ((void)0)
    switch ('q') {
        /* FOOT_SET_CURSOR_STYLE */
    }
#undef UNHANDLED
#undef vt_param_get
}

static void report_cursor_style(struct terminal *term)
{
#define xsnprintf snprintf
#define BUG(message) abort()
    /* FOOT_REPORT_CURSOR_STYLE */
#undef BUG
#undef xsnprintf
}

int main(int argc, char **argv)
{
    /* Pinned foot's default config is a steady block. */
    const struct config config = {.cursor = {.style = CURSOR_BLOCK, .blink = {0}}};
    struct terminal term = {.conf = &config, .cursor_style = config.cursor.style};
    int input;

    if (argc == 2 && strcmp(argv[1], "--dec-special-graphics") == 0) {
        term.charsets.set[0] = CHARSET_GRAPHIC;
        while ((input = getchar()) != EOF)
            term_process_and_print_non_ascii(&term, dec_special_graphics(&term, input));
    } else if (argc == 2 && strcmp(argv[1], "--cursor-style") == 0) {
        while ((input = getchar()) != EOF) {
            set_cursor_style(&term, input);
            report_cursor_style(&term);
        }
    } else if (argc == 1) {
        while ((input = getchar()) != EOF) {
            uint8_t byte = (uint8_t)input;
            vt_from_slave(&term, &byte, 1);
        }
    } else {
        return EXIT_FAILURE;
    }
    return ferror(stdin) || ferror(stdout);
}
