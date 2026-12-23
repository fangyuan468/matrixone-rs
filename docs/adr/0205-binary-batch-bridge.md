# ADR 0205：Go 与 Rust 的二进制批量桥接

- 状态：已建立 JSON 基线，推荐后续实现版本化 typed column batch
- 日期：2026-12-22
- 范围：C-09.0
- 基线：`7ad79b4b` 及本轮最终补修提交

## 决策摘要

本轮只建立 JSON 基线和协议设计，没有实现二进制通道，也没有宣称性能收益。

实测支持后续对一个结果入口做可选的版本化 typed column batch 试点。控制操作继续使用 JSON，现有 `mors_call` buffer 和 token 生命周期继续作为第一版批帧的所有权边界。Arrow C Data Interface 暂不作为 Go 网关的默认 ABI，因为它会把跨语言释放回调、借用期限、异常路径和 ABI 版本管理一起引入当前 C 边界。

## 问题与当前基线

### 真实调用链

当前 `Go Session.Execute` 的调用链如下。

```text
Go kernel.Session.Execute
  -> Session.execute
  -> call
  -> json.Marshal(request)
  -> C.mors_call
  -> Rust mors_call
  -> serde_json::from_slice::<Request>
  -> invoke_envelope
  -> Session::execute / Session::execute_prepared
  -> Reply::detach_continuation
  -> serde_json::to_writer
  -> C buffer registry owns Box<[u8]>
  -> C.GoBytes
  -> json.Unmarshal envelope
  -> json.Unmarshal Reply
  -> Session.drain
  -> reply.Rows = append(reply.Rows, next.Rows...)
```

对应源码位置如下。

- Go 的 `call` 在 `internal/kernel/database.go:62-94` 负责请求 JSON、C 调用、`C.GoBytes`、envelope 解码、Reply 解码和 `mors_buffer_free`。
- `Session.execute` 在 `internal/kernel/database.go:442-487` 负责 cancel reset、执行请求和最终 drain。
- `Session.drain` 在 `internal/kernel/database.go:490-503` 通过 `fetch` 取后续帧，并把所有行 append 到同一个 Reply。
- Rust bridge 在 `crates/bridge/src/database.rs:668-684` 调用 `Reply::detach_continuation`，随后把 Reply 写入 JSON envelope。
- `mors_call` 在 `crates/bridge/src/database.rs:737-758` 解码 JSON Request、调用 envelope 入口并生成 C buffer。
- `Reply` 在 `crates/kernel/src/types.rs:641-658` 保存列定义、行、DML 状态、事务状态、autocommit、wait timeout 和 cursor。
- `Cell` 在 `crates/kernel/src/types.rs:147-165` 保存 Null、整数、浮点、decimal、日期时间、JSON、文本、binary、Vector 和 Vector64。
- `Reply::detach_continuation` 在 `crates/kernel/src/types.rs:660-725` 按 JSON 序列化大小切行。单行无法容纳时返回 1037 / HY001。
- `api/native/mors.h:21-69` 定义 ABI 15.3、8 MiB request、8 MiB response、借用输入和 token 释放契约。

当前的复制、解析和分配点包括以下部分。

1. Go 为 Request 建立 JSON 字节串。
2. Rust 为 Request 建立 serde 对象和参数 Cell。
3. Rust 执行 SQL，并为每个帧建立 Reply 行、Cell 和 JSON 输出缓冲区。
4. bridge 把输出缓冲区放入全局 registry。每个 token 必须显式释放，registry 同时限制 64 个 buffer 和 16 MiB 未释放数据。
5. Go `C.GoBytes` 复制整个 response buffer。
6. Go 第一次 `json.Unmarshal` 建立 envelope 和 RawMessage。
7. Go 第二次 `json.Unmarshal` 建立 Columns、Rows、Cell 和 Reply 状态。
8. 每次 fetch 都重复上述响应复制和 JSON 解码。`drain` 再分配或扩展 Rows 并复制行 slice。

现有约束保持不变。单帧上限是 8 MiB，cursor 非零代表还有 continuation，fetch 从同一个 session 的 pending result 取下一帧，`reset_cancel` 会清掉 pending result。buffer token 必须在 Go 处理完成后释放。取消、断连、回滚和连接重用继续由现有 Session 与 bridge 语义负责。

### 基线方法与环境

