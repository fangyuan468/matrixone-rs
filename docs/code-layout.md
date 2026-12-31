# 代码导览

按问题找入口。完整文件列表和物理行数由 [make inventory](code-size-report.md) 维护。设计边界看[系统架构](architecture.md)，开发顺序看[路线图](roadmap.md)。查询执行路径按[统一查询执行入口](adr/0200-single-query-executor.md)核对。

主线结构风险和后续拆分顺序见[基础架构审计](architecture-foundation-audit.md)。当前清单检查顶层及十个子目录的显式模块依赖，拆分大文件前仍须补做函数级调用图、Tarjan SCC、外部引用和逐段等价性核对。

## 从客户端追到查询结果

| 发生了什么 | 先读哪里 | 继续追什么 |
|---|---|---|
| 服务启动、版本和关闭 | [cmd/mors](../cmd/mors/) | [网关](../internal/gateway/)的握手、连接与协议处理 |
| 结果类型或二进制编码不对 | [gateway/result.go](../internal/gateway/result.go) | Rust 返回的列类型、长度和符号。不要在 Go 猜 SQL 返回类型 |
| ABI 版本、请求、释放或取下一帧 | [internal/kernel](../internal/kernel/) | [桥接层](../crates/bridge/src/database.rs)的句柄、pending、fetch 和 token，见[接口契约](native-api.md) |
| Go↔Rust 通道成本或结果分帧 | [internal/kernel/database.go](../internal/kernel/database.go) | 核对 JSON 请求、[TypedBatch 解码](../internal/kernel/typed_batch.go)、JSON 应答与 C 缓冲区所有权。分帧 Fetch 仍可能读取 Rust 端已预编码的全部帧 |
| 会话、权限和预处理不一致 | [engine.rs](../crates/kernel/src/engine.rs) | [SQL PREPARE](../crates/kernel/src/engine/session_prepare.rs)、[来源授权与路由](../crates/kernel/src/engine/select_source.rs) |
| 列名、类型、参数或表达式错误 | 薄门面 [sql.rs](../crates/kernel/src/sql.rs) 与按前端阶段拆分的 [sql/](../crates/kernel/src/sql/)（`frontend`、`command`、`dialect`、`snapshot`、`relation`、`normalize`、`parse`、`bind_params`、`classify`、`cte`、`executable_comment`）、[bind.rs](../crates/kernel/src/bind.rs) | [类型](../crates/kernel/src/types.rs)、[算术](../crates/kernel/src/arithmetic.rs)、[求值](../crates/kernel/src/expr.rs)及列批表达式 |

S-01b 已完成。`sql.rs` 保留编译入口和重导出。方言、解析、规整、参数绑定、语句分类、CTE 和快照等职责已移入 `sql/`，外部调用方保持不变。

## 绑定、优化与执行

以下路径相对 [crates/kernel/src/](../crates/kernel/src/)。编译入口已拆入 [execute/compile/](../crates/kernel/src/execute/compile/)，执行时沿 [execute/physical/](../crates/kernel/src/execute/physical/) 的算子树核实真正命中的路径。目录中 `mod` 负责计划、共享上下文和算子分发，`runtime_filter`、`scan`、`pipeline`、`hash_join`、`aggregate`、`sort`、`window` 分别负责运行时过滤、扫描、流水线、哈希连接、聚合、排序与窗口。编译递归统一由 SharedCompile 调度，绑定逻辑节点在 `execute/compile/logical.rs`，通用绑定描述在 `execute/plan.rs`，物理生成集中在 `execute/compile/lower.rs`。来源绑定在 `execute/compile/source.rs`，语法识别在 `execute/compile/syntax.rs`，仍需经过 SQL 绑定器的内部槽位标记由 `execute/compile/slots.rs` 处理。

