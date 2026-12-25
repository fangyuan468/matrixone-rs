# ADR 0207　IVFFlat 保留显式训练，先缩短训练取消等待

2026-12-25 · D-11a · 已确定本阶段范围。基线 `f783583112f28247bd8ccd0bb34b5a6bce52a6e8`。沿用 [ADR 0153](0153-transactional-ivfflat.md) 的距离匹配与索引维护，以及 [ADR 0203](0203-service-repeatable-read.md) 的服务事务。未改变实现。

**决定选方案一。** 需要分簇时，在已有足量非空向量的表上显式建索引。空表先建索引，后续非空行数达到 LISTS 仍只用默认桶。普通写入会更新条目，质心保持不变。回填仍在预算内时，本轮验证了同一事务内 DROP 再 CREATE 的阻塞式操作。它更换索引身份，必须重述索引参数，任何一步失败都应回滚整个事务。没有新增自动训练、REINDEX、后台任务或在线切换能力。

下一步先在现有训练调用内缩短取消等待。实测客户端已经断开，训练还在计算距离，竞争写者仍要等。把这段工作放进日常 INSERT 会扩大影响。没有现成证据支持新增持久版本或改变提交协议。

## 基线调用链与边界

以下行号均指上述基线。未写前缀的 Rust 路径相对 `crates/kernel/src/`。本节描述源码，实测范围见下文。

### 建索引与写入

- `sql/classify.rs:406,748–815 classify_with_index_options` → `engine/write_commit.rs:4–61 execute_persistent_write` → `write/execute.rs:45,93,521–665 execute_with_columns`。IVF 分支直接调用 [ivfflat.rs](../../crates/kernel/src/ivfflat.rs) 的 `prepare_backfill`，再包装为 `indexes::Changes::ivfflat`。`write/execute.rs:626` 调用的 `indexes::prepare_backfill`（`indexes.rs:262`）属于另一分支。`write/guard.rs:126,216–226 clone_column_data` 也对目标表回填。
- `ivfflat.rs:581–648 prepare_backfill` 先拒绝同前缀已有 entry 或质心，按事务视图扫描顺序取前 `max(50 × LISTS, 10000)` 个非 NULL 样本。按每个非空向量累计行键长度和维度乘 4 或 8 的字节数，超过 `types.rs:14 MAX_SCAN`（16 MiB）或遇到第 100001 个非空向量报资源错误。`schema.rs:258,291–302 bind_index_options` 将 LISTS 默认设为 1，只接受正 u32。样本达到 LISTS 才调用 `train`，相等时直接复制。回填所有非空行，逐行检查取消并调用 `nearest`。样本复制、展开后的 f64 数组、双精度累加区和写集还会占内存，这个计数不能当峰值或已由 Budget 全额计费的证明。
- 本次带主键的普通 INSERT、UPDATE、按条件 DELETE 沿 `write/execute.rs:1616` → `write/dml.rs:224–233 apply_target_writes` → `write/referential.rs:427–468 apply_referential_writes` → `write/stage.rs:124,311–348 stage_column_table_write`。`indexes.rs:444–465 write_column` 通过 `prepare_column_ivfflat`（412–437）按行身份合并旧行和最终新值，再调 `ivfflat::prepare_write`（515–579）与 `apply`（463–513）。`indexes.rs:367–410 prepare_column` 也复用该辅助函数。整表删除、TRUNCATE 需另看清理分支。
- 非空旧行必须同时有 location 和对应 entry，旧 NULL 意外带定位会报错。先移除旧定位和原桶条目，新值非空才按原质心重新分配。删除或改成 NULL 只移除。`nearest`（413–426）在无质心时返回 `EMPTY_CENTROID=1`，有质心时用从 0 开始的编号。相同编号不能单独证明是否训练。DML 检查合并行数和新键加编码值大小。写集及 `insert_entry`（306–322）拒绝重复插入，客户端重复主键还可能更早被约束拦截。
- `prepare_reshape`（650–696）加载已有质心，清条目后再分配。`cleanup_index`（698–708）删除质心和两组键，`write/execute.rs:977,1016` 的 TRUNCATE 路径保留质心。检索 `crates/`、`internal/` 和 `cmd/` 的 `train(`、`reindex`、`retrain`、IVF 任务、重建、版本、三张表名与质心写入点，生产 `train` 只见 634 行调用。`sql/dialect.rs:1051` 的 reindex 是词表项。实测 `REINDEX vi` 和 `ALTER TABLE t ALTER REINDEX vi IVFFLAT FORCE_SYNC` 均报 `1064/HY000`。未找到 DML 达量重训、漂移检测、IVF 后台调度、双版本 entry、按代质心或发布指针。