runner 仅在 `c09baseline` build tag 下编译，通过真实 `Session.Execute`、`ExecutePrepared` 和 `Prepare` 入口测量端到端耗时、Go 分配、GC、Reply 元数据和结果哈希。每个正式样本只执行一次公共 API。阶段累计字段和请求、响应字节、帧数不作为本轮独立测量结果，避免用第二次 SQL 执行制造数据。

C-09.0 的测量边界是 Go 公共 API 的端到端结果。`C.mors_call` 仍合并 Rust 请求解析、执行、JSON 序列化、C buffer 分配和 registry 管理。没有同一次调用的独立 Rust 阶段计时，因此本轮不宣称独立桥接成本，也不宣称 JSON 相对二进制的性能收益。

最终证据位于 [`target/c09-binary-batch-baseline-fix`](../../target/c09-binary-batch-baseline-fix/)，并由 `final-commit-sha.txt` 绑定最终提交。

### 正式场景结果

最终 JSON 逐样本保存 5 次正式重复、行列形状、结果哈希、分配、GC、p50/p95/p99、成功元数据和错误码。普通只读场景机械核对五次哈希一致。`one_row_over_8m` 核对 `1037/HY001`，`prepared_error` 核对准备期 `1064/HY000`，`execution_error` 核对执行期 `1146/42S02`。SET 核对 `WaitTimeout=3`，DML 核对 `Affected`、`InsertID`、`InTransaction=false` 和 `Autocommit=true`，prepared success 核对绑定值和列定义。

`slow_consumer` 在每个后续 fetch 间注入延迟并核对多帧完整结果。`cancel_and_reuse` 在 pending cursor 存在时取消，验证取消错误，reset 后对原 handle 的 fetch 明确返回 `no result continuation`，再验证后续 `SELECT 1`。`disconnect_and_reuse` 关闭持有 cursor 的 session 后新建 session 并验证 `SELECT 1`。

### 计算成本与桥接成本

本轮只提供端到端 JSON 基线。没有同一次调用的独立 request marshal、native call、response copy、decode、append 或 Rust execute 计时。240 行宽结果、近 8 MiB 结果和多帧结果只说明当前 JSON 入口的实测行为，不能归因成 JSON 独有成本，也不能推导二进制收益。

## 参考实现研究

### DuckDB

本轮实际读取了以下本机 checkout 文件。

- `/Users/fangyuan/code/duckdb/src/common/types/data_chunk.cpp`
- `/Users/fangyuan/code/duckdb/src/include/duckdb/common/types/data_chunk.hpp`
- `/Users/fangyuan/code/duckdb/src/common/types/vector.cpp`
- `/Users/fangyuan/code/duckdb/src/main/capi/v2/capi_v2_data_chunk.cpp`
- `/Users/fangyuan/code/duckdb/src/main/capi/v2/capi_v2_arrow.cpp`
- `/Users/fangyuan/code/duckdb/src/include/duckdb/main/query_result_stream.hpp`

借鉴点如下。

- `DataChunk` 固定一组 logical types 和列向量，通过 cardinality 表示当前批大小。它适合作为 Rust 内部批表示和批边界设计的参考。
- Vector 通过 validity mask 表达 NULL，定长和变长数据由列向量各自管理。固定 schema 加列向量比每个单元都带 type tag 更适合批量编码。
- DataChunk C API 明确 create、copy、clear、destroy 和 vector 访问。`CopyDataChunk` 体现出跨所有权边界时可以显式选择复制。
- Arrow C API 在 `capi_v2_arrow.cpp` 中检查 child array、`release` callback、slice 和 stream。输出 array 释放后会把 release 设为空，输入 array 在转移或消费前调用 release。
- `QueryResultStream` 保留结果流的批量消费语义，适合借鉴 schema 一次发送和后续批次逐步读取的形状。

不直接采用 DuckDB 的部分如下。

- DataChunk 是 DuckDB 内部类型，不作为 mors 的 Go ABI。
- Arrow C Data Interface 需要跨边界传递 `ArrowArray`、`ArrowSchema`、private_data 和 release callback。当前 mors 只有 `mors_call` 返回 buffer 和 token，没有调用方可以维护借用列缓冲生命周期。
- Arrow 的 zero-copy 要求 Go 读取时限、Rust backing allocation、panic 或断连释放和 schema ownership 一起完成。没有这些调用方和故障测试前，不引入 Arrow 依赖或 C 结构扩展。

