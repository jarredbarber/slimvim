#ifndef SLIMVIM_WASM_STDIO_H_
#define SLIMVIM_WASM_STDIO_H_

#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>

typedef struct FILE FILE;

#define stdout ((FILE *)0)
#define stderr ((FILE *)1)
#define stdin ((FILE *)2)

int fclose(FILE *stream);
FILE *fdopen(int fd, const char *mode);
int fputc(int c, FILE *stream);
int fputs(const char *restrict s, FILE *restrict stream);
size_t fwrite(const void *restrict buffer, size_t size, size_t nmemb, FILE *restrict stream);
int fprintf(FILE *restrict stream, const char *restrict format, ...);
int snprintf(char *restrict buffer, size_t buffsz, const char *restrict format, ...);
int vsnprintf(char *restrict buffer, size_t buffsz, const char *restrict format, va_list vlist);

#endif
