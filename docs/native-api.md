# Go 与 Rust 原生接口

**当前 ABI 15.3。** [C 头文件](../api/native/mors.h)定义布局与所有权，[Rust 导出](../crates/bridge/src/lib.rs)给出运行版本，[Go 启动检查](../internal/kernel/native.go)要求主版本 15、次版本至少 3。ABI、存储格式 91 和 MOBJ v2 独立演进。历次 ABI 变更及旧实验见[归档](archive/2026-12-17/native-api.md)。

## 调用边界

仅 [internal/kernel](../internal/kernel/) 调用 cgo，仅 [crates/bridge](../crates/bridge/src/database.rs) 导出 C ABI。数据库对象和 SQL 语义留在 Rust 内核。网关按列定义生成文本和二进制 MySQL 响应。

| 接口 | 调用者责任 |
|---|---|
| `mors_abi_version`、`mors_feature_bits`、`mors_kernel_version` | 启动时核对版本与能力。版本字符串在进程生命周期内有效，不释放 |
| `mors_call` | 只在同步调用期间借用有效输入字节，检查返回状态、长度与 token。请求使用 UTF-8 JSON envelope。默认结果使用 JSON envelope，显式 `result_format: "typed_batch"` 的 plain 或 prepared SELECT 返回 `MORSBCH1` typed frames。网关可显式选择 `typed_batch_or_json`。两种结果都通过同一个 `MorsBuffer` 和 token 返回 |
| `mors_buffer_free` | 使用 Rust 返回的 token 恰好释放一次。禁止 C.free、释放后读取或复用 token |

## 从准备到取完结果

1. 认证和打开会话由受信任的进程内调用完成。客户端不能自行指定内部句柄或身份。会话选择数据库时由 Rust 校验。15.2 加入的 `has_current_database` 供 COM_FIELD_LIST 使用。
2. `execute` 的 `prepare` 表示准备阶段。15.3 增加 `prepared_execution` 标明二进制预处理的执行。typed prepared execution 的请求固定为 `prepare: false`、`prepared_execution: true` 和 `result_format: "typed_batch"`，调用者必须先用 JSON `Prepare` 注册 SELECT。省略 `result_format` 沿用 JSON。准备和执行可携带同一个非零 `prepared_id`。准备时由调用方指定 ID，执行时须传入原 SQL，Rust 使用准备时的默认库重新绑定。每连接最多 32 个登记，关闭时以 `release_prepared`、`handle` 和 `prepared_id` 释放。省略 ID 沿用原生入口的当前库语义。详见 [ADR 0226](adr/0226-binary-prepared-session-context.md)、[Go 请求构造](../internal/kernel/database.go) 与 [Rust 分派](../crates/bridge/src/database.rs)。
3. [请求和响应上限](../crates/kernel/src/types.rs)各为 8 MiB。结果还有后续行时返回 `cursor=1`，Go 在同一会话用 `fetch` 继续读取，直到 cursor 为 0 或缺省。每连接保存一份待取结果。单行放不进一帧时返回资源错误。严格 typed 结果在首帧发布前完成一次执行和预编码，默认全局待取内存配额为 128 MiB。单个严格结果达到固定 128 MiB 内存水位后，只有超额尾帧写入既有私有临时溢写文件。其他连接已占满共享待取配额时仍返回 `1037/HY001`，不能用溢写绕过共享配额。临时文件默认受进程级 256 MiB 溢写配额约束，`MORS_SPILL_MAX_BYTES` 可以收紧该上限。单帧、单列和请求上限不因溢写改变，首帧延迟包含完整执行和编码时间。
4. 列定义与值分别传输。整数保持有符号或无符号精度，二进制值、向量和 NULL 各有类型。要同时核对准备期列定义、执行结果列定义和实际编码值。

## 生命周期与故障

