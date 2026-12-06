# ADR 0182 草案 · 内核向量化执行

**状态**　R2 设计草案，2026-12-03。基线 `dd8bdb6a27ccccb2a7ed27fdb391fd5a8315eb94`。实现前在目标分支复核编号，并将本决策和适用目录写入仓库 ADR。流式结果另有 ABI 决策与验收。

## 背景与决策

内核已具备连续列、表达式批求值、冷块裁剪、查询内并行、JOIN 和外排。999 Hz 采样仍看到 Q6 在定长解码与逐行谓词消耗 CPU，Q9 在行桥、哈希及 LIKE 缓存初始化消耗 CPU，Q13 的正则路径集中，Q18 走到外排，Q21 在执行热循环查找名称。W1 Q15 的时序有波动，真实共享物化次数待测。七题采样和配对数据支持切分试验，5–8 s 仍是 22Q 的验收目标（诊断证据与规划存档于本机 Round 22 证据目录）。

**采用 Rust 内核原生、DuckDB 风格的 push-based 向量化 pipeline 和 morsel 调度。** 内核负责 SQL 绑定、物理算子、预算、取消和事务视图。Go 继续负责会话交互、MySQL 协议与行编码，C ABI 由 bridge 导出。复用现有 `DataBatch` 的物理表示、表达式语义、外排机制和 RocksDB 列存。生产路径使用原生类型。DataFusion 接管物理执行会增加 DECIMAL、collation、快照、取消和 spill 的适配面，局部 Arrow 会引入 buffer 转换。R1 的三臂结果尚无实测，后续只有在同视图、同结果下的端到端对照证实收益，并闭合语义、预算、许可与依赖时复议。DuckDB/MO 源码提供实现参考，MO 4.2.8 冻结结果与差分提供外部语义证据。[仓库架构](/Users/fangyuan/code/matrixone-rs/docs/architecture.md:17) [目录边界](/Users/fangyuan/code/matrixone-rs/docs/code-layout.md:49)

## 绑定、批契约与表达式

1. 复用现有 parser、作用域与授权规则。在已选定的视图上将关系绑定为实例 ID 及稳定对象/列身份，表达式绑定为输入槽 `SlotId`。别名、自连接、内外层、投影别名和 CTE 声明各有独立作用域。绑定结果跟踪权限已校验的关系标识，以及类型、精度/标度、nullable、collation、参数类型及错误/volatile 属性。准备与执行保留参数位置及元数据，执行按现有规则在当前视图重绑。名称查找在计划期完成，新算子热循环通过槽位直接访问。只对安全且可观察行为一致的子表达式提前折叠，保留 CASE、AND/OR 与 NULL 三值。
2. `DataChunk` 由有序列槽、物理行域、逻辑行数和 `SelectionVector` 组成。全选以范围表示，稀疏选择使用有界 `u32` 物理下标。Flat 共享连续定长值或字符串 offsets/bytes 和 validity，Const 广播同一值或 NULL，Dict 通过已验证的选择引用 Flat 子列，validity 按映射读取。选择合成始终定义在同一物理行域，JOIN 两侧各有行引用，各自使用 build/probe 的行域标识与租约。批长初始复用现有 1024 行习惯并受字节预算约束。投影优先复用租约，gather 只在算子需要独立拥有、跨批寻址或连续编码时执行。字典等值须证明域与 collation 兼容；跨域按逻辑值比较。
3. `DATE` 用 i32 天数。DECIMAL 用 i64/i128 coefficient 和列级标度，复用现有精确算术，包括宽中间值、SQL 支持的 65 位精度、舍入、溢出和格式化。字符串边界复用已校验 UTF-8 的 lease，兼容校验错误和二进制语义。批谓词先产生真/假/未知掩码，WHERE 只消费真值。Q6 将 `matches_cold`/逐值 push-value 替换为对可见定长列的批比较、受检 SUM 和晚投影。Q1 增加定长聚合累加与批级文本校验复用，实测余量决定进一步的 codec 优化。
4. 固定 LIKE 在绑定/参数确定后生成 matcher。P1 对冻结 Q9 的 `%pink%` 使用子串；P2 覆盖 Q13 的 `%pending%accounts%` 有序字面量以及其他已证等价形态。复杂模式走语义相同、容量受限的 matcher，保持每个 worker/表达式的搜索状态，避免逐行 clone Regex 反复分配 DFA cache。动态模式按已绑定的 escape、大小写、collation 与语句模式限额缓存。保持现有 work budget、取消、UTF-8、`_` 的字符语义、转义和 NULL 行为。提前编译可能报错时遵守原错误可达性，未覆盖域由准入决定。Q13 谓词保留在 LEFT JOIN ON，只有 TRUE 可匹配，保留右侧不匹配行的 NULL 扩展和两次聚合的计数差别。

