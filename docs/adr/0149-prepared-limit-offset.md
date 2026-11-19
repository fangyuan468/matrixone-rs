# ADR 0149：PREPARE 的参数化 LIMIT/OFFSET 共同求值

- 日期：2026-11-19
- 状态：Confirmed（有界单机共同机制；集中验收见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/query_builder.go::bindLimit` 使用 `pkg/sql/plan/limit_binder.go::LimitBinder` 绑定 LIMIT/OFFSET。非负整数归一为 `uint64`，整数字符串经 CAST 转为 `uint64`；参数表达式同样保留到执行期并经 CAST 求值。显式 NULL 和负数在绑定或求值时拒绝。官方 `prepare/prepare.test` 直接覆盖整数参数、数值字符串参数及 LIMIT+OFFSET，`optimizer/pushdown.test` 覆盖 JOIN 的参数化排序分页。

Rust 在准备阶段把所有 `?` 替成 NULL 以推导元数据。共享 `query::row_count` 因而把直接 LIMIT/OFFSET 参数提前当成显式 NULL，PREPARE 失败，后续 EXECUTE/DEALLOCATE 只能级联报语句不存在。CTAS 的分类器还用整条语句的参数总数统一拒绝建表，混淆了 AS SELECT 查询参数与列定义或表选项参数。

## 决策

`sql.rs::Bind::pre_visit_query` 只在准备阶段把直接的 LIMIT/OFFSET `?` 替换为中性行数零，同时保留参数计数。显式 NULL 不经过该替换，仍在准备期报错；其他表达式和其他位置的参数保持原绑定规则。SQL PREPARE 保存原始 SQL，二进制 PREPARE 也在执行时编译原 SQL，因此 EXECUTE 不使用该中性值，而是按原顺序绑定真实参数。

`query::row_count` 继续统一执行 LIMIT/OFFSET 求值，新增对文本值的既有 `numeric_cast::cast(..., Kind::Uint64)` 受检转换。整数字面量、整数参数和合法无符号十进制文本因而共用全排序、主键有序扫描、LIMIT/OFFSET TOP-N、JOIN、派生表、UNION、INSERT SELECT 和有序 UPDATE 的既有行数入口。NULL、负数、浮点及其他非法值保持明确错误，不引入隐式截断。

CTAS 在绑定前单独检查移除 AS SELECT 后的建表 AST，列定义和表选项中的参数继续返回原有 `parameters in CREATE TABLE are not implemented`。AS SELECT 的参数可以进入既有查询路径；内部 `Command::Create` 保存其参数总数，使 SQL PREPARE/EXECUTE 的参数个数校验与其他命令一致。CTAS Schema 推导、实际物化、原子建表和写入继续复用 `insert_select::materialize` 与 `write::execute`。

MO 使用计划 LimitBinder、参数表达式和 CAST。Rust 保持每次 EXECUTE 重新编译原 SQL 的既有边界，在行式查询前求值行数，没有移植物理计划或新增分页执行器。

本块接受普通 SELECT、排序/TOP-N、JOIN、派生表、UNION、CTAS、INSERT SELECT 和有序 UPDATE 中直接 `?` 的 SQL/二进制 PREPARE，以及对应整数字符串常量和参数。任意行数表达式参数、完整预编译计划缓存、完整协议元数据和其他 DDL 参数不在本块范围。

没有新增依赖、存储字段、存储格式、ABI、wire、spill 或预算变化；最大格式 v68，ABI 14，feature bits 31。现有 4 MiB 内部读预算和 16 MiB 写集边界不变。真实断电、满盘、跨进程恢复及多写者语义不由本块声明验证。

## 聚焦验证

`sql_prepare.rs` 新增两个测试，覆盖整数和数值字符串参数、重复 EXECUTE、SQL/二进制 PREPARE、普通扫描、TOP-N、JOIN、派生表、UNION、CTAS、INSERT SELECT、有序 UPDATE、合法文本常量、显式 NULL、负数、浮点、非法文本及建表定义参数守护。未改官方 `prepare/prepare.test` 和 `optimizer/pushdown.test` 用于直接验收，LIMIT、UPDATE 和事务 PREPARE 原文件用于相邻守护。

最终冻结程序 SHA256 为 `21ec7030eaebd04860ad7d13142c5b8e43b66bcbbae02d5c6b9127279e0eecd9`（size 28104610，mtime `2026-11-19 08:24:41 +0800`）。PREPARE 从 **477/31/0/0** 变为 **486/22/0/0**，恰好解除第 **252、254、255、257、258、259、263、266、268** 行；pushdown 从 **31/9/1/0** 变为 **33/7/1/0**，恰好解除第 **38、41** 行。三份相邻守护 success/error 与基线逐字一致，五份均无丢失成功、新增失败行或共同错误块变化。最终 14 个 Rust 集中目标 **95 通过、0 失败、0 忽略**，make build、扩大全目标 Clippy、格式、18 项脚本单测、inventory 和 diff check 通过。完整命令、逐行结果、45 个最终产物和 45 个基线产物见 `docs/mo-regression.md` 与[机器审计](../../compatibility/results/2026-11-19-prepared-limit-offset-final-audit-macos-arm64.json)。