| 职责 | 关键文件 | 排查重点 |
|---|---|---|
| 准入与准备 | `execute/route.rs`、`execute/compile/mod.rs`、`execute/compile/select.rs` | 共同绑定、准备列定义、执行期读视图，以及不支持形状的错误 |
| 表达式与分组 | `execute/compile/expr.rs`、`execute/compile/group.rs`、`execute/expression.rs`、`arithmetic.rs`、`string_functions/unary.rs` | 列槽、参数身份、类型化常量、求值时点、标量和列批共用的算术结果类型 |
| JOIN、聚合与窗口 | `execute/compile/join.rs`、`execute/join.rs`、`execute/physical/nested_loop.rs`、`execute/aggregate.rs`、`aggregate/core.rs`、`execute/window.rs`、`execute/physical/window.rs` | 候选键、空组、排序、预算与溢写 |
| 集合、派生来源、视图 | `execute/compile/set.rs`、`execute/set.rs`、`execute/physical/set.rs`、`execute/compile/select.rs`、`engine/view_binding.rs` | 分支类型对齐、来源权限、共享物化及读者生命周期 |
| 子查询 | `execute/compile/subquery.rs`、`execute/subquery.rs`、`execute/physical/subquery.rs` | 外层依赖槽、中间块、候选列批与索引、SINGLE 多行错误、MARK 三值逻辑、语句内复用及候选读取上限 |
| 批次与资源 | `batch.rs`、`batch/compact.rs`、`batch/lease.rs`、`execute/scheduler.rs`、`cpu_pool.rs`、`execute/spill.rs` | 批量传递、内存租约、工作线程复用与 CPU 许可、任务与文件释放 |

角色规则目录在 `engine/role_rule_catalog.rs`，授权选项在 `engine/role_grant_options.rs`。行头和当前位置的编码在 `storage/column_engine/row_metadata.rs`，发布与位置变更归 `storage/column_engine/layout.rs`。

列槽解析归 [bind/columns.rs](../crates/kernel/src/bind/columns.rs)，比较符与标量哈希键归 [keys.rs](../crates/kernel/src/keys.rs)，行大小估算归 [types.rs](../crates/kernel/src/types.rs)，连接顺序规划归 [execute/compile/join_order.rs](../crates/kernel/src/execute/compile/join_order.rs)。

**子查询执行。** [语句上下文](../crates/kernel/src/engine/subquery.rs) 负责描述、视图授权、缓存和统计。[编译器](../crates/kernel/src/execute/compile/subquery.rs) 解析依赖，[物理探测入口](../crates/kernel/src/execute/route.rs) 向 [SINGLE 和 MARK](../crates/kernel/src/execute/physical/subquery.rs) 传递槽值。`query.rs` 保存投影元数据、锁源标识、EXPLAIN 与扫描谓词辅助。`aggregate.rs` 保存聚合签名、类型规则和关联绑定诊断。聚合的读取、状态和结果均由物理算子驱动。`exec_guard.rs` 的物理执行计数仅在测试构建启用。

## 写入、可见性与检索