### MatrixOne

本轮实际读取了以下本机 checkout 文件。

- `/Users/fangyuan/code/matrixone/pkg/container/batch/batch.go`
- `/Users/fangyuan/code/matrixone/pkg/container/vector/vector.go`
- `/Users/fangyuan/code/matrixone/pkg/container/nulls/nulls.go`
- `/Users/fangyuan/code/matrixone/pkg/vm/pipeline/pipeline.go`
- `/Users/fangyuan/code/matrixone/pkg/vm/process/process2.go`

借鉴点如下。

- `batch.Batch` 以列向量集合和 row count 组成批，列数、行数和向量生命周期是独立状态。
- `vector.Vector` 将定长 data、变长 area、NULL 集合、const class 和 mpool 生命周期放在一起。`GetNulls`、`GetRawBytesAt`、`CleanOnlyData`、`Dup` 和 `Free` 展示了 NULL、变长值、复用和释放必须一起设计。
- `nulls.Nulls` 是批内独立的 NULL 集合，适合作为 typed batch 的 NULL bitmap 语义参考。
- `MarshalBinary` 和 `UnmarshalBinary` 说明批内序列化可以是列向量机制的一部分，但它包含 MO 自己的 Go 类型和复用约定。
- `pipeline.Run` 逐次消费 operator batch，`process.NewTopProcess`、child process、channel 和 mpool 共同维护查询生命周期。

不采用 MO 的部分如下。

- 不复制 MO 的 Go vector、process、mpool 或内部 binary 格式。mors 继续保持 Rust 内核、现有 C ABI 和 Go MySQL 协议职责。
- MO 的 `MarshalBinary` 不能直接作为跨 Rust、C 和 Go 的稳定 ABI，因为它没有满足本项目的 ABI 版本、旧 gateway 处理和 Rust buffer token 约束。
- MO 的 pipeline channel 和 process ownership 不进入当前单机桥接设计。backpressure 和 cancel 先沿用 mors 现有 cursor/fetch 生命周期。

## 方案比较

| 方案 | 类型与元数据 | NULL、Vector、decimal、JSON、binary | 复制与生命周期 | 取消、慢消费、重用 | GC 和维护成本 | 结论 |
|---|---|---|---|---|---|---|
| 维持 JSON | 完整支持当前 Reply 和列定义 | 已由当前 Cell 语义覆盖 | Rust JSON 分配、C buffer、GoBytes、两次 unmarshal | 已有 cursor、token、cancel 和 fetch 契约 | Go 分配高，调试简单，ABI 风险低 | 控制操作和兼容回退继续保留 |
| 整个 Reply 通用二进制 | 可以覆盖所有字段，前提是固定 enum 和长度规则 | 可以覆盖，但每次扩展都要同步通用 codec | 可减少 JSON parse，但仍需 Go decode 和 buffer ownership | 可以复刻 cursor，错误与旧 gateway 协商复杂 | codec 调试和版本兼容成本高 | 不选作第一步 |
| 版本化 typed column batch | 需要显式 schema、列 enum 和 metadata | 能直接定义 NULL bitmap、定长、变长、decimal、JSON、binary、Vector 和 Vector64 | 保留一个 frame buffer copy，Go 解码成列批 | batch 序号复用 fetch，保留 cursor 和 cancel 语义 | 边界可测试，类型扩展集中，复杂度可控 | 推荐 |
| Arrow C Data Interface 或等价借用列缓冲 | schema 表达力强，适合列向量 | 可表达 NULL、变长和向量，但扩展类型和 metadata 需额外约定 | 可能零拷贝，但要求 release callback、private_data 和借用时限 | 断连、异常和慢消费必须可靠释放 borrowed buffer | ABI、debug 和 GC 交互成本最高 | 后续独立评审，不作为 C-09.1 默认方案 |

## 推荐协议

以下是后续 C-09.1 的设计基线。它是协议 ADR，不改变本轮 ABI。

### 帧头

每帧使用固定小端帧头。

