# ADR 0205：Go 与 Rust 的二进制批量桥接

- 状态：已建立 JSON 基线，推荐后续实现版本化 typed column batch
- 日期：2026-12-22
- 范围：C-09.0
- 基线：`737df96467e516d40aee5ea86359c20804a75073`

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

runner 是 `internal/kernel/c09_binary_batch_baseline_test.go`，仅在 `c09baseline` build tag 下编译。`internal/kernel/c09_binary_batch_baseline_cgo.go` 是同一 tag 下的薄 C 调用包装。默认生产构建不会编译这两个文件。

测量走 Go `Session.Execute`、`Session.ExecutePrepared` 和 `Session.Prepare`。同一 runner 另用 test-only 观测重复真实 native call，区分以下边界。

- Go request marshal
- `C.mors_call` 整段时间
- Go response buffer copy
- envelope unmarshal
- Reply unmarshal
- 多帧 Rows append

`C.mors_call` 的时间同时包含 Rust Request JSON parse、SQL 执行、Reply JSON frame serialize、C buffer 分配和 registry 操作。本接口没有生产内核耗时钩子，因此本轮没有把这几段伪装成可独立归因的数字。要取得纯 Rust `Session::execute` 与同输入 Go 端到端的严格对照，后续应在同一容器和同一合成数据 manifest 下增加一个默认关闭的 Rust test-only runner。

环境证据和逐样本原始结果在 [`target/c09-binary-batch-baseline-fix`](../../target/c09-binary-batch-baseline-fix/)。

- Docker image 是 `mors-check:local`，digest 为 `sha256:a3a5b4c7b7bc0a7d85a88895099752bd52838274dd87308f031539fedd237a42`。
- Docker server 是 29.2.1，架构是 aarch64，4 CPU，约 7.7 GiB 内存，Ubuntu 24.04.4 LTS。
- Go runner 使用 Go 1.25 工具链，正式 runner 命令退出码为 0，见 `command-exits.txt`。
- 每个正式场景预热 1 次，正式重复 5 次。JSON 报告保存每次样本的结果哈希、分配、GC、字节数和阶段累计值。
- 数据全部由 runner 在 `t.TempDir()` 中创建，表名带 `c09_` 前缀，仅为本次合成测量使用。

### 正式场景结果

下表的 p50、p95、p99 单位是毫秒。响应字节包含 envelope，结果字节是 envelope 内 Value 的 JSON 字节。`frames` 是每次 `Session.Execute` drain 完成所观察到的帧数量。

| 场景 | 数据形状 | p50 / p95 / p99 | 平均请求字节 | 平均总响应字节 | 帧数 | 状态 |
|---|---|---:|---:|---:|---:|---|
| `select_1` | 1 行 × 1 列 | 0.032 / 0.051 / 0.051 | 131 | 180 | 1 | 通过 |
| `single_row_multi_column` | 1 行 × 4 列，整数、浮点、文本、NULL | 0.043 / 0.047 / 0.047 | 149 | 395 | 1 | 通过 |
| `mixed_types_and_metadata` | 3 行 × 13 列，全部要求的 Cell 类型和混排 NULL | 0.250 / 0.336 / 0.336 | 158 | 1,932 | 1 | 通过 |
| `narrow_1000_rows` | 1,000 行 × 2 列 | 1.569 / 1.595 / 1.595 | 168 | 88,085 | 1 | 通过 |
| `wide_240_rows` | 240 行 × 2 列，60,000 字节文本 | 85.395 / 87.919 / 87.919 | 191 | 14,413,660 | 2 | 通过 |
| `near_8m_text` | 100 行文本，约 6.0 MiB payload | 32.551 / 35.535 / 35.535 | 171 | 6,005,692 | 1 | 通过 |
| `near_8m_json` | 100 行 JSON，约 6.0 MiB payload | 36.751 / 39.292 / 39.292 | 171 | 6,007,581 | 1 | 通过 |
| `near_8m_binary` | 100 行 binary，约 18.0 MiB payload | 193.678 / 197.021 / 197.021 | 223 | 18,006,054 | 3 | 通过 |
| `one_row_over_8m` | 单行 150 个 60,000 字节文本列 | 8.664 / 8.862 / 8.862 | 2,829 | 95 | 1 | 预期 1037 错误 |
| `successful_set_state` | SET wait_timeout=3 | 0.037 / 0.042 / 0.042 | 149 | 146 | 1 | 通过 |
| `dml_insert_metadata` | 5 次自增 INSERT | 0.799 / 1.491 / 1.491 | 160 | 129 | 1 | 通过 |
| `prepared_success` | 5 次二进制参数执行 | 0.037 / 0.073 / 0.073 | 191 | 263 | 1 | 通过 |
| `prepared_error` | 5 次准备期语法错误 | 0.010 / 0.021 / 0.021 | 133 | 259 | 1 | 预期 1064 错误 |
| `execution_error` | 5 次执行期缺表错误 | 0.051 / 0.075 / 0.075 | 148 | 118 | 1 | 预期 1146 错误 |

`wide_240_rows` 的 240 行结果实际得到两帧。`near_8m_binary` 实际得到三帧。`one_row_over_8m` 五次都返回 `1037 (HY001): serialized result exceeds 8 MiB`。慢消费、取消后重用和断连后重用各执行 5 次，p50 分别是 95.374 ms、53.739 ms 和 54.311 ms，错误数组为空。慢消费额外保留 10 ms 消费间隔。

Go 分配和 GC 的原始值保存在 JSON。小结果 `select_1` 平均分配 3,325 字节和 62 次分配。1,000 行窄结果平均分配 434,914 字节和 6,074 次分配。240 行宽结果平均分配 44,644,203 字节和 1,553 次分配，5 次样本合计 11 次 GC、439,837 ns pause。文本、JSON、binary 近边界场景合计均出现 GC，binary 的平均 Go 分配约 54.1 MiB，说明 Go 解码和 binary 表示的复制成本已经可见。

修补后的正式样本完整结果哈希不在 ADR 中展开，防止长行被复制时遗漏。每个场景的 5 个哈希位于 `go-baseline.json` 的 `result_hashes` 和 `samples[].result_hash`。

### 计算成本与桥接成本

当前没有可靠的纯 Rust 内核分段时间。runner 仍提供两个可复核边界。

1. `Session.Execute` 总耗时覆盖 Go 请求构造、reset cancel、native call、Go 解码、fetch 和 Rows append。
2. test-only native runner 对同一 SQL 再走真实 `mors_call`，记录 Go marshal、C.mors_call、Go copy、envelope decode、Reply decode 和 append。`C.mors_call` 是 Rust parse、执行、JSON serialize 和 C buffer 管理的合计。

因此 240 行宽结果的 80.919 ms 不能写成 JSON 独有成本。它同时包含排序、列存扫描、Rust 行构造和三类跨边界解码成本。下一轮需要用同一数据 manifest 运行 Rust `Session::execute` test-only 计时，再用 `Session.Execute` 对齐，才可以计算桥接增量。本轮没有性能收益结论。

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