[现有连续列与批](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/batch.rs:326) [现有批表达式](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/expr.rs:2278) [逐行表达式](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/expr.rs:2595) [LIKE 缓存](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/like.rs:71) [DuckDB DataChunk](/Users/fangyuan/code/duckdb/src/include/duckdb/common/types/data_chunk.hpp:44) [DuckDB 向量类型](/Users/fangyuan/code/duckdb/src/include/duckdb/common/enums/vector_type.hpp:15) [DuckDB SelectionVector](/Users/fangyuan/code/duckdb/src/include/duckdb/common/types/selection_vector.hpp:29)

## Pipeline、morsel 与内存

物理计划声明 schema、顺序、键及分区要求。Scan 逐块或按有界行区间领取 morsel，push chunk 到 Filter、Project 及下游。Build、聚合终结、Sort/TopN、CTE spool 和标量屏障以依赖 DAG 表达。阻塞节点完成并发布状态后，下游启动；产出遇背压时保留断点，取消时唤醒。P1 支持有限型别和算子组合，从单表推送延伸到有明确输入依赖的 Q9 六表与 Q15 producer/consumer；P2 复用同一算子扩类型、spill、外连接和优化器。

调度器由内核进程共享，2C 验收给候选 CPU 执行总计两个许可。查询协调者亦计入执行许可，阻塞等待和 I/O 让出许可。正常队列从已就绪 pipeline 领取工作，带字节和在途 morsel 上限。初期可在现有 scoped 生命周期内并行读取已证明线程安全的只读部分，并以共享许可限流。长期线程只接收可跨线程拥有的输入，或由安全生命周期的存储 lease 持有同一视图。P1 允许 JOIN build/probe 及 CTE 按依赖顺序分阶段运行。协调者等待子任务时归还 CPU 许可，阻塞节点只在所有依赖完成后发布就绪，队列关闭或查询取消时唤醒所有等待者。常驻线程、局部队列或 work stealing 随躲不开的排队、线程建立或尾部偏斜数据落地。库内旧路径仍有自己的并行策略，混跑资源实测包含两路，统一调度随旧路径迁移完成。

单语句预算同时纳入扫描/解码、队列、lease、gather、HT/aggregate、排序、CTE 和输出。共享 buffer 由一个可退还 reservation 拥有，额外副本单独计费，容量增长先预留。多个候选语句使用进程级上限，RocksDB 缓存、Go、外部内存和后台维护按容器峰值另留余量。既有 `SpillBudget` 及 temp owner 继续控制磁盘配额和清理，P1 可由协调者单独持有 legacy 的非线程安全账本。内存压力时使用有界分区、已有归并设计或返回明确资源错误。所有错误、取消、early stop、worker panic 先阻止新任务，唤醒在途等待，清除临时状态，join 完成后释放事务视图。等价性需保持可观察顺序和精确数值，排序和 LIMIT 需要显式顺序属性。P1 拟实现的排序适用小结果，执行时同样计账。

[现有并行冷聚合](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/storage/column_engine/read.rs:1800) [每语句上下文](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/context.rs:635) [DuckDB 并行 pipeline](/Users/fangyuan/code/duckdb/src/parallel/pipeline.cpp:203) [DuckDB 恢复](/Users/fangyuan/code/duckdb/src/parallel/pipeline_executor.cpp:562) [MO 批循环](/Users/fangyuan/code/matrixone/pkg/vm/pipeline/pipeline.go:50)

## JOIN、聚合、排序和 CTE

