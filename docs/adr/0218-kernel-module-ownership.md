# 0218 账号目录、查询绑定和物理执行的模块边界

## 背景

在 `397fd2eb` 上按显式 Rust 路径检查，`engine`、`execute`、`execute/compile` 各有一组互相依赖的模块。账号写入还在按旧格式的最低版本补表。连接、集合、窗口和子查询的公共数据与物理执行器互相导入。查询绑定又把递归入口、来源与语法识别放在了彼此调用的模块里。

## 决定

- 按 [0192](0192-single-column-engine.md) 只支持当前格式。新库与临时库由 `initialize_current_metadata` 一次建立目录，重开仍在接受连接前校验。移除各业务写入按历史版本补表的步骤。账号表模块管理引导用户的记录，角色模块管理成员关系、选项和授权时间。规则目录只依赖事务和标识，规则应用仍在发起者的读视图中取角色与规则。保留原有租户、管理员、权限、取消、时序与事务边界。没有改变表名、内容编码或格式号。
- 按 [0200](0200-single-query-executor.md) 使用同一棵物理算子树。把读取执行上下文、递归访问子计划的算子放在 `execute/physical`。键布局、集合类型对齐、窗口定义和子查询绑定信息仍能独立使用。保持同一语句的预算、快照、参数、计数、短路和错误传播。
- 以 Rust 的 `#[path]` 和 `mod` 声明确定列存和角色子模块的实际归属。行身份和基础版本与覆盖记录归 `column_layout`，读取端复用同一类型。块目录和对象读直接使用已有的 Rocks 读许可与 I/O 回调，保持取消点、缓存键和计费公式。启动时遇到没有版本号且已有身份目录或其他持久元数据的库须在初始化前拒绝，避免覆盖引导记录和 ID 水位。
- 编译器共享语法识别与来源信息，按查询嵌套调用统一编译入口。依赖方向由编译入口指向各项绑定和重写，保留 SQL 的递归语义和深度限制。目录检查只约束兄弟模块间的显式依赖。方法调用、父模块的调度和 SQL 递归另用调用图及实际查询核对。

## 依据和验证