| 字段 | 宽度 | 说明 |
|---|---:|---|
| magic | 8 | `MORSBCH1` |
| protocol_version | u16 | 从 1 开始，未知版本拒绝 |
| frame_type | u8 | HELLO、SCHEMA、BATCH、STATUS、ERROR、END、CANCEL_ACK |
| flags | u32 | FIRST、LAST、HAS_SCHEMA、HAS_STATUS、MORE |
| header_len | u16 | 固定头和扩展头长度 |
| frame_len | u64 | 整帧字节数，包含头 |
| statement_id | u64 | 一次 execute 的关联号 |
| cursor_id | u64 | fetch 生命周期关联号 |
| sequence | u64 | 从 0 连续递增，重复或跳号拒绝 |

`frame_len`、所有 offset、length、row count 和 column count 在解析前做 checked arithmetic。单帧上限仍是 8 MiB，单字段、总帧数和预算也必须在 Rust 和 Go 两边检查。建议第一版单字段上限 4 MiB，帧总数上限 65,536，具体值在实现任务用内存预算测试确认。超限返回现有资源错误语义或协议 ERROR 帧，不静默截断。

### schema、批次和类型

- SCHEMA 只在第一帧发送，或者在 schema id 改变时发送。每列带 ordinal、name、kind、width、scale、dimension 和 bounded metadata。
- BATCH 带 `row_count` 和 `column_count`。column count 必须等于 schema，row count 不能超过批次资源预算。
- 定长数值使用 little-endian。Int 使用 i64，UInt 使用 u64，Float 使用 IEEE 754 f64。Decimal 使用 canonical UTF-8 coefficient 加 precision 和 scale，避免浮点转换。
- 每列先发送 NULL bitmap。bitmap 的 bit 为 1 表示 NULL，NULL 单元不占 value payload。
- 变长列使用 `row_count + 1` 个 little-endian offset，offset 差值必须等于 length。payload 单独连续存放，越界和重叠都拒绝。
- Text 和 JSON 使用 UTF-8 payload。JSON 的语义仍由 Rust 当前 JSON Cell 负责，协议不把 JSON 解析成 Go map。
- Binary 使用原始字节，不使用 JSON base64。
- Vector 使用 row-major little-endian f32 加 dimension。Vector64 使用 row-major little-endian f64 加 dimension。dimension 必须与 schema 一致。
- Date、DateTime、Timestamp、Time 保留当前 Reply 的显示和精度语义。第一版可使用定长整数或 canonical UTF-8，但同一 kind 只能有一个编码。

### 状态、错误和所有权

- STATUS 带 affected、insert_id、in_transaction、autocommit 和 wait_timeout。
- ERROR 带 code u16、五字节 SQLSTATE 和 bounded UTF-8 message。准备期错误和执行期错误继续在对应请求阶段返回。
- 第一版继续复用 `mors_call` 的返回 buffer 和 token。Rust 分配一个完整帧，Go 在 `mors_call` 返回后复制到 Go-owned byte slice，解析完成后调用 `mors_buffer_free`。
- Go 不保存 Rust 指针，也不把 Rust slice 暴露给 MySQL 协议层。异常、decode 失败、context cancel 和连接关闭都必须进入同一个 token release defer。
- 每个 execute 和 fetch 只允许一个未释放 response token。backpressure 继续通过同步 `mors_call` 和 pending cursor 实现，暂不引入共享内存队列。
- cancel 只设置当前 statement 的 cancel 状态。断连关闭 cursor 并丢弃 pending batch。下一个 statement 先 reset cancel，再建立新的 sequence。
- 旧 gateway 只看到 JSON。typed batch 必须通过 ABI feature bit 或显式协商确认。未协商时保持 JSON，未知 feature bit 和未知 frame type 都拒绝。

### 入口策略

控制操作、engine/session open、SET、DML 状态、错误和管理入口继续使用 JSON。第一版只让一个 SELECT 结果入口选择 typed batch，保留 JSON 对照入口。不能因为结果格式已经二进制就一次性替换所有 serde_json 调用。

## 后续实施顺序

1. 先用纯 Rust 和纯 Go 单元测试定义帧头、长度溢出、未知 frame type、未知 Cell kind、NULL bitmap、offset 越界和错误帧。
2. 再让一个结果入口返回 typed batch，保留当前 JSON 入口作为逐样本对照。普通查询、prepared、结果元数据、结果哈希和错误阶段必须相同。
3. 再迁移 fetch、取消、断连和慢消费。每个阶段都验证 token 释放、pending cursor、连接重用和失败原子性。
4. 最后迁移其他执行和管理入口，并更新 ABI 契约、feature bit、兼容矩阵和客户路径。