| 能力 | 决策 |
|---|---|
| Hash JOIN | 键先由绑定的比较域规范化，JOIN 的 NULL 键不匹配，GROUP BY 的 NULL 可聚成一组。候选以查询种子使用非加密高速哈希，初选 `ahash::RandomState`，Cargo.lock 已有传递版本，新增直接依赖前核对许可、锁定和构建特性。仅作用于临时执行结构。哈希相等还须完整键复核。HT 保留连续固定宽度键/短句柄、匹配链或分组索引，变长 payload 放 arena，build 只保留下游所需值，probe 以 selection 交付。限制碰撞、倾斜和预算耗尽时的工作量。P1 用 Q9 定长键和复合键闭环，保留六条连接等值约束及全部残余。 |
| 代价与 spill | P1 可复用当前可连接优先贪心计划，以完整节点计数验证选择。P2 使用同视图可见行/字节估计、NDV、null fraction、min/max 与高频值，记录可信度，统计缺失用保守成本。小型纯 inner 连通图做有上限的 DP，外连接、依赖与可报错表达式由语义规则限定。runtime filter 只在已证明安全的一侧和同视图生效。Hash JOIN 与分组使用有界 radix 分区、热点处理、RocksDB/临时 I/O 分账及外部归并。P2 前的有限路径可明确报预算不足，SF1 Q9 必须在同一预算完成以过门。 |
| 聚合与排序 | 单组精确 SUM 先接 Q6，分组用紧凑键和聚合状态行，分别缓存 state index 和需要展示的 payload。Q9 聚合与排序留在批路径。P2 的 Q1 复用固定小数和日期核，Q13 接 LEFT JOIN + 计数，Q18 的分组工作集/外排核单测，P3 跑完整 Q18。TopN 用有界 heap 加确定比较，保留 NULL、ties、OFFSET 和结果类型。全排序走有界 runs 与归并。 |
| 共享 CTE | 每条语句按绑定声明分配 `CteId`，同一声明的引用绑定同一个 producer，跨作用域同名和同文不同声明分别建 ID。原 parser 在 `sql.rs:738` 将 CTE 展为派生表。P1 保留只读 SELECT 绑定所需的原始声明/引用，复用现有声明校验，旧 expanded AST 用于旧路径。让可共享的非递归、无关联、行为已证明等价的体一次 materialize 到带 schema 的 spool。状态是未运行、构建中、完成或失败，只有完整完成的 spool 可被依赖 pipeline 读取。Q15 的 MAX 与 supplier JOIN 使用独立游标及同一 spool；外层谓词按槽位比较 MAX，保留并列最大、空输入和 NULL。预算不足明确报错，P2 复用临时文件机制扩展 spool。CTE reuse 独立于 JOIN 重排标志，统计实际开启 producer 次数、构建/物化及各 consumer 时间。 |
| 相关谓词 | P1 验证 Q21 对每个外行用相同订单键匹配，正 EXISTS 至少有另一供应商，负 EXISTS 查不到同一候选行上既是另一供应商又晚交的行。保持外行重复数量，NULL 键及 UNKNOWN 无匹配，NOT EXISTS 与 NOT IN 的语义分别验证。P3 才启用通用 decorrelation。按 ADR 0179 先绑定鉴权，再证明提取等值后的 build 闭合，且错误可达性不变。实现 dependent、semi、anti、nullable mark/single，保留 scalar 基数错误及空组 COUNT=0/其他聚合 NULL。 |

[比较域](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/keys.rs:64) [旧键构建](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/join.rs:2773) [列式分区接口](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/join/external.rs:496) [聚合外排](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/aggregate/external.rs:489) [旧 CTE 展开](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/sql.rs:738) [ADR 0179](/Users/fangyuan/code/matrixone-rs/docs/adr/0179-general-correlated-subquery-decorrelation.md:1) [DuckDB 紧凑 HT 参考](/Users/fangyuan/code/duckdb/src/include/duckdb/execution/join_hashtable.hpp:157)

## 显式事务、MVCC 与切换

