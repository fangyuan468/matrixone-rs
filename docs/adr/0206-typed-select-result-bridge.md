# ADR 0206. Typed SELECT result bridge

## Decision

The native request has an explicit `result_format` field. Its default and `json`
value preserve the existing JSON envelope. `typed_batch` is accepted for plain
SELECT and for prepared SELECT execution after an existing JSON `Prepare`.
`prepare: true` remains JSON-only. The Rust `Session` validates the typed SELECT
before calling either normal or prepared execution, so DML, DDL, SHOW, EXPLAIN,
SET, LOCAL, management requests and session operations are rejected without side
effects. An unknown value is an error.

Bit 5 remains unadvertised in this stage. The existing synchronous
`mors_call`, `MorsBuffer`, token ownership and 8 MiB response limit remain in
use. The C layout is unchanged.

The bridge owns the format state with each pending `Reply`, so fetch uses the
same format as execute. Frames are ordered as `SCHEMA sequence 0`, zero or more
`BATCH` frames, `STATUS`, then `END`, with one continuous sequence. STATUS maps
`affected`, `insert_id`, `in_transaction`, `autocommit` and `wait_timeout` back
to the existing Go `Reply`. Pending retains the original Reply status while
`detach_continuation()` advances the batch. Reset, close, cancel, decode errors
and unsupported kinds clear pending state. Unsupported cell kinds and resource
overflow return the existing error code before a typed result frame is exposed.

Typed decoding is copied into Go-owned bytes before the token is released. Go
converts the decoded result to the existing `Reply`. JSON remains the fallback
for old callers and for every request that does not explicitly negotiate typed
batch. No Arrow interface, shared memory, new crate, storage change or SQL
special case is introduced.

## Limits

C-09.2 covered a narrow plain and prepared SELECT result path. Prepared
execution is exposed by `Session.ExecutePreparedTyped` and uses the same typed
frame and fetch lifecycle as plain SELECT. It supports integer, NULL,
text/VARCHAR-compatible text and JSON values. Non-NULL boolean, floating,
decimal, date/time, binary, vector and other Cell kinds are rejected safely. It
does not migrate control, DML, DDL or LOCAL responses and makes no performance
claim. The capability bit remains unadvertised.

The C-09.2 wire kind mapping was fixed to kind 1 for signed integers, kind 9 for text
and VARCHAR-compatible text, and kind 10 for JSON. Kind 0 represented the all-NULL placeholder. SQL and execution errors
continue to use the existing JSON error envelope in this stage. Go converts
that envelope to the existing Error, preserving code, SQLSTATE and message.
ERROR typed frames are deferred. Remaining Cell kinds and performance
measurement remain outside this handoff. Prepare errors and prepared execution
errors continue to use the existing JSON error envelope. This change does not
alter the default JSON path or the MySQL gateway protocol.

## C-09.3a fixed-width results (supersedes the type restrictions above)

Both SELECT paths reuse the signed lane (kind 1, width 1) for boolean 0/1,
including nullable columns. Kind 0 remains the all-NULL fixture placeholder,
so all 53 C-09.1a fixtures stay unchanged. Kind 2 widths 8/16/32/64 carry
unsigned integers. Only uint64 becomes a uint Cell, preserving the gateway's
int contract for smaller widths. Kind 3 widths 32/64 carry float32/float.
Each present value occupies eight little-endian bytes. Require finite f64
and exact f32 round trips for width 32. Reject private column metadata and
length, scale or dimension on fixed-width and JSON columns before streaming.

Cargo.lock pins serde_json 1.0.154 and zmij 1.0.23. Follow zmij src/lib.rs
FIXED_DEC_EXP for f64 and Go strconv's shortest round-trip digits. Use fixed
notation for decimal exponents -5 through 15, retaining .0 on integers and
signed zero. Otherwise retain the exponent sign and omit leading zeros.

FLOAT(M,D), DOUBLE(M,D), vector_metric, Decimal, Date, DateTime, Timestamp,
Time, Binary/Blob, Char, Vector, Vector64 and typed ERROR remain unsupported.
Default JSON, MySQL protocol, ABI layout and capability bits stay unchanged.
No benchmark or performance claim.

The guard follows Column.kind. In this kernel L2_NORM is vector_metric,
while L2_DISTANCE produces an ordinary float (vector_metrics::is_metric).

## C-09.3b plain and prepared SELECT (supersedes the exclusions above)

Use the existing SCHEMA fields and NULL bitmap. Dimension is zero and private
metadata is rejected. Following MO pkg/container/types/types.go, keep Time
as a signed integer and preserve Decimal256 precision. At the bridge use
the kernel's exact decimal strings instead of converting through floats.