C-09.1 的边界是一个可协商的 typed batch SELECT 结果入口和它的 fetch 生命周期。它不改 `Reply`、Cell、现有 JSON 控制操作、Go 网关职责、8 MiB JSON 契约或 storage format。Hash Join、ORDER BY 和子查询仍按 C-08 当前范围处理，不能借本 ADR 扩大算子并行化。

## 限制与未覆盖项

- 本轮没有前后协议对照，因此没有二进制吞吐、延迟或 GC 收益结论。
- Rust Request parse、内核执行、Reply JSON serialize 和 C buffer 分配仍是一个测量区间。
- 没有把同一持久库交给独立 Rust runner 做纯内核耗时对照。当前 runner 使用 Go 真实入口和 `t.TempDir` 合成数据库，后续需用共享 manifest 补齐。
- 本轮没有引入 Arrow、FlatBuffers、Protobuf、bincode 或其他依赖。
- 基准没有覆盖网络传输、MySQL 文本结果转换和 MySQL 二进制结果转换。Go MySQL 转换仍是 Go 网关职责，typed batch 只替换 Go 与 Rust 的内部结果传输。
- `near_8m_binary` 的 18 MiB 结果通过三帧完成，不能解释为单帧超过上限。单行超限场景单独验证了 1037 错误。


## C-09.0 证据补修

本轮 runner 每个正式样本只调用一次公共 `Session` API。阶段字段在没有同次 test-only 观测时保持为零，避免用第二次 SQL 执行伪造分段成本。只读场景机械核对五次结果哈希、行列形状，错误场景核对 1037/HY001、1064/HY000 和 1146/42S02。特殊场景要求五次完整重复，并把慢消费、取消 pending cursor 与断连后新 session 的结果写入 `target/c09-binary-batch-baseline-fix/`。

本轮仍是 JSON 基线和协议设计，没有实现二进制结果帧，也没有性能收益结论。


## C-09.1a codec contract (2026-12-22)

C-09.1a fixes the test-only typed column batch contract. The fixed header is 49 bytes at offsets 0, 8, 10, 11, 15, 17, 25, 33 and 41 for magic, version, frame type, flags, header length, frame length, statement, cursor and sequence. `frame_len` includes the header. Version 1 accepts frame types SCHEMA=1, BATCH=2, STATUS=3, ERROR=4, END=5 and CANCEL_ACK=6. Header length is 49..256, frame length is at most 8 MiB, and fields are at most 4 MiB. Columns are capped at 4096 and rows at 1,048,576. Unknown flags, versions, types and cell kinds, truncation, checked-arithmetic overflow, mismatched identifiers or sequence, invalid UTF-8, malformed NULL bitmap, non-monotonic or out-of-range offsets, and trailing bytes reject the complete frame. NULL bits are low-bit-first and NULL values have no payload. Variable columns carry exactly `row_count + 1` little-endian offsets. ERROR carries u16 code, five ASCII SQLSTATE bytes, u16 message length and bounded UTF-8 message.

The Rust and Go tests independently decode the fixed END and one-row batch golden bytes plus hand-mutated invalid frames. The codec remains outside production SQL routing, JSON, ABI negotiation, Reply, cursor and token lifecycle. Future integration must copy the complete `mors_call` buffer into Go-owned bytes and release the token on every exit path. No Rust borrow crosses the boundary.

The contract takes DuckDB's fixed schema, column vectors, validity mask, cardinality and stream boundary from `src/include/duckdb/common/types/data_chunk.hpp`, `src/common/types/data_chunk.cpp`, `src/common/types/vector.cpp`, `src/main/capi/v2/capi_v2_data_chunk.cpp` and `src/include/duckdb/main/query_result_stream.hpp`. It takes MatrixOne's batch/vector/nulls separation and lifecycle awareness from `pkg/container/batch/batch.go`, `pkg/container/vector/vector.go`, `pkg/container/nulls/nulls.go`, `pkg/vm/pipeline/pipeline.go` and `pkg/vm/process/process2.go`. Their internal binary formats, mpool, process and pipeline are deliberately not adopted. Arrow C Data Interface is deferred because this ABI has no release callback or borrowed-lifetime contract.

This slice has no SQL route, ABI feature negotiation or performance result. Decimal metadata, temporal display semantics, vectors, STATUS and full schema fixtures remain next-step coverage before production SELECT integration.