- 所有真实输入都从现有 `Session::with_view_epoch` 选定的一份语句 `View` 绑定和授权。RR/SI 复用事务快照，RC 按会话现有规则刷新，写事务读自身私有版本，临时表沿用会话遮蔽与现有目录权限。历史读、锁定读、DML、结果保存等按现有契约和准入处理，保持 query ID、会话显示时区及 statement cleanup。P1 先启用符合已审条件的普通只读计划，显式事务中未覆盖的候选在同一视图走旧路径。
- 列存继续解释同一 RocksDB snapshot 上的目录根、版本水位、RowID、覆盖、墓碑和私有写集。列裁剪必须对该视图安全，私有覆盖时不允许仅凭 base metadata 丢行。存储出具带租约的 morsel 和已验证 buffer，执行器只消费类型化可见行。若视图/iterator 无法经编译器和 owner 契约证明可并发借用，协调者在同一视图解码，交付有界的 owned chunk，或该视图按准入走旧路。不得另开读快照换取并行、绕过回收保护或给原生句柄强加 Send/Sync。
- 单点路由拟为 `MORS_EXEC_ENGINE=legacy|auto|vector`，P1 默认 legacy。auto 对已鉴权并安全绑定、算子/类型/资源模式都受支持的完整计划选新路，其余完整走旧路。P1 逐叶复用角色权限与系统关系可见性，并验证派生表和 CTE 中的真实来源。持久视图与角色重写由现有路径执行。vector 为验收严格模式，对正式测试明确要求新路的语句报出不可用原因。会话控制、PREPARE 元数据和其余 SQL 正常分派。正式混合 22Q 用 auto 并校验每题的实际 route，严格测试用 vector。开关在服务启动时固定，语句执行中保持路线。能力不足的分流发生在执行和输出前，绑定、权限、取消、语义、I/O 或普通资源错误直接传播。执行开始后的内部预算压力由所选算子的 spill/错误契约处理，避免重扫和部分输出重放。
- 每一类迁移依据语义覆盖、资源测试和上线回退记录清除旧快路径及调用者，保留适用于其他查询的路径。回退操作通过启动配置选择 legacy。P1 放行须提供三张实测门禁表：表 1 Q6 每扫描字节 CPU（ns/B）与解码占比；表 2 Q9 逐 JOIN 基数与 Build 峰值内存；表 3 Q15 CTE 单次物化计数与多消费者分账。

[语句授权入口](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/engine.rs:2107) [View 生命周期](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/engine.rs:3029) [RC 刷新](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/engine.rs:3101) [列快照](/Users/fangyuan/code/matrixone-rs/crates/kernel/src/storage/column_engine/mvcc.rs:90) [ADR 0178](/Users/fangyuan/code/matrixone-rs/docs/adr/0178-rocksdb-column-engine.md:1)

## P1-B3 单表路由

配置在 Engine 启动时读取。默认 `legacy`。普通单表 SELECT 通过鉴权后，物理计划是同一条扫描、过滤和无分组 SUM。输入可以是一个 `DECIMAL(1..=38)` 列，也可以是原来的两列 DECIMAL 乘积，过滤必须能安全绑定。`auto` 尝试类型化执行，`vector` 对该候选的未支持算子、类型和索引查找返回 1235。单列求和留在协调者路径，不开启冷块双扫描。ProfitShape 和 CteShape 继续服务 Q9 与 Q15，直到通用连接和分组替换它们。本阶段不新增按查询编号的 Shape，也不把 22 条 TPC-H 记为已覆盖。PREPARE 元数据、持久视图、订阅、角色重写、锁定读及携带私有工作区的视图继续走原路径。兼容的事务快照由同一个 View 提供。诊断开关 `MORS_EXEC_ROUTE_TRACE=1` 记录路由原因、冷热字节、物理行和局部聚合批数；同时打开 `MORS_BATCH_TELEMETRY=1` 才能关联 `query_id`，否则该字段为 `null`。单表候选的 `query_peak` 是该语句账本预留字节的高水位，`parent_lifetime_peak` 是共享父账本从进程启动以来的高水位，并非该语句的专属峰值；两者可包含子账本拒绝前父账本短暂持有的预留。

协调者在同一读视图中读取谓词列，并为非空选区补读投影列。两个输入 DECIMAL 的声明精度之和不超过 38，且乘法输出保留相加标度时，可在 scoped worker 中求局部 SUM。协调者通过容量为一个批槽的交接传递持有账本凭据的批，并按输入顺序合并。对可能产生乘法溢出的输入，协调者按相同物理顺序逐行交错投影与 SUM，保留首错。扫描协调者和 worker 在全进程最多共享两份 CPU 许可，受可用 CPU 与 `MORS_PARALLEL_WORKERS` 限制。协调者在等 worker 时归还许可，取消和退出会等待在途 worker 清退。单扫描预算为 64 MiB；所有 B3 候选语句通过 reservation 共用进程级 128 MiB 账本，该上限不包含旧执行器、RocksDB 缓存、Go 或后台内存。

