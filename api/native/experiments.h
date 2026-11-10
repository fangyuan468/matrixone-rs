#ifndef MORS_EXPERIMENTS_H
#define MORS_EXPERIMENTS_H
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
/* Experiment only. Input is borrowed synchronously; out is caller-owned. */
int32_t mors_lab_sum(const uint64_t *values, size_t len, uint64_t *out);
/* Opaque one-shot cancellation token. Free only after run/cancel finish. */
void *mors_lab_cancel_new(void);
void mors_lab_cancel(const void *handle);
int32_t mors_lab_run(const void *handle, uint64_t rounds);
bool mors_lab_started(const void *handle);
void mors_lab_cancel_free(void *handle);
#endif
