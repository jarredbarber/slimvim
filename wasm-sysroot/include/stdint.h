#ifndef SLIMVIM_WASM_STDINT_H_
#define SLIMVIM_WASM_STDINT_H_

typedef signed char int8_t;
typedef short int16_t;
typedef int int32_t;
typedef long long int int64_t;

typedef unsigned char uint8_t;
typedef unsigned short uint16_t;
typedef unsigned int uint32_t;
typedef long long unsigned int uint64_t;

typedef long unsigned int size_t;
typedef long int ssize_t;
typedef long unsigned int uintptr_t;
typedef long int intptr_t;

#define INT8_MAX 127
#define INT16_MAX 32767
#define INT32_MAX 2147483647L
#define INT64_MAX 9223372036854775807LL

#define UINT8_MAX 255
#define UINT16_MAX 65535
#define UINT32_MAX 4294967295U
#define UINT64_MAX 18446744073709551615ULL

#if defined(__wasm32__)
#define SIZE_MAX 4294967295UL
#elif defined(__wasm64__)
#define SIZE_MAX 18446744073709551615UL
#endif

#endif