- 会话内串行，连接之间可以并发。桥接层管理引擎、会话、待取结果、LOCAL 数据流和响应缓冲区。当前公开句柄上限为 32 个引擎、1024 个会话（网关默认 64，可经 `--max-connections` 调整至 1024）、256 个 LOCAL 流，未释放响应最多 1024 个且合计不超过 128 MiB。
- 取消与关闭不能等待长 SQL 持有的会话执行锁才发出取消信号。Cancel 在 pending 锁内取走已完成但未消费的续批，此时只丢弃旧结果并允许直接重用会话。没有 pending 时才向 engine 发出执行取消信号，执行前、执行中和 Fetch 已取走 pending 的窗口都保留该信号。ResetCancel 是唯一清除执行取消信号的操作。取消会立即释放被丢弃结果的临时文件和待取内存配额，之后不能再 Fetch 旧帧。释放会话时处理未完成请求与未提交事务。已确认提交不可因晚到的取消改报回滚。底层 I/O 取消时延没有硬保证。
- C 调用者负责保证输入指针可读。panic 不能跨越 ABI，捕获 panic 也不能恢复进程中止或内存破坏。Go race 测试不能证明 Rust 和原生依赖无并发问题。

## 验收与后续

接口改动按[开发门禁](development-gates.md)核对版本混用、C 布局、错误输入、重复释放、关闭与取消竞争、跨帧读取、真实驱动和恢复。阶段 C 的[二进制批量通道](roadmap.md#stage-c)分为两步。C-09.0 的 JSON 基线已完成，C-09.1a 定义并验证 typed column batch 契约，C-09.1b-1 接入显式、未广告的窄 plain SELECT 结果路径，C-09.2 接入已有 JSON Prepare 后的 typed prepared SELECT。默认 JSON 和 MySQL 网关协议保持不变，ABI 15.3 的布局和 `MorsBuffer` 所有权保持不变。C-09.3b 的 plain 和 prepared typed SELECT 支持 Decimal（精度 1–76）、Date、DateTime、Timestamp、Time 和 Binary。保留零 scale、会话时区显示和二进制长度有无，原始字节还原为 JSON 整数数组。C-09.3a typed 路径支持boolean（含 NULL）、uint8/16/32/64、无显示精度的 float32/float、有符号整数、NULL、文本/VARCHAR 和 JSON，并通过同一会话 fetch 读取后续批次。C-09.3c 为 plain 与 prepared SELECT 接入定长 VECF32(d) 和 VECF64(d)，维度为 1–4096，wire kind 分别为 12 和 13。SCHEMA 和 BATCH 携带相同维度，NULL 只占位图，每批单列 payload 上限 4 MiB。Go 恢复原有 vector 列与 vector 或 vector64 Cell，按锁定的 zmij 输出浮点 JSON，f32 的定点指数为 −6 到 12，f64 为 −5 到 15。C-09.3c 当时未接入 FLOAT(M,D)、DOUBLE(M,D)、vector_normalized、动态维度向量、vector_metric、BLOB、CHAR、其他未列出的 Cell 类型和 ERROR typed frame。typed capability bit 仍未广告。53 个 C-09.1a fixture 不变。详见 [ADR 0206](adr/0206-typed-select-result-bridge.md)。C-09.3c 未跑 benchmark。取消、pending 清理、token 释放和 session 重用沿用 plain typed 生命周期。

## C-09.4a 自适应结果

`execute` 指定 `result_format: "typed_batch_or_json"` 时要求 `prepare: false`，否则返回 1235 / 0A000。普通和预处理执行均只运行一次 SQL，不调用严格 SELECT 预检。首帧以 MORSBCH1 开头时消费 SCHEMA → BATCH* → STATUS → END，序号从 0 递增。无列、超出准入限制或无法无损映射到网关时返回原 JSON 信封，错误也使用 JSON。后续 fetch 不切换格式。已完成续批由 Cancel 或消费完成清理，执行取消信号须用 reset_cancel 明确清除。已成功返回的单帧写入保留成功状态。

内核的列批计算和结果编码各自决定执行路径。[网关对照测试](../internal/gateway/typed_streaming_test.go)中，定长向量列、CHAR 和 BLOB 可以返回二进制列批，`L2_NORM(v)`、`NORMALIZE_L2(v)` 和 `SUBVECTOR(v,1,1)` 的结果仍用 JSON。内核中的微秒值由[桥接层](../crates/bridge/src/typed_batch/sink.rs)按原有 DATETIME 和 TIMESTAMP 格式输出，TIMESTAMP 依会话时区显示。

[`StreamHits`](../internal/kernel/database.go) 按自适应请求的响应首帧统计二进制列批和 JSON，SQL 错误也计入 JSON。JSON 计数为零只说明这些响应使用了二进制列批。要确认执行时是否转成行，须另查列批直出路径。

kind 9 的 dimension 固定为 0。scale 为 0、1、2、3、4、5 分别表示无长度 VARCHAR、有长度 VARCHAR、无长度 TEXT、有长度 TEXT、无长度 CHAR、有长度 CHAR。无长度时 width 必须为 0，有长度时保留完整 u32（包括 0）。这是与 bridge 同步升级的内部约定，ABI 15.3 和 feature bits 不变。每批最多 1,048,576 行和 1,048,576 个单元格，最多 4096 列，单列数据最多 4 MiB，全帧含位图和偏移最多 8 MiB。定宽数据只存非 NULL 值，批次切片仅在回调期间有效。

## C-09.4b 预编码批次

ABI 15.3、`feature_bits = 31` 和 `MorsBuffer` 所有权不变。受支持的 SELECT 在执行期按列写入批次，完整执行和预编码成功后才发布 SCHEMA。空结果也有一帧零行 BATCH，四帧序号依次为 0、1、2、3。Fetch 以 O(1) 取出队首内存或临时文件批次，已交付缓冲由调用方按 token 释放。取消、reset_cancel、会话关闭、替换 Execute、错误和消费完成都会清理未取帧及临时文件。单个严格结果达到固定 128 MiB 内存水位后只溢写超额尾帧，默认进程级溢写上限为 256 MiB。共享待取内存配额不足仍返回 `1037/HY001`。队列占用与尚未交付的内存编码结果相关，不保留 DataChunk 或执行预算租约。

自适应模式在首帧发布前可将已编码的批次和在建批次还原为行，继续处理剩余行，无需重跑 SQL。桥接层再按完整结果判断能否使用 typed 帧，无法使用时返回 JSON。非法列值仍可沿此回退，待取内存配额中途耗尽时返回 `1037/HY001`，不进入会放大内存的回退。严格模式在直出期间发现超限或不支持的值时返回 JSON 错误信封，不发布半截结果。严格模式的首帧在完整执行和预编码结束后才发布。

原生查询暂存行结果和恢复自适应前缀时也使用 128 MiB 全局待取内存配额。JSON 首帧发布前核对每行与信封能否装帧，后续 Fetch 顺序消费。Go 物化入口继续返回完整结果，每次物化限制为 256 MiB。计入当前批的展开估计后，可能在已保留容量小于上限时返回 `1037/HY001`。调用方须先检查错误，出错时丢弃已返回的部分行。网关缓冲完整编码结果另有每次 256 MiB 的限制。网关的多帧 JSON 使用逐帧回调和单次 MySQL 行编码，首帧前暂存到连接持有的私有临时文件，回放时只读取当前行。网关的暂存额度为进程级 256 MiB，写入时同时计入当前工作行与文件副本，超额返回 `1037/HY001`，消费、失败及断连关闭文件后归还占用。各层限额独立生效，未限定进程常驻内存峰值。详见 [ADR 0223](adr/0223-result-continuation.md) 和 [ADR 0227](adr/0227-bound-semantics-and-gateway-result-budget.md)。
