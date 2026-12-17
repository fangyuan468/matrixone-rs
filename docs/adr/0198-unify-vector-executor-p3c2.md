# 0198 关联子查询的依赖域与列批执行

状态为本地实施候选。

## 基线

在 `089da87868513d393e944fdd828bd1dc79a7b989` 的普通构建上，文档六条样本通过 MySQL 直查、SQL PREPARE/EXECUTE 和二进制预处理，结果与手算一致。Linux Docker 单测使用相同 SQL 和现有执行计数器。

| 样本 | 旧子查询内侧扫描 | 旧子查询物化 | 表达式子查询构建 |
| --- | ---: | ---: | ---: |
| 等值聚合（3 个表达式） | 3 | 21 | 0 |
| 混合关联聚合 | 7 | 7 | 0 |
| 纯范围聚合 | 7 | 7 | 0 |
| 每键 OFFSET 1 | 7 | 7 | 0 |
| 等值 NOT IN | 0 | 0 | 1 |
| 显式 GROUP BY | 7 | 7 | 0 |

旧物化计数是路径调用次数，扫描计数是旧执行器报告的内侧扫描打开次数。两者都不是实际读取行数。等值聚合已有按键分组，保留一次扫描的性质。带残余谓词的标量聚合不能先按内侧等值键聚合，因为结果还取决于外侧范围边界。

## 参考实现

