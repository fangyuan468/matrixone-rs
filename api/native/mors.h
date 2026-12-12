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

/* ABI 15.3: execute accepts prepared_execution for binary prepared statements.
 * New gateways require 15.3. Omitted fields keep text execution semantics.
 * ABI 15.2: has_current_database reads the session's database selection.
 * ABI 15.1: trusted session open accepts optional interactive and returns
 * wait_timeout in seconds. A successful SET wait_timeout returns the new
 * value in the execute reply. The show_variable column kind uses text cells.
 * Gateways below ABI 15.1 lack this kind.
 * ABI 15.0: one mors_call response stays at most 8 MiB. A statement result
 * that does not fit returns cursor=1 and the unsent rows; fetch with the same
 * session handle reads the next frame. Old 14.x gateways ignore cursor and
 * would return a partial result, so they must not be mixed.
 * ABI 14.1: adds trusted in-process LOCAL stream requests. A bounded queue
 * transfers chunks while execute runs on another thread; finish is the only
 * successful end-of-stream and abort/connection failure is an error.
 * ABI 14.0: bounded JSON request and owned batch reply, not an Arrow stream.
 * Binary scalar projections use binary column/cell kinds; cell values are JSON
 * arrays of byte integers, including zero and non-UTF-8 bytes. NULL is distinct.
 * ABI 13 gateways do not know binary kinds and must not be mixed.
 * C layout, buffer ownership and feature bits are unchanged.
 * DATETIME projections use datetime column and date_time string cell kinds.
 * ABI 8 gateways do not know DATETIME column/value kinds and must not be mixed.
 * DATE projections use date column and date string cell kinds.
 * ABI 7 gateways do not know DATE column/value kinds and must not be mixed.
 * CHAR projections use the char column kind and explicit length, including zero.
 * DECIMAL projections use decimal string cells and column length/scale fields.
 * ABI 6 gateways do not know decimal column/value kinds and must not be mixed.
 * auth_attempt is mandatory after trusted credential comparison; older
 * gateways must not be used because they could bypass login controls.
 * bootstrap_initialize and bootstrap_lookup are trusted in-process operations;
 * their input/output includes a sensitive verifier. ABI 3 gateways must not
 * be used because their configured password bypasses persisted changes.
 * Trusted user lookup/session operations may use tenant 0 for a system user.
 * account_admin_lookup is trusted in-process only; its reply contains a sensitive verifier.
 * tenant_session_open is an in-process trusted call, not an authentication API.
 * FLOAT projections use the float32 column kind and float/null cells.
 * Vector/vector64 values may be empty arrays, including stored values.
 * Typed vector projections add vector (with dimension) and boolean column kinds.
 * Direct vector metrics add vector_metric (float/null), vector_normalized
 * (vector/vector64/null) and an optional dimension field on that column.
 * reply.autocommit and the system_bool column kind carry session status.
 * Adds catalog and catalog_collation column kinds; values remain text/null.
 * varchar remains advertised by feature bit 4 for bounded Unicode strings.
 * reply.insert_id and signed AUTO_INCREMENT remain advertised by bit 3.
 * vector64 JSON cells remain advertised by feature bit 2.
 * Input is borrowed only until mors_call returns. Maximum input: 8 MiB.
 * status=0: copy data before releasing token exactly once. Maximum reply: 8 MiB.
 * status!=0: no buffer was allocated. Freeing a missing token returns -1.
 */
typedef struct {
    uint32_t struct_size;
    int32_t status;
    const uint8_t *data;
    uint64_t len;
    uint64_t token;
} MorsBuffer;
MorsBuffer mors_call(const uint8_t *input, uint64_t len);
int32_t mors_buffer_free(uint64_t token);

#ifdef __cplusplus
}
#endif
#endif
