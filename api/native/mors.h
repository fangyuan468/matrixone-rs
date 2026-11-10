#ifndef MORS_H
#define MORS_H
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

/* ABI: high 16 bits = major, low 16 bits = minor. */
uint32_t mors_abi_version(void);
uint64_t mors_feature_bits(void);
/* Static process-lifetime UTF-8 string. Never free or modify. */
const char *mors_kernel_version(void);

#ifdef __cplusplus
}
#endif
#endif