- MatrixOne 固定版用 LEFT JOIN 先匹配内行，再按外行聚合。COUNT(*) 转为计数实匹配标记，消除空扩展行。该改写依赖可用的内侧 Row_ID，且限制单外来源、无显式 GROUP BY 和单层关联。mors 只把真实候选送进聚合，空分区由聚合初态给出 COUNT 0 和其他聚合的 NULL。[MatrixOne flattenSubquery](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/flatten_subquery.go#L548-L745)
- DuckDB 对确定性计划按完整关联列去重，易变表达式使用外行身份。SINGLE 和 MARK 消费结果时分别处理基数和三值逻辑。关联 LIMIT 用依赖键或外行身份分区编号，窗口沿用原排序，偏移与上限成为行号谓词，偏移加上限做溢出检查。固定版明确拒绝部分非常量边界。[DuckDB 依赖键](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/binder/query_node/plan_subquery.cpp#L461-L558) · [DuckDB 分区 LIMIT](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/subquery/flatten_dependent_join.cpp#L1345-L1433)

## 设计

```text
SELECT 编译 / 分组后绑定
  -> 关联表达式绑定（内外 scope、依赖投影、SINGLE 或 MARK）
  -> 独立 RHS 物理子计划 + 依赖匹配（索引前缀 / 等值 / 范围）
  -> 每依赖域聚合、HAVING、排序及位置过滤
  -> SubqueryRuntime 消费结果，分发到实际访问的外行
```

依赖身份由查询块内关系实例、字段位置和相关深度确定。列裁剪前使用已绑定的全局列位置，裁剪后映射为物理 slot。准备时保留参数编号和类型，仅编译与描述结果。相同参数值不合并表达式身份。单层绑定必须遵守内层别名遮蔽，外层分组后引用绑定到分组输出。更深的引用继续走现有路径，直到能完整表达多层作用域。

确定性结果按完整依赖值加类型标识共享，并保留每条外行。依赖域回接使用 NULL 安全身份；实际匹配和集合比较仍沿用 SQL NULL 语义。无法证明可共享的表达式需要保留行身份和原来的求值时点。表达式消费者必须遵守当前批的选择向量及短路，避免在未访问的依赖组合上触发多行错误和运行期错误。

优先复用 HashJoin 的等值候选、单调范围上的有序查找、HashAggregate 和 Window。范围谓词的剩余条件在候选批中验证，并检查取消与候选上限。聚合按依赖域及显式 GROUP BY 执行，无组零匹配生成聚合初态，显式 GROUP BY 零匹配不生成行，HAVING 可继续滤去结果。真实 NULL 随匹配行进入聚合，空分区直接给聚合零行输入。每组 LIMIT 在排序后应用，安全时可用有界 Top-N。最终由 SINGLE 或 MARK 消费，不把非 WHERE 语境中的未知值折叠成假。

现有 join/aggregate/window 能表达匹配后的关系操作，但尚不能为相关表达式提供按需的依赖输入。同一右侧读视图中的候选结构可共享，昂贵或可能报错的投影只在实际消费时执行。若确需增加物理入口，限制在依赖批供给与结果回接，复用候选查找与现有算子。单独延伸旧逐行路径会继续重复编译或扫描。直接使用 ApplyOp 会耦合表函数的 series::source，不适合作为关联执行入口。先物化全量候选对会放大内存，即使后续 LIMIT 只需要一行。

依赖键、候选索引、排序和结果表使用同一语句 Budget，现有算子可复用现有溢写。其他状态超限时显式报资源错误。取消、提前结束和报错通过执行上下文及租约回收。右侧编译和运行继续使用同一授权、快照、临时表和事务视图。索引前缀探测保留现有优化级别，并用实际读取量与基线对照。

## 物理实现边界

表达式中的关联在第一次实际消费时建立右侧候选索引。独立右侧继续由普通 SELECT 编译器打开，复用列裁剪、JOIN、授权和快照；关联谓词及其后的聚合、HAVING、排序和切片由同一编译器绑定到候选输入。候选输入每次只读取请求依赖的桶和范围，不生成全量候选对。每个依赖的结果在当前执行内缓存，保留未消费外行不执行的行为。单层直接等值保留已有一次构建路径。初始范围索引只接受可精确映射到同一整数域的整型和定点 Decimal 比较，其余同类型域的直接有序比较由普通过滤算子在有界候选列批上逐组验证。

确定性右侧的重复引用可在同一查询块共享候选索引和分区结果。参数化语句按出现位置独立编译。整型主键前缀只扫描实际消费过的前缀，同一前缀下不同的范围依赖复用同一个候选索引。范围分区按原始输入位置恢复候选顺序，保留无序 LIMIT 和顺序相关的聚合语义。

## 保留路径

- 相关比较没有可识别的直接列比较时，普通 SELECT 继续经 `execute/route.rs::select_candidate` 选择原路径，例如 `WHERE i.k+1=o.k`。双层跨级引用仍由 `engine/subquery.rs::materialized` 按外层作用域求值。
- 存在易变函数的 RHS 由现有执行器求值。例如 `(SELECT SUM(SLEEP(0)) FROM i WHERE i.k=o.k)` 仍按原计划的行数执行。内侧 CROSS JOIN 也保留原有候选过滤，其中 `cross_a CROSS JOIN cross_b WHERE a.k=o.k` 先按相关值缩小输入，避免触发全连接工作量上限。
- 尚有真实调用的旧分组路径及 IN 构建仍在 `engine/subquery.rs::build_grouped`、`build_grouped_multi`、`lookup_grouped` 和 `correlated_in_plan`。多外来源 EXISTS 的现有有界键过滤在无可用主键前缀时继续使用。锁定读仍使用已有锁跟踪。
- 候选索引与分区结果用租约保留在内存，超限报资源错误。聚合与排序沿用各自的溢写契约。不同依赖的后续算子逐分区运行，同一分区候选使用列批传递。

## 补修一的输出类型和准备绑定

冻结主线和 `e9503883` 的真实 MySQL 对照显示，主线五条算术样本在三个执行入口声明有符号 BIGINT。`e9503883` 的 COM_STMT_PREPARE 仍声明 BIGINT，直查、SQL EXECUTE 和 COM_STMT_EXECUTE 改为 INT。四个超过 INT32 的结果在二进制结果编码时被 1105 / HY000 拒绝，结果为零的样本也声明 INT。四条合法 DISTINCT 排序切片已在 `e9503883` 直查成功，两种准备入口仍报告 1149 / 42000。DuckDB 1.5.0 设置 `NULLS_FIRST_ON_ASC_LAST_ON_DESC` 后按原 SQL 返回相同的四组结果。

- `dependent_correlation` 用绑定列重写投影，`compile_select_input` 将算术结果 Kind 放入候选计划字段。`detach_subquery` 记录该字段，`compile_subquery_probe` 原样交给外层投影，`projection_column` 把 Kind 写入返回列定义。向量 `ScalarBinary` 对整数做有符号 i64 检查运算，其绑定却沿用了余数的操作数宽度。普通绑定和旧标量路径用有符号 BIGINT。由 Rust 算术模块提供共用的普通数值结果类型，保留专用 DECIMAL、除法和 UINT64 规则。Go 照列定义编码并保留溢出检查。
- 普通表外层无分组时，执行由 `Route` 编译依赖计划，准备经 `select_source::plain` 进入旧查询绑定。后者对 DISTINCT 排序比较未解析的限定表达式，限定标识符保留解析位置，同一列在投影和排序的写法也可不同。普通 DISTINCT 外层查询重现同样的直查成功和两种准备误拒。由负责表达式子查询和 DISTINCT 查询块的向量编译器描述受支持的普通准备查询，以同一查询块内绑定的列槽判定投影归属，复用候选重写中的别名、序号和内层遮蔽规则。描述计划时无需打开 RHS，执行期标量基数与算术错误仍由实际消费触发。保持历史读、权限、锁、视图、CTE、映射和全文入口的既有分流。
- 新接管的普通准备查询继续受原有的 32 个作用域内子查询上限约束。向量绑定登记已绑定的 RHS 与其源作用域，重复引用复用配额。已有的向量准备入口与运行期候选预算沿用各自的资源契约。超量在准备期返回 1037 / HY001。
- 固定 MO 在绑定算术前解析运算符和转换规则，重载确定返回类型，ORDER BY 解析输出别名、序号和投影引用。DuckDB 也先决定算术重载返回域，将排序映射到投影索引后再为结果修饰符定型。两者对普通整数的具体返回宽度受方言、操作数和重载约束。本次以冻结主线的 mors 有符号算术契约定宽，并复用 mors 已绑定的列身份。旧逐行相关求值的保留范围见上一节。[MO 表达式绑定](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/base_binder.go#L633) · [MO 算术重载](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_operator.go#L1646-L1875) · [MO 排序绑定](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/order_binder.go#L31-L139) · [DuckDB 算术](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/function/scalar/operator/arithmetic.cpp#L635-L660) · [DuckDB 排序绑定](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/expression_binder/order_binder.cpp#L26-L168) · [DuckDB 结果修饰符](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/binder/query_node/bind_select_node.cpp#L351-L399)

内核回归分别核对准备阶段的依赖计划编译和执行阶段的候选构建，检查已接管样本的旧扫描与物化计数。协议回归核对准备包与结果列定义、参数换绑、错误阶段以及同会话恢复。有表和无表的独立子查询用例分别核对 32 个可准备、33 个报资源错误。

补修的普通构建通过 A、B 原样九条查询的 27 次执行和 37 条扩大样本的三入口对照。原有核心、参数与分组回归的协议记录逐字节一致，独立 Python 算法对照命中 60 组结果。表达式关联条件仍由旧入口处理，保留样本在三入口继续返回原有 1149 / 42000。最终普通构建在同一 60 秒 JDBC 读取超时下重跑 18 份固定 MO 文件，与两版冻结基线的逐语句匹配和差异记录逐字节一致，含 3,917 条匹配、986 条既有差异、141 条既有忽略和零异常。DuckDB 核验通过的四条 DISTINCT 查询单独登记为增强。

## 验证记录

基线和普通构建候选的 18 份固定 MO 文件按语句对照，累计 5,044 条，其中 3,917 条匹配、986 条既有差异、141 条原有忽略，异常为 0。逐条核对既有差异的 SQL、预期和实际输出。两版回放统一把 JDBC 读取超时从 6 秒延长到 60 秒，补完了 `subquery-with-in.sql` 内 10 万行 UPDATE 及后续语句。原始输入、参考结果和比较器按固定版本执行。六条原 SQL 在独立 DuckDB 1.5.0 上也得到同样结果。DuckDB 源码对照使用本文锁定的提交。

分组后关联 HAVING 的例子在基线三个入口都返回 1235 / 0A000。候选三入口返回 `(1,3),(2,1)`，与独立 DuckDB 结果相同。标量多行探测在两个预处理入口仍准备成功，并在消费时返回 20101 / HY000。外层聚合引用未分组列时，三入口给出 20302 / HY000 及原列名，DuckDB 1.5.0 也拒绝缺少分组的列。仍沿用原有内层聚合投影的绑定限制及列名诊断。

规模对照使用 300 条固定内行及 100、1,000、10,000 外行。下表是 10,000 外行、100 个依赖元组、各两次执行。候选四类均构建一次并读取 300 条右侧输出行。等值 COUNT 原来已有单次内侧扫描，候选保留同阶工作量。

| 查询 | 旧内侧扫描 | 候选消费行数 | 候选峰值预算 | 基线两次 | 候选两次 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 等值 COUNT | 1 | 300 | 3,761,136 B | 396、408 ms | 418、367 ms |
| 纯范围 COUNT | 10,000 | 14,950 | 3,745,232 B | 31.65、33.22 s | 321、273 ms |
| 混合 COUNT | 10,000 | 199 | 3,773,280 B | 45.26、45.78 s | 267、599 ms |
| 等值 ORDER BY LIMIT OFFSET | 10,000 | 直接分组切片 | 3,682,368 B | 32.50、34.90 s | 278、261 ms |

固定 10,000 外行、依赖元组降至 10 和 1 时，纯范围候选降至 1,045 和 100，混合候选降至 19 和 1。两次各 20 组结果摘要与基线一样。上表为本机 Docker 观测，区分真实旧内侧扫描和新候选构建。基线探针未采集峰值预算、内侧读取行数或编译次数，候选切片也未按依赖分区路径统计。计数可用于验证工作量，耗时受本机并行构建影响。

30,000 条内行的永久测试记录 3 次主键前缀探测、仅返回 2 条内行、旧内侧扫描为 0。原 300,000 条内行的前缀回归保留。`dependent_subquery_uses_only_the_consumed_candidate_partitions` 覆盖分区和候选量、预算归还、事务自读、回滚与双会话可见性。`TestDependentSubqueriesOverMySQL` 比较三个入口的行值和列定义、二进制准备期列定义、参数数量，以及准备成功后执行才报的标量基数错误。

另一组固定随机数据含 40 条外行和 32 条内行。20 条查询在两版的三个 MySQL 入口得到相同结果，与独立 Python 算法的 60 组结果一致。DuckDB 1.5.0 在一个包含多个集合谓词的查询中，对 8 个 NULL 范围值同时返回 EXISTS 和 NOT EXISTS 为真。直接按 SQL 三值逻辑过滤后这些分区均为空。真实 MySQL 候选查询还覆盖提前 LIMIT、候选量超限返回 1037 / HY001 和后续查询恢复。原生取消返回 1317 / 70100，并在同一会话成功执行后续查询。22,000 条带宽文本排序键的范围关联切片在三个 MySQL 入口均触发实际溢写。六次执行各观察到三个排序文件，单次约 62 MB。核对成功切片、执行期多行错误及随后的计数，六次均清理临时文件。

本地运行证据保留在独立工作树的 `target/p3c2-*`。逐文件比较见 `compare-final.tsv`，真实入口记录见 `wire-extended-final.log`、`wire-parameters-final.log` 和 `binding-final.log`，溢写记录见 `dependent-spill-wire.log`，规模证据见 `scale.log` 与 `candidate-scale-*`。
