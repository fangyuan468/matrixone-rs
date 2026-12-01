# ADR 0099：有界普通表连接基础

## 决定和参考

在现有事务视图和标量执行器上，支持普通表及非 LATERAL 派生查询的逗号来源、CROSS JOIN、带 ON、USING 或 NATURAL 的 INNER/LEFT/RIGHT/FULL JOIN、括号嵌套来源及逗号与 JOIN 混用。派生查询复用 ADR 0103 的递归准备、执行和输出列别名，无别名派生来源不暴露限定名。每个 JOIN 节点分别绑定左右子树，合并可见列后绑定本节点 ON；嵌套 ON 不能读取所在子树之外的来源，绑定拒绝歧义。执行器保留语法树分组，按左右子树宽度进行 NULL 扩展，不再把括号来源压平。连接后的过滤、投影、排序、LIMIT 及已有聚合子集复用现有执行器。执行或预处理时逐来源检查 SELECT 权限；不使用单表 SELECT 权限缓存，所有目录、权限和数据读取使用同一个租户事务视图。撤权、事务读己之写及回滚由定向测试验证。

USING 在左右子树分别检查列存在和歧义，并生成等值条件。NATURAL 按左侧物理列集合与右侧物理列顺序收集公共列，复用同一 USING 绑定。节点保存合并列的物理列臂：FULL 以左右顺序拼接并用既有 COALESCE 求值，RIGHT 选右侧，INNER/LEFT 选左侧，非 FULL 保留选定侧已有的嵌套合并臂。未限定列读取该节点合并表达式，限定列仍读取物理侧；未限定 `*` 先输出当前节点 USING 列，再递归左右并以栈式隐藏集合跳过对应叶列，退出分支时恢复，隔离 sibling 子树。物理行继续保留全部叶列。

ON 的 AND 条件中，可证明同键表示的跨侧直接列等值使用标准库 `HashMap` 和既有 `aggregate::Key` 构建哈希表。RIGHT 建左探右，其余建右探左，bucket 保存原始行号顺序；NULL 键跳过。哈希仅缩减候选，既有 `pair` 闭包仍复验完整 ON 并负责残差、三值逻辑和外连接匹配。混合数值、DECIMAL、BOOL、JSON、向量、不同精度时间及其他不安全共键表达式保留嵌套循环，避免原始 key 不同但值比较相等时漏行。

- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`pkg/sql/plan/query_builder.go::buildJoinTable`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/query_builder.go#L5285) 分别构建左右绑定上下文、合并后绑定 ON，并区分内外连接；`buildTable` 递归处理 JoinTableExpr/ParenTableExpr。`pkg/sql/parsers/dialect/mysql/mysql_sql.y` 的 `table_references` 将逗号来源构造成 CROSS 节点，`table_factor` 保留括号内的来源树。Rust 复用 sqlparser 0.53 的 TableWithJoins/NestedJoin，将其改编为带叶来源区间、列宽和本节点 ON 的私有 Node 树；叶行和中间行使用子树局部列偏移，顶层投影仍使用全局左到右列序。本实现适配这些对外关系与 NULL 语义，不移植 MO 的计划树及向量算子。未修改的 `test/distributed/cases/join/` 原文件及原 result 是主要验收依据。
- 同一 MO 的 `mysql_sql.y::natural_join/join_condition`、`tree/select.go::UsingJoinCond/NaturalJoinCond`、`query_builder.go::buildJoinTable` 与 `bind_context.go::addUsingCol/doUnfoldStar` 定义 USING/NATURAL 的公共列、合并臂和通配隐藏。sqlparser 0.53 以各 JOIN operator 下的 `JoinConstraint::Using(Vec<Ident>)` 或 `Natural` 表达这些语法，没有独立的 NaturalFull operator；Rust 在该 AST 与现有 Node 树之间增加节点级合并元数据，并复用既有 COALESCE 表达式。
- 同一 MO 的 `pkg/sql/compile/operator.go::extraJoinConditions/constructHashJoin` 分离等值键与残差并选择 HashJoin；`pkg/sql/colexec/hashbuild/{build.go,hashmap.go}` 构建键和行选择列表，`pkg/sql/colexec/hashjoin/join.go` 执行 Build→Probe→Finalize、残差复验和 FULL 右侧匹配位图。Rust 保留行式 Node 执行，仅改编 typed key、原始行序、探测方向与补行语义，不移植 MO 向量算子、消息板或 spill 协议。
- 实验运行了 [Apache DataFusion 46.0.1 的 `NestedLoopJoinExec`](https://github.com/apache/datafusion/blob/46.0.1/datafusion/physical-plan/src/joins/nested_loop_join.rs) 与 `MemTable` 示例；内连接、左连接、全外连接和计数有结果，但默认升序 NULL 顺序与隔离 MO 参考不同。其生产接入需要额外验证 redb 事务快照、每来源授权、取消与全路径内存计费，且该版本使用 sqlparser 0.54、本项目锁定 0.53；因此本阶段不引入 DataFusion 依赖，也不认为样例验证了生产适配。该次独立 debug 构建测得 2 分 59 秒、产物约 3.1 GiB，仅是这次实验值，不能作为工期或产品性能结论。
- 使用隔离无挂载的 `matrixorigin/matrixone:4.2.8` 和 Connector/J 辅助比较多表重复行、NULL、内外连接、聚合、列歧义、别名及预处理。镜像与固定源码是否同版 **Unverified**；实测输入和逐步输出见[差分证据](../../compatibility/results/2026-11-12-join-probe-macos-arm64.json)，不能代替官方原文件。
- 该镜像在所测 JOIN 中接受 `missing.l.id` 和 `missing.l.*`，即便 `missing` 不是来源所在数据库，也按 `l` 绑定；本实现复现此有限行为。未将此实测外推到所有限定名或 MO 版本。

## 限制和安全边界

执行器对兼容等值键使用有界哈希 Build/Probe，其余条件保留有界嵌套循环，不做通用优化或 spill。最多 8 个来源；每个来源、每阶段中间结果和每次哈希构建按行/key 大小估算超过 4 MiB 即拒绝。哈希路径按实际同 key bucket 候选最多计算一百万对、累计候选行估算超过 128 MiB 也拒绝；嵌套路径保留原笛卡尔候选预算。扫描、构建、探测和候选循环检查取消。来源由现有扫描实现先受 16 MiB 编码数据/10 万行上限约束后返回，再执行 4 MiB 估算；这些是逻辑工作预算，**不是**总 RSS 或精确分配上限。LIMIT 不能使连接提前停止，溢出不 spill，不能声称适合大表或与 MO 性能一致。

普通持久视图直接作为连接来源、多来源持久视图、LATERAL/相关派生表、半连接和子查询均明确拒绝；已接入的虚拟系统目录沿用各自的投影和逐来源授权边界。USING/NATURAL 仍受现有表达式类型、聚合、排序和执行边界约束，不代表完整 JOIN 或全部 MO 类型组合已验收。sqlparser 带 alias 的 NestedJoin 也明确拒绝，固定 MO 的对应 table_factor 语法本身不在括号 JOIN 后接受该 alias。独立单表视图仍走原有定义者/调用者路径；存储的视图定义也在校验时拒绝多来源，防止绕过授权。各来源通过已有角色路径独立授权；多个副角色分别覆盖不同表时与 MO 的细节仍未做差分。JOIN 继续继承已有类型转换、字符排序、数值聚合、预处理元数据和错误文本限制；特别是字符串列与数值参数比较不支持。没有改变持久化格式、ABI 或依赖；完整连接语义、执行器与资源治理仍待完成。

验证和可观察差异以回归记录与 CHANGELOG 的实际结果为准。

## 构建侧运行时过滤（本地子集）

固定 MO `pkg/sql/plan/runtime_filter.go` 为非主键过滤提供默认 10,000 个键上限并排除保存侧不安全的 JOIN；`pkg/sql/colexec/hashbuild/build.go` 依据去重键发送 DROP、PASS 或 IN，`pkg/sql/compile/scope.go` 将 IN 路由到扫描或过滤。Rust 普通 INNER 哈希 JOIN 复用已有哈希表：存储探测叶的空非 NULL 键集直接结束探测；最多 10,000 个不同键的存储叶探测使用现有投影预过滤；超限走原探测。键的类型兼容、规范化、取消、同一事务视图和完整 ON 残差复验保持原路径。过滤直接引用构建表，既有扫描复用缓存可能复制键；无新增持久状态。过滤不是对主键 reader、MO 动态阈值或消息板的完整移植。外连接、非哈希连接、溢写及非存储叶保持既有行为。此处允许仅投影 JOIN 键时也过滤，减少进入 JOIN 的候选行。

在已有同一 View 的完整有界行数统计可用时，内连接按构建／探测估计行数比小于 0.1 选择 IN 候选，否则 PASS；未知谓词、非叶或不完整统计继续既有过滤策略。此处没有 NDV，行数比仅是启发式，不等同 MO `generateRuntimeFilters` 的 HashmapSize／probe NDV；EXPLAIN 同时显示两侧假设、基于 `recalcStatsByRuntimeFilter` 的选择率估计及运行时才确定的实际方向。Rocks 的单 DATE 键 IN 用构建哈希表中的非 NULL 键最小／最大值检查现有块 DATE 边界；边界缺失、含 NULL 或区间重叠均保守读取，再做完整键匹配和 ON 复验。未改变块格式或快照、权限、预算及取消 owner；整数和复合键没有对应块裁剪，也未实现 MO `compile/runtime_filter.go` 的通用 `AnyIn` 与消息板。

## 有界连接图与逻辑 EXPLAIN

固定 MO `pkg/sql/plan/join_order.go::determineJoinOrder` 汇集连接条件与叶，按 `stats.go::compareStats` 的选择率和估算输出基数排序，从有连接的叶开始沿图扩展，最后追加不连通叶；`estimateExprSelectivity` 和 `andSelectivity` 提供无 NDV 的选择率估算。Rust 只改编其中一个可证明的子集：至少三个普通来源，显式 INNER ON 和 WHERE 都是直接整数列／整数常量比较的合取；先用原连接树绑定 ON，再平坦化，记录等值图边并在同一事务 View 中扫描最多 1024 行。所有来源统计完整时使用等值 0.01、不等 0.9、范围 0.1 估算及 MO 的合取规则；不完整时沿用既有保守策略。无跨来源等值边不重排。展开的 `SELECT *` 按原来源保留列名和列序。

投影仅允许直接列或单独的 `*`；外连接、USING/NATURAL、子查询、聚合、排序、限制、其他通配形式和复杂表达式不进入这个显式链转换。连接已有的预算、NULL 等值及完整残余复验仍由执行器负责，权限在扫描统计之前逐来源检查；事务统计跟随原 View，不持久化。原有逗号连接还保留其独立启发式。逻辑 EXPLAIN 与执行使用同一绑定和排序入口，标明哈希候选而不声称最终物理策略；构建侧仍由执行器根据实际统计、预算和回退确定。未实现 MO 的 NDV 子树 DAG、持久 ANALYZE、通用图或物理优化器。



### 2026-11-26：有界 JOIN 键批和外连接匹配

沿用同一事务视图、完整 ON 与原有逻辑预算：哈希构建使用键列批、分组 ID 和有序重复行选择列表；只读存储探测叶在固定宽度、DATE、DECIMAL 和经完整快照统计证明有界的文本投影上消费批。外连接只有 ON 全部成立后才标记构建行，并保留未命中行。简单确定性的只读 INNER JOIN 子树可缓冲有界行组提取键列，遇到不支持的类型、表达式或预算不足回退。溢写分区沿用既有序列化和预算，只复用新的有界构建；不改变存储格式、事务契约或公开 SQL 行为。固定 MO 参考 `pkg/common/hashmap/iterator.go::{Insert,Find}`、`pkg/sql/colexec/hashbuild/hashmap.go::buildHashmap` 和 `pkg/sql/colexec/hashjoin/join.go::probe`，仅适配机制，不复制其代码；上游 Apache-2.0。聚合批分组和通用批 spill 仍待实现。

当前文本投影仍以最多 8192 行的完整扫描统计准入，统计截断时回退行式 Probe。按实际批次计费及超目标单行回退尚未实现。Build 叶谓词延后行物化也尚未实现：现有列扫描先对整块筛选再调用消费者，直接复用会改变消费者提前停止或构建溢出与后续谓词错误之间的顺序；新入口须保持这些边界后才能接入。

### 2026-11-26：外部 JOIN 稀疏分区（待验收）

固定 MO `pkg/sql/colexec/hashjoin/spill.go::{makeSpillBucketWriters,container.flushBucketBuffer}` 在非空批首次写入时创建 spill 文件，并以文件生命周期清理；上游 Apache-2.0，本实现只借鉴按需分配机制，不复制 Go 代码。Rust 既有外部 JOIN 改为仅在某侧某分区首次写入时创建该分区的私有临时文件；空分区读取仍检查取消，退出时先关闭文件并丢弃未完成缓冲，只删除成功创建的路径，继续释放本算子已计入的共享 spill 费用。文件创建失败不会清理预先存在的同名文件。该变化不影响哈希分桶、残余、外连接匹配、快照和权限入口；所有分区均被写入时仍可打开原有数量的句柄，递归重分桶、统一请求内存预算和 MO 云端 spill 未实现。双后端定向分区及 SQL 测试已通过，真实 I/O 故障、权限和官方文件验收待完成。

## 2026-11-26 同快照有界探测键 NDV

固定 MO `pkg/sql/plan/runtime_filter.go:172-181` 以哈希表大小和探测列 NDV 的比值 0.1 决定运行时过滤；其未知或不大于 1 的 NDV 回退至 100。当前内核没有快照有效的持久列 NDV；为避免将行数、块上下界或截断前缀冒充 NDV，仅在已有完整统计证明无过滤整数探测叶不超过 1024 行，且输入是普通只读存储表时，按同一 `View::Read` 对投影键做第二遍扫描，去掉 NULL 并计实际不同键。此计数是该扫描叶在此快照的精确值，不推断下游残余、其他列或更大表。构建哈希表的实际不同键数除以该计数，至少 0.1 时跳过过滤；完整实测 NDV 为 1 时也使用实测值，与 MO 对未知/低 NDV 的默认 100 不同。空集无需过滤。

此路径增加最多 1024 行的按键扫描和 1024 个整数键的临时集合，只在现有行数启发式原本准备启用过滤时运行；不命中以上边界、统计缺失或不完整、扫描行数不一致均沿用原策略。扫描复用现有授权、同一快照和取消检查，无新持久统计、数据格式、锁、外部依赖或准确性假设。EXPLAIN 仍显示规划估计；执行证据应记录实测的行数和 NDV。跨表列块写入、失效与锁仍归事务 owner。并非对 MO NDV 成本模型的完整实现，实际开销和收益不作预先承诺。

## 2026-11-26 外部 INNER JOIN 输出接入批链

对照 MO `pkg/sql/colexec/hashjoin/spill.go` 的分区及有界恢复，本实现复用已有外部 JOIN 的行式分区、取消、临时文件生命周期和共享 256 MiB spill 上限；仅对有批消费者且列类型支持的 INNER 子树，将已复验的行输出累积为至多 1024 行、按三倍行大小计费不超过 64 KiB 的独立批缓冲，再交下游批算子。批缓冲在既有 JOIN 和 spill 上限之外，统一请求内存预算尚未实现。单行超过该缓冲时返回资源回退，GROUP 尚未输出结果即可重读走原外部行路径；测试也验证已受控分区及回退。外连接仍使用原行路径。本项不是列格式直接溢写、递归重分桶或任意热点分区支持。

### 2026-11-29：受限 PASS 叶批候选

对无叶谓词的只读普通表 INNER 等值连接，若各键两侧均为相同的有符号整数类型，叶批键映射可独立于运行时过滤器；过滤选择 PASS 时不启用其块裁剪或日期范围过滤。既有投影、工作区、快照、完整 ON 和批消费者准入仍适用。其他 PASS 形状沿用原路径；该候选未实现列帧外部 JOIN，验证状态见 CHANGELOG。上文的 256 MiB JOIN 临时文件上限为历史描述，现行 `join/external.rs` 使用语句共享账本并按 512 MiB 限额检查；聚合外部排序有自己的 256 MiB 检查。

运行时过滤器按原始扫描叶定位。只读内连接的同类型有符号整型直接等值边界可向下递归，仍检查其他子树的等值和叶谓词安全条件。一个叶可以接收多个构建表的过滤器，使用投影并集并取过滤结果的交集；多过滤器扫描沿用无复用缓存的路径，原有连接匹配和内存、spill 配额继续生效。

### 2026-11-30：受限整数临时列帧（待验证）

无子查询的根 JOIN 的两个无谓词只读存储叶，完整 ON 为单个同类型有符号整数等值且全部投影为有符号整数时，可按批分桶写临时列帧并按批探测，向已有批消费者交结果。帧使用独立版本标识、列数、行数、定宽有效位及 CRC，按现有语句共享临时文件账本收取物理字节；构建方向保留原行记录的逻辑字节比较。帧及桶大小有界，真实路径的资源、I/O 和取消错误不触发批能力回退。该候选尚未完成嵌套 JOIN 峰值账本、复合键、其他类型 payload 或性能验收；其他形状保持原路径。不是持久格式变更。

### 2026-12-01 — JOIN 目录提示与子树溢写移交

简单只读 INNER 哈希 JOIN 可用完整扫描统计或同快照冷块目录提示选侧。冷目录最多读取 4096 个块，物理行数可能包含旧版本且缺热行。与 MatrixOne 使用输入输出基数、DuckDB 使用基数与行宽估计构建开销的做法相同，这里的估计仅用于选择方向。当前实现以两侧较大值近似 INNER 子树基数，实际内存准入由工作区预算决定。

构建子树超限时，行式执行器将已缓存行和后续行写入同一语句账本管理的既有分区，外部 JOIN 只再读取另一侧。取消及错误由分区所有者清理。换边限两侧均为安全重扫的普通存储叶且最多一次。满足该条件的旧固定左侧分支保持方向，并保留已有 filtered-primary 回退条件。

### 2026-12-01 — 未执行子树的受限构建尝试

只读 INNER 等值连接首次构建右侧普通存储叶实际超预算时，若该叶可安全重扫、左侧是未执行的普通存储 INNER 子树，且其下推谓词含独立的正向分组 IN/HAVING、其他谓词满足原有简单表达式约束，可尝试一次左侧构建。子查询独立性复用现有绑定 owner 判断，关联或其他形状不进入该分支。左侧超限后从同次执行直接流入现有 BuildSpill，外部分区只重扫右叶；不重跑 JOIN 子树。不将截断扫描样本作为完整大小比较。旧触发条件下，右叶统计截断且首次构建超限时，也保留通过 replayable 检查的只读 INNER 左子树有界重试；移交期间逐行检查取消。修复前冻结组合候选本机 `make check` 退出 0；Linux arm64 2C4G SF1 22/22，Q18 9 行 build、0 分区，Q21 397 行 build，Q6 复用 2 个 worker。本次修复的本机回归、cascade、round18、列读取、JOIN 全集及集成测试、格式、盘点和严格 Clippy 通过；Go 服务测试因沙箱禁止监听回环地址失败；本次完整 `make check` 因共享磁盘剩余降至 48 GiB 而中止（退出 130），Linux 未重验。正式三臂性能计时未运行，不宣称耗时收益。
