# ADR 0147：ON DUPLICATE KEY IGNORE 的共同冲突忽略

- 日期：2026-11-19
- 状态：Confirmed（有界单机共同机制；集中验收见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/dialect/mysql/mysql_sql.y::insert_no_with_stmt/on_duplicate_key_update_opt` 同时接受 `INSERT IGNORE` 和 `INSERT ... ON DUPLICATE KEY UPDATE`，并在后者位置接受 `ON DUPLICATE KEY IGNORE`。该语法把 `OnDuplicateUpdate` 记为单个 `nil` 项。`pkg/sql/plan/build_constraint_util.go` 将它识别为 `onDuplicateIsIgnore`，`pkg/sql/colexec/onduplicatekey/on_duplicate_key.go::resetInsertBatchForOnduplicateKey` 在命中旧行或批内暂存行时跳过当前候选并继续下一行。

第 74 块已让 `INSERT IGNORE` 复用同一 `DuplicateState`，但锁定的 sqlparser 0.53 没有 `ON DUPLICATE KEY IGNORE` AST 节点。Rust 因后续 `IGNORE` 无法解析而拒绝该 MO 形式，官方 `dml/insert/on_duplicate_ignore.sql` 的四条冲突忽略语句及其结果查询全部失败。

## 决策

`sql.rs` 的 MO token 适配只识别括号深度为零的完整 `ON DUPLICATE KEY IGNORE` 词序列。删除该子句后由原 sqlparser 继续解析 VALUES、SET 或 SELECT 来源，随后仅在结果为普通 INSERT、尚未带 `IGNORE` 且没有其他冲突子句时设置既有 `Insert.ignore`。其他语句形状、重复冲突子句以及 `INSERT IGNORE ... ON DUPLICATE KEY IGNORE` 继续报错；`ON CONFLICT DO NOTHING` 不进入该规范化。

两种 MO 冲突忽略拼写因此共享同一个 AST 标记。canonical SQL 使用等价的 `INSERT IGNORE` 形式完成 AST 往返，SQL PREPARE/EXECUTE 与普通执行取得相同命令。没有新增冲突 AST、执行分支或按表名、语句和官方行号的特判。

既有 `write.rs::DuplicateState` 继续按候选顺序检查持久行及本语句暂存行的主键和唯一索引，跳过冲突候选并登记成功插入的行键和唯一键。`Sequences::fill` 仍在过滤前分配序号；被忽略候选消耗序号，自治高水位不随业务 ROLLBACK 回退。持久表、会话临时表、唯一索引、NOT NULL 与语句原子性、严格 DML 除零关闭、事务和重开均复用第 74 块及其后续块的 owner。

## 与 MO 的具体差别及边界

MO 使用唯一列 LEFT JOIN、向量 batch 和 `OnDuplicatekey` 算子。Rust 复用行式暂存映射和既有 redb 写事务，没有移植物理计划或新增写状态机。

本块接受 `ON DUPLICATE KEY IGNORE` 在 VALUES、INSERT SET、INSERT SELECT、普通执行、SQL PREPARE、持久/临时表、ROLLBACK 和重开中的共同冲突忽略语义，以及与既有自增消耗、除零、NOT NULL 和多唯一键顺序规则的组合。`INSERT IGNORE ... ON DUPLICATE KEY UPDATE`、两种 IGNORE 语法叠加、PostgreSQL `ON CONFLICT`、ODKU 更新主键/唯一键、通用错误抑制、外键、分区、越界裁剪和完整 INSERT 冲突语法不在本块范围。

没有新增依赖、存储字段、存储格式、ABI、wire、spill 或预算变化；最大格式 v68，ABI 14，feature bits 31。现有 4 MiB 内部读预算和 16 MiB 写集边界不变。真实断电、满盘、跨进程恢复及多写者语义不由本块声明验证。

## 聚焦验证

`insert_ignore.rs` 新增两个测试，覆盖三种 INSERT 来源、参数化 SQL PREPARE、已有及批内主键/唯一键冲突、除零写 NULL、被忽略行的序号消耗、NOT NULL 语句原子性、临时表、ROLLBACK、重开及非法组合守护。

冻结候选 SHA256 `8ee11ccee14d6d3b24db2002553784243e3928dcaa0eba73a4e37d81ddc529cb`。未改官方 `dml/insert/on_duplicate_ignore.sql` 从第 77 块程序的 **7 成功/8 失败/0 忽略/0 异常** 变为 **15/0/0/0** 严格完整通过；INSERT IGNORE、ODKU edge 和事务 PREPARE 三份相邻守护保持原计数，success/error 与各自基线逐字一致。完整命令、集中回归计数及逐行证据见 `docs/mo-regression.md` 和 `compatibility/results/2026-11-19-on-duplicate-key-ignore-final-audit-macos-arm64.json`。