窄 DECIMAL 乘积的生产 Q6 可把相邻冷块分别交给协调者和一个 scoped 扫描线程。两者借同一个 RocksDB snapshot、catalog 和读保护，独立读取可见性、谓词和非空投影。线程只向协调者交付至多一个待接收窗口，协调者按块和窗口原序归并精确 SUM。后块扫描错误在前块完成后裁决，提前退出先关闭窗口槽再等待线程退出。热尾仍按原物理顺序消费。

每个扫描者沿用最多 64 MiB 的账本，两者仍共用原进程级 128 MiB 父账本。第二份账本只在同一父账本没有其他活跃语句或等待者时启用。并行块对清退后释放独占准入，已排队的语句先进入。存在竞争时，后续块用普通 64 MiB 账本顺序处理。等待者不占 CPU 许可且可取消。已有单扫描诊断继续使用原采集路径，双扫描诊断与冻结 SF1 计时另行验收。

R1 修复中，未引用的 `@` 标识符遵循变量绑定，复合主键前缀查找按索引路径准入规则处理。legacy 定长比较不能对齐时保留整次并行回退；B3 使用精确比较。扫描初始化元数据、块目录、覆盖、热行和冷列的同步读取让出许可，校验及解码仍持有许可；以局部回调保持同一读视图、预算和底层错误。对象缓存锁只在许可让出区间内持有，重取前释放；Rocks 原生 seek/next 在许可外，借值校验和复制在许可内，原生错误可直接返回。

协作扫描的对象 metadata 失败后只尝试获取缓存锁清理，锁忙时保留原生错误并返回；普通读取沿用原清理行为。协调者收到 worker 结果后优先检查取消，错误直接返回，成功结果才重取许可合并。借值遍历使用与普通页读取相同的原生物理前缀上下界，末页仍探测同前缀内的额外目录项。

## P1-C3 六表路由

同一 SELECT 读视图先完成既有的派生查询绑定、来源鉴权和元数据推导。候选从 AST 绑定六个关系实例和列槽位，识别两条有符号整数等值可推导的桥、可安全前推的固定子串 LIKE、DATE YEAR、四个 DECIMAL(15,2) 输入、非负 32 位整数常量和文本/年份排序。历史源、视图、角色重写、显式写事务及准备元数据沿用各自入口。未能证明完整等值图或所需声明域的候选由 `auto` 交回旧路径，严格模式返回 1235。

J1 用过滤后的 part 探测 partsupp。J2 保留两个 partsupp 等值和原 part 等值残余。先用同一账本和视图尝试构建至多 4096 条可见 orders；读取超过上限就丢弃该有界构建，仍用原先的窄明细 J4。小 orders 完整构建后，扫描同一视图的冷热 morsel，按 `事实物理行数上界 × J2 单键最大匹配数 × J3 单键最大匹配数` 判断是否可反向构建。每个构建表在已有桶链遍历中按完整键统计最大匹配数。扫描、临时批次及哈希表均计入原账本；读取、取消和资源错误直接传播。安全时 lineitem 流经 J2/J3 后探测 orders 和 nation，最后计算年份、分组和排序；证明不成立时仍构建明细 J4。额外的候选及安全界扫描单独记录，不冒充六叶执行扫描。

金额单条系数绝对值小于 2.001 × 10³⁰。反向路径只接受上述乘积不超过 49,000,000，orders 和 nation 的连接键唯一，所以包含任意重复放大后的任意 SUM 前缀绝对值小于 9.8049 × 10³⁷，落在 DECIMAL(38,4) 域内。明细构建路径的每条保留行至少使用 16 字节键，64 MiB 账本限制最多 4,194,304 条；末端唯一键使每条至多贡献一次，同样落在该域内，此证明不依赖 entry 或 bucket 布局。JOIN 键中 NULL 不匹配，保留重复明细和正常 NULL 聚合语义。元数据准备保留内连接规范化，但不为执行重排采样用户行；实际执行和 EXPLAIN 保留原重排策略。

