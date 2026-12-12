# ADR 0106：有界独立谓词子查询

后续接续：[ADR 0119](0119-string-expansion.md#搜索及切分冻结验收与标量表达式接续)复用本 ADR 的执行和隔离边界，增加独立单列标量子查询。下文“标量不属于本阶段”描述本 ADR 原始范围；当前验收以 ADR 0119 的新候选记录为准，不能从谓词子查询的历史通过推断标量能力通过。

## 决定

### 同一只读语句内的跨作用域复用

对可证明不捕获祖先列、绑定和执行上下文一致且表达式确定的子查询，可在新作用域完成绑定与逐来源鉴权后复用同一物化结果及成员索引。复用不新增子查询计数或重复计费；写视图、上下文不一致及无法证明安全的情况保留原路径。该优化不改变空集与 NULL 的三值语义、取消或资源上限。

在 SELECT 表达式中支持不引用外层列的 `EXISTS`、`NOT EXISTS` 及单列 `IN`、`NOT IN` 子查询。子查询按自己的来源和列作用域绑定，复用派生来源的执行、真实对象鉴权和调用者事务视图；准备和执行都检查底层对象。执行时按查询缓存结果，限制最多 8 层、32 个不同子查询、100 万次逐行比较，结果的 JSON 编码字节累计超过 4 MiB 拒绝；继承取消和已有扫描限制。字节预算是逻辑额度，并非 RSS 或精确分配上限。`IN` 区分空集合、匹配、NULL 与无匹配；没有安全支持的类型组合应显式拒绝。

`EXISTS` 先绑定原查询，再跳过普通的非去重输出值；排序键、分组键及已规划的聚合参数仍求值，派生表和持久视图的内层输出不跳过。包含数字序号排序的查询暂保留原输出求值，避免依赖尚未完整实现的普通查询序号绑定。存在性与 `IN` 的完整行分别缓存，不能把省略输出的结果用于 `IN`。优化仍不完整：例如 `HAVING COUNT(*) = 0` 时，参考可以消除无用的 `MAX(id + 大整数)`，当前仍会在聚合阶段报溢出。

相关子查询、多列行值、标量及量词子查询、子查询写入、LIMIT 中的谓词子查询和持久视图定义均不属于本阶段，不能因独立子查询实现而静默接受。对持久视图，预处理和实际写入都经过限定名绑定，拒绝子查询。完整类型转换、优化下推、spill、错误和协议元数据仍有差异。无新外部依赖、ABI 或存储格式。

## 2026-11-15 有界哈希 MARK Probe 接续

独立单列 `IN/NOT IN` 不再对每个外行重扫同一物化右集。`engine/subquery.rs` 在既有每查询行缓存生命周期内构建一次 `HashMap<aggregate::Key, Vec<usize>>`，单独保存 `has_null`；`expr.rs` 只求左值并传入否定标志。空集返回确定结果，匹配优先于 NULL，未命中且右集含 NULL 返回 UNKNOWN，null-only 右集直接返回 UNKNOWN。每个 bucket 候选仍调用原 `expr::compare` 复验。

固定 MO `flatten_subquery.go` 对子查询 IN/NOT IN 使用 MARK JOIN，hashjoin/loopjoin 的 SEMI/ANTI 只作为 Build/Probe、短路和空 build 参照；不能把普通 IN 列表 map 或 SEMI/ANTI 布尔输出直接套到 NOT IN 的 NULL 语义。本实现保留行式执行，没有移植 MO 向量 MARK JOIN、消息板或 spill。

整数使用统一的有符号/非负无符号键，有限浮点复用正负零归一，文本、二进制和同表示时间类型复用 typed key。DECIMAL、JSON、向量、非有限浮点、混合运行时键及不兼容左值保留原逐行比较和一百万次预算。哈希 bucket 复验仍计比较预算；构建状态另以每行键、bucket 及重复索引保守计费，累计 4 MiB 拒绝，两个 Build 阶段都检查取消。原物化、深度、数量、事务 View 和逐来源鉴权不变。

最终候选 `52fa6603…` 的 `join/join.sql` 为 172 成功、8 失败，原第 187–188 行进入成功日志；`subquery/subquery-with-in.sql` 为 566 成功、148 失败、21 官方忽略，仍有行值、相关、UNION 及其他类别，整文件未通过。新增 3 项窄测及 JOIN 9 项守护通过；完整 `predicate_subqueries` 测试另有 3 个未改的 EXISTS/写事务存储失败，详见[机器审计](../../compatibility/results/2026-11-15-in-mark-final-audit-macos-arm64.json)。本接续只接受 `bounded_independent_single_column_in_mark_hash_subscope_accepted=true`，完整子查询和完整 wire 未验收。

## 2026-11-15 独立行值 MARK 与复合键接续

上文原始范围中的“多列行值不属于本阶段”仅描述初始交付。本接续支持不引用外层列的行值 `IN/NOT IN`；相关行值仍受外层引用边界限制，标量、量词、写入、LIMIT 和持久视图的既有边界不因本接续扩大。

固定 MO `flatten_subquery.go::generateRowComparison("=")` 将行值等值展开为逐列 `=` 的 `AND`，IN/NOT IN 共用该 MARK 谓词，NOT IN 对最终 mark 取反；loopjoin 以 `hasTrue/hasNull` 保留三态。hashjoin 的 Build/Probe 只作生命周期参照，apply 属于 table-function 状态机，本块没有移植 MO 计划树、向量算子或相关外层绑定。

Rust 在既有 `engine/subquery.rs` 缓存上增加行值逐列比较和 `HashMap<Vec<aggregate::Key>, Vec<usize>>`。任一列确定不等优先于其他列 NULL；没有确定不等且至少一个比较 UNKNOWN 时整行为 UNKNOWN。非空可哈希行进入复合键 bucket，含 NULL 右行保存位置作残差复验；左行含 NULL、左键不兼容或任一非空右值不具备一致键表示时回退原扫描。桶内与残差仍调用 `expr::compare`，单列 typed-key、null-only 和 `has_null` 路径不变。

多列复合键、payload、bucket、重复索引和 NULL 残差位置共享原 4 MiB 哈希累计预算，Build 两阶段检查取消；DECIMAL 等类型保留逐行比较和一百万次预算。原物化、深度、数量、事务 View 和逐来源鉴权不变，无新依赖、ABI、wire、spill 或格式变化，最大格式 v66。

最终候选 `72955c7c…` 的 `subquery/subquery-with-in.sql` 为 **602 成功、112 失败、21 官方忽略**，相对上一候选 36 条原行值拒绝转为成功、0 条新增失败，另 27 条仍由相关、REAL 级联、名称绑定或类型边界阻断；`join/join.sql` 保持 **172 成功、8 失败**，失败字段与成功日志不变。新增 2 项行值窄测、单列 IN 3 项和 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 **8 通过、3 失败**，仍是未改的 EXISTS/写事务存储失败。详见[机器审计](../../compatibility/results/2026-11-15-row-in-final-audit-macos-arm64.json)。本接续只接受 `bounded_independent_row_valued_in_mark_hash_subscope_accepted=true`，完整子查询、相关外层引用和完整 wire 未验收。

## 2026-11-15 相关外层作用域接续

上文“相关子查询不属于本阶段”仅描述初始交付。本接续在既有行式执行器上支持有界相关外层引用：本地列优先，未命中后沿 `OuterScope.parent` 逐层解析限定或未限定列，按当前外层行执行相关 `EXISTS`、标量和单列/行值 `IN/NOT IN`。独立子查询的物化、存在性和 MARK 索引缓存保持不变；通用 UNION、双重括号标量 IN、LATERAL/相关派生表及完整子查询仍不在接受范围。

固定 MO `base_binder.go::baseBindColRef/baseBindSubquery` 沿 `BindContext.parent` 递归并生成带 depth 的 `CorrColRef`；`flatten_subquery.go::pullupCorrelatedPredicates/flattenSubquery` 将相关谓词上提后改写 SINGLE/MARK JOIN。Rust 不复制计划树或向量算子，而在 `context.rs` 保存外层 schema、列描述、行和父级指针，`relation_bind.rs`、`join.rs`、`query.rs` 建立当前 SELECT 的可见列，`bind.rs`/`expr.rs` 分别解析外层类型和值。`colexec/apply` 已核为 table-function 状态机，未作为谓词子查询执行器移植。

`engine/subquery.rs` 对每个相关条目按外层行重新 prepare/execute，并清理 rows、EXISTS 和 membership 缓存；经过的每个嵌套 frame 都标记 correlated，父级/祖级依赖不会误判为独立。EXISTS 的 exists-only 探测不写入完整 rows 缓存。派生表外层谓词可以引用其输出，派生表内部执行屏蔽 ancestor scope，保持非 LATERAL。固定 MO `having_binder.go::BindColRef` 的分组约束不因外层引用而豁免。原事务 View、逐来源鉴权、取消、4 MiB 物化/哈希、8 层、32 个子查询和一百万次比较预算保持，无新依赖、ABI、wire、spill 或格式变化，最大格式 v66。

最终候选 `b1cc3765…` 的 `subquery/subquery-with-in.sql` 为 **661 成功、53 失败、21 官方忽略**，相对上一候选 59 条新增成功、0 条新增失败：原 58 条相关拒绝中 50 条直接通过、8 条仍由 UNION 或双重括号标量 IN 阻断，另有 9 条未限定外层名称错误通过；14 条仅改分类的未通过案例不计收益。`join/join.sql` 保持 **172 成功、8 失败**，失败字段和成功日志逐字不变。新增 2 项相关窄测、独立行值 2 项、单列 IN 3 项和 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 **10 通过、3 失败**，仍是未改的 EXISTS/写事务存储失败。详见[机器审计](../../compatibility/results/2026-11-15-correlated-final-audit-macos-arm64.json)。本接续接受 `bounded_correlated_outer_reference_subscope_accepted=true`，两份官方文件、完整子查询、JOIN、派生表和完整 wire 未验收。

## 2026-11-15 UNION 分支共同类型对齐

上文历史记录中的“通用 UNION 未实现”仅描述各自候选。本接续在现有行式递归 UNION 上接受有界分支形状与共同类型对齐，供直接查询及独立/相关子查询复用；完整 UNION、通用相关 UNION 和双重括号标量 IN 仍不在接受范围。

固定 MO `query_builder.go::buildUnion` 逐分支绑定并检查 ProjectList 列数，以 `coalesce` 隐式转换规则逐列推导目标类型并插入 CAST，输出名取首分支；`utils.go::getUnionSelects` 展开 ParenSelect。`func_binary.go::coalesceCheck/coalesceDecimalResult` 和 `type_check.go` 决定文本/数值及 DECIMAL 对齐。实际执行目录是 `pkg/sql/colexec/unionall`，`UnionAll.Call` 只转发子批次，类型对齐属于计划阶段。

当前 Rust 执行器直接递归物化分支行，没有 MO 的投影计划节点，因此在 `engine/derived_query.rs` 中于分支 schema 和行已取得的边界推导目标 `Kind`、校验并转换两分支值，再进入原 DISTINCT、ORDER/LIMIT、IN/MARK 或外层表达式路径。首分支字段名保持，nullable 合并。`sql.rs::bare_query` 展开 `SetExpr::Query` 并保留括号查询内部 ORDER/LIMIT，`validate_union` 递归校验。没有另起集合运算引擎，也没有改动本 ADR 的 OuterScope、物化缓存、MARK 三态或单列/行值哈希。

相同类型与纯 NULL 分支直接对齐，文本/数值使用 VARCHAR(65535)，整数/浮点、DECIMAL+整数及不同 DECIMAL precision/scale 复用既有转换 owner。DECIMAL 取最大整数位和 scale，超过 65 位拒绝；DECIMAL+浮点、混合有符号/无符号整数及其他未支持组合继续拒绝。嵌套 NULL 仅在两个分支均为 NULL 时传播 NULL 来源。转换 prepare 校验并逐行检查取消，原事务 View、逐来源鉴权和资源预算保持，无新依赖、ABI、wire、spill 或格式变化，最大格式 v66。

最终候选 `444a0177…` 的 `subquery/subquery-with-in.sql` 为 **671 成功、43 失败、21 官方忽略**，相对上一候选 10 条新增成功、0 条新增失败；原 11 条 UNION 类别仅保留第 553 行双重括号解析边界，其余失败字段不变。`join/join.sql` 保持 **172 成功、8 失败**，失败字段和成功日志逐字不变。新增 2 项 UNION 窄测、相关 2 项、独立行值 2 项、单列 IN 3 项和 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 **12 通过、3 失败**，仍是未改的 EXISTS/写事务存储失败。详见[机器审计](../../compatibility/results/2026-11-15-union-final-audit-macos-arm64.json)。本接续接受 `bounded_union_branch_type_alignment_subscope_accepted=true` 和 `parenthesized_select_union_branch_accepted=true`，两份官方文件、完整 UNION、子查询、JOIN、派生表和完整 wire 未验收。

## 2026-11-15 UPDATE/DELETE IN/NOT IN 子查询接续

上文历史记录中的“子查询写入不属于本阶段”仅描述各自候选。本接续在现有行式写入上接受 UPDATE/DELETE 外层 WHERE 的独立及相关 IN/NOT IN；外层 EXISTS/标量子查询、SET 标量子查询、INSERT VALUES、LIMIT 和完整 DML 仍不在接受范围。

固定 MO `bind_update.go::bindUpdate` 与 `bind_delete.go::bindDelete` 将目标列和原 WHERE 组成 SELECT 后调用 `bindSelect`，使写入谓词复用普通查询的子查询绑定；`compile.go::compileMultiUpdate/compileDelete` 消费已绑定计划。Rust 没有对应计划树，因此在 `relation_bind.rs` 用 DML 专用 visitor 限制可写谓词形状，并把目标表名/别名和 schema 映射为 `OuterColumn`。`write.rs` 共用 prepare/execute 校验，`engine.rs` 在持久 prepare、临时目标、显式事务和自动提交路径注入同一 `engine/subquery.rs` 执行器。

目标行先物化并释放 redb 扫描句柄，子查询自读与 staged write 使用调用方 View。独立条目保留物化及单列/行值哈希缓存，相关条目按目标行重绑定，MARK 三态、逐来源鉴权、取消、4 MiB 物化/哈希、8 层、32 个子查询和比较预算保持，无新依赖、ABI、wire、spill 或格式变化，最大格式 v66。

最终候选 `e22f2639…` 的 `subquery/subquery-with-in.sql` 为 **675 成功、39 失败、21 官方忽略**，相对上一候选第 651/653 行直接成功、第 652/654 行结果级联恢复，新增成功 4 条、新增失败 0 条，其余失败字段逐字不变。`join/join.sql` 保持 **172 成功、8 失败**，成功/失败日志逐字不变。新增 DML IN 2 项、JOIN 9 项和 relation binding 2 项守护通过；完整 `predicate_subqueries` 为 **14 通过、3 失败**，实际失败为 EXISTS UNION 列数错误及两处 `rows_v1` 嵌套打开。详见[机器审计](../../compatibility/results/2026-11-15-dml-in-final-audit-macos-arm64.json)。本接续只接受 `bounded_update_delete_in_subquery_subscope_accepted=true`，两份官方文件、完整 DML、子查询、JOIN、派生表和完整 wire 未验收。

## 2026-11-21 当前 SELECT 限定源列接续

固定 MO `order_binder.go` 以 `AliasBeforeColumn` 调用 `qualifyColumnNames`，而 `bind_context.go` 只对单段 `UnresolvedName` 查 SELECT alias；带 qualifier 的源列因此不会被同名投影 alias 捕获。Rust 的 `relation_bind` 在普通 ORDER BY 中保留限定列，持久视图去除来源 alias 时改写为真实表名。`context.rs` 复用现有 `OuterColumn` 元数据解析当前 SELECT 的 qualifier、列名和行索引，`bind.rs` 与 `expr.rs` 分别取得类型和值，本地 qualifier 未命中时才进入原有 `OuterScope.parent` 关联解析。

该本地解析只适用于 schema 与完整当前 scope 一致的阶段。嵌套 JOIN ON 使用子树 schema 和父上下文时，兄弟来源不能借全局 `scope_columns` 进入该子树；其限定名继续交给 JOIN 子树绑定及外层作用域诊断。聚合 Binder 在 GROUP BY 表达式匹配前用同一解析结果规范化当前源列，不放宽未分组列、歧义列、未知 qualifier 或缺失列规则。未限定 SELECT alias、序号、HAVING 和普通表达式路径不变；无新增依赖、预算、存储格式、ABI 或 wire 变化。

## 2026-11-25 WHERE 相关 EXISTS 半连接与反连接

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`flattenSubquery`、`insertMarkJoin` 和 `pullupCorrelatedPredicates`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/flatten_subquery.go#L74) 分离相关过滤，EXISTS 的可空关联谓词先转为仅 TRUE 匹配，再生成非空 MARK；[`pushdown.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/pushdown.go#L342) 在过滤条件直接使用 mark 时降为 SEMI，仅当取反 mark 非空时降为 ANTI。此处移植其适用条件和结果语义，不声称移植 MO 计划树或向量执行器。

外侧单表普通 SELECT 的 WHERE 顶层合取中，单表、单个直接整数列等值相关的 EXISTS / NOT EXISTS，在原子查询完成绑定和权限检查后，保留独立内侧简单整数比较残余，以当前事务视图扫描一次内侧并构建去重哈希键；每个外行做存在探测。复用 JOIN 的类型兼容及键规范化，另排除 `BIGINT UNSIGNED` 与较窄无符号列混用，因为二者存储单元表示不同。任一键为 NULL 时不匹配，重复键不重复输出外行。每个不同键保守计 128 字节，受现有子查询 4 MiB 账户约束；可选构建预算不足回退原执行，扫描和探测检查取消。权限、绑定、事务、子查询数及深度限制保留原 owner。此预算是逻辑额度而非 RSS 上限。

OR、LIMIT、聚合、外侧 JOIN、深层相关、视图内侧、其他相关条件、复杂残余和未证明键类型保持原路径；SELECT 聚合和窗口路径不声称覆盖。NOT IN 的 UNKNOWN 与 NULL 语义仍由既有 MARK 路径处理。后续范围包括通用 MARK/NOT IN、批量哈希探测与可证明安全的列读取范围；不声明完整 MO 兼容、列式读取或性能收益。

## 依据

### 2026-11-26 有界相关 IN 三值匹配组

固定 MO `flatten_subquery.go::flattenSubquery/insertMarkJoin` 对相关谓词要求 TRUE，再对输出比较生成可空 MARK，NOT IN 对 mark 取反；`pushdown.go::pushdownFilters` 只有在适当的 mark 使用和可空条件下才降级连接。Rust 在既有子查询绑定、来源授权后，复用 EXISTS 的有界安全键提取和同一行残余复验，针对直接整数输出保留每个相关键下的完整行；每个实际符合 WHERE 的行按既有 IN 比较累积 TRUE/UNKNOWN，空组 FALSE，NOT IN 对最终结果取反。外层键为 NULL 时等值相关条件不能为 TRUE，因此组为空。匹配组按查询和完整作用域缓存，预算不足或不支持的形状走原执行；扫描及逐候选检查取消，不新增持久化或物理 JOIN 接口。

仅一个普通内表、只读事务 View、安全整数等值相关键和已有简单比较残余可进入；内层视图、临时表、写 View、深层相关、复杂投影或聚合、LIMIT 和其他不能证明的形状回退。此为行式有界改编，未实现 MO 通用 MARK JOIN、向量执行或 spill；后端及原始 SQL 的具体验证范围以交付记录为准。

### 2026-11-26 匹配组与普通表达式入口接续

固定 MO `flatten_subquery.go::flattenSubquery/insertMarkJoin` 提取相关条件并将可空关联谓词按 TRUE 匹配；`colexec/hashjoin/join.go::container.probe/evalNonEqCondition` 在等值键匹配的同一组内对每行复验不等残余。参考文件按 Apache-2.0 授权；本实现适配现有行式执行器，不复制向量算子。

单普通内表、一个或多个整数等值相关键、简单整数比较及同类型时间列的本地比较可建立有界匹配组。按键查找后逐条以现有表达式 owner 执行完整谓词，只有 TRUE 成立；NULL 键不进入组，NULL 残余不是匹配，重复行仍按同一外行的存在性处理。单键且无相关残余继续使用去重键集合；每组行及键保守计入既有子查询预算，不足时回退。JOIN、聚合和 OR 的普通表达式调用路径按查询及作用域缓存可用计划；内侧视图、深层相关、复杂表达式及不安全类型仍回退。内侧独立过滤保留事务视图与原来源鉴权。IN/NOT IN 继续走原 MARK 三值逻辑；不存在通用 MARK 去关联、spill 或 MO 计划树的声明。具体测试与官方结果以交付记录为准。

2026-11-26 括号入口接续：`engine/subquery.rs` 在现有子查询作用域内去除不带查询子句的 `SetExpr::Query` 包装，再按原 owner 验证和执行被包裹的 SELECT/UNION；带任何子句的包装不被消除。固定 MO `mysql_sql.y::select_with_parens` 构造可嵌套的 `ParenSelect`。此处不改变事务、鉴权或资源所有权，也不实现通用去关联；最终官方回放及权限复测以本轮交付记录为准。

- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`base_binder.go::baseBindSubquery`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/base_binder.go#L516) 为子查询建立嵌套绑定范围并保留输出列数和类型；[`flatten_subquery.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/flatten_subquery.go#L74) 区分 EXISTS、IN、相关引用及其他量词。本实现适配现有事务与表达式执行器，不复制其计划树。
- 现有 [`sqlparser 0.53.0` 的 `InSubquery` / `Exists` AST](https://docs.rs/sqlparser/0.53.0/sqlparser/ast/enum.Expr.html) 提供独立子查询边界和否定标志，继续复用它及其 visitor，不增加第二个 SQL 解析器。[PostgreSQL 子查询表达式文档](https://www.postgresql.org/docs/current/functions-subquery.html)给出 IN、NOT IN 的 NULL 和空集合语义；版本行为以 MO 原结果及隔离对照为准。此前 [ADR 0099](0099-bounded-table-joins.md) 实际试过 DataFusion 46.0.1，其 redb 快照、逐来源鉴权、取消、内存计费和本项目 sqlparser 版本的集成尚未验证，因此不将其样例直接接入内核。
- 本项目派生来源已经在同一事务视图逐来源鉴权并返回真实内部 schema，可复用该路径；既有 `IN` 列表的三值比较不能通过把结果机械转成常量列表来替代，包括空集合、类型、内存预算及准备时鉴权。
- DISTINCT 二进制的官方全量混合报告重新扫描到直接报子查询未实现 1065 次、涉及 54 份文件；其中含 `IN (SELECT ...)` 文本的有 454 次/19 份，含 `EXISTS` 的有 159 次/8 份，类别可能重叠，其他前置失败也可能存在，不能按此预测通过数。原 case/result 为主要验收。
- 隔离无挂载 MO 4.2.8 / Connector-J 合成探针确认空集合、NULL、相关引用及行值行为；29 步中旧版 24 步、候选 15 步完整输出不同，候选三处数据行差异为相关、行值及不同类型空集合比较被拒绝。镜像与固定源码是否同版 **Unverified**，[差异证据](../../compatibility/results/2026-11-12-predicate-subquery-probe-macos-arm64.json)不代替原用例。
- 另一个[隔离投影探针](../../compatibility/results/2026-11-12-predicate-subquery-projection-probe-macos-arm64.json)含 29 步，24 步完整输出不同；唯一行/错误结果差异是上面的聚合/HAVING 案例，其余包含标签、错误码和建库 affected rows。普通及 JOIN 的溢出投影被跳过，而 `DISTINCT`、排序别名、分组键、聚合参数及派生表过滤所需值中的溢出仍报错，与所测参考的成败一致。参考错误码为 1690，本实现为 1264。

## 2026-11-26 只读分组的批量相关 EXISTS / NOT EXISTS

对照固定 MO `pkg/sql/plan/flatten_subquery.go:230-260,320` 与 `pkg/sql/colexec/hashjoin/join.go:102,383-412`：顶层 WHERE 合取中的存在性在可证明的等值相关键上复用既有有界构建；执行时从列批读取键并批量查哈希，只有命中含残余的匹配组才物化外行并按原表达式检查完整谓词。NULL 键不匹配，重复右行不复制外行，NOT EXISTS 反转存在性。其输入来自只读表扫描或 INNER JOIN 批输出，结果供既有批分组；不改变外连接非保留侧求值顺序。

仅既有安全相关子查询形状可建立该键集或组，计划不支持、预算不足或批上游不适用时，在尚未输出分组结果前从同一读视图回退行路径。保持原权限、取消、4 MiB 逻辑预算与分组外部回退；批临时标记和候选索引按有界输入行数分配。不将 OR 内 EXISTS 或 IN / NOT IN 转为布尔反连接；它们保留 MARK 的空集及 NULL 三值语义。本接续未实现通用向量 MARK、任意相关残余或批 spill，实际算子触发必须以运行日志为准。

## 2026-11-26 批 MARK 与相关整数分组

固定 MO `pkg/sql/plan/flatten_subquery.go:260-280,320-363` 对 IN 产生 MARK、NOT IN 对该标记取反；`pkg/sql/colexec/loopjoin/join.go:170-190,201-260` 保留命中、未知和空输入。Rust 在只读 GROUP 的 WHERE 顶层合取中，规划仅准入直接整数列；独立子查询复用整数成员索引或空/全 NULL 集，相关子查询仅复用既有安全整数等值相关组和残余，先以列批键寻组，仅命中组物化外行复验原谓词。空候选组的 IN 为 FALSE、NOT IN 为 TRUE（包括外值 NULL）；非空组中无匹配而有 NULL 为 UNKNOWN，精确匹配优先，重复不复制输入。复合相关键也按原相等规则处理。

表达式键、OR、不可证明相关形态、不同成员索引及超预算保留行式路径；相关 LIMIT 等在准备批计划时拒绝并记录回退，不预先对首行执行不安全的相关查询。批状态按输入批上限分配，索引与相关分组沿用既有 owner 的预算及取消规则；JOIN 后只读批输入与 GROUP 输出按既有准入和重读保护。仍不支持通用复合 IN MARK 或非分组批出口；执行是否触发通过 `batch_mark_probe` 日志核对。

## 2026-12-13  有界差集与交集

固定 MO 的 pkg/sql/plan/utils.go 中 getUnionSelects 将 EXCEPT 和 MINUS 绑定到 MINUS 节点，拒绝其 ALL 形态。query_builder.go 先组合 INTERSECT，colexec/intersectall 按右侧出现次数消费左侧行。沿用现有集合查询语法树、两分支各自的权限与快照绑定、列数及共同类型检查。在类型转换后按 DISTINCT 的等值键处理 NULL 和标量。交集保留匹配，差集排除匹配，INTERSECT ALL 最多保留两侧出现次数较小者。其余形态继续使用外层 DISTINCT 去重，再应用 ORDER BY、OFFSET 和 LIMIT。右侧键和计数另受现有 DISTINCT 内存限额约束，超额拒绝。无格式或事务变更。可回退到拒绝相应集合操作的解析与执行分支。

### 2026-12-13  集合查询的日期时间及浮点共同类型

固定 MO query_builder.go 第 2315–2368 行用 COALESCE 共同类型并将需隐式转换的 DATETIME 目标设为零位小数。使用会话时区解释 TIMESTAMP，按 func_cast.go 的 datetimeToDatetime 和 timestampToDatetime 截去超出目标精度的部分，保持原列值和普通赋值规则不变。DECIMAL 与近似数的混合按共同 DOUBLE 比较，纯定点数沿用精确路径。行为空时也绑定类型。回退只影响查询准入，不改写存储。

### 2026-12-13  保留集合分支的列位置

固定 MO 的 query_builder.go 为集合结果中每一列构造相同位置的 ColRef，首分支标题可以重复。物化后展开通配符时保留输入列位置，按位置引用的排序项同样使用对应列。避免重名、大小写等价的输出都引用第一列，导致外连接产生的 NULL 消失或 DISTINCT 误合并。显式按名称引用仍走原绑定规则。无格式更改。
