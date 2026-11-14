# ADR 0103：有界派生表来源

> 2026-11-14：单派生来源的累计 4 MiB 中间物化限制由 ADR 0120 的行流执行替代；最终客户端结果、分组和其他未改造来源的预算保持。派生来源随后接入 ADR 0099 的 JOIN/逗号来源绑定与执行，LATERAL 和相关派生表仍拒绝。

## 决定

SELECT 的单个 FROM 来源或现有 JOIN/逗号来源成员可以是非 LATERAL 派生查询，允许多层嵌套及部分列别名；内外层分别复用已实现的过滤、投影、排序、LIMIT 和聚合。内层可使用现有普通表连接或已有单来源视图；重复输出名、过多列别名及不支持的内层子句明确报错。派生查询的绑定输出在内部保留 `Kind`，不从线协议列元数据反推类型；所有来源先完成输出 schema 与列别名绑定，再绑定外层表达式和 ON。连接成员可省略别名，此时只允许非限定列绑定和通配展开，不暴露内部替代名称。参数的聚合位置检查逐层执行，聚合识别不跨越内层查询。

整条查询只取得一个当前租户事务视图，逐个检查真实表的 SELECT 权限和系统目录可见性；单来源视图继续走原有定义者/调用者权限链。预处理和执行分别鉴权，派生路径不复用单表权限缓存。最多接受 8 层派生来源，另受 SQL 解析深度上限约束；各层物化结果的 JSON 编码字节累计超过 4 MiB 即拒绝，并继承底层扫描、连接和分组的现有预算及取消检查。这是逻辑预算，并非总 RSS 或精确分配上限。当前先计算内层再绑定外层，外层 `LIMIT 0` 也可能触发内层预算错误；不做优化下推或 spill。

## 参考与实测

- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`pkg/sql/plan/query_builder.go::buildTable`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/query_builder.go#L4773) 和[派生结果绑定](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/query_builder.go#L5217)使用内层输出名和类型创建新的绑定环境，并处理列别名。本实现借鉴其查询边界及实际行为，适配已有 sqlparser、事务和权限执行路径，不复制 MO 计划树。
- [PostgreSQL 表表达式文档](https://www.postgresql.org/docs/current/queries-table-expressions.html#QUERIES-SUBQUERIES)说明子查询输出作为外层关系、别名和作用域的关系；具体行为以 MO 原用例及隔离对照为准。此前 [ADR 0099](0099-bounded-table-joins.md) 实际运行 DataFusion 46.0.1 的连接样例；其事务快照、逐来源鉴权、取消、内存计费及 sqlparser 版本适配仍未验证，故本阶段不引入该依赖。
- 前一冻结二进制的官方混合报告中，**756 条/98 份**的实际来源拒绝被 AST 粗分为派生表或表函数；其中也有其他 JOIN、函数或前置错误，文件和错误类别可重叠，不能据此预测通过数。官方 case/result 是主要验收，隔离无挂载 MO 4.2.8 / Connector-J 只作补充，镜像与固定源码是否同版 **Unverified**。[逐步差异](../../compatibility/results/2026-11-12-derived-probe-macos-arm64.json)包括 24 步主探针及 11 步布尔探针。

## 尚未对齐

LATERAL/相关派生表、CTE、通用 UNION、优化、spill 和多来源持久视图仍未实现；后续 DISTINCT、独立/相关谓词子查询及有界 UNION 共同类型对齐分别有 [ADR 0104](0104-select-distinct.md) 和 [ADR 0106](0106-independent-predicate-subqueries.md) 的有限实现。相关谓词可位于派生表外层并引用其输出，派生表内部仍屏蔽 ancestor scope。为保证旧读取器能读取视图定义，含派生表的 CREATE VIEW 明确拒绝。预处理中的复杂参数类型仍继承现有绑定限制。列标签、错误码、类型转换、collation 和完整元数据未对齐：隔离参考中数值结果标志不同，布尔派生列的 JDBC 类型和 wire 类型也不同；11 组布尔探针的数据行一致，但完整输出均有差异。隔离 MO 参考中测试过的无别名派生表均以 1248 拒绝，不能据此推断所有版本的全部错误行为；当前 Rust 的有界 JOIN/逗号来源行为以本块未改官方原 case 为准。
