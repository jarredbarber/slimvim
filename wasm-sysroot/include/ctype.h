#ifndef SLIMVIM_WASM_CTYPE_H_
#define SLIMVIM_WASM_CTYPE_H_

static inline int isalnum(int c) {
    return (c >= '0' && c <= '9') || (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z');
}
static inline int isalpha(int c) {
    return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z');
}
static inline int isblank(int c) {
    return c == ' ' || c == '\t';
}
static inline int isdigit(int c) {
    return c >= '0' && c <= '9';
}
static inline int islower(int c) {
    return c >= 'a' && c <= 'z';
}
static inline int isprint(int c) {
    return c >= 0x20 && c <= 0x7E;
}
static inline int isspace(int c) {
    return c == ' ' || (c >= '\t' && c <= '\r');
}
static inline int isupper(int c) {
    return c >= 'A' && c <= 'Z';
}
static inline int isxdigit(int c) {
    return isdigit(c) || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
}
static inline int tolower(int c) {
    return isupper(c) ? (c + ('a' - 'A')) : c;
}
static inline int toupper(int c) {
    return islower(c) ? (c - ('a' - 'A')) : c;
}

#endif
