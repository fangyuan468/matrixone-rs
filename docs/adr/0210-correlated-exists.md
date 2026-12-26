# 0210 单整数等值关联的存在性集合

C-08.3 工作树候选，待独立验收。沿用 [0198 的依赖域](0198-unify-vector-executor-p3c2.md)。外部 SQL、权限、事务和存储契约不变。

[MatrixOne 的关联改写](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/flatten_subquery.go#L226-L256)用标记连接表达存在性及取反。[DuckDB 规划](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/binder/query_node/plan_subquery.cpp#L519-L558)结合依赖键去重，[哈希表](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/execution/join_hashtable.cpp#L150-L175)在无额外条件的 SEMI、ANTI、MARK 中可丢弃重复键。额外条件可能区分相同键的两行。

本地 SF1 Q4 的 3,793,296 个过滤后输入只有 1,375,365 个键。旧分组记账 495,131,400 字节，插入耗时远高于外侧探测。保留编译器对可重复内侧过滤、同域槽等值的判定，在执行器首次需要探测时直接读取已选列批。只有无依赖残余、无分区切片、单整数等值 EXISTS 及其否定使用集合。沿用 KeyRef 的 i128 域，跳过内侧 NULL，外侧 NULL 沿用空匹配规则。仅内侧去重，外行按原顺序逐行判定。分区 OFFSET 需要重数，标量与比较需要值或三值逻辑，复合键和其他类型保留分组。相关残余继续走依赖分区。

集合随原语句状态释放，沿用原执行上下文、取消点、快照和授权。扩容先向查询 Budget 计入新旧表峰值，分配成功归还旧表额度，失败返回资源错误。保留现有探测循环，不增加工作线程或跨语句缓存。证据见[专项报告](../benchmarks/c083-correlated-exists.md)。
