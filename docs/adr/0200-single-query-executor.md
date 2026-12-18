# 0200 统一查询执行入口

状态为已实施，独立验收待完成。基线为 `5057861c7738a7ce8a4a5a02b3cf562f6b61c472`，接续 [0199](0199-unify-vector-executor-p3c3.md)。

Session 继续选择授权上下文、事务视图、历史关系和锁持有期。普通查询、两类预处理、视图和写入的查询来源使用同一列批编译器。准备只描述列定义，执行使用当前参数和读视图。编译返回不支持形状时，调用边界产生明确的 1235 / 0A000。内部算子选择可以拒绝某个算法并继续选择另一个算法。

固定 MatrixOne 在 createPrepareStmt 先调用 buildPlanWithAuthorization，由查询计划构造准备列定义。DuckDB 的 CreatePreparedStatementInternal 以同一 Planner 生成计划和结果列，在参数信息完整后才生成物理计划。本库采用共同编译和列定义生成，保留执行期权限与快照检查。MO 的 TP 编译产物保存与 DuckDB 的跨次物理计划复用依赖各自的事务和失效契约，本轮沿用本库的执行期重绑。[固定 MO f964de9b](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go#L1334-L1383) · [DuckDB c3bea7d6](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/main/client_context.cpp#L337-L394)

表扫描保留物理查找和列裁剪。历史目录映射和锁身份来自当前语句的读视图。DML 保留语句检查点以及存储写入职责，子查询由已绑定的 SINGLE/MARK 计划消费。算子使用原有 Budget、CPU 调度、取消与溢写。对客户端列定义、行值和错误阶段用三个真实协议入口对照，对路径切换用测试内物理执行次数核对。

## 锁、候选与执行边界

单来源的 WHERE EXISTS 和整数列 IN 用物理谓词从列批读取探测参数。JOIN 来源和关联子查询的候选分区仍可编译为半连接或反连接，保留嵌套探测的构建次数。互补的 EXISTS 与 NOT EXISTS 只有在依赖槽、候选键和无过滤的物理来源一致时才能共用一个候选索引，每个谓词独立求值和缓存分区结果。视图定义、锁跟踪和主键候选重写保留各自的约束。CTE spool 与同语句独立子查询仍可按确定性、安全上下文和绑定条件复用，语句结束后释放。测试比较同一计划的批探测与逐值探测，检查两种算法的行值、扫描次数以及取消和失败时的预算归还。

`query.rs` 保留结果列元数据、标量及 APPLY 的 EXPLAIN 展示、锁来源和共享扫描谓词。`aggregate.rs` 保留聚合签名、数值类型、绑定规则和物理聚合引用的实现。`engine/subquery.rs` 继续维护 DML 和锁定读的子查询描述、依赖绑定、授权、语句内共享与统计，实际执行进入 SINGLE 或 MARK。

| 编译边界 | 调用者与反例 | 对外处理 |
|---|---|---|
| `compile_select` 未产出完整计划 | `select_general_inner`、`describe_select`。例如 `SELECT a FROM t1 GROUP BY a HAVING EXISTS(SELECT c FROM t2 GROUP BY c HAVING SUM(a)=c)`，其中 `t1(a INT)` 和 `t2(c INT)` 存在 | 直查和两种准备入口均返回 1235 / 0A000 |
| 持久视图绑定 | `bind_query`。对上例执行 `CREATE VIEW v AS SELECT ...` | 返回 1235 / 0A000 |
| 多来源 EXPLAIN 计划 | `explain_general`。例如 `EXPLAIN SELECT p.id FROM p JOIN absent_table q ON p.id=q.id`，其中 `p(id INT)` 存在 | 沿用 EXPLAIN 对无法生成计划的形状或未解析的关系返回 1235 / 0A000 的行为 |
| 子查询独立或关联绑定尝试 | `bind_subquery_query` 和 `describe_subquery_for_row`。以第一行的跨层聚合为反例 | 独立绑定后可尝试依赖槽绑定。描述阶段可再用带外层作用域的同一编译器，未支持的形状返回 1235 / 0A000 |

解析阶段拒绝 `SELECT DISTINCT ON (grp) grp FROM w`。直查和两种准备入口均返回 1235 / 0A000，测试计数确认未打开物理计划。

DECIMAL SUM 的定长求和与双扫描仍是专用物理算法。选择前先取得统一编译的结果描述，索引点查、历史或私有读视图和锁定读走适用于该语句的物理计划。适用范围内的全文密集候选仍按既有有序扫描读取，稀疏候选保留点读。

沿用 [ADR 0119](0119-string-expansion.md#split_part-计数列转换与四文件验收2026-11-14) 的 SPLIT_PART 计数列范围检查。固定 MO 将第三个参数绑定为 UINT32。对已有的无过滤、无限制、直接整数列形状，物理投影先按同一读视图检查计数批次，再计算拆分结果。无排序、去重或投影过滤的查询可在求值前截取输入，避免 LIMIT 之外的拆分错误。[固定 MO f964de9b](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_builtIn.go#L2779-L2797)

## 兼容边界

普通无显式分组、无派生来源的单来源或无来源 SELECT 在共同绑定阶段登记子查询及其来源作用域，重复引用共享配额。达到 32 个仍可执行，第 33 个触发 1037 / HY001。主线的两种准备入口已有此限制，但普通查询可以越过该检查。现在三个入口应用同一预算边界。聚合分组、集合分支、多来源绑定和 DML 行子查询分别沿用其适用的物理资源契约。

固定 MO 共同查询的真实客户端对照覆盖子查询行数、权限与事务状态。DuckDB 1.4.3 另验证了关联视图的 COUNT、含 NULL 的 IN，以及准备后写入导致标量从一行变多行时在执行期失败。保留执行期基数检查，并在下一条查询继续使用同一连接。

本轮从固定 MO 选取 19 份原始 SQL 和预期结果。主线和候选使用同一份清单、比较器和 60 秒配置。3c-3 的原始清单归档不可用。逐句对比主线时，3,955 条实际比对语句中 3,284 条匹配、671 条为既有差异，另有 138 条上游忽略，无异常。跨层聚合 HAVING 的范围诊断在准备期返回 1235 / 0A000。限定名中的本地关系存在但列缺失时，绑定报告缺列。
