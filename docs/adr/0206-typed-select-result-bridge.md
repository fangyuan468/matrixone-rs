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

借鉴 MatrixOne pkg/frontend/output.go 的 ColumnSlices 和 pkg/frontend/mysql_protocol.go 的 appendNullBitMap2、appendResultSetBinaryRow2、appendResultSetTextRow2，按列缓存视图，定宽列仅非 NULL 推进游标，二进制 NULL 位偏移 2。避开 extractRowFromVector2 的行对象。借鉴 DuckDB src/include/duckdb/main/query_result_stream.hpp 的 StreamsByDefault 和 ResultStreamBase 分离元信息、批次及关闭责任。本地按执行后结果决定格式，失败重置 pending，保留已提交写的成功回执。Go 回调直接构造 MySQL 行，不恢复 [][]Cell。在 C-09.4a 阶段 Go 累积 MySQL RowDatas，Rust 物化 Reply.rows，未开启 capability bit。

## C-09.4b 执行期列批直出

DuckDB 的 src/include/duckdb/main/result_format.hpp 中 ResultFormat 要求 AppendToUnit 在流水线复用 DataChunk 前复制内容，IsUnitFinished 判断上限，FinishUnit 交付独立单元。参考 ChunkFormat 的所有权边界，本地只保留编码字节。query_result_stream.hpp 的 StreamsByDefault 和 ResultStreamBase 分开处理消费条件和关闭。这里执行成功才交付首帧，取消和断连释放剩余帧。与 DuckDB 的空单元约定不同，空结果也发一个空批。MatrixOne 的 pkg/frontend/output.go 中 ColumnSlices 通过 GetType 和 IsNull 读取列。这里由内核处理选择向量和隐藏列，桥只借用可见值。

PhysicalPlan::run 向 ColumnResultSink 同步提供 ColumnChunkView，消费后释放执行租约，跳过 Reply.rows。准备、锁定读、写入行接收器、子查询和要求保存的结果不接入。TypedBatchSink 在提交整行前检查值域与单行容量，按上述四个上限封口为 MORSBCH1 帧。严格模式在完整执行和预编码成功前不发布 SCHEMA。单个严格结果达到固定 128 MiB 内存水位后，只有超额尾帧写入现有私有临时溢写文件。全局待取内存配额仍为 128 MiB，其他结果已经占满共享配额时直接返回 1037/HY001。临时文件默认受进程级 256 MiB 溢写配额约束，8 MiB 帧、4 MiB 列、取消和错误边界保持不变。Pending 的 PreEncodedBatches 在 Fetch 时 O(1) 取出内存帧或临时文件帧，执行结束前不保留 DataChunk 或执行预算租约。

自适应 FallbackToRows 先还原已封帧和在建批，再从未提交行继续物化。前缀时间戳已转为显示时区，后缀在物化时转换，timestamps_displayed 阻止会话重复转换。自适应模式遇到中途内存配额耗尽时返回 1037/HY001，不进入会放大内存的回退。非法列值仍沿原回退路径返回 JSON。严格模式失败不发布部分结果。严格大结果可能在执行完成后才发布首帧，首帧延迟包含完整执行和编码时间。替换 Execute、Fetch 完成、关闭和错误路径都会丢弃临时文件并归还配额。Cancel 在 pending 锁内丢弃已完成续批，没有 pending 时才发出执行取消，ResetCancel 才清除该信号。Fetch 的所有续批发布都通过同一取消和关闭检查。未覆盖的类型和错误信封仍使用 JSON，feature_bits 保持 31。

普通单表 FOR UPDATE 获取锁时可能没有 `lock_trace`，因此在会话的 `select_lock` 判断处关闭直出，并保留 Route 的 trace 检查。FOR SHARE 在 SQL 校验时拒绝。启用保存且 SaveDecision 要求保存时才关闭直出。回退测试在 SELECT 的 CASE 投影绑定 4.5 MiB 文本，保留写入时的 4 MiB 限制。第 72 行触发回退时已封 1 帧，在建批有 1 行。转换到 +08:00 后的完整 JSON 与原路径一致。

Linux arm64 的 BenchmarkGatewayTypedVsJSON 对照 C-09.4a 留存结果，12 组完整结果哈希一致。三轮中位数中，多帧文本从 5.562 降至 2.987 ms/op，二进制从 5.504 降至 2.940 ms/op。CHAR 回退的二进制延迟增加 0.08%。Go 堆分配基本持平。测量从会话执行到 MySQL 结果构造，不含网络，也未单独测 Rust 内存。BLOB、CHAR、带显示精度浮点、向量度量、归一化、动态维度和未编码元数据仍需 JSON，暂不广告 bit 5。