### 查询、提交与恢复

- `execute/compile/select.rs:2496,2608–2625 compile_select_input` → `execute/physical/scan.rs:308,521–537 execute` → `ivfflat.rs:1681 plan` → `1349 plan_search`。单个升序直接距离键和 LIMIT 才可能使用。force 直接回退，pre 对至多 100 个关系键可按定位取候选（1430–1454、1540–1592），大集合在选定簇内过滤。LIMIT 加 OFFSET 或 post 扩量后的候选上限 100000 与回填行数限制各自独立。
- 1593–1661 在同一事务视图按距离选 probe 个质心，无质心则只选桶 1。`scan_candidates`（952–1050）扫描选定前缀并用有限堆截断，候选按距离和行键比较（926–932）。`Search::for_each_row`（895）回到该视图读取基表，经 `emit_row_stream`（scan.rs:156）进入列批路径，完整 WHERE、排序和分页见 `compile_select_input`（2680）及 `build_output_pipeline`（1972、2356–2382）。无次排序键时 SQL 并列顺序没有固定承诺。
- `IndexChanges`（428–451）在内存描述删除、替换质心和插入。`apply` 用调用者的 WriteTransaction 同时修改 `ivfflat_centroids_v1`、`ivfflat_entries_v2`、`ivfflat_locations_v2`（14–17、254–321）。DDL 在写条目后写 CATALOG，行变更也留在同一事务。`engine/session_execute.rs:105,168–213 execute_statement` 处理语句检查点及错误，`engine/session_transaction.rs:666–793 finish_transaction` 处理提交和回滚。`engine/write_commit.rs:394–489 commit_sql_write` 无行变更走锁内原生提交，有行变更交 `storage/column_engine/mvcc.rs:347,426–450 Publisher` 同事务发布。提交结果未知须单独处理，不能按回滚重试。
- 服务 RR 在 `engine/session_transaction.rs:55–83 begin_transaction` 固定读点与写入代次，`engine/session_view.rs:98–198 with_view_epoch` 选读快照或写视图。`engine/session_execute.rs:643–690` 按 `supports_staged_dml`（session_transaction.rs:93–168）决定暂存或提升。含向量列的 INSERT、UPDATE 排除暂存，DELETE 可跳过向量列限制，但仍要求索引全为普通索引。`promote_staged_exclusive`（193–245）先取逻辑独占锁，再经 `engine/admission.rs:111–173 write_wait` 取写许可，提升时检查代次。暂存写在提交时取锁并重放（666–717）。仅凭客户端 1205 无法区分两层各自耗时。
- 成功原生回滚清除 `may_publish`（session_transaction.rs:781–789）。`engine.rs:197–225 Permit::drop` 按该标志推进写入代次并放行。`engine/lifecycle.rs:84,152 open_configured` 打开已提交状态，`ivfflat.rs:27–67 validate_version` 检查三表、质心、两表计数、entry 键值与定位一致性。没有择代步骤，也没有逐行按基表重新计算距离。旧事务靠原快照保留旧键的可见性。

### 取消

`ivfflat.rs:783–888 train` 初始化每新增一个中心前检查一次（811），随后可能遍历整个样本集及权重。最多 20 轮迭代，每轮入口检查一次（833），分配循环、求和、空簇处理与归一化中没有检查。一次间隔可达样本数 × LISTS × 维度量级。样本数等于 LISTS 时直接复制的分支也无内部检查。回填分配前每行检查（638），单次 `nearest` 内无检查。DDL 在 `write/execute.rs:636` 写入事务前再检查，`apply` 内没有检查。

`internal/gateway/server.go:317–404 watchQueryConnection/query` 收到 COM_QUIT 或读断连后取消上下文并关连接。`internal/kernel/database.go:377–383,513–563 executeResult` 重置标志并监听上下文，`crates/bridge/src/database.rs:778–785` → `engine/admission.rs:16–26 Engine::cancel` 唤醒等待者。`types.rs:741–747 check_cancel` 返回 `1317/70100 query interrupted`。`internal/gateway/server.go:268–278 protocolError` 保留原生错误码、状态与消息，返回错误包需要仍可写的连接。已提交的成功写入不会因迟到的取消自动撤销。

## 真实客户端与独立存储检查

Linux arm64 Docker，Rust 1.97.1、Go 1.25.7，release 关闭 LTO、16 个 codegen units，`mors` SHA-256 为 `d05bad36bec83c5f6be5c9dd54f823e543d193de55a563c3bac2059b87872ba2`。服务显式 REPEATABLE READ，go-mysql 连容器回环地址。仅用临时库和确定性数据。30 组正常停服、同库重启，逐组比较查询行、列名、类型、flags、字符集、长度、小数位和 SHOW INDEX。停服后另用 RocksDB 只读迭代器读取 catalog 与三张 IVF 表，核对每条 entry 的簇号及 location。30 对导出内容相同。成功状态和失败场景分开取证，未创建索引或已回滚时，普通距离查询仅作回退对照。

