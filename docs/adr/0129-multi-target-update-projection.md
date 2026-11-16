# ADR 0129：多目标 UPDATE 的隐藏行键与 SELECT/JOIN 物化计划

- 日期：2026-11-16
- 状态：Confirmed（有界单机共同机制；集中验收见 `docs/mo-regression.md` 的 2026-11-17 记录）。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/build_update.go::buildTableUpdate/selectUpdateTables` 将 UPDATE 来源构造成内部 SELECT，并只为实际写入目标建立更新上下文。`pkg/sql/plan/bind_update.go::bindUpdate` 为每个目标投影全部旧列和更新表达式，再构造新旧主键、索引列及 `UpdateCtx`；派生和其他未写来源保留在 JOIN 输入中。`build_constraint_util.go` 负责目标类型及约束计划，`pkg/sql/colexec/multi_update` 按目标消费这些投影并维护主表与索引。

既有 Rust 写路径只接受单张存储表，直接扫描目标行并在单表 Schema 上求值。该路径无法表达逗号目标、JOIN 来源、跨表原始行表达式，也不能区分无主键表中内容完全相同的两行。

## 决策

`sql.rs` 在 sqlparser 0.53 的 UPDATE 入口补充逗号来源，将其规范化为左结合 CROSS JOIN，并复用既有 JOIN 形状校验。`relation_bind.rs` 保留多来源限定名；单表 UPDATE 继续使用原绑定和执行路径。

`engine/multi_update.rs` 绑定实际 SET 目标及全部只读来源。每个目标依次投影“全部旧列、行身份、赋值表达式”，所有目标共享一个内部 SELECT/JOIN 查询。赋值表达式读取同一 JOIN 行的原始列值，目标之间的写入顺序不影响表达式结果。派生来源使用既有递归执行及权限检查，PREPARE 只绑定输出 Schema 和赋值类型，EXECUTE 才物化真实行。

`join.rs` 的内部 UPDATE 扫描在每个存储来源末尾追加真实 redb key。该键使用 MySQL 用户输入无法生成的方括号内部引用绑定；通配、NATURAL/USING、普通用户列、outer scope 和客户端元数据只遍历可见字段。派生行没有存储键，外连接未命中的目标键为 NULL 并跳过写入。

实际目标逐表要求 UPDATE 权限，只读持久来源要求 SELECT 权限；派生来源沿用 `derived_query` 的递归逐表授权。临时关系、多别名同时写同一物理表、视图写入及多目标 LIMIT 保持明确拒绝。本块不扩展 CTE UPDATE 或 UPDATE FROM。

## 写入与原子性

`WriteInput` 区分普通行集和装箱的多目标物化计划，目标元数据及物化输入由写层持有，执行引擎只负责绑定与生产该输入，避免 `engine` 与 `write` 反向依赖。`write.rs` 按目标切分投影，以 redb key 对 JOIN 重复命中去重；无主键的相同内容行因此仍分别更新，每个目标行的 affected rows 只计一次。

DEFAULT 在写阶段按目标 Schema 求值。物化表达式的值及 Kind 进入既有字符串、二进制、数值、DECIMAL、TIME、时间戳转换；未显式赋值的 ON UPDATE 列复用普通 UPDATE/ODKU 的同一语句时钟和辅助函数。主键变化重新计算行键，二级索引继续使用 `indexes::prepare/apply_prepared`。

所有目标先完成行转换、 NULL/类型检查、主键冲突、旧行存在性及索引预校验，再统一应用索引和 ROWS。错误由调用者现有 redb 写事务回滚，已暂存的其他目标不会提前可见。普通 INSERT、CTAS、ODKU 和单表 UPDATE 的 `Rows` 输入保持原路径。

## 与 MO 的具体差别及边界

MO 使用计划树、向量 batch、隐藏 Row ID 和 MultiUpdate/S3 writer。Rust 使用内部 SELECT AST、redb 行键、物化 `Row` 和现有行式索引写事务，没有引入向量执行器、分布式锁、spill、新存储格式、ABI 或 wire 契约。最大格式保持 v68，ABI 14，feature bits 31。

内部 SELECT/JOIN 继续受既有 4 MiB 结果或中间物化预算约束，多目标写集共享 16 MiB 序列化预算。本块接受窄测及所选官方案例证明的子范围，不声明通用大规模多表写、完整事务锁、完整预编译协议或分布式能力。