### C-09.1a补修状态

共享 `testdata/c09-1a-typed-batch/` fixture 已由 Rust 和 Go 测试直接读取，包含 END、定长整数 batch、混合 NULL/Text/JSON-shaped/Binary/Vector/Vector64 batch、STATUS、ERROR，以及 magic、version、type、flags、length、sequence、截断、UTF-8 和 trailing bytes 反例。codec 对 NULL bitmap 的低位优先规则按非 NULL 数量消费定长值，变长列固定 `row_count + 1` offsets，Vector/Vector64 校验 dimension。该实现仍是测试域协议代码，没有默认 SQL 路由、ABI 协商或性能结论。

### C-09.1a semantic codec closure

`testdata/c09-1a-typed-batch/manifest.json` is the canonical fixture manifest. Rust and Go read the same `.bin` files and perform semantic checks. The legal set includes SCHEMA, signed/unsigned/float batch, mixed NULL/Text/JSON-shaped/Binary/Vector/Vector64 batch, STATUS, ERROR, END and CANCEL_ACK. Mixed batch assertions include NULL rows, exact text and binary payloads, f32/f64 dimensions and every vector element. Negative fixtures are read by both languages and classify magic, version, type, flags, length, identity, sequence, truncation, UTF-8, SQLSTATE, kind, bitmap, offset, dimension and resource failures. The codec remains test-owned and does not change the JSON SQL route.

### C-09.1a fixture normalization closure

每个负例 fixture 从对应合法 frame 派生，只改变一个协议字段或一个 payload 约束。`start.bin` 从 `batch-mixed.bin` 复制，仅把列 9 的终点 offset 从 3 改为 2，保留 magic、版本、frame type、flags、header、frame length、identity、sequence、schema、bitmap 和所有 payload 合法，因此只触发 `offset`。Rust 和 Go 都遍历同一 manifest 并读取同一 `.bin`，逐字段比较合法结果和错误类别。Go 固定宽度列按 kind 读取，NULL 只减少读取次数，ERROR 返回 fixture 中实际的五字节 SQLSTATE。默认 SQL 继续走 JSON，没有 ABI feature negotiation，也没有性能收益结论。

### C-09.1a semantic closure (2026-12-22)

Rust and Go now compare every legal fixture result to the same manifest `expected` object, including all schema fields, every batch column, NULL positions and values, STATUS fields, and ERROR code, SQLSTATE and message. Both decoders reject sequence values at or above 65,536, enforce decimal width 1..38 with scale no greater than width, apply the 4 MiB field limit before allocation, and classify fixed-width payload size failures as `length`. The added `bad-decimal.bin` is derived from `schema.bin` by changing only the decimal width from 10 to 39. This remains a test-only contract with the JSON SQL route and ABI unchanged.

### C-09.1a final gate hardening (2026-12-22)

The Rust and Go fixture tests assert the exact canonical manifest case count. `sequence-limit.bin` is derived from `end.bin` with only the eight-byte sequence field at offset 41 changed from 0 to 65,536, and both decoders classify it as `sequence`. This is an independent upper-bound negative case alongside `bad-sequence.bin`, which continues to cover a sequence mismatch. The codec remains test-only and the default SQL path remains JSON.

## C-09.1b-2 typed 与 JSON 同输入性能对照（2026-12-23，最终证据）

本轮唯一最终 benchmark 的源码基线是 `f19ffd7dc039cfd58540b278348f992a1eb05cf4`。最终 commit SHA 记录在 `target/c09-1b-2-typed-json-final-evidence/final-commit-sha.txt`。所有性能数字和结果 hash 均来自唯一文件 `target/c09-1b-2-typed-json-final-evidence/typed-json-report.json`。后续 Go 窄测使用不匹配性能测试的精确过滤器，没有覆盖该 JSON。

测试在同一 Linux Docker 工具链、同一合成数据库和同一会话条件下，交替调用公共 `Session.Execute(ctx, sql)` 与 `Session.ExecuteTyped(ctx, sql)`。每个场景 warmup 2 次，正式重复 10 次。每次成功结果都核对行数、列数、列定义、NULL 位置、值顺序、Reply 状态和完整 Reply SHA-256。p50、p95、p99 都来自每组 10 个正式样本。p95 和 p99 接近最大样本，只用于方向判断。性能数字是 Go 端到端调用成本，包含 Rust 执行、C bridge、结果传输和 Go 解码。当前没有独立 Rust 阶段计时。