### 训练阈值与失败

`t(id INT PRIMARY KEY,g INT,v VECF32(1))` 及 VECF64 对照，`CREATE INDEX vi USING ivfflat ON t(v) LISTS=4`。第 i 行为 `[100 × (i mod 4)]`。两种列宽结果相同。

| 操作 | 质心和条目 | 客户端与重启 |
|---|---|---|
| 空表建索引后累计 1、3、4、9 个非空值 | 质心记录始终为 0，桶 1 分别有 1、3、4、9 对 entry 和 location | 第 9 行后另加 NULL，更新与删除回滚。批插入先新键再重复主键报 1062，未留下新行。Top-12 探测 1、2、4，文本、SQL PREPARE 和二进制预处理一致 |
| 先插入 1 个 NULL 及 3、4 个非空值 | 3 个只用桶 1，4 个直接复制为四个质心 | 达量仅在回填时生效 |
| 9999、10000、10001 个非空值，各另有 NULL | 各四个中心，最后一组第 10001 个值改成 99999，中心仍为 0、100、200、300，条目数包含离群值 | 10000 与 10001 的质心数组完全相同，重开仍相同 |
| 100000 个一维 f32 零向量 | 建索引成功，事务内查询后回滚 | 多加一个再建报 `1037/HY001`，未留下索引 |
| 4100 个 1024 维 f32 零向量 | 仅向量就超过 16 MiB，远低于行数上限 | 同报 `IVFFLAT backfill exceeds local-alpha budget`，行可读、无半成品 |

**回填上限会阻止替换已有大索引。** 先在 4 行上建四簇索引，再按每批至多 500 行追加到 100001 行，可以正常查询和重启。此时事务内 DROP 成功，随后 CREATE 报 1037。写者 SHOW INDEX 只见 PRIMARY，旧 RR 仍见 vi。显式回滚后 vi 恢复，目录、质心与 100001 对条目和定位同操作前逐字节一致。不能把单条 CREATE 的失败当作前一条 DROP 已自动撤销。

### 漂移、过滤和并列

初始 1–256 号每 64 行一簇，值依次为 0、100、200、300，g 为 id 模 2。另有 (257,0,NULL)。建四簇后查询向量 48。原始 force 与直接距离均保留。为隔离 NULL 的影响，另以 `WHERE v IS NOT NULL ORDER BY d,id LIMIT 8 BY RANK WITH OPTION 'mode=force'` 为精确参照，d 为 `l2_distance(v,'[48]')`。ANN 只按 d 排序，过滤时加 `WHERE g=1` 和 `mode=pre`。Recall@8 为两组主键交集大小除以 8。下表每格依次为 probe 1、2、4。

| 已提交状态 | Top-8 命中数 | g=1 的 Top-8 命中数 | g=1 完整返回数（LIMIT 500）/ 精确数 |
|---|---|---|---|
| 初始 | 8、8、8 | 8、8、8 | 32、64、128 / 128 |
| id 1–32 改为 51 | 0、8、8 | 0、8、8 | 16、64、128 / 128 |
| 再把 129–192 改为 52 | 0、8、8 | 0、8、8 | 16、96、128 / 128 |
| 1 改 NULL，257 改 47，新增 (258,1,47)、(259,1,49)，删除 2–9 | 3、8、8 | 2、8、8 | 18、93、125 / 125 |
| 再改 id 小于 100 的向量为 48，删 258、插 260 后回滚，重启 | 3、8、8 | 2、8、8 | 18、93、125 / 125 |

查询点 48 更靠近质心 0，值 51 却归入质心 100。单探测漏掉距离为 3 的最近邻。两次移动后桶 200 变空，质心数组仍相同。按合成输入独立计算向量多重集与最近质心，逐阶段核对落盘值、定位和全探测回表的非空行及距离，未发现旧条目残留。此次下降符合有限探测的近似边界。两簇找齐 Top-8 时仍可能漏掉大量过滤行。

初始 force 把 NULL 的 257 排在首位，直接探测不含 NULL。最后一轮 NULL 换为 1，257、258 同值，259 与它们等距。全簇返回三个不同身份。初始精确次排序键给出 1–8，ANN 实见 2–8、1，集合相同。Top-8 对照还核对了三种客户端入口。不能据此推断其他数据的全召回、相同并列次序、post 过滤或长期漂移效果。

