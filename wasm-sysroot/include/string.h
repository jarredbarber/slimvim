#ifndef SLIMVIM_WASM_STRING_H_
#define SLIMVIM_WASM_STRING_H_

#include <stdint.h>

#ifndef NULL
#define NULL ((void *)0)
#endif

void *memchr(const void *src, int c, size_t n);
int memcmp(const void *lhs, const void *rhs, size_t count);
void *memcpy(void *restrict dst, const void *restrict src, size_t size);
void *memmove(void *dst, const void *src, size_t count);
void *memset(void *dst, int value, size_t count);
char *strchr(const char *str, int c);
int strcmp(const char *left, const char *right);
size_t strlen(const char *str);
char *strncat(char *restrict dest, const char *restrict src, size_t count);
int strncmp(const char *left, const char *right, size_t n);
char *strncpy(char *restrict dest, const char *restrict src, size_t count);

#endif
