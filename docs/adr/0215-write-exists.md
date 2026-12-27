# ADR 0215：单目标写入的存在性条件

状态：候选，待独立验收。适用于普通单目标 UPDATE 和 DELETE 的 WHERE，包括相关及独立的 EXISTS 和 NOT EXISTS。保留写入 WHERE 已有的 IN/NOT IN。标量和量化子查询作为写入条件、SET 赋值子查询及多目标写入仍遵循原有边界。

[固定 MatrixOne 的子查询改写](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/flatten_subquery.go#L226-L256)用布尔标记表达存在性与否定。[DuckDB 的相关子查询规划](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/binder/query_node/plan_subquery.cpp#L528-L545)用携带关联键的 MARK JOIN。mors 复用已有物理列批存在性探测及其关联作用域，不另设写入算子或改写为 IN。匹配只取决于内侧是否有符合条件的行，重复内键不会增加目标行写入次数，等值关联中的 NULL 不构成匹配。NOT EXISTS 对存在性取反，保留与 NOT IN 的三值差异。

准备和执行都在当前作用域绑定原查询并逐来源鉴权，早于扫描目标行。写入候选在语句写视图求值，先选定和校验变更，再应用同一语句的写集合。独立子查询只在当前语句复用结果，相关探测沿用列批依赖域和适用的键集合。预算、取消及不支持的内侧查询形态沿用现有执行边界。准备句柄不携带快照、子查询结果或鉴权决定。

含子查询的写入不能由目标主键范围推导为共享写候选。即使顶层还有主键等值条件，也要走保守写准入，在锁交接后的写视图验证来源和判断条件。既有锁定读、普通单表写入快路径和磁盘格式保持原契约。

相关约定见 [0106](0106-independent-predicate-subqueries.md)、[0174](0174-local-row-locks.md)、[0179](0179-general-correlated-subquery-decorrelation.md) 和 [0210](0210-correlated-exists.md)。
