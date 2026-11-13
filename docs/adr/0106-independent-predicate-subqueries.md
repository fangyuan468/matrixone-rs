# ADR 0106：有界独立谓词子查询

后续接续：[ADR 0119](0119-string-expansion.md#搜索及切分冻结验收与标量表达式接续)复用本 ADR 的执行和隔离边界，增加独立单列标量子查询。下文“标量不属于本阶段”描述本 ADR 原始范围；当前验收以 ADR 0119 的新候选记录为准，不能从谓词子查询的历史通过推断标量能力通过。

## 决定

在 SELECT 表达式中支持不引用外层列的 `EXISTS`、`NOT EXISTS` 及单列 `IN`、`NOT IN` 子查询。子查询按自己的来源和列作用域绑定，复用派生来源的执行、真实对象鉴权和调用者事务视图；准备和执行都检查底层对象。执行时按查询缓存结果，限制最多 8 层、32 个不同子查询、100 万次逐行比较，结果的 JSON 编码字节累计超过 4 MiB 拒绝；继承取消和已有扫描限制。字节预算是逻辑额度，并非 RSS 或精确分配上限。`IN` 区分空集合、匹配、NULL 与无匹配；没有安全支持的类型组合应显式拒绝。

`EXISTS` 先绑定原查询，再跳过普通的非去重输出值；排序键、分组键及已规划的聚合参数仍求值，派生表和持久视图的内层输出不跳过。包含数字序号排序的查询暂保留原输出求值，避免依赖尚未完整实现的普通查询序号绑定。存在性与 `IN` 的完整行分别缓存，不能把省略输出的结果用于 `IN`。优化仍不完整：例如 `HAVING COUNT(*) = 0` 时，参考可以消除无用的 `MAX(id + 大整数)`，当前仍会在聚合阶段报溢出。

相关子查询、多列行值、标量及量词子查询、子查询写入、LIMIT 中的谓词子查询和持久视图定义均不属于本阶段，不能因独立子查询实现而静默接受。对持久视图，预处理和实际写入都经过限定名绑定，拒绝子查询。完整类型转换、优化下推、spill、错误和协议元数据仍有差异。无新外部依赖、ABI 或存储格式。

## 依据

- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`base_binder.go::baseBindSubquery`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/base_binder.go#L516) 为子查询建立嵌套绑定范围并保留输出列数和类型；[`flatten_subquery.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/flatten_subquery.go#L74) 区分 EXISTS、IN、相关引用及其他量词。本实现适配现有事务与表达式执行器，不复制其计划树。
- 现有 [`sqlparser 0.53.0` 的 `InSubquery` / `Exists` AST](https://docs.rs/sqlparser/0.53.0/sqlparser/ast/enum.Expr.html) 提供独立子查询边界和否定标志，继续复用它及其 visitor，不增加第二个 SQL 解析器。[PostgreSQL 子查询表达式文档](https://www.postgresql.org/docs/current/functions-subquery.html)给出 IN、NOT IN 的 NULL 和空集合语义；版本行为以 MO 原结果及隔离对照为准。此前 [ADR 0099](0099-bounded-table-joins.md) 实际试过 DataFusion 46.0.1，其 redb 快照、逐来源鉴权、取消、内存计费和本项目 sqlparser 版本的集成尚未验证，因此不将其样例直接接入内核。
- 本项目派生来源已经在同一事务视图逐来源鉴权并返回真实内部 schema，可复用该路径；既有 `IN` 列表的三值比较不能通过把结果机械转成常量列表来替代，包括空集合、类型、内存预算及准备时鉴权。
- DISTINCT 二进制的官方全量混合报告重新扫描到直接报子查询未实现 1065 次、涉及 54 份文件；其中含 `IN (SELECT ...)` 文本的有 454 次/19 份，含 `EXISTS` 的有 159 次/8 份，类别可能重叠，其他前置失败也可能存在，不能按此预测通过数。原 case/result 为主要验收。
- 隔离无挂载 MO 4.2.8 / Connector-J 合成探针确认空集合、NULL、相关引用及行值行为；29 步中旧版 24 步、候选 15 步完整输出不同，候选三处数据行差异为相关、行值及不同类型空集合比较被拒绝。镜像与固定源码是否同版 **Unverified**，[差异证据](../../compatibility/results/2026-11-12-predicate-subquery-probe-macos-arm64.json)不代替原用例。
- 另一个[隔离投影探针](../../compatibility/results/2026-11-12-predicate-subquery-projection-probe-macos-arm64.json)含 29 步，24 步完整输出不同；唯一行/错误结果差异是上面的聚合/HAVING 案例，其余包含标签、错误码和建库 affected rows。普通及 JOIN 的溢出投影被跳过，而 `DISTINCT`、排序别名、分组键、聚合参数及派生表过滤所需值中的溢出仍报错，与所测参考的成败一致。参考错误码为 1690，本实现为 1264。