| 职责 | 源码入口 | 关键边界 |
|---|---|---|
| 会话写者准入与锁 | [engine.rs](../crates/kernel/src/engine.rs)、[row_locks.rs](../crates/kernel/src/engine/row_locks.rs)、[select_lock.rs](../crates/kernel/src/engine/select_lock.rs) | 区分写门、单行锁与锁定读 |
| 提交与可见性 | [sql_writes.rs](../crates/kernel/src/rocks/sql_writes.rs)、[visibility.rs](../crates/kernel/src/rocks/visibility.rs) | 事务发布、读者等待、结果未知与恢复 |
| 目录、身份和列存 | [storage.rs](../crates/kernel/src/storage.rs)、[object_ids.rs](../crates/kernel/src/object_ids.rs)、[column_space.rs](../crates/kernel/src/rocks/column_space.rs) | 当前格式、ID 分配、持久化边界 |
| 冷热读取 | [column_engine](../crates/kernel/src/storage/column_engine/)、[object.rs](../crates/kernel/src/storage/column_engine/object.rs) | 版本选择、列裁剪、MOBJ 校验及对象缓存 |
| 写集与索引 | [write.rs](../crates/kernel/src/write.rs)、[write/](../crates/kernel/src/write/)、[indexes.rs](../crates/kernel/src/indexes.rs)、[temporary.rs](../crates/kernel/src/engine/temporary.rs) | S-01c 已完成。51 行的 `write.rs` 保留重导出和测试入口。`write/` 中由 `assignment` 管赋值和默认值，`insert` 管绑定和重复键，`stage` 管列暂存，`referential` 管外键级联，`dml` 管目标写入 |
| 向量和全文 | [schema.rs](../crates/kernel/src/schema.rs)、[vector_metrics.rs](../crates/kernel/src/vector_metrics.rs)、[ivfflat.rs](../crates/kernel/src/ivfflat.rs)、[fulltext.rs](../crates/kernel/src/fulltext.rs) | 分开验证 DDL、索引维护、实际命中与过滤后结果 |

## 哪里补测试

- 查询路径计数和计划回归看 [execute/compile/tests.rs](../crates/kernel/src/execute/compile/tests.rs)。行为回归进入 [integration](../crates/kernel/tests/integration/) 的对应领域，由[统一入口](../crates/kernel/tests/integration.rs)加载。
- 客户端三入口看 [query_source_test.go](../internal/gateway/query_source_test.go)。句柄与恢复看 [internal/kernel](../internal/kernel/)。只测内部求值无法证明协议结果正确。
- 只在 [mors-kernel](../crates/kernel/) 和 [mors-bridge](../crates/bridge/) 内按职责组织 Rust 实现。共同维护一份状态或资源的代码放在一起，保持依赖无环。文件行数仅作审查提示。门禁、工具链和测试环境见[开发门禁](development-gates.md)。

[write/execute.rs](../crates/kernel/src/write/execute.rs) 保留互递归的 `execute` 和 `execute_with_columns`。`guard` 负责保护和克隆，`input` 定义输入和目标，`prepare` 提供删除排序、值数量和主键辅助，`bulk_load` 和 `alter` 分别负责批量装载和表结构变更。

S-01d 已完成。[engine.rs](../crates/kernel/src/engine.rs) 作为稳定入口，持有 Engine、Session、事务和写门状态、析构逻辑、测试钩子及重导出。[engine/](../crates/kernel/src/engine/) 中新增的实现按以下职责查找。

- `lifecycle` 管打开、格式校验、租户初始化和会话创建，`admission` 管写入准入、停止和取消唤醒。
- `metadata` 管关系授权、虚拟系统行和视图定义者，`session_view` 管 CTE、读取视图和临时表版本。
- `session_execute` 管命令入口、绑定、读写准入、派发和收尾。`session_prepare` 解析 SQL 预处理命令，由 Session 按同一绑定和派发阶段运行已保存的语句。`session_transaction` 管隔离、快照刷新、锁升级和事务结束，`write_commit` 管持久写路由、列存发布及恢复提交。[ADR 0224](adr/0224-session-statement-stages.md)

## 当前结构集中点

[代码清单](code-size-report.md)由 `make inventory` 生成，列出文件、行数和显式依赖。[标量求值](../crates/kernel/src/expr.rs)仍服务于写入、默认值和部分表达式。[存储入口](../crates/kernel/src/storage.rs)管理视图和表目录访问。继续拆分时须核对调用链、事务与数据归属，行数只用于定位。

[冷块目录](../crates/kernel/src/storage/column_engine/catalog.rs)管理二进制块描述符、对象位置和固定代次。[热行元数据](../crates/kernel/src/storage/column_engine/row_metadata.rs)管理行头和当前位置的有界编解码。只有一个开发库布局，旧库须重建。