| Kind | Width | Scale | Non-NULL payload |
|---|---|---|---|
| 4 decimal | 1–76 | 0–width | signed decimal text without exponent |
| 5 date | 0 | 0 | YYYY-MM-DD |
| 6 datetime, 7 timestamp | 0 | 0–6 | YYYY-MM-DD HH:MM:SS.ffffff |
| 8 time | 0 | 0–6 | little-endian i64 microseconds |
| 11 binary | 0–65535 | length present flag | raw bytes |

Preserve zero scales for decimal and temporal types with fractional precision.
Reject invalid dates and excess fractional precision. Timestamp already carries
the session display time. Go restores datetime cells as date_time. Binary flag
zero requires width zero and restores nil length. Flag one preserves even zero
length. Rebuild JSON integer arrays including [] without UTF-8 or base64 conversion.
Variable offsets start at zero, skip NULLs and end at payload size (at most
4 MiB per column per batch). All other variable payloads require UTF-8.

Keep all 53 C-09.1a fixtures, default JSON, MySQL, ABI and capabilities unchanged.
Blob, Char, display-precision floats, vector_metric, Vector, Vector64 and typed
ERROR remain out of scope. No benchmark or performance claim.

## C-09.3c fixed-dimension vectors (supersedes the vector exclusions above)

Plain and prepared SELECT share this mapping. The kernel keeps the existing
public column kind `vector` for both precisions. `Column.vector64` is initialized
from the bound type and marked `#[serde(skip)]`. It selects the wire kind even
for zero rows or a batch with only NULL values. Go retains the SCHEMA wire kinds
for the duration of the request and checks each BATCH against them. An empty
result restores an empty rows array, matching the JSON path.

| Type | Kind | SCHEMA width / scale | Dimension in SCHEMA and BATCH | Non-NULL payload |
|---|---:|---|---|---|
| VECF32 | 12 | 0 / 0 | 1–4096 | dimension × 4 bytes, little-endian f32 |
| VECF64 | 13 | 0 / 0 | 1–4096 | dimension × 8 bytes, little-endian f64 |

Payloads are row-major within each column. NULLs use the existing bitmap and
occupy zero payload bytes. Fixed-width columns have no offsets. Both sides
enforce the 4 MiB per-column payload limit for fixed and variable columns and
the 8 MiB frame limit. Only finite elements with the exact declared dimension
and precision are accepted. Private metadata, length, scale,
`vector_normalized`, and dynamic dimensions remain unsupported. For example,
`SUBVECTOR` reports dimension 65535 even when the returned slice is shorter.

Go restores the original `vector` or `vector64` Cell as a compact JSON array.
The locked serde_json 1.0.154 / zmij 1.0.23 serializer was measured on signed
zeros, adjacent bit patterns at the notation boundaries, subnormals, and
extreme finite values. Shortest round-trip f32 digits use fixed notation for
decimal exponents −6 through 12, and f64 uses −5 through 15. Integer fixed
representations retain .0. Scientific notation retains the exponent sign and
omits zero padding. MatrixOne's `ArrayToString` also uses precision-specific
shortest digits, with its own MySQL display notation and separators.

The default JSON path, MySQL protocol, ABI layout, capability bit, and all 53
C-09.1a fixtures are unchanged. `vector_metric`, BLOB, CHAR,
FLOAT(M,D), DOUBLE(M,D), and typed ERROR frames remain out of scope.
No benchmark was run and no performance result is claimed.

## C-09.4a 网关结果流

普通与二进制预处理执行选择 `typed_batch_or_json`。只执行一次，跳过严格 SELECT 预检，在同一 Reply 上核对 schema、所有值及单行容量，再决定首帧。无列、超限、非共同类型或附带未编码元数据时沿用 JSON。准备请求拒绝此模式。kind 9 的 scale 位 0 表示长度存在，位 1 表示 text，区分未指定长度和零。两端同步升级。detach_typed_batch 在每列 4 MiB、全帧 8 MiB、行数和单元格数各 1,048,576 内取最大前缀，计入位图和变长偏移。

借鉴 MatrixOne pkg/frontend/output.go 的 ColumnSlices 和 pkg/frontend/mysql_protocol.go 的 appendNullBitMap2、appendResultSetBinaryRow2、appendResultSetTextRow2，按列缓存视图，定宽列仅非 NULL 推进游标，二进制 NULL 位偏移 2。避开 extractRowFromVector2 的行对象。借鉴 DuckDB src/include/duckdb/main/query_result_stream.hpp 的 StreamsByDefault 和 ResultStreamBase 分离元信息、批次及关闭责任。本地按执行后结果决定格式，失败重置 pending，保留已提交写的成功回执。Go 回调直接构造 MySQL 行，不恢复 [][]Cell。仍累积 MySQL RowDatas，Rust 仍物化 Reply.rows，列批直出留待 C-09.4b，不开启 capability bit。
