#ifndef SLIMVIM_WASM_WCTYPE_H_
#define SLIMVIM_WASM_WCTYPE_H_

typedef unsigned int wint_t;

int iswalnum(wint_t wch);
int iswalpha(wint_t wch);
int iswblank(wint_t wch);
int iswdigit(wint_t wch);
int iswlower(wint_t wch);
int iswpunct(wint_t wch);
int iswspace(wint_t wch);
int iswupper(wint_t wch);
int iswxdigit(wint_t wch);
wint_t towlower(wint_t wch);
wint_t towupper(wint_t wch);

#endif
