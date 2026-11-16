# ADR 0128：DATETIME／TIMESTAMP 动态默认值与 ON UPDATE 共同时间列

- 日期：2026-11-16
- 状态：有界单机机制已实现；官方验收以当日兼容性记录为准。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/build_util.go::buildOnUpdate` 绑定列上的 ON UPDATE 表达式，保留原始 SQL 并将表达式转换到目标列类型。`pkg/sql/plan/build_update.go` 与 `bind_update.go` 在 UPDATE 投影中为没有显式赋值且带有 ON UPDATE 表达式的列注入该表达式；显式赋值使用用户表达式。`bind_insert.go` 在 ODKU 更新表达式中执行同样的未显式赋值注入，因此普通 UPDATE 与 `INSERT ... ON DUPLICATE KEY UPDATE` 共享此规则。

`build_ddl.go` 负责建表和 ALTER 的列元数据，`build_show_util.go` 及 `pkg/catalog/tuplesGen.go` 将动态默认值和 ON UPDATE 表达式投影到 SHOW 与目录。既有 Rust 只支持 TIMESTAMP 的无精度 `DEFAULT CURRENT_TIMESTAMP`，普通 UPDATE 和 ODKU 都没有未显式赋值列的自动更新时间，DATETIME 动态默认值也不受支持。

## 决策

`schema.rs` 使用 sqlparser 0.53 的 `ColumnOption::OnUpdate` 进入统一列绑定。DATETIME/TIMESTAMP 接受 `DEFAULT CURRENT_TIMESTAMP` 和 `ON UPDATE CURRENT_TIMESTAMP`，两者均可带 0–6 的整数精度；其他列类型、表达式和超出范围的精度明确拒绝。动态默认值继续由 `ColumnDefault` 表示，新增可选表达式精度；`ColumnOnUpdate` 只保存受限表达式的规范 SQL 和可选精度，不引入通用目录表达式求值器。

`write.rs` 的 `updated_row` 是普通 UPDATE 与 `DuplicateState::update` 的唯一行投影入口。所有显式赋值读取原始行；随后仅为未显式赋值的 ON UPDATE 列生成时间。自动时间、动态默认值和显式 `CURRENT_TIMESTAMP()` 使用同一 `EvalContext::statement_time`，所以一条语句中的多行及多个时间列共享时钟。无显式精度时先保留微秒，再由目标 DATETIME/TIMESTAMP 赋值边界按列精度舍入；显式精度先按表达式精度求值，再进入同一目标转换。DATETIME 经会话时区从 UTC 时间戳转换为本地时间，TIMESTAMP 继续保存 UTC canonical 值。

SHOW CREATE、SHOW COLUMNS 和 information_schema.columns 从同一持久 Schema 投影动态默认值及 `on update current_timestamp[(scale)]`。可空 TIMESTAMP 无默认值时 SHOW CREATE 保留 `NULL DEFAULT NULL`。查询、视图、聚合和生成器构造的派生字段不继承 ON UPDATE 写属性。

## 持久化版本与读取器保护

`Field.on_update` 和动态默认表达式精度是可选 serde 字段。旧的无精度 TIMESTAMP 动态默认值保持原序列化形状。ON UPDATE、显式动态默认精度以及新的 DATETIME 动态默认值要求存储格式 v68；CREATE 和 ALTER ADD 在提交时升级，未提交、失败、空操作和回滚不升级。Engine 接受格式 1–68，存储打开时校验元数据类型、精度和最低版本，真实 v67 读取器以既有 `unsupported storage format` 拒绝 v68 数据库。

行格式、行键、索引、redb 事务和 ABI 保持不变。无新增依赖、wire 或 spill；最大格式 v68，ABI 14，feature bits 31。

## 与 MO 的具体差别及边界

MO 在计划投影中保存并执行 ON UPDATE 表达式，Rust 将当前支持的受限时间表达式元数据放在行式 Schema 中，并在 redb 写事务内直接求值。Rust 没有移植 MO 的向量批次、计划树或通用 ON UPDATE 表达式执行框架，现有索引、写入预算、原子提交和单写者边界保持。

本块只接受上述 CURRENT_TIMESTAMP 时间列、普通 UPDATE、ODKU、SQL/二进制 PREPARE、ALTER ADD、目录和重启的已验证子范围。通用 ON UPDATE 表达式、其他时间函数、完整 ALTER、完整预编译协议、分布式事务和跨实例能力不属于本块。
