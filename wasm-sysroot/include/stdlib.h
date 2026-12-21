#ifndef SLIMVIM_WASM_STDLIB_H_
#define SLIMVIM_WASM_STDLIB_H_

#include <stdint.h>

#ifndef NULL
#define NULL ((void *)0)
#endif

void *malloc(size_t);
void *calloc(size_t, size_t);
void free(void *);
void *realloc(void *, size_t);
__attribute__((noreturn)) void abort(void);

#endif