### 训练中断

`random.Random(11)` 生成 12000 个 64 维 f32 向量，每维为 0–99 的整数，LISTS=1024。未取消对照建索引 3965.30 ms，重开有 1024 个质心、12000 对条目。另三次使用仅限该冻结程序的外部采样器，约每 4 ms 采样。反汇编中初始化和迭代分别在 `0x87a598`、`0x87a8e4` 调用距离函数。以程序计数器落在 `[0xc06090,0xc06d54)` 且返回地址为 `0x87a8e8` 识别分配内循环。采到后客户端发送 COM_QUIT，每次前后均在同一线程采到该循环。

| 从发送开始计时，毫秒 | 1 | 2 | 3 |
|---|---:|---:|---:|
| 原客户端收到 EOF | 0.153 | 0.141 | 0.120 |
| 最后一次采到分配循环 | 242.30 | 238.17 | 233.34 |
| 竞争会话旧 RR 写失败后重开事务，INSERT 完成 | 247.65 | 243.67 | 240.69 |

客户端报 `io.ReadFull(header) failed. err EOF: connection was bad`，无服务端错误包或 SQLSTATE，同连接 SELECT 也失败。`KILL QUERY 99999999` 报 `1235/0A000 SQL statement is not implemented`。第二会话首次写报 `1235/0A000 native write requires a current REPEATABLE READ snapshot`，回滚重开后写入并回滚。三次停服及重开均为 12000 行，目录无 vi、三张 IVF 表无记录，精确对照与直接距离回退结果一致。最后采样是仍在计算的时间下界，重试完成还包括快照刷新和协议耗时。采样有扰动，不能给出内核接收标志的精确时点或最坏时延。

另用 `internal/kernel.Session.Execute` 重放同一数据，开始 400 ms 后取消 Go 上下文。三次分别耗时 160.63、164.03、169.54 ms 返回 `1317/70100 query interrupted`。原内核会话每次能读 12000 行、写入后读 12001 行并回滚，重开仍为 12000 行。此组没有线程采样，不能等同于网络会话复用。

### 并发发布

