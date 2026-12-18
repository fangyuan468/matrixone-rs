# 0200 统一查询执行入口

状态为已合入。A-04 查询执行路径审计通过，库内旧快照目录及 PITR 策略兼容待清理。受测主线为 `0db3c954b988ce2f1f171ba5f2a4ec711cbeeb45`。A-4 实施基线为 `5057861c7738a7ce8a4a5a02b3cf562f6b61c472`，接续 [0199](0199-unify-vector-executor-p3c3.md)。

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

## A-4 全文评分、去重和关系读取

主线 `5057861c` 和 A-4 原候选 `e6457a91` 用同一合成语料，经 COM_QUERY、SQL PREPARE/EXECUTE 和 COM_STMT_PREPARE/EXECUTE 对照。主线直接评分为 FLOAT，类型码 4、宽 23，原候选为 DOUBLE，类型码 5、宽 53，CTAS 同步受影响。评分缓存在 `fulltext::ScoreCache::eval` 已产生 f32 分数，校验器和列批表达式共用 FLOAT 类型。裸过滤继续检查成员资格，零分命中仍保留。固定 MatrixOne 两个评分函数也声明 float32。[固定 MO f964de9b](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_builtIn.go#L13294-L13313)

主线 `query.rs:2192–2210,2373–2445` 先以可见投影去重并保留首行排序键，再排序和应用 LIMIT/OFFSET。实测 DISTINCT 首行由主线 id=2 变为原候选 id=1，重复奇偶值的排序也翻转。物理去重沿用 HashAggregate，以可见列分组，对命中的隐藏评分保留每组首值，再交给 Sort 或 TopN。只有编译器生成的评分顺序可携带隐藏键。显式 ORDER BY 优先，保留 DISTINCT 的列范围校验。

顶层直接投影与 CTAS 用非 NULL 评分筛出命中行。持久视图和派生来源保留关系行，未命中的评分为 NULL。主线对照中直查返回 3 行，持久视图与派生来源均返回 6 行。原候选三处均返回 3 行。复用持久视图安全绑定的定义上下文和派生来源标记控制隐式过滤，这两个关系来源也保留显式排序和原有的 LIMIT 行选择。主线实测，无显式排序且 LIMIT 2 的视图和派生来源都取到 id=1,2。显式 WHERE 继续通过成员资格谓词筛选。派生来源评分一并使用共享 FLOAT 类型。原候选持久视图的绑定列定义已经是 FLOAT。

搜索式 CASE 使用固定 MO 的绑定规则。MO 将裸 MATCH 绑定为 float32，再将 WHEN 条件传给 caseCheck，该检查接受布尔、整数和无符号整数类型。全文索引重写在其后进行。列批 CASE 快速路径遇到裸 MATCH 时回到同一计划的标量表达式绑定，由共享检查返回 20203 / HY000。显式比较继续以评分求值，零分与 NULL 可以区分。[CASE 与 MATCH 绑定](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/base_binder.go#L577-L598) · [caseCheck](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/operatorSet.go#L91-L106) · [全文重写](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/apply_indices_fulltext.go#L700-L754)

固定版真实客户端也在直查和两类准备入口复现裸 MATCH 的 20203 / HY000，失败后同一连接可执行 SELECT 42。MO 的显式 CASE 比较返回 20105 / HY000，mors 延续已有的标量比较，零分命中给出 true，NULL 给出 false 分支。固定 MO 的视图投影会筛选命中行，视图 COUNT(*) 则返回 6，CTAS 原例报语法错误。这几项按 mors 既有行为验收。MO 的直接评分字段类型码为 4、宽 4。mors 的协议宽度沿用 23。

六份固定版全文原件使用相同预期结果、比较器和 60 秒配置。专项预跑的 728 条实际比较中有 692 条匹配、36 条既有差异，另有 3 条上游忽略。与 A-4 原候选逐句相同。与主线相比，只有 `fulltext/fulltext1.sql` 第 65 行新增匹配和第 67 行的既有错误文本变化，均已在原候选出现。这一范围的回放与上述合成语料分开登记。

## A-4 集合分支的全文评分

隐式评分排序和投影的命中过滤限于直接全文查询。集合运算消费左右分支按各自显式条件和分页选择的完整结果。未命中的投影评分为 NULL，裸 WHERE MATCH 仍检查命中成员资格。复用列批编译器的 `set_branch` 上下文，集合的公共类型仍由现有类型推导决定，基础评分沿用 FLOAT。

主线 `5057861c` 的合成 UNION ALL 样本保留 id=3,4,5 的 NULL 评分，`337eee29` 在三个 MySQL 入口中均丢失这三行。固定 MO `f964de9b` 的普通查询在执行时返回 20105 / HY000，两种准备均成功，随后执行返回同一错误。MO 的全文索引重写不支持该集合形状。恢复的行语义按 mors 已交付的能力验收。

合成语料覆盖 UNION ALL、UNION、INTERSECT、EXCEPT、左右及派生集合分支、显式谓词和内外层排序。旧候选 `6bd6b8ed` 的三个 MySQL 入口在当时的合成语料中行值和列定义一致，混入整数字面量的集合公共评分类型为 FLOAT（类型码 4、宽 23）。主线同组集合的公共评分类型为 DOUBLE。无显式排序的 LIMIT 1 在起点取到最高分的 id=2，修复后与主线一样取到该样本的 id=1。显式按评分降序的 LIMIT 1 仍取 id=2。该对照只约束隐式评分排序的适用范围。

冻结候选专项回放沿用固定 MO 原例、预期、比较器和 60 秒配置。六份全文原例实际比较 728 条，其中 692 条匹配、36 条既有差异，另有 3 条上游忽略。集合专项另选 `union/union.sql`、`dml/select/union_and_union_all.sql`、`set/set_operator.test`、`operator/bag_operator.test` 和含 EXCEPT 的 `vector/vector_type.sql`。397 条实际比较中 383 条匹配、14 条既有差异。两组均与起点逐句一致，无异常或漏报。

## A-4 集合列的混合数值类型

集合编译在转换分支以及去重或比较之前绑定公共类型。FLOAT 与整型使用共享的 COALESCE 类型推导，按绑定宽度和转换代价选择类型。FLOAT 与有符号或无符号的 TINYINT、SMALLINT 合并仍为 FLOAT，与 MEDIUMINT、INT、BIGINT 或整数字面量合并为 DOUBLE。混合 DOUBLE 或定点沿用集合现有规则。未定型 NULL 保留另一分支的类型。直接 MATCH 和 CTAS 的基础评分仍为 FLOAT。

固定 MO 以 coalesce 解析各分支类型。DuckDB 也在集合绑定阶段对齐类型，允许整数字面量隐式转到 FLOAT。mors 的宽度规则依据固定 MO，且只承诺 DOUBLE 的 53 位有效精度。[MO 集合编译](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/query_builder.go#L2314-L2352) · [MO 类型选择](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_binary.go#L914-L999) · [DuckDB 集合绑定](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/binder/query_node/bind_setop_node.cpp#L350-L367) · [DuckDB 字面量转换](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/common/types.cpp#L2181-L2194)

主线 `5057861c` 的全文 UNION 样本保留两条 id=10 的行。起点 `6bd6b8ed` 在三个 MySQL 入口中将 16777217 舍入为 16777216，去重后只保留其中一行。删除 `union_kind` 中 FLOAT 的提前返回后，两值以 DOUBLE（类型码 5、宽 53）进入集合比较。全文位于任一分支时均返回三行。普通 FLOAT 与整型的 UNION ALL 保留 16777217，使用这两个相邻值的 INTERSECT 返回空集，EXCEPT 保留 16777216。

固定 MO `f964de9b` 的数值对照确认有符号和无符号整数的上述类型矩阵，普通数值合并、交集及差集的值与类型一致。它在全文集合样本的两种准备入口完成绑定后，和普通查询一样在执行时报 20105 / HY000。对于 FLOAT 列与未定型 NULL 的样本，固定 MO 返回字符串列，mors 延续 FLOAT 和 NULL。全文集合结果和未定型 NULL 作为 mors 已有行为单独验收。旧候选的全文未命中行修复继续通过，混入整数字面量的样本现在用 DOUBLE，直接全文评分及 CTAS 仍用 FLOAT。

修复候选以同一比较器和 60 秒配置复跑上一轮十一份原例。实际比较的 1,125 条中，1,075 条匹配、50 条既有差异，另有 3 条上游忽略。逐句状态和既有差异均与 `6bd6b8ed` 一致，无新增匹配、回归、异常或漏报。

## 合入后的单轨审计

主线合入了 A-4 最终提交 `476239990702487daefb51a8d91997b6c5f0e97e`，源码 tree 与该提交一致。通过真实客户端比较普通执行、SQL 预处理和二进制预处理的行值、列定义与错误阶段。配对的 Rust 测试复核准备、视图、写入来源、锁定和历史查询的物理路径，以及资源释放和版本 90 拒绝。格式 90 拒绝验证的是整库版本门禁。格式 91 库内仍有两条旧记录兼容路径，旧快照目录绑定继续进入统一执行器，旧 PITR 策略仍可经 Session 查询和修改。调用链、复验范围以及后续清理事项见 [A-04 复核](../benchmarks/a04-b05.md#a-04)。
