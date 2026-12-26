# ADR 0141：64 位 AUTO_INCREMENT 建表起点与分配时列范围校验

- 日期：2026-11-18
- 状态：Implemented（有界共同机制；集中验收结果见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/tree/create.go::TableOptionAutoIncrement` 以 `uint64` 保存表级起点。`pkg/sql/plan/build_ddl.go` 把非零表选项转换为序号偏移；此处不按目标整数列上限拒绝起点。实际分配仍由 `pkg/incrservice/types.go` 和 `pkg/incrservice/column_cache.go` 执行，分配值在目标列回调中做范围校验。因此建表可以接受超过列上限的起点，首次及后续自动分配按各自实际值失败，并继续消费自治序号。

同一固定源码的 `pkg/sql/plan/function/list_builtIn.go` 和 `func_unary.go` 将无参 `LAST_INSERT_ID()` 定义并执行为 `T_uint64`/`uint64`。该返回类型是宽自增值读回的必要依赖。

Rust 锁定的 sqlparser 0.53 把 `CreateTable.auto_increment_offset` 定义为 `Option<u32>`，更宽的合法 `uint64` 表选项在 parser 阶段失败。`Sequences::create` 又提前按列上限拒绝起点，改变了 MO 的建表与分配边界；`LAST_INSERT_ID()` 则尝试把内部 `u64` 转成 `i64`，超过 `i64::MAX` 时返回不支持错误。

## 决策

在现有 MO dialect token 适配层识别顶层 CREATE TABLE 的表级 `AUTO_INCREMENT` 整数值。能由 `u32` 表示的值继续走原 AST；只有超出 `u32` 且能由 `u64` 表示的值被暂存到编译命令的独立 `Option<u64>` 元数据中，AST 内保留零占位以完成既有参数形状和 canonical SQL 往返。普通执行与 SQL PREPARE 共用该编译结果，CTAS、其他语句及表选项保持原路径。

`write.rs` 将暂存值与原 AST 的小值统一交给现有 `Sequences::create`，非零表选项优先于会话 `auto_increment_offset` 的规则不变。删除建表时的列上限预检，保留第 70 块 `Sequences::fill` 的分配后校验、具体 1690/22001 诊断和自治高水位。主行、主键和索引仍在原业务事务中原子失败；ROLLBACK 和重开不回退已经消费的序号。

无参 `LAST_INSERT_ID()` 的绑定类型改为 `Kind::Uint64`，求值直接返回 `Cell::UInt`。现有文本、无符号二进制结果编码及会话状态继续作为唯一 owner，覆盖包括 `1<<63` 和 `u64::MAX` 在内的成功生成值；失败分配不更新最后成功值。

## E-14.7 显式事务建表

允许原有显式事务建表支持范围内的持久表指定普通和宽起点。固定 MO 4.2.9 的空库对照在显式事务中接受两种表示，回滚后可用同一 DDL 从原起点重新建表。固定 MO 源码 `f964de9b` 的 `build_ddl.go` 统一处理会话值、零表选项和非零覆盖，`column_cache.go` 负责实际分配及溢出。DuckDB `c3bea7d6` 的 `sequence_catalog_entry.cpp::NextValue` 也集中管理计数和溢出，采用自己的有符号序号语义。

mors 只放开建表起点的事务准入。建表和业务行仍由原事务发布，序号对象和已消费的值仍按 [ADR 0004](0004-local-auto-increment.md) 自治提交。撤销建表后重建会分配新的序号对象。重复 `IF NOT EXISTS` 沿已授权的写路径保留已有对象和高水位。

## 与 MO 的表示差别和边界

MO 的 AST 直接保存 `uint64`，Rust 只在 sqlparser 字段容量不足时把同一值随命令传递，没有第二套序号存储或按表名、用例和数值特判。持久表使用既有 `sequences.redb`，临时表使用既有会话 sidecar；两者共享建表起点和分配校验。

本块接受完整 `uint64` 建表起点的有界解析适配、建表后按目标整数列范围校验、宽值 `LAST_INSERT_ID()` 读回，以及这些规则在持久/临时表、SQL PREPARE、自治 ROLLBACK 和重开中的组合。普通整数字面量诊断、LOAD DATA、AUTO_INCREMENT DEFAULT 校验、ODKU 自增更新、`NO_AUTO_VALUE_ON_ZERO`、GLOBAL offset、`auto_increment_increment` 和分布式序号保持独立边界。

没有新增依赖、存储字段、存储格式、ABI、wire、spill 或预算变化；最大格式 v68，ABI 14，feature bits 31。真实断电、满盘及跨进程恢复不由本块声明验证。

## 聚焦验证

新增 `auto_increment_create_start.rs` 三个测试。产品改动前，两个 BIGINT 宽起点测试均因 1064 parser error 失败，signed TINYINT 起点 254 测试因建表时 1264 错误失败；实现后三个测试全部通过。覆盖 signed/unsigned BIGINT 的 `9223372036854775806` 起点、超过 `i64::MAX` 的生成值及读回、SQL PREPARE、signed TINYINT 254/255/256 连续失败、失败后的空行集、持久高水位、业务 ROLLBACK、重开和临时表。

相邻六个测试目标在更新直接受影响的 `LAST_INSERT_ID()` UInt 断言及建表延迟校验预期后为 **30 通过、0 失败、1 个既有 v55 reader 条件忽略**。`unsigned_bigint` 同时固定 `u64::MAX` 的成功读回，旧实现中的“不支持无符号 LAST_INSERT_ID”预期已按 MO 返回类型修正。

最终 12 个集中目标为 **60 通过、0 失败、3 个既有旧 reader 条件忽略**，用时 **727.79 秒**。扩大全目标 Clippy 初次检出本块 `question_mark`，改为 `?` 后重新顺序执行十二目标、Clippy 和 release build；最终 Clippy 为 exit 0、830.08 秒，构建为 exit 0、66.13 秒。inventory 为 433 个代码文件、123768 行，最大格式 v68、ABI 14、feature bits 31 保持不变。

冻结二进制 SHA256 `a782ce83d19ff74f7493f49caf135b934214ee0a8d7240ab8f357d34c961d68a`（size 28061314，mtime `2026-11-18 21:29:39 +0800`）串行回放五份未修改官方原文件。主 `auto_increment.sql` 从 300/21 变为 **321/0** 严格完整通过，恰好解除第 108–114、313–319、324–330 行，新增成功 21、丢失成功 0、新增失败及共同错误块变化均为 0。`auto_increment_columns.sql` 保持 276/10，索引元数据 89/0、ODKU edge 66/0、事务 PREPARE 101/0，后四份 success/error 与第 71 块基线逐字一致。columns 的十条独立失败仍属于整数字面量诊断、LOAD DATA 和 AUTO_INCREMENT DEFAULT 校验，故 `selected_official_files_accepted=false`。逐行记录、45 个最终证据产物哈希及验证边界见 `docs/mo-regression.md` 与 `compatibility/results/2026-11-18-auto-increment-create-start-final-audit-macos-arm64.json`。