[原 D-11 探针](../mo-regression.md#2026-12-25-d-11-ivfflat-排序回退)验证不同主键 INSERT 超时重试及 SLEEP 查询断连清理。本轮同上四簇夹具，A 在显式事务完成语句但暂不提交，B 的锁等待设为 1 秒。另有先建立的 RR 读者及新语句观察者。B 分别尝试插 258、更新 100、删除 201，每次超时都回滚。12 次 `1205/HY000 Lock wait timeout exceeded; try restarting transaction` 用时 1000.64–1003.16 ms。

| A 持有写许可时 | B 的 INSERT、UPDATE | B 的 DELETE | 释放后 |
|---|---|---|---|
| 首次 CREATE，分别回滚、提交 | 语句超时 | 旧目录无 IVF，暂存成功，自读缺 201，观察者仍有 201。COMMIT 超时 | 重开 B，三条语句成功后回滚。A 回滚无索引，提交有 256 对条目 |
| 已有索引，A 更新 1–32 并删 40 | 语句超时 | 语句超时 | A 提交，B 重试后回滚，255 对条目 |
| 同一事务 DROP vi 再 CREATE vi | 语句超时 | 语句超时 | A 提交，B 重开重试并提交，255 对条目。重启只见新索引 105，旧索引 102 的键已清 |

另一次只做 1–32 的移动，A 在同一事务内替换索引。probe 1、LIMIT 80 时，A 自读首行距离从 48 变为 3。旧 RR 在 A 提交后仍读到距离 48，新读者和重启读到 3。A 回滚时目录和三表导出与替换前相同。同场 B 发起 UPDATE 后约 150 ms 结束 A。A 回滚时 B 等待 156.91 ms 后成功，A 提交时 B 在 156.33 ms 后报旧快照 1235，重开重试成功。读验证了旧候选行为，未对活跃快照做物理抓取。上述交错覆盖持锁待提交期，未证明训练同时接受并行写入、在线追平或无锁发布。

## 本机源码对照

只核对下列版本的实现，未运行上游服务或移植代码。

| 问题 | MatrixOne `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`（路径从 pkg 起） | DuckDB `c3bea7d613bd28a9ef7408b12d55e2134ba2e83a`（路径从 src 起） |
|---|---|---|
| 样本与失败 | `sql/compile/ddl_index_algo.go:318–364` 非空数不足时写 1 号 NULL 中心。`sql/colexec/table_function/ivf_create.go:258–299` 在有数据时取 LISTS×50 与训练比例乘行数的较小值，再将样本上限提高到至少 10000，按比例 SAMPLE 非空列再 LIMIT。与本树取扫描前缀不同 | `execution/operator/schema/physical_create_index.cpp:88–164 Sink/Combine/Finalize` 汇总索引构建状态，先 finalize、验证，再检查表冲突和重名。普通索引没有 IVF 样本契约 |
| 事务与失败回退 | `sql/compile/ddl.go:2380–2451` 建隐藏表、填 meta 和中心，同步或 forceSync 时写 entries，再清旧版本及登记任务。`ddl_index_algo.go:286–316` 递增 version。`compile.go:5536–5585` 内部 SQL 沿用事务和语句，错误上抛。不能仅凭先改 meta 推断已独立发布或证明异步失败无残留 | `physical_create_index.cpp:165–199` 在当前事务登记目录并 FinishIndexBuild。`transaction/duck_transaction_manager.cpp:419–677` 管提交、失败回滚和延后清理。Finalize 成功还需事务提交 |
| 读点与写入 | `sql/plan/build_vector_index_util.go:57–100,179–199` 连接当前版本并投影版本键。`apply_indices_ivfflat.go:189–311` 选探测数。`sql/colexec/table_function/ivf_search.go:193–198,242` 按版本取缓存，`vectorindex/ivfflat/sql.go:27–50` 取 version，`search.go:60–79,238–335` 按版本取中心及条目。不能推出并行写者如何追平 | `storage/data_table.cpp:380–490 CreateIndexScan/AddBuildingIndex/FinishIndexBuild` 支持增量的索引固定构建读点，锁外合并变化，提交锁与表锁内收尾。追不上时有轮数限制并报冲突。无增量能力时锁内添加。不能据此证明 IVF 重训能复用旧簇的增量 |
| 取消与释放 | `ivf_create.go:72–115,294–299` 向 Cluster 传上下文，defer 关闭训练器和结果。`vectorindex/idxcron/executor.go:112–183,385–519,534–574` 检查任务取消、表身份、auto_update、时间及数据量等条件，执行 `ALTER TABLE … ALTER REINDEX … IVFFLAT FORCE_SYNC`，记录状态。未证明内循环响应时间 | `storage/data_table.cpp:480–490` 合并轮间检查中断。`parallel/executor.cpp:316–357,647–655` 中断流水线、标记取消、排空任务再释放依赖。`parallel/task_scheduler.cpp:39–51` 关闭线程池和分配器调度。任务生命周期可借鉴，未验证在线 IVF |

## 选择与后续门槛

| 维度 | ① 保留显式 CREATE | ② DML 达量同步重训 | ③ 显式重建，临时版本提交时切换 |
|---|---|---|---|
| 可见性、旧快照 | 当前事务自读，RR 继续读旧键，新读者在提交后切换 | 要计入本语句增删和未提交行，只能整组替换，旧快照沿用原读点 | 构建态不可见，提交时同时切目录和索引，旧快照必须可定位旧代 |
| 失败、回滚 | 建索引失败中止。手工 DROP 后若 CREATE 失败须整体回滚 | 训练失败会使原本可成功的 DML 失败，须回退行与全部索引 | 取消、追平失败保留旧代，丢弃临时结果，提交未知先查证 |
| 持久状态、重启 | 复用格式 91、现有索引身份分配机制与恢复校验 | 每次扫描可免计数状态，持久阈值计数则需另审。重启只能见整组 | 同事务临时构建可沿用现有恢复。跨事务在线构建需代号、已发布指向、构建读点、变化进度及回收规则，重启只能认已发布代 |
| 写入阻塞 | 显式承担排他写等待 | 跨阈值的普通写者承担全表扫描和训练，漂移未必再跨阈值 | 单事务构建仍阻塞。放开写者需捕获增删改、按新质心重放并在提交前校验 |
| 内存、取消 | 当前回填计数有限，轮内取消慢 | DML 写集与训练工作区重叠，取消需恢复语句检查点 | 新旧条目和增量并存，需 Budget、限额退出、取消追平及安全回收 |
| API、复杂度 | 无新语法，最低。替换需要 DDL 权限并更换身份 | 语法不变，改变日常写入失败面和时延，中高 | 新入口涉及语法、授权、并发和恢复，最高。现有回填会拒绝相同前缀 |

**下一刀只处理取消。** 在 `ivfflat.rs` 内沿现有 AtomicBool 按有界距离计算量检查初始化、分配和回填最近中心搜索，保留计算顺序与精度。先用测试专用同步点在首次分配内循环、一次检查之后挂起，发取消再放行，用剩余距离计算次数作确定性反例，另测真实客户端耗时与无取消开销。检查小预算失败、同会话复用、写许可与资源释放、故障及重启，确保未取消时质心、条目、查询和错误不变。复用现有事务、IndexChanges 和 Budget 计费机制，单独核算工作内存缺口。不能把取消成功扩大到已进入提交的写入。

只估取消这一项，生产逻辑预计涉及 `ivfflat.rs` 1 个文件，新增约 15–40 行、删除 0–10 行。测试预计涉及该文件的测试模块和 `write_tests.rs` 共 1–2 个文件，新增约 60–140 行、删除 0–10 行。实际增量取决于同步点能否复用现有夹具。主要风险是热循环开销和迟到取消误报，需用相同数据对照测试。

若必须保持索引身份，先评估在同一独占事务内构造私有变更，完整校验后一次 apply，尤其要清除从有质心变为样本不足时的旧值。只有出现可度量的持续写入要求，再讨论跨事务版本和增量追平。双版本需让质心、entry 和 location 的身份同时区分代次，明确发布、故障重放和最老快照退出后的回收。涉及持久状态或发布协议时须先另行授权和设计，覆盖切换前后强杀、并发删除、旧快照、预算及恢复测试。切换前放弃新代，切换后不能直接回指已缺更新的旧代。本轮无需格式、迁移、ABI 或提交协议变更。

## 复验索引

证据保存在本地工作树 `target/d11a-ivfflat-gap-audit/`。`start.log` 内含开工命令与退出码，构建和门禁分别保存 `.log` 与 `.exit`。Docker 内执行 `cargo test --locked -p mors-kernel ivfflat`，库 6 通过、子进程夹具 1 忽略，集成 20 通过。`write_tests.rs:1541–1750` 的父测试覆盖 backfill、insert 和 drop 的注错与强杀，`tests/integration/ivfflat.rs:474–704,861–961` 覆盖可见性、重开、元数据损坏及 reshape，`ivfflat.rs:1703` 计数验证选簇扫描。没有在线版本切换故障测试。

- `boundary`、`limits`、`overcap`、`drift2`、`race1`、`replace2`、`interrupt2` 分别保存各轮驱动、环境、原始 SQL 与响应（`*.jsonl`）、进程状态、服务日志、只读导出（`*.kv`）和摘要（`*.physical`）。`native.log` 单列内核会话。`train.asm`、`sample.c`、`sampling.log` 和 `interrupt2/cancel*.pc` 支持复核命中位置，地址仅适用于冻结二进制。
- 在该工作树用 Python 3.11+ 运行 `python3 target/d11a-ivfflat-gap-audit/verify.py` 检查有效批次、摘要、漂移与取消证据。`verify.log` 记录复算结果。复跑使用本地 `run` 包装器，在 Docker 内设置 `PYTHONPATH="$PWD/scripts"` 后进入证据目录，执行 `python3 audit.py 新目录名 boundaries limits failed drift race replacement cancel`。取消采样依赖该目录的冻结程序与辅助工具。重编必须重新核对指令地址，耗时不可作为固定断言。
- 保留早期非零记录。`motion` 错把首次 CREATE 时的 DELETE 当作语句超时，`interrupt` 漏计竞争会话的旧快照错误，`replace` 漏分成功回滚与提交。`verify-first.log` 的独立数据模型误将原本 g=0 的 257 计入奇数过滤组。修正探针及模型后分别复跑，未修改被测程序或 D-11 历史证据。

## D-11b　限制训练和最近质心搜索的取消等待（2026-12-25）

本节更新上文的取消结论，D-11a 数据保留作历史对照。基线为 `3fa17947`。只在构造写集前后和计算过程中读取原会话的取消标志，沿用 `check_cancel`。未改 apply、提交、存储或 ABI。仍只在显式建索引回填时训练，未覆盖自动重训、在线重建和并行写入。

### 工作量边界

参考 DuckDB `c3bea7d613b` 的 [PipelineExecutor](https://github.com/duckdb/duckdb/blob/c3bea7d613b/src/parallel/pipeline_executor.cpp) 在处理批次时调用 FastInterruptCheck。IVF 每行的质心数量可变，单靠逐行检查会漏掉长扫描。这里用现有位置计数，从 0 起每 64 项检查一次，避免每次距离计算都读原子标志。

- kmeans++ 更新距离、抽样累减、等量样本复制、累加区初始化、空簇填充与中心更新分别以样本或质心计数。一次中心更新含该中心的归一化。每个样本分配及每次 nearest 都重新计数，最多连续计算 64 个距离。一次距离仍处理完整向量。
- 跨样本还可能完成一次逐维求和。回填、DML 和表重排逐行检查，最近中心搜索后还可能编码并插入一条记录。回填返回写集前再检查。固定长度数组分配、释放、存储访问、等待写许可和提交时间不在距离次数上界内。
- 单测在首项完成时置位。修前初始化仍算完 130 项。修后初始化、分配、复制和 nearest 都在第 64 项后返回 `1317/70100 query interrupted`。服务会话测试核对事务结束、工作区和锁计费归零、其他会话写入与回滚、迟到取消后重启读回及重新建索引。训练局部向量仍未全额计入 Budget。

### 两类取消入口

复用 D-11a 的 12000 行、64 维、LISTS=1024 数据，Linux arm64，REPEATABLE READ。约每 4 ms 采样，确认进入分配后让另一个事务先发 INSERT，再发 COM_QUIT。修前、修后分配距离调用的返回地址分别为 `0x87a8e8`、`0x871ffc`，与对应程序的距离函数地址范围一起判定。以下单位为毫秒，零点是发送 COM_QUIT。

| 观测 | 修前 3 次 | 修后 3 次 |
|---|---|---|
| 原连接 EOF | 0.100 / 0.108 / 0.124 | 0.109 / 0.138 / 0.092 |
| 最后采到分配 | 221.005 / 217.176 / 222.771 | −3.528 / −0.031 / 0.019 |
| 竞争写者旧快照返回 1235/0A000 | 223.680 / 221.679 / 228.143 | 1.205 / 1.309 / 1.300 |
| 回滚重开后 INSERT 成功 | 226.166 / 224.574 / 230.987 | 3.710 / 3.658 / 3.933 |

负数表示最后一次采样早于请求。训练停止介于最后一次命中与竞争写者取得许可并返回旧快照错误之间。协议未提供服务端接收时刻，不能据此给出精确接收延迟或最坏毫秒数。原连接无错误包且不能复用。每次回滚、停服和重开均读到 12000 行，无 vi 目录项、质心、entry 或 location。

内核会话单独在开始约 400 ms 时取消上下文。从请求到返回 1317/70100 的耗时，修前为 163.352 / 186.772 / 186.693 ms，修后为 1.138 / 1.181 / 1.189 ms。每次同一会话可查询、写入并回滚。另在成功写入后才取消上下文，重启仍有 12001 行。

### 成功路径和复核

同一容器和客户端，固定随机种子 11，分别冻结 release 二进制 `d4f58b01`、`b8364e29`。每版预热 3 次，再取 10 次。客户端计 CREATE INDEX 全程，CPU 取服务进程 /proc 统计差值。建索引耗时中位数从 4011.55 ms 变为 3983.14 ms（-0.71%），服务进程 CPU 时间中位数从 4.100 s 变为 4.070 s（-0.73%）。一次顺序对照包含回填、提交和系统噪声，不能分离单次检查成本或外推到其他维度。结果与字段、1024 个质心、12000 条 entry 和同数 location 的哈希一致。每版另对前三次成功结果做同库重启检查。首次整份导出比较发现两次独立建表的 catalog.created_time 不同。逐项核对 32 组导出，只有该时间戳不同，三张 IVF 表按字节一致。同库重启前后也核对时间戳。

VECF32 和 VECF64 各验证单样本、4 行复制和 256 行四簇，普通查询、SQL PREPARE 后 EXECUTE 和二进制预处理的距离查询结果及字段一致。100001 行或超过 16 MiB 仍报 1037/HY001。未改变 MO 匹配统计。

本地证据在 `target/d11b-ivfflat-cancel/`。用 Python 3.11+ 运行 `python3 target/d11b-ivfflat-cancel/verify.py` 复核。before、after 下的 bench.jsonl 保存全部样本和哈希，cancel*.timing、*.pc、*.jsonl、*.kv 和 *.physical 保存时刻、采样、协议记录与物理导出。两份反汇编和 native-*.out 可核对地址与内核响应。

## D-11c　显式回填的事务工作区

沿用服务事务的 Workspace。写许可从逻辑锁持有者取得同一 TxnBudget，原生事务接收零字节 Charge，暂存事务提升后由同预算的回放 reservation 接替。锁仍单独计费。参考 DuckDB 的 [ReserveMemory 与 FreeReservedMemory](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/storage/standard_buffer_manager.cpp)，这里没有驱逐或溢写，超限沿用 1037/HY001。建索引和 clone_column_data 共用 prepare_backfill，普通 DML 和 reshape 不训练。原生写入不经过 SqlWrites 的 overlay，不能把暂存 INSERT 的 selected_charge 当作 DDL 计费。

### 计费和释放边界

- MAX_SCAN 仍按行键长度和原宽向量累计 16 MiB，最多 100000 个非 NULL 向量。事务 32 MiB 和实例 128 MiB 是同时存活的工作区上限，与这两个输入条件分别生效。工作区可能先耗尽。
- rows 与 samples 的外层按 reserve_vec 计新旧容量重叠，内层计键容量和两份 f64 数组。固定维度 d，样本数 n，簇数 k。质心计 k 个 Vec 及 8kd 字节。等量复制不收迭代费。初始化的 8n 字节 distances 在 assignments 前释放。分配与计数为 n+k 个 usize，双累加矩阵为 2k 个 Vec 和 12kd 字节，只收同时存活的一轮。
- 训练后释放样本，逐行编码后释放行键和展开向量。写集计 IndexChanges 槽、表名、定位键容量、列表键长度、u64 定位值和 8 字节簇号加 4d 或 8d 字节编码。映射每项沿用 SqlWrites 的 128 字节估值。质心 JSON 和 INSERT 行共用按容量增长的编码器，编码完成后释放浮点质心。Changes 持有其余预约至 apply 结束，失败或取消也由 Drop 归还。暂存行和回放的独立预约仍按原生命周期处理。
- 未精算树节点、分配器取整、索引元数据克隆、扫描解码和格式化瞬时副本、目录序列化、原生事务及 RocksDB 内部缓存。普通 DML 与 reshape 复用质心，临时映射仍未完整计费。没有新增持久化、自动重训、在线重建、并行写入或 HNSW。

### 验证

以 35aad72b 为基线。Linux arm64，Rust 1.97.1、Go 1.25.7，release 关闭 LTO，16 个 codegen units。工作区从独立内核测试读取，客户端计时使用无观测代码的服务。服务端 REPEATABLE READ，数据种子 11。工作树下的 `target/d11c-ivfflat-budget/` 保留 SQL、环境、各命令输出、退出码及物理导出。

- 256 行四簇只剩 8192 字节时，基线继续成功且增量峰值为零，修后两种列宽均报非致命 1037/HY001。按实测峰值少一字节重试也失败，原会话可查询及写入。检查回滚、重启、目录和三表。相同键的 F64 比 F32 多 1024 字节。130 行 129 簇在分配阶段峰值 39485 字节，留 39484 字节失败。
- 初始化、分配、等量复制、最近质心扫描和写完第一条内存 entry 后取消均报 1317/70100。apply 前、条目写完及目录写完注入故障，按既有致命错误语义结束。检查原事务和实例工作区及锁释放，再重开核对。显式事务成功后仍持锁至提交或回滚。
- 并发测试使用 READ COMMITTED。以不受竞争的建索引峰值作为实例上限。等待 INSERT 的会话保留 63 字节保存点，建索引报 1037，释放后单独重试成功。1394 字节下 INSERT 单跑也失败，75981 字节下 INSERT 单跑和等待结束后均成功。未绕过独占写许可。

### 正确性和开销

客户端对照用 release 二进制 `e4ce1a30` 和 `92a04927`。两种宽度均覆盖空表建索引后写入、NULL、单样本、四行直接复制、256 行四簇和采样边界。普通查询、SQL PREPARE 后 EXECUTE、二进制预处理的距离查询核对行与字段。41 对 SQL 记录和独立 RocksDB 导出一致。独立建库比较只去掉目录创建时间，同库重开比较完整字节。

12000 行、64 维 F32、LISTS=1024，修前后质心、entries、locations 与查询结果哈希一致。修前回填的工作区峰值增量为零，修后为 15244639 字节，返回后实际使用归零。各预热 3 次再取 10 次，耗时中位数从 4161.83 ms 变为 4212.19 ms（+1.21%），服务进程 CPU 时间中位数从 4.290 s 变为 4.335 s（+1.05%）。新增容量检查和原子记账，整条 CREATE 的 CPU 差值还包括训练、编码、提交和运行噪声，不能单独归因于计费。原始样本见 `cleanbase/bench.jsonl` 和 `after/bench.jsonl`。首轮 before 与编译重叠，只用来核对正确性。

**错误先后有变化。** 4100 行 1024 维 F32 在扫描完成前，两份展开数组就可能耗尽事务工作区。原脚本 `limits1` 检查旧消息失败（退出 1），实际仍为 1037/HY001，消息由 `IVFFLAT backfill exceeds local-alpha budget` 变为 `SQL transaction workspace limit exceeded`。未修改原断言。独立复验同一数据，失败后原会话读写正常，回滚重开有 4100 行，目录和三表无半成品。另用 12000 个 800 字符主键、单维 F32，修前后都触发原 16 MiB 扫描错误。10 万行单维 F32 建索引后回滚成功，加一行仍触发原行数限制。并发替换、旧 RR 读取与重启记录见 `extra/`。