[固定 MO 的角色规则处理](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/rewrite_rule.go#L610-L697) 按会话解析和合并规则。mors 把本地目录访问与规则合并分开，继续在同一事务中变更授权。[DuckDB 查询绑定](https://github.com/duckdb/duckdb/tree/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/binder/query_node) 和[物理算子](https://github.com/duckdb/duckdb/tree/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/include/duckdb/execution/operator) 分别组织嵌套绑定和执行。mors 沿用已有的 Rust 枚举分派与列批租约。

用子目录正反例验证依赖检查，核对移动前后函数、外部引用和递归路径。覆盖新库、临时库、授权与撤权、重启、失败原子性，以及嵌套查询的普通与两种预处理入口。保留物理算子执行计数和相关固定 MO 原例的前后对照。

## 并发状态

CPU 许可数与先来先服务队列共用一个有序锁和条件变量，入队、注销、发放和唤醒按同一临界区判断。序列库的独立提交在自身锁之内。冷块游标与解码状态允许调用读许可回调，之后才能取得 CPU 队列锁、对象缓存锁或统计锁。调试构建检查全部仍持有的锁级别，条件变量睡眠前也检查重新取得锁时的顺序。线程内检查不能证明跨线程等待无环。

线程首错只写一次，使用标准库 `OnceLock`。相同语句内可复用的封闭子查询和派生表只发布成功的不可变结果。沿用已锁定的 [once_cell 1.21.4](https://docs.rs/once_cell/1.21.4/once_cell/sync/struct.OnceCell.html#method.get_or_try_init) 的同步单次初始化，失败不缓存，生命周期仍由查询计划持有。该依赖采用 MIT 或 Apache-2.0 许可，无后台线程或外部服务。确定性、快照、视图作用域和锁定读的复用判断仍归编译器。调用者不用持有可变状态锁访问子计划或探测结果。用并发取消、失败后重试、嵌套物化、执行计数和租约释放验证。

## 查询选项的作用域

sqlparser 的 Query 没有 MO 的 BY RANK 选项字段。解析器按括号作用域记录 SELECT 的原始位置和模式，解析后核实该位置确实对应有 LIMIT 的单来源 SELECT。ParsedQueryMeta 仅在当前语句内使用，随 Command::Select 传到普通、预处理、集合及派生来源编译入口。令牌位置在参数绑定、CTE 展开和集合分支去括号时保留。真实 LIMIT BY、未知模式、缺失选项、同一层重复的选项及不支持的来源继续报错。不把语义编码进标识符、占位符或 limit_by。

[固定 MO 的解析测试](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/mysql_sql_test.go#L3877-L3899)直接核对 RankOption。[查询构建](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/query_builder.go#L2963-L3011)保持括号内选项的作用域。固定原例 [vector_ivf_mode.sql](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/vector/vector_ivf_mode.sql#L273-L352)在集合与 CTE 分支分别选择模式。

每个扫描只保留本层模式，存储视图不继承调用者 SQL 位置。MO_TS 读点在核实当前授权和历史表身份后移除时间提示，继续用原层模式规划历史索引。命名快照上的索引搜索仍拒绝。CTE 输出上的排序按可见列精确计算，不能把外层排名条件移到 CTE 的过滤、LIMIT 或表达式之前。派生表和子查询结果复用需核对各查询节点的模式。保留原有授权、快照检查和参数绑定顺序。已有 [IVFFlat 设计](../compatibility.md) 的 pre、post、force 语义不变。自动选择模式、本轮未实现的选项和全局集合排名不对外宣称支持。

## 输入列名和编译器引用

基线允许建表列名 `__mors_join_0`，插入后直接查询、反引号查询和连接都报 1235。固定 MO 的 [MySQL 扫描器](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/scanner.go) 没有保留这个本地前缀。SQL 输入先按当前及外层作用域查列，只有绑定器生成的标识符才可解为槽号。仍需经过 sqlparser 表达式的引用使用 MySQL 词法不会生成的方括号引用类型，和已有内部行标识一致。保留隐藏行身份和匹配全文列时的来源信息。该边界仅控制引用来源，标量后备及部分聚合仍使用中间表达式。

内部槽的来源也参与聚合表达式等价判断和类型缓存。标量后备和窗口在临时列模式中只允许绑定后的引用读取临时列。未绑定的同名用户列仍须在可见外层作用域中解析，找不到时报未知列。用同名真列、外层引用、缺失列和带参数的排序与投影检查这些边界。

## 视图只保存本次提交的 CREATE VIEW

固定 MO 在 [genViewTableDef](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_ddl.go#L123-L166) 从 SELECT 绑定的投影获取列名、类型和可空性。[DuckDB BindView](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/binder/statement/bind_create.cpp#L347-L412) 在视图所在目录绑定查询。用固定版 MO 的临时库对照，BETWEEN、LIKE、DISTINCT、除法、CAST、DUAL 和反斜杠字面量均可创建视图并读回。原先的旧读者检查和另一套列推导会拒绝这些定义。

取消 [旧视图的两套绑定规则](persisted-bound-views.md)。只保存创建语句原文、数据库和安全上下文，创建、读取和快照复用同一解析器和查询绑定器。直接解析原文能保留反斜杠的含义和限定列作用域。入库前核对重解析后的查询与实际绑定输入一致。重开拒绝缺字段、额外字段和无效定义。视图的目录列按当前 SELECT 投影归一化，执行前核对列形状并在定义者或调用者权限下重验来源，临时表不能遮蔽持久对象。保留对循环、未支持来源、保存结果授权、特殊聚合与锁定读的限制。解析器内部校验打印后的 AST 时继续使用规范方言，只接受用户实际输入的路径不会开启它。普通查询、SQL PREPARE、二进制预处理、撤权、源表 ALTER、损坏定义、快照恢复和重开均纳入验证。

固定版 MO 实测，投影中的 `id IN (1)` 和 `id=id` 直接查询和经视图读取都返回布尔列，协议类型为 1、宽度为 1。对该列再求 ABS 报 20203。原视图推导将两者写成 64 位整数，导致 ABS 错误成功。统一绑定后，创建、准备和重开读取都保留逻辑布尔类型。

## 有偏移的排名查询

固定版 [vector_ivf_mode.sql 第 81 和 84 行](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/vector/vector_ivf_mode.sql#L81-L84) 在十行数据上指定 `LIMIT 3 OFFSET 2`。固定 MO 的 pre 和 post 计划均只返回 id10。[向量计划的 LIMIT 提取](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/apply_indices_vector.go#L508-L519)和[IVFFlat 下推](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/apply_indices_ivfflat.go#L441-L451)只给读取端三个候选，上层再跳过前两行。对同一数据，MO force 及去掉索引的两个原查询均返回 id10、id2、id3。DuckDB 1.4.4 使用 FLOAT 数组和 array_distance 复核，顺序一致。

保留偏移前所需的候选，外层对已过滤的 CTE 输出计算距离与分页。测试覆盖偏移为零、尾页、空页和零行限制。两条原例计入已确认的 MO 缺陷修正，保留原期望及回放差异。有限探测仍不能保证找到全局最近的行。

单表和多表视图在准备和执行时都按持久来源检查依赖及投影。若准备后撤销 CREATE VIEW，执行须拒绝且不留下目录项。依据 [ADR 0062](0062-view-privileges.md)，简单单表视图保留创建与读取的权限区分，读取时按定义者或调用者身份核对基表 SELECT。多表、派生表及子查询继续执行原有的来源授权检查。准备时只绑定 SELECT，执行时才把投影规范化为目录列。固定版 MO 的实测中，缺列、缺表和未知库分别在准备时报 20301、1064、1049，重名投影在执行时报 3819，SQLSTATE 均为 HY000。普通 CREATE VIEW 可以读回。固定版的 SQL PREPARE 创建后读回曾报 1064，mors 保留正确读回，差异单列。
