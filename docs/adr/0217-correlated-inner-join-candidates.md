# 0217 相关子查询的内连接候选与目录投影

E-14.12 已采纳。修前，角色页展开数据库时，物理关系类型查询在三种 SQL 入口均可能返回 1235/0A000。相关绑定原先只接受列间等值 ON，并拒绝直接虚拟目录来源。普通查询的 JOIN 与目录列批扫描已经实现所需的关系操作。

固定 MatrixOne f964de9b 递归提取依赖外层列的过滤，保留局部条件，使用标记连接表达 EXISTS。[过滤提取](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/flatten_subquery.go#L850-L900) · [存在性标记](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/flatten_subquery.go#L226-L256)

固定 DuckDB c3bea7d6 用 SINGLE 和 MARK 区分标量与存在性。依赖域下推按连接类型与依赖归属选择子侧，遇到易变或可报错过滤时关闭 NULL 传播优化。[子查询规划](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/binder/query_node/plan_subquery.cpp#L505-L553) · [连接下推](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/subquery/flatten_dependent_join.cpp#L1220-L1240) · [过滤求值边界](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/subquery/flatten_dependent_join.cpp#L1702-L1711)

mors 复用候选构建与按需消费，沿用标量基数检查、EXISTS 和三值逻辑。[ADR 0198](0198-unify-vector-executor-p3c2.md) · [ADR 0200](0200-single-query-executor.md) · [ADR 0210](0210-correlated-exists.md)

候选构建保留原 FROM 与 ON。新增形态限标量、EXISTS 的多表内连接。每个 ON 仍需有局部等值连接键，其余条件限经本层绑定、可安全提前求值的同域整数或文本比较、列表测试与 NULL 测试。零参数的账户标识依赖同一条语句的租户上下文，只有租户 ID 可表示时通过检查。投影和剩余外层相关过滤仍在消费该分区时执行，已有外连接、集合分支和深层外部依赖边界照旧。

受控目录来源走原视图授权、系统表可见性和列批扫描，使用同一租户和读视图，包含已授权的事务自读。系统租户与普通租户仍依目录本身确定范围。仅关系名称与定义类目录中可按读视图复用的列参与新形态。实时自增计数等列不能成为候选键、过滤或投影输入。目录生成仍由原扫描负责，取消、资源及读取错误沿原路径返回。复用仅在现有语句作用域内发生。

## 兼容性取舍与证据

在 `84dbe279` 上，单表、普通内连接与虚拟目录分别覆盖真、假、无匹配和 NULL 投影。固定 MO f964de9b 的三种 MySQL 入口下，`WHERE NOT (SELECT ...)` 对布尔标量的 9 项检查错误地选出真值行，双重 NOT 的 9 项检查反而选出假值行。等价的 `= false`、`IS FALSE`、CASE 和 `NOT COALESCE(..., true)` 在 WHERE 过滤中都只选出假值行。独立 SQLite 3.54.1 内存对照和三值逻辑一致。mors 保留原有正确语义，NOT 对真、假、未知分别返回假、真、未知。新增目录来源遵循相同规则。上述 18 项按固定 MO 缺陷差异单列，不计入匹配。依赖该错误筛选行为的查询可能读到不同的行。

多行标量均被拒绝，mors 的 `20101/HY000` 与固定 MO 的 `1242/21000` 仍有差距。新增形态的可见范围和写入验证见[能力矩阵](../compatibility.md#e14-correlated-join)。主仓同级 `matrixone-rs-evidence/e14-correlated-join-review/visibility/` 留存 `truth.go`、`tri-state.py` 和固定版对照，`first/scope.log` 为独立验收结果。