诊断使用 `MORS_EXEC_ROUTE_TRACE=1`，配合 `MORS_BATCH_TELEMETRY=1` 关联查询 ID。逐叶记录扫描量，逐 JOIN 记录输出基数、保留行、编码和分配字节及构建峰值。终态记录账本回收和查询高水位。六表计划共用单表候选的 64 MiB 查询及 128 MiB 进程账本，超限会结束语句。JOIN 记录使用 32 位桶链索引与累计 payload 末端位置，检查索引哨兵与 payload 上界。宽 payload 先于定长数组扩容，新旧缓冲共存期间仍计入同一个账本。

## 流式结果与证据门禁

流式 ABI 另作交付，在 kernel 的行 sink 之上建立元数据、逐批、终态/关闭协议；生产者生命周期属于语句，桥接负责有界缓冲和取消，Go 负责两种 wire 编码和客户端背压。P1 可用现有 `Reply` 交付三个小结果。流式切片先对旧执行器可运行，再将新执行器根 sink 接入同一合同。结果总量、单帧、单行/包及排序工作集分别处理。无界 ORDER BY 的工作集、spill 和 8 MiB 单帧见 [ADR 0183](0183-sort-workspace-and-result-frames.md)；按批从归并拉行仍属于这里的流式 ABI。

P1 必须用三个真实 SQL 子图完成端到端，交付 Q6 CPU/字节与解码占比、Q9 每节点基数/Build 字节/HT 内存、Q15 producer 次数及 materialize/consumer 耗时，另过 Q21 关联回归、22Q SHA、四域差分、事务快照和运行资源门禁。P2 Slice 1 已落地通用 `PhysicalOp` 树（`ColumnScan` / `Filter` / `Project` / `HashJoin` / `HashAggregate` / `Sort`）与基于 `join::planner::order`、列裁剪及谓词下推的 `compile_select` 编译器，使常规内连接/单表聚合排序按能力接入而非继续增加按题型硬编码的形状结构；P2 S2A 已补充冷块 ZoneMap/Bloom 裁剪、`HashJoinOp -> ScanOp` `KeyRangeBloom` Runtime Filter 下推、`CpuPool` 多核并行冷块扫描、TopN 有界堆与 Join/Agg/Sort 二进制分片外排，以及主外键域基数与 `select_general` 终态 `mors_exec` 诊断；外连接、子查询、其余标量函数与流式结果在后续 P2/P3 切片补齐，P4 只投入复测仍占量级的热点。5–8 s 由 Linux arm64 2C4G 独占三轮、每轮 22/22 精确匹配及中位逐题合计 ≤8 s 验收。任何绝对提速与完成日期均待证据。

## 影响与待验证假设

原生方案增加一套绑定和物理执行的实现成本，共存期还需维护两条入口的语义差分。P1 首先验证三个变量。定长扫描能否减少每字节 CPU 由 Q6 回答，列式跨算子能否控制 JOIN 放大和内存由 Q9 回答，共享状态能否在同一快照下一次构建并安全重读由 Q15 回答。Q21 单独验证关联残余作用域和三值语义。现有结果 ABI 足以测这三个小结果，独立的大结果生命周期由流式切片验收。

## 参考版本

- DuckDB `c3bea7d613bd28a9ef7408b12d55e2134ba2e83a` 的 DataChunk、Flat/Dict/Const、pipeline 依赖、任务挂起、HT 与分区归并；同机 2C4G 参照为 **Unverified**。[pipeline](/Users/fangyuan/code/duckdb/src/parallel/pipeline.cpp:203) [radix aggregation](/Users/fangyuan/code/duckdb/src/execution/radix_partitioned_hashtable.cpp:104) [buffer reservations](/Users/fangyuan/code/duckdb/src/storage/standard_buffer_manager.cpp:551)
- MatrixOne `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 提供 Scope、列批表达式、Join order 与 flatten 参考。已按 Git 对象核对 `v4.2.8` / `10d204b8763f19b2b37ba2147d1d4c1a7828d6d4` 的 `flatten_subquery.go:92`、`func_builtin_regexp.go:55,818`、`pipeline.go:50` 与官方 TPCH SQL。外部语义以 `matrixorigin/matrixone:4.2.8` 冻结容器基线与差分为准（2C4G SF1 22Q 基线 3.459 s）。[Scope](/Users/fangyuan/code/matrixone/pkg/sql/compile/scope.go:441) [绑定表达式](/Users/fangyuan/code/matrixone/pkg/sql/colexec/evalExpression.go:579) [计划改写](/Users/fangyuan/code/matrixone/pkg/sql/plan/flatten_subquery.go:74)