| 场景 | 完整 Reply hash | JSON p50/p95/p99 | typed p50/p95/p99 | JSON/typed alloc B | JSON/typed GC cycles/pause ns | JSON frames/bytes | typed frames/BATCH/bytes |
|---|---|---:|---:|---:|---:|---:|---:|
| `select_1` | `a8b918f409644d5742b8faca17d727c8d7284f522fc08177b299130dad76d603` | 29.4 µs/80.4 µs/80.4 µs | 36.8 µs/58.3 µs/58.3 µs | 3344/5238 B | 0/0/0/0 | 1/168 B | 4/1/275 B |
| `integer_null_narrow` | `21f537c3b37bcdee89f0b98a9507220dd44e68a21a032f359b4a1d36ac525eec` | 133.1 µs/160.8 µs/160.8 µs | 153.5 µs/200.5 µs/200.5 µs | 4112/5704 B | 0/0/0/0 | 1/251 B | 4/1/283 B |
| `narrow_1000_rows` | `4af48e75f76e07178a7e1f2376cdc4fb27f9b9f0cc3f0330b69238b65c02ab88` | 1.36 ms/1.41 ms/1.41 ms | 670.4 µs/854.7 µs/854.7 µs | 434634/297625 B | 0/0/1/88291 | 1/88073 B | 4/1/44559 B |
| `wide_single_column_limit` | `600ee5c3180b7cc6f74ef5b011d8719778b88d094d8e6db8bb177b0a25c4821e` | 19.97 ms/24.81 ms/24.81 ms | 6.30 ms/9.98 ms/9.98 ms | 11156274/11550075 B | 10/346751/10/333287 | 1/3603471 B | 4/1/3601045 B |
| `multiframe_two_text_columns` | `3e70a0818af8a93023ae631115e1c7f53b7b7a0fdfe2a8db408bd5ef2267c47f` | 84.11 ms/94.61 ms/94.61 ms | 28.94 ms/37.24 ms/37.24 ms | 44165528/46230918 B | 8/342500/11/438458 | 2/14011860 B | 5/2/14002768 B |
| `near_4m_text` | `cb6ba78c5ac03157caafa31866fa05cfef120df472e31c08f521e5cf70264484` | 23.47 ms/28.21 ms/28.21 ms | 7.35 ms/11.46 ms/11.46 ms | 12090926/12522632 B | 8/328206/12/426791 | 1/3903746 B | 4/1/3901107 B |
| `near_4m_json` | `36932c9ce4ba433cb1439d6f75122aa23de75a21e0cc94c71f6b63933902175e` | 22.33 ms/26.19 ms/26.19 ms | 5.25 ms/7.35 ms/7.35 ms | 12091038/12535383 B | 7/236124/8/276041 | 1/3904978 B | 4/1/3902082 B |

7 个场景的 JSON/typed 逐字段结果和完整 Reply hash 均一致。`near_4m_text` 和 `near_4m_json` 的实际 wire 结果约为 3.9 MiB，不能称为接近 8 MiB。`multiframe_two_text_columns` 的总 wire 结果约为 14 MiB，JSON 为 2 帧，typed 为 5 帧、2 个 BATCH。typed 单列变长 payload 仍受 4 MiB 限制，超过该边界的单列结果未作为成功对照。

唯一 benchmark 的环境告警实际出现在 `benchmark.stdout` 第 5 行，证据位置是 `target/c09-1b-2-typed-json-final-evidence/benchmark.stdout:5`，内容为 `column maintenance stopped: column exceeds budget`。`benchmark.stderr` 没有该告警。benchmark 退出码为 0，告警没有造成 benchmark 失败，也没有造成结果 hash 不一致。该数据是在后台列维护停止后的合成测试环境中取得，不能外推到后台列维护持续运行时的完整性能。

本轮实测支持继续评估 typed plain SELECT 的类型扩展，但不足以宣布 typed 替代默认 JSON，也没有接入 prepared SELECT。未测项包括 prepared SELECT、boolean、float、decimal、日期时间、binary、vector 和其他当前 typed 不支持的 Cell 类型。额外 wire frame/byte 是补充观测，不替代公共 API 性能样本。
