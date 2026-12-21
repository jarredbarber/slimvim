#ifndef SLIMVIM_WASM_ASSERT_H_
#define SLIMVIM_WASM_ASSERT_H_

#ifdef NDEBUG
#define assert(e) ((void)0)
#else
__attribute__((noreturn)) static inline void __slimvim_assert_fail(void) {
    __builtin_trap();
}
#define assert(expression) ((expression) ? (void)0 : __slimvim_assert_fail())
#endif

#endif
