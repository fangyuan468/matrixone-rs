# ADR 0197：在向量化执行器中求值子查询

接续 [ADR 0196](0196-unify-vector-executor-p3b.md)。基线为 e4596de45324b50c24c3cc806466087c8f8fd643。

## 源码与行为依据

[MatrixOne flattenSubquery](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/flatten_subquery.go#L74-L378) 在能证明单行时选 LEFT，其余选 SINGLE。[哈希 JOIN](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/hashjoin/join.go#L502-L592) 在剩余条件成立后数匹配。MARK 的关联谓词须为真，比较谓词可产生未知。ALL 通过否定比较和结果组合得到。[谓词下推](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/pushdown.go#L343-L361) 允许丢弃只用来筛行的正标记；反连接还要求标记不可空。

[DuckDB PlanCorrelatedSubquery](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/binder/query_node/plan_subquery.cpp#L461-L558) 以已绑定的列身份记录依赖。遇到易变表达式时用行身份保护求值次数。[Delim JOIN](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/execution/physical_plan/plan_delim_join.cpp) 可去重的是右侧依赖键，左侧行仍保留。[空分组和 LIMIT](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/subquery/flatten_dependent_join.cpp#L1017-L1060) 各有专门改写，关联键的回接需要区分 SQL 等值与内部行身份。

隔离的固定 MO 客户端在 REPEATABLE-READ 下复现两条官方 ALL 反例，并在普通表、视图和派生表上确认 C09 为 NULL、NULL、0、1、1、NULL、NULL。第 7 行左值是 8，候选值是 4 和 NULL。对 4 的比较为真，NULL 使 ALL 结果保持未知。标量多行在执行期返回 20101/HY000，即便 CASE 未选择该分支。过滤后无外层输入时标量多行查询可返回空结果。EXISTS 仍校验投影中的列名，运行时允许跳过投影。量词左侧含另一子查询、非法量词右侧宽度分别得到 20105/HY000 和 20301/HY000。合成例还揭示固定 MO 的 COUNT+1、关联 LIMIT 和派生来源非等值聚合与本库已有行为有差异。它们属于已交付能力的回归保护范围，通用改写留给下一阶段。

## 决策

维持当前实现会让同一谓词随来源在查询块绑定和逐行求值之间切换。只在旧表达式层补 ALL 能补语法，却保留逐行重启和来源分流。采用现有列批计划和哈希键编码，在表达式上接入有类型的子查询输出。独立右侧在同次执行内构建，简单关联通过辨认已绑定的内外层等值列，将纯内表过滤留在右侧，在右侧一次扫描中按关联键建组。探测保留外层行身份和重复度。

SINGLE 保留零、一、多行三种状态，真实探测到多行时返回多行错误。MARK 分离关联键和比较输入，组内维护匹配及未知信息。等值成员判断优先用规范化哈希键，行值比较逐分量合并真假与未知。无候选组等价于空输入。NULL 关联键不参与 SQL 等值匹配。等值不成立、残余条件未满足的行不能贡献未知标记。

子计划沿现有授权、快照和视图上下文执行，缓存局限在当前物理执行。闭合、确定、同库且安全上下文一致的独立右侧可在当前物理计划共享。跨查询块缓存还区分哈希和逐值比较所需的状态。临时表、视图正文和未知易变性不参加共享。现有投影、过滤、聚合和子计划承接列批，保留现有预算和溢写能力。新的分组状态在预算内构建，超限通过现有资源错误退出。外层结果仍可独立溢写。关联聚合、非等值、外层连接键过滤和每组 LIMIT 沿已有路径执行，3c-2 处理通用去关联和每组 LIMIT，3c-3 移除其转接和旧执行入口。CREATE VIEW 内持久化量词表达式受现有独立限制。

验证观察实际右侧启动、比较以及旧执行入口，使用普通表、视图、派生表、集合与预处理入口比较结果、元数据、错误时点和权限。固定 MO 的 14 份原始文件分别在干净基线与候选运行。

共享派生结果的读者在取得已写完的内存或溢写对象后释放发布锁。外层从该对象读取时，可以在表达式中启动使用同一对象的子计划。批内比较使用已绑定的类型，浮点列比较保留小数字面量的浮点解释。新增回归同时覆盖同一结果的内存读取、溢写读取和浮点 IN。

本地证据保存在工作树的 `target/p3c1-uQgQmKjR/`。其中 `mo/core-repeat.jsonl` 为同配置重复测量，`mo/all-detail-fixed.jsonl` 含 ALL 和等价 NOT ANY 对照及固定 MO 的 MARK 计划。两轮原例保存于 `target/mo-regression/` 的对应标签。查询级跟踪只在测试编译时启用，包含列批右侧构建、扫描得到的行、逐值比较、旧物化和有序行路径调用。
