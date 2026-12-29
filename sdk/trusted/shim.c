#include <stdint.h>

typedef struct {
    int (*fn)(void);
    uint16_t cores, stage;
} system_init;

extern void abort(void);
extern void app_main(void);
extern void k32s_stop(void) __attribute__((weak));
extern void (*k32s_init_start[])(void), (*k32s_init_end[])(void);
extern void (*k32s_ctors_start[])(void), (*k32s_ctors_end[])(void);
extern system_init k32s_system_start[], k32s_system_end[];
extern char k32s_heap[], k32s_tls_start[], k32s_tls_len[];

void k32s_start(void)
{
    for (system_init *f = k32s_system_start; f < k32s_system_end; f++) {
        if (f->fn() != 0) {
            abort();
        }
    }
    for (void (**f)(void) = k32s_init_start; f < k32s_init_end; f++) {
        (*f)();
    }
    for (void (**f)(void) = k32s_ctors_end; f > k32s_ctors_start;) {
        (*--f)();
    }
    app_main();
}

__attribute__((section(".k32s_header"), used)) static const struct {
    char magic[4];
    uint8_t agent[8];
    uint32_t stack;
    const char *heap, *tls, *tls_len;
    void (*stop)(void);
} header = {{'K', '3', '2', 'T'}, {K32S_AGENT}, K32S_STACK, k32s_heap, k32s_tls_start, k32s_tls_len, k32s_stop};
