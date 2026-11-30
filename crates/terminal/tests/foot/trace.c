/*
 * Test-only actions for the foot VT state transitions. vt.c is extracted
 * from the verified source archive by build_oracle.py.
 */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <uchar.h>

#define likely(value) (value)
#define unlikely(value) (value)
#define IGNORE_WARNING(warning)
#define UNIGNORE_WARNINGS

struct terminal {
    struct {
        enum state state;
        char32_t utf8;
    } vt;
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

int main(void)
{
    struct terminal term = {0};
    int input;
    while ((input = getchar()) != EOF) {
        uint8_t byte = (uint8_t)input;
        vt_from_slave(&term, &byte, 1);
    }
    return ferror(stdin) || ferror(stdout);
}
