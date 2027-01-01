# Changelog

### 2027-01-01 — REPEAT 与 INSTR 共用列槽和精确字面量绑定

- REPEAT 与 INSTR 在至少一个实参为直接列槽时可绑定精确字面量，直接借用选中行的文本字节。保留计数转换的执行时点、NULL、越界及复合参数的标量求值。[ADR 0119](docs/adr/0119-string-expansion.md#repeat-与-instr-共用实参绑定)
- 定向自测对照三种 MySQL 入口、列定义、执行路径、选行和资源释放。兼容依据限于固定 MO 源码与适用原例。

### 2027-01-01 — 字符串搜索函数保留 NULL 后的参数求值

- 列批路径中的 REPLACE、STARTSWITH、ENDSWITH 和 STRCMP 按顺序求值选中行的参数，在处理 NULL 前保留后续参数的执行错误和易变函数调用。[ADR 0119](docs/adr/0119-string-expansion.md#字符串搜索函数的-null-参数)
- 定向自测涵盖普通查询、SQL PREPARE、二进制预处理及选行保护。MO 依据为固定源码和相关原例。

### 2027-01-01 — 文本列 INSTR 的字面量搜索词走列批求值

- 文本列的字符串与 NULL 搜索词绑定为常量，执行时借用字节并复用原有 INSTR 搜索。保留 BIGINT 结果、Unicode 字符位置和执行期映射错误。复合参数继续沿用原标量路径。[ADR 0119](docs/adr/0119-string-expansion.md#双文本列-instr)
- 定向验证覆盖执行计数、三种 MySQL 入口、短路、JOIN 重复行及资源释放。MO 与 DuckDB 对照限于固定源码和已有 MO 原例。

### 2027-01-01 — 会话退出时清理未消费的结果续批

- Go 会话统一管理列批与 JSON 结果的取消观察器和续批清理。消费回调发生 panic 时也会释放 Rust 待取结果，并继续传播原 panic。[ADR 0223](docs/adr/0223-result-continuation.md#go-会话清理)
- 定向对照覆盖普通查询、SQL PREPARE 和二进制预处理的结果、列定义与错误阶段，并验证两类续批的取消、预算及连接复用。
- Rust 原生数据库测试共用待取额度测试锁。大结果用例检查续批占用额度、取完归零，保留超限和并发关闭断言。

### 2027-01-01 — LOCAL INFILE 输入流随语句释放

- 客户端 reader 由当前语句持有，绑定 LOCAL 文本源时移入命令。绑定前发生栈展开时，reader 随语句释放。原生入口为命名 EXECUTE 显式提供的流仍可交给保存的 LOAD。[ADR 0177](docs/adr/0177-local-infile-stream.md#输入流的语句所有权)
- 定向验证覆盖绑定前的析构、取消和命名执行，以及真实 MySQL 协议的事务读回、失败回滚、上传中断和预处理阶段。对照限于 mors 两版与固定 MO 源码。

### 2027-01-01 — 双文本列 INSTR 走列批求值

- 双文本列投影及受测比较谓词直接读取绑定列槽，与逐行路径共用字符串搜索。保留 Unicode 字符位置、NULL 和执行期的 4 MiB 映射错误。字面量和复合参数继续经标量入口。[ADR 0119](docs/adr/0119-string-expansion.md#双文本列-instr)
- 定向对照三种 MySQL 入口的结果、列定义和错误阶段，并检查过滤、JOIN、窗口、短路及失败写入回滚。固定 MO 源码与原例用于设计对照。

### 2027-01-01 — 复用 FLOAT 和 DOUBLE 结果行编码

- 列批和 JSON 后备在网关共用 MySQL 浮点字段编码，复用文本精度和二进制宽度规则。各入口继续校验其原生输入。
- 定向验证覆盖普通查询、SQL PREPARE 和二进制预处理执行，比较两版的列定义、NULL、行包、JSON 续批及超限错误阶段。

### 2027-01-01 — 集中管理会话 SELECT 授权缓存

- 单来源 SELECT 通过授权缓存模块检查系统表可见性、判断缓存命中并在授权成功后登记。会话设置和条目清理由同一模块负责。见 [ADR 0045](docs/adr/0045-privilege-cache.md#会话缓存的职责)。
- 定向验证覆盖准备期绕过、重复查询命中、事务和并发写期间绕过、撤权及拒绝后的条目状态。

### 2027-01-01 — 统一有符号 BIGINT 的 ABS 溢出诊断

- 列批与逐行求值共用已转换整数的溢出检查。对 `-9223372036854775808` 统一返回 `1690/22003`，此前逐行路径返回 `1690/22001`。列批仍在定长循环内读写整数。[ADR 0119](docs/adr/0119-string-expansion.md#abs-精确数值与比较distinct-共同依赖2026-11-14)
- mors 定向自测覆盖三种 SQL 入口的结果、元数据和错误阶段，以及执行命中和失败写入的回滚。
- 固定镜像中的 MatrixOne 版本输出为 `8.0.30-MatrixOne-v4.2.9`。MySQL CLI 实测 BIGINT 列投影、文本列投影和 BIGINT 谓词中的 ABS 对最小值均返回 `1690/22003`。MO 的 SQL PREPARE、二进制预处理及写入行为未验证。

### 2027-01-01 — 复用 DATE、DATETIME 和 TIMESTAMP 行编码

- JSON 后备与列批共用原生日历值校验和 MySQL 行编码。JSON 后备校验后将字段直接追加到行，保留非法日历值与精度不符的错误分类。
- 定向验证通过普通查询、SQL PREPARE 和二进制预处理执行比较值、列定义、NULL、行包及 JSON 续批。

### 2027-01-01 — 用户变量赋值只暂存本语句的变更

- `SET @变量` 在语句内暂存赋值，按覆盖后的会话变量检查预算，通过后写回。直接复制、表达式和子查询按赋值顺序读取暂存值，语句失败时丢弃暂存，避免复制无关变量的载荷。见[语句暂存决策](docs/adr/0224-session-statement-stages.md#用户变量赋值的语句暂存)。
- 定向验收覆盖不同载荷大小的分配次数、变量条数和字节预算，以及普通查询、SQL PREPARE 和二进制预处理读取的值、元数据和错误。

### 2027-01-01 — 文本列与整数列 REPEAT 复用绑定表达式

- `REPEAT(文本列, 整数列)` 直接读取列批槽位，复用原有字节上限、NULL 和无符号范围检查。字面量、复合参数及其他类型继续由标量求值处理。
- 定向自测对照执行计数，并用真实 MySQL 客户端比较普通查询、SQL PREPARE 和二进制预处理的结果、列定义、错误及 INSERT SELECT 的回滚。

### 2027-01-01 — 复用 TIME 结果行编码

- JSON 后备结果通过现有 TIME 校验后，复用列批的 MySQL 编码，直接向结果行追加字段，减少临时字段分配。
- 定向测试覆盖普通查询、SQL PREPARE 和二进制预处理执行，核对列批和 JSON 后备的字段定义、NULL、时间精度与错误路径。

### 2027-01-01 — 复用会话内的预处理模板

- 命名和二进制预处理在执行时复用源 SQL 与准备库，避免为每次执行复制整段模板。两种入口共用准备库的进入和恢复，执行时继续按当前事务视图绑定和验证权限。
- 定向验证覆盖模板分配、切库后的执行及失败恢复。选库与绑定契约见 [ADR 0226](docs/adr/0226-binary-prepared-session-context.md#执行时借用模板)。

### 2027-01-01 — 整数列 SPACE 复用绑定表达式

- `SPACE(整数列)` 直接读取列批中的绑定槽位，复用标量实现的 NULL、负数及 8000 上限规则。运行时可能出错，继续受现有谓词移动检查约束。
- 定向自测对照投影、过滤、派生表、连接及 CASE 的执行计数。真实 MySQL 客户端核对普通查询、SQL PREPARE 和二进制预处理的结果、列定义及错误时点。参见 [ADR 0193](docs/adr/0193-unify-vector-executor-p1.md#整数列-space)。

### 2027-01-01 — 减少暂存事务重放的行解码

- REPEATABLE READ 重放复核唯一二级索引时，按索引列解码暂存行，跳过非索引列的值构造。投影内存通过事务预算预留，额度不足时完整解码。
- 合成的 1,024 行、每行含 1 KiB 非索引 VARBINARY 的事务，复核解码中位数从 5.65 ms 降至 4.32 ms，真实客户端提交中位数从 32.25 ms 降至 31.46 ms。三种 SQL 入口核对写入、读回和失败回滚。TEXT 用例的提交耗时随轮次波动。
- 补充定向回归，覆盖基础重放恰好用完事务或实例预算、索引覆盖全部列时的完整解码，以及提交、唯一键冲突和取消后的预算回收。

### 2027-01-01 — 修复括号集合查询的 IN 解析

- `IN` 子查询以括号查询作为左分支时，`INTERSECT`、`EXCEPT` 和 `MINUS` 进入现有集合执行路径。解析器要求集合查询完整占据 `IN` 的右侧，拒绝集合查询后混入列表项。
- 真实 MySQL 客户端覆盖普通查询、SQL PREPARE 和二进制预处理，核对结果、列定义、参数和准备期错误。同一夹具复验固定 MO 的三条相邻 UNION 原例。见[受测范围](docs/compatibility.md#parenthesized-in-sets)。

### 2027-01-01 — 记录 E-14.13 实施取消

- 更新[阶段接续](docs/roadmap.md#阶段接续)，移除 E-14.13 的优先续办安排。候选未合入，独立验收失败记录及证据保留。重启后租约丢失仍待核查，下一项按用户授权选定。
- 本次仅更新文档，核对本地链接、历史证据与差异格式。

### 2027-01-01 — 减少 JSON 结果的文本行编码分配

- MySQL 网关在 JSON 结果的行包中直接追加文本长度和字节。合成宽文本查询的三入口核对了字段、NULL、执行期超限及连接复用。受测 300 行仍分为 3 个原生 JSON 帧，真实客户端每次查询的 Go 累计分配从约 236.6 MB 降至 197.3 MB。[ADR 0223](docs/adr/0223-result-continuation.md#json-文本行编码)

### 2027-01-01 — 断连时统一原生事务回滚

- 原生写事务在断连与显式回滚时共用中止路径。确认未发布的事务中止后归还写许可，避免另一个已经打开的 RR 快照被误拒绝提升。
- 增加真实 MySQL 客户端回归，对照普通查询、SQL PREPARE 和二进制预处理在断连、回滚和真实提交后的执行结果。范围限于受测的原生提升路径。详见 [ADR 0224](docs/adr/0224-session-statement-stages.md#原生写事务的回滚与写许可)。
- 增加测试专用的原生中止错误注入，分别覆盖显式回滚和连接析构。核对写世代、许可和逻辑锁释放、旧快照拒绝提升及后续会话可用性。

### 2027-01-01 — IF 直接选择整数列

- 三个参数都直接取有符号整数列、且两个结果列无需转换的 `IF` 投影迁入列批执行。NULL 条件取假值列，并保留选中值及结果类型。需要求值或转换的参数继续走原路径。详见 [ADR 0102](docs/adr/0102-conditional-expressions.md#if-直接选择整数列)。
- Linux 定向自测确认该投影的标量后备次数从 2 和 4 降为 0。普通查询、SQL PREPARE 与二进制预处理的受测行值、列定义和错误时点与基线一致。详见[自测范围](docs/compatibility.md#if-columns-53e5d693)。

### 2027-01-01 — 统一窗口 SUM 的数值累加与溢出规则

- 窗口 `SUM` 复用普通聚合的数值累加器。有符号和无符号整数溢出、浮点和超出有限范围时均返回 `1264/22003`，避免浮点溢出静默返回零。DECIMAL 越界保留 `20301/HY000`。
- 普通查询、SQL PREPARE 和二进制预处理均验证了溢出、结果类型与出错后的连接复用。窗口 `SUM(BOOL)` 仍返回 BIGINT，普通聚合仍拒绝 BOOL。详见[验收范围](docs/compatibility.md#sum-checks-31a41dd6)。

### 2027-01-01 — 修正临时表与保存点生命周期

- 修复最后一张临时表自动提交 DROP 后，空临时工作区仍阻断后续纯持久事务 `SAVEPOINT` 的问题。保存点准入现在检查实际临时表和显式事务内未决临时修改，保留活表、临时 DROP 回滚恢复、待删库和保存点先建临时表的保护。
- 增加临时表生命周期与两类事务控制准备拒绝回归。Linux 容器内定向集成测试通过，持久表格式和内容路径未改动。详见 [ADR 0228](docs/adr/0228-temporary-savepoint-lifecycle.md)。
- 保存点准入前复用 `invalidate_temporary` 刷新跨连接删库版本，避免另一连接删库后同连接不先查询仍以过期临时表拒绝 `SAVEPOINT`。覆盖回滚后再次保存点和部分临时库失效仍有其他活表的保护。

### 2027-01-01 — 多窗口 FIRST_VALUE 延迟首值求值

- 修复多窗口执行器在构造排序项时提前计算 `FIRST_VALUE` 实参的问题。现在与单窗口路径一致，只在每个已排序分区的首行计算一次并复用，NULL 首值仍保持 NULL，首行本身的错误仍返回原错误码和 SQLSTATE。
- 增加 BIGINT 最小值、NULL 分区、并列排序、复合分区、空输入、实际求值次数和预算释放回归。普通查询、SQL PREPARE/EXECUTE 与二进制预处理均验证多窗口结果及列类型。

### 2027-01-01 — 统一预处理的选库与删库准入

- SQL PREPARE 与二进制预处理统一拒绝 `USE` 和 `DROP DATABASE`，准备失败不会登记句柄、改变 `DATABASE()` 或删除目录对象。普通 `USE` 和 `DROP DATABASE` 继续按原执行路径生效。
- 真实 MySQL 客户端回归覆盖准备期 `1235/0A000`、同名表读回、删库后的目录状态和失败后同连接复用。详见 [ADR 0226](docs/adr/0226-binary-prepared-session-context.md) 与本单证据目录。

### 2026-12-31 — 二进制预处理选库、比较语义和结果传输

- 修复切库后执行二进制预处理语句可能读写同名表的问题。Rust 会话按句柄保存准备库和 SQL，每次执行都重新检查权限、对象与事务可见性。[ADR 0226](docs/adr/0226-binary-prepared-session-context.md)
- 主键和二级索引共用等值候选判断。整数键与精确整值字面量比较时可保留点锁。JOIN 分类与优化复用绑定后的安全判断，避免在未匹配行提前转换文本。
- Go 完整物化、网关缓冲结果和多帧 JSON 暂存分别限额。固定宽度列按批建立偏移表。多列向量按格式化长度估算展开空间。[ADR 0227](docs/adr/0227-bound-semantics-and-gateway-result-budget.md)
- [定向独立验收](docs/compatibility.md#arch-semantics-9c06078c)覆盖三种 SQL 入口、锁定读、跨帧结果和取消回收。六份固定原例保留 37 条已有差异，未限定进程常驻内存峰值。

### 2026-12-31 — 结果续批、会话语句阶段与谓词求值

- 原生行结果和 adaptive typed 前缀恢复使用同一待取配额。JSON 首帧前预检帧大小，Fetch 顺序消费。MySQL 多帧 JSON 分帧解码、单次编码并有界暂存，消费、失败或断连后回收。详见 [ADR 0223](docs/adr/0223-result-continuation.md)。
- Session 将语句绑定、读写准入、派发和收尾划为显式阶段。保存的 SQL 进入共用阶段，Session 持有事务并沿用权限、锁、快照和语句回滚检查。详见 [ADR 0224](docs/adr/0224-session-statement-stages.md)。
- VARCHAR 等值条件按真实比较类型选择索引候选。JOIN 的易变或可失败 ON 条件在候选配对上求值，同类 WHERE 条件保留在连接输出。保留原有动态 LIKE 扫描限额与 CASE 分支。详见 [ADR 0225](docs/adr/0225-bound-comparison-and-join-predicates.md)。
- 三入口定向独立验收通过。固定 MO 四份原例 269 条匹配，37 条存量差异，前后报告相同。扫描投影计数和 temporal 视图拒绝断言在精确基线上同样失败。二进制预处理切库后仍会选错库。[验收范围](docs/compatibility.md#arch-foundation-2654e5d2)

### 2026-12-31 — 技术债定向修复

- 严格 typed batch 改为完整执行后的同步预编码，首帧前不发布部分结果。全局待取内存配额为 128 MiB，单个严格结果达到固定内存水位后只将超额尾帧写入既有私有临时溢写，默认进程级溢写配额为 256 MiB，共享待取配额不足仍返回 1037/HY001。Cancel 在 pending 锁内丢弃已完成续批，没有 pending 时才发出执行取消，ResetCancel 才清除该信号。保留 8 MiB 帧、关闭、按需 Fetch 和 adaptive 回退。请求列批的 DECIMAL SUM 走向量化执行和列批编码，普通与预处理执行均验证了结果。溢写额度错误透传 1037/HY001，文件 I/O 错误返回 1105/HY000。
- 二级索引 lookup 候选键在生成时计入执行预算，有序和无序扫描各保留一次候选分配。谓词 OR 重写跳过易变公共项和易变单表预过滤，保留安全跨表预过滤。四个 session EvalContext 构造收敛到共享初始化，恒真类型检查已移除并保留真实类型门禁。
- IVFFlat 启动继续执行完整元数据、条目、位置和质心校验，显式存储校验复用同一逻辑，并补充健康索引重开验证。
- [定向独立验收](docs/compatibility.md#debt-7ef35da6)覆盖三种 SQL 入口、并发取消、故障恢复和资源回收。固定 MO 四份原例 226 条匹配，31 条存量差异不变。未跑全量门禁。

### 2026-12-31 — 扩展扫描谓词下推至文本/日期/定点小数，并清理引擎目录与权限参数爆炸

- 扩展 `query::ScanTest`、`ParallelPredicate` 与 `execute/compile/logical.rs` 的 `push_scan_test`：除整数与空值外，现支持纯文本（`Text`/`Varchar`/`Char`）、规范 `DATE` 与定宽 `DECIMAL(1..=38)` 常量比较下推至扫描层；非规范全零日期继续保留在 `Filter` 节点，保持语义不变。
- 在 `engine/roles.rs` 提炼 `GrantMutation`（同步更新 `role_sql.rs`），在 `engine/privilege_catalog.rs` 提炼 `PrivilegeEntry`/`PrivilegeScanCtx`/`TableMarkers`，在 `engine/relation_catalog.rs` 提炼 `RelationScanCtx`/`CatalogTableSpec`/`InfoColumnSpec`，清零这三个文件全部 16 处 `#[allow(clippy::too_many_arguments)]`。
- 验证范围为 Linux 容器内 `cargo fmt --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`query` 与 `execute::compile` 单测、以及 `privilege_catalog`/`relation_catalog`/`date_columns`/`varchar` 集成测试和 `scripts/code_inventory.py`，均退出码 0；未运行全量门禁。

### 2026-12-31 — 列存 `layout.rs` 与 `read.rs` 提炼上下文结构体消除参数爆炸

- 在 `storage/column_engine/layout.rs` 提炼 `TableRef`、`TableRead`、`RowVersion`、`ScanBudget`、`HotScanAt`、`RestoredColdRange` 零开销 `Copy` 上下文结构体，清零 `layout.rs` 全部 15 处 `#[allow(clippy::too_many_arguments)]`。
- 在 `storage/column_engine/read.rs` 提炼 `NamedScanTarget`、`BoundedWide`、`ScanRowsExtra`、`ColdParallelCtx`，清零 `read.rs` 全部 12 处 `#[allow(clippy::too_many_arguments)]`，同步更新 `storage.rs`、`storage/snapshot_rows.rs`、`bulk_load.rs` 及测试调用方。
- 验证范围为 Linux 容器内 `cargo fmt --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`storage::column_layout` 与 `storage::column_engine_read` 全量单测以及 `scripts/code_inventory.py`，均退出码 0；纯接口结构重构，行为零变化，未运行全量门禁。

### 2026-12-30 — 加固 bridge 流式线程池锁序与清理高危生产 unwrap

- 将 bridge typed batch 流式执行从每次查询 `std::thread::spawn` 改为最多 16 个常驻线程的懒初始化复用线程池（`TypedWorkerPool`），并将线程池与 `StreamQueue` 纳入 `OrderedMutex` 锁序检查（新增 `BridgeTypedWorkers`、`BridgeStreamQueue`）。
- 修复 `Execute` 流式路径等待首帧 Schema 时持有 `connection.pending` 锁的问题，改为先释放 `session` 与 `pending` 锁后再等待；同时修复 `!sink.is_active()` 时遗漏 `typed_batch::validate_reply` 导致 `TestTypedPreparedSelectLifecycle` 报错文案不匹配的缺陷。
- 清理 `rocks/history.rs`、`string_codecs.rs`、`string_functions.rs` 与 `execute/compile/subquery.rs` 中的高危生产 `unwrap()`，改为显式返回可恢复 `Result` 错误，降低异常数据/边界 SQL 触发 panic 停库的风险。
- 验证范围为 Linux 容器内 `cargo fmt --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`mors-bridge` 全部单测（含新增线程池复用回归）、`mors-kernel` 受影响模块单测以及 Go `-race`（`internal/kernel` 与 `internal/gateway` 流式/取消/编解码测试），均退出码 0；未运行全量门禁。`adaptive`（`typed_batch_or_json`）的 midstream JSON fallback 契约、ADR 0202 现行同步读门及 `third_party/rocksdb` 保持不变。

### 2026-12-30 — 修复 typed batch 流式回压死锁

- 将 bridge typed batch 的有界结果通道改为可关闭、可取消的 Condvar 队列。丢弃 pending receiver 会唤醒执行 worker，`SessionClose` 和新 `Execute` 先清理 pending，再获取 session 状态锁，避免慢客户端断连或重执行时的锁与回压反向等待。
- 将 typed worker 并发许可改为带取消检查的 Condvar 等待，移除超过 16 个 worker 时的 CPU 自旋。worker panic 会停止 engine，零行 typed 结果补发空 BATCH 帧，保持 schema、batch、status、end 序列完整。
- 验证范围为 Linux 容器中的 bridge 定向回归和 `cargo check -p mors-bridge`。adaptive `typed_batch_or_json` 的已有 JSON fallback 行为未改变。

### 2026-12-30 — 并发边界、启动校验和桥接锁序

- S3 LOAD DATA 使用双 worker Tokio runtime，并以两个并发许可限制对象请求，保留取消和超时轮询。
- MOBJ 大目录超过分片预算时直接跳过缓存，避免驱逐健康条目。后台目录同步改用进程级有界同步线程池。
- Engine 启动只检查 IVFFlat 元数据表，条目、位置和质心一致性检查移至 `Engine::verify_storage`。
- bridge 的引擎、会话、缓冲、LOAD、会话状态和 pending 锁接入内核锁序检查。
- TypedBatch 结果通过最多 16 个后台执行槽和两帧有界通道流式交付，Fetch 释放对应批次的全局字节预算，避免整条结果预编码后才返回首帧。
- MOBJ 缓存只保留目录和路径，读取与校验按需打开文件，避免十万对象压力测试耗尽 macOS 文件描述符。
- 定向验证通过 MOBJ 大目录缓存回归、存储启动与 VERIFY 回归、bridge 18 项单元测试。RocksDB fork 现有生命周期 warning 仍存在，未在本次修改中处理。

### 2026-12-30 — 逻辑计划、表达式和工作线程

- [查询编译器](docs/adr/0222-bound-query-and-workers.md)直接绑定和优化逻辑计划。准备时描述列，执行和 EXPLAIN 时生成物理算子。安全的派生表和 UNION ALL 可裁剪列并下推过滤条件，部分连接可裁剪两侧输入，窗口和 APPLY 跟踪所需列。
- 修复 17 个整数合取条件可触发 1064 的问题。固定容量的扫描程序放不下的条件仍会执行。标量和列批共享六种比较符与 18 类一元文本函数的求值规则，保留原始字节和 NULL。
- 并行扫描、冷计数、哈希连接的桶链反转和窗口分段排序可复用进程线程池。修复连续扫描之间没有重新取得 CPU 许可的问题。连接探测、聚合和 ORDER BY 主体仍串行。
- 定向验证覆盖 Rust 执行器、冷扫描及取消，Go 竞态与三种 MySQL 入口，和固定 MO 的 13 个文件。原有 51 条差异不变。[能力矩阵](docs/compatibility.md#execution-core)列出验证口径和限制。未运行全量门禁。

### 2026-12-30 — 扫描、表达式、外排和结果读取

- [扫描与列批](docs/adr/0221-execution-buffers.md)支持直接列空值条件和可裁剪的纯列投影。连续混合投影引用输入切片，稀疏选择保留行号映射。文本 MD5、SHA 和 SHA1 共用摘要实现。热表及单冷块物理扫描免建额外工作线程，LIMIT 正常结束不会中止许可归还。
- 外排计入编码暂存、解码堆首和读者槽位。可设置执行器临时目录与进程字节上限。多窗口仍须容纳完整输入。Go 复用游标请求并直接编码无需转义的 ASCII 文本。ABI 15.3 和整批暂存不变。
- 减少写门无效唤醒，按语句复用相同历史规则的解码结果。合并 SET 与 PREPARE 的分派尾部，移除 INSERT SELECT 的不可达断言。磁盘格式、锁准入条件与 panic 停机策略不变。
- 定向覆盖 Rust 执行器、调度、历史、恢复与格式，Go 竞态检查、三种 MySQL 入口和上传中断。范围见[能力矩阵](docs/compatibility.md#execution-buffers)。未运行全量门禁。

### 2026-12-30 — 统一开发库布局、列批、视图绑定和外排预算

- [命名快照](docs/adr/0180-column-named-snapshots.md)统一读取格式 91 现用的 MSH2 目录。删除旧 JSON、行存副本及恢复分支。无效记录拒绝读取或重开，旧开发库须重建。保留各级恢复范围、空账号、视图、分支保护库和历史授权检查。
- 列批与定宽列解码共用空值位图和数据容器，删除行存块序列化。混合投影在读取时直接借用原值，保留二进制内容、小数原文和零日期。清单检查直接拒绝顶层依赖环和生产模块级禁用告警，不再接受旧豁免参数。
- 修复超过一轮归并时同键行次序变化。保留 Top-N 的同键规则。分区文件按读写缓冲和单条记录的实际生命周期计入查询预算，归并按组预留，COUNT DISTINCT 只为实际打开的写者付费。读取溢写文件时校验长度和记录数，拒绝整行截断和异常分配。
- 单窗口排序按分块数和共享 CPU 上限调度，嵌套或扫描回调内复用当前线程。依赖检查识别分组导入和测试字段，正则求值只借用当前语句的模式缓存、取消标志和时区。
- 新增跨轮外排、紧预算和资源回收、并发窗口、三种 MySQL 入口及依赖检查回归。检查进程级资源上限和归还情况的测试独立运行，避免并发用例互相干扰。范围见 [ADR 0204](docs/adr/0204-multicore-morsel-scheduler.md)。
- [整理模块职责](docs/adr/0218-kernel-module-ownership.md)，约束十个内核目录的显式依赖。账号目录一次初始化，补齐锁序检查。允许真实列使用内部槽位同名前缀。
- 持久视图只保存一次提交的 CREATE VIEW 原文和安全上下文，沿用查询绑定器。支持所测范围内的 BETWEEN、LIKE、DIV、MOD、DUAL 及字符串函数。比较谓词经视图和重启后保留布尔类型。
- CPU 许可同时归还后继续唤醒排队者。外排堆比较出错时终止并归还预算，保留原错误码。
- 向量排名分页保留 OFFSET 需要的行。两条固定 MO 原例属于已确认的缺陷修正。无符号 TINYINT 作向量除数属于已有增强。三条均保留回放差异。
- BY RANK 模式按 SELECT 的原始位置传递，支持 CTE、派生表和集合分支各自选择模式，保留 MO_TS 读点上的索引模式。复用相同语法的查询结果前核对模式。
- [连续数组与时间列](docs/adr/0219-compact-execution-columns.md)支持借用向量、二进制和 JSON。连接拼批预收内容预算。九个向量函数对直接列和合法常量使用同一套向量计算。
- 向量分组、去重、计数与集合运算共用有限元素的判等规则。聚合首次溢写后，新组固定写分区。有类型的空向量和变长切片封块后保留实际长度。向量四则运算支持 DECIMAL64，按列精度计算。向量声明和 JOIN ON 缺列诊断按固定 MO 原例核对。
- [热行头和当前位置](docs/adr/0220-binary-row-metadata.md)使用二进制记录。全库版本号不变，旧布局须重建。冷块以同一套二进制目录引用 MOBJ。要求完整主键数组、自增槽、建库目录和时间点恢复元数据。
- [开发验收](docs/development-gates.md#2-选择本次开发门禁)按改动范围复用证据。代码变更须独立验收，纯文档和验收后补文档由原作者自查。正式替换 MO 前仅按明确要求跑全量。日常 CI 只检查模块边界、清单脚本和格式，保留 Linux 手动全量入口。默认不构建 MO 或跑整套原例。
- 单表视图在 PREPARE 时也检查列与来源。按固定 MO 核对缺列、缺库、缺表及执行期重复列。定向通过 43 项视图测试、16 项网关测试、28 项强杀恢复与 35 项代码清单测试。三份受影响原例 158/205 匹配，47 条仍有差异。分批范围和限制见[能力矩阵](docs/compatibility.md#executor-stability)。本次最终候选未跑全量。

### 2026-12-29 — 10 项架构与技术债综合整治（谓词下推错误安全、锁序硬化、对象缓存分片、向量化与并行窗口、存储拆离、子模块去环、去实验探针与超大测试拆分）

- **1 & 5. `LogicalPlan` 优化扩展与 Inner HashJoin 谓词下推错误安全性**：为 `BoundExpr`/`BoundPredicate` 新增 `is_infallible_for_pushdown()` 与 `references_any_slot()`，阻止可能触发除零、整型溢出或域错误的表达式以及无列引用常量谓词下推过 `Inner HashJoin`；新增 `LIMIT 0` 消除无界 `Sort` 规则，并将 `execute/compile/set.rs` 的 `ORDER BY`/`LIMIT` 收口经由 `LogicalPlan::lower()` 统一优化。
- **2 & 8. 扩展原生向量化标量函数与窗口算子并行排序**：在 `execute/expression.rs` 与 `execute/compile/expr.rs` 新增 `Empty`/`Ascii`/`StartsWith`/`EndsWith`/`Strcmp` 5 个原生 `NativeScalarFunc`（`Empty`/`Ascii` 走 `DataChunk` 列批直出，不回退 `ScalarFallback`）；在 `execute/window.rs` 为大输入 `sort_key_runs` 接入基于 `cpu_pool::effective_worker_limit()` 的多核分块并行排序。
- **3. 存储层旧布局命名清理与列存历史桥接拆离**：将 `storage/column_engine/catalog.rs` 过时的 `require_legacy_layout` 清理重命名为 `validate_layout_marker` 并移除死错误分支；将 `storage.rs` 中约 500 行高内聚的列存 PITR 历史桥接函数抽离至 `storage/column_history.rs`，将 `storage` 目录纳入 `scripts/code_inventory.py` 的 `ACYCLIC_SUBMODULE_DIRS`。
- **4. 切断 `engine/` 6 条循环依赖边并写入永久门禁**：将 `BOOTSTRAP`/`bootstrap_initialized` 下沉至 `engine/account_tables.rs`，并通过依赖注入切断 `multi_update -> select_source`，将 `multi_update`/`select_source`/`user_locks`/`password_history` 全部剥离出 `engine/` SCC，新增 6 条 `FORBIDDEN_SUBMODULE_EDGES` 守护规则。
- **6 & 7. `lock_order.rs` 硬化、引擎与存储锁全量收口及 16 分片 `ObjectCache`**：修复 `OrderedRwLock::try_read` 丢弃锁序帧的漏洞，新增 `enter_nonblocking` 与 `reenter_after_wait`（避免 `wait_timeout` 违规断言毒化互斥锁）；将 `Engine` 全局锁、`column_maintenance`、`query_result`、`rocks/sql_writes` 全面迁入 `OrderedMutex`/`OrderedRwLock`；将 `storage/column_engine/object.rs` 全局单把 `ObjectCache` 互斥锁重构为 16 路分片 `OrderedMutex` 且将安装前 `fs::metadata` 移出分片锁外。
- **9 & 10. 清理滞留 `c09baseline` 探针、消除 `allow(dead_code)` 与拆分超大测试文件**：移除 `internal/kernel/c09_*` 滞留实验文件；将 `rocks/sql_writes.rs` 的 `Undo` 改为具名 `_charge` 字段、将 `storage/column_engine/mvcc.rs` 的 `Publisher::db` 收窄至 `#[cfg(test)]` 消除生产 `#[allow(dead_code)]`；将 14,609 行的 `engine/column_txn_tests.rs` 按测试与辅助项边界拆分为 `engine/column_txn_tests/{mod.rs, part1_tests.rs..part6_tests.rs}`。
- 经 `make inventory`、`scripts/test_code_inventory.py` 与全量 `make check-docker` 验证。

### 2026-12-29 — 6 项 P0–P2 架构与实现技术债整治（真逻辑优化深化、BoundExpr 去 AST、全量类型化锁序、子模块去环、实例级历史桥与零重解析 SELECT 校验）

- **1. `LogicalPlan` 优化深化与 `compile/logical` 去环**：补全 `execute/compile/logical.rs` 中 `known_output_schema()` 对 `Scan`/`Set`/`Spool`/`Window`/`HashJoin`/`NestedLoopJoin` 的覆盖，将 `Window` 纳入递归逻辑树优化，并新增 INNER `HashJoin` 单侧合取谓词下推（依托 `BoundPredicate::try_remap_optional_slots` 与 `BoundExpr` 纯算术/函数槽位重映射分别下推至 `probe`/`build` 侧）；通过 `execute/physical` 重导出 `NestedLoopJoinOp`/`SetOp` 切断 `logical` 对外层模块的误报环，并将 `("execute/compile", "logical", "join" | "select")` 写入 `scripts/code_inventory.py` 永久守护。
- **2. `BoundExpr` 算术节点去 SQL AST 依赖与 `IFNULL` 向量化**：在 `decimal.rs` 抽离 `arithmetic_with_plan`，从 `BoundExpr::Add/Subtract/Multiply/Divide` 中彻底移除冗余的 `left_expr`/`right_expr`（`Box<Expr>`）及 `left_kind`/`right_kind` 字段，消除编译期整棵 AST 克隆与运行期 AST 耦合；在 `execute/compile/expr.rs` 将同类型双参数 `IFNULL` 接入 `NativeScalarFunc::Coalesce` 原生列批求值路径。
- **3. 全量类型化锁序与 `Budget` 动态溢写水位**：在 `lock_order.rs` 新增 `OrderedRwLock<T>`、`OrderedMutex::try_lock`/`wait_while`/`wait_timeout_while` 及叶子锁层级（`BlockIndexedCache`/`RowLockCharges`/`ReadPoints`），将 `rocks/visibility.rs`（`gate`/`reader_gate`）、`rocks.rs`（`commit`/`writing`/`column_protection`/`block_indexed_cache`）、`engine/row_locks.rs`（`charges`）与 `engine/read_points.rs`（`state`，且回收 `ReadTransaction` 移至锁外释放）全面升级为编译期强制锁序；将 `execute/physical` 的 `join`/`agg`/`sort` 溢写阈值统一接入 `Budget::available()` 动态水位，避免小预算或高并发下未触发溢写先报 1037。
- **4. 消除 `engine/` 多组子模块循环依赖**：将 `USERS`/`User`/`denied()`/`lifecycle_checkpoint()` 下沉至无兄弟依赖的 `engine/account_tables.rs`（`roles.rs` 保持重导出），将纯 AST 行保序校验 `check_row_preserving_query` 下沉至 `query.rs`，一举切断 `publication ↔ accounts`、`protected_databases ↔ roles`、`password_history ↔ roles`、`login_control ↔ roles` 及 `subquery ↔ select_lock` 循环边，并全部写入 `scripts/code_inventory.py` 的 `FORBIDDEN_SUBMODULE_EDGES` 永久守护。
- **5. `ColumnHistoryBridge` 去全局静态变量与存储状态假设 `unwrap` 加固**：移除 `rocks/history.rs` 中的进程级 `static OnceLock` 全局桥，改为每个 `rocks::Database` 实例持有并在 `Builder::set_column_history_bridge` 显式注入；将 `storage/column_engine/layout.rs` 中的 3 处状态假设 `.unwrap()` 替换为显式 `invalid` 错误返回。
- **6. 零重解析 `SELECT` 形状校验、清零 `allow(dead_code)` 与 Bridge 具名列元数据**：在 `sql/classify.rs` 用无 `..` 显式 AST 穷举解构 `validate_select_shape` 替代高频 `classify_query` 的 SQL 字符串重建与二次 `parse_with_dialect` 解析；在 `sql/cte.rs` 将仅测试使用的 `CteReference`/`CteId` 及字段精确收敛至 `#[cfg(test)]`，实现全仓生产 Rust 代码 **0 处 `#[allow(dead_code)]`**；在 `crates/bridge/src/typed_batch.rs` 引入具名 `WireColumn` 替代裸 4-tuple。
- 经 `make inventory`、`scripts/test_code_inventory.py` 与全量 `make check-docker` 验证。

### 2026-12-29 — 7 项核心架构与实现债整治（全树逻辑 IR、向量化扩展、无状态算子抽象、子模块去环、类型安全锁序与 Bridge 去重）

- **1. 全树 `LogicalPlan` IR 与宽连接重排**：将 `execute/compile/logical.rs` 的 `LogicalPlan` 扩展为覆盖全算子（`OneRow`/`CandidateInput`/`Scan`/`TableFunction`/`Derived`/`Set`/`Spool`/`Window`/`Apply`/`HashJoin`/`NestedLoopJoin`/`Filter`/`HashAggregate`/`Project`/`Sort`/`Limit`）的完整逻辑树，提供 `from_physical()` 递归提升与全树 `optimize()`（含常量真 `Filter` 消除与子计划递归优化）；在 `execute/compile/join_order.rs` 将精确位图 DP 上限扩至 12 表，超出后自动降级为确定性贪心连接排序并补 15 表单元测试。
- **2. 向量化标量函数扩展与递归栈帧优化**：在 `execute/expression.rs` 与 `execute/compile/expr.rs` 新增 5 个原生标量函数（`NULLIF`/`CONCAT_WS`/`REPLACE`/`SIGN`/`SQRT`，共 18 个原生函数），为 `SIGN` 和 `SQRT` 补齐 `FixedColumnSlice` 零装箱列批快速路径；将原生标量求值与扩展编译抽为 `#[inline(never)]` 辅助函数以收缩 debug 递归栈帧，并在 `NULLIF` 路径复用 `conditional::validate_function` 保持与 MO 一致的类型校验。
- **3. 无状态流式算子抽象**：在 `execute/physical/pipeline.rs` 引入 `VectorOperator` trait 解耦单批变换与推送循环，并在 `FilterOp` 生产路径接入。
- **4. 消除 3 个子模块循环依赖并扩展门禁**：将 `MAX_BULK_BLOCKS`/`MAX_METADATA_BYTES`/`BLOCK_MAX_ROWS` 下沉至 `storage/column_engine/catalog.rs` 切断 `storage/column_engine`（`bulk_load ↔ catalog`）与 `write`（`bulk_load ↔ insert`）环；在 `rocks/history.rs` 为 `WriteTransaction` 暴露 `is_history_hierarchy_enabled()` 切断 `rocks`（`table ↔ history`）环；将 `rocks`、`storage/column_engine`、`write` 全部纳入 `scripts/code_inventory.py` 的 `ACYCLIC_SUBMODULE_DIRS` 永久守护。
- **5. 类型安全 `OrderedMutex` 与真实全局锁序**：在 `lock_order.rs` 新增封装 `LockLevel` 的 `OrderedMutex<T>` 及 `OrderedMutex::wait_timeout`（阻塞前弹出、唤醒后压回线程局部锁序栈），将 `engine.write_gate`、`engine.logical_locks.state`（`RowLocks`）与 `rocks.column_aux` 全面迁移至 `OrderedMutex`，按真实提交异常停机路径校正并验证全局 8 级锁序 `RocksCommit -> WriteGate -> RocksWriting -> VisibilityGate -> VisibilityReaderGate -> ColumnProtection -> ColumnAux -> RowLocks`。
- **6. 消除 `BY RANK` 的数字 `limit_by` 借壳编码**：在 `sql/normalize.rs` 与 `sql/parse.rs` 集中封装 `encode_rank_mode`/`rank_mode`，改用专用内部标识符 `__mors_rank_mode_*` 替代原始数字 `"0".."3"`，避免与普通 `LIMIT BY` 冲突且不触发 `?` 参数校验误报。
- **7. 消除 Bridge 日历校验重复实现**：在 `crates/kernel/src/date.rs` 与 `crates/kernel/src/lib.rs` 公开 `valid_canonical_calendar`，移除 `crates/bridge/src/typed_batch.rs` 中复制的公历闰年校验实现。
- 经 `make inventory`、`scripts/test_code_inventory.py` 与全量 `make check-docker` 验证。

### 2026-12-29 — 全栈 8 项架构债与技术债系统化整治

- **1. 逻辑计划优化器深化与 `__mors_*` 收口**：在 `execute/compile/select.rs` 将主 `Project` 与无序 `Limit` 纳入统一 `LogicalPlan` 树，在 `execute/compile/logical.rs` 新增 4 类跨算子逻辑重写（`Filter` 穿透纯槽位 `Project` 下推与合取合并、`Filter` 穿透无界 `Sort` 下推、相邻 `Project` 融合、`Limit` 穿透纯槽位 `Project` 下推融合 Top-N）并补充对应单元测试；将 `compile/group.rs` 与 `compile/subquery.rs` 的内部前缀常量统一收口至 `compile/logical.rs`。
- **2. 向量化表达深化**：在 `execute/expression.rs` 与 `execute/compile/expr.rs` 新增 7 个原生列批标量函数（`LTRIM`/`RTRIM`/`TRIM`/`REVERSE`/`CONCAT`/`FLOOR`/`CEIL`，共 13 个原生函数），扩展 `eval_range_into_batch_col` 支持双列整数/浮点算术（`Slot +/-/* Slot`）、`COALESCE(Slot, Const)` 与新增字符串/取整列批紧致循环，在 `BoundPredicate` 补齐双列比较（`Slot op Slot`）向量化快路径，并在 `execute/tests.rs` 验证原生命中且 `ScalarFallback == 0`。
- **3. 存储热路径去 JSON 序列化与 `Drop`/锁序加固**：将 `storage.rs`（6 处）与 `storage/snapshot_rows.rs`（1 处）扫描预算统计中的 `serde_json::to_vec(&row).len()` 替换为零分配 `crate::types::row_size(&row)`；将 `storage.rs::hot_head_deleted` 改为定型小结构体反序列化消除 `serde_json::Value` DOM 分配；在 `rocks.rs` 为全部 `column_protection` 锁点补齐 `lock_order::enter(LockLevel::ColumnProtection)`，并消除 `PendingSeal::drop` 与 `ReadTransaction::drop` 中可能导致 double-panic abort 的 `.expect()`。
- **4. SQL 早期命令拦截器全面共享词法流**：在 `sql/frontend.rs` 的 `TokenizedSql` 增加 `has_interior_comments`，并将剩余 6 个早期拦截器（`session_vars`、`query_result`、`session_prepare`、`publication_sql`、`role_sql`、`pitr_sql`）全部接入 `&mut PreparsedSql<'_>` 复用共享分词，消除重复 `Tokenizer::new` 与前导注释分叉。
- **5. 锁冲突索引、等待退避与外排写缓冲预算闭环**：在 `engine/row_locks.rs` 增加按起点有序索引的 `range_starts`，将点锁与范围锁冲突扫描降为 $O(\log R + k)$ 并在无范围锁时 O(1) 短路；在 `engine/admission.rs` 将固定 10 ms 轮询等待改为 2–50 ms 指数退避；在 `execute/spill.rs` 为 `PartitionFile` 增加自适应 `Budget` 写缓冲预约（64 KiB → 4 KiB 优雅降级并在关闭/清理时释放），接入 `HashPartitions` 全部 13 处生产调用。
- **6. Go ↔ Rust Typed Batch 覆盖补全**：在 `crates/bridge/src/typed_batch.rs` 与 `internal/kernel/typed_batch.go` 接入 `CHAR`（0–255）与 `BLOB` 列的 typed 编解码并补齐 `ERROR` typed frame（类型 4）解码支持，同步更新 Rust/Go 集成测试（保持 ABI 15.3、`feature_bits = 31` 与默认 JSON 契约不变）。
- **7. 收敛参数爆炸与清理遗留标记**：引入 `BatchEvalCtx`（`execute/expression.rs`）、`PlanRunCtx`（`execute/physical/mod.rs`）、`GrantBitOp`（`table_privileges.rs`）等上下文结构体，并清理全仓 30+ 处 `#[allow(clippy::too_many_arguments)]` 与 `query.rs` 的过期 `TODO(cut-4)`。
- **8. 消除嵌套子模块循环依赖并升级守卫脚本与文档**：拆出零兄弟依赖的 `engine/account_tables.rs`、下沉 `RowSlot`（`execute/mod.rs`）与 `SubqueryResults`/`BatchFilter`（`execute/expression.rs`）、将 `WINDOW_SLOT_PREFIX` 归属 `execute/window.rs`、将 `is_session_integer_assignment` 移至 `sql/frontend.rs`，切断 `execute::window ↔ compile`、`compile ↔ route`、`expression ↔ subquery`、`session_vars ↔ session_prepare`、`password_policy/roles ↔ accounts` 等嵌套环；升级 `scripts/code_inventory.py` 与 `scripts/test_code_inventory.py` 增加子模块无环边界守卫，刷新 `docs/architecture.md`、`docs/code-layout.md` 与 `docs/code-size-report.md`。
- 经 `make inventory` 与全量 `make check-docker` 验证。

### 2026-12-29 — 架构债与技术债 5 项全链路优化（0 模块环、逻辑优化器、列级批投影与锁/预算加固）

- **1. 逻辑计划优化器与 `InternalRef` 收口**：扩充 `crates/kernel/src/execute/compile/logical.rs` 的 `LogicalPlan`（移除 `#[allow(dead_code)]`，新增 `HashAggregate` 与 `optimize()`），实现相邻 `Filter` 合取融合、冗余恒等 `Project` 消除、无界 `Sort + Limit` Top-N 融合与嵌套 `Limit` 合并，并将 `compile/select.rs` 输出管道统一接入 `LogicalPlan::lower()`；将散落在 `select.rs`、`expr.rs`、`subquery.rs` 与 `window.rs` 的 `__mors_join_` / `__mors_window_` / `__mors_row_key` / `__mors_update_row_key` 硬编码收口至 `InternalRef` 与集中常量。
- **2. 列级批投影与 `DateDays` 零格式化键**：在 `batch.rs` 新增零装箱列写接口（`push_projected_int`/`uint`/`float`、`set_projected_rows`），在 `execute/expression.rs` 新增 `BoundExpr::eval_range_into_batch_col` 与 `KeyAtom::DateDays`/`KeyRef::DateDays`，让 `ProjectOp`（`execute/physical/pipeline.rs`）按列批直接写入 `DataBatch`，消除简单列、`ABS`/`LENGTH`/`CHAR_LENGTH`/`LOWER`/`UPPER` 及定宽整数运算的逐行 `Cell` 装箱，并消除日期分组/连接的每行字符串格式化。
- **3. SQL 前端复用词法流与 `execute_inner` 解耦**：在 `sql/frontend.rs` 的 `TokenizedSql` 中记录 `has_inline_comments`，将 `engine/protected_databases.rs` 与 `engine/account_sql.rs` 接入共享 `PreparsedSql::tokens()` 移除 2 处重复 `Tokenizer::new`；将 `engine/session_execute.rs` 中每条 SQL 4 次 `.to_ascii_lowercase()` 堆分配改为零分配 `contains_ascii_icase`，并从 `execute_inner` 抽离 `ensure_temporary_workspace`、`fast_check_create_database_duplicate` 与 `validate_explicit_txn_ddl`。
- **4. 彻底清零内核模块循环依赖与锁序加固**：在 `rocks/history.rs` 定义 `ColumnHistoryBridge` 依赖倒置 trait 并由 `storage.rs` 实现、在 `engine/lifecycle.rs` 注册，切断全仓最后 1 条生产循环边 `("rocks", "storage")`，将 `scripts/code_inventory.py` 的 `LEGACY_KERNEL_CYCLE_EDGES` 清零为 `frozenset()`；在 `lock_order.rs` 新增 `LockLevel::RocksCommit` 并在 `rocks.rs::with_commit_lock` 挂接严格锁序校验。
- **5. 外排归并写缓冲预算与存储解码加固**：在 `execute/spill.rs` 将多路中间归并的写者缓冲纳入 `Budget` 预留；在 `storage/column_engine/catalog.rs` 消除头部/快照校验与二进制解码的 `.try_into().unwrap()`，统一返回显式 `invalid` 错误。
- 经 `make inventory`、`scripts/test_code_inventory.py` 与全量 `make check-docker` 验证。

### 2026-12-29 — P0 三阶段架构债整治（统一前端路由、逻辑计划 IR 与依赖解耦、表达式原生收口）

- **P0-3（统一语句前端与分派拆解）**：新增 `crates/kernel/src/sql/frontend.rs`（`PreparsedSql` / `EarlyRoute` / 共享 `TokenizedSql` 缓存），O(1) 跳过前导空白与普通注释完成首词路由，让普通 `SELECT`/`INSERT`/`UPDATE`/`DELETE`/事务控制语句一步跳过 9 个管理拦截器；`session_roles.rs` 与 `password_policy.rs` 复用共享词法流并修复前导注释绕过问题；在 `engine/session_execute.rs` 抽出 `dispatch_early_command` 与 `execute_txn_command` 拆解超长 `execute_inner`。
- **P0-1（最小逻辑计划 IR 与切断 17 模块顶层大环）**：在 `context.rs` 引入类型擦除的 `BoundViewPlan` 移除 `context → execute` 逆依赖，将 `scripts/code_inventory.py` 的 `LEGACY_KERNEL_CYCLE_EDGES` 缩减至仅剩 1 条（`("rocks", "storage")`）；扩展 `execute/compile/logical.rs` 的 `InternalRef` 统一管理全部 6 类内部槽位引用（含 `AggSlot` 与 `ScalarFallbackSlot`），引入最小 `LogicalPlan` 算子下沉边界（支持无界 `Sort + Limit` 折叠），并将 `compile/select.rs` 的 `plain_select` 从整树克隆判等改为零分配字段匹配。
- **P0-2（表达式原生函数收口与嵌套限制解除）**：将 `execute/expression.rs` 的 `BoundExpr`/`BoundPredicate` 最大嵌套深度从硬编码 16 提升至 128；新增原生 `BoundExpr::ScalarFunc`（`COALESCE`/`IFNULL` 短路求值、`LOWER`/`UPPER`、`LENGTH`/`CHAR_LENGTH`、`ABS`）并在 `#[cfg(test)]` 下接入 `TEST_NATIVE_FUNC_EVALS` 与 `TEST_SCALAR_FALLBACK_EVALS` 路径计数，补充正反例对照单测。
- 经 `make inventory`、`scripts/test_code_inventory.py` 与全量 `make check-docker` 验证。

### 2026-12-29 — 更新 README 的单机试用与兼容说明

- 补充条件写入、事务隔离、向量检索和 MOI 的实测边界，说明列批结果传输、建表与重启阻断。历史性能数据保留在原报告。
- 仅改文档，核对链接、命令和实现依据，未重跑应用验收或性能测试。

### 2026-12-29 — 开发阶段 5 柱地基加固（预算闭环、逆依赖缩减至 2 条、Debug 锁序检查、向量化过滤快路径与编译期强类型引用）

- **第 1 柱（内存与稳定性防线）**：将 `crates/bridge/src/database.rs` 的 JSON `PendingPayload::Reply` 续传队列纳入 128 MiB 全局 `PendingBytesGuard` 配额，并在 `column_tests.rs` 补齐 `json` 格式超限回归测试；为 `crates/kernel/src/execute/spill.rs` 的外排多路归并加入 `Budget` 预留与 64 路自适应分层 k-way 归并；将 `execute/join.rs`、`execute/physical/aggregate.rs` 与 `storage/column_engine/layout.rs` 中非局部 `Option::unwrap()` 收口为显式错误返回。
- **第 2 柱（严格分层 DAG）**：在 `fulltext/postings.rs` 注入谓词求值闭包切断 `fulltext → expr`（消灭 `bind → fulltext` 环），在 `rocks/history.rs` 注入 `reserve_row_ids` 闭包消灭 `rocks → object_ids` 环，并下沉 `SECONDARY_ENTRIES` 消除 `rocks/table.rs` 对 `storage` 的生产依赖；`scripts/code_inventory.py` 的 `LEGACY_KERNEL_CYCLE_EDGES` 从 4 条缩减至 2 条并在 `test_code_inventory.py` 锁定防回流。
- **第 3 柱（并发锁序契约）**：新增 `crates/kernel/src/lock_order.rs`（仅在 `debug_assertions` 下启用的线程本地锁序检查器，Release 零开销），在 `engine/admission.rs`、`rocks/visibility.rs` 与 `rocks.rs` 挂接 `WriteGate → RocksWriting → VisibilityGate → VisibilityReaderGate → ColumnProtection` 严格递增断言。
- **第 4 柱（真列批过滤快路径）**：在 `batch.rs` 与 `batch/lease.rs` 为 `ChunkVector` 暴露零拷贝 `FixedColumnSlice` 与 validity 位图视图；在 `execute/expression.rs` 的 `BoundPredicate::select_with_env` 实现定长列（`Int`/`UInt`/`Float`/`DateDays`/`Decimal64`/`Decimal128`）比较、`IS [NOT] NULL` 和不可失败 `AND` 的级联收窄快路径，保留除零与副作用报错语义并补充单测。
- **第 5 柱（编译期逻辑引用收口）**：新增 `crates/kernel/src/execute/compile/logical.rs`（强类型 `InternalRef`），统一收敛 `compile/mod.rs`、`compile/expr.rs` 与 `compile/subquery.rs` 散落的占位符前缀字符串构造与解析。
- 已通过 `make inventory`、`scripts/test_code_inventory.py` 与全量 `make check-docker` 验证。

### 2026-12-28 — 技术债收口、Bridge 预编码内存上限与内核环边缩减

- 清理低风险工程债：以安全 `Vec<&mut Expr>` 重写 `crates/kernel/src/execute/compile/expr.rs` 的 `balance_boolean_chains` 移除两处裸指针 `unsafe`；移除无消费方的 `crates/kernel/src/execute/plan.rs`（`CheckedReadSelectCtes`），将 `session_view::check_read_cte_inputs` 收口为返回 `Result<bool>`；同步修正 `docs/architecture.md` 关于 Go 流式写出不再累积 `RowDatas` 的过时描述。
- 加固内存、稳定性与资源复用：在 `crates/bridge/src/typed_batch/sink.rs` 与 `crates/bridge/src/database.rs` 为预编码 `Pending` 队列增加 128 MiB 全局配额与 RAII `PendingBytesGuard`（`Fetch` 逐帧归还、取消/关闭自动释放、超限报 `1037/HY001` 且在 `adaptive` 模式下直接拒绝避免放大内存），并在 `column_tests.rs` 补充配额归还与超限回归测试；将 `storage/column_engine/catalog.rs` 与 `execute/physical/hash_join.rs` 中的多处 `Option::unwrap()` 改为 `entry` 或显式错误返回，避免触发 panic 导致整库 `stop()`；将 `crates/kernel/src/load.rs` 的 S3 `tokio` runtime 改为进程级 `OnceLock` 复用。
- 切断 3 条内核跨模块逆依赖：`object_ids → storage`（下沉 5 个纯 `TableDefinition` 常量至 `rocks.rs`）、`query → execute`（`explain_scalar` 注入执行闭包）与 `views → execute`（`bound_schema`/`schema_for_create` 注入绑定闭包），并移除 `fulltext/postings.rs` 对 `bind` 的直接依赖；将 `scripts/code_inventory.py` 的 `LEGACY_KERNEL_CYCLE_EDGES` 从 7 条缩减至 4 条并在 `scripts/test_code_inventory.py` 锁定防回流。
- 已通过 `make inventory`、`scripts/test_code_inventory.py` 与全量 `make check-docker` 验证。

### 2026-12-28 — 并发与扩展性承重墙加固（行锁索引化、冷块缓存哈希 LRU、Bridge/网关 1024 连接与锁拆分）

- 在 `crates/kernel/src/engine/row_locks.rs` 为点锁（`Row`/`SharedRow`）、`Range` 与 `Exclusive` 锁建立二级索引，将点锁冲突检测、覆盖判断与 FIFO 等待检查从全表 $O(\text{事务数}\times\text{持锁数})$ 线性扫描降为按 key 索引查找，完整保留 `rollback_to`、`Drop` 清理与死锁环检测语义。
- 将 `crates/kernel/src/storage/column_engine/object.rs` 的 `ObjectCache` 从 `VecDeque` 线性查找改为 `HashMap` + `BTreeMap` LRU，保持 512 句柄 / 32 MiB 预算不变。
- 将 `crates/bridge/src/database.rs` 的单一全局 `REGISTRY` 锁拆分为独立的 `ENGINES`、`SESSIONS`（`RwLock` 读并发）、`BUFFERS`（$O(1)$ 字节计数）与 `LOADS` 锁及原子句柄分配器，并将上限提升至 32 引擎 / 1024 会话 / 256 流 / 1024 缓冲（128 MiB）；同步将 `internal/gateway/server.go` 与 `cmd/mors/main.go` 的 `MaxConnections` 提升至 1024（默认保持 64），补充 70 并发连接真实 MySQL 测试。
- 已通过 `make inventory` 与全量 `make check-docker` 验证。

### 2026-12-28 — 代码质量加固：消除生产路径锁毒化 panic、补齐 Go panic 堆栈与边界校验、缩减 2 条 fulltext 逆依赖

- 将 `dual_scan.rs`（含全局 `ADMISSION` 锁与 `Drop`）、`rocks/sql_writes.rs`、`storage/column_engine/read.rs`、`execute/physical/{pipeline,runtime_filter,scan}.rs` 和 `execute/subquery.rs` 生产路径中的 `.lock().unwrap()` / `.into_inner().unwrap()` 改为显式毒化恢复或返回错误，消除跨 FFI 毒化及 `Drop` 二次 panic 致进程中止的风险。
- 在 `internal/gateway/server.go` 的顶层 `recover()` 中记录 panic 值与 `debug.Stack()`；在 `internal/kernel/typed_batch.go` 的 `nativeBytes` 中补齐 `MaxNativeRequestBytes` 校验、`runtime.KeepAlive` 及仅在 `b.status == 0` 时释放 buffer，与 `internal/kernel/database.go` 对齐。
- 下沉 `fulltext` 的错误构造与限定列名编码至 `types.rs` 与 `schema.rs`，切断 `expr → fulltext` 和 `labels → fulltext` 两条逆依赖，将 `scripts/code_inventory.py` 的 `LEGACY_KERNEL_CYCLE_EDGES` 从 9 条缩减至 7 条。
- 已通过 `make inventory`、`scripts/test_code_inventory.py` 与全量 `make check-docker` 验证。

### 2026-12-28 — P1-A Go 网关逐批流式写出 MySQL 行

- 在 `internal/gateway/mysqlproto/resp.go` 新增 `ResultsetStream` 与 `StreamedResult`，在 `internal/gateway/result.go` 与 `internal/gateway/server.go` 接入 `typed_batch_or_json` 逐行流式编码写出，不再把所有批次囤积在 `mysql.Resultset.RowDatas` 中等待查询结束才发包。
- 保持 `COM_STMT_EXECUTE` 的 `ER_NEED_REPREPARE` 列元数据校验先于首包写出、小结果集末行与 EOF 同写、每批写超时续期及中途失败/取消安全关闭连接和清理 Rust pending 帧；JSON 回退路径、ABI 15.3 和协议契约不变。
- 补充 `mysqlproto` 流式增量 flush / 状态更新 / `Abort` 单测与 `typedResult` 零 `RowDatas` 堆积对照单测；已通过 `make inventory` 与全量 `make check-docker` 验证。

### 2026-12-28 — P0 内核模块边界治理与事务析构顺序加固

- 扩展 `scripts/code_inventory.py` 对 `crates/kernel/src/**/*.rs` 全子目录的跨顶层模块依赖环与 ABI 边界检查，更新 benchmark 防特判 `execute/` 路径，并引入只减不增的 `LEGACY_KERNEL_CYCLE_EDGES`（9 条遗留逆边）锁死循环依赖回归。
- 切断 3 条核心跨层逆依赖：提取 `cpu_pool.rs` 消除 `storage → execute`，将 `column_prune_expr` 移至 `query.rs` 消除 `expr → storage`，以 `SystemTableAccess` 注入虚拟系统表访问消除 `execute → engine`，将原 31 模块大环缩减为严格分层的两处局部遗留环。
- 在 `rocks.rs` 中用 `ManuallyDrop` 配合显式 `Drop` 固化 `ReadTransaction::snapshot` 与 `WriteTransaction::tx` 先于 `_owner` / `lease` 释放，消除依赖结构体字段声明顺序的 `unsafe` 维护隐患。
- 未改动磁盘存储格式 91、C ABI 15.3 或 SQL 外部行为；已通过 `make check-docker`、`make inventory` 及 `scripts/test_code_inventory.py` 新增正反例验证。

### 2026-12-27 — E-14.12 相关子查询的内连接过滤和目录读取

- 相关标量子查询与 EXISTS 可以在局部等值内连接中使用安全的附加过滤，并按原有权限与事务读视图读取受控目录列。[ADR 0217](docs/adr/0217-correlated-inner-join-candidates.md)
- `make check-docker` 通过。三种 MySQL 入口的 636 项合成读探针与固定 MO 一致。五份原例的 1,347 个命令及响应不变，保留 41 项差异和 37 项忽略。另测的布尔取反和标量多行诊断差异见[能力矩阵](docs/compatibility.md#e14-correlated-join)。
- 原版 MOI 在重启前后均能展开两个空库，表列表由 503 恢复为 200。Catalog 建表仍报 500，未验证对具体表的页面授权。

### 2026-12-27 — 本地开发接续与验收

- 更新根目录[开发闭环](DEVELOPMENT.md)，明确旧工作树恢复、选题、探索预算与必验失败的处理。[路线图](docs/roadmap.md#阶段接续)记录 E-14.13 拒收原因，未合入候选代码。
- 仅文档。核对接续命令、链接和验收记录，未运行数据库集成测试。

### 2026-12-27 — E-14.11 单机初始管理员主角色重选

- 系统与租户初始管理员可用普通 SET ROLE 重选自己的主角色。其他内建角色、未授权角色及不存在角色仍拒绝。管理会话降为 public 或其他已授权角色、副角色切换、事务内及预处理 SET ROLE 暂不支持。[ADR 0216](docs/adr/0216-admin-role-reselection.md)
- `make check-docker` 通过。三份固定原例保留 79 项差异和 1 项忽略，未新增回归。普通查询、SQL PREPARE 和二进制预处理均保留行过滤与列投影。原版 MOI 的角色页在重启前后均启用行列权限校验，展开库时表列表仍报 503。

### 2026-12-27 — E-14.10 单目标条件写入

- 单目标 UPDATE 和 DELETE 的 WHERE 支持相关及独立的 EXISTS 和 NOT EXISTS，沿用物理列批探测、来源鉴权和语句视图。含子查询的写入经保守写准入处理，等待释放后重新判断条件。
- 三种 MySQL 入口、事务回滚、撤权、锁等待及跨批次原子性复验通过。`make check-docker` 退出 0。三份原例保留 36 项差异和 55 项忽略。唯一冲突的 SQLSTATE 与缺表诊断仍有差异。
- 原版 MOI 在本机隔离空库完成内置 JQ 作业，重启后能读回同一作业及输出。管理员重选角色仍受阻，应用关闭行列权限。

### 2026-12-27 — E-14.9 全零日期时间比较

- DATE、DATETIME 和 TIMESTAMP 与已验证的全零文本比较时，按转换后的 SQL NULL 参与三值逻辑。覆盖规范分隔、紧凑写法和任意位数的全零小数（受原文本长度限制）。显式 CAST 保留目标时间类型，严格写入报 `1366/HY000`。
- 三种 MySQL 入口复验微秒、跨时区、筛选、失败原子性及回滚。`make check-docker` 退出 0。三份固定原例保留 15 项差异和 7 项忽略，无新增回归。
- [原版 MOI](docs/compatibility.md#e14-moi) 的工作流汇总查询从 2/6 到 6/6。提交作业后，工作流列表和详情恢复到 HTTP 200，重启后能回读。作业仍停在就绪，受带 EXISTS 的条件更新阻断。

### 2026-12-27 — E-14.8 SELECT DISTINCT 非数字 JSON 键

- 现有列批 SELECT 路径可对包含非数字 JSON 的投影去重，保留首个代表、JSON 类型及 SQL NULL。对象键序和等价转义归并，数组顺序、字符串大小写及尾空格保留。[ADR 0104](docs/adr/0104-select-distinct.md#e-148-select-distinct-的非数字-json-键)
- 去重实际消费的 JSON 键只要含数字即报 `1235/0A000`。三入口、跨批、溢写、取消和撤权已独立验证。`make check-docker` 退出 0。三份固定原例保留 70 项差异、1 项超时、2 项跳过，未见新增回归。
- [原版 MOI](docs/compatibility.md#e14-moi) 在隔离空库可创建知识库并导入业务规则，重启后可回读。工作流作业仍停在就绪，提交后的工作流列表受全零时间比较阻断。

### 2026-12-27 — E-14.7 显式事务建表的自增起点

- 原有显式事务建表支持范围内的持久表可指定 `AUTO_INCREMENT` 起点，包括 MOI 工作流模板使用的 `2^40`。非零表选项优先，省略或为零时使用会话起点。[ADR 0141](docs/adr/0141-auto-increment-create-start.md#e-147-显式事务建表)
- 建表及行随事务提交或回滚，已有表的 `IF NOT EXISTS` 保留已用序号。
- `make check-docker` 退出 0。三份固定 MO 原例保留 10 条差异，未见新增回归。[原版 MOI](docs/compatibility.md#e14-moi) 已能创建工作区并保存工作流，重启后可回读。知识库创建仍受 JSON 列去重阻断。

### 2026-12-27 — E-14.6 工作流恢复短期读点

- 系统管理员可取已确认提交的读点。单机短期内，后续连接可用同一 `MO_TS` 读取持久表、关联和分页。每次准备和执行检查当前授权及对象身份。 [ADR 0214](docs/adr/0214-short-lived-read-points.md)
- 最多 64 个读点共用最长 15 分钟的窗口，重启后失效。`make check-docker` 退出 0，三入口、并发更新、冷块回收及重启复验通过。原版 [MOI](docs/compatibility.md#e14-moi) 能启动和登录，工作区创建仍受租户建表的自增起点限制。
- 读点使用 MO 可往返解析的正 `int64` 和 `uint32`。短期历史来源命中当前启用的角色规则时，准备和执行均显式拒绝。

### 2026-12-27 — E-14.5 显式文本列字符集与二进制排序配对

- CREATE TABLE 的文本列支持 ascii/ascii_bin、utf8/utf8_bin、utf8mb4/utf8mb4_bin。声明使用现有 UTF-8 存储、字节比较及 utf8/utf8_bin 目录表示。[ADR 0213](docs/adr/0213-binary-column-declarations.md)
- `make check-docker` 退出 0，三入口读写通过，固定原例未见新增回归。[用户中心](docs/compatibility.md#e14-moi)已能启动、登录并在重启后回读资料。Studio 仍受工作流恢复取快照失败阻断。

### 2026-12-27 — E-14.4 工作区列表共享锁定读

- 读已提交下，带主键的持久单表可在[限定范围](docs/adr/0203-service-repeatable-read.md#rc-的-select-for-share)使用 FOR SHARE。多个读者可同时持锁，冲突写入等待，唤醒后重新检查权限和可见结果。
- `make check-docker` 退出 0，三份固定 MO 原例未见新增回归。原版 MOI 已完成系统升级提交，[空库验收](docs/compatibility.md#e14-moi)仍受用户中心列排序声明和 Astra 系统包初始化阻断。

### 2026-12-27 — E-14.3 跨表写准入

- 读已提交下，符合[锁范围条件](docs/adr/0174-local-row-locks.md#e-143-自动提交-upsert-与缺表-drop)的自动提交单表 VALUES UPSERT 可与异表行锁并存。缺表删除和已有表幂等建表仅在[语句、对象和事务条件](docs/adr/0174-local-row-locks.md#e-143-已有表的幂等建表)满足并复核权限后免去全局写等待。
- `make check-docker` 退出 0，五份固定 MO 原例未见新增回归。原版 MOI 已能完成系统核对。[空库启动](docs/compatibility.md#e14-moi)仍受工作区共享锁定读和用户中心列排序声明阻断。另行调用租户建表流程时，自增起点仍受限。

### 2026-12-27 — E-14.2 本地提交可见进度

- [本地水位](docs/adr/0212-local-logtail-admission.md)支持 MOI 提交后采样和跨连接读前等待。三种 MySQL 入口、会话变量、回滚、未知提交与重启复验通过。固定 MO 未提供此函数，本项按增强登记。
- `make check-docker` 退出 0。相邻事务原例保留 3 条既有差异，未见新增回归。[空库验收](docs/compatibility.md#e14-moi)仍受跨表锁等待、用户中心列排序规则和租户自增起点阻断。

### 2026-12-26 — E-14.1 多列行值 ANY/ALL

- [行值量化比较](docs/compatibility.md#e14-row-any)在 SELECT 中按展开后的投影逐列绑定。支持 ANY、SOME、ALL、否定、字典序和 SQL NULL。修复含星号和字面 NULL 的行 IN 类型判断。
- 三种 MySQL 入口独立复验和 `make check-docker` 通过。固定 MO 子查询回放恢复 11 条匹配，仍有 8 条差异和 38 条忽略。受测 UPDATE 量化子查询仍返回 1235。
- [空库应用验收](docs/compatibility.md#e14-moi)发现 MOI 提交可见性检查、用户中心列排序规则和租户事务建表仍受阻，未放行替代。

### 2026-12-26 — D-13a 极端向量余弦距离

- [ADR 0211](docs/adr/0211-scaled-cosine.md)统一精算和 IVFFlat 的余弦打分，修复有限非零向量平方溢出或下溢导致的错序及 1264。训练权重有风险时归一化训练副本。历史分桶保留，有限探测仍可能漏召回。

- 基线 `e140d13d` 的 51 条原始查询在候选三入口的返回值和列元数据一致。20 条从 1264 恢复成功，10 条返回值或顺序修正，21 条保持一致。9 份固定 MO 原例逐条前后对照无变化，详见[能力矩阵](docs/compatibility.md#d13a-cosine)。

- 独立复验三维向量的 12 组排序与距离，原版失败 8 组，修后全部通过。完整门禁退出 0。下一步见[阶段接续](docs/roadmap.md#阶段接续)。

### 2026-12-26 — C-08.3 单整数等值关联

- [EXISTS 和 NOT EXISTS](docs/adr/0210-correlated-exists.md)在内侧过滤后只保存不同整数键，扩容预留新旧表峰值。复合键、带残余条件或分区切片的子查询沿用原路径。新增实际构建、探测、取消和预算回归测试。三种 MySQL 入口一致，官方子查询原例仍有 19 条既有差异、38 条忽略。详见[SF1 对照](docs/benchmarks/c083-correlated-exists.md)。

### 2026-12-26 — 单机优先与分布式长期目标

- 开发规则、开发接续与架构文档明确单机替代优先、关键职责边界和分布式专属实现的评审条件。已核对新增链接、锚点、引用事实和差异格式。仅改文档，未跑数据库集成测试。

### 2026-12-26 — 本地开发接续、功能对齐与性能优化原则

- [开发规则](AGENTS.md)明确优先对齐 MO 功能，按 mors 的需求借鉴 MO 和 DuckDB。日常优化仅复用有原始证据且可比的 E-15a 成绩，保留功能回放和正式验收要求。已核对基线、门禁和链接。仅改文档，未跑集成测试。

- [开发接续](DEVELOPMENT.md)记录选题、独立验收、本地集成和安全清理的顺序，明确候选定版、分支可达检查和新树重新派发实施会话，复用工作树登记、证据和任务回执。[路线图](docs/roadmap.md#阶段接续)标明接续基线与本机归档线索。

### 2026-12-26 — M-01 单组 COUNT(DISTINCT) 溢写

- [向量化分组](docs/adr/0078-bounded-grouped-aggregation.md)按组内聚合槽位和参数去重，驻留键达到阈值后写入分区，修复第 32,769 个不同整数触发的 1037。验证边界、混合聚合、空集、事务、取消、资源释放和 MySQL 三入口。[两份原例](docs/compatibility.md)新增 4 条匹配，仍有 6 条既有差异、1 条上游忽略。其他 DISTINCT 聚合限制不变。
- 独立复验补修了两处溢写问题。连续和交错重复键不再反复占用临时空间。聚合分区缺失完整记录、长度头不全或载荷截断时显式报错。小配额、输入换序、强制哈希碰撞、故障清理和同会话重试均有回归测试。

### 2026-12-25 — D-12c HNSW 需求审计

- [路线图](docs/roadmap.md)记录实现准入仍受阻。核对仓库调用、历史工作流与合成实验，复用固定版三入口证据。未发现真实 HNSW 调用和完整验收目标。仅更新文档，未测运行时性能。

### 2026-12-25 — D-12b HNSW 正确性门禁

- [ADR 0209](docs/adr/0209-hnsw-correctness-first-design.md) 复核 D-12a 原始结果与哈希，对比三种候选架构。代际发布、资源上界及恢复条件尚未证明，继续暂缓实现。本轮仅审计文档。

### 2026-12-25 — D-12a 固定 MO HNSW 可见性

- [ADR 0208](docs/adr/0208-hnsw-contract-audit.md) 补充固定服务三入口、提交窗口及 SI 旧快照对照。实测索引分数可与同一行向量不符，继续暂缓实现。未改 mors 行为。

### 2026-12-25 — D-12 HNSW 契约审计

- [ADR 0208](docs/adr/0208-hnsw-contract-audit.md) 记录固定 MO 源码、上游原例和 mors 三入口对照。Docker IVFFlat 窄测通过。固定 MO 未实跑，图发布、删除可见性及原生内存和取消仍待验证。未接入 HNSW。

### 2026-12-25 — C-08.2f Hash Join 热路径设计审计

- [无排序同结果基线](docs/benchmarks/c08-2f-hash-join.md) 显示热层输入交付占主要 CPU。4 路下 build 和 probe 合计约 6.4%，未发现足以覆盖调度与波动的收益窗口，保留现有生产实现。请求 8 路实际仅 4 路。

### 2026-12-25 — C-08.2e 内存 Hash Join 按桶并行收尾

- 复用 scoped worker 恢复大表桶链顺序，保持原预算和错误处理。探测、过滤器、输出和 spill 仍串行。六种 Join、失败清理、真实客户端三入口和 `make check-docker` 复验通过。
- [同输入 Release 记录](docs/adr/0204-multicore-morsel-scheduler.md) 覆盖 1/2/4 路，未观察到提速。容器仅有 4 个 CPU，8 路未验收。

### 2026-12-25 — D-11c IVFFlat 回填预算

- 训练数组、行键、向量副本、质心编码及回填条目共用事务工作区。预算不足可早于扫描上限返回 1037/HY001。Linux Docker 验证两种列宽、取消、并发等待、回滚、故障和重启。树节点为估值，未覆盖所有存储分配。范围与样本见 [ADR 0207](docs/adr/0207-ivfflat-training-publication.md)。

### 2026-12-25 — D-11b IVFFlat 取消检查

- 训练、等量复制及最近质心搜索按 64 项检查取消。Linux Docker 窄测通过，真实客户端与内核会话分别验证断连、重试、回滚和重启。成功路径结果和索引记录一致，耗时样本见 [ADR 0207](docs/adr/0207-ivfflat-training-publication.md)。未改变提交协议或引入自动重训、在线重建、并行写入。

### 2026-12-25 — D-11a IVFFlat 训练与发布审计

- [ADR 0207](docs/adr/0207-ivfflat-training-publication.md) 记录训练阈值、漂移召回、训练中断及事务内替换的证据。保留显式训练，下一步先缩短训练取消等待。
- 在 `f7835831` 上核对 30 组重启前后结果和物理记录，Linux Docker 的 IVFFlat 窄测 26 项通过、1 个子进程夹具忽略。仅更新文档。未新增自动重训、在线重建或并行写入，未重算 MO 匹配率。

### 2026-12-25 — D-11 IVFFlat 验收证据复核

- 修正并发和取消探针对锁等待、旧快照写入错误的处理。核对错误码、SQLSTATE、消息、回滚重试、写许可释放和重启读回。补充[审计和反例测试](docs/mo-regression.md#d-11-证据复验)，保留修前失败及七份回放中 24 条既有差异。
- 未改变生产代码或扩展 IVFFlat。当前验证不涵盖训练中断延迟、在线重建和并行写入。

### 2026-12-25 — D-11 IVFFlat 距离排序回退

- 修复按 ROUND 包装距离或其别名排序时提前截断、漏掉 NULL 的问题，历史快照沿用普通 SQL 的排序规则。直接距离仍可按 probe_limit 取候选。
- 新增索引解码计数对照和两簇回填、过滤分页、快照回归。固定 MO 三种客户端入口的核心查询行值一致，七份原例回放保留 24 条既有差异。见 [ADR 0153](docs/adr/0153-transactional-ivfflat.md) 与[能力矩阵](docs/compatibility.md#d11-ivfflat)。未新增自动训练、重建或并行执行。

### 2026-12-25 — C-10 ORDER BY 成本估算与计划选择

- [ADR 0204](docs/adr/0204-multicore-morsel-scheduler.md#c-10-order-by-成本估算与计划选择2026-12-25) 比较维持现状、局部并行和全量并行。保留生产路径，同步架构审计与路线图中的复评条件。
- 从 C-08.2d 归档复核 1,200 次计时样本，重建的资源、阶段和校准汇总与原件一致。仅更新文档，未运行候选计划或集成测试，不声明性能收益。

### 2026-12-24 — C-08.2d 排序成本敏感性

- 新增测试专用 Release 敏感性矩阵与反例检查。两种布局共 120 组、1,200 次有效计时，核对完整结果、分页、资源归还与单路配对校准。
- [ADR 0204](docs/adr/0204-multicore-morsel-scheduler.md) 记录实际冷热交付、键宽和外排成本。冷块组的比较与归并占比受输入和 run 数影响，热行组仍以输入交付为主。暂缓生产 ORDER BY 并行化，未改生产路径。

### 2026-12-24 — C-08.2c 热行与冷块输入归因

- 同一 Linux Release 测试二进制，1/2/4/8 worker 共 320 次有效样本。相同 10 万行和四个场景，热行组与冷块组分别交付 93,880 和 4,096 批。结果、分页、资源和取消失败重跑校验通过。
- 冷块组内存 compare 占 producer CPU 的 26.8%–33.1%，外排 merge 占 19.4%–24.4%。[ADR 0204](docs/adr/0204-multicore-morsel-scheduler.md) 区分直接计时和抽样估计。结论限于本负载，暂缓生产排序并行化，未改生产行为。

### 2026-12-24 — C-08.2b 同投影排序归因

- Linux aarch64、Rust 1.97.1 Release，1/2/4/8 worker 各测无排序、全量内存排序、强制外排及分页，共 160 次有效样本。前三者 10 万行多重集相同，全排序同序，分页匹配切片。取消、溢写失败和重跑窄测通过。
- 现有输入推算 93,856 行仍在热层。输入阶段占内存排序 producer CPU 约 90%，sort_by 约 3%。[ADR 0204](docs/adr/0204-multicore-morsel-scheduler.md) 记录计时开销和归因边界。仅新增测试观测，未改变生产排序，不外推至冷块主导负载。

### 2026-12-24 — C-08.2a Release 基线

- 修正 S-01 收尾状态。在 8 vCPU Linux aarch64、Rust 1.97.1 同一 Release 测试构建下，9 个场景、1/2/4/8 四档共 360 次有效测量，另 72 次预热。结果与元数据哈希一致，Budget、permit、spill 全归还。
- 8 档扫描聚合、内存排序、外排 p50 为 598.734、605.357、615.512 ms。仅扫描命中多 lane，Join、排序和关联主体仍同步。详见 [ADR 0204](docs/adr/0204-multicore-morsel-scheduler.md)。未修改生产路径，无法归因单阶段收益。

### 2026-12-24 — S-01d 按职责拆分会话和事务实现

- `engine.rs` 从 5,374 行减至 768 行。新增 `lifecycle`、`admission`、`metadata`、`session_execute`、`session_view`、`session_transaction` 和 `write_commit`。共享状态、析构和测试入口留在父模块。既有 47 个文件和外部调用方未改。
- 171 个源码项逐段等价，函数依赖和测试名称不变。保持事务、锁、快照、取消和提交行为，未增加兼容能力或评估性能。
- Linux Docker 窄测 386 通过、20 忽略。全量 Rust 2,085 通过、39 忽略，Go race 顶层 248 通过、5 跳过（可选大包、MySQL 客户端和恢复插桩）。格式、Clippy、release、vet、版本、清单和 81 个脚本测试通过。

### 2026-12-24 — S-01c 按职责拆分写入模块

- [write.rs](crates/kernel/src/write.rs) 从 6,596 行缩至 51 行。[write/](crates/kernel/src/write/) 新增 `guard`、`assignment`、`input`、`prepare`、`insert`、`bulk_load`、`alter`、`stage`、`referential`、`dml` 和 `execute`。测试状态和暂存测试分别移入 `state.rs` 和 `staged_tests.rs`。外部调用方、测试名称和故障注入路径保持不变。
- 逐段对照和模块无环检查通过。互递归入口保留在 `execute`。仅调整结构，事务边界、错误语义、索引和外键行为不变，无新增兼容或性能声明。
- Docker 写入窄测通过 15 项，忽略 11 项。`make check-docker` 通过，Rust 全量通过 2,085 项，忽略 39 项，Go race 通过 248 项，跳过 5 项。Python 脚本测试在容器内通过 81 项。

### 2026-12-24 — S-01b 按前端阶段拆分 SQL 模块

- [sql.rs](crates/kernel/src/sql.rs) 保留编译入口和重导出，[sql/](crates/kernel/src/sql/) 新增 `command.rs`、`dialect.rs`、`snapshot.rs`、`relation.rs`、`normalize.rs`、`parse.rs`、`bind_params.rs`、`classify.rs`、`cte.rs`。原有 12 个单元测试移入 `tests.rs`。`executable_comment.rs` 和外部调用方未改动，SQL 行为不变。
- 逐段源码对照和模块无环检查通过。Docker 定向测试 `sql::` 通过 36 项，忽略 5 项。`make check-docker` 通过，Rust 工作区通过 2,085 项，忽略 39 项，Go race 通过 248 个顶层测试，跳过 5 项。

### 2026-12-24 — 主线架构地图与地基审计文档

- 新增[基础架构审计](docs/architecture-foundation-audit.md)，结合当前源码、模块边界、调用链、结构集中点和清单脚本结果明确 S-01、C-08.2、C-10、阶段 D、E、F 的接续顺序。
- 更新系统架构、代码导览、开发路线和门禁手册，明确顶层依赖无环不等于嵌套模块和函数级调用图无环，并固化大文件拆分的 Tarjan SCC、逐段等价性和全量 Docker 门禁要求。
- 本轮只更新文档，未改变生产代码、ABI 15.3、feature bits 31 或存储格式 91。`python3 scripts/code_inventory.py` 在主线退出码为 0，结果为 570 个代码文件和 346,534 行。未在本轮重复运行 `make check-docker`。

### 2026-12-24 — S-01a 按算子职责拆分物理执行器

- 将物理执行器移入 [execute/physical/](crates/kernel/src/execute/physical/)，生产代码分为 `mod.rs`、`runtime_filter.rs`、`scan.rs`、`pipeline.rs`、`hash_join.rs`、`aggregate.rs` 和 `sort.rs`，原有测试移入 `tests.rs`。仅调整模块、路径和可见性，运行时行为和对外导出保持不变，外部调用方零改动。
- Docker 定向测试 `execute::physical` 通过 4 项，`execute::` 通过 166 项。`make check-docker` 和 `make inventory` 通过。Rust 工作区通过 2,085 项，原有 39 项忽略。未改变算子并行策略。

### 2026-12-24 — C-09.4b Rust 执行器列批直出

- 受支持的 SELECT 跳过行物化，桥接层预编码并按需交付批次。超限时恢复已编码行，保留时区和行序。锁定读、要求保存的查询及不支持的列保留原路径。ABI 15.3、feature bits 31 和 Go 生产代码不变。
- Linux arm64 运行 `go test -run='^$' -bench=BenchmarkGatewayTypedVsJSON -benchmem -count=3 ./internal/gateway`。12 组哈希与 C-09.4a 一致，多帧文本和二进制中位延迟分别下降 46.29% 和 46.59%，CHAR 二进制回退增加 0.08%。Go 分配基本持平，仍累积 MySQL RowDatas。详见 [ADR 0206](docs/adr/0206-typed-select-result-bridge.md)。
- 通过 Rust 路径与回退测试、53 份双端 fixture、Go race、`make check-docker` 和 `make inventory`。未扩展类型或 typed ERROR 帧，未重跑 M-01。

### 2026-12-23 — C-09.4a MySQL 网关按批编码

- 网关单次执行后选择 typed 或原 JSON，按二进制大小、行数和单元格数拆批，保留 VARCHAR 与 TEXT 的类型和长度状态。Go 直接编码文本及二进制行，遇到不支持的结果沿用 JSON。Rust 仍生成 Reply.rows，Go 仍累积协议行。ABI 15.3 和 feature bits 31 不变。
- Linux arm64 容器中运行 `go test -run='^$' -bench=BenchmarkGatewayTypedVsJSON -benchmem -count=3 ./internal/gateway`。同进程先核对两路径结果哈希。三轮中位数中，千行混合文本从 5.80 降至 4.03 ms/op，分配从 1,366,204 降至 179,582 B/op。多帧文本从 47.59 降至 5.56 ms/op。窄行文本从 4,982 增至 5,448 B/op，CHAR 回退两种模式均多 3 次分配。只覆盖会话执行到 MySQL 结果构造，不含网络传输。
- 通过 bridge 窄测、Go race、真实客户端三入口、53 份共享 fixture、`make check-docker` 和清单检查。尚未开启 typed capability，C-09.4b 再处理 Rust 执行器列批直出。

### 2026-12-23 — M-01 只读全量固定 MO 兼容基线摸底

- 新增 [M-01 基线报告](docs/benchmarks/m01-mo-baseline.md)，同步兼容矩阵和执行路线。`a8e6e977` 冻结构件的 72 域直跑覆盖 1,009 份原例，281 份通过。45 份隔离重跑替换后 283 份通过，两个口径均有 42 份未报告。阶段 A 3a 的 8 份核心原例保持已登记计数。第 29 版对照有 13 条新增报差。
- 普通 release、tester 两项自检、结构化报告、81 项 Python unittest、清单、diff 和 M-01 链接校验通过。变更仅限报告文档。本次为 REPEATABLE READ 回放，未执行 READ COMMITTED 全量、性能 benchmark、`make check` 或 `make check-docker`。

### 2026-12-23 — C-09.3c typed SELECT 向量

- plain 与 prepared 接入定长 VECF32/VECF64（1–4096 维）。双端校验 kind、维度、有限元素和每批单列 4 MiB 上限。验证完整 Reply、浮点格式、0 行、NULL、高维、跨批精度、非法帧和 53 个共享 fixture。
- 默认 JSON、MySQL 网关协议、ABI 主布局和能力位保持原样。规范化或动态维度向量、vector_metric、BLOB、CHAR、带显示精度的浮点和 ERROR typed frame 仍未接入。本轮无性能收益结论。

### 2026-12-23 — C-09.3b typed SELECT

- plain 与 prepared 新增 Decimal、Date、DateTime、Timestamp、Time 和 Binary。双端校验精度、日历和每批单列 4 MiB 上限，Go 校验变长偏移和 UTF-8，Binary 保留原始字节。用完整 Reply 哈希、时区切换、多帧顺序、非法输入与 53 个共享 fixture 验证。默认 JSON、网关、ABI 和能力位不变，未做性能测试。

### 2026-12-23 — C-09.3a 固定宽度 typed SELECT

- plain 与 prepared 支持boolean（含 NULL）、uint8/16/32/64、无显示精度的 float32/float。Rust 与 Go 校验值域和精度，用完整 Reply hash、多帧顺序、拒绝后会话复用及原有 53 个共享 fixture 验证。
- FLOAT(M,D)、DOUBLE(M,D)、vector_metric、Decimal、Date、DateTime、Timestamp、Time、Binary/Blob、Char、Vector、Vector64 和 ERROR typed frame 仍未接入。默认 JSON、MySQL 网关协议、ABI 主布局和 capability bit 不变。本轮未跑 benchmark，无性能收益结论。

### 2026-12-23 — C-09.1b-2 typed 与 JSON 最终性能证据修复

- **Validation** 从源码基线 `f19ffd7dc039cfd58540b278348f992a1eb05cf4` 只执行一次最终性能 benchmark，覆盖 7 个场景、2 次 warmup 和 10 次正式重复。JSON/typed 使用公共 API 交替执行，逐字段、NULL、Reply 状态和完整 hash 一致。
- **Evidence** 最终数字唯一来自 `target/c09-1b-2-typed-json-final-evidence/typed-json-report.json`。后续 Go 窄测精确排除 `TestC09TypedJSONPerformanceGate`，没有覆盖该文件。告警实际出现在 `benchmark.stdout:5`，不是 stderr，未导致失败或 hash 差异，但性能结论限定在后台列维护停止的合成环境。
- **Scope** 3.9 MiB 场景、14 MiB 多帧、4 MiB 单列限制和 10 样本 p95/p99 限制已同步。没有改变默认 JSON、typed 能力范围、prepared SELECT、ABI、feature bit、MySQL 协议或存储。

### 2026-12-23 — C-09.1b-1 final gate

- **Validation** `TestTypedSelectJSONParity` now compares a 140-row, two-column result through `Session.Execute` and `Session.ExecuteTyped`, including columns, row order, NULL positions, values, Reply status and complete-content SHA-256. Raw `MORSBCH1` checks retain the two BATCH frames followed by STATUS and END sequence validation.
- **Docs** clarified the native API JSON request and result envelopes, typed frame transport and limits, and updated the C-09 roadmap status. Default JSON, ABI layout and capability advertisement remain unchanged.

### 2026-12-23 — C-09.1b-1 typed SELECT correctness repair

- **Fixed** added a pre-execution Rust SELECT guard, fixed NULL-compressed integer decoding, restored Reply status through STATUS frames, and made unsupported typed values fail before a typed frame is exposed.
- **Validation** covered JSON/typed parity, first/middle/last integer NULL rows, multi-batch continuation, transaction state, cancellation, SQL errors, and typed DML no-side-effect behavior. Capability bit 5 remains unadvertised and default JSON is unchanged.

### 2026-12-22 — C-09.1a final gate hardening

- **Fixed** Rust and Go now assert the exact manifest case count and retain all fixture coverage.
- **Fixed** added `sequence-limit.bin`, derived from `end.bin` with only header sequence offset 41 changed from 0 to 65536. Both decoders reject it as `sequence`.
- **Validation** the codec remains test-only, the default SQL route remains JSON, and no ABI or performance claim changed.

### 2026-12-22 — C-09.1a semantic closure

- **Fixed** Rust and Go now fully compare every legal typed batch fixture against the same manifest expected object, including schema columns, batch columns, NULLs, vectors, STATUS and ERROR.
- **Fixed** aligned sequence limits, decimal schema validation, 4 MiB field limits and fixed-width payload length errors across both decoders. Added a single-mutation decimal schema negative fixture.
- **Validation** narrow Rust and Go codec tests pass in Docker. The codec remains test-only, default SQL remains JSON, and no ABI or performance claim was added.

### 2026-12-22 — C-09.1a typed batch fixture normalization

- **Fixed** 规范化共享 typed batch 负例为单一协议错误，`start.bin` 只保留 out-of-range offset。
- **Fixed** Go 测试 codec 按 kind 使用固定列宽，逐字段比较 manifest 结果，并保留 ERROR 的实际 SQLSTATE。
- **Validation** Rust 和 Go 均遍历同一 manifest 和 `.bin` fixture。默认 SQL 仍走 JSON，没有 ABI 变更或性能收益声明。


### 2026-12-22 — C-09.0 最终验收补修

- **Evidence** DML runner 明确断言 `InTransaction=false` 与 `Autocommit=true`。取消场景在 reset 后对原 pending cursor 执行预期失败的 fetch，机械证明 pending 已清理。

### 2026-12-22 — C-09.0 基线证据最终闭环

- **Fixed** 特殊场景现在逐帧慢消费，取消验证 pending 清理，断连后创建新 session，并对 5 次结果的行列数、帧数和哈希做机械核对。
- **Evidence** ADR 与 runner 统一为单次公共 Go API 端到端测量，不再把未测阶段字段描述成阶段成本。

### 2026-12-22 — C-09.0 JSON 基线证据补修

- **Evidence** runner 每个正式样本只执行一次公共 Go API，补强错误码、SQLSTATE、结果形状和重复哈希断言，并将特殊场景失败传播到测试退出码。
- **Scope** 仍只记录 JSON 基线和二进制批量协议设计，没有实现二进制结果帧，也没有同输入前后对照的性能收益结论。

### 2026-12-22 — 明确 C-09 二进制批量通道先测量后实现

- **Docs** 明确 C-08 已完成多核调度基础和证据收口，当前生产并行边界仍限于冷块扫描与 ORDER BY 输入扫描，未宣称 Hash Join、排序主体或关联子查询主体并行化，也未宣称性能收益。
- **Docs** 明确 C-09.0 先用真实 Go 网关建立当前 JSON 通道的编解码、复制、分帧、GC、取消和连接重用基线，再写协议 ADR。二进制批量通道的 ABI、所有权和背压设计在基线完成前不视为已实现。
- **Docs** 更新 README、ADR 索引和子查询 ADR 的执行器状态，明确 A-4 已完成、当前阶段为 C-09.0，避免把已合入的统一执行器写成仍在迁移。

### 2026-12-22 — C-08 证据序列绑定与并发语义收口

- **Fixed** fairness worker 在 `Session::execute` 的 test-only thread-local hook 中分配 `launch_seq` 并记录调用边界时间，gate 进入事件分配独立的 `entered_seq`。summary 的 launch/entered order 和 index 0 的 entered、cancelled、finished 时间现在逐条绑定到对应 `C08_FAIR_QUERY`。
- **Evidence** 汇总脚本拒绝序号缺失、重复、未知、时间顺序错误和 summary/query 错配。Python 反例覆盖时间、序列、索引和配置字段篡改，正式结论限定为固定 fixture 下的 simultaneous launch、并发取消、资源归还和 cancel-and-drain。
- **Scope** 没有修改生产 scheduler，也没有实现 Hash Join、ORDER BY 排序主体或关联子查询的生产并行化。没有跨负载公平阈值或修前修后同输入基线，不宣称通用 fairness、FIFO 或性能收益。

### 2026-12-22 — C-08 fairness 真实并发语义收口

- **Fixed** fairness 查询现在在同一 launch barrier 后同时进入 `session.execute`，不再由 index 0 优先启动。测试记录真实 launch/entered order，index 0 只有在实际 entered 后才取消，其他查询继续完成 20,000 行。deadline 由固定 fixture 的实测单查询耗时、调度余量、effective permit 上限和最多并发数个串行竞争轮次推导，超时会取消、释放并 join 全部线程。
- **Evidence** 汇总脚本校验 simultaneous launch、完整且无重复的 launch/entered order、index 0 取消时序和其他查询结果。target 根目录允许 helper、wrapper 和 verification，正式汇总输入仍严格限定 40 组精确编号日志和退出码，历史证据保留在 `history/`。
- **Scope** 没有修改生产 scheduler 或实现生产算子并行化，没有同输入修前修后基线，因此不宣称性能收益。

### 2026-12-22 — C-08.2 证据最终收口

- **Fixed** C-08 fairness 测试保留 SortRun 闸门、Budget、spill root 和排序 hook 的正常、取消、预算失败及 panic 清理，并在超时时取消会话、释放闸门、等待线程结束后失败退出。并发启动和 index 0 取消时序由后续 C-08 fairness 语义收口更新。
- **Evidence** 取消、预算失败、排序失败和 fault 日志现在带有错误码、时间顺序、Budget、spill 和目录状态。`scripts/c08_multilane_summarize.py` 是受版本控制的唯一严格汇总入口，`scripts/test_c08_multilane_summarize.py` 覆盖 malformed log 反例。正式证据只读取四个配置各 5 次的 40 个精确编号文件，旧证据保留在 `target/c08-multilane-audit/history/`。
- **Scope** 本轮没有实现 Hash Join、ORDER BY 排序主体或关联子查询的生产并行化，没有同输入修前修后基线，因此不宣称性能收益。

### 2026-12-21 — C-08.2 证据配置绑定与 ORDER BY fixture 修复

- **Fixed** `target/c08-multilane-audit/summarize.py` 现在把正式文件名 `default`、`1`、`2`、`4` 分别绑定到日志中的 `requested_workers=unset`、`1`、`2`、`4`，并按 host `available_workers` 与 scheduler 规则机械核验 effective worker、metric、worker assertion 和 fairness 记录。配置改名、字段篡改、非零退出码和资源字段篡改均返回非零。
- **Fixed** C-08 场景为 `audit_sort` 独立调用 `seal_blocks()` 并记录真实 `sort_blocks`。冷块聚合使用 `cold_blocks`，四个 ORDER BY 输入扫描断言使用 `sort_blocks`。本轮没有实现 Hash Join、ORDER BY 排序主体或关联子查询的生产并行化。
- **Validation** Docker 中 C-08、scheduler、sort、spill、subquery 和相关执行器窄测退出码均为 0，40 个正式进程最终退出码均为 0，严格汇总、`make check-docker`、`make inventory` 和 Python 3.14 门禁结果记录在 `target/c08-multilane-audit/`。没有修前修后同输入基线，不宣称性能收益。

### 2026-12-21 — C-08.2 多核命中强断言与正式证据门禁

- **Validation** C-08 测试现在对冷块聚合和 ORDER BY 输入扫描的多 lane 命中、1 worker 串行 fallback、Hash Join producer 边界及关联子查询 `run_nested()` 边界执行失败即停断言。断言依据共享 `CpuPool` 有效上限和 fixture 块数，不对完整测试套件的全局 active permit 做绝对断言。
- **Evidence** `target/c08-multilane-audit/summarize.py` 只读取 40 个正式 `scenarios-*` / `fairness-*` 文件，机械校验退出码、重复哈希、worker 语义、active permit、Budget、spill、取消结果和 fairness 资源释放，并保留 p50/p95/p99 输出。故意修改 worker、退出码或资源字段时必须返回非零。
- **Scope** 冷块扫描和 ORDER BY 输入扫描仍是唯一命中 worker lane 的路径。Hash Join、ORDER BY 排序主体和关联子查询主体没有生产并行化。本轮没有同输入修前修后基线，因此不宣称性能收益。

### 2026-12-21 — C-08.2 证据补全

- **Evidence** 在 Hash Join build、ORDER BY 外部 run 和关联子查询候选路径已经进入后，通过测试闸门完成取消、预算不足、资源释放和同 Session 重跑验证。取消返回 1317，ORDER BY SQL 入口预算失败返回 1037，专用 spill 目录、Budget 和 spill reservation 均已清理。
- **Validation** EXISTS、IN、标量子查询保存完整 Reply、列定义和 schema 哈希，并用独立 JOIN/GROUP BY 基线核对行值、NULL 和重复外行。default、1、2、4 worker 的场景与 2/4 并发 fairness 各重复 5 次，严格汇总、相关窄测和 40 个修正版采集进程退出码均为 0。
- **Scope** 输入扫描和 ORDER BY 输入仍可命中 worker lane。Hash Join、ORDER BY 主体和关联子查询主体仍在 producer 线程，本轮没有生产并行化。RSS 是包含 fixture 建立的测试进程级峰值，没有修前修后同输入基线，不宣称性能收益。

### 2026-12-21 — C-08.2 多算子并行性能审计

- **Measurement** 在统一 Linux Docker 构建产物上对冷块扫描聚合、Hash Join 内存与 spill、ORDER BY 内存与外部排序、LIMIT/OFFSET、EXISTS、IN、标量子查询及 2/4 并发公平性各配置重复五次，记录结果哈希、p50/p95/p99、实际 worker、最大活动 permit、RSS、Budget、spill、ObjectCache 和 CPU waiter。
- **Evidence** 证明冷块扫描和 ORDER BY 输入扫描命中 worker lane。Hash Join 的 build、probe、runtime filter、结果合并和 spill，关联子查询的候选构建、依赖探测和结果合并仍在 producer 线程。取消 index 0 后其他公平性查询均完成，所有查询结束后 permit 和 Budget 均归还。
- **Validation** 新增 `c08_multilane_audit_tests` 测量和资源断言，更新 C-08 ADR。Hash Join 内存与强制 spill、ORDER BY 内存与强制 spill 的结果哈希一致。没有同输入修前修后基线，不宣称性能收益。ORDER BY 的 SQL 入口取消和排序失败临时文件清理已补充，现有 sort 窄测继续覆盖同一清理机制。

### 2026-12-21 — C-08.1 统一多核 worker 上限

- **Fixed** `CpuPool` 与存储并行入口各自计算 worker 上限的问题。`storage::parallel_workers()` 现在读取共享 CPU 池的有效上限，默认值仍为 2 并受主机并行度限制。
- **Defined** `MORS_PARALLEL_WORKERS=0` 归一为 1，负数和非数字文本回退默认值 2，超过主机并行度的正数被限制到主机并行度。worker 数低于直接 COUNT 最低要求时继续走现有 fallback。
- **Validation** 增加配置策略和直接 COUNT 线程并发上限证据，验证默认、1、2、4 worker 的结果与资源归还。Hash Join、排序、关联子查询和 RSS 仍未纳入本轮多核性能验证。
- **Fixed** q15 回归测试按原始环境变量判断 fallback 的问题。测试现在使用共享 CPU 池的有效上限，`MORS_PARALLEL_WORKERS=0` 明确验证为有效上限 1 并走串行 fallback。
- **Validation** 在 Docker 中验证未设置、0、1、2、4 配置的 q15 和 direct COUNT 入口，所有退出码为 0。该修复补齐测试和验收证据，不宣称新增性能收益。

### 2026-12-21 — C-08 worker 错误优先级补修

- **Fixed** `Coordinator::with_worker`、`Worker::submit` 和 `Worker::drain` 在共享 stop 已发布真实错误时统一返回该错误，覆盖成功 output 后 permit reacquire，producer 自身真实错误保持不变。
- **Fixed** 查询取消继续优先返回错误码 `1317`，并通过同步回归测试确认 submit、drain reacquire 和 CPU permit 释放。
- **Validation** Docker scheduler 窄测 24 项通过。全量 `make check-docker`、Python 3.14 门禁和 `make inventory` 的退出码记录在 C-08 证据文件中。

### 2026-12-21 — C-08 Coordinator stop 传播与 q15 配置校正

- **Fixed** worker 专用 `Coordinator` 在 `pause`、`pause_with`、`receive` 和结果 drain 后重新取得 CPU permit 时继续检查 scoped stop。stop 会唤醒 CPU waiter，worker 在 stop 后不再取得 permit 或执行后续 `run`。
- **Fixed** 已发布的真实 worker 错误优先于先提交 lane 因 stop 退出产生的通用 stopped 错误，同时保持查询级 cancel 优先级和资源 RAII 释放。
- **Changed** q15 子进程继承外部 `MORS_PARALLEL_WORKERS`，独立验证 1、2、4 配置，并按每次查询记录 Budget peak、ObjectCache 增量、CPU waiter 增量、spill 和 `workers_used`。
- **Validation** Docker scheduler 窄测 22 项通过，q15 的 1、2、4 独立进程退出码均为 `0`。Hash Join、排序和关联子查询仍没有独立 C-08 lane 计数，RSS 和公平性指标仍未采集。

### 2026-12-20 — C-08 stop waiter 竞态与生产统计

- **Fixed** worker stop 置位同步唤醒 `CpuPool` 的 CPU waiter。排队 worker 会在取得 permit 前再次检查 stop，停止后的 `submit` 会拒绝新任务。
- **Changed** 生产测试读取普通冷扫描的 `workers_used`，并输出 Budget peak、ObjectCache 增量、CPU waiter 增量和 spill 统计。
- **Validation** 新增 stop waiter 交错、stop 后 submit、结果断连和 panic peer 回归。当前候选 `make check-docker` 退出码为 `0`，`MORS_PARALLEL_WORKERS=1/2/4` 各完成五次 direct COUNT 重复。Hash Join、排序和关联子查询的 C-08 lane 命中仍未验证。

### 2026-12-20 — C-08 多核调度错误广播与 COUNT 许可修复

- **Fixed** worker 执行错误、panic 和结果通道断开通过调度器共享停止信号广播给其他 lane。冷块扫描会尽快退出并保留首个真实错误。
- **Fixed** 直接 COUNT 等待并行 worker 时通过 `Coordinator::pause` 归还协调者 CPU 许可。查询 `Budget` 的父子 reservation 和现有 spill reservation 仍由原生命周期管理。
- **Validation** Docker 窄测覆盖 18 项调度器测试，以及独立进程 `MORS_PARALLEL_WORKERS=1`、`2`、`4` 的直接 COUNT 生产入口。每个配置完成五次重复并记录实际 worker 数和耗时。当前候选 `make check-docker` 退出码为 `0`。现有入口未暴露峰值 RSS、Budget 峰值、CPU 等待和 ObjectCache 锁等待，因此不宣称性能收益。

### 2026-12-20 — C-08 多核 morsel 调度第一轮

- **Changed** `CpuPool` 按 `MORS_PARALLEL_WORKERS` 和主机并行度创建共享 CPU 许可，FIFO 等待队列支持取消唤醒。向量冷块扫描使用多个 scoped worker lane、有界输入和结果槽，并按提交顺序合并结果。
- **Changed** 直接冷计数的 worker 通过共享 CPU 许可执行，生产入口从查询 `Budget` 派生并行子预算。`ObjectCache` 增加命中、未命中、锁等待、错误和取消计数，缓存结构暂不改变。
- **Fixed** 冷块扫描在共享游标 I/O 前释放 CPU 许可，并在提交 worker 后释放协调者持有的结果发送端，避免多 worker 下的许可互等和接收端永久等待。worker 提交区分全 lane 断开与队列已满，保留取消错误优先级。
- **Validation** `cargo fmt --all`、`cargo check --locked --tests -p mors-kernel`、`/opt/homebrew/bin/python3.14 scripts/code_inventory.py` 和 58 个 Python 门禁测试已通过。Docker 中 1、2、4 worker 窄测试均通过，完整 `make check-docker` 通过，包含 Rust 单元与集成测试、Go race 测试和 `go vet`。单次窄测试耗时为 0.99、0.96、0.93 秒，未据此宣称性能收益。

### 2026-12-20 — B-07 RR INSERT SELECT JSON 预算

- 修复 JSON 文本赋值按固定倍率预留暂存空间导致合法长字符串在解析前误报 1037/HY001。预算现在按 JSON 结构节点、字符串内容和规范化与渲染缓冲的重叠生命周期估算，继续受事务与实例上限约束。
- 回归覆盖 300,002 字节 JSON 的普通语句、SQL PREPARE、二进制 PREPARE、RR 旧快照复制、跨会话提交可见性、非法 JSON 的 20301/HY000 执行期错误和语句级回滚。

### 2026-12-19 — B-07 RR INSERT SELECT 批量写入

- 修复暂存路径对已消费缓冲重复计费的问题。来源、转换、编码、查重和暂存写集按各自生命周期使用现有事务和实例预算。
- 回归覆盖 30,000 行整数和 5,000 行 1 KiB 文本的复制与提交，以及转义文本、复合主键、超限、取消和语句回滚。更大批次仍可能达到现有预算上限。

### 2026-12-19 — B-07 RR INSERT SELECT

- 普通 INSERT SELECT 使用 RR 固定快照与私有写集，目标继续通过暂存写和现有提交重验发布。特殊写法和暂存目标准入之外仍走原生提升保护。
- 定向验证覆盖快照、保存点、提交冲突、资源超限及取消；固定 MO 乐观 SI 的合成对照读取旧快照并在提交后可见。受限目标和特殊写法继续沿用原路径。

### 2026-12-19 — B-07 批量提交与扩展主键并发

- **Fixed** RC 的完整主键等值与 RR 提交共用列存键编码，支持字符串主键和受支持的复合主键按键并发。派生表、CTE 和视图的锁定读也使用该编码。条件无法证明为完整等值时保留保守作用域。
- **Fixed** RR 在分配锁请求前按表估算成本，大批写入使用表内行范围和所需唯一键范围，仍受原有事务及实例锁预算约束。
- **Validation** 覆盖长库表名的 35,000 行提交、回滚和预算错误，独立键并发、唯一键冲突及范围等待取消。原生提升仍以读点等价为条件。 [事务契约](docs/adr/0203-service-repeatable-read.md)

### 2026-12-19 — B-07 独立键提交与 SET TRANSACTION 补修

- **Fixed** RR 暂存提交按实际行及唯一键请求逻辑锁。RC 可继续持有不重叠的行锁。逻辑锁等待结束后取得原生发布许可，在同一保护范围内重验和同步发布。
- **Fixed** 服务恢复 SET TRANSACTION 的单项访问模式和无歧义的 RC/RR 混合选项。访问模式的事务写入行为沿用固定 MO，混合选项实际选择隔离。
- **Validation** 覆盖独立键发布、冲突与取消后重试、目录变更、真实 MySQL 三种入口和 RESTORE 强杀。B-07 仍为部分交付，需原生写入的形态只在读点等价时提升。 [事务契约](docs/adr/0203-service-repeatable-read.md)

### 2026-12-19 — B-07 服务事务隔离

- 服务缺省为 READ COMMITTED。显式 REPEATABLE READ 使用固定事务读点，普通读取与两种预处理共用该读点并叠加私有写入。RR 在同步提交前校验行版本、目录和唯一约束。
- **Validation** 真实 MySQL 两会话覆盖普通读写与两种预处理、锁等待、写冲突、撤权和目录变化。内核验证冷热块维护与读者释放，以及提交结果未知时的封锁和重开。
- 当独占原生写路径无法证明新旧读点等价时，显式拒绝升级并保留当前事务。隔离作用域、固定 MO 对照与限制见 [ADR 0203](docs/adr/0203-service-repeatable-read.md)。

### 2026-12-19 — B-06 已确认读视图评估

- **Validation** 用同步提交停车点、恢复、真实 MySQL 客户端和 32 连接配对验证候选。双会话可见性通过。普通构建混跑读尾收益随轮次反转，保留现行同步读门。 [逐轮报告](docs/benchmarks/b06-confirmed-read-view.md)
- **Fixed** 限速复跑可选 AB/BA 输入和新输出标签，复用冻结客户端。重复标签在写日志前拒绝，改名后的 A/A、AB/BA 和限速记录均可重出原报表。 [复跑命令](docs/benchmarks/b06-confirmed-read-view.md#复跑与汇总)

### 2026-12-19 — B-06 持久列存 ID 号段复用

- **Changed** 行 ID 与事务 ID 共用每个数据库实例中的持久预留段。补段确认后才发号，辅助同步结果未知时封锁两种 ID，重开从持久上界推进。继续沿用格式 91、原计数键及同步业务提交。
- **Validation** 覆盖并发发号、私有溢写、补段强杀、三种 MySQL 入口和 RESTORE 崩溃恢复。端到端、阶段归因与物理 WAL 证据见 [B-06 报告](docs/benchmarks/b06-durable-id-windows.md)。

### 2026-12-19 — B-06 诊断计数补修

- **Fixed** 按操作累加请求数、按轮次累加提交数，并逐轮与原始请求样本比对。主矩阵为 2,478,423 次请求，低采样为 630,265 次。原门禁证据对应原诊断提交。

### 2026-12-19 — B-06 提交与并发读尾延迟诊断

- **Measurement** 在 1、8、32 个真实 MySQL 连接上对照普通与诊断版，复核 INSERT 的 ID 辅助锁、UPDATE 的提交锁、热点行锁和混跑读门等待。保留同请求归因、低采样复测和 WAL 同步证据。建议下一轮验证持久 ID 号段复用，收益待实测。 [诊断报告](docs/benchmarks/b06-commit-latency-diagnosis.md)

### 2026-12-18 — A-04 审计范围补修

- **Validation** 确认查询执行路径通过审计。格式 90 的整库拒绝已复验。格式 91 库内的旧快照目录和 PITR 策略兼容列为后续清理事项，补记源码调用链和复验边界。B-05 已交合成基线，B-06 待阶段归因。 [专项报告](docs/benchmarks/a04-b05.md)

### 2026-12-18 — A-04 单轨审计与 B-05 并发基线

- **Validation** 复核合入 A-4 后的列批入口、查询权限与读视图，以及存储格式 91 的打开边界。增加写入来源、锁定读、历史读及不支持形状的执行计数断言。
- **Measurement** 记录真实 MySQL 客户端的并发负载和双会话可见性。连接上限、阶段归因与结论范围见[专项报告](docs/benchmarks/a04-b05.md)。

### 2026-12-18 — 阶段 A 第 4 刀集合数值补修

- **Fixed** 集合绑定复用数值公共类型推导。FLOAT 与 MEDIUMINT、INT、BIGINT 或整数字面量合并时使用 DOUBLE，在集合比较和去重前保留其可精确表示的相邻整数。
- **Validation** MySQL 三入口覆盖左右全文分支、数值类型和集合行值。固定 MO 实测及 mors 已有行为见 [ADR 0200](docs/adr/0200-single-query-executor.md#a-4-集合列的混合数值类型)。

### 2026-12-18 — 阶段 A 第 4 刀全文集合补修

- **Fixed** 集合分支保留未命中行及 NULL 评分，按显式条件、排序和分页选择分支结果。
- **Validation** 三种 MySQL 入口覆盖四类集合运算、左右分支、派生来源、评分值和列定义。固定 MO 的集合写法差异及原例回放见 [ADR 0200](docs/adr/0200-single-query-executor.md#a-4-集合分支的全文评分)。

### 2026-12-18 — 阶段 A 第 4 刀全文补修

- **Fixed** 直接 MATCH 和 CTAS 评分恢复 FLOAT。DISTINCT 保留隐式评分、去重后排序与分页。持久视图和派生来源保留未命中的行及 NULL 评分。
- **Fixed** 裸 MATCH 作为搜索式 CASE 条件时恢复绑定错误 20203 / HY000。显式比较可区分零分命中与 NULL。
- **Validation** 补充 MySQL 三入口、持久视图重开、CTAS 读回和物理计划执行计数回归。固定 MO 对照及差异见 [ADR 0200](docs/adr/0200-single-query-executor.md#a-4-全文评分去重和关系读取)。

### 2026-12-18 — 阶段 A 第 4 刀

- **Removed** 移除查询引擎选择变量，以及编译未命中时的旧查询、聚合和排序执行入口。
- **Changed** 查询来源和准备元数据共用列批编译入口。保留权限、读视图、索引探测、锁跟踪及 DML 写入约束。未接入的查询形状显式报 1235 / 0A000。
- **Changed** 物理谓词保留 EXISTS 与整数 MARK 批探测。符合共享条件的成对 EXISTS 和 NOT EXISTS 在同一语句内共用候选索引，各自复验残余谓词。
- **Fixed** 普通查询与两种预处理共用原有的 32 个作用域子查询限制，绑定期超限返回 1037 / HY001。
- **Validation** 调用图、验证范围和限制见 [ADR 0200](docs/adr/0200-single-query-executor.md)。

### 2026-12-18 — 阶段 A 第 3c-3 刀接管中

- **Fixed** 恢复 DOUBLE 列与定点子查询的 UPDATE、科学计数法的 IN 和量词赋值，直查及两种预处理的等价投影也可执行。混合比较按 DOUBLE 求值，纯定点保留原精度。补充锁定读、事务与交叉类型回归，限制见 [ADR 0199](docs/adr/0199-unify-vector-executor-p3c3.md)。

- **Fixed** 子查询描述与列批投影共享定点常量绑定，修复 SET 空集和非空赋值报 1105、定点比较误拒绝和整数进位触发的格式化崩溃。补充真实 MySQL 三入口重绑、精度边界和写入回滚测试。SET 预处理和浮点变量读取仍有限制，见 [ADR 0199](docs/adr/0199-unify-vector-executor-p3c3.md)。

- **Changed** 行外层的子查询按绑定的依赖槽探测，取消按调用者、整数类型和静态单行证明选择执行器的限制。独立 IN 的扫描缓存可从 MARK 构建提取等值键。
- **Tests** 同名列 JOIN、无 LIMIT 标量、独立 EXISTS 和扫描缓存有物理构建与旧物化计数对照。客户端复用已准备语句验证第二行错误和恢复。删除旧物化和分组求值链，写入断连独立验证，验证范围见 [ADR 0199](docs/adr/0199-unify-vector-executor-p3c3.md)。

- **Fixed** 关联表达式、跨级依赖和集合分支共用候选分区，保留 CASE、空集、重复行、NULL 和分页语义。分区结果在同次执行内按完整依赖复用，易变计算保留外行身份。
- **Removed** 删除旧 JOIN 过渡目录、子查询独立预算和表达式回调。保留锁跟踪、视图授权、事务自读及扫描键提取。
- **Fixed** 无冲突的直接整数主键序列在显式事务中分块写入，取消后按语句检查点回滚。存储格式不变。

### 2026-12-17 — 单机架构与开发顺序

- **Changed** 按主线梳理[架构](docs/architecture.md)、[代码导览](docs/code-layout.md)与 [ABI 15.3](docs/native-api.md)，发布 [A–F 开发路线](docs/roadmap.md)，[归档旧方案](docs/archive/README.md)。
- **Validation** 文档变更，核对源码、文档链接和门禁入口。未变更运行行为，未据此提升能力状态。

### 2026-12-17 — 阶段 A 第 3c-2 刀补修关联子查询

- **Fixed** 普通标量与列批共用加减乘的数值结果类型。关联 INT 算术在结果行与准备元数据中声明有符号 BIGINT，执行时继续检查溢出。
- **Fixed** 普通表的表达式子查询与 DISTINCT 查询块在准备时使用执行侧的绑定。合法排序和分页沿用绑定投影，准备阶段只描述结果。
- **Validation** 三种 MySQL 入口、错误阶段与独立对照见 [ADR 0198](docs/adr/0198-unify-vector-executor-p3c2.md#补修一的输出类型和准备绑定)。

### 2026-12-17 — 阶段 A 第 3c-2 刀关联子查询

- **Changed** 单层确定性关联可用完整外层依赖选择候选列批，复用现有聚合、HAVING、排序、LIMIT 和 SINGLE/MARK。直接等值分组切片复用一次右侧构建。
- **Validation** 三种 MySQL 入口、固定 MO 原例对照、执行计数和保留路径见 [ADR 0198](docs/adr/0198-unify-vector-executor-p3c2.md)。

### 2026-12-17 — 阶段 A 第 3c-1 刀补修常量分组

- **Fixed** 分组比较与执行折叠共用类型化常量求值。确定且有界的同型表达式可匹配同一分组值，参数、会话依赖、易变调用和运行时错误保留原语义。
- **Validation** F/G 原样 38 条恢复直查并补齐两种预处理共 76 个入口。固定 MO 原样拒绝，分层对照和手算一致。设计及限制见 [ADR 0197](docs/adr/0197-unify-vector-executor-p3c1.md)。

### 2026-12-17 — 阶段 A 第 3c-1 刀补修普通分组

- **Fixed** 普通表、视图和派生表的分组列共用列槽解析，匹配同一来源的三级限定和短写。等值纯整数算式共用分组位置，独立参数、类型和运行期错误保留。
- **Fixed** 重复的易变分组表达式在 SELECT、HAVING、ORDER BY 读取分组结果。独立投影和聚合参数各自求值。普通分组与子查询分组在三种入口共用列批绑定。
- **Validation** 原样 18 条覆盖 42 次原有成功恢复及 12 次历史预处理缺口，参照及范围见 [ADR 0197](docs/adr/0197-unify-vector-executor-p3c1.md)。

### 2026-12-16 — 阶段 A 第 3c-1 刀统一分组绑定

- **Fixed** 分组表达式按各查询块的列绑定和参数位置识别。恢复普通表、视图和派生表中 33 条带括号或有无限定符的等价写法。SELECT、HAVING 和 ORDER BY 复用已绑定的分组值。
- **Fixed** 含独立参数的非法分组在 SQL 和二进制准备期报告 20302 / HY000。普通分组、子查询分组及集合分支一致。正确的别名、序号和按列分组支持反复换参。
- **Validation** 三种 MySQL 入口、固定 MO 回放和执行计数见 [ADR 0197](docs/adr/0197-unify-vector-executor-p3c1.md)。复杂关联、每组 LIMIT、历史读和视图定义沿用既有边界。

### 2026-12-16 — 阶段 A 第 3c-1 刀补修分组子查询

- **Fixed** 普通表的分组子查询在直查、SQL PREPARE 和二进制 PREPARE/EXECUTE 共用列批绑定。外层未分组列仍在准备期报告 20302，标量多行在执行期报告 20101。
- **Fixed** SELECT、HAVING 和 ORDER BY 复用已经求值的子查询分组键，保留别名、位置和各自独立的预处理参数。普通表、视图和派生表的专项矩阵恢复 51 条，补齐 12 条。
- **Validation** 独立逐行对照、三种 MySQL 入口、分阶段资源计数和固定 MO 原例见 [ADR 0197](docs/adr/0197-unify-vector-executor-p3c1.md)。保留复杂关联、每组 LIMIT、历史读和视图定义的既有边界。

### 2026-12-16 — 阶段 A 第 3c-1 刀统一子查询结果

- **Added** 单列六种比较的 ANY、SOME 和 ALL 接入查询绑定。列批执行器直接求值独立标量、EXISTS、IN 和量词比较，也能按等值键批量处理简单关联。对无候选组、有 NULL 的组和多行标量分别求值。
- **Changed** 独立右侧按语句构建。确定且作用域相同的右侧可以跨查询块共享。内表键和比较键按查询预算计费，兼容域的 IN 使用哈希探测。保留复杂关联、COUNT 空输入、每组 LIMIT 及视图定义限制。
- **Validation** [ADR 0197](docs/adr/0197-unify-vector-executor-p3c1.md) 记录固定 MO 复现、三种 MySQL 入口、执行计数和原例证据。

### 2026-12-16 — 更新架构与验收规则

- **Changed** [开发规则](AGENTS.md) 以固定 MO 为兼容基线，允许经验证的增强。明确执行路径切换、资源控制、逐条回归比对和工作树授权要求，移除已完成的行存清理待办。
- **Validation** 核对文档链接、Make 目标、源码约束和差异格式。仅改文档，未运行全量集成测试，未变更运行时行为或兼容性声明。

### 2026-12-16 — 阶段 A 第 3b 刀统一查询来源

- **Fixed** 含 IVFFlat 索引的表在派生、集合、CTE、视图及写入来源中按查询形状选择扫描。符合条件的向量近邻查询在物理扫描时读取索引。修复视图外层的相关子查询和多列 IN，保留调用者授权与缺对象诊断。恢复固定 MO 对 EXCEPT ALL 和 MINUS ALL 的拒绝。
- **Fixed** 恢复视图、派生和集合来源的编译诊断。相关子查询保留缺列、缺别名和 GROUP BY 错误，标量列数及 ORDER BY 位置错误在执行和准备阶段一致返回。
- **Fixed** 恢复视图、派生表、CTE 和集合分支中嵌在标量表达式里的聚合，以及仅在 ORDER BY 出现的本层聚合。分组、WHERE 聚合和标量类型错误在执行与准备阶段保留具体诊断。分组后引用原始输入行的关联求值仍显式受限。补修验证覆盖 51 条专项的三种协议入口、跨来源对照、写入原子性和重开后读取。
- **Changed** 集合、表函数、派生查询、非递归 CTE 和视图接入向量化物理计划。集合状态和共享派生结果使用语句预算。视图按持久定义的库、快照和安全身份绑定。CTAS、INSERT SELECT、连接写入和锁定读沿统一来源入口。保留普通多表 SELECT 直接连接持久视图的既有拒绝。
- **Removed** 删除旧派生和视图查询执行文件、InlineRows、派生结果 memo 及视图重复包装。保留关联求值和普通查询回退供后续刀次迁移。
- **Validation** 以同一个普通构建回放固定 MO 的 13 份原例，逐语句对照 1,251 项匹配及 53 项历史差异。Q15 保留原 SQL，检查物理聚合在内存及溢写条件下的结果、取消恢复和预算归还。补修另含 Linux 内核和 MySQL 文本、SQL PREPARE 及二进制 PREPARE 回归。证据路径见 [ADR 0196](docs/adr/0196-unify-vector-executor-p3b.md)。

### 2026-12-16 — 重写项目首页

- **Changed** [README](README.md) 明确以替代 MatrixOne 为目标，区分兼容目标与当前单机能力。新增架构图、MatrixOne 对照和可运行的向量化示例，纠正旧库升级说明。历史性能数据保留原始记录链接。
- **Validation** 核对链接、图表、Compose 配置和 Make 目标。MySQL 8.4 客户端连接隔离容器中的 3a 验收构建，订单合计为 380，最近商品为 2、距离为 1。仅改文档，未重建镜像或重跑全量门禁。

### 2026-12-16 — 修复 3a JOIN 回归

- **Fixed** 多表 UPDATE 和 DELETE 按视图定义库、持久来源和权限链读取，阻止因同名表或临时表造成的误写、误删及 INVOKER 权限绕过。JOIN PREPARE 只绑定派生输入与序列，溢出和零步长延至执行时报错。
- **Changed** 物理树直接向派生消费者交付行并响应提前停止。删除过渡投影接口，恢复 7 个与 JOIN 无关的 RocksDB 文件。
- **Added** 独立写入及回滚、真实客户端准备与执行、权限、关联 IN / NOT IN、视图 CTE、构建方向和预算回归。见 [ADR 0195](docs/adr/0195-unify-vector-executor-p3a.md) 和[兼容矩阵](docs/compatibility.md)。
- **Validation** 修复前 7 个写入及准备反例失败，修复后连同正常序列用例 8/8 通过。Docker 定向集成 55 项、内核 53 项、真实客户端 2 项通过。宿主机清单核对 545 个文件、Python 58 项、diff 检查通过。`make check-docker` 退出 0，Rust 1,983 项通过、40 项忽略，Go race、vet 和版本检查通过。普通发布构建前两次因内存不足退出 2，调整编译器内存回收后退出 0，保留 thin LTO 和单代码生成单元。8 份原始文件与基线相比无新增差异，既有 43 项差异、3 项忽略。固定 MO 的视图写入、序列行数、错误码和字段标志仍有差异。

### 2026-12-16 — 阶段 A 第 3a 刀收口 JOIN 执行（852db609）

- **Added** `execute/` 补齐哈希及嵌套循环连接、外连接匹配跟踪、有预算约束的溢写，以及连接条件绑定、运行时过滤和物理计划路由。相关表函数通过有候选预算的 APPLY 算子执行。溢写子进程测试实跑并检查临时文件清理。
- **Changed** 普通多表 SELECT、多表 UPDATE 的连接读取和 3b/3c 调用方统一进入向量执行器。运行时过滤守卫同时核对 SQL 结果、过滤发布与裁剪以及 EXPLAIN。修复 JOIN 范围内的关联列解析、分组子查询候选键预算、全文绑定及锁定读的行身份传递。单表 MATCH 投影和谓词继续复用倒排候选扫描。修正仓库内 RocksDB 的隐式生命周期写法、无调用导入与无效宏属性。
- **Removed** 退役旧 `join.rs`、`join/external.rs` 和 `join/codec.rs`，移除失去调用方的扫描、表达式及统计辅助代码。保留 `join/mod.rs` 中仍有调用方的共用辅助代码。
- **Docs** 相对 `65c1e8ba`，55 个文件增加 5,724 行、删除 12,788 行，净减 7,064 行。`execute/` 中 `return Ok(None)` 由 140 处变为 162 处。`make inventory` 刷新 544 个文件的行数。[ADR 0195](docs/adr/0195-unify-vector-executor-p3a.md) · [兼容矩阵](docs/compatibility.md) · [代码清单](docs/code-size-report.md)
- **Validation** 最终 `make check-docker` 退出码 `0`，墙钟耗时 22 分 05.40 秒。Python 58 项通过（0.774 秒）。Rust 共 1,972 项通过、40 项忽略、0 项失败，其中 bridge 5 项通过、1 项忽略（1.91 秒），内核单元 860 项通过、37 项忽略（456.93 秒），内核集成 1,107 项通过、2 项忽略（741.34 秒）。共享 CTE 物化复用、真实 MySQL 客户端和进程恢复检查通过。Go 竞态检查 5 个包通过，另 1 个包无测试。`cargo fmt` 检查、Clippy、`go vet` 与版本探测均通过。`python3 scripts/code_inventory.py` 退出码 `0`。

### 2026-12-15 — 阶段 A 第 2 刀收口：拆分 `execute/compile/`、抽离 `aggregate/core.rs`、`execute/window.rs` 接入 `Budget`/spill 并整文件删除 `window.rs`

- Added：新增 `crates/kernel/src/aggregate/core.rs` 抽离纯聚合累加器/精度/键/荷载辅助逻辑（`Operation`、`decimal_sum_result`、`decimal_avg_result`、`scalar_key`、`payload`、`charge`、`numeric_add`、`finish_avg_cell` 等），由 `execute/` 与 `aggregate.rs` 共用；新增 `crates/kernel/src/execute/window.rs`（`WindowPlan`、`needed`、`contains_in_current_query`、`plan`、`execute`、`execute_rows`），接入 `batch/lease.rs` 的 `Budget` 与 `execute/spill.rs`（`ExternalSortRuns::merge_with_keys`），移除原 4 MiB 硬上限；将 `execute/compile.rs`（7,002 行）机械拆分为 `crates/kernel/src/execute/compile/{mod,aggregate,expr,join,select,subquery,tests}.rs` 目录。
- Changed：`execute/route.rs`（`is_single_table_select`）在 `Mode::Legacy` / `MORS_EXEC_ENGINE=legacy` 下也不再回退老单表查询、单表聚合、`SELECT DISTINCT` 与窗口驱动，并移除 `batch_aggregate_disabled()` 回退；`query.rs::select_rows_with` 对第 3 刀尚存的 join/derived/prepare 窗口路径改调 `execute::window::{plan, execute_rows}`；将 `has_subquery` 迁至 `bind.rs`、`secondary_lookup` 迁至 `expr.rs`，解除 `write.rs`、`ivfflat.rs`、`engine/select_lock.rs` 及 `views.rs`（聚合判定）对 `query::` / `aggregate::` 壳的依赖；为 `execute/physical.rs`、`storage/column_engine/read.rs` 补齐块裁剪/字节统计与 `exec_guard` 追踪，并在 `execute/compile/select.rs` 增加 `validate_where_literals`（`Date` 与 `Between` 除零检查）。`execute/` 中 `return Ok(None)` 数量由 `143` 降至 `140`。
- Removed：整文件删除 `crates/kernel/src/window.rs`（896 行）及 `lib.rs` 中 `mod window;` 声明；删除 `query.rs`（净减 219 行）与 `aggregate.rs`（净减 337 行）中被替代的单表/窗口/已退役并行计数逻辑，仅保留 `pub(crate)` 最小壳并标注 `TODO(cut-3a/3b/3c)` 供第 3 刀迁移；清理 `read_authoritative_tests.rs` 中针对已退役 `aggregate.rs` 并行路径的过时断言。
- Docs：更新 `docs/adr/0194-unify-vector-executor-p2.md` 与 `docs/code-size-report.md`（`make inventory`，546 个文件）。
- Validation：工作树 `.claude/worktrees/exec-unify-p2` 内 `make check-docker` 退出码 `0`（耗时 14 分 59 秒；Python `unittest` 58 项通过、0.732 秒；`mors-bridge` 5 通过、1 忽略、0 失败、1.34 秒；`mors-kernel --lib` 869 通过、37 忽略、0 失败、288.69 秒；`mors-kernel --test integration` 1107 通过、2 忽略、0 失败、451.89 秒；`go test -race` 5 包全绿、`go vet` 与 `./bin/mors version` 通过）。

### 2026-12-15 — 阶段 A 第 2 刀：全量聚合、去重、窗口函数与单表查询收拢到 `execute/`

- Added：`execute/physical.rs` 扩展 `AggregateSpec` / `AggState` 复用 `aggregate/{median,bitwise,statistics}.rs` 实现 `MEDIAN`、`BIT_AND`/`BIT_OR`/`BIT_XOR`、`STDDEV`/`STDDEV_POP`/`STDDEV_SAMP`/`VAR_POP`/`VAR_SAMP`/`VARIANCE`、`ANY_VALUE`、`GROUP_CONCAT`（含多参数、`SEPARATOR`、65535 字节限制）及 `SUM`/`AVG`/`MIN`/`MAX`/`MEDIAN`/`STDDEV*`/`VAR*` 的 `DISTINCT` 变体，保持 4 MiB 状态预算与外排 spill 语义；新增 `PhysicalOp::Window(Box<WindowOp>)` 复用 `window::plan` 与 `window::Plan::execute`；`KeyAtom`/`KeyRef` 补齐 `Binary`/`DateTime`/`Timestamp`/`Time` 标量键；`DataBatch::push_projected_exec_value` 与 `BoundExpr` 支持 `GROUP_CONCAT` 跨 `Text`/`Binary` 字节结果；新增 `phase_a_cut2_single_table_aggregates_distinct_window_and_dual_parity` 专项单测验证 `LAST_ROUTE == Mode::Vector` 与 `Mode::Legacy` 一致性。
- Changed：`execute/compile.rs` 解除 `requires_group_plan` 与 `contains_sleep` 回退限制（并在常量折叠中跳过 `SLEEP`）、支持 `GROUP BY` 位置序号解析与聚合嵌套检查、支持 `SELECT DISTINCT` 全标量类型与 `ORDER BY` 列表校验、支持复杂 `HAVING` 与聚合后窗口组合；`execute/route.rs` 保留 `DecimalSum` 并行双扫特化路径以维持冷块并行读取；`query.rs`（2,912 行）与 `aggregate.rs`（4,721 行）因 `Mode::Legacy` 对照测试、视图、历史快照、`prepare` 与第 3 刀多表/子查询仍需调用而暂留共用路径；`execute/compile.rs` + `execute/route.rs` 的 `return Ok(None)` 计数由 111 变为 133（`compile.rs` 126、`route.rs` 7，主因 `build_output_pipeline` 由 `Option` 转为 `Result<Option>` 传播精准绑定错误）。
- Docs：新增 `docs/adr/0194-unify-vector-executor-p2.md`，同步刷新 `docs/code-size-report.md`（`make inventory`，539 个文件）。
- Validation：容器 `make check-docker` 退出码 0（Python 58 通过、0.718 秒；`mors-bridge` 5 通过、1 忽略、1.21 秒；`mors-kernel --lib` 868 通过、37 忽略、0 失败、299.68 秒；`mors-kernel --test integration` 1107 通过、2 忽略、0 失败、670.25 秒；`go test -race`、`go vet` 与 `./bin/mors version` 全绿）。

### 2026-12-15 — 阶段 A 第 1 刀：统一向量化执行器 `execute/` 底座并消除 `prepare` 闭包寄生

- Added：`ScanOp` 接入未提交事务自读（`View::scan_column_rows` 合并冷热已提交行与 `WriteTransaction`/`SqlWrites` 私有增量）、索引点查（`ScanLookup::PrimaryPrefix` / `SecondaryIndex`）、会话临时表（`View::with_scan_with_io` 支持 `temporary`）、虚拟系统表与订阅表；`BoundExpr`/`BoundPredicate` 新增 `ScalarFallback` 统一标量兜底路径，复用 `crate::expr::eval` 与 `EvalContext` 执行长尾标量表达式。新增 4 项 `p1_*` 专项单测验证事务自读/回滚/保存点、PK/前缀/二级索引不退化全表扫描、`ScalarFallback` 值与 wire 元数据对齐以及临时表/系统表可见性。
- Changed：`compile_select` 直接产出 `(PhysicalPlan, Schema, Vec<Column>)`，独立构造 wire 元数据并彻底消除 `execute/route.rs`、`engine.rs` 与 `DecimalSum` 中的 4 处老执行器 `prepare` 闭包/元数据寄生调用；收拢 `engine.rs` 查询分发入口并补齐 `authorize_query_relations` 对子查询/派生表/CTE 关系的权限与系统表可见性校验；修复 `compile.rs` 中布尔链平衡与 `combine_conjuncts`/`combine_disjuncts` 线性深树导致的栈溢出。`execute/compile.rs` + `execute/route.rs` 中的 `return Ok(None)` 由 113 降至 111（`compile.rs` 104、`route.rs` 7），`prepare` 闭包由 4 降至 0。
- Removed：删除 `execute/route.rs` 中的 `select_derived`、`select_cte`、`single_table_index_lookup` 及 `select_general` 的 `prepare` 闭包参数，并移除 `engine.rs` 对应的 3 处老执行器 `prepare` 闭包与 `route::select` 中的 `query::select_ordered(..., true, ...)` 元数据调用。
- Docs：新增 `docs/adr/0193-unify-vector-executor-p1.md`，同步刷新 `docs/code-size-report.md`（`make inventory`，539 个文件）。
- Validation：容器 `make check-docker` 退出码 0（14 分 07 秒；Python 58 通过、0.743 秒；`mors-bridge` 5 通过、1 忽略、1.17 秒；`mors-kernel --lib` 867 通过、37 忽略、0 失败、288.93 秒；`mors-kernel --test integration` 1107 通过、2 忽略、0 失败、438.97 秒；内含 `make build` 与 `go test -race`、`go vet`、`./bin/mors version` 全绿）。

### 2026-12-15 — 整块移除旧行存与派生列块，存储格式升至 91

- Removed：整文件删除 `crates/kernel/src/storage/column_blocks.rs`、`crates/kernel/src/rocks/columns.rs`、`crates/kernel/src/rocks/generation.rs` 及仅服务于派生列块编码的 `crates/kernel/src/batch/packed.rs`；清除全仓 `ROWS`（`rows_v1`）读写路径、`column_candidate`、`column_service` 双布局开关与 `Engine::open_column_candidate`，并删除因移除旧行存而无调用的 `DataBatch` 行扫描/打包、旧索引 `prepare`/`clone` 路径及纯行存双布局过时测试。
- Changed：`STORAGE_FORMAT_VERSION` 升至唯一版本 `91`；新建空库不再建 `rows_v1` 表、不再写 `column_service` 标记，打开非 `91` 版本目录（含 1、83、89、90、92）一律返回 1235 拒读且不改写磁盘；PITR 历史记录使用独立标记 `\0pitr_history_v1` 与内部行历史前缀 `\x01pitr_row\0`。
- Docs：新增 `docs/adr/0192-single-column-engine.md`，同步更新 `docs/architecture.md`、`docs/code-layout.md` 与 `docs/code-size-report.md`（`make inventory`，539 个文件）。
- Validation：容器 `make check-docker` 退出码 0（14 分 32 秒；Python 58 通过；`mors-bridge` 5 通过、1 忽略；`mors-kernel --lib` 863 通过、37 忽略、0 失败，289.80 秒；`mors-kernel --test integration` 1107 通过、2 忽略、0 失败，447.53 秒；`go test -race`、`go vet` 与 `./bin/mors version` 通过）；容器 `make restore-wire-crash` 退出码 0（5 分 49 秒；28 条强杀恢复路径全部通过，13.695 秒）；容器普通 `make build` 退出码 0（2 分 32 秒）。`crates/kernel/src/` 对旧行存符号自检为 0 命中，`scripts/code_inventory.py` 退出 0。

### 2026-12-14 — 全部入口切到列存，并补齐 CTAS 与临时表

- Changed：`Engine::open` 与 `Engine::open_with_isolation` 新建和打开的库都使用列布局（`column_service = 1`）。`Engine::open_service` 仍使用服务初始化、`HyperClockCache` 和 `READ COMMITTED` 实际隔离；展示隔离级别不变。存储格式版本仍是 90。
- Added：列存 `CREATE TABLE AS SELECT` 在同一写事务里建表并写入查询结果，覆盖空结果、非空结果、索引来源、显式列定义拒绝、失败回滚、事务内可见和重启读回。`CLONE` 继续走已有列拷贝。
- Changed：会话临时表使用私有内存 RocksDB 的列布局。热行留在该库内，不启动 `column-maintenance`，也不写本地 `MOBJ`。保存点回滚和 64 MiB 预算仍作用在这份私有库上。删除临时库时清理列目录、热行和索引。
- Limits：显式事务里的 `CREATE TABLE LIKE` / `CLONE`、带动作的外键，以及 JSON/向量主键，仍不在列存上实现。旧行存代码还在，入口不再创建无列标记的库。无 `column_service = 1` 的格式 90 目录会被拒绝。
- Validation：容器 `make check-docker` 退出码 0（耗时 12 分 42 秒）。Python 58 项通过；`mors-bridge` 5 通过、1 忽略、0 失败；`mors-kernel --lib` 897 通过、39 忽略、0 失败（271.80 秒）；`mors-kernel --test integration` 1107 通过、2 忽略、0 失败（454.03 秒）；`go test -race`、`go vet` 与 `./bin/mors version` 全部通过。

### 2026-12-14 — 开发库只保留存储格式 90

- Changed：行存 `Engine::open` 与列存 `Engine::open_service` 共用 `STORAGE_FORMAT_VERSION = 90`。新建空库先写入该版本；列存服务同时写 `column_service = 1`。已有目录的版本不是 90 时，打开和 `verify_storage` 返回 1235，不改写已提交数据。列布局只看该标记。
- Removed：删除 v1–v89 的版本区间兼容、`FormatFeature` 增量升级、运行时 `version.max(N)`，以及 `ivfflat_entries_v1`、`mors.redb`、旧对象目录、`MLAY v1`、`MOBJ v1` 和列存 v84–v89 的原地迁移。新库直接写当前 `MLAY v2` 与 `MOBJ v2`。旧行存本体留到下一步。
- Validation：容器 `make check-docker` 退出码 0，墙钟 455.28 秒。内核库测试 897 通过、0 失败、39 忽略（275.98 秒），集成测试 1106 通过、0 失败、2 忽略（141.01 秒），Python 58 项通过，`go test -race` 通过。`make restore-wire-crash` 退出码 0，28 条强杀恢复路径通过（16.80 秒）。随后 `make build` 退出码 0，发布桥接库编译 2 分 21 秒，墙钟 143.51 秒。格式门禁覆盖版本 1、83、89、91 的拒绝，以及新建库版本 90 的重启、快照、恢复和损坏拒绝。
- Limits：不读取、不升级旧开发库。序号 sidecar 与查询结果 sidecar 自己的记录版本不变。

### 2026-12-14 — 加快 make check 的链接和容器验证

- Changed：`crates/kernel/tests/` 的 176 个独立集成测试并入一个测试 crate。入口是 `tests/integration.rs`，各文件在 `tests/integration/` 下用 `#[path]` 声明。子进程测试用 `spawned_test_name(concat!(module_path!(), "::..."))` 去掉 crate 根前缀。没有删除或跳过测试。
- Changed：`make check` 构建发布桥接库时设置 `CARGO_PROFILE_RELEASE_LTO=false` 和 `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`。`Cargo.toml` 的 `[profile.release]` 仍是 `lto = "thin"`、`codegen-units = 1`，单独的 `make build` 不带这两个覆盖。
- Added：`scripts/stage_bridge_archive.py` 在设置了 `CARGO_TARGET_DIR` 时，把 `target/release/libmors_bridge.a` 指到实际归档，供 cgo 和 `NATIVE_ID` 读取。`make check-docker` 用 `deploy/Dockerfile.check` 挂载源码和 Git 元数据，把 Cargo/Go 缓存放在 Docker 命名卷上，测试临时文件放在容器 `/tmp`。容器内 Rust 链接使用 `lld`，并把 `127.0.0.1` 列入 `NO_PROXY`。原生 Linux 和 CI 仍直接执行 `make check`。
- Validation：空命名卷上的 `make check-docker` 退出码 0，容器内 `make check` 19 分 00 秒。同一卷再跑一次退出码 0，约 7 分 01 秒。`cargo test --workspace --locked` 合计 2010 通过、45 忽略、0 失败。三个子进程父测试通过，子进程各自出现一次 `running 1 test`。Python 58 项通过，其中 4 项是新增的桥接路径测试，原有 54 项仍在。`go test -race`、`go vet` 和 `./bin/mors version`（kernel 0.0.1、abi 15.3、feature_bits 31）通过。随后不带 check 覆盖的 `make build` 退出码 0，release 重编 4 分 52 秒，`codegen-units=1`，`libmors_bridge.a` 含 LLVM bitcode。`/cargo-target` 约 17GiB（debug 14GiB）。
- Limits：`make check` 产出的发布静态库关闭了 LTO，不能当作性能对照二进制。`mors-bridge` 同时是 `staticlib` 和 `rlib`，Cargo 不会对这个 crate 传 `-C lto=thin`；`make build` 使用的是清单里的 release profile，和改动前同一条 Cargo 规则。`make check-docker` 才使用 `lld`。

### 2026-12-14 — 拆除实验、配对提交与 W4 诊断

- Changed：删除 `experiments` feature、`make experiments`、实验 bin，以及可选依赖 `rusqlite` 和 `usearch`。`AGENTS.md` 采用 `main` 的开发规则，并去掉已经不存在的 `make experiments` 半句。模块级 `#![allow(dead_code)]` 白名单清空为 `frozenset()`。
- Changed：删除配对提交（`pair_admission`、`ready_ingress`，以及 `WriterLease` 上的配对计数字段）。同步删除只服务该路径的 RocksDB `commit_without_sync`、锁计数和不等待锁垫片。普通写租约和同步提交保留。
- Changed：删除 W4 内部诊断，包括扫描、CTE、JOIN 和批处理遥测环境变量、诊断模块和只为诊断服务的单测。默认 SQL 结果路径不变。JOIN 构建上限仍是 128 MiB 常量。`MORS_EXEC_ENGINE` 保留。
- Changed：删除只覆盖旧开发库二进制的忽略测试、写路径手工采样，以及依赖外部 Q21 文件的忽略测试。三条非点更新行锁回归并入 `engine/row_locks.rs`。崩溃注入和集成测试的子进程入口保留。
- Changed：删除未接入的 Q9 分组与排序实验、关联实验、列块私有写模块和语句阶段采样。网关协议包删除服务端未调用的 caching_sha2 全量认证、TLS 证书生成和客户端连接构造；测试用的空 Handler 留在测试文件。`pingcap/errors` 与 `pingcap/tidb/pkg/parser` 改为间接依赖。
- Changed：`compatibility/results/` 与 `experiments/results/` 的静态快照不再入库。历史 CHANGELOG 条目不改写，其中指向这些快照的链接不再对应文件。
- Changed：按删除后的源码重写 `docs/code-size-report.md`，当前清单 540 个文件。
- Changed：加载崩溃测试不再等待已删除的 `generation_seal` 和 `column_scan` 诊断输出。强杀前确认数据目录已经增长，SQL 计数、求和、更新和重启断言保留。
- Validation：隔离 Linux 容器 `mors-cleanup-mo-capability` 中，仓库 `target/release` 指向 `CARGO_TARGET_DIR=/cargo-target` 的产物后，`make check` 退出码 0。Python 54 项通过。`cargo test --workspace --locked` 的 180 个完整测试目标合计 2010 通过、45 忽略、0 失败。`go test -race -count=1 ./cmd/... ./internal/...` 通过。`./bin/mors version` 返回 kernel 0.0.1、abi 15.3、feature_bits 31。随后 `make restore-wire-crash` 退出码 0，`TestRocksRestoreWireCrash` 的 28 个子测试通过。最后普通 `make build` 退出码 0。
- Limits：不读取旧磁盘格式。诊断环境变量不再被读取，不能用来打开扫描或 JOIN 事件。加载崩溃测试不再从诊断日志断言列扫描块数。

### 2026-12-13 — 开发方向与模块级死代码门禁

- Changed：`AGENTS.md` 固定对外只对齐 MatrixOne 可观察行为。存储只留 RocksDB 热层加本地不可变 MOBJ 冷列块，执行只沿 `execute/` 向量化列批；单机契约达标前不启动分布式。开发阶段不维护旧磁盘格式兼容。
- Changed：实验、探针和未落地的默认关闭开关在合入 `main` 前拆除。不再把 `make experiments` 当作长期门禁。大体积跑批产物不入库。
- Changed：`scripts/code_inventory.py` 拒绝内核和 bridge 生产代码新增模块级 `#![allow(dead_code)]` 或 `#![allow(unused)]`。缩减式白名单只保留 `storage/column_engine/{layout,mvcc,catalog}.rs` 与 `rocks/sql_writes.rs`。
- Validation：Python 3.12 下 `scripts/code_inventory.py` 退出 0；`unittest discover -s scripts -p 'test_*.py'` 124 项通过。重算清单时，过期的 `text_test.go` 行数由 58 更正为 59。本次未改 Rust/Go 实现，未跑完整 `make check`。

### 2026-12-13 — SUBSTRING 重载和文本、BLOB 结果列

- Fixed：`SUBSTRING`、`SUBSTR` 和 `MID` 共用字面量与列类型的重载判定；准备阶段即确定结果类型，空结果也保留相同字段元数据。TEXT 和 BLOB 的协议显示宽度沿用固定 MatrixOne 的零计划宽度，存储和载荷上限不变。
- Validation：隔离 Linux 通过 17 项 Rust 定向测试和 34 项 Go 网关竞态测试。固定 MatrixOne 原件 `SUBSTRING` 由 177/259 提升到 259/259，`LEFT` 与 `RIGHT` 保持全过。文本字段单测分别断言计划字符集 33 和缺少宽度时的回退字符集 46。见[逐文件对照](compatibility/results/2026-12-13-string-slices-linux-arm64.md)。

### 2026-12-13 — MEDIAN 和按位分组聚合

- Added：支持 `MEDIAN`、`BIT_AND`、`BIT_OR`、`BIT_XOR`，复用现有分组、空值处理和语句资源预算。数值中位数返回 `DOUBLE`，受支持的定点输入保留精度；整数按位聚合返回无符号 64 位结果。
- Validation：26 项聚合集成测试和 1 项内存预算测试通过。隔离 Linux `make check` 通过，官方回放使用同一份发布二进制。固定 MatrixOne 原件通过 118/118 和 104/104（另有 6 条上游忽略）；两份近邻原件无丢失匹配。见[逐文件对照](compatibility/results/2026-12-13-grouped-aggregates-linux-arm64.md)。
- Limits：窗口、持久视图、角色规则、`BIT` 列和 `DECIMAL256` 中位数留待后续。验证范围见[兼容性矩阵](docs/compatibility.md)。

### 2026-12-13 — 稳定 RocksDB 语句取消回归测试

- Fixed 用真实行锁阻止待取消的 `UPDATE` 提前完成，保留 10 毫秒取消期限和原生错误码断言。
- Validation 覆盖取消后释放语句锁、保留事务锁，以及提交重开后的数据状态。只修改测试，存储和事务实现保持原样。

### 2026-12-13 — 大表主键变更与事务私有列块复制

- Changed 符合条件的列存 `DROP PRIMARY KEY` 可原子复用现有冷列块。无主键、无索引表的独立整数序列和普通直拷可按有界写批暂存。
- Changed 已启用格式 89 时，在显式事务中新建的无索引 `INT` 表可直接接收完整 `INT` 列投影，以已有列对象保留读己之写、保存点、回滚和原子发布。其他来源和目标保持原路径。详见 [ADR 0178](docs/adr/0178-rocksdb-column-engine.md#2026-12-13-事务内直接-int-列复制)。
- Fixed 更新既有 `UNION` 集成测试，分别断言定点小数字面量和科学计数法字面量的类型和值，保持现有 SQL 实现。
- Validation 独立兼容工作树的普通 Linux 产物两轮 2,000 万行原件复制分别为 3.66 秒和 3.83 秒，随后计数、删表及提交均通过。基于 `main` 的候选单独执行集成和原件门禁。

### 2026-12-13 — 移除主线未用代码

- Changed：移除未接入的 MySQL binlog 协议分支和依赖；三个命令沿用网关的 `1235` / `0A000` 拒绝。移除批处理旧有效性缓存，保留原有编码和 NULL 位图。
- Changed：移除对比工具未调用的排序函数和空转的 `--mors-storage` 选项；工具仍使用指定的 mors 镜像。构建入口仍接受 `STORAGE=rocks-sql`。JOIN 溢写及列存 ID 的测试辅助接口仅在测试中编译。
- Fixed 按 MatrixOne 4.2.9 的 MySQL 协议实测修正 `UNION` 回归断言：整数与普通小数合并为 `DECIMAL(20,1)`；科学计数法仍覆盖 `DOUBLE`。

### 2026-12-13 — JSON 修改、私有片段边界和 JOIN 清理验证

- Added `JSON_SET`、`JSON_INSERT` 和 `JSON_REPLACE` 支持受限 JSON 路径，复用现有事务写回和回滚。持久视图定义仍不接受这些函数。
- Changed 利用写缓冲的两个有序索引取私有片段范围，保留片段编码、同步和发布顺序。
- Fixed JOIN 级联溢写测试检查本次故障创建的文件，避免并行测试的临时文件干扰。
- Validation 增加 JSON 路径与事务、片段边界回滚和 JOIN 故障清理检查；独立候选的 Linux 集成与固定 MO 原件待验收。

### 2026-12-13 — 条件表达式视图

- Added 支持在普通单来源视图中绑定 CASE 与条件函数，复用 v82 定义、事务和来源权限检查。
- Validation 第六十七版 Linux 条件表达式 6 项、视图 15 项通过，含回滚、预编译、重开和依赖失效。index.test 单跑第 69、70 行恢复，仍有 11 条差异。第六十七版 make check 中止，未执行该版恢复强杀与全量回放。官方回归尚未通过。

### 2026-12-13 — 整数流式写入与控制函数列类型

- Changed 按 ADR 0178 合并有界整数块共享对象写入，保持提交和故障清理边界。千万行主键 IGNORE 合成探针第六十三版 5.9885 秒，第六十五版 2.4904 秒，固定 6 秒读限时，单次结果。
- Fixed mo_ctl 的执行和预编译结果均声明 VARCHAR。修复分组失败测试中的无效 drop。
- Validation 第六十五版 Linux 定向 2+51 项通过，Clippy 未过。第六十六版控制屏障 3 过、1 个子进程入口忽略，分组故障 1 过，fmt、Clippy 和 inventory 通过。第六十三版全量 237 份通过。

### 2026-12-13 — 索引表全表删除

- Changed 保持 DELETE 的自增语义，符合条件的普通列存表在校验索引后沿用空表代际切换。新整数等值键按 [ADR 0091](docs/adr/0091-secondary-indexes.md) 缩短。
- Validation 第六十四版原件单跑 index.test 新增 8 条匹配，仍有 16 条差异。通过缺失索引、命名快照、旧读者、自增续号、重开和故障强杀测试。

### 2026-12-13 — 集合类型、整数二级键、重复键探测及报文变量

- Fixed 定点集合与文本负号转换。union_and_union_all 单跑 175 条匹配，union 尚有 1 条差异。
- Changed 普通整数二级键按目录编码，重复键写入每语句只定位一次表布局。双索引写入预算改善后，大批量删除仍有超时。
- Added 会话 max_allowed_packet 在本地上限内可设置并读回，set_operator 单跑 21 条匹配。
- Validation 第六十至六十三版各自定向 Linux、普通构建和真实驱动通过。第五十八版正式全量只有 236 份通过。

### 2026-12-13 — 私有版本检查与稠密索引读取

- Changed 普通批量对象按有界队列同步。事务内 REPLACE 可一次读取私有片段并查找最新版本。稠密二级键复用全文候选的可见性扫描。
- Validation 第四十八版独立 Linux 强杀与普通构建恢复通过。第五十八版单跑 replace_workspace 和删除账号后的集群快照恢复分别通过 19、204 条。第五十九版索引原件仍有 31 条差异。全量与单跑独立计分。

### 2026-12-13 — 批量对象和二级索引写入

- Fixed 普通列块预留路径碰撞时保留既有文件，部分文件由未发布对象回收流程处理。
- Added 空列存表的独立整数序列可将普通和可证明单射的唯一二级索引与目录同时提交。
- Validation 第五十三版全量新增 8 份，仍缺 134 份报告。第四十八版 Linux check 通过。第五十四版半写强杀与碰撞测试过，千万行自追加仍超时。第五十五至五十六版验证混合索引、失败回滚、读隔离及重开，官方 optimizer/index.test 单跑仍有 35 条差异和 1 条异常。

### 2026-12-13 — 重复列标题与集合投影

- Fixed 保留集合通配符和按序号排序中的列位置，避免外连接同名列误读首列影响去重。
- Validation 第五十二版四份删除账号快照恢复原件单跑通过。第五十三版 Linux 复现后修复，定向 1 项、相邻 58 项通过，minus 167 条单跑全过。union_and_union_all 仍有 4 条差异。

### 2026-12-13 — 事务清表、订阅库视图和账号清单

- Added 显式事务支持受限的列存表身份替换与重复清表。管理员可查询账号、目录数量及活跃和快照保留的列块容量。
- Fixed 订阅库列出表名时过滤发布方视图。保留源库清单和原关系绑定。
- Validation 第四十八版正式 228 份通过。第五十版发布故障、强杀、回滚、重开与相邻测试通过，四份此前失败的原件单跑通过。第五十一版订阅库单跑恢复两条匹配。第五十二版管理员权限、容量去重和相邻目录测试通过。仍有四个域超时。

### 2026-12-13 — 批量文件同步、历史建表语句与集合运算类型

- Changed 普通加载有界并行同步文件，保留目录同步与发布顺序。集合查询统一日期时间及近似数值的比较类型。
- Added 从命名快照查询已冻结的持久表建表语句。
- Validation 第三十九版独立 Linux 门禁全过。第四十四版全量有两条订阅库退化。第四十七版强杀两组通过，千万行自追加仍超时。第四十八版历史建表与相邻 77 项通过、1 忽略，第四十九版 Linux 定向共 46 项通过、4 忽略，含重复定向。

### 2026-12-13 — 批量身份预留与集合查询

- Changed 普通大块写入合并持久预留，保留独立计数器、耗尽边界、未知同步及故障恢复约束。
- Added 支持有界查询差集与交集，覆盖事务视图中历史和当前来源的组合。按固定 MO 拒绝差集 ALL。
- Validation 第四十五版 31 项相邻测试、两组强杀与 200 万行重开通过。千万行 IGNORE 和窗口自追加仍超时。第四十六版快照与 CTE 测试 12 项、内存及取消测试 1 项、相邻 76 项通过，另有 1 项忽略。

### 2026-12-13 — 序列投影、事务追加与整数表达式

- Changed 整数序列直接投影复用步进与取消检查，事务内批量追加复用已绑定列与常量。简单有符号整数算术预绑定，筛选时可批量计算非零常量取余。
- Validation 第四十二版 1+13 项、第四十三版 1+28 项、第四十四版 1+45 项 Linux 定向通过。第四十三版双连接 200 万行追加、隔离、回滚与重开通过。第四十二及四十三版官方单跑 insert_ignore 第 76 行仍超时。第三十九版全量只有 226 份通过。

### 2026-12-13 — 查询括号、分支作用域与批量对象同步

- Fixed 括号查询排序、限行以及 UNION 分支各自的 WITH 声明。补充跨账号权限、未使用声明和参数顺序测试。
- Changed 批量加载器可在准备下一块时同步已校验文件。回读、清理与发布前必须等待上一个任务结束，见 ADR 0178。
- Validation 第三十九版事务追加和重开探针通过。第四十版单跑 union 新增 13 条、fulltext 新增 1 条匹配。第四十一版 25 项存储测试和 2 组强杀恢复通过。各版证据独立，尚未全量通过。

### 2026-12-12 — 重复文档的倒排压缩和事务内追加

- Added 连续整数主键全文倒排区间与逐键例外，按可见文档份数计算词频和匹配数。格式与回退见 ADR 0152。
- Changed 第三十九版已分配隐藏行号的无约束依赖整数与文本追加复用原私有写集，省去中间 JSON 编解码和行键排序。
- Validation 第三十四版独立门禁通过。第三十八版修订 27 项全文、两组故障与强杀通过，单跑恢复两条建索引和两条计数，四份原件仍有差异。第三十九版定向 25 项通过，正式结果待核。

### 2026-12-12 — 唯一约束的物理索引与冷块定位

- Added 主键等价 UNIQUE 共用主键，新增可空唯一索引跳过含 NULL 的键。目录格式边界见 ADR 0091。
- Fixed 第三十七版连续整数主键同块修改重复解码。保留版本和覆盖层检查。
- Validation 第三十五版普通 388657390acc73e259072641f05d82d28587c387140f7ccbaa438136f1c60caf 正式 thirtyfifth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份中 226 过、616 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条报告内 56193 匹配、19760 差异、5798 异常、599 忽略。比第二十九版修订 875 份可比，整份无增减，新增 78 条匹配、失去 2 条。ddl/alter.sql 303、304、306 恢复，fulltext.sql 380 与 fulltext_bm25.sql 377 回填退化。 第三十六、三十七版定向通过，普通 group 单跑仍有 20 条差异。完整门禁未齐。

### 2026-12-12 — 有界序列投影与连接夹具

- Added 嵌套拼接中的整数序列按最宽端点验证，支持有界整数写入 BIGINT。
- Fixed 连接测试的热行准备与更新使用一个事务，防止常量批量写入提前封块影响显式封块布局。保留原裁剪、内存和结果断言。
- Validation 第三十三版全文单跑 205 / 6 和 190 / 5。第二十八版 check 退出 2，第三十四版对应连接定向 5 项通过，序列 11 项通过。普通 alter 仍有 73 条差异，group 23 条差异及 1 条异常，table_func_generate_series 56 条匹配。完整门禁待核。

### 2026-12-12 — 全文候选读取与文本 JSON

- Changed 密集的列存全文候选复用扫描与成员检查，保留原候选顺序、缺键错误、字节及行数限制。写事务用自己的快照估算冷块规模，仍由事务视图决定可见性。
- Added 文本与原生 JSON 列可混合使用 json 分词器，新增 DDL、写入和目录重开验证。
- Validation 第二十九版修订全量 226 份通过，134 份未报告，ddl/alter.sql 三条退化。第三十二版修订两项列存与 24 项全文测试通过，单跑两份全文原件仍有 26 和 25 条差异，均无异常。第三十三版 Linux 5 项定向与全文 25 项通过。第二十八版完整门禁发现连接测试失败。

### 2026-12-12 — 双引号批量写入与多列 JSON 全文检索

- Fixed 双引号常量及 REPEAT 与单引号共用整数序列写入宽度检查。第二十九版修订的两份全文单跑各新增 6 条匹配。第三十版独立 fulltext.sql 第 379 行写入恢复，第 380 行倒排回填仍超预算，412、414 行失去匹配。
- Added [ADR 0152](docs/adr/0152-parameterized-fulltext-match.md) 的多列原生 JSON 分词与目录重开校验。列间采用 ByteJSON 长度。暂不接受文本列的 json 解析器。
- Validation 第三十版 Linux 定向 10 项、普通 generate_series 原件 56 条通过。第三十一版 Linux 全文集成 24 项和 JSON 分词 2 项通过。正式回放独立登记。

### 2026-12-12 — 热索引冲突、对象目录同步与全文错误

- Changed 独立无损整数序列写入仅含热主键的表时，INSERT IGNORE 按实际可见版本过滤冲突。批量对象仍逐文件同步，同目录最后一个链接完成后、任何引用发布前统一同步目录。详见 [ADR 0178](docs/adr/0178-rocksdb-column-engine.md)。
- Fixed LIMIT 删除测试分别观测过滤前 33 行和过滤后 3 个写键。按 [ADR 0152](docs/adr/0152-parameterized-fulltext-match.md) 用 20105 / HY000 返回重复全文列集合与 MATCH 无匹配索引错误。
- Validation 第二十三版 check 因旧计数断言失败。第二十七版定向 24 项、第二十八版定向 55 项通过，含强杀、重开、目录同步失败和恢复。第二十九版首次 inventory 检出模块循环，改由 schema 校验，同批修订版 inventory 和全文集成 23 项通过。三份全文原件和千万行 IGNORE 在第二十八版仍超时。

### 2026-12-12 — 严格追加和列编码

- Changed 已启用格式 89 的库在严格追加达到整块时复用批量发布，旧格式预算内继续逐行提交。批量主键和列编码借用行值，排序键缓冲区在同一列内复用，Bloom 与范围统计共享已校验的键字节。
- Validation 第二十四版单跑 fulltext.sql 恢复第 450 行，第 379 行仍有超时。第二十五版 Linux 定向 10 项通过，双连接 2097152 行追加、稀疏删除、回滚、提交与重开通过，delete_workspace.sql 仍缺三个故障注入调用。第二十六版列格式、块加载、事务和强杀等 45 项通过，18 组新旧字节相同。正式基线仍为第十九版。

### 2026-12-12 — 单表计数分析、流式删除与派生查询

- Added 支持列存单表单个 COUNT 的 EXPLAIN ANALYZE，允许 WHERE，从绑定的计划取得函数名，报告实际耗时和输出行数。可空列保留空值判定。
- Fixed 流式 DELETE 先用编译后的过滤器筛行再生成写键。派生 SELECT 分类不再递归分配完整语句分类器的栈帧，解决第十七版门禁的栈溢出。未修改深度与线程栈限制。
- Validation 第二十一版计数与表达式 26 项通过，第二十二版删除和事务 6 项通过，第二十三版派生与相邻测试 91 通过、1 既有忽略。第二十一、二十三版独立 delete 均为 326 匹配、22 忽略。第二十三版 DML 单域仍超时。第十九版正式全量 226 份通过，134 份未报告，fulltext.sql 有一条匹配损失。
- Changed 第二十四批扩展独立整数序列写入空表的类型检查，允许宽度可证的文本和可空列 NULL，带主键的表可保留仅按需扫描的 ngram 声明。整批回滚、重开、索引和强杀等 12 项通过，限 [ADR 0178](docs/adr/0178-rocksdb-column-engine.md) 所述范围。

### 2026-12-12 — UPDATE 目标绑定和双竖线连接

- Fixed 在同一个 UPDATE 写视图中复用目标表布局与键，保留每行版本检查、索引更新和重开验证。十万行带二级索引的更新由超过 6 秒变为 4.0851 秒，独立 subquery-with-in 恢复 714 条匹配。
- Added 按固定 MO 的优先级把双竖线绑定为 CONCAT，沿用字符串转换、空值和长度限制。
- Validation 第十八版双连接提交与重开通过，delete 第 198、199 行恢复。第十九批 11 项定向通过，故障子进程由父测试单验。第二十批字符串测试 24 项通过。两批格式、Clippy 和清单均通过。全量和强杀结果单列。

### 2026-12-12 — 隐藏行号的大事务提交

- Added 对单张已提交的无主键整数列存表，超出整份归并预算的严格追加可保留已分配的行号分块写入，与基表删除在一个事务内发布。仅在无额外索引、外键、序列及历史依赖时准入。
- Fixed 私有片段损坏在提交预检阶段拒绝这笔事务。原生提交结果未知时保留对象并停库。
- Validation 第十八批 40 项定向、格式、Clippy、清单通过。跨表和不满足条件的情况保留原有归并预算，普通服务和强制门禁单列。

### 2026-12-12 — 列式变长键和批量写入

- Changed 无零字节的变长键按切片复制，块写入预估计入隐藏列和解码数组，保留实际预算判断、二分回退和同步持久化。
- Validation 第十六版独立 DELETE 原件无异常，仍有提交预算等 8 条差异。另行运行超过 65536 行的溢出测试通过。第十七版压缩文本测试落盘对象由三个降到两个，30 项定向、格式、Clippy 和清单通过，强制门禁未完成。

### 2026-12-12 — 列式批量删除和括号查询源

- Added 支持单层括号内的 INSERT SELECT，保留内部 LIMIT，拒绝未实现的外层子句。独立整数字面量序列可向无显式主键的 INT、TEXT 表分批写入常量文本。
- Changed 有界复用隐藏行号定位，简单列式 DELETE 在扫描中筛选。严格追加的私有写集批量核对行号。只有删除覆盖基表行时，单次扫描按行号和版本匹配。
- Fixed 手动封块的内部测试改用显式事务建立热行，保留八次封块断言。
- Validation 第十四至十六批分别有 9、11、16 项 Linux 定向测试通过。第十五版宽文本仍超时，未通过正式门禁。见[证据索引](compatibility/results/2026-12-12-official-sql/README.md)。

### 2026-12-12 — 文本日期时间序列与格式检查

- Added 独立日期时间序列向空列存表写入时，可按批次生成足够宽的 VARCHAR 主键和 INT 常量。保留非单射、显式事务及不满足约束时的原路径。
- Fixed 未来格式反例改为当前最大版本加一，另验真实隐藏块降至格式 88 时拒读。
- Validation Linux 流式写入 8 项、序列 6 项、格式 4 项通过。首次 check 在 Clippy 退出，已去除测试中多余的 drop。普通原件回放与门禁分开登记，详见[证据索引](compatibility/results/2026-12-12-official-sql/README.md)。

### 2026-12-12 — 复合键重复检查和隐藏行号块

- Added 有界整数序列投影可含 INT 常量。复合键用同一加载器内非首列的闭区间排除不相交的批次。无主键的全 INT 自动提交 INSERT SELECT 满足 [ADR 0178](docs/adr/0178-rocksdb-column-engine.md) 条件时按隐藏行号组织不可变块，首次发布要求格式 89。
- Fixed 升级到 89 前复用命名快照的全库检查，防止其他表的旧快照失去保护。未发布的数据和格式一起回滚。
- Validation 跨表反例修前错误写入 8192 行，修后 8 项 Linux 测试通过，含故障、强杀和重开。普通回放和完整门禁单列在[开发记录](compatibility/results/2026-12-12-official-sql/README.md)。

### 2026-12-12 — 快照恢复的发布关系

- Added 集群快照保存可校验的发布定义，完整恢复重建发布。普通账号恢复先解绑受影响库的实时发布，禁止以失效订阅读取恢复后的数据。普通删库仍拒绝删除已发布的库。
- Validation Linux 内核恢复 11 项和调试插桩强杀 28 项通过，snapshot 调试回放超时，77 份未报告。涉及订阅库、同名替代授权对象的集群恢复仍有限制。普通门禁待复验。

### 2026-12-12 — 整库视图恢复和整数序列复合键写入

- Added 列存 V2 整库快照保存可验证的本库管理员视图，先恢复表再重建视图。独立整数序列按目标列顺序核对主键，在有原值键列时允许正数取余投影进入已有批量写入路径。
- Fixed 按 ADR 0015 校正旧登录测试，显式 public 须以受限身份连接且无建库权限。
- Validation Linux 账号目录 9 项、原子性 4 项、网关 2 项、视图及相邻恢复 3 项、序列写入 5 项通过。调试服务回放 zz_accesscontrol 已无异常，snapshot 仍有发布库恢复阻塞，完整门禁未通过。见[证据](compatibility/results/2026-12-12-official-sql/README.md)。

### 2026-12-12 — 账号注释与认证变更

- Added 系统管理员可分次改变普通账号注释或重设该账号内已有用户的口令，复用租户口令策略和历史校验。账号解析与变更共用写事务。限制见 [ADR 0016](docs/adr/0016-internal-account-directory.md)。
- Validation 新增参数绑定、隔离、失败、重开和提交前后强杀测试及真实驱动重连。第六版验证中。第五版 snapshot 域新增 4602 条匹配，仍有 42 份零比较，详见[分批报告](compatibility/results/2026-12-12-official-sql/README.md)。

### 2026-12-12 — 集群成员变更及整库外键恢复

- Added 集群快照按名称区分历史成员和当前账号，支持定向恢复。完整集群恢复可以清理无业务对象且没有额外安全状态的空闲新增租户。恢复前校验整库外键依赖，保留引用列、父表和约束动作。
- Validation Linux 定向恢复、发布失败回滚、目录损坏及集群集成测试共五项通过。普通构建及完整强杀门禁仍在验证，涉及默认库外键、视图或复杂账号时保留限制。[交接页](docs/archive/2026-12-17/mo-regression-handoff.md)汇总当前证据和下一步。

### 2026-12-12 — 账号快照重建、事务删库及列名

- Added 列存账号快照可记录简单账号的重建信息。系统管理员可以读取历史表、恢复已删除的账号，并以单调递增的新租户 ID 重新分配对象。授权材料无法完整表达时拒绝重建。
- Fixed 在同名账号重建后，隐式恢复可对相同管理员恢复原校验值。换凭据需先断开现有管理员会话，登录在登记后复核校验值。显式目标保留其身份。空暂存写集允许按事务提升规则删除含列存表的库。DESC 读回原声明拼写，列名绑定仍用规范键。
- Validation [阶段证据](compatibility/results/2026-12-12-official-sql/README.md)。定向内核测试含恢复发布失败、旧会话、另一个租户、重开和事务强杀。完整门禁、原件及集群场景仍在验证。

### 2026-12-12 — 官方 SQL 回放中的账号注释和私有表 DDL

- Added 支持创建账号时记录注释并在账号目录中读回。旧记录按空注释读取，旧程序拒绝带注释的新记录。
- Fixed 事务内刚创建且未写行的列存表允许末尾追加单列。私有单表 DROP 在提交时排除已删除表的暂存行。表级声明接受 utf8 和 utf8_bin。
- Validation [构建、回放和限制](compatibility/results/2026-12-12-official-sql/README.md)。首批三个定位文件增加 56 条匹配，均仍有差异。第二批和完整门禁在验证中。

### 2026-12-12 — 事务内索引与测试有效性

- Fixed 新建列存表可在同一事务内增删普通索引和唯一索引。写入及索引回填发生重复键时按固定 MO 返回 1062/HY000。
- Changed 排除 39 个空通过的子进程入口。保留父测试对故障注入与重开的检查，原先要求拒绝有效 SQL 的断言改用固定版本驱动验证。
- Validation [双连接、错误诊断和强杀恢复](compatibility/results/2026-12-12-moi-vector-transaction/test-quality.md)。事务内新增列和全量变量查询仍有差异。

### 2026-12-12 — 新库 ID 的并发锁读

- Fixed 在 READ COMMITTED 中按当前账号和库名锁定虚拟数据库目录行，未命中可并发同名建库。
- Fixed 在符合条件的整数主键表按非主键文本等值条件锁住全部命中行。单表重复键更新使用事务的行与唯一索引视图，避免无关表阻塞显示名称登记。
- Limitations 同一唯一键在等待期间首次提交，固定 MO 报 1062，Rust 执行了更新。异库删除仍会等待。
- Validation 固定 MO、修前普通驱动和 Linux 内核的并发边界见[目录锁验收](compatibility/results/2026-12-12-moi-vector-transaction/catalog-locking-read.md)。

### 2026-12-12 — 独立建库与无关表的并发写

- Changed 自动提交建库使用租户与库名作为逻辑锁键。复合主键、缺省自增主键以及自动更新列的适用单表操作使用表身份的行键与唯一索引范围，锁后重新绑定。
- Validation 固定 MO 已对照同键提交、回滚、异键和同名建库。指定工作流与模型的普通构件结果单列。[锁冲突与替换验收](compatibility/results/2026-12-12-moi-vector-transaction/lock-scope.md)

### 2026-12-12 — 保留新库的创建语句

- Fixed：在同一事务中保存新库的身份和创建 SQL，使 MOI 可以用自己的标记核对库 ID。普通语句保留内部注释，SQL 和驱动预处理执行均记录空串。同名重建使用新的身份，快照按所保存的版本恢复。
- Changed：首次提交创建原文时升级内核目录的读版本；旧库无原文时仍返回 NULL。旧程序回退使用升级前的数据副本。ABI 15.3 区分文本与二进制预处理执行。
- Validation：固定 MO、改前普通构件、双连接与 Linux 内核回归的条件和结果见[建库目录对照](compatibility/results/2026-12-12-moi-vector-transaction/database-create.md)。
- Validation：另在十组跨连接对照和真实 MOI 中定位到模型写入持有全局排他锁，独立建库及进程租约续期受阻。独立发布工作流时，复合主键的资源归属写入也会等待无关表锁。发布构件仍未通过业务替换验收。[复现与调用链](compatibility/results/2026-12-12-moi-vector-transaction/model-creation-lock.md)

### 2026-12-12 — MOI 会话分派和角色锁读

- Fixed：真实 MOI 给数据库会话命令加上来源标记。内核在分派命令前识别该标记，查询结果保存仍可读取提交的注释与原文。
- Fixed：单表整数主键的文本等值锁读沿用行表达式比较，锁住本表可能匹配的物理键。工作流在持有工作区锁时可以单独申请租户角色表的锁。
- Validation：固定源码、修前普通候选、限权会话及真实请求中的等待记录见[双端证据](compatibility/results/2026-12-12-moi-vector-transaction/README.md)。已有角色撤销的会话语义、带反引号的用户变量和排队重复键更新分别登记。

### 2026-12-12 — 字符串主键单表事务的并发准入

- Changed：READ COMMITTED 的单列 CHAR/VARCHAR 主键列存表使用表身份的物理行及唯一索引锁范围。范围内同时覆盖已有行与后续插入，沿现有等待后重新绑定路径执行。
- Validation：固定 MO 和修前候选的双连接条件见[跨表写入](compatibility/results/2026-12-12-moi-vector-transaction/separate-table-writes.tsv)。双连接从 5/24 到 20/24，四组重复键更新超时。真实 MOI 工作流和语义模型仍阻塞。

### 2026-12-12 — 登录目录缺失诊断

- Fixed：对格式有效的握手身份，从同一快照查找租户、成员和指定角色。匹配固定 MO 的 20101/HY000 错误和缺失项名称，供真实调用方判断是否配置缺失的成员。
- Validation：普通候选修前与固定 MO 的成功和拒绝对照详见[握手记录](compatibility/results/2026-12-12-moi-vector-transaction/handshake-before.log)。错误口令措辞有差异。初始管理员选择受限角色时，内核目录查询复用现有管理员身份和成员边，Go 原生适配接受非系统租户显式角色的保留成员 ID，真实业务结果见[本批记录](compatibility/results/2026-12-12-moi-vector-transaction/README.md)。

### 2026-12-12 — MOI 工作流向量索引的事务可见性

修复事务中新建列存表后追加 IVFFLAT 的准入和初始目录同步。向量数少于 LISTS 时回填到默认簇。STATISTICS 保留三个索引目录条目并返回 NULL 表达式。验证范围见[双端记录](compatibility/results/2026-12-12-moi-vector-transaction/README.md)。

### 2026-12-12 — 字符长度与整数混算回归

- Fixed：补验 `CHAR_LENGTH('a')+1` 的 DECIMAL 结果及会话变量读回值，继续校验无符号溢出、下溢及失败写入的原子性。
- Validation：Linux 上二进制列和数值转换专项共 15 项通过，1 项依赖旧版本可执行文件的测试按原配置忽略。

### 2026-12-12 — 全分区窗口计数回归

- Fixed：更新聚合测试中已过时的窗口拒绝断言。检查 `COUNT(*) OVER ()` 的预处理结果类型、空输入零行以及含 NULL 的三行输入逐行返回 3，同时保留多参数窗口计数的拒绝断言。
- Validation：Linux 上的 19 项聚合测试和 7 项窗口测试通过。

### 2026-12-12 — 默认窗口聚合和 64 位混合整数算术

- Added：在已有窗口排序上执行 COUNT、SUM、MIN、MAX 和 FIRST_VALUE，聚合的默认有序框架包含排序键相同的行。
- Fixed：BIGINT 和 BIGINT UNSIGNED 混合加、减、乘及取余复用精确整数转换并检查十进制精度。
- Validation：Linux 的 7 项窗口与 3 项数值转换回归通过，包含重复排序键、空值、分区、取消和超过 i64 上限的混合输入。显式窗口框架继续单独跟踪。

### 2026-12-12 — BLOB 与向量列的赋值、CAST 及 HEX

- Fixed：按目标元素宽度解码 INSERT 中的 BLOB，类型化向量的 HEX 返回小写小端字节。
- Validation：5 项 Rust 测试、真实双连接和强杀重开读回通过。20 份官方用例共新增 8 个匹配，原匹配全部复现。完整范围见[实测记录](compatibility/results/2026-12-12-vector-blob.md)。

### 2026-12-12 — 分布式提交时间线的前置设计

- Changed：纳入 [ADR 0184](docs/adr/0184-distributed-readiness-prerequisites.md) 中的设计与原型实测。旧目录兼容性和混合负载尾延迟仍是 P1 重新实施的前提。
- Validation：核对原型的格式准入、重开及性能预检结论。本次交付仅更新设计记录。

### 2026-12-12 — 并发性能与客户端契约的实测记录

- Changed：汇入[混合读写实测](docs/archive/2026-12-17/plan/mixed-workload-optimization.md)和[文本多语句的参考契约](docs/adr/0190-mysql-text-multi-statements.md)。前者记录共享回放候选在满载时点查吞吐的退化，后者记录固定 MO 与普通服务的协议差异。
- Validation：核对两组报告的制品范围、预期与实际结果。文档描述历史候选，产品验收沿用各自的证据。

### 2026-12-12 — 登记 MOI 空库启动和 SQL 回归缺口

- Added：归档 local-dev 的 MOI 首表事务 DDL 失败、MO 4.2.8 对照、两轮固定 MO 回放的文件与错误位置，以及 Codex 修复任务。
- Changed：修复任务以固定 MO 的公开契约为清单，增加双向覆盖核对、按依赖选批及三项独立签收条件。[执行提示词](docs/archive/2026-12-17/plan/moi-parity-repair-prompt.md)。
- Validation：核对 1,009 份全套文件和 8 份定向文件的状态、计数及错误块行号。两轮冻结版本独立登记，业务后续路径待验。[证据](compatibility/results/2026-12-12-moi-bootstrap/README.md)。

### 2026-12-11 — JSON 构造字段和角色语句末尾注释

- Fixed：`JSON_ARRAY` 和 `JSON_OBJECT` 的 MySQL 结果字段使用二进制字符集编号 63，保留 JSON 类型、最大字段宽度和原有值。
- Fixed：已支持的用户、角色和授权语句接受尾随普通注释，继续检查权限并限制为单语句。
- Changed：macOS 开发时，在独立 Linux Docker 容器中运行会启动 Rust 测试程序的验证，避免触发系统验证弹窗。
- Validation：验证范围见[独立回放记录](compatibility/results/2026-12-11-json-role-compat-macos-arm64.md)。

### 2026-12-11 — 暂存事务提交的工作区占用

- Fixed：暂存事务借用写集完成原生重放，避免为提交或提升原生事务复制一份完整写集。原生重放缓冲继续计入原工作区上限，保留锁、取消和同步提交契约。
- Validation：两轮真实双连接均提交 38,000 行、完整回滚仍超限的 45,000 行，强杀重开、16 路 RESTORE 进程恢复和固定 MO 近邻原件通过。[独立冻件证据](compatibility/results/2026-12-11-staged-commit-replay-macos-arm64.md)。

### 2026-12-10 — 固定 MO 全部对外能力的执行与签收

- Changed：更新[全能力对齐执行文档](docs/archive/2026-12-17/plan/mo-capability-alignment.md)，从普通服务 `11adf666…` 的[全套摘要](compatibility/results/2026-12-10-mo-suite-11adf666-summary.json)列出首批任务，规定能力清单、非 SQL 专项及发布签收条件。
- Validation：核对基线计数、固定源码与原文件、回放入口及文档链接；仅更新实施指导与证据，产品能力状态保持原样。

### 2026-12-11 — 单语句执行式 SQL 注释

- Added：支持部分单语句的 `/*!…*/` 正文，包括内联查询、参数、库定义、会话变量和 `LOAD DATA LOCAL`。保持单语句校验、权限检查、SQL 请求大小及持久定义的准入范围。
- Fixed：共享解析器在活跃查询的 `SELECT` 选项中消费 `SQL_NO_CACHE`，保留引用标识符、文本及服务端预处理行为。
- Validation：真实网关及固定原件确认 11 个版本注释直接修复位置。随后 `SQL_NO_CACHE` 冻件通过真实网关及 `tenxcloudtest.sql` 原件 6/6；首轮正式 72 域的函数域超时和分区拒绝独立记录。见[同件证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#可执行版本注释)。

### 2026-12-11 — JSON 构造字段字符集

- Fixed：`JSON_ARRAY` 和 `JSON_OBJECT` 的结果字段使用固定 MO 的二进制字符集编号 63，保持 JSON 类型、字段宽度和结果值；直接 JSON 列及 JSON 提取保持原有映射。
- 验证：普通冻件 `d1398148…` 的文本、二进制预处理及五份原件定向回放确认 51 处改善。JSON 提取、列标签和其他函数差异继续跟踪。[同件证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#json-构造字段字符集)。

### 2026-12-11 — 分组方差与标准差

- Added：总体和样本的方差、标准差及别名复用分组、去重与按序外排。整数和浮点输入返回 DOUBLE，DECIMAL64/128 使用精度 38 与 AVG 的标度。持久格式、ABI 和内存预算保持。
- 验证：冻结普通件 `0e12f918…` 通过文本与二进制预处理网关回归；19 项真实客户端值、字段类型、标度和错误码与固定 MO 一致。十份官方原件的前后回放确认 189 处原失败转为匹配。窗口、持久视图、角色改写、BIT 和 DECIMAL256 继续单列。[同件证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#分组方差与标准差)。

### 2026-12-11 — 可取消的 SLEEP 表达式

- Added：`SLEEP` 使用常规表达式绑定，返回无符号 `TINYINT`，按输入行求值。空输入、绑定及准备阶段不等待；运行时复用会话取消信号。
- 范围：只接入现有表达式执行路径，保留持久视图和角色改写边界。SQL `KILL QUERY` 与 `DO` 仍为独立缺口。[固定 MO 对照及候选验证](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#sleep-的固定-mo-对照)。

### 2026-12-11 — 普通列存表的只读 Data Branch DIFF

- Added：普通现态表 DIFF 在同一个读视图检查两侧 SELECT 权限，接受当前账号内的显式库名，并保持扫描预算、取消和事务隔离。Go 网关映射 DIFF 直接构造的结果字段；普通 SELECT 保留原有元数据。
- 验证：两轮真实 MySQL 客户端各严格匹配 17/17，七条固定原件断言在正式回放新增匹配。[同件证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#普通现态-data-branch-diff)。
- 范围：仅只读现态比较。列存 CREATE、MERGE、历史输入、事件流与文件输出继续作为独立缺口。持久格式和提交路径保持原样。

### 2026-12-11 — 只读表约束目录

- Added: `information_schema.table_constraints` 从事务内索引定义生成七列，保留复合键和普通索引的逐列目录语义，并限制在当前账号。底层目录、表权限与持久格式保持原样。
- 验证：系统关系测试 4 项通过，覆盖预处理、租户同名表、授撤权与事务回滚。完整系统目录与字段元数据继续跟踪。

### 2026-12-11 — 暂存 COMMIT 复用写集

- Fixed：提交与原生事务提升借用暂存写集，保留原生重放计费、目录与行版本校验、原子发布和同步 WAL。读取扫描继续使用独立快照。
- Validation：普通 `24e58e0b…` 在六秒客户端两轮提交 38,000 行，45,000 行仍报 1037 且可完整回滚；强杀重开后全部键和值正确。四组定向原件和正式 72 域使用同件。整仓 `make check` 退出 0，源码差异和普通重建件与冻结副本逐字节一致。正式套件仍失败，保留原来的 212 份通过、239 份零比较和 4 个受阻域；36 条新增匹配已出现于前件。见[冻结证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#暂存-commit-复用写集)。

### 2026-12-11 — 角色语句尾随普通注释

- Fixed：CREATE USER、CREATE ROLE 与授权等已支持的单条角色语句接受末尾普通注释，保留单语句、选项和权限检查。
- Validation：普通 `8a0a7d56…` 的两轮真实客户端、`metadata` 34/34 与整仓门禁通过；安全域从 109 匹配增至 123，余 27 条差异。见[证据与范围](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#角色语句尾随普通注释)。

### 2026-12-11 — 私有列存读取的稀疏覆盖

- Fixed：事务私有读取从首个覆盖起建立版本索引，此前的单调追加按原片段顺序读取。保留已提交行、私有覆盖、取消与回滚的合并规则；持久格式与提交预算保持。
- Validation：普通 `d1520fee…` 两次真实客户端读回 430 万行追加与 1,000 行删除后的精确结果，格式与进程恢复专项通过。819.2 万行的官方 DELETE 工作区前置 INSERT 仍超时。[证据与范围](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#私有列存读取的稀疏覆盖)。

### 2026-12-11 — 暂存列存 UPDATE 的目标行血缘

- Fixed：暂存列存 UPDATE 按目标键查找原行，保留同行身份、主键变更、重复键检查与语句回滚。持久格式保持。
- Validation：精准会话回归的 129 个目标由 8,385 次探测降到 129 次，普通 `4071ee13…` 的索引 UPDATE 原件 148/148、metadata 34/34。六秒客户端超时及显式写集资源上限继续跟踪。[证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#暂存列存-update-的目标行血缘)。

### 2026-12-11 — 密码策略变量展示

- Fixed：密码校验、历史及登录限制共 12 项支持 `SHOW [SESSION|GLOBAL] VARIABLES LIKE`。会话值来自连接建立时的快照，GLOBAL 读取当前租户已提交的值，沿用现有持久设置。
- Validation：普通 `4373b74f…` 两轮真实客户端通过，固定 `security/password.sql` 的 22 条显示语句均匹配。密码写入与登录限制的独立差异继续跟踪。[证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#密码策略变量复用会话和全局读视图)。

### 2026-12-11 — 同表列存发布集中刷新目录

- Fixed：连续同表的行发布各刷新一次表变更序号和热索引标记。逐行冲突检查、原格式、同步提交和故障边界保持。
- Validation：25,000 行精准反例的两类元数据写入分别从 25,000 降至 1；普通 `7d6bdf42…` 的复合键客户端和 16 路恢复通过。定向和全套保留大写入时限及原件差异。[证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#同表列存发布集中刷新目录)。

### 2026-12-11 — 正式安全域使用原例系统会话

- Fixed：正式回放为隔离的 `security` 域配置原例 `dump` 系统身份；测试器、原件、产品鉴权和比较规则保持。
- Validation：同一 `359e56fa…` 的两轮正式域均有 87 匹配、63 差异、零异常；此前为 10 匹配、140 异常。选项回归、114 项 Python 检查及两轮真实客户端通过。密码策略展示和其他差异继续跟踪。

### 2026-12-11 — 同快照批量主键查找复用目录

- Fixed：列存批量主键点查在同一读视图复用同表目录，保留每键的版本判定、冷块覆盖和唯一性检查。普通格式及提交边界保持。
- Validation：48 行复合主键回归的目录读取从 48 次降至 1 次。普通 `359e56fa…` 的两轮客户端、16 路恢复和 `make check` 通过；整仓后普通重建与冻件逐字节一致。`update_workspace.sql` 和 `metadata` 守护通过。原版 `optimizer/blockfilter.test` 和 `optimizer/index.test` 保留时限和语义差异。[证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#批量主键查找的目录读取)。

### 2026-12-11 — 私有列存追加扫描与官方系统会话夹具

- Fixed：普通列存扫描可逐片读取事务内的单调追加，支持 LIMIT 停止和取消；同身份变更仍用通用版本合并。一般读取的合并额度不足返回可重试的资源错误；片段损坏保持原故障处置。持久格式和提交预检保持。
- Fixed：正式回放为确认需要 `root` 或 `dump` 的独立领域配置原例系统会话身份，保留清单、域内顺序、比较标准和租户鉴权。
- Validation：冻结普通 `d20b5415…` 的真实客户端和 `make check` 通过；固定官方全套退出 1，覆盖后的私有读取、提交规模与租户差异继续跟踪。[证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#单调追加的事务私有扫描)。

### 2026-12-11 — 显式事务中的独立整数序列暂存

- Fixed：普通显式事务对无主键、无索引和外键的同租户列存基表写入独立整数序列时，可将直接列和字面值逐行送入已有私有行缓冲。保持语句撤销和保存点边界，存储格式及自动提交入口保持原样。
- Scope：大规模事务内读取、提交版本合并及官方原件验收另见[缺口账本](docs/full-capability-gaps.md#2026-12-10--主干回放的领域超时与身份阻塞)。

### 2026-12-11 — 列存 DELETE LIMIT 停止选行

- Fixed：无排序的普通列存 `DELETE ... LIMIT` 在满足数量后停止读取基表，仍在同一语句收集目标并原子应用。二级索引候选、含嵌套读取的谓词和有排序语句沿用既有校验和排序入口，存储格式不变。
- Validation：真实 SQL 回归选出同样的 3 行，访问从 4,096 行缩至 33 行；普通冻件两次双连接校验通过。固定原件 `delete_multiple_table.sql` 和 `metadata` 与修前一致；`delete.test` 超时和 `delete_workspace.sql:7` 的 8,192,000 行 INSERT 工作区独立跟踪。

### 2026-12-11 — 普通重名建库的写者准入

- Fixed：普通自动提交 `CREATE DATABASE` 鉴权后按当前租户目录识别已存在的库，返回 `1007/HY000`。新库仍走原写者准入和锁内重查；显式事务、`IF NOT EXISTS` 和持久格式保持原路径。
- Validation：冻结普通制品两次真实 MySQL 命中快速拒绝，未授权连接仍拒绝，原事务提交后的表可读。`atomicity.sql:130` 从 JDBC 超时恢复为严格匹配；同文件其余差异保留，`metadata` 保持 34/34。[制品及原件证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#普通重名建库的写者准入)。

### 2026-12-11 — 向量热行扫描复用同快照游标

- Fixed：共享列扫描在同一快照复用位置、行头和载荷读游标；保留热索引回退、精确键验证、取消及预算检查。持久格式不变。
- Validation：真实 RocksDB 回归中 8 行的点读迭代器从 24 个降至 3 个；无热索引 marker 时用 2 个。冻结件两次真实 MySQL 验证向量热行、DECIMAL SUM、回滚与重开；整仓 `make check` 通过，普通重建和正式回放制品逐字节一致。正式原件和套件仍有超时及独立差异。[证据及范围](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#同快照的热行点读游标)。

### 2026-12-11 — 大批列存写入维护二级索引

- Fixed：列存和可暂存 DML 共用语句私有增量，在旧键撤除后检查全语句唯一性并写入新键；保留失败回滚和持久格式。小语句仍用内联预检。
- Validation：冻结普通制品两次真实客户端、索引/列事务定向验证及提交前后强杀重开通过；配套 `make check`、16 路 RESTORE、普通制品同字节重建通过。普通与混合索引原件恢复部分匹配；复合键批量插入及整表删除仍受写集预算限制，DML 原件和正式全套仍阻塞。[原件、候选身份和剩余门禁](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#列存大语句的二级索引写集)。

### 2026-12-11 — MySQL 字段列表使用当前库状态

- Fixed：`COM_FIELD_LIST` 无库返回 `1046/HY000`，有库返回带事务状态的空 EOF。ABI 15.2 通过原生会话读取当前库状态，沿用既有会话锁和关闭规则。
- Validation：冻结普通制品通过两次真实线包、六项定向 Go race、双向 ABI 混链和 `make check`。`metadata` 保持 34/34，`database` 计数保持 179/23/1。同件正式全套退出 1，三个域仍超时。[逐项证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#字段列表使用当前库状态)。

### 2026-12-11 — 同表行发布复用元数据

- Fixed：普通列存 SQL 和 RESTORE 发布共享表级 token、行版本格式和热索引 marker 读取，保留逐行版本检查、索引变化、失败回滚和既有持久格式。
- Validation：25,000 行真实 SQL 提交将三项元数据读取各从 25,000 次降为 1 次。冻结普通制品两次客户端提交、回滚及重开通过；同件 `make check`、16 路 RESTORE 进程强杀和普通重建核对通过。官方正式套件仍退出 1，三个域超时。[逐文件证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#同表行发布复用元数据)。

### 2026-12-10 — 会话 SET 共用查询读取

- Fixed：用户变量和支持表达式的会话超时、SQL 模式赋值可执行标量子查询。共用查询校验、角色规则、会话读视图和表授权，保留失败时变量原值与显式事务边界。
- Validation：20 项定向 Rust 和冻结普通件六次独立真实客户端通过；重复键原件的 20 条 SET 恢复匹配。元数据和角色守护及同件 `make check` 通过。正式 72 域套件退出 1，增加 50 条匹配，三个领域仍超时。[证据及剩余缺口](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#set-与普通查询共用会话读取)。

### 2026-12-10 — 复用列存 SQL 提交的暂存版本索引

- Fixed：SQL 提交复用同一份有界暂存行版本索引判断净变化并发布最终行，保留碎片和行校验、取消、原子提交和净空事务水位；持久格式不变。
- Validation：25,000 行真实 SQL 回归中，六份私有碎片的提交读取由 24 次降为 12 次；保存点、损坏拒绝、净空提交、取消、成对强杀和恢复窄测通过。冻结普通制品两次真实客户端提交、回滚及重开验证通过；`delete.test` 的首个 JDBC 超时移到第 184 行，`metadata` 34/34；同件 `make check`、16 路进程强杀恢复及普通制品同字节审计通过，正式 SQL 全套退出 1。[原件与发布门禁证据](docs/full-capability-gaps.md#当前主干的受控回放与下一个共享机制)。

### 2026-12-10 — 共享列扫描的热行载荷

- Fixed：共享旧列扫描直接向下游交付布局层已经读取、解码并验证的热行，省去第二次位置查询和载荷读取。继续按原有读视图、可见性校验和分页预算执行；持久格式不变。
- Validation：实际 RocksDB 路径的修前反例读取两行用了四次载荷读取；修后单次读取，并覆盖删除、更新、旧快照、关闭热行索引和提前停止。同字节普通制品的串行 `make check` 退出 0；官方全套审计 72 域、1,009 对原件并退出 1，保留四域超时。见[原文件和检查证据](compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#共享热行读取的普通候选)。

### 2026-12-10 — MO 回放的超时、测试身份和无语句文件

- Fixed：tester 达到领域时间预算后，保留逐文件完成日志中的计数；正式报告缺失的文件继续标为未报告。悲观事务域的隔离空库使用原用例声明的 `dump` 身份启动，维持域内原文件顺序。
- Fixed：同时具备原文件纯注释、完整 tester 日志和零语句原报告证据的文件，单列为 `no_statements`。tester 完整写报告后因其他文件比较差异退出 1 时，套件仍从原始证据核验零语句分类，保留已报告的异常未执行项与领域失败。继续要求正式比较非空、无失败、无超时或漏报；上游原输入和孤立预期文件保留。
- Validation：历史普通二进制上的受控对照、真实 MySQL 读回、原文件复跑和当前候选状态见[缺口账本](docs/full-capability-gaps.md#2026-12-10--主干回放的领域超时与身份阻塞)。

### 2026-12-10 — 大批 `INSERT SELECT` 断连清理

- Fixed：无二级索引、外键或自增列的普通单整数主键行存 `INSERT SELECT`，将转换后的行和主键集中存入分块临时缓冲。保留赋值与重复键校验顺序，并复用原生写入、列块维护和语句回滚。源查询仍可物化，持久格式和断连门槛保持原样。
- Fixed：JOIN 诊断测试为每个子进程创建并回收独立临时库，避免复用进程号时读到上轮的表。
- Validation：七种断连各五轮通过原 1 秒断言，同一冻结件通过完整 `make check`；两份固定 MO 官方 INSERT 用例与上一候选的成功和差异逐条一致。[冻结证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#延迟断连的写锁释放)。

### 2026-12-10 — MySQL 客户端选项命令

- Fixed：`COM_SET_OPTION` 返回 OK。完整的关闭选项清除当前连接的多语句标志，其他选项保持标志原值。文本和预处理查询继续限制为单语句。[ADR 0185](docs/adr/0185-mysql-set-option.md)。
- Validation：真实 MySQL C 客户端通过 12 种选项包和 6 次 API 调用；14 项定向协议回归通过，预处理事务原文件的成功和差异逐条不变。完整 `make check` 遇到既有的断连释放长尾；同冻结件的 Go race、vet 和版本复验通过。[证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#com_set_option-命令)。

### 2026-12-10 — LIMIT 视图、派生表和 CTE 的锁定读

- Fixed：有界列存锁定读保留物理行身份，视图、派生表和非递归 CTE 中被内层 `LIMIT/OFFSET`、外层 `WHERE` 或 JOIN 排除的行可以并发更新。同值行按各自物理键加锁；等待后重验排名、表身份和行键。外层正数 `LIMIT` 裁剪返回值，`LIMIT 0` 不取行锁。

- Validation：64 项定向 Rust 测试通过，34 项真实 MySQL 客户端断言与固定 MO 一致；原版锁定读新增 4 条匹配，消除 2 条超时，两个守护文件的结果保持一致。同一冻结件完整 `make check` 通过。[冻结证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#limit-视图派生表和-cte-的锁定读)。

### 2026-12-10 — 列存锁定读按实际命中行加锁

- Fixed：读已提交暂存事务对有界、可预扫的整数谓词按实际命中的行键加锁，等待后重验同一事务读视图。带唯一索引且无显式主键的列存表支持隐藏行锁；受限的普通单行自提交 INSERT 继续使用独立唯一键约束。
- Validation：真实 MySQL 客户端覆盖无冲突插入、重复唯一键、事务锁等待和读回；57 项定向 Rust 测试通过，重开验证表数据和唯一索引。原锁定读文件的无冲突 INSERT 与读回匹配，首个 JDBC 超时从第 204 行移到第 271 行。复杂谓词、无主键的精确更新锁和纯主键空范围仍有差异。[冻结证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#锁定读的首个独立阻塞)。

### 2026-12-10 — 隐藏行过滤锁与自提交点 UPDATE

- Fixed：带普通唯一索引的无显式主键列存表支持有界 `BETWEEN` 和字符比较锁定读。可证明至多命中一行的普通自提交 UPDATE 按隐藏行和旧、新唯一键加锁，取得原生写许可后重验执行视图。原生同步提交保持原样。
- Validation：修前反例在未命中行的 UPDATE 上返回 1205；修后 51 项行锁、锁定读、隔离集成测试与两项重验单测通过。完整门禁和原文件回放单列记录。显式无主键事务、DELETE、超过预算或多命中写入仍沿用既有路径。[证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#隐藏行锁与普通自提交-insert)。

### 2026-12-10 — 隐藏行前缀 LIKE 与标量求值

- Fixed：短字面前缀 `LIKE 'prefix%'` 复用隐藏行选锁、旧新唯一键和原生视图重验；其他模式继续走原分类。标量求值迭代剥离括号，避免平衡表达式因通用求值器栈帧累积而中止。
- Validation：默认 Rust 栈下 97 项定向测试通过，覆盖原栈溢出反例、全文布尔语义、锁等待和唯一索引读回。[证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#隐藏行过滤锁的前缀-like-与表达式栈)。

### 2026-12-10 — 整数 IN 锁定读与空结果 DDL 保护

- Fixed：读已提交暂存事务按单整数主键锁住有界整数 `IN` 的结果行。过滤锁在零行命中时仍保留意向锁，防止表结构在事务结束前被排他变更。
- Validation：55 项定向 Rust 测试、真实 MySQL 双连接、重开、原版第 357–358 行及同冻结完整 `make check` 通过。[证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界整数-in-与空结果-ddl)。

### 2026-12-10 — 整数 BETWEEN 锁定读与暂存范围 UPDATE

- Fixed：单整数主键列存表的字面量 `BETWEEN` 锁定读按实际命中行加锁。符合条件的显式非主键范围 UPDATE 复用过滤行锁和锁后快照重验；现有暂存写入、索引和提交路径保持原样。
- Validation：50 项定向 Rust 测试、真实 MySQL 对照、索引重开及原版第 451、461 行通过。空二级范围的加列与 TRUNCATE、纯主键比较合取的间隙锁继续跟踪。[证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#后续二级索引-between-的对照)。

### 2026-12-10 — 无显式主键列存 DELETE 与延迟断连

- Fixed：普通单表自提交 DELETE 按隐藏行键和旧唯一键选锁，并在实际写入视图重验。`INSERT SELECT` 提前检查取消，复用输入行存储并减少单整数主键批内查重分配。
- Validation：原版第 503、504、507 行匹配，真实客户端及重开验证隐藏行删除和唯一键一致。断连候选在原 1 秒门槛下通过八次延迟 FIN；累积候选通过完整 `make check`，并与重建产物逐字节一致。[冻结证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#无显式主键-delete-的独立对照)。

### 2026-12-10 — 预处理 IN 删除与整数算术锁定读

- Fixed：普通单表自提交 DELETE 绑定整数 `IN` 参数后按实际命中行及旧唯一键加锁。暂存事务的有界整数算术比较锁定读复用结果行锁和锁后重验。
- Validation：70 项定向 Rust 测试、真实 MySQL 三连接、重开及原版第 698、722 行通过；官例新增五条匹配，既有成功全部保留；同一冻结候选完整 `make check` 通过。[冻结证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界整数-in-删除与算术谓词锁定读)。

### 2026-12-10 — 有界子查询谓词锁定读

- Fixed：读已提交暂存事务对受限的正向 `EXISTS` 和 `IN (SELECT ...)` 用正常子查询执行器计算外表命中行，并在等锁后重验。引用表和外表各最多预扫 256 行；其他形状继续使用排他分类。
- Validation：64 项定向 Rust 测试通过；真实 MySQL 三连接与固定 MO 的锁等待矩阵一致，重开读回通过。原版 `select_for_update.sql` 新增 9 条匹配，包括第 906、920 行，既有成功全部保留。同一冻结版本的 `make inventory` 和 `make check` 通过。[冻结证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界子查询谓词锁定读)。

### 2026-12-10 — 递归 CTE 锁定读诊断

- Fixed：直接递归 CTE 在顶层 `SELECT ... FOR UPDATE` 时返回固定 MO 的 `20105/HY000` 诊断；保留普通递归读和其他未覆盖形状的原有未实现错误。
- Validation：相关 Rust 测试、真实 MySQL 探针、固定原版锁定读回放及同冻结完整 `make check` 通过，原版成功数从 574 增至 575，既有成功项全部保留。派生表、视图和 JOIN 的实际基表行锁身份仍有差异。[冻结证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#递归-cte-锁定读诊断)。

### 2026-12-10 — 纯主键比较合取的锁定读

- Fixed：暂存列存事务对有界的纯整数主键范围合取按实际命中行加锁，保留表级意向锁和锁后视图重验。其他形状沿用既有分类。
- Validation：55 项定向 Rust 测试及同冻结完整 `make check` 通过。真实 MySQL 双连接验证空范围、严格端点和间隙可并发写入，实际命中行仍等待。三份官方原版回放保留既有匹配；独立 `DROP INDEX … ON` 仍有差异。[冻结证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界纯主键比较合取)。

### 2026-12-10 — 无显式主键列存表的暂存 DELETE

- Fixed：符合列存暂存准入的有界单表 DELETE 按已存隐藏行键和旧唯一键加锁，复用读已提交视图重验、保存点与原子提交。持久格式保持原样。
- Validation：83 项定向 Rust 测试及真实 MySQL 三连接对照通过；提交前后进程强杀、重开和普通索引一致性通过。原版锁定读及两份索引守护完整保留既有成功项。 完整门禁仍有一项延迟 FIN 释放超时。[冻结证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#无显式主键列存表的暂存-delete)。

### 2026-12-10 — MySQL 会话空闲时限

- Fixed：已认证连接按会话 `wait_timeout` 等候下一条命令，默认 86400 秒。支持单变量会话设置、读取及交互握手初始化。收到首字节后继续限制收包时间；完整命令的执行和响应使用各自的截止时间与断连取消边界。
- Changed：原生接口升至 ABI 15.1，传递交互位、会话时限以及超时变量 `SHOW` 的列定义。持久化格式保持原样；全局持久变量、通用 SHOW 过滤及部署自定义上限另行验收。见 [ADR 0184](docs/adr/0184-mysql-session-idle-timeout.md)。

### 2026-12-10 — 按名称对列存表执行 `mo_ctl FLUSH`

- Fixed：系统管理员按库名、表名和可选账号解析列存目标时，复用既有的列目录访问许可。保留权限检查和单机已提交读屏障。
- Validation：完整 `make check` 通过；真实客户端和 Rust 定向回归覆盖名称、账号、表 ID、预处理、授权、事务可见性和回滚，既有控制命令进程强杀回归通过。官方 `pessimistic_transaction/flush.test` 35/35。列元数据、物理封块和跨节点 FLUSH 仍有缺口。[证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#列存-flush-按名解析)。

### 2026-12-10 — 暂存列写的重复主键处理

- Fixed：暂存列写先确认主键身份，再校验普通二级索引完整性。重复主键作为语句级 1062/23000 拒绝，保留事务内已有写入和连接。二级索引唯一性和损坏检查继续执行。
- Validation：W3A 18 项及完整 `make check` 通过。真实 MySQL 客户端确认同连接可提交、继续查询并重开读回；官方 `atomicity_1.sql` 恢复提交和清理，增加 8 条匹配。固定 MO 的 Optimistic/SI 允许特定重复主键写入，另记兼容差异。[证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#暂存事务中的重复主键)。

### 2026-12-10 — 索引 DDL 后的列存命名快照

- Fixed：快照使用 SQL 成员中冻结的二级索引定义，把冷块和历史行绑定到原物理代次。索引 DDL 后可创建快照，恢复按该快照的定义重建索引。格式保持 v88。
- Validation：定向用例覆盖事务内删索引及修改冷块、回滚、重开、恢复后的唯一约束，以及字段和索引身份校验。完整 `make check`、真实客户端对照和 16 项恢复强杀通过；三份原文件均通过原阻塞断言，仍保留历史系统目录与集群表等差异。[证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#索引-ddl-后的命名快照)。

### 2026-12-10 — 列存新隐藏行号的写入路径

- Changed：普通列存 INSERT 使用该语句的持久行号预留范围，省去新隐藏行号的重复探测。显式主键和现存行继续查重，二级索引、外键、提交校验和取消边界保持原样。
- Validation：隐藏行号的事务和进程强杀回归、发布取消及自增索引定向回归共 7 项通过，1 项旧格式读取按原条件忽略。

### 2026-12-10 — 列存多个自增列

- Added：列存表支持非主键及多个 `AUTO_INCREMENT` 列，复用现有独立序列。无显式主键的快照恢复按实际隐藏行号重建二级索引。
- Validation：48 项定向 Rust 测试通过，1 项既有忽略。真实 MySQL 客户端的建表、写删、回滚、索引和 TRUNCATE 对照逐行一致。官方 `auto_increment.sql` 321/321、`update.test` 168/168；其他差异见[验证记录](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#多个自增列固定-mo-对照)。

### 2026-12-10 — 单表有序 DELETE

- Added：单表 `DELETE … ORDER BY … LIMIT` 复用查询排序器，按排序后的实际行键原子删除；支持空值顺序、可见列序号和预处理参数。索引和外键继续由现有写入路径更新。
- Validation：37 项定向 Rust 测试通过，1 项既有忽略；真实 MySQL 客户端的基本用例与固定 MO 输出一致。DELETE 原文件新增第 99–100 行通过，首差移至第 125 行。两份原排序文件的成功和失败报告逐字节不变。
- Limitations：隐藏行标识排序、删除原文件其余差异及批量性能继续跟踪；见[证据](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#单表有序-delete)。

### 2026-12-10 — MO 多表删除、聚合类型与列存发布取消

- Added：`DELETE … FROM … JOIN` 和 `DELETE FROM … USING` 复用 JOIN 的行键投影，按物理表去重，再原子应用删除、索引和外键变更。支持受限非递归 CTE，并在列存写视图绑定来源。
- Fixed：`MIN(NULL)`、`MAX(NULL)` 的未定型 NULL 绑定为无符号 `TINYINT`。单条自动提交的列存 SQL 在逐行准备原生提交时响应取消，丢弃该语句的未发布写入。
- Validation：固定 MO 原多表删除文件 89 匹配、2 官方忽略；真实 MySQL 客户端对照覆盖两种 DELETE 写法、CTE、预处理回滚、外键级联影响行数及极值类型。取消故障测试覆盖数据、索引、重试及重开；真实客户端中断后保持 262,144 行，重试写至 524,288 行。组合候选的[全套回放和协议差分](compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md)与其他候选分开记录。各候选及限制见[账本](docs/full-capability-gaps.md#2026-12-10-全能力对齐第一批)。

### 2026-12-10 — MO 官方测试器保护内置库清理

- Fixed：测试器的按文件和全局清理共用内置库清单。原用例中的显式 SQL、系统库权限和严格列元数据比较保持原样。
- Validation：Java 自检复现修前误发 DROP，并验证修后保护按大小写匹配、普通测试库仍清理。固定 MO 和冻结 `mors` 在目录原文件均为 34/34，原权限文件中主动发出的系统库 DROP 仍被拒绝。证据及其余兼容缺口见[账本](docs/full-capability-gaps.md#2026-12-10-全能力对齐第一批)。

### 2026-12-10 — SQL 主库默认使用 HyperClockCache

- Changed：SQL 服务主库使用 RocksDB 自带的 `AutoHyperClockCache`；缓存容量仍由 `MORS_ROCKSDB_CACHE_MIB` 配置，其他内部库、持久格式和同步写前日志保持原样。
- Validation：服务初始化回归从 RocksDB 日志确认缓存类型。50 万行、8 MiB 缓存的本机四窗混合对照共 860,619 次计量操作，零错误；点查、UPDATE、删插吞吐中位数分别提升 37.1%、52.2%、4.6%。
- Limitations：性能数据来自本机合成负载。点查 p99 从 96.18 ms 降至 42.99 ms，p50 从 3.54 ms 升至 4.03 ms。

### 2026-12-09 — MO 全能力对齐执行文档

- Added：新增[分阶段执行文档](docs/archive/2026-12-17/plan/mo-capability-alignment.md)，从固定 MO 源码枚举对外契约并映射到 Go/Rust，以 `ANY` 子查询示范如何借鉴共享机制并复验原文件，说明源码与镜像不一致时的取证规则；列出首批回归阻塞、全部原始用例领域及业务替换和回退验收。
- Validation：在固定 MO 提交核对 30 处源码路径、示例调用链及原始 SQL/result，并核对 Rust 的绑定与求值入口；1,009 份原文件的 72 个领域各归属一次。已检查文档链接、Bash 语法与回归脚本参数；21 项回归编排单测通过，临时报告验证了超时文件筛选、缺报拒绝及单文件复跑参数。
- Limitations：仅交付执行步骤，不更改产品或现有兼容性结论。

### 2026-12-09 — 保留相关子查询预筛选的括号

- Fixed：相关 `NOT EXISTS` 等查询提取外层 `AND` 条件时保留每个条件的分组，避免带括号的 `OR` 在内部 SQL 重新解析时改变优先级并返回 1235。
- Validation：新增回归覆盖真、假、NULL 条件及存在有效或过期关联记录的结果。

### 2026-12-09 — README 同机性能对比与优化诊断

- Changed：记录 MatrixOne-RS `b6469bde` 与 MO 4.2.9 同机三轮 TPC-H SF1、官方 mo-load 和独立延迟探针结果，保留各轮失败及实际事务隔离差异。
- Validation：核对逐查询时间、官方事务报告和公平准入短测；公平准入候选的删除插入吞吐触发保护线，结果保留供后续优化复核。
- Limitations：此次只发布已有测量及执行计划。公平准入和号段原型仍为实验；主线产品行为不变。

### 2026-12-09 — MO 全套与隔离重跑编排

- Fixed：全套与隔离重跑共用官方单跑入口的参数，隔离重跑继承全套的隔离级别和冻结二进制。全套拒绝空清单、缺预期、缺报和无实际比对；报告分别保留 SQL 差异、上游忽略、阻塞与未执行文件。隔离续跑核对已有子报告，混合汇总拒绝不同隔离级别的结果。
- Fixed：完整门禁首次在 50,001 行的二级索引恢复测试上超过 15 秒。仅给该批量更新分支 60 秒等待预算，保留故障注入、进程强杀及恢复断言。
- Validation：108 项 Python 测试通过；固定官方 `set/set_transaction.sql` 4/4 通过。全套生成 72 个领域、1,009 份文件的清单和报告并如实退出 1；276 份异常文件完成隔离重跑并核对续跑，详见[执行手册](docs/development-gates.md#5-门禁整改顺序)。
- Validation：本机完整 `make check` 以 `RUST_TEST_THREADS=4 GOFLAGS=-p=1` 通过。默认并行的 Go 包测试曾在 `active-delayed-fin` 超过一秒；保持原断言，单项复测 5/5 通过，串行 Go 包及整轮复验通过。普通构建产物以 `READ-COMMITTED` 回放 `set/set_transaction.sql`，同样 4/4 通过。
- Limitations：全套仍有实际 SQL 差异、两个领域超时和清理错误；托管 CI、RESTORE 自动触发及嵌套模块检查仍待实施。上游用例、预期结果与比较口径保持原样。

### 2026-12-08 — matrixone-rs 开发门禁执行手册

- Added：新增[执行手册](docs/development-gates.md)，列出按风险选测、冻结候选回放 MO 原始用例、证据判读和四项门禁整改的实施顺序与验收条件。
- Changed：README 和开发规范链接手册；README 标明全套编排的已知阻塞；[原生接口文档](docs/native-api.md)的当前 ABI 与实现统一为 15.0。
- Validation：已检查新增链接、Shell 示例语法、脚本参数与 Make 目标展开；在独立工作树实跑环境和固定 MO 用例预检、代码清单检查及 106 项 Python 测试。手册中的临时空清单反例成功捕获 `0` 个文件却返回 `passed` 的现有问题。
- Limitations：本次仅交付文档。全套编排、托管 CI、RESTORE 自动触发和嵌套模块检查的改进仍待实施；未在此候选运行完整 `make check` 或真实 MO 用例回放。

### 2026-12-07 — 更新 README 性能对比

- Changed：用 S2C 的 TPC-H SF1 和 S3A 的点查、索引更新实测替换 README 的旧版对照表。保留带版本和条件的历史参照，列出大规模分组聚合、高并发点查和混合写入的复测重点。
- Validation：对照历史同机结果、S2C/S3A 的实测记录及 MO SF1 逐题计时核对文档。
- Limitations：本次只更新文档。当前主线与 MO 4.2.9 的三轮交替对照、混合负载吞吐和请求级尾延迟仍待复测。

### 2026-12-07 — S3B 分级启动校验、窗口优化、`SELECT DISTINCT` 外排与可靠性加固

- Added / Changed：
  - **分级冷数据启动校验与全检命令 `mors verify`**（[object.rs](crates/kernel/src/storage/column_engine/object.rs)、[catalog.rs](crates/kernel/src/storage/column_engine/catalog.rs)、[engine.rs](crates/kernel/src/engine.rs)、[database.rs](crates/bridge/src/database.rs)、[database.go](internal/kernel/database.go)、[main.go](cmd/mors/main.go)）：
    - 在 `ColumnObjects` 新增 `verify_range_metadata` 与目录快检模式 `InspectMode::Fast`：启动路径 `inspect_sql_catalog` / `inspect_named_roots` 使用 `page_size=256` 校验 catalog 元数据、`.mobj` `MOBJ` 头、`MEND` 尾校验和与目录边界，不再在启动阶段逐列读取或 LZ4 解压冷块内容，将首次内容 CRC32/LZ4 校验延后至真实读列；
    - 保留按表深度校验 `inspect_table` 与全量 `inspect_sql_catalog_full_read` / `inspect_named_roots_full` / `Engine::verify_storage`，并通过 bridge `verify` 与 Go CLI `mors verify --data DIR` 对外提供离线/按需全检入口。
  - **`ROW_NUMBER()` 窗口执行优化与 `SELECT DISTINCT` 共享 `SpillBudget` 外排**（[window.rs](crates/kernel/src/window.rs)、[sort.rs](crates/kernel/src/sort.rs)、[query.rs](crates/kernel/src/query.rs)）：
    - 重构 `window::charge` 使用基于 `aggregate::payload` 的零分配字节估算 `estimated_row_bytes` 替代每行 `serde_json::to_vec` 序列化开销；在 `Binder::window` 预绑定直连列槽位 `EvalSlot::Column(usize)`，并按无分区 `()` / 单列分区 `EqualityKey` / 多列分区 `Vec<EqualityKey>` 单态化 `assign_row_numbers`，消除每行分区键 `Vec` 分配与重新绑定并均摊每 1024 行取消检查，同时保留超过 `4 MiB` `window state exceeds 4 MiB` (`1037`) 的有界物化契约；
    - 新增 32 路 `SpillBudget` 记账与 `0o600` 临时文件自动清理的 `ExternalRowDistinct`，在 `query::select_rows_without_window` 解除 `SELECT DISTINCT` 的 `4 MiB` 硬上限，内存阈值溢出后平滑接入外部去重并继续衔接 `ORDER BY` / `ExternalRowSort` / `LIMIT` / `OFFSET`（受共享 `256 MiB` spill 上限约束）。
  - **慢写取消 / 断连清理与语句级逻辑锁回滚**（[engine.rs](crates/kernel/src/engine.rs)、[write.rs](crates/kernel/src/write.rs)）：
    - 为 `Session` 增加 `statement_logical_checkpoint`，修复显式写事务 `Transaction::Write` 单条语句失败或被取消时未将 `self.logical` 回滚至语句前检查点而残留 `1205` 的问题；
    - 在 `write.rs` 的 `alter`、`stage_column_table_write` 与 `apply_referential_writes` 密集行写循环补充 `check_cancel(cancel)?`，确保广域 DML/DDL 取消与客户端断开连接快速中止并释放锁与写出门控。
- Validation：
  - 新增 `tiered_startup_checks_mobj_headers_only_and_full_verify_catches_payload_damage`、`service_tiered_startup_and_verify_storage_detect_header_and_payload_damage`、`long_snapshot_survives_seal_compact_reopen_and_table_scoped_gc`、`external_distinct_spills_dedups_refunds_budget_and_handles_failures`、`sql_select_distinct_spills_ordered_and_unordered_when_memory_tight`、`row_number_fast_paths_multi_window_and_cancel_stride`、新测试文件 [s3b_fault_matrix.rs](crates/kernel/tests/s3b_fault_matrix.rs)（`Transaction::Write` 失败/取消锁释放、慢 `ALTER`/广域 DML 取消零残留 `1205`、`RESTORE DATABASE ... SIGKILL` 重开恢复）、`TestVerifySubcommandAcceptsHealthyAndRejectsMissingStore` 与 `TestSlowWriteDisconnectCancelsWithoutResidual1205`，并更新 `select_distinct::distinct_preserves_privileges_and_limits_state` 验证 75 × 60KB 宽行平滑外排通过；
  - Linux ARM64 2C4G 容器基于 733 MiB TPC-H SF1 冷库副本（8 表、1,063 个 `.mobj` 对象、16,398 列）实测：`pre-s3b (a13e02f)` 冷启动 **`10.148 s`** → `s3b` **`0.488 s`**（↓ 20.8×）；`mors verify --data` 全量校验耗时 **`9.823 s`**；`150,000` 行 `customer` 宽串 `SELECT DISTINCT` `a13e02f` 报 `1037 (SELECT DISTINCT state exceeds 4 MiB)`、`s3b` 经外部去重 **`0.482 s`** 通过；`8,000` 行无分区 `ROW_NUMBER()` 查询 `a13e02f` 触发 `window state exceeds 4 MiB`、`s3b` 平均 **`0.124 s`**（最小 `0.025 s`）返回精确结果 `32004000`；
  - 通过 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`make inventory` 与全量 `make check`（详见提交记录）。
- Limitations：`ROW_NUMBER()` 仍沿用 `4 MiB` 内存物化上界（未外排，保证 `window state exceeds 4 MiB` 契约）；已由共享写升级为独占 `Transaction::Write` 并在事务内早期语句成功写入后再取消后续无锁键广域语句时，原生写事务仍按约定保持排他写门控直至显式 `COMMIT`/`ROLLBACK`；与 MO 4.2.9 的三轮 AB/BA 正式对照及 MOI 空库联调留待后续 S3C 终验收执行。

### 2026-12-07 — S2C 相关子查询去关联、`HashSemi`/`HashAnti`、`MORS_EXEC_ENGINE` 默认 `Auto` 与热路径批处理优化

- Added / Changed：
  - **相关子查询去关联与 `HashSemi` / `HashAnti` 物理算子**（[compile.rs](crates/kernel/src/execute/compile.rs)、[physical.rs](crates/kernel/src/execute/physical.rs)、[join.rs](crates/kernel/src/execute/join.rs)）：
    - 在 `CompactHashTable` 新增无载荷去重构建与探测（`build_dedup`、`contains_probe_row`、`KeyLayout::probe_key_value`），并在 `HashJoinOp` 接入 `JoinType::Semi` 与 `JoinType::Anti`（含基于 `residual_schema` 的非等值残余条件与先探测侧 32 路分片外排，以及向子查询内表 `ScanOp` 下推 `probe_runtime_targets`）；
    - 为 `SharedCompile` 增加全局递增 `scan_id`（防止外层、派生表与相关子查询之间探测目标编号冲突），支持相关 `EXISTS` / `NOT EXISTS`（含非等值残余谓词，覆盖 TPC-H Q4/Q21/Q22）与相关标量聚合子查询（`MIN`/`MAX`/`SUM`/`AVG` 及严格比例算术包装，拒绝 `COUNT`/`COUNT(*)`/`COALESCE`/`CASE` 以规避 COUNT 语义差异，覆盖 Q2/Q17/Q20）去关联为 `HashSemi` / `HashAnti` / `HashAggregate + HashLeftJoin`；
  - **`MORS_EXEC_ENGINE` 默认切换为 `Auto` 与热路径批处理优化**（[route.rs](crates/kernel/src/execute/route.rs)、[physical.rs](crates/kernel/src/execute/physical.rs)、[expression.rs](crates/kernel/src/execute/expression.rs)、[aggregate.rs](crates/kernel/src/execute/aggregate.rs)、[read.rs](crates/kernel/src/storage/column_engine/read.rs)）：
    - 未设置 `MORS_EXEC_ENGINE` 时默认启用 `Mode::Auto`（仍支持显式 `MORS_EXEC_ENGINE=legacy` 瞬时回退）；单句预算上调至 `640 MiB`（`JOIN_SPILL_THRESHOLD_BYTES = 224 MiB`、`AGG_SPILL_THRESHOLD_BYTES = 360 MiB`、共享上限 `CANDIDATE_BUDGET = 1280 MiB`）；
    - 将 `AggTable` 扁平化为连续紧凑数组（`GroupEntry { hash, next }` + 扁平 `atoms` / `cells` / `states` 与单一 `rows_ticket`），移除每行堆分配（`HashJoinOp::emit_unmatched_row` / `probe_chunk_into` 改用零分配 `ChunkGather::push_row_with`）、将每行取消检查/载荷预留迁至每批每列边界、`DecimalSum` 与 `FastRowValue` 增加定长 38 位十进制快速路径，并将 `ScanOp::execute` 的双块步锁栅栏改为共享块池 + `sync_channel(16)` 连续流水线。
- Validation：
  - 新增 `s2c_correlated_subquery_semi_anti_agg_parity`（校验内存态与 `64 B` 强制外排与 `legacy` 一致性、`parent_budget.used() == 0` 零泄漏及 `COUNT(*)` 安全回落）；`cargo test -p mors-kernel --lib execute::` 93/93 通过；
  - Linux ARM64 2C4G Docker（默认未设置 `MORS_EXEC_ENGINE` 即 `Auto`、`MORS_PARALLEL_WORKERS=2`）完整 TPC-H SF1 验证：**22/22 全部通过 golden 校验且无误差，总墙钟 `18.010 s`（全部 22 条均在物理执行树下完成；Q1 `1.552s`、Q18 `1.973s`（触发 32 路外排 `47,264,031 B`、`query_peak=660,903,602 B`）其余 20 条在 `0.123s–1.537s` 间），容器末态内存 `256.7 MiB / 4 GiB`**；
  - 通过严格 Clippy、`make inventory` 与全量 `make check`（详见提交记录）。
- Limitations：`RIGHT`/`FULL OUTER JOIN`、窗口函数与 `SELECT DISTINCT` 外部溢写留待后续 S3B/总验收切片处理；`plan` 内偶发持有的中间预留字节（如 Q10/单次 `380000 B`）随 `select_general` 返回释放，下一查询 `parent_used = 0`。

### 2026-12-07 — S3A OLTP 索引更新、60s 稳态点查抗衰减与 `MORS_PAIRED_WAL` 实证评估

- Added / Changed：
  - **非主键二级索引路径扩展与并发写锁放行**：将 [query.rs](crates/kernel/src/query.rs) `secondary_integer_lookup` 扩展为 `secondary_lookup`（同步更新 [write.rs](crates/kernel/src/write.rs) `dml_rows` 与 [route.rs](crates/kernel/src/execute/route.rs)），在精确整型字面量之外支持 `CHAR`/`VARCHAR`/`TEXT` 规则索引等值匹配并优先选择 `UNIQUE` 索引；放开 [row_lock_sql.rs](crates/kernel/src/engine/row_lock_sql.rs) `index_locks` 对普通非唯一二级索引（含 `CHAR`、前缀及复合索引）及 `CHAR` 单列唯一索引的行级共享锁限制，使 `UPDATE ... WHERE <indexed_char> = '...'` 直接经二级索引定位并持有主键共享行锁；
  - **`MORS_EXEC_ENGINE=auto` 单表索引点查旁路**：在 [route.rs](crates/kernel/src/execute/route.rs) `select_general` 新增 `single_table_index_lookup` 判断，当 `MORS_EXEC_ENGINE=auto` 遇到单表 `WHERE` 命中主键、主键前缀或二级索引时直接回流既有索引点查路径（不再退化为全表 `ScanOp`，`vector` 显式模式不受影响）；
  - **点查目录缓存与稳态链路加固**：在 [rocks.rs](crates/kernel/src/rocks.rs) 与 [catalog.rs](crates/kernel/src/storage/column_engine/catalog.rs) 为只读不可变 `(tenant, table, generation, block_count, block_indexed_count)` 增加有界 LRU 索引块目录缓存（上限 64 表），[layout.rs](crates/kernel/src/storage/column_engine/layout.rs) 新增 `lookup_located` / `read_version_projected_located` 向 [storage.rs](crates/kernel/src/storage.rs) 直接传递已定位块元数据与偏移量以跳过重复目录扫描与线性 `row_id` 查找；将 [object.rs](crates/kernel/src/storage/column_engine/object.rs) `CACHE_HANDLES` 由 128 提至 512（仍受 `CACHE_BYTES = 32 MiB` 上限约束）减少多表 `.mcol` 句柄抖动，并移除 [column_maintenance.rs](crates/kernel/src/engine/column_maintenance.rs) 只读高负载下 `wake = true` 空转唤醒；
  - **网关默认并发连接上限调整**：将 [server.go](internal/gateway/server.go) `DefaultMaxConnections` 从 `32` 调整为 `64`（与 `MaxConnections = 64`、桥接层 64 会话上限及 [main.go](cmd/mors/main.go) 一致），避免默认配置下 50–60 并发连接建连即被拒绝；
  - **`MORS_PAIRED_WAL` 实证评估与边界保持**：Linux ARM64 2C4G 容器 20 并发实测显示，现有 `try_publish_hot_pair` 依赖 `schema.indexes.is_empty()` 且行已处于热区，在包含二级索引的 `sbtest` 表上成对提交为 `0` 次且未提升 TPS（`329.3 QPS` vs 关闭时 `429.5 QPS`）；保留 `MORS_PAIRED_WAL` 默认关闭（`false`），维持显式 opt-in。
- Validation：
  - 新增 `non_pk_indexed_char_update_uses_secondary_index_and_row_locks`、`s3a_auto_mode_bypasses_full_scan_for_point_and_secondary_index_lookups`，更新 `exec_guard_tests::secondary_integer_index_lookup_guard` 与 `bulk_load::tests::block_indexed_lookup_version_compact_all_dead_conflict_and_corruption`（验证缓存复用后 `BLOCK_READ_TRACE == (0, 0)`）；
  - Linux ARM64 2C4G 容器（`MORS_EXEC_ENGINE=auto`、`MORS_PARALLEL_WORKERS=2`、`10 tables x 20k rows` 后台封存后）实测：`50` 并发 `60s` 稳态点查达 **`2925.9 QPS`（`0` 错误，各 `10s` 窗口 `2981.6 → 3112.0 → 2811.8 → 2952.0 → 3018.8 → 2674.0`，p50 `11.79 ms`，对比 `abb3753` `108 QPS / 32 errors` 提升 ~27×）**；`20` 并发非主键 `CHAR(120)` 索引更新 `update_c` `10s` 窗口达 **`411.1 QPS`**（接近 `update_pk` `429.5 QPS`）；
  - 通过严格 Clippy、`make inventory` 与全量 `make check`（详见提交记录）。
- Limitations：`MORS_PAIRED_WAL=1` 仍仅覆盖无二级索引且无外键的列存热行点更新；点查与更新的 10 表 × 10 万行正式 `mo-load` 3 轮 AB/BA 对照留待后续 S3C 总验收执行。

### 2026-12-07 — S1.2 默认列存外键、FULLTEXT 与 IVFFLAT 能力闭环

- Added：解除默认列存表对外键、`FULLTEXT` 与 `IVFFLAT` 索引的能力门禁，并与列事务及二级索引维护完整接通：
  - **列存外键与级联写协调**：放开 [write.rs](crates/kernel/src/write.rs) `validate_column_schema`、`CREATE TABLE` 及 `apply_referential_writes` 中对外键与多表级联写的限制，新增 `stage_column_table_write` 统一承担列存单表写与经过 `prepare_referential_writes` 校验/级联后的多表读写提交（涵盖 `RESTRICT`/`NO ACTION` `1451`/`1452`、`ON DELETE CASCADE`/`SET NULL`、`ON UPDATE CASCADE`、自引用外键、`ALTER TABLE ... ADD/DROP FOREIGN KEY`、主键重复优先报错以及列行表混合外键）；
  - **列存 `FULLTEXT` 与 `IVFFLAT` 同事务维护**：放开 [write.rs](crates/kernel/src/write.rs) `CREATE INDEX` 对非规则索引与无主键索引的限制，在 [indexes.rs](crates/kernel/src/indexes.rs) `prepare_column` 中接入 `ivfflat::prepare_write`，并在 [fulltext/postings.rs](crates/kernel/src/fulltext/postings.rs) 新增 `prepare_column`（复用统一旧行装载逻辑）与列存 `apply` 联动维护 `fulltext_postings_v1`、`ENTRIES`、`LOCATIONS` 与 `CENTROIDS`；同步修复列存 `TRUNCATE` 保留 `IVFFLAT` 质心、无主键列存表 `ALTER TABLE` 索引键同步与 `CLONE` 下 `IVFFLAT` 索引回填；
  - **显式事务 Savepoint 与重开一致性**：非单一规则索引/无主键/含外键列存写统一路由至原生 `WriteTransaction`，与主数据共享同一事务保存点（`SAVEPOINT`/`ROLLBACK TO`）和恢复边界。
- Validation：
  - 新增 `column_sql_foreign_keys_restrict_cascade_set_null_savepoint_and_reopen`、`column_sql_fulltext_default_ngram_json_value_postings_savepoint_and_reopen`、`column_sql_ivfflat_create_incremental_dml_savepoint_truncate_and_reopen`，并更新 `column_sql_alter_modify_column_cold_hot_indexes_and_reopen` 为无效父表外键测试；41/41 `column_sql` 单元测试通过（含冷块封存、Savepoint 回滚与重开恢复）；
  - 完整 `make inventory` 与 `make check` 通过（见提交结果）。
- Limitations：列存与 `CREATE TABLE ... AS SELECT` / `CLONE` 携带外键、显式事务内非常规列存建表/生命期 DDL 及历史保护列表的索引检索仍沿用既有限制；完整 Linux 容器内 Stage103 对照复跑与 MOI 空库联调留待后续 S3C 总验收。

### 2026-12-07 — S2B 通用向量物理算子、表达式扩展、LEFT JOIN / Spool CTE 与双轨退场

- Added：大幅扩展通用 `PhysicalOp` 算子树与 `compile_select` 编译覆盖（[compile.rs](crates/kernel/src/execute/compile.rs)、[physical.rs](crates/kernel/src/execute/physical.rs)、[expression.rs](crates/kernel/src/execute/expression.rs)、[join.rs](crates/kernel/src/execute/join.rs)）：
  - **算子与聚合**：`LimitOp`（无序 `LIMIT`/`OFFSET` 早停短路）、`SpoolNode`（非递归 CTE/重复引用派生表一次物化、多处复扫并支持 32 路 `HashPartitions` 外排）、`JoinType::Left`（内存与多级分片外排左外连接，含 `ON` 右表叶谓词下推与残余条件分离）、`HAVING`（聚合后过滤）、`SELECT DISTINCT`（去重算子）、聚合组合表达式重写（`__mors_agg_N`）、`ORDER BY` 隐藏排序列自动裁剪，以及 `AVG`、`COUNT(DISTINCT)` 聚合；
  - **表达式与连接键**：支持 `CASE WHEN`、`SUBSTRING`/`SUBSTR`、`/` 除法（含零除错误对齐）、全 `+ - * /` 标量及 `DECIMAL` 算术、`DATE +- INTERVAL` 常量折叠、`OR`/`NOT`/`BETWEEN`/`IN (...)`（含三值逻辑公因子上提与隐含单叶析取预过滤）、预编译常量 `LIKE`；`KeyLayout` 扩展至 `Text`/`Char`/`Varchar`、`Date`、`Decimal` 及有符号/无符号混算整型（保持 16 字节定长 `Entry`），并接入无关联标量子查询与 `IN (SELECT ...)` 子查询；
  - **热路径与预算加固**：[aggregate.rs](crates/kernel/src/execute/aggregate.rs) 为 `DecimalSum` 增加 `DECIMAL(1..=38)` 栈上定长 `i128` 累加器，[expression.rs](crates/kernel/src/execute/expression.rs) 增加无堆分配 `FastRowValue` 与 `KeyRef` 零分配分组探测，[physical.rs](crates/kernel/src/execute/physical.rs) 在 `HashJoinOp`/`AggTable` 扩容前计入 `2×` 增量与 `16 MiB` 裕量触发平滑外排，[route.rs](crates/kernel/src/execute/route.rs) 将通用/候选查询预算上限提升至 `128 MiB`（共享上限 `256 MiB`，测试覆盖的 `TEST_PARENT_BUDGET` 紧预算行为不变）。
- Changed：移除针对特定查询形态的 `CteShape` 与 `ProfitShape` 双轨代码（删除 `execute/cte.rs`、`execute/grouped_join.rs` 并精简 [plan.rs](crates/kernel/src/execute/plan.rs) 与 [route.rs](crates/kernel/src/execute/route.rs)），`select_cte` 与 `select_derived` 统一汇入 `select_general` 通用物理规划器，同步保留 `cte_diagnostics` 观测事件与 [batch.rs](crates/kernel/src/batch.rs) 调用方归属。
- Validation：
  - 新增 `s2b_operators_expressions_left_join_cte_subquery_parity` 并刷新 `w4_p2_general_physical_plan_multi_join_agg_sort_matches_legacy`，全部 91 项 `execute::` 单元测试、58 项 `predicate_subqueries`（1 ignored 为既有 P3A 限制）与 5 项 `select_cte` 集成测试通过；
  - Linux ARM64 2C4G Docker（`MORS_EXEC_ENGINE=auto`、`MORS_PARALLEL_WORKERS=2`）完整 TPC-H SF1 验证：**22/22 全部通过 golden 校验且无误差**，`MORS_EXEC_ROUTE_TRACE=1` 实证 **16/22 条**（`Q1`/`Q3`/`Q5`/`Q6`/`Q7`/`Q8`/`Q9`/`Q10`/`Q11`/`Q12`/`Q13`/`Q14`/`Q15`/`Q16`/`Q18`/`Q19`）走 `Vector` 路径；Q1 从优化前 13.11 s 降至 3.02 s，Q10 稳定在 810 ms 并平滑外排（`spill_partitions=32`，`spill_bytes=10.8 MB`、`rf_pruned_rows=5.87M`、`query_peak=70.7 MiB`），Q6（905 ms vs 1239 ms）/ Q9（2024 ms vs 2640 ms）/ Q15（540 ms vs 1703 ms）均明显优于基线；16 条 `Vector` 查询合计 **19.43 s**，22 条总耗时 **41.85 s**（对比 `abb3753` 93.18 s 下降 55%，剩余 22.42 s 来自 S2C 待迁的 6 条相关子查询 `Q2`/`Q4`/`Q17`/`Q20`/`Q21`/`Q22`），容器 `memory.peak=394534912`（~376.3 MiB）；
  - 全量 `make inventory` 与 `make check` 验证通过（见最终结果）。
- Limitations：`HashSemi` / `HashAnti` 与相关子查询去关联（`Q2`/`Q4`/`Q17`/`Q20`/`Q21`/`Q22`）、窗口函数 `ROW_NUMBER`、`SELECT DISTINCT` 外部溢写、部分并行聚合以及将 `MORS_EXEC_ENGINE` 默认值切换为 `auto` 留待后续 S2C / S3B 切片。

### 2026-12-06 — S1.1 列引擎 Stage103 DDL/DML 缺口闭环与 s95 异步统计差异登记

- Added：
  - **列存 `CREATE TABLE ... LIKE` / `CLONE`**：放开 [write.rs](crates/kernel/src/write.rs) 中 `validate_column_schema` 对 `CLONE` 的阻塞，新增 `clone_column_data` 经统一快照遍历（冷块 + 热行）并按列式写入布局、自增序列高水位与常规二级索引重建目标列存表（亦支持从列存表克隆至临时行表），保持显式事务列生命周期门禁与既有不支持约束拒绝不变；
  - **列存 `ALTER TABLE`（含 `MODIFY COLUMN`）**：[write.rs](crates/kernel/src/write.rs) `alter` 支持列存表 `ModifyColumn` / `AddColumn` / `DropColumn` / `RenameColumn` / `DropIndex` / `AddPrimary` / `DropPrimary`（拒绝外键、历史保护表及显式事务列 `ALTER`），经 `column_catalog::detach` 与新 `SchemaVersion`/表身份重建列布局、二级索引及迁移行数据；
  - **列存 `INSERT IGNORE` / `ON DUPLICATE KEY UPDATE` / `REPLACE INTO`**：在 [storage.rs](crates/kernel/src/storage.rs) 新增 `View::column_row_by_primary`，扩展 `DuplicateState` 与 `apply_referential_writes` `Insert` 路径以统一处理列存主键及 `UNIQUE` 二级索引冲突探测、原地更新、`REPLACE` 冲突行墓碑删除与同批先插后改，同时补齐 [sql.rs](crates/kernel/src/sql.rs) `REPLACE INTO` 规范化校验与 [engine.rs](crates/kernel/src/engine.rs) 列访问守卫；
  - **`s95_identity_relation_stats` 已知差异登记**：在 [report.go](internal/compare/report.go) `Comparison` 新增可选字段 `known_approximation`（保留原始 `status: "row_mismatch"`、`rows_match: false` 与 `performance_eligible: false`），在 [mo_compare.py](scripts/mo_compare.py) `summarize_report` 中同步拆分 `known_approximate_stats_differences` 与 `unexpected_non_match_comparisons`，并在 [compatibility.md](docs/compatibility.md) 登记 `mo_table_rows` 返回精确活行数 `2` 与 MO 4.2.9 异步近似统计 `0` 的语义差异。
- Validation：
  - 更新 `column_sql_create_insert_scan_point_duplicate_and_reopen`、`column_round12_pk_update_cold_spill_and_ddl_guards`，新增 `column_sql_clone_and_like_preserve_cold_hot_indexes_and_sequences_across_reopen`、`column_sql_alter_modify_column_cold_hot_indexes_and_reopen`、`column_sql_upsert_and_replace_into_cold_hot_savepoint_and_reopen`、Go `TestCompareResultsAnnotatesS95ApproximateTableRowsWithoutHidingMismatch` 与 Python `test_summary_requires_both_targets_and_preserves_errors` 覆盖；
  - 完整 `make inventory` 与 `make check` 通过（具体见本切片提交结果）。
- Limitations：列存 `CREATE TABLE ... AS SELECT`、`ALTER TABLE` 在显式事务或历史保护表上的执行、无主键列存表 `REPLACE INTO` 以及 Linux 容器内 Stage103 对照复跑留待后续总验收。

### 2026-12-06 — S2A 通用向量物理执行器性能乘数与有界外排（ZoneMap / RuntimeFilter / CpuPool / Spill）

- Added：为通用 `PhysicalOp` 算子树（[physical.rs](crates/kernel/src/execute/physical.rs)、[compile.rs](crates/kernel/src/execute/compile.rs) 与新增共享二进制外排模块 [spill.rs](crates/kernel/src/execute/spill.rs)）补齐四项通用加速与资源有界机制：
  - **冷块 ZoneMap/Bloom 裁剪**：扩展 [read.rs](crates/kernel/src/storage/column_engine/read.rs) `ScanSpec::prune` 与 `ScanSource::cold_block_may_match`，`compile_select` 从单叶谓词提取 `PruneOp` 并在读前按 `BlockMeta` 元数据直接跳过不命中冷块（热行与覆盖层仍按快照扫描以保持 MVCC 语义一致），同步回填 `mors_scan` / `mors_exec` 裁剪计数；
  - **Runtime Filter 下推**：`HashJoinOp` 在构建阶段为整型连接键同步收集 `KeyRangeBloom`（范围 `[min, max]` + 固定 256 KiB Bloom 位图，空表直接短路），推回探测侧 `ScanOp` 参与冷块裁剪并在解码 `late` 载荷列前按行预过滤；
  - **`CpuPool` 多核并行冷块扫描**：`ScanOp` 经 `Coordinator::with_worker` 与 `ScanSource::cold_reader` 协同双核并发扫描/过滤/晚物化并按块序交付上游算子（阻塞与存储 I/O 让出 CPU 许可）；
  - **有界 TopN 与二进制分片外排**：`SortOp` 对有界 `LIMIT` 改用最大堆避免全量缓存，无界排序改用 `ExternalSortRuns`；`HashJoinOp` 与 `HashAggregateOp`（配合 [join.rs](crates/kernel/src/execute/join.rs) 原生行导出/导入）在逼近 64 MiB 语句预算时自动切入 32 路二进制哈希分片外排，全部临时目录（`0o700`/`0o600`）随消费即删并在 `Drop` 回收到 256 MiB 共享外排上限。
- Fixed：
  - 修复 `compile.rs::assemble_join_pipeline` 多表连接基数未计入主外键连接域导致的构建/探测方向反转，使大事实表稳定留在 `probe` 侧并触发 Runtime Filter 预过滤；
  - 为 `Route::select_general`（[route.rs](crates/kernel/src/execute/route.rs)）补齐终态 `mors_exec`（`operator=physical_plan_complete`）诊断输出（含预算高水位、裁剪、外排分区/字节及并行 worker 数），并提升 Q3 等通用查询在 `auto` 下的预算韧性，消除 `ERROR 1037`；同步刷新 [compatibility.md](docs/compatibility.md) 与 [ADR 0182](docs/adr/0182-vectorized-execution-engine.md)。
- Validation：
  - 新增并全通过 `s2a_cold_block_zonemap_pruning_and_hot_overlay_parity`、`s2a_runtime_filter_pushdown_and_empty_short_circuit_parity`、`s2a_forced_join_agg_sort_spill_parity_and_cleanup`、`s2a_spill_cap_exceeded_returns_resource_error_without_leak` 及全部 107 项 `execute::` 单元测试；
  - Linux ARM64 2C4G Docker（`MORS_EXEC_ENGINE=auto`、`MORS_PARALLEL_WORKERS=2`、`MORS_EXEC_ROUTE_TRACE=1`）复用冻结 `tpch_1g` 实测：**Q3 从基线 315.6 ms `ERROR 1037` 修复并提速至 882.8 ms**（对比同期 `legacy` 3755.1 ms 提速 4.25×，SHA-256 `e7be2f4f0e0f` 一致），`mors_exec` 实证 `rf_pruned_rows=3709898`、`workers=2`、`query_peak=54225547`（~51.7 MiB）、`query_used=0`；22/22 全部查询零错误通过且与 `legacy` / 基线 SHA-256 完全一致，容器总墙钟 74.38 s，容器 `memory.peak=421072896`（~401.6 MiB，对比基线 ~717.8 MiB 下降 44%）；
  - 全量 `make inventory` 与 `make check`（详见提交后最终验证结果）全部通过。
- Limitations：`select_general` 仍不覆盖外连接、相关子查询、`DISTINCT`/`HAVING`/`AVG` 等算子；`HashJoinOp` 溢出分区仍以单遍行缓冲解码 `probe` 批而非持久化零拷贝列块；并行作用域目前落在 `ScanOp` 冷块解码与行过滤阶段。

### 2026-12-06 — 大文件测试分离与 compile_select 结构化拆分

- Changed：按职责与定位边界精简头部膨胀文件、清理单函数巨块与内联测试混装，不改动外部 SQL/ABI 行为：
  - [execute/mod.rs](crates/kernel/src/execute/mod.rs)（`4612 → 73` 行）：将内联单测迁至同级 [execute/tests.rs](crates/kernel/src/execute/tests.rs) 与 [execute/route_tests.rs](crates/kernel/src/execute/route_tests.rs)，同步更新子进程 `--exact` 路径，保持 `execute::chunk` 测试辅助导出与 `execute::route_tests::*` 路径；
  - [execute/compile.rs](crates/kernel/src/execute/compile.rs)（`1641` 行）：将 `compile_select` 拆分为 `parse_select_inputs`、`bind_select_clauses`、`classify_predicates`、`plan_join_order`、`build_leaf_node`、`assemble_join_pipeline`、`build_output_pipeline` 七个单职责阶段函数，消除 `simple_function_args`、`combine_conjuncts` 与 `slot_lookup_map` 重复；
  - `storage/column_engine/`：将 [read.rs](crates/kernel/src/storage/column_engine/read.rs)（`10530 → 4205` 行）、[layout.rs](crates/kernel/src/storage/column_engine/layout.rs)（`7963 → 4346` 行）、[catalog.rs](crates/kernel/src/storage/column_engine/catalog.rs)（`7689 → 4502` 行）中合计约 1.3 万行内联 `#[cfg(test)]` 模块迁至同级 `*_tests.rs` 文件，打通 `read.rs` 中段生产逻辑连续性并保留原测试模块名；
  - [engine.rs](crates/kernel/src/engine.rs)（`6151 → 4551` 行）：将 `impl Drop for Session` 移回 `impl Session` 邻近位置，并将末尾 5 个内联测试模块迁出至 `crates/kernel/src/engine/*_tests.rs`，同步运行 `make inventory` 刷新 [code-size-report.md](docs/code-size-report.md)（638 个文件，依赖环检查通过）。
- Validation：由下方 `make check` 完整套件统一验证。
- Limitations：`join.rs`（9130 行生产代码）、`sql.rs`（6595 行）、`write.rs`（5858 行）、`engine/subquery.rs`（7413 行）与 `expr.rs`（4529 行）仍属大型核心模块，保留原位以避免高风险机械切块，后续随 W4 P2/P3 通用物理执行树收拢与演进按职责逐步拆分。

### 2026-12-06 — W4 P2 Slice 1 通用向量物理算子树

- Added：在 `crates/kernel/src/execute/` 新增通用物理算子树（[physical.rs](crates/kernel/src/execute/physical.rs)）与通用 SQL 编译器（[compile.rs](crates/kernel/src/execute/compile.rs)），覆盖 `ColumnScan`（单表/多表早晚双阶段列裁剪与 `ParallelPredicate` 下推）、`Filter`、`HashJoin`（复用意图整数 `CompactHashTable` 与复合连接键、`NULL` 拒配及残余谓词）、`HashAggregate`（通用哈希分组与 `COUNT(*)`/`COUNT(col)`/`SUM`/`MIN`/`MAX`，含空输入语义）、`Project` 与 `Sort`（`ORDER BY` 列别名/序号解析及 `LIMIT`/`OFFSET`）。复用 `join::planner::order` 选择多表连接顺序，经 `Route::select_general` 接入单表与多表查询的 `auto`/`vector` 路由（保留 B3/C3/D2 既定形状门禁与测试边界，不支持形态回落既有路径）。
- Changed：`join::planner`（`Estimate`、`Edge`、`and_selectivity`、`order`）与 `batch::DataChunk::project_selected_from`、`TypedScalar` 暴露为 `pub(crate)` 供通用执行树复用；`execute::expression` 的 `BoundExpr`/`BoundPredicate`（含新增 `BoundExpr::Add` 与文本定长支持）开放给生产构建；同步更新 [compatibility.md](docs/compatibility.md) 与 [ADR 0182](docs/adr/0182-vectorized-execution-engine.md)。
- Validation：完整 `make inventory`（625 个文件、`code_inventory.py` 通过；新增 `crates/kernel/src/execute/physical.rs` 801 行、`crates/kernel/src/execute/compile.rs` 1587 行）与 `make check`（Python 106/106 单元测试、`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo check -p mors-bridge --features restore-crash-test`、`cargo test --workspace --locked`、Go 全部包 `-race` 测试、`go vet` 与 `./bin/mors version` ABI 15.0）均通过；`w4_p2_general_physical_plan_multi_join_agg_sort_matches_legacy` 覆盖混合冷热扫描、多表内连接/逗号连接、空表聚合、分组与无分组极限、`ORDER BY` 别名/序号、不支持形态回落及 0 字节预算回收，且全部 103 项 `execute::` 单元测试通过。
- Limitations：仅覆盖简单列存内连接/逗号连接的单块 `SELECT`（不含外连接、子查询、`HAVING`、`DISTINCT`、`AVG`、非整型等值连接、窗口函数、无 `ORDER BY` 的 `LIMIT`/`OFFSET` 以及单行结果外的扩展算术树）；`PhysicalPlan::run` 仍逐行汇总入 `Reply`，流式拉模式 ABI 与无界外排融合留在后续切片。

### 2026-12-06 — 审查细节修复与结果分帧去重复序列化

- Fixed：`pin_autocommit_update` 为负数主键（含 `i64::MIN`）构造 `UnaryOp::Minus` 字面量，`row_lock_sql::bounds` 与 `simple_value` 同步识别带负号整型常量，避免负数主键回退到表级排他锁。
- Fixed：Go `Session.drain` 在每次 `fetch` 前检查 `ctx.Err()`，取消时及时中止拉帧；`Request::ResetCancel` 清理残留续传状态。
- Changed：`write_phase` 仅在 `#[cfg(test)]` 下编译并按 `enabled()` 门控采样时钟；`detach_continuation` 用单次扫描和 `split_off` 切分帧，消除按帧重复全量序列化；`bridge::frame_reply` 直接流式写 JSON 字节，避免中间 `serde_json::Value` 树；刷新 `README.md` 列存储概览并清理已合入的 `oltp-update-w4-generic` 工作树。
- Fixed：按 ADR 0183 刷新 `TestVector64TextBinaryPrecisionAndOutputBudget`，验证跨行定长展开的 `VECF64(4096)` 结果不再被 8 MiB 合计拒绝，并修复 Rust 1.97 下的两处 Clippy 告警。
- Validation：完整 `make check`（Python 3.12 下 `scripts/code_inventory.py` 与 106/106 脚本单元测试、`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo check -p mors-bridge --features restore-crash-test`、`cargo test --workspace --locked`、`make build`、`go test -race` 全部 Go 包、`go vet` 与 `./bin/mors version`）退出 0；新增 `pin_autocommit_update_handles_negative_and_min_primary_keys`、`non_point_autocommit_update_pins_negative_primary_keys`、`TestDrainStopsWhenContextCancelled` 及多帧 `detach_continuation` 断言均通过，`TestVector64TextBinaryPrecisionAndOutputBudget` 已对齐 ADR 0183 并通过。
- Limitations：语句执行完成后的 `Reply` 仍整体在内存组装后再分帧，Go 端 `drain` 仍拼接完整 `reply.Rows`；真正流式减内存仍留待拉模式流式 ABI。本次分帧序列化去放大收益尚待 Linux 容器复测。

### 2026-12-06 — 排序工作集与结果单帧

- Changed：8 MiB 只限制一次 native JSON 帧。无界 `ORDER BY` 用语句级 spill，内存 run 128 MiB，超出写排序 run，256 MiB 与聚合、JOIN 共用同一笔账。比较仍是 SQL 排序，不是等值键。结果按 `fetch` 续传，MySQL 编码不再按 8 MiB 合计拒绝。ABI 升到 15.0。见 [ADR 0183](docs/adr/0183-sort-workspace-and-result-frames.md)。
- Validation：强制 spill 的顺序、NULL 和输入序号与内存排序一致；1500 行约 21 MiB 的 `SELECT` 和按大列排序都返回全量；native `execute`/`fetch` 把 200 行、每行 60000 字节的有序结果分帧取完，单帧不超过 8 MiB。MySQL 编码三行约 3 MiB 文本不再按 8 MiB 合计拒绝。Go 侧 ABI 契约为 15.0。
- Limitations：语句结果在分帧前仍组装在内存里。单行放不进一帧仍返回 1037。`SELECT DISTINCT` 仍是 4 MiB。按批从归并拉行还没有做。

### 2026-12-05 — README 对比标出当前更新路径

- Changed：同机对比的 20 并发更新一行同时写出 `c101e25` 的十表结果和当前 `1b9589b`。补测表改为 `0cfa495` 对 `1b9589b`。单列 DECIMAL SUM 只记行为，不改 Q6 计时。
- Limitations：十表混合负载没有按 Linux 2 vCPU / 4 GiB 重跑。除更新一行外，同机表其余数字仍是 2026-12-04。

### 2026-12-05 — 单表无分组 DECIMAL 列 SUM 进入向量管道

- Changed：普通列存单表的无分组 `SUM` 可以是一个 `DECIMAL(1..=38)` 列，也可以是原来的两列 DECIMAL 乘积。两者走同一条扫描、过滤、求和。单列留在协调者路径，不开启冷块双扫描。
- Validation：debug 定向测试 `w4_sum_of_one_decimal_column_uses_vector_pipeline`、`w4_p1b3_wide_scale_predicate_uses_exact_comparison`、`w4_p1b3_variable_projection_is_not_a_column` 均通过（0.18s）。单列 `SUM(amount)` 与 legacy 结果一致，`auto` 记为 Vector；`SUM(qty)` 仍回旧路径，严格模式返回 1235。
- Limitations：分组、连接和 CTE 仍由 ProfitShape、CteShape 承接。没有新增按查询编号的 Shape，也不把 22 条 TPC-H 记为已覆盖。

### 2026-12-05 — 非点自动提交 UPDATE 只锁命中的主键

- Fixed：简单等值合取恰好命中一行时，自动提交 UPDATE 先在已提交快照上定位单整数主键，再只锁该行并重验原谓词。零行不再取表级排他锁。多行、改主键、外键和非简单谓词仍走原来的表级排他锁。
- Validation：debug 探针，1 万行列存、无二级索引。改前 `WHERE c = ?` 的 20 并发 p50 11.7s、逻辑锁等待平均 8.66s、执行平均 601ms，`shared=0`。改后同一探针 p50 881ms、逻辑锁等待平均 14.0ms、执行平均 850ms、`shared=40`，吞吐 1.7 QPS → 21.6 QPS。单线程仍约 522ms，时间在发现行的表扫描上。主键点更新仍是共享锁，p50 24.8ms。正确性测试 `non_point_autocommit_update_locks_matched_row` 通过：两行谓词仍更新两行，同一行并发 `k=k+1` 得到 +2，零行 affected 为 0。
- Limitations：快照之后才命中的行本次看不到。发现阶段仍可能扫完整张表；没有可用索引时，单条语句的扫描时间还在。显式事务未改。

### 2026-12-05 — 基于连接输出的普通表排序

- Changed：显式 INNER 链与逗号 JOIN 的公共排序按累计中间行数选取连通前缀，考虑主键、同视图有界 NDV 和冷块行数提示。缺估计时沿用已有回退。
- Added：多表全局 `COUNT(*)` 支持逻辑 EXPLAIN，并用含冷块的大表和重复键回归覆盖改写前后的等价性。
- Validation：本机同一份 SF1 数据快照对照，两版 22/22 查询结果 SHA 一致。两个 worker，分别热跑三次，Q5 中位数 4.73 s → 2.44 s，Q7 5.00 s → 4.96 s。宿主机共享负载，未作为 Linux 2C4G 基准。

### 2026-12-04 — README 同机对比复测

- Changed：用 `main` 的 `c101e25` 对照官方 MatrixOne 4.2.9，刷新 README 的 TPC-H SF1、十万行 OLTP、资源占用及 MOI 代表 SQL 结果。
- Validation：复用同源码 Linux ARM64 镜像，两端 SF1 22/22、Q11 独立复跑各 3/3，十万行 OLTP 的初始数据哈希一致且客户端零错误，五条 MOI 代表 SQL 结果一致。
- Limitations：上次 Q11 断连本轮未复现，原因尚未确认。两轮吞吐波动明显，真实 MOI 工作负载、迁移与回退仍需验收。

### 2026-12-04 — README 对比与容器使用

- Changed：README 增加 MatrixOne 4.2.9 与候选 `7da3965` 的功能、性能和资源对比，以及 Docker Compose 快速开始、独立镜像构建和 MOI 空库试用入口。
- Validation：Dockerfile 静态检查、独立 Compose 与 Matrixflow 合并配置检查通过。Linux ARM64 的 `b45cfaa` 镜像通过独立空卷的认证健康检查、宿主 MySQL 建表写读和重启后回读。复用同源码提交的完整 `make check` 成功记录。
- Limitations：对比数字对应固定版本和隔离测试负载。产品级验收、迁移与回退仍是现役切换条件。

### 2026-12-04 — W4 P1-F Q6 生产冷块双扫描

- Added：Q6 窄 DECIMAL 扫描在同一快照并行读取相邻冷块，两个扫描者各自筛选和投影。协调者按窗口顺序合并精确 SUM。
- Changed：共享 128 MiB 父账本空闲时才准入第二扫描者，按块对归还独占额度。有竞争时按原顺序执行。
- Validation：合成 SQL 检查不同线程的实际冷块投影、结果一致、首错与取消清退。
- Limitations：原单扫描诊断继续走既有路径。双扫描诊断、真实 Linux SF1 和正式计时待验收。

### 2026-12-04 — W4 P1-F Q15 并行尝试与顺序接手（定向验收）

- Changed：Q15 专项诊断独立开启 route、CTE 和 scan，关闭会改变并行准入的 batch telemetry；正式计时与其他查询配置保持原有路径。
- Added：协调线程将真实冷并行尝试、worker/validate/merge 终态及热端失败关联到声明和 producer，按真实 scan/attempt/worker 身份记录；只有顺序物理入口确认同表同快照才记录接手。归约器核对两套有界传输、worker 清退与因果边。扫描诊断将 1317 的并行尝试标为 cancelled，F1 回归随之精确校验该终态。
- Validation：八冷块合成 Q15 的自然并行成功与预算注入回退分开留原始帧，另测取消、validate/merge 和热端失败；与顺序结果及类型对照。定向 Rust/Python、4→2、fmt、严格 Clippy 和 inventory 的命令及退出状态见本树 `target/p1f-q15-retry-evidence/`。
- Limitations：冷聚合 legacy 使用数值预算与独立 worker 生命周期；typed CTE 的 1317 及父子租约归零由独立测试证明，不能当作同一次 legacy 取消的租约事件。直接热页和其他未关联路径、消费者实读字节与 legacy 独占 CPU 不完整。未运行全量或真实容器，Linux wire、真实 SF1、三表和正式计时由调用方组织。

### 2026-12-04 — W4 P1-F Q6 内部列统计锁

- Fixed：冷块 visibility 内部列读取和解码不再持有扫描统计锁；逐列短锁记账，并以列本地字节汇总 visibility。
- Validation：合成冷块交接锁探测及定向回归见 `target/p1f-q6-visibility-lock-evidence/`。
- Limitations：仍使用现有单扫描分工；共享父账本、窗口首错和真实双扫描尚未放行，同版 Linux、SF1 与完整 make check 由调用方验证。

### 2026-12-04 — W4 P1-F Q6 双冷块边界（未完成）

- Added：为共享预算中的后块前看抢占前块额度增加确定性反例，并检查父账本归还。
- Validation：定向检查和交付补丁见本树 `target/p1f-q6-two-scanner-evidence/`。
- Limitations：尚未证明冷块、coverage、解码和有序 SUM 归并的并存额度及首错；保留现有单扫描分工，未取得双扫描实际读取或重叠证据。完整 make check 和 Linux 冻结验收由调用方执行。

### 2026-12-04 — W4 P1-F 合流候选（验收中）

- Changed：合流有界 JOIN 诊断、CTE 实际消费者及 CPU 事件和 Q6 物理扫描计数，保持各语句独立账本与不完整证据拒收；增加 Q6/Q9/Q15 离线归约和可回放原始文件引用。
- Fixed：Q6 冷态归约要求语句热读字节和热交付行数均明确为零，单列 legacy 含聚合的热段 CPU。Q15 归约核对实际消费者实例、共享代次与阶段 CPU，分别保留请求声明和 memo 生产归属。
- Validation：隔离合成数据的 F1/F2/F3 组合、Q9、batch-plane 和 Python 检查见本树 `target/p1f-integration-evidence`；完整宿主及 Linux 验收由调用方执行。
- Limitations：双冷块扫描、Q9 真实 allocator、Q15 重试账本和冻结 SF1 尚无证据；诊断表不放行 P1。Q9/Q15 采集入口尚未在 Linux 真实服务验收，不能据已有合成样本声明完整门禁通过。

### 2026-12-04 — W4 P1 F3 消费分账中间片（未完成）

- Added：legacy 实际执行入口按语句分配消费实例，分别记录 tee/replay 的可变长度交付载荷与包含区间线程 CPU；typed 实际游标记录实例、固定宽逻辑槽和包含区间 CPU，另分列 scan/group、append 调用与封存状态切换的线程 CPU。
- Validation：隔离合成 SQL、定向回归和退出状态见本轮证据目录。
- Limitations：载荷交付长度不等于实际消费读字节，typed 实读字节仍为 unavailable；legacy CPU 包含生产及下游，不能相加为独占消费 CPU。并行重试、完整 F3 和 P1 验收仍待续接。

### 2026-12-04 — W4 P1 F3 source scan 中间片（未完成）

- Added：CTE 独立诊断可将受支持 Q15 路径的实际 legacy 冷批/热行及 typed morsel 流读取关联至语句内 producer 和物理扫描 ID；记录入口、终态、交付行数口径及提前停止。
- Validation：隔离冷数据合成 SQL 与定向测试、退出状态和原始事件见本轮证据；完整合流检查未执行。
- Limitations：并行聚合重试和其他读取入口尚未完整覆盖；线程 CPU、消费实例及真实字节分账尚未完成。此中间片不构成 F3 或 P1 通过。

### 2026-12-04 — W4 P1 F3 后续（未完成）

- Fixed：Typed CTE 执行跟踪的 query ID 在有界输出队列准入后构造；诊断关闭或队列拒收时不构造。
- Validation：定向回归及退出状态见本轮证据目录。
- Limitations：物理扫描关联、线程 CPU 与实际消费者分账尚未实现，不能据此声明 F3 本阶段完成。

### 2026-12-04 — W4 P1 诊断传输争用修复（验收中）

- Fixed：共享诊断队列不再因互斥锁争用或有限次预留重试丢帧；单写线程按 FIFO 分配语句序号，格式化、排队和正在写入共享 512 个许可，容量、格式与写端拒绝分别计数。
- Validation：多生产者完整帧、容量及关闭竞态和 F1/F2/F3 窄测记录于本轮证据；终态拒绝和写失败仍使整条语句证据不可用。
- Limitations：同版 Linux Q6/Q9、真实断管及与其他树的最终合流由调用方验收；不以本地窄测声明完整门禁通过。

### 2026-12-04 — W4 P1-F2 有界 JOIN 诊断合流（验收中）

- Changed：JOIN 事件及生命周期共用 F1 有界异步队列，独立语句账本、终态、序号和 CRC；分区帧字节从 invocation 数组迁至实际分区事件。
- Validation：合成数据 F2 定向 23/23（含原 19 项、64 分区末批、超长失效、并发账本及失效样本重采集），F1 3/3、F3 14/14、F1/F3 故障及初始化夹具 2/2；严格 workspace Clippy、fmt 与 inventory 见本轮交接日志。
- Limitations：Linux EPIPE、冻结 Q9 和完整 make check 留待最终合流验证；测试采集器仅在终态明确失效时丢弃完整样本并最多重采集两次，证据不完整时不得使用局部事件证明完整。

### 2026-12-04 — W4 P1 F1/F3 独立复审修复

- Fixed：Q9 执行跟踪的四个出口共用有界异步传输；独立开启 CTE 时在语句入口初始化输出，CPU 许可内只读取已发布状态。队列槽在格式化前预留，满队列及已失败的 writer 拒收并计丢弃；F1 纯输出字段与 CTE 字段在准入后构造。
- Changed：独立执行跟踪按 SQL 标识输出可校验的传输终态，采集方须拒收丢弃、断序、损坏或终态缺失的轨迹。
- Validation：隔离合成 Q9、首次并发 Typed CTE、原 F1/F3 定向测试及静态检查，命令与退出状态见本次证据。
- Limitations：macOS 管道拒绝发生在描述符准入；Linux EPIPE/wire、冻结负载和 P1 全量合流验收仍待后续。

### 2026-12-04 — W4 P1 F1/F3 合流（验收中）

- Changed：CTE 和执行跟踪接入扫描诊断的独立有界输出线程，按语句输出传输序号、CRC、丢弃与终态；写线程初始化或写入失败后停止接收并清空队列。
- Validation：本阶段使用隔离合成 Rust 场景验证，具体版本、命令、退出状态和限制见本次交付证据。
- Limitations：物理扫描关联、线程 CPU、消费运行实例、F2 接入与 P1 合流验收待后续完成；未声明性能收益或完整兼容。

### 2026-12-04 — W4 P1-F3 独立复审修复

- Fixed：CTE 诊断及执行跟踪忽略输出 I/O 错误；存储视图重解析期间隔离外层 SQL 坐标；Typed 终态由实际返回结果分类并保留已封存及已消费计数。
- Validation：使用临时合成数据验证真实失败的诊断 sink、坐标碰撞及权限首错、取消与原生 I/O 首错竞争；命令、版本和原始事件见任务证据。
- Limitations：物理扫描与 CPU 归因仍待 F1，消费运行实例仍待 F2；完整检查和 Linux 冻结实测由调用方执行。

### 2026-12-04 — W4 P1-F3 诊断续接

- Added：Typed spool 在实际追加和槽扩容重叠时记录已拥有批次和向量槽的容量高水位；执行终态分列取消、资源耗尽、错误及预算使用。legacy tee 超过记录容量时保留已完成前缀计数，不保留行 owner。
- Validation：合成 SQL 对照计数开关两态的路由、结果、取消和预算归还；覆盖 4,100 组 Typed 消费、记录容量拒绝、驱逐后重新执行、角色重写与历史读鉴权。具体退出状态和原始事件见任务证据。
- Limitations：容量峰值覆盖追加及槽扩容边界的向量容量，不含批次构造中间态和分配器元数据。物理扫描 ID 与 CPU 仍待 F1 合流；Linux 冻结数据、完整门禁及独立审查由调用方执行。

### 2026-12-04 — W4 P1-F3 CTE 诊断（待集成）

- Added：`MORS_CTE_TELEMETRY=1` 独立记录受支持只读 CTE 的原始声明和引用、实际派生执行与 memo 安装/回放/驱逐；Typed 路径记录输入游标、共享 spool 及 MAX/JOIN 消费。诊断不另持有数据 owner。
- Validation：合成 SQL 和窄 `--lib` 测试覆盖声明身份、同体异声明复用、准备与实际执行、空结果、主动驱逐、Typed 两游标及预算归还；版本、命令和退出状态见交付证据。
- Limitations：角色重写、历史读、嵌套 JOIN 等无法建立原始引用映射的路径尚无完整诊断；legacy 底层物理扫描关联、Typed 物理扫描 ID 和线程 CPU 尚未取得。物化返回后的实际消费不推算。F1/F2 合流、完整检查与 Linux 冻结 SF1 由调用方执行。

### 2026-12-04 — W4 P1-F Q6 扫描计量

- Added：按实际读取记录 typed 重读编码字节、无可见行块、零选中批和块、非空投影；legacy 按 worker 记录成功消费的非空批。冷态零热探测 CPU 与融合乘积/SUM 分开归属。
- Changed：记录现有事件的编码分母、来源、缓存交付及互斥 CPU 归约方式，混合热扫描不可分时保持 NA。诊断仍为默认关闭的有界输出，不改变 SQL、路由或预算。
- Validation：临时合成冷库、定向回归及退出状态见本轮 `target/q6-accounting-delivery/`。
- Limitations：正式 SF1、两 worker 的实际分工、性能和最终合流门禁仍待调用方验证；纯等待、混合冷热纯扫描 CPU 与不完整 I/O 字节未闭合。

### 2026-12-04 — W4 P1-F1 扫描诊断（实施中）

- Added：独立开关 `MORS_SCAN_DIAGNOSTIC=1` 为旧并行聚合和 typed 单表 SUM 输出带语句标识的扫描、解码与工作线程诊断；默认关闭。
- Changed：严格冷态资格依据实际热 payload、交付、回退、额外扫描及完整语句终态判断；旧热候选和交付的重复读取分账。热行交织归约或逐行消费时只报 inclusive CPU，纯扫描 CPU 和热 ns/B 为 NA。
- Fixed：诊断输出改为有界异步队列，记录丢失与写失败不会阻塞 SQL 清退或替换原错误；完整 payload 在校验或预算失败前计入物理读取，消费量单列。格式、终态及拒收规则见 `docs/scan-diagnostic.md`。
- Fixed：诊断写线程局部屏蔽 SIGPIPE，初始化失败拒收证据；macOS 仅向持有的常规文件描述符输出，管道等不安全类型拒收证据。已准入的并行 COUNT 和分组 COUNT 登记扫描路由，防止同语句冷态误收。
- Validation：合成 SQL 定向验证及命令结果见本轮证据目录。
- Limitations：macOS 管道、终端和 socket 不提供扫描诊断；Linux 真实 wire 待验。混合冷热纯扫描 CPU、纯等待、未完成 I/O 字节与完整退费事件未覆盖；冻结 Q6、正式性能对照、完整门禁和独立复审由调用方执行。

### 2026-12-04 — W4 P1-F2 JOIN 诊断（待集成验收）

- Fixed：行外排跨分区末批记录实际输出阶段；聚合载体重试与过滤主键重入同时发生时，分开保留载体归属及主键委派，交付子调用继承载体标记。
- Validation：真实合成 SQL 覆盖末批和聚合重试叠加主键重入；末批停止与错误以回调夹具验证，实际 SQL 注入边界见本轮证据。
- Fixed：外排输出与读帧失败按实际阶段和已知偏移归属；补顶层分组批转行重试边及聚合输出终态，修正非等值和直接整数批匹配产出计数。
- Validation：合成 SQL、定向错误和停止夹具及各项门禁见本轮证据；真实 SQL 的外排故障注入与独立复审范围另列。
- Fixed：两态保留同一外排写入调用；区分完整帧与失败时未知字节，按真实终态记录分区和 I/O 故障、重试归属及 JOIN 缓冲和下游交付边界。
- Limitations：JOIN 事件目前仍同步写 stderr，背压可阻塞执行；须在 F1 合流后使用有界非阻塞投递并独立复验，当前不得放行。
- Changed：增加 hash 生命周期的单调时钟、线程及分区关联；typed 扩容峰值只在成功获得新容量后记录，并与共享预算峰值分列。legacy 另记部分构建、保留行表示及 spill 应用帧的完成、短 I/O、解码和交付边界。
- Validation：追加合成数据的短 I/O、校验失败、预算反例和既有真实 SQL 定向回归；本轮详细结果、退出码和限制见交付证据。
- Limitations：外部分配生命周期尚未实测，legacy 桶实配、重叠峰值及操作系统物理 I/O 仍未知；Linux 集成和冻结 Q9 验收待调用方执行。

- Added：新增默认关闭的 `MORS_JOIN_EVENTS=1`，关联既有语句 ID，记录实际 legacy 节点、构建阶段和 typed grouped JOIN 的可观察计数与容量；保留既有 `MORS_JOIN_DIAG` 格式。
- Validation：合成 SQL 与定向门禁的版本、日志和退出状态见本轮证据；完整检查和冻结 Linux Q9 由调用方在最终集成版执行。
- Limitations：旧 `HashMap` 桶实配与扩容重叠峰值没有公开观测口径，不能以预算代理替代；节点、重试、外排、终态及边界用例的覆盖以本轮证据为准，尚未声称表 2 完成。

### 2026-12-04 — W4 P1-E Q21 相关谓词语义

- Added：测试域中的 Typed 候选探测按同一行计算相关键、供应商和迟交残余；独立负谓词各自读取原候选集，复用定长比较、三值逻辑、预算和取消检查。
- Validation：临时合成数据对照 legacy SQL 的逐外行真值和最终多重集，覆盖重复、NULL、别名遮蔽、分离残余、两个构建及预算和取消；原样上游 Q21 与定向门禁结果见本轮证据。
- Limitations：Typed 探测只存在于测试域，未接入 SQL 路由；Q21 整题仍沿既有执行路径。Linux SF1 与独立验收由调用方执行，不作性能或兼容性扩展声明。

### 2026-12-04 — W4 P1-D2 Q15 共享物化候选

- Added：已鉴权的窄形态 SELECT 可按同一个 CTE 声明构建带 schema 的类型化 spool，封存后由 MAX 和 supplier 等值连接使用独立游标；分组、扫描、输出和批次按查询预算计费，取消或错误不发布半成品。
- Changed：`auto` 和 `vector` 在同一视图绑定受支持的整数分组、DECIMAL 金额、日期过滤和有序投影；默认 `legacy` 与不准入的既有路径保持原策略。诊断日志按 query ID 记录实际构建、扫描、封存、消费、时间和退款。
- Fixed：Q15 路由只接受可直接绑定到供应商键的排序，以及无别名的直接列投影。真实 SQL 回归覆盖显式和隐式投影别名与排序列重名。
- Validation：合成 SQL 的三模式结果与元数据对照、生命周期、授权和事务测试及门禁见本轮证据。
- Limitations：仅支持已枚举的 Q15 算子和类型形态；持久视图、订阅、临时表、历史读及私有写沿用原路径。独立复审、宿主全量和 Linux 冻结 Q15 由调用方执行。

### 2026-12-04 — W4 P1-D1 独立 R2 修复

- Fixed：只有启用 CTE 身份捕获时才复制用于保留的声明并收集参数标记树。普通编译仍校验占位符的原顺序和数量。
- Validation：定向 CTE 参数、身份、授权和 PREPARE 回归，另跑同版本完整检查。

### 2026-12-03 — W4 P1-D1 独立 R1 修复

- Fixed：保留的原始 CTE 引用树不再归一化 DUAL，引用序号对应原始节点；展开的绑定输入继续执行既有 DUAL 规则。
- Changed：默认 legacy 沿用普通编译和逐声明授权检查；其他模式对相同输入复用同一视图的检查 schema，仅在绑定参数改变输入形态时尝试复查。
- Validation：合成 DUAL、绑定次数、非整数参数和 schema，以及权限、PREPARE、定向门禁结果见本轮证据。
- Limitations：不新增执行路由或 spool；完整 `make check` 与独立复审由调用方执行。

### 2026-12-03 — W4 P1-D1 CTE 声明身份

- Added：普通只读 SELECT 在既有 CTE 展开时保留声明序号和原始引用身份；同一声明的引用共享身份，不同声明与限定物理表各自区分。
- Changed：沿用原参数顺序校验的占位符位置，在原读视图、全部声明授权检查之后，按声明身份保留可安全复查的实际参数绑定输入及其检查结果；其他形式沿用旧路径。
- Validation：合成数据的 `w4_p1d1_` 及 `select_cte` 回归、严格 Clippy、格式与代码清单的命令和退出状态见本轮证据。
- Limitations：仅保留内部规划信息，不构建 spool、不新增执行路由；递归及嵌套 WITH、历史查询、角色重写、视图、CTE UPDATE 和 PREPARE 保持原规则。共享执行、完整门禁与独立复审留待后续切片和调用方。

### 2026-12-03 — W4 P1-C3 独立 R1 修复

- Fixed：准备元数据时保留连接规范化并跳过执行用采样；实际执行和 EXPLAIN 保留原策略。
- Changed：小订单采用同视图、同账本的有界反向 J4，按冷热可见事实行和两级匹配放大证明 SUM 前缀安全；其他情况保留原窄明细构建。
- Fixed：缩小 JOIN 构建记录和桶索引，宽 payload 优先扩容，新旧缓冲共存的峰值仍计入同一账本。
- Validation：隔离合成 SQL、定向回归和门禁退出状态见本轮证据。
- Limitations：本阶段在查询账本内完成 JOIN，暂不支持 JOIN spill。

### 2026-12-03 — W4 P1-C3 六表向量化 JOIN

- Added：普通列存 SELECT 可使用类型化 Q9 计划。沿用同一读视图上的绑定、逐叶授权和结果元数据，依次执行五个内连接、精确定点金额、分组和排序。
- Added：语句级账本高水位以及可关联查询 ID 的逐叶扫描、JOIN 基数、构建内存和终态日志。
- Changed：单表及六表候选共用进程 128 MiB 账本。六表计划在同一个 64 MiB 查询预算内读取、连接、物化和分组，执行失败直接返回原错误。
- Validation：同版合成 SQL 双路、宿主全量与冻结 Linux SF1 验收状态见本轮接续记录。
- Limitations：六表准入限固定 Q9 表达式与有符号整数等值图，要求实际 DECIMAL(15,2) 声明及末端连接键唯一。暂未接入 JOIN spill。父账本高水位统计进程生命周期。

### 2026-12-03 — W4 P1-C2 测试构建局部算子

- Added：与旧 LIKE 共用模式解析的固定子串匹配，选区内 DATE YEAR 与精确 DECIMAL 减法、乘法；小结果的文本/年分组、有序 SUM 和完整结果稳定排序。
- Changed：局部状态、扩容、临时空间及输出租约按查询预算计费；错误和取消阻止交付未完成结果。
- Fixed：分组与排序的文本结果按旧缓冲和新缓冲共存的峰值预留，sink 继续执行时重新检查取消。
- Fixed：批表达式在求值与物化时检查取消，固定 LIKE 到首个非 NULL 输入才预留并解码子串。
- Validation：隔离合成数据的定向测试、回归与门禁状态见本轮报告。
- Limitations：仅测试构建使用，不接 SQL 路由；仅支持固定 LIKE 和 Q9 局部类型，小结果不支持 spill，Q9 全计划由后续切片接入。

### 2026-12-03 — W4 P1-C1 定长 JOIN 原语

- Added：合成 `DataChunk` 上的整数单键和复合键内连接构建及探测，按绑定比较域统一编码，拒绝 NULL 匹配，校验完整键并保留重复行；下游载荷支持 NULL、整数、定点小数、日期天数和 UTF-8 文本。
- Changed：临时哈希使用锁定的查询级 `ahash` 种子；构建缓存使用同一查询预算，记录编码字节、保留行、分配容量及扩容峰值，限制碰撞和倾斜链。构建完成后才允许探测，构建和探测在空选区完成时也检查取消。
- Validation：隔离合成数据、定向回归和工具退出状态见本轮交付记录。
- Limitations：算子尚未接入用户 SQL；不支持小数键、其他载荷或溢写，预算和链上限耗尽直接报错，不改变持久格式及对外兼容声明。

### 2026-12-03 — W4 P1-B3 独立 R3 修复

- Fixed：协作对象读的失败清理不等待缓存锁；已收到的 worker 错误在取消检查后直接返回；列存借值迭代使用原生前缀边界。
- Validation：隔离合成数据的受控红绿测试、定向回归和退出码见本轮报告。
- Limitations：完整门禁、同版 Linux Q6、RESTORE 强杀和独立 R4 由调用方执行。

### 2026-12-03 — W4 P1-B3 独立 R2 修复

- Fixed：对象缓存锁在重取 CPU 许可前释放；取消不再进入文件错误清理。Rocks 原生读取期间让出许可，借值检查及复制持许可，读取失败保留原错误并避免无谓等待。
- Changed：B3 每语句预算仍为 64 MiB，同时纳入进程共享的 128 MiB 候选查询账本；旧执行路径的独立预算不变。
- Validation：并发合成 SQL、缓存竞争、在途 worker、预算退款及定向检查的结果和退出码见本轮报告。
- Limitations：完整门禁、同版 Linux Q6、RESTORE 强杀和独立 R3 由调用方执行。

### 2026-12-03 — W4 P1-B3 独立 R1 修复（定向验证）

- Fixed：未引用的 `@` 变量不再绑定为同名列；复合主键前缀查找保留旧路由，严格模式拒绝。
- Fixed：legacy 定长比较溢出时恢复整次并行尝试回退，B3 保留精确比较；批次通道断开时优先返回已发生的取消。
- Changed：扫描初始化元数据、块目录、覆盖、热行和冷列的同步读取期间协调者让出 CPU 许可，计算前恢复；保留同一读视图、预算和底层错误。
- Validation：真实 SQL、受控并发、存储和静态检查的实际结果及版本见本轮交付记录。
- Limitations：完整门禁、同版 SF1 Q6、RESTORE 强杀和独立复审由调用方执行。

### 2026-12-03 — W4 P1-B3 单表执行路由

- Added：普通列存单表的受限 DECIMAL 乘积 SUM 可使用类型化冷热 morsel、批过滤、晚投影和有序聚合。可证明投影不会溢出时，扫描协调者与一个局部聚合 worker 共享进程 CPU 许可，通过一个有界批槽传递同视图的数据。
- Added：启动配置 `MORS_EXEC_ENGINE=legacy|auto|vector`，默认 legacy。诊断开关 `MORS_EXEC_ROUTE_TRACE=1` 记录路由和实际扫描计数。
- Validation：定向 SQL 用例比较冷热输入、元数据、NULL、首错、权限、隔离级别和并行清退。
- Limitations：显式 RC 工作区、锁定读和特殊关系沿用现有执行器。SF1 Q6 与合流门禁以本轮验收记录为准。

### 2026-12-03 — W4 P1-B2 合并失败状态

- Fixed：DECIMAL SUM 重放首错时使用独立、已计费的累加状态。合并失败后保留此前成功累加的结果。
- Validation：跨批溢出回归验证完整错误及失败后的累加结果。

### 2026-12-03 — W4 P1-B2 R1 修复

- Fixed：局部 DECIMAL SUM 极值检查失败时借用原向量与选区按序回放，保留标量首个溢出的完整诊断；定点数展开前按实际格式化长度限制输入，超长常量避免反复解析。
- Validation：定向红绿回归和资源账本检查见本轮交付报告。
- Limitations：仍仅用于测试构建；SQL 路由与跨段表达式错误顺序仍须后续接线验证。

### 2026-12-03 — W4 P1-B2 定长表达式原型

- Added：测试构建内的定长 DECIMAL 乘法、日期和小数比较、AND 谓词及受限有序 DECIMAL 前缀合并，复用标量精确算术与同一内存账本。
- Validation：合成数据和门禁的实际结果、版本及限制见本轮交付报告。
- Limitations：尚未接入 SQL 或调度；并行局部状态仅适用于绑定时已证明不会独立报错、标度不会丢精度的输入，按原序合并；完整路由和错误次序仍待 B3 验证，不提升外部兼容性声明。

### 2026-12-03 — W4 P1-B2 有序 DECIMAL SUM

- Added：测试构建内按物理选区顺序执行精确 DECIMAL SUM，复用标量受检累计与资源账本。
- Validation：定向合成数据、批聚合回归和格式检查，详见本轮报告。
- Limitations：仅测试构建；非空局部状态不支持合并，表达式及 SQL 路由待后续实现，未改变对外契约。

### 2026-12-03 — W4 P1-B1 发布目录错误修复

- Fixed：typed 扫描在借读或计费发布订阅记录前打开两张目录表，与普通 SQL 使用相同的类型标记校验顺序。
- Validation：隔离数据覆盖普通表和低预算订阅表读取损坏发布目录时统一返回 1105，保留记录大小及预算边界回归。
- Limitations：typed 扫描仍仅在测试构建中，未改变持久格式。

### 2026-12-03 — W4 P1-B1 R5 修复

- Fixed：Rocks 只读快照借用并校验表类型标记；发布订阅记录先检查大小再计费；普通 SQL 恢复全目录错误检查，typed 扫描使用精确租户点读。
- Fixed：批列槽由持有该 Vec 的批对象独立计费，缓冲先于凭据释放；共享列租约、选择与失败展开保持各自所有权。
- Validation：合成红绿回归及 P1-A、P1-B1、批、codec、快照和发布订阅窄测，命令和结果见本轮证据。
- Limitations：typed 扫描仍仅在测试构建中；未改变持久格式或提升兼容声明，完整 `make check` 由调用方执行。

### 2026-12-03 — W4 P1-B1 R4 修复

- Fixed：扫描预检按同一快照精确查找数据库并在解码发布订阅记录前预留共享预算，复用原授权与表边界；冷 morsel 领取字节时在锁内重查取消，失败时先释放计费缓冲再退还预算。
- Validation：合成大发布记录、坏记录、同 morsel 并发取消及预算退费，具体命令和结果见本轮证据。
- Limitations：typed 扫描仅在测试构建中，未接生产路由；不改变存储格式或提升兼容声明。完整 `make check` 由调用方执行。

### 2026-12-03 — W4 P1-B1 R3 修复

- Fixed：SQL 和列目录、热行以同快照有界正向迭代借用记录，在解码前预留预算；冷块可见性和所用列的首次字节在同一临界区领取。
- Validation：同快照读、内存表与 SST、预算失败退款和并发归属及定向回归见本轮证据。
- Limitations：仅测试构建原语；RocksDB 自有缓存和 memtable 不属于语句预算，未改变存储格式或生产路由；按要求未运行完整 `make check`。

### 2026-12-03 — W4 P1-B1 R2 修复

- Fixed：SQL schema 借用快照记录并在解码前按共享预算预留，凭据随 schema 释放；冷 JSON 以 serde 逐值校验，不构建值树；冷输入缓冲与凭据共同持有且先释放缓冲。空选择保留 morsel 行域和选择且不读投影对象。
- Changed：`DecodedChunk` 携带实际读取及解码字节；冷块可见性和热行读取归属首次成功交付的 chunk，冷列解码归属首次成功使用该列的 chunk，缓存命中不重复计费；原累计计数语义不变。
- Validation：W4 P1-B1、P1-A、codec、batch_plane、严格 Clippy、fmt、inventory 和 diff 检查结果见本轮证据。
- Limitations：仅测试构建原语，未接生产 SQL 路由，不改变持久格式或兼容声明；本轮按要求不运行完整 `make check`。

### 2026-12-03 — W4 P1-B1 复审修复（未完成）

- Fixed：冷块按窗口供给并复用列解码；空选择跳过投影读取，稀疏选择保持原行域；宽 DECIMAL 走现有精确解码。目录元数据和 coverage 在物化前预留预算；热行在冷端完成后借用快照逐行读取，解码前预留；批输出、选择及读取缓冲按共享预算计费。
- Changed：扫描行按 morsel 交付计一次；成功读取的冷热编码字节及成功解码的值字节分别计数，缓存命中和读取失败不计物理读取；重复冷列读取的计数结构纳入预算。
- Validation：W4 定向单元及旧 SQL 夹具、严格 Clippy、格式和 inventory；覆盖冷热切换、窗口内列复用、旧 MLAY、旧 DATE、取消和共享预算退费。具体结果见本轮验收日志。
- Limitations：仅测试构建中的执行原语，热端每行一个 morsel；冷列读取保守预留最大对象目录空间，低预算可能提前拒绝；全局对象缓存单独有界。未接生产 SQL 路由，不改变持久格式，不提升兼容声明。完整 `make check` 留给调用方。

### 2026-12-03 — W4 P1-B1 同快照 typed morsel source

- Added：测试构建中新增 `View::with_scan`、`ScanSpec`、`ColumnMask`、`Morsel`（冷块与 typed owned 热行批）、`MorselSelection`（跨 morsel/越界校验）、`DecodedChunk`、`ScanSource` 与 `ScanMetrics`；复用了 `format::decode_fixed_span` 定长列 span 解码与 `Budget` 预留退费，支持同一 morsel 物理行域上的谓词列先读与晚投影。
- Added：`Budget::remaining()` 瞬时额度查询与 `tests/batch_plane.rs` SQL 回归夹具。
- Validation：`w4_p1b1_` 单元测试 8/8、`batch_plane` 定向测试 1/1、内核全目标严格 Clippy、代码盘点、格式和差异检查通过。独立复审及阶段合入前完整 `make check` 待验。
- Limitations：当前位于测试构建，未接入生产 SQL 路由；显式写事务、未提交 staged 写视图、临时表与非列存表按契约返回不支持；不提升性能或兼容声明。

### 2026-12-03 — W4 P1-A 二轮复审修复

- Fixed：索引分配前预留预算并将凭据绑定索引，字典和选择校验预算归属；并发测试先释放并回收线程再断言；修正区间选择描述及 ADR 放行证据。
- Validation：W4 P1-A 定向测试 8/8、batch 测试 17/17，严格 Clippy、代码盘点和 `git diff --check` 通过。
- Limitations：仅测试构建中的执行原语；按要求未运行完整 `make check` 或集成测试，不提升兼容声明。

### 2026-12-03 — W4 P1-A 首轮复审修复

- Fixed：选择索引按新旧并存峰值预留和释放预算，仅 Range 叠 Range 无需分配；已有 Indices 时叠加 Range 仍按新旧并存峰值预留并分配。字典索引与预算预留绑定并校验归属，构造批时校验字典行域，构造常量时校验值类型。
- Validation：W4 P1-A 定向测试 7/7，覆盖预算溢出、并发争抢、选择失败回滚、类型及行域边界；严格 Clippy、代码盘点和 `git diff --check` 通过。
- Limitations：仅测试构建中的执行原语；本轮按要求未运行完整 `make check` 或集成测试，不提升兼容声明。

### 2026-12-03 — W4 P1-A 批与内存原语

- Added：测试构建中的批选择向量、Flat/Const/Dict 列与共享租约、预算预订及释放；保持既有列和 validity 的表示。
- Validation：W4 P1-A 定向测试 4/4、工作区检查、严格 Clippy 和代码盘点通过；`make check` 在 Parquet 测试创建本地 TCP 监听器时受沙箱权限阻断。
- Limitations：本地 TCP 监听受限，完整门禁及 Go 网络验收须在宿主环境复跑；尚未接通 SQL 路由，不提升性能或兼容声明。

### 2026-12-03 — RESTORE 集成复审修复（待验收）

- Fixed：V1/V2 集群恢复在分派前统一检查 sys 租户及现有管理员角色；V2 表恢复检查会话临时表遮蔽；删除账号时在同一事务解除该租户持久列绑定，保留历史根及订阅边界。
- Changed：强杀夹具增加冻结冷对象、完整对象集合及后台 GC 检查、自增和命中恢复值的查询；补充真实协议权限夹具与隔离 SQL 回归。
- Validation：本轮实际命令、退出状态与证据见 `r22-j2-s2b-r1-fix.report.md`；最终候选的全量检查及强杀由调用方执行。
- Limitations：强杀测试 feature 记录重开后正常 SQL 命中的普通索引。真实断电仍未验证。

### 2026-12-03 — RESTORE 服务强杀测试入口

- Added：默认关闭的 `restore-crash-test` native feature 提供四个 RESTORE 确定性阻塞点；`make restore-wire-crash` 使用隔离目录和 loopback 端口运行四级恢复强杀矩阵，普通 `make check` 编译该 feature 但不注入。
- Fixed：测试子进程使用服务入口所需的显式事务隔离级别，启动失败随即显示诊断；租户连接保留带冒号的完整用户名。
- Validation：用中间集成版 native 内核实际通过四级 RESTORE 的 16 个服务强杀组合，重开检查当前数据、索引和历史数据，并重复恢复。最终候选仍需重跑。
- Limitations：强杀测试使用隔离合成数据，需显式构建测试 feature；不覆盖硬件断电。

### 2026-12-03 — V2 RESTORE 原生事务写集预算（验收中）

- Added：V2 RESTORE 启用单个 native 事务 256 MiB 序列化写集上限，涵盖既有写入、后续物理键值及提交阶段；预算拒绝返回资源错误。语句回滚及已有原生保存点回滚恢复限额启用状态。
- Validation：隔离合成数据的定向验证和实际退出状态见本轮 native write budget 报告。
- Limitations：上限不是 RSS 上限；2C4G TPCH、真实 SQL 服务强杀及完整持久性未在本轮验收。自治 ID 和序列预留仍允许空洞。

### 2026-12-03 — 恢复后的列对象回收（实施中）

- Fixed：删除列存表或数据库时，同事务将旧表头推进到空代次，保留命名快照及其他持久根引用的历史代次，使最后一个历史根释放后可回收被替换的对象。
- Validation：新增隔离 SQL 两次 RESTORE、历史读、实际 GC、对象存在性及重开回归；测试结果以本轮接续报告为准。修复前表级场景复现释放快照后旧对象未回收。
- Limitations：此前已解除 SQL 绑定的旧列目录不迁移，仍保守保留；RESTORE 全部 native 写集总预算与相应失败原子性验收尚未完成。

### 2026-12-03 — V2 跨范围恢复实施中

- Fixed：旧 V1 账号和集群恢复在目标预检与删除期间通过既有所有者取得列访问许可，支持行布局创建快照后出现列目标的情况；不转换旧快照。
- Validation：本次旧 V1 夹具先复现 1235，修复后账号及集群 SQL 回归通过；账号覆盖回滚与重开，关系测试 32/32。总写集限制仍未实现。
- Changed：扩展列恢复发布以持有多个目标的暂存对象，并在同一事务执行库、账号及集群范围的预检和替换；累计列块、对象字节、块元数据以及部分行和索引写集预算。列布局实例的空账号、空集群范围也创建 V2 快照；已有 V1 沿旧路径。纯行存使用原生事务，不引入列布局标记。
- Validation：隔离关系 SQL 30/30、恢复故障注入 4/4、格式 2/2、私有暂存 5/5 和多代次检查 1/1 通过；具体版本和日志见本轮交接记录。
- Limitations：跨范围恢复尚未完成验收，目录及授权清理等写集预算仍需补齐；特殊索引、视图和外键等依赖保守拒绝，服务强杀及完整持久性未验收。

### 2026-12-03 — V2 列存表级恢复

- Added：表级 V2 RESTORE 校验冻结列根，以新身份重建列块、索引和精确自增；旧物理根保留给历史读。缺失目标库时记录原库及新库身份，支持重复恢复并拒绝同名重建。SQL 目录、列目录和事务结果由同一次发布提交，空表也使用发布路径。
- Changed：恢复暂存对象持有至提交终局；确定拒绝清理，Unknown 保留对象并在释放 writer 前停止实例。显式事务中的列恢复拒绝。
- Validation：隔离 SQL、索引路径和故障注入验证以本轮交接记录及对应退出码为准。
- Limitations：恢复身份记录暂不回收；库、账号、集群级 V2 恢复及真实 SQL 服务强杀尚未验收；完整 `make check` 由调用方执行，不宣称完整持久性或 MO 兼容。

### 2026-12-03 — V2 行存表恢复增量

- Added：V2 数据库快照的行存冻结副本可在原身份数据库中通过表级 SQL 恢复；在原生事务中替换目标、复制行与索引并以冻结值初始化自增。记录恢复产生的表身份以区分重复恢复与同名重建。
- Validation：隔离临时库 SQL 测试覆盖回滚、重复恢复、唯一索引、自增、兄弟表历史、重开及列源拒绝；结果见本轮交接记录。
- Limitations：列存恢复及库、账号、集群级 V2 恢复未接通；有用户视图或订阅的租户保守拒绝。身份记录暂不回收，跨表预算、故障注入和 SQL 服务强杀未验收；本增量不宣称持久性或完整兼容。

### 2026-12-03 — V2 RESTORE 实施设计

- Changed：在 ADR 0180 记录四级 V2 RESTORE 的预检、原子发布、对象租约、事务与 `default` 库边界；新增多表代次校验及借用事务的冷块暂存原语，历史行绑定复用同一冻结根路由。
- Changed：从现有表和库 DROP 所有者提取无写入的预检，以便恢复替换复用原有系统库、发布、PITR 和外键检查。
- Validation：定向测试覆盖 V1 默认库保护、多表代次冲突、同一事务暂存两表、有主键和无主键重复行、确定拒绝时的对象清理及 Unknown 后重开。完整实施与验收尚未完成。
- Limitations：列暂存原语尚未连接 SQL V2 RESTORE；不提升列存持久性或完整兼容性声明。

### 2026-12-03 — 历史结果保存 R3 修复

- Fixed：保存选择在历史来源采集或成功结果保存时按需计算并复用，避免在取消、SQL 长度检查及禁用保存之前分词；SQL EXECUTE 继续采用外层语句的保存规则。
- Validation：取消与大小边界的判定调用计数、历史结果 SQL、故障重开、角色规则和静态检查见本轮交付记录；完整门禁由调用方执行。
- Limitations：已有结果与对象身份不迁移；未增加 MO 兼容或持久化声明。

### 2026-12-03 — 历史结果保存 R2 修复

- Fixed：历史 SELECT 经 SQL PREPARE/EXECUTE 时按外层语句统一选择来源采集和结果保存，未标记的预备查询可按既有 EXECUTE 规则保存并复核授权。
- Validation：真实 SQL 红绿回归、保存结果及故障重开测试、角色规则和静态检查见本轮交付记录；完整门禁由调用方执行。
- Limitations：直接未标记 SELECT 仍不保存；既有记录和历史对象身份不迁移。

### 2026-12-03 — 历史查询保存结果复审修复

- Fixed：保存 PREPARE/EXECUTE 历史查询的实时来源时记录执行绑定的库；CTE 来源采集与预校验使用同一份角色重写结果；零行 EXECUTE SELECT 遵循空结果路径语义。
- Validation：三条 SQL 回归、保存结果及故障重开测试、角色规则测试和静态检查的结果见本轮交付记录；完整门禁由调用方执行。
- Limitations：既有保存记录不迁移，历史对象身份继续按原记录复核；本轮未验证真实断电或满盘。

### 2026-12-03 — 历史查询保存结果

- Added：V2 历史查询保存物化结果时冻结执行期来源身份，读取时复核原对象授权并保留实时来源与结果依赖。
- Changed：在 ADR 0163 和 0180 中记录冻结来源与重新授权约束，兼容矩阵记录 MO 差异。
- Validation：测试结果见本轮窄测日志；完整门禁由调用方负责。
- Limitations：V1 历史来源、混合视图或临时表以及无法证明完整来源的形状拒绝保存；未作官方全量兼容声明。

### 2026-12-03 — 历史宽热键读取预算

- Fixed：当前位置及前像解码前预留 JSON 字节向量扩容峰值，及时释放位置编码并按实际热键容量计费；Rocks 物理热键在构造前纳入历史读取预算。
- Validation：合成宽主键覆盖真实当前位置、封块前像及分配前预算失败，并复验历史 SQL、冻结差量和取消；具体命令与结果见任务记录。
- Limitations：保留既有扫描预算与旧格式；完整 `make check`、Linux 和官方 TPCH 由调用方验收，RESTORE 与历史结果保存不在本次范围。

### 2026-12-03 — 历史热行预算边界复核

- Fixed：历史热行向量在扩容前预留新旧缓冲峰值并按实际容量计费；按行 ID 有序且唯一的历史输入直接遍历，避免同时构造重复的 BTreeMap。当前位置和前像读取在复制键及值前预留活跃键缓冲与解码空间，拒绝超长键，前像临时成本不跨记录累计。
- Validation：覆盖向量首次分配和扩容的预算边界、当前位置与前像复制边界，以及 6005 行历史 SQL、冷热与私有差量和取消回归；命令及结果见本次任务记录。
- Limitations：未运行完整 `make check`、Linux 或官方 TPCH 验收；RESTORE 和历史结果保存仍属于后续切片。

### 2026-12-03 — 历史热行扫描预算

- Fixed：历史热行解码和位置前像的临时峰值不再随行数重复累计；保留行、容器容量及后续行索引仍计入扫描预算，单行解码上界和身份检查保持生效。
- Validation：正常 SQL 下 6005 条合成热行创建快照、删表后计数的红绿测试，以及历史位置、取消、预算和事务私有行回归；具体结果见任务记录。
- Limitations：不扩大扫描预算，不声明官方 TPCH、完整兼容性或持久性验收通过；RESTORE 和历史结果保存仍待后续切片。

### 2026-12-03 — 列存命名快照目录与历史 SQL

- Added：列存命名快照支持表、库、账号和集群范围的创建、查看、历史查询及删除。V2 SQL 成员与列存保留根原子发布。表级和库级快照覆盖同库历史，跨库请求返回 1235。
- Changed：SELECT 按关系位置绑定冻结 schema 和行，按原库表身份重查当前权限。查询可混用多个 V2 快照与实时表，同事务历史读保留 CREATE 时可见的私有写。旧 V1 记录沿用单表历史与行存恢复。
- Fixed：写事务区分已提交和本事务创建的历史根。空列库存入 V2 快照时同时持久化布局标记，纯行存实例保留行布局。V2 快照删除在清理目录和根期间检查取消。
- Validation：验证同库及跨库边界、同事务冻结与回滚、当前权限撤销、同名重建和旧行存读写。故障验证涵盖进程强杀及目录与保留根完整性。
- Limitations：V2 列存及四级 RESTORE 和历史查询结果保存待 Slice 2B。V2 历史源暂不支持全文检索、显式向量索引模式和基于快照建分支。

### 2026-12-03 — 列存历史扫描回调后的取消与停止

- Fixed：冷行跨过滤窗口、冷热批次及宽行回调返回后统一处理停止信号。即使回调要求结束，已触发的取消仍返回 1317。
- Validation：新增单冷块跨两个过滤窗口回归，覆盖完整交付、取消、取消与回调早停同时发生、内部停止四种情况。原实现会在停止后继续交付第 1025 行。
- Limitations：同块合法错槽位的重开校验仍待独立切片。

### 2026-12-03 — 列存历史扫描 R4 终审收口

- Fixed：`scan_rows_impl` 的冷行、热行与冻结私有行全部批次回调（含满批与尾批）后均检查 `cancel` 与 `stop`；`has_older_pin_for_version` 返回 `PositionBeforeNeed` 区分普通保留根与无冻结目录遗留命名根，普通 PITR 根在 `< v88` 写 `0x0c` 时仍升级至 v88，仅遗留命名根豁免。
- Validation：列存定向单测 166/166、严格 Clippy、代码盘点和 `git diff --check`；合入 `main` 前跑宿主机完整 `make check`。
- Limitations：不提升持久性或兼容性声明；同块合法错槽位复核留待后续独立切片。

### 2026-12-03 — 列存历史扫描复审收口

- Fixed：位置解码和冷对象目录缓存未命中分配纳入历史扫描预算；批次回调后检查取消与停止；旧格式前像写入避免逐行全库枚举。
- Validation：列存定向单测、严格 Clippy、代码盘点和 diff 检查见交付记录；未运行完整 `make check` 和集成测试。
- Limitations：不提升持久性或兼容性声明；同块合法错槽位复核不在本次范围。

### 2026-12-03 — 列存历史扫描预算与停止修复

- Fixed：历史扫描对冻结记录、目录引用和热行在解码前预留预算，并将冻结覆盖隐藏列读取计入请求；冷列超预算映射为资源错误。目录校验与热行、私有行输出检查取消及停止信号。
- Fixed：v84–v87 遗留命名根保留旧格式迁移豁免；历史热行短投影与冷行、私有行一致。
- Validation：列存定向测试、严格 Clippy、代码盘点与 diff 检查的具体结果见交付记录；未运行完整 `make check` 或集成测试。
- Limitations：冻结记录采用保守解码预估；旧格式命名根不支持 v88 历史读取，SQL 接线和 RESTORE 不在本切片范围。

### 2026-12-03 — 列存历史位置复审修复

- Fixed：打开时核验命名根选中的位置前像，拒绝不属于冻结目录的块槽位；历史位置查找拒绝截断键，历史热行点读遵循投影。旧命名根存在时允许 seal 和 compact 保守保留迁移前像。
- Changed：历史扫描在各阶段检查取消，计入位置记录、覆盖和保留行的预算，并从冷块解码预算中扣除。
- Validation：列存定向测试、严格 Clippy、代码盘点和 diff 检查，结果见本次交付记录；完整 `make check` 由宿主机执行。
- Limitations：旧格式命名根没有冻结目录，不支持 v88 历史读取；SQL 接线及 RESTORE 仍不在本切片范围。

### 2026-12-03 — 列存历史位置与读取原语

- Added：列位置迁移前像、命名根历史目录读取及冷热行历史扫描和点查原语。
- Validation：列存测试 163/163、严格 Clippy、代码盘点及 diff 检查通过；完整 `make check` 因共享磁盘可用空间快速下降而中止，尚未通过。
- Limitations：SQL 历史读接线属于 Slice 2A-2，列存 RESTORE 属于 Slice 2B；不提升 MO 兼容或持久性声明。保留根释放后前像记录的精细回收仍未实现。

### 2026-12-03 — 列存 GC 四次复审修复

- Fixed：水位推进后允许幂等重试和登记仍受普通根保护的历史；无代次替换时保留表头历史。GC 单遍扫描块目录，在共享块的最后一个目录项处原子裁剪其列，Overlay 耗尽预算后立即停止（含 R5 P2 单行早停收口）。
- Validation：列存 161/161、维护 4/4、严格 Clippy、代码盘点及 `git diff --check`；覆盖普通根、水位推进、已裁历史拒绝、跨代共享块和预算早停；合并 `main` 后全量 `make check` 验收。
- Limitations：单块原子裁剪可超过删除预算；扫描存活键不受删除预算限制。

### 2026-12-03 — 列存 GC 三次复审修复

- Fixed：普通根始终核验历史可用性，并拒绝超过已提交水位的登记；按块限量收集裁剪键，预算耗尽后停止处理后续表。
- Validation：列存与维护测试、严格 Clippy、代码盘点及 `git diff --check`；覆盖释放最后命名根后的历史拒绝、未来水位拒绝与后续 GC、分批早停及块原子性。
- Limitations：单块原子裁剪可超过删除预算；目录按代次排序，逐块收集需要重复扫描目录；完整 `make check` 由宿主机复跑。

### 2026-12-03 — 列存 GC 二次复审修复

- Fixed：阶段二保护所有已提交列目录的对象引用；命名根固定低水位时拒绝无法证明完整的普通历史根；按块原子裁剪子列和目录；所有表校验列键归属。
- Validation：列存测试 157/157、维护测试 4/4、严格 Clippy、代码盘点及 `git diff --check` 均通过；覆盖阶段间连续发布、已裁历史拒绝与完整退休链、分批截断后登记根，以及命名根未知列阻断全库回收。
- Limitations：历史代次缺少完整退休链时保守拒绝；单块原子裁剪可能超过单批删除预算；本轮不运行完整 `make check`，由宿主机复跑。

### 2026-12-03 — 列存 GC 复审修复

- Fixed：两阶段回收同时保护两次标记的对象；命名根约束保留下界并恢复 v88 严格校验；普通根按块及列共同验证归属，未知列在 unlink 前拒绝；冻结行归属检查只迭代键。
- Validation：列存测试 154/154、维护测试 4/4、严格 Clippy 和代码盘点通过；覆盖阶段间解除根和发布、下界与旧读取器校验、跨表及双代快照回收、未知列阻断全库 unlink。
- Limitations：普通根仍保守保护其表的历史；本轮不执行完整 `make check`，由宿主机复跑；未进行真实断电验收。

### 2026-12-03 — 列存命名快照按表可达性 GC

- Changed：按表验证实时目录与命名根冻结清单，裁剪不可达历史目录、块、覆盖和过期保留记录；提交后同步 WAL 并重新验证全库可达对象，再回收未发布租约之外的文件。普通历史下界与精确命名根分开；其他类型根保守保护其表的历史，无法证明归属时拒绝回收。
- Validation：真实列存测试 `storage::column_` 152/152、维护测试 4/4、严格 Clippy、代码盘点与 `git diff --check` 均通过；覆盖跨表及同表双代快照、共享对象、活跃读者、普通保留根、根/清单/摘要/冷对象损坏拒绝及真实后台维护。指定的 `storage::column_engine::` 过滤器不匹配实际模块名，执行成功但筛选出 0 项。
- Limitations：命名根表的热行和可达块覆盖仍保守保留；普通根缺冻结目录时保留其表历史，无法归属的列键会阻止回收。列存命名快照 SQL 历史读、完整热版本裁剪与真实断电验收仍未完成，不提升 MO 兼容声明。

### 2026-12-03 — W3A 切片 2（实例预算、三处发布边界强杀与并发可见性门修复）

- Fixed：修复 `WriteTransaction::commit_locked_with_unknown` 在普通同步提交（`sync=true`）期间关闭全量 `Visibility` 写锁导致并发共享 autocommit 写入者触发 `visibility.try_read()` 返回 `physical visibility gate unavailable` 并误停机的问题；`Visibility` 拆分为 `gate`（仅 `sync=false` 测试屏障/配对提交窗口关闭）与 `reader_gate`（普通 `sync=true` 提交通过 `close_readers()` 关闭以阻断并发 `SELECT` 在 `Unknown` 前后取到未确认快照），并配合 `AtomicBool` 故障位与快照后 `check_open()` 复检，`CommitFailure::Unknown` 先置位故障并在释放 `reader_gate` 前拦截所有等待读者，再调用 `on_unknown()`。
- Changed：事务工作区与逻辑锁接入共享 `InstanceBudget`（数量及字节双层计费），并在 `replay_into` 回放行存键值与列存增量（含解码/克隆/重编码峰值倍数）前统一预留预算且挂接到原生 `WriteTransaction` 生命周期；启动时分页回收 `(0,0,0)` 作用域 SQL 私有片段；补充三处发布边界真实进程强杀回归、多会话实例预算退费回归、读者可见性门单测与 16 线程共享 autocommit + staged 显式事务（逐行校验最终值）+ 并发点查压测回归。
- Validation：待本轮全量 `make check`、R2 独立复审与 Linux arm64 2C4G `mixed_10_100000` 60 并发实测确认。
- Limitations：唯一键候选在 `row_lock_sql.rs` 扫描解码、行克隆及锁键构造阶段早于 `acquire_many()` 预算预留，该路径及列存 spill 片段编码时的超细粒度预留留待后续切片；当前不据此提升完整 MO 事务或持久性兼容声明。

### 2026-12-03 — W3A 切片 1 终审 P2 收口

- Fixed：回放失败路径按 `(permit, tx)` 顺序确保先释放原生事务/Rocks lease 再释放 Engine permit；向量表保留 staged `DELETE` 路径（支持活跃保存点下删除）；已提升行存 RC 事务对 `SAVEPOINT` / `ROLLBACK TO` / `RELEASE SAVEPOINT` 统一返回 `1235`。
- Validation：W3A 切片 1（含两/三节点死锁 `20701`、自增排他、准入失败保留事务、Unknown 停机顺序、undo 裁剪与全套兼容回归）经 R2 独立复审 `0 P0 / 0 P1`，合并 `main` 后全量 `make check` 验收。
- Limitations：实例级双层锁预算、三处发布边界进程强杀及 Linux 2C4G `mixed_10_100000` 验收留待 W3A 切片 2。

### 2026-12-03 — W3A 独立复审修复

- Fixed：自增主键分配采用逻辑排他锁；staged 提交准入或回放失败时保留事务；未知提交先关闭可见性并停止引擎，再释放原生事务和许可。
- Fixed：向量表事务写入回退原生路径；覆盖或释放保存点时回收不可达撤销记录；行存 RC 已提升事务在 SAVEPOINT 入口明确拒绝。
- Validation：W3A 16 项；行锁 29 项、事务隔离 11 项、锁定读 6 项、列存兼容 3 项、向量切片 3 项；列事务 73 项通过（1 项忽略）、工作区计费 2 项；严格 Clippy 通过。
- Limitations：本次未运行完整 make check、Docker 或 JDBC；事务兼容范围仍受既有 W3A 限制。

### 2026-12-03 — W3A 会话接线候选

- Changed：显式 RC 事务接入私有工作区、语句检查点、保存点、排他兼容提升及原生事务发布回放；死锁受害者退出事务，普通 staged 写入和锁定读无需跨语句持有原生许可。
- Validation：`w3a_acceptance` 13 项、列事务 72 项（1 项忽略）、取消 3 项、列兼容 3 项、锁定读 6 项、事务隔离 11 项及严格 Clippy 均通过（退出 0）；覆盖两节点及三节点死锁、受害者事务状态、行存和列存读己、保存点、32 MiB 工作区上限、seal 重定位和提交结果未知后的停机与重开。行锁 27 项通过、2 项断言与新的等待及不同表并发语义冲突（退出 101）。
- Limitations：尚未完成全部指定验证和恢复门禁；实例级预算及三处进程强杀属于后续切片，不能据此声明完整 MO 事务兼容。

### 2026-12-03 — W3A 发布边界施工中

- Changed：普通同步提交进入 native commit 前关闭物理可见性，提交准备拒绝与结果未知采用内部类型区分；独占写者排队期间阻止新共享写者和 ready pair 插队。
- Validation：物理可见性既有定向测试 8 项、提交结果分类 1 项及独占排队 1 项通过。`w3a_acceptance` 7 项通过、2 项死锁失败（退出 101）；行锁、事务隔离、锁定读及列存兼容回归合计 49 项通过，列事务 70 项通过（1 项忽略），取消 3 项通过，严格 Clippy 与 inventory 通过（均退出 0）。故障注入移入提交屏障后，未知结果及 WAL 屏障定向测试各 1 项通过；此前运行的检查仍需针对最终交付版本复验。
- Limitations：staged 会话状态、工作区原子回放及兼容提升尚未接入，不能宣称 W3A 切片 1C 完成。

### 2026-12-03 — W3A 工作区底层切片

- Added：事务私有写集、撤销记录与 32 MiB 工作区预算；Rocks typed-table 可读取行和二级索引的私有覆盖，提供受限写入口。
- Validation：首轮 Rocks 定向测试 67 项、行锁回归 29 项通过；随后补充撤销容量释放与计费，最终版本重跑长时间停在编译阶段后中断，尚未验收。Python 3.12 下脚本及格式检查通过，完整 make check 未完成。
- Limitations：本切片尚未接入 SQL 会话、DML、提交发布或端到端事务验收；实例级预算上限留待后续切片。

### 2026-12-03 — 悲观 RC 延迟发布设计

- Changed：ADR 0181 明确 staged 工作区、锁序、兼容提升、提交结果分类和首片 32 MiB 事务工作区上限。逻辑主锁等待后重新规划唯一键，避免把旧值变化误判为表定义变化。
- Validation：设计规则对照 W3A 切片蓝图；唯一键等待后重规划的行存与默认列存回归 1 项通过。当前 `w3a_acceptance` 7 项通过、2 项失败，两项写死锁仍返回 1205；`row_locking` 29、`transaction_isolation` 11、`select_for_update` 6、`column_parity` 3 项通过。staged 实现及完整验收尚未完成。
- Limitations：当前仍使用既有原生事务路径，写死锁及完整持久性门禁尚未通过；双层预算和三处强杀属于后续切片。

### 2026-12-02 — 事务访问模式对齐候选

- Fixed：普通 INSERT 的逻辑锁规划不再把已存在主键行的旧唯一键算作新行写集；无原生写资源时允许等待唯一键逻辑锁，持有原生写资源时仍禁止逻辑等待。
- Added：服务写事务三节点死锁、主键及二级唯一键插入竞争、回滚后重算和 10×10 同行自增验收；后两项覆盖默认列存及行存。
- Validation（本次补充）：`w3a_acceptance` 6 项通过、2 项失败，退出 101；主键及二级唯一键插入竞争、回滚后重算、10×10 同行自增通过，覆盖行存及默认列存。两节点和三节点写死锁仍返回 1205，尚不满足 20701。`row_locking` 29、`transaction_isolation` 11、`select_for_update` 6、`column_parity` 3、`column_txn_tests` 70（1 ignored）均退出 0；当前 debug bridge 的 Go `internal/kernel` race、严格 Clippy、代码盘点及 diff check 均退出 0。
- Changed：按 MO 4.2.8 实测允许事务 READ ONLY 后写入，独立保存会话 `transaction_read_only`，锁等待默认值改为 120 秒；账号及表级授权保持原有检查。SQL 服务将显示隔离级别与 RC 执行级别分离。逻辑锁 owner 使用实际 holder 与 FIFO 阻塞关系检测等待环，受害事务整笔回滚。失败的锁规划回退本次新增锁；SQL 原生写准入响应取消、停止和超时，准入失败不推进写纪元。拟议 ADR 编号从 0180 改为 0181，避免与另一项工作冲突。
- Validation：前序版本的事务、行锁、锁定读和列存授权回归 49 项及逻辑锁 14 项通过；当前版本 `row_locking` 29 项、`select_for_update` 6 项、`transaction_isolation` 11 项、`column_txn_tests` 70 项通过（1 项 ignored），严格 Clippy 和代码盘点通过。Go `internal/kernel` 取消及进程恢复测试使用当前 debug bridge 和 race 检测通过。服务隔离显示及语句快照、不同键并发和同行等待回归通过；完整工程门禁待验证。
- Limitations：悲观 RC 并发写工作区、完整锁域及内存预算和完整恢复验收尚未实现；ADR 0181 为拟议设计。`w3a_acceptance::service_write_deadlock_rolls_back_a_victim` 当前失败：反向写入返回 1205，而非死锁受害者的 20701。

### 2026-12-03 — 列存快照终审修复

- Fixed：GC 跳过崩溃遗留的 SQL 私有溢写片段，包括尚无 MVCC 元数据的空目录，对已发布物理键继续拒绝缺表头；表目录与已发布键枚举均按表前缀读取键并复用表头检查，避免复制宽冻结行大值；冻结代次和命名根发布前验证冷对象及其目录、位置和内容。
- Validation：列存单元测试 146/146、维护测试 3/3、短键拒绝回归、严格 Clippy 和代码盘点通过；覆盖模拟遗留片段、v87 维护、v88 重开、各已发布键及表元数据短键拒绝，以及首次和复用冻结代次时冷对象丢失或损坏。
- Limitations：未进行本切片的进程强杀或断电验收；列存命名快照 SQL 和按表 GC 尚未实现。

### 2026-12-03 — 列存快照复审修复

- Fixed：GC 拒绝缺少表头的物理列键；快照私有差量绑定计数和摘要并限制单独清除；冻结代次校验同一事务基线水位；覆盖核对冷块行身份；v88 升级检查事务内旧根并拒绝前像记录。
- Validation：列存单元测试 143/143、维护测试 2/2、六个反例单独运行、严格 Clippy 和代码盘点均通过；覆盖对象保留、私有差量损坏重开、压实水位、冷块槽位、事务内旧根与截断前像键。
- Limitations：列存命名快照 SQL、位置前像写入及按表 GC 尚未实现；未进行断电验收。

### 2026-12-02 — 列存命名快照格式 88 基础

- Added：增加冻结代次、位置前像及私有差量键，带版本、长度和 CRC32 的记录封套，代次冻结与历史目录读取、命名保留根和事务化私有差量；打开 v88 时校验根、清单、摘要、私有差量和对象引用。
- Changed：首次写入 v88 元数据时同事务升级格式；无冻结目录的旧命名根拒绝升级，最后一个命名根解除时清除该代次的冻结清单与私有差量。
- Validation：列存单元测试 137/137、维护模块 2/2、严格 Clippy 和代码盘点通过；覆盖目录跨代次、重开和共享根，私有差量回滚，v88 实际打开及缺段、摘要和根损坏拒绝，以及 v88 SQL 写入。
- Limitations：列存命名快照 SQL、位置前像写入、历史扫描、按表 GC 和 V2 成员与根的双向检查尚未实现；未进行本切片的强杀或断电验收，不提升 MO 兼容声明。

### 2026-12-02 — 列存维护空目录安全判定（未完成的 Slice 2A-1）

- Fixed：维护循环在无实时列存表时仍尝试 GC；同一受保护视图区分全新空命名空间与不完整的 MVCC 元数据或孤儿列键。
- Validation：新增空命名空间/元数据损坏拒绝、初始化后空目录孤儿对象回收和删最后一表后维护线程调度测试通过；列存套件 130/130、维护模块既有单测、严格 Clippy 和代码盘点通过。
- Limitations：保守的全局持久根阻断仍在；已删除表的目录及其引用对象尚未按表回收，命名快照存储层、历史读和格式 88 均未实现。

### 2026-12-02 — 冷行点查目录头复审修复

- Fixed：块 ID 点查拒绝空目录中的块引用，以及目标块类型与目录头索引块数矛盾的情况；全目录数量完整性仍由分页扫描校验。
- Validation：三块普通冷行的空目录头 SQL 故障注入、两类块的索引计数矛盾及目录回归通过；严格 Clippy 与代码盘点通过。
- Limitations：点查不扫描其他目录项，非零全目录总数一致性继续由 `BlockPages` 扫描与维护路径校验（见 ADR 0178）；Linux 2C4G 2×2 点查归因实验留待合并后执行。

### 2026-12-02 — 普通冷块主键点读目录寻址

- Fixed：普通冷行按同一快照和目录代通过块 ID 精确读取元数据，复用分页读取的身份、格式和 schema 校验；缺块按目录损坏报错。
- Validation：三块冷行计数、投影、文本及内核参数 SQL、损坏、旧快照、重开、块级索引及发布强杀回归通过；严格 Clippy 与代码盘点通过。
- Limitations：块级索引候选遍历（`block_indexed_count != 0`）与后台维护不变；未进行 Linux 2C4G 性能和写量归因实验，不声明吞吐收益。

### 2026-12-02 — 派生缓存复审修复

- Fixed：按位置回放已求值的派生行，避免变量式列名被重新解释；预算压力下回收未活跃的派生缓存，为必需子查询物化留出空间。
- Validation：带引号变量式列名（包括 `@@`）、派生缓存预算压力和 DECIMAL 顺序溢出回归通过；Q15、derived、subquery、cascade 定向测试及严格 Clippy 通过。
- Limitations：活跃回放回调内再嵌套大标量子查询仍受共享 4 MiB 语句预算约束；完整门禁与 Linux SF1 实测按本轮实际记录为准。

### 2026-12-02 — 派生查询物化复用的顺序约束

- Fixed：按连接方向重排约束区分语句内派生查询物化，对新增的受约束复用先检查独立性及确定性；保守执行的完整结果可供无顺序约束的消费者复用，反向复用被禁止，保留有符号及 DECIMAL 累加溢出和分页的顺序保护。
- Validation：Q15 形态 DECIMAL CTE 的测试从修复前 3 次执行降至 1 次，结果一致；派生查询及 cascade 回归覆盖原逐步溢出反例。
- Limitations：尚无正式 Linux SF1 性能验收，Q6 历史耗时差异根因尚未确认。

### 2026-12-02 — 列存兼容性复审修复

- Fixed：拒绝订阅表别名的表级授权、撤权及所有权转移；列存写入先检查主键冲突再准备二级索引；索引构建实时检查条数与内存预算。
- Validation：订阅重开及授权 `column_parity` 3/3、Parquet 导入及强杀恢复 `load_parquet` 5/5、`query_results` 13/13、索引预算提前终止 1/1、列存写入库测试 17/17 通过；独立复审 `Approve` 且完整 `make check` 通过。
- Limitations：订阅表级权限管理暂不支持；索引构建仍受既有本地资源预算约束。

### 2026-12-02 — 默认列存兼容性

- Changed：表级授权管理通过列存元数据校验目标；Parquet LOAD 复用列存事务写集；列存不支持的建表形状报告对应原因。
- Added：服务默认列存的授权、Parquet 导入、DDL 错误和查询结果保存与重扫回归测试。
- Validation：`column_parity` 3/3、`load_parquet` 5/5、`query_results` 13/13、发布前故障注入 1/1 及完整 `make check` 通过。
- Limitations：实际断电未验证；权限记录继续采用既有租户及名称范围存储；未覆盖全部 MO 行为。

### 2026-12-02 — 主线验证与嵌套字符串求值修复

- Fixed：嵌套字符串函数在默认线程栈上求值时提前分派，保留参数绑定、变量读取和类型检查。
- Changed：修正严格 Clippy 指出的测试代码，更新列批 Join 的物理读块断言，覆盖较晚的范围条件可能屏蔽较早 LIKE 错误的情形。
- Validation：覆盖默认栈字符串函数、用户变量赋值及 LIMIT、批量探测与标量错误一致性；测试通过列访问入口核对真实块元数据。

### 2026-12-02 — 冷列并行分组扩展（ADR 0078）

- Changed：冷块并行聚合支持最多 8 个直接整数、文本或 `DATE` 组键，以及既有定点计划支持的窄 `DECIMAL` 与有符号整数加减乘树；规范 `DATE` 键按日序数哈希与比较、非规范旧文本保留字面语义；归并直接移交局部键及代表值并按载荷差额计费；串行列批定点状态复用数字长度缓存。
- Fixed：并行及串行块裁剪/批谓词统一拒绝未加引号的 `@`/`@@` 变量标识符（保留反引号同名列）；整数常量走标量求值准入保留中间溢出；并行组键复制前核算局部预算，失败回退同视图串行路径。
- Validation：六轮独立只读复审 `Approve`；冷表覆盖变量与反引号列差分、重复 `DATE` 局部/跨块归并、旧日期文本、宽键局部预算回退、前缀溢出、乱序归并与多块 `DECIMAL` 归并；rebase 至 `14b1c2c` 后聚合单元/集成、冷列读取、格式、严格 Clippy 与代码盘点通过。
- Limitations：浮点 `SUM`/`AVG`、宽 `DECIMAL`、无符号整数算术树及其他未准入表达式仍走既有串行路径；正式性能计时待合流后验收，不声明耗时收益。

### 2026-12-02 — 独立子查询跨作用域物化复用（ADR 0106）

- Changed：只读语句中，对确定性表达式及普通持久表组成、经无祖先帧重新绑定证明独立的子查询，在新作用域单独准备并鉴权后共享原缓存条目的行与成员索引；附加作用域记录受语句级 32 条与 64 KiB 上限约束，超限时走原绑定路径并继续复用已准入条目的物化行与成员索引。
- Validation：三轮独立只读复审 `Approve`；合成嵌套 IN/JOIN 对照中，外层右集和内部相关分组构建均由 2 次降为 1 次，直接断言 JOIN 预热、叶节点过滤与 JOIN 后 WHERE 三阶段命中同一份物化行、两处过滤共享同一成员索引且新作用域执行独立准备；25 别名平衡 `UNION ALL` 与 20 派生表用例各断言 1 次行构建与 1 次索引构建（`1 <= max_alts <= 32`）；96 KiB 宽来源 AST 用例断言因字节超限跳过附加作用域（`max_alts == 0`）并仍各构建 1 次；35 派生表用例断言返回 `1037` 且 `max_alts <= 32`；权限回归断言缺权错误码 20101；rebase 至 `3ef50fc` 后代码盘点、格式、子查询/JOIN/权限窄测与严格 Clippy 通过。
- Limitations：写视图、临时表、视图、浮点来源、限行、变量、未纳入确定性准入的表达式及无法证明闭合的查询保留原路径；未运行正式性能计时，不声称耗时收益。

### 2026-12-02 — P0' B1 权威只读列布局文本 JOIN 批 Probe 与单表无键扫描

- Changed：权威只读列叶按实际槽位和文本载荷（1 MiB / 1,024 行）切分输出批，解除文本扫描统计截断时的 8,192 行准入门槛；PASS 和无 RF 的支持形状可向标量消费者批查哈希桶；单表 SELECT 与行式聚合的只读普通列扫描接入无键行值入口（`scan_rows_values`）。
- Fixed：超批目标的冷/热宽行先刷新待发批再按行有序配对，分组聚合与派生投影在原执行中直接消费宽行；RF IN 在叶谓词前过滤未命中行且保留安全块裁剪，PASS 和无 RF 保持先求值叶谓词；批 Probe 准入复用主键前缀判定保留点查首错顺序；热尾满批/翻页前及后继读失败前先交付已积累行，末批后检查取消并保留早停；宽行查桶、宽行配对、外连接 NULL 补齐及普通批命中宽 Build 行前均按实际存活工作区核算，超额返回不可重试的 `1037`。
- Validation：五轮独立只读复审 `Approve`；12,000 行封存冷表 IN／PASS／无 RF／LEFT／FULL 均观测到 12 个 Probe 批，覆盖主键点查首错、冷热宽行降级与预算拒绝（1.1 MiB 通过、3 MiB 与 1.75 MiB 文本键及 2.25 MiB 宽 Build 行拒绝）、热尾故障注入早停及单热批取消；rebase 至 `a51817d` 后 JOIN/存储/集成窄测、格式、严格 Clippy 与代码盘点通过。
- Limitations：非权威布局和写视图沿用原准入；正式 Q12/Q14 性能计时与 CPU 采样待合流后验收，不声明耗时收益。

### 2026-12-02 — P1.5-2A JOIN 父级 RF 方向提示、日期重扫准入与通用安全一次换侧

- Changed：允许顺序安全的只读 INNER 聚合消费端采用父级 RF 方向提示与同快照冷目录/投影宽度首试方向；重扫准入支持有效 `DATE BETWEEN` 与常量 `DATE ± INTERVAL`；安全普通叶构建超预算后允许对安全对侧叶或未执行安全 INNER 子树尝试一次，二次超限时接续 `BuildSpill`（列帧分区资格优先判定，避免先写行分区再重扫两叶）。
- Fixed：恢复原有冷目录选侧优先级；将外层聚合与分页顺序约束传至单表派生、多表派生、嵌套入口及 `UNION ALL` 集合分支，保守保护逐步溢出与分页语义。
- Validation：三轮独立只读复审代码全部通过；rebase 至 `033841d` 后 JOIN 库测试、聚合库测试、`joins` 集成测试、格式、严格 Clippy 与代码盘点通过，覆盖 `CROSS JOIN one_row` 逐步溢出、无日期批聚合、`UNION ALL ... LIMIT 2`、列帧前置准入、旧冷目录与日期二次溢写回归。
- Limitations：紧凑 Build、定点 `SUM` 逐组绝对值证明重跑与聚合后排序 Top-N 留作后续独立提交；正式性能与全套外部分区次数尚未验收。

### 2026-12-02 — P3A 多来源相关标量聚合去关联（ADR 0179）

- Added：新增 ADR 0179、绑定后关联元数据提取（`BoundCorrelation`）、精确数值比较键（`ComparisonKey`，覆盖超 `i128` 宽 DECIMAL 与混合有符号/无符号整数）以及有界构建预留与分区公共边界（`join::budget::Reservation`、`Partitions`）。
- Changed：扩展 `build_grouped` 支持多普通表等值连通 INNER/逗号/CROSS JOIN 的无算术包装 `MIN`/`MAX`/`COUNT` 共享分组构建；JOIN ON 严格按本节点左右子树检查闭合性；固定类型列键分组 + `ComparisonKey` 缓存探测（规范键重复时整体回退）；JOIN 专用候选限额、候选聚合 spill 限额与可延迟数值错误在发布前回退并先检查取消，取消 `1317`/权限/存储错误继续透传。
- Validation：三轮独立只读复审 `Approve`；四表 `MIN` 外层 10/200 行均恒定构建 1 次；新增 JOIN ON 作用域、未访问组溢出、`SUM` 累加顺序、笛卡尔积、JOIN/spill 候选限额与宽 DECIMAL 混合键回归，rebase 至 `17962eb` 后子查询/比较键/外部分区/`predicate_subqueries` 窄测、格式与目录盘点通过。
- Limitations：分组 HAVING 相关列仍返回 1235；多表 `SUM`/`AVG` 与算术包装回退原路径；正式性能计时未运行，不声明耗时收益。

### 2026-12-02 — 只读列扫描免输出主键与前缀延迟投影（P0' 切片 A）

- Changed：只读列扫描新增无键入口（`scan_rows_values` / `for_each_primary_prefix_values`），省略只读消费者丢弃的主键字符串编码，部分主键前缀先在可见行上复核再按需读取投影列；JOIN 部分只读叶接入该入口。
- Fixed：前缀延迟投影保留筛选前的 1024 可见行批界；读取量对照在停止维护的同一引擎上封存和读取，消除重开时的维护线程竞态。
- Validation：新增无显式主键、写事务私有更新与保存点回滚、以及同一冷块第 1024/1025 行 2 MiB 宽文本前缀跨批界对照（移除批界复现 1037）；二轮独立只读复审 `Approve`，rebase 至 `6f3ab17` 后存储/JOIN 窄测、格式与目录盘点通过。
- Limitations：JOIN Build 延后物化与文本批 Probe 预算准入（切片 B1/B2）另行跟进；正式性能计时未运行，不声明耗时收益。

### 2026-12-02 — JOIN 未执行子树的有界构建

- Changed：只读 INNER 哈希 JOIN 在安全右叶实际超预算后，对包含独立分组 IN/HAVING 的未执行左子树尝试一次有界构建；子树超限时接续既有流式分区，不为换边重跑该子树。
- Validation：新增真实 SQL 夹具，覆盖列顺序、重复键、小侧成功、双侧溢写及不符合条件的子查询；独立候选已通过本机 make check，组合版结果见本轮验收记录。
- Fixed：恢复旧触发条件下可安全重放的只读 INNER 左子树有界重试；溢写移交逐行检查取消并清理临时文件和账本。
- Fixed：重试资格复用表达式子查询的关联性结果，避免额外占用语句级子查询缓存；新增派生表与 16 个标量子查询的容量边界回归。
- Validation：本次缓存修复通过 JOIN 单元测试 35 项、`joins` 集成测试 24 项、严格 Clippy、格式与代码盘点；未运行完整 `make check` 或 Linux 验收。
- Validation：修复前冻结组合候选本机 `make check` 退出 0；Linux arm64 2C4G SF1 22/22，Q18 9 行 build、0 分区，Q21 397 行 build，Q6 复用 2 个 worker。本次修复的本机回归、cascade、round18、列读取、JOIN 全集及集成测试、格式、盘点和严格 Clippy 通过；Go 服务测试因沙箱禁止监听回环地址失败；本次完整 `make check` 因共享磁盘剩余降至 48 GiB 而中止（退出 130），Linux 未重验。
- Limitations：未放宽关联子查询、外连接或写视图；正式三臂性能计时未运行，不宣称耗时收益。

### 2026-12-01 — JOIN 完整统计与截断统计

- Changed：单侧叶统计完整、另一侧截断时，对完整统计侧进行一次有界构建尝试，不把截断样本的行数和字节当作完整大小比较；保留旧触发条件下可安全重放的只读 INNER 左子树回退。
- Validation：新增两种方向的 SQL 反例；实际测试及项目门禁状态以本轮证据目录为准。
- Limitations：本改动本身尚未解决包含子查询的 JOIN 子树选侧；实际驻留和溢写仍由执行预算决定。

### 2026-12-01 — JOIN 选侧与溢写移交

- Changed（选侧）对简单只读 INNER 哈希 JOIN 使用完整叶扫描统计或同快照冷块目录行数提示，同时使用两侧较大值估算子树基数。
- Fixed（外部分区）构建子树超限后，将已缓存行和后续行交给现有分区执行器继续处理。同一构建尝试无需重扫子树，换边重试限于可安全重扫的普通存储叶。
- Validation（历史候选）在 `8f6fa52` 上六项定向测试和重跑的 `make check` 通过，Linux 2C4G SF1 四题结果与冻结 MO 一致。修复前冻结组合候选的本机门禁和 Linux SF1 结果见上。
- Limitations（统计）目录行数统计仅提供物理行数提示，可能有历史版本且缺热行，内存和外部分区准入依照执行预算。

### 2026-12-01 — 冷列聚合查询内 worker 复用

- Changed：单次冷列并行聚合尝试在既有有界波次间复用作用域线程，按块顺序合并；每次重试仍独立创建并退出线程。
- Validation：补充线程创建、退出、跨波处理及取消断言。夹具手动封块前停用后台维护，固定冷块大小；实际执行状态见本轮交接证据。
- Validation：修复前组合候选 Linux arm64 2C4G 的 Q6 结果匹配，2 个 worker 复用处理 733 个块；正式三臂性能计时未运行，不宣称耗时收益。

### 2026-11-30 — Paired WAL 服务入口（待验收）

- Added：服务引擎支持 `MORS_PAIRED_WAL=1` 显式开启现有双槽发布；未设置或 `0` 关闭，其他值拒绝启动。普通 Engine 保持原接口和默认行为。
- Added：`MORS_BATCH_TELEMETRY=1` 下仅在两次 native commit 和共享 WAL flush 均成功后输出组大小及成功同步事件。
- Fixed：读取用户变量或系统变量的 UPDATE 赋值回到普通同步提交，带引号的列名仍可参与双槽准入。
- Validation：准入测试覆盖变量、嵌套表达式、带引号的列名和普通路径的 SQL 结果。服务 wire、重启和完整门禁以本轮对应版本的验收记录为准。
- Limitations：仅限既有 RC 自动提交热行 UPDATE 资格，未扩大其他语句或宣称性能收益。

### 2026-11-30 — Session 双槽 WAL 发布候选

- Added：持久列库的 RC 自动提交点 UPDATE 可由 Engine 显式 opt-in 进入同租户、同权威物理表的双槽会合；默认关闭。实际业务执行、行锁和许可仍由各 Session 持有，事务 ID 在物理发布门外保留。
- Changed：同一 ingress 同步边界检查两槽取消、期限及停止状态，再交由存储层预检和发布；仅明确不适配时以原事务及 ID 同步回退，接管后的未知结果按物理槽分发，保留冻结保护。
- Validation：真实 Session 双 UPDATE 的 native 提交后、WAL 同步前屏障和正常重开、暂存取消、逐槽故障注入，以及同步前后测试子进程强杀恢复见本轮交接日志；完整门禁与 SQL 服务进程强杀结果以实际日志为准。
- Limitations：实验入口默认关闭，不声明真实断电、满盘或性能收益；更广泛的 SQL、故障和恢复验收仍需完成。

### 2026-11-30 — Round 21 双事务发布集成边界（未完成）

- Changed（回退边界）：热行配对发布的预检借用暂存事务，明确区分不适配和存储错误，并仅在移交原生 owner 之前返回两笔事务。存储定向测试覆盖取回事务后单笔同步发布；后续 Session 接线见上方记录。

- Changed（内部热行发布候选）：MVCC 与列布局的同步和封口发布共享水位、事务记录及行写入逻辑；候选入口在封口快照校验实际暂存行和权威 schema 后调用原生双提交边界。该入口未接入 SQL，组合持久性和恢复以定向测试及后续门禁实际结果为准。

- Added（原生提交边界）：同一 RocksDB 封口内的两个零持锁成员依次延后同步提交，共用一次 WAL 同步。封口提供受限的列键访问，持久化不确定时按成员判断结果并冻结新增物理读。
- Changed（存储发布准备）：vendor TransactionDB 事务提供实际持锁数与单事务零等待；封口 owner 增加检查，拒绝已持原生键或带未证明私有状态的成员。空写批与 `get_for_update` 读锁的反例纳入定向测试。SQL 默认同步语义不变。

- Changed：就绪入口对 UPDATE 赋值采用保守的确定性表达式白名单，其他形状回退普通 SQL 路径。
- Changed：双槽写租约携带槽号并在转换为普通事务时核对所属组，保留之后验证两笔真实事务身份所需的信息。
- Added：叠加双槽写入准入、测试用物理可见性门与真实 SQL 同步准入测试、热行资格测试，以及 RocksDB 事务晚切换同步选项的内部接口和原生测试。
- Validation：本地持久临时 RocksDB 热行双成员发布测试 1 项、原生双提交边界 4 项、同步热行资格 2 项和 MVCC 13 项通过；普通库检查、格式、diff 及 inventory 的实际状态见本轮证据目录。来源树各自的测试不代表组合候选通过。
- Limitations：该阶段未声明 SQL 强杀恢复、性能或项目门禁通过；后续接线及验证范围见上方记录。

### 2026-11-30 — 外部 JOIN 整数列帧首切片（待验证）

- Added：只读、无谓词普通表的单整数等值 INNER JOIN，在根 JOIN 有批消费者时尝试按桶写入有界临时整数列帧，按批回读并向聚合或投影交批。共享既有语句临时文件账本，保留行记录逻辑大小决定构建侧，临时帧带版本和 CRC。
- Validation：强制 spill 的真实 SQL 与行路径结果及元数据对照通过，断言实际列帧写入、批读回、聚合消费、账本回收和注入资源错误不回退；列帧损坏、读写失败、取消和账本清理窄测通过，Join 单测 27 项、`joins` 24 项、`batch_plane` 6 项通过。首次 `make check` 在 Clippy 的列帧循环警告处退出；修正后需重验，以后续日志为准。
- Limitations：仅不含子查询的根 JOIN 的两个无谓词存储叶、单个同类型有符号整数等值键及整数投影；父 JOIN、复合键、其他 payload、完整嵌套内存峰值核算与 Linux 性能验收未完成。真实列帧路径的资源错误不会作为批能力不足静默重跑。

### 2026-11-30 — Round 21 内存 JOIN 列批与多层过滤候选

- Changed：将只读 INNER JOIN 的叶键位置映射与运行时过滤的 PASS 解耦；目前只对无叶谓词、同类型有符号整数键且有批消费者的形状启用。
- Validation：真实 SQL 分组的复合键、NULL、重复、`ANY_VALUE`、结果元数据及 PASS/批探测/聚合计数差分测试通过；JOIN 内核定向测试 24 项、`joins` 集成测试 24 项和 `batch_plane` 集成测试 6 项通过。`make check` 在 `load_parquet` 测试尝试监听本地端口时因沙箱权限拒绝而退出 2，后续门禁未执行。
- Changed：沿普通内连接的同类型整型等值边界下发多个运行时过滤器，按叶目标分别路由并在扫描中取交集；JOIN 工作区和行式 spill 预算保持现值。
- Validation（待完成）：四表 SQL 对照覆盖 PASS 下复合键、重复和 NULL、两个父 JOIN 的批输入、实际分组输入及选择性过滤器共存。执行与正式 Linux 结果见 Round 21 证据。
- Limitations：外部 JOIN 仍使用行式分区。跨层过滤限无条件副作用的受限存储 INNER 子树。

### 2026-11-29 — 仓库首页

- Changed：更新仓库首页，加入适配浅色和深色的项目字标、居中导航、本地构建和设计文档入口。
- Validation：检查 Markdown 渲染、链接目标及字标，核对构建命令和版本输出与当前架构基线一致。
- Limitations：当前首页描述架构阶段和版本查询能力。项目接口与兼容声明保持现有范围。

### 2026-11-29 — 第二十轮单机 SQL 兼容与列批执行

- Added（SQL 兼容）支持同域比较的 `IN_RANGE`、限定整数字面量系列的 INT/FLOAT/DECIMAL/VARCHAR 块写入、会话文本变量 `PREPARE` 和显式事务内受限持久列存建表。
- Changed（分析执行）为受限 DATE/DECIMAL 谓词启用单表 Morsel 聚合，保留子 Join 列批与整数等值键快捷探测，在列批与行回退路径向受限子树下推运行时过滤，并在同一只读语句复用独立聚合物化或共享相关半连接和反连接的内表扫描。
- Fixed（写事务）自动提交在原生提交前失败时先释放原生事务，再释放 SQL 写入许可。
- Validation：独立候选已通过完整门禁。组合验证记录见 Round 20 集成验收。
- Limitations：组合版性能与 12 域通过数以实测为准。WAL 组提交、通用去关联和多表 Join 全链路列批仍待实现。

### 2026-11-29 — MCOL LZ4（Format 87）、SQL 延迟物化与 Morsel 多核聚合、Join 诊断、断连写事务修复与高水位维护节奏（第十九轮合流）

- Added/Changed（MCOL LZ4 压缩与 Format 87）：接入纯安全 Rust `lz4_flex 0.14.2`（`safe-encode` + `safe-decode`，零 `unsafe`），在 `format.rs`/`catalog.rs`/`bulk_load.rs`/`layout.rs`/`object.rs`/`engine.rs` 端到端贯通 MCOL 压缩码 `2` 与 Format 87 原子升级及旧/未来 reader fail-closed 拒绝（原始载荷 >= 256 B 且压缩收益 >= 10% 时压缩，50k 行 6 列实测 5.3× 压缩；`object.rs` `persist` 校验头/CRC32/预算与精确解压长度，`read` 校验头/CRC32/预算避免二次解压）；同步修复 `layout.rs::select_compact_group` 在压缩后低估解码内存的问题（优先合并小块并加入压缩块解码内存下界估算）。
- Added/Changed（SQL 延迟物化、Morsel 多核聚合与 Join 诊断）：只读列式扫描与批聚合将安全整型比较及已有块裁剪准入的整数、DATE、DECIMAL 合取谓词传至冷块扫描先滤谓词列再读其余投影；只读单表受限全局与整型双键分组聚合（含固定栈 8 节点无堆分配整型谓词）接入冷块 Morsel 多核并行，并在扫描/目录预算不足时逐级降低 worker 数重试（零模块依赖环，`storage` 不反向依赖 `aggregate`/`query`）；`join.rs` 新增 `MORS_JOIN_DIAG=1` 内存 Hash Join probe JSON 诊断（const 泛型分流）。
- Fixed（断连写事务生命周期）：`internal/gateway/server.go` 改为单读协程 + 4 MiB 有界缓冲重放流水线命令，在途查询持续监听 FIN/RST 并按完整包识别 `COM_QUIT`；`engine.rs::ensure_write_transaction` 修复首次写事务 checkpoint 失败残留 native 事务的不一致。
- Changed（后台维护高水位节奏）：`rocks.rs` + `engine/column_maintenance.rs` 区分前台写入繁忙（提高封存触发阈值与单轮有界配额）、纯读繁忙（暂停封存/合并/GC）与空闲期连续清尾批，保持 `sync=true` 持久语义不变。
- Validation：合流后修复 `read.rs::scan_rows_impl` 将 `catalog::read_column` 的 `InvalidInput("exceeds budget")` 错映射为致命 `1105` 导致 LZ4+Morsel 预算降级重试中断的交互缺陷并更新 `sealed_sql_scan_and_composite_three_table_join` 压缩后体积断言；随后在本地 `main` 执行 `make inventory`（零模块依赖环 + 反特判静态门禁通过）、`cargo fmt --all -- --check`、严格 Clippy 与完整 `RUST_TEST_THREADS=1 make check`，日志见 `round-19/integration/make-check.log`。
- Limitations：WAL Group Commit（需跨 `rocks/table.rs`/`rocks/history.rs` 建立耐久可见性屏障）、`write.rs` 慢写取消持锁析构热点、DATE/DECIMAL 谓词多核并行与 `join/external.rs` 溢写 Join 诊断留待后续专项闭环；不声明真实断电、满盘或分布式 HA 验证完成。

### 2026-11-28 — 语句级相关 EXISTS 索引共享预算调优至 256 MiB（第十八轮补强）

- Changed：`engine/subquery.rs` 将同一语句内多个只读相关 `EXISTS`/`NOT EXISTS` 紧凑半连接/反连接索引共享的 `EXISTS_HASH_BUDGET` 从 `128 MiB` 提升至 `256 MiB`，避免含多个百万级高基数内表相关子查询的复合语句（两个各 ~70 MiB 紧凑整数索引合计 ~142 MiB）因差 ~8 MiB 触发第二条子查询回退逐行扫描。
- Validation：运行 `make inventory`、`cargo fmt`、严格 Clippy、`subquery` / `exec_guard` 定向回归及 `RUST_TEST_THREADS=1 make check`。
- Limitations：高基数非定宽索引超 `256 MiB` 时仍保守回退原路径；不改变写视图回退语义或分布式 HA 边界。

### 2026-11-28 — Hash Join 工作区与二进制 Spill、相关 EXISTS 紧凑半连接、无显式主键列存、热行分页与后台维护前台让核（第十八轮合流）

- Added/Changed（Hash Join 与 Runtime Filter）：`join.rs` 复用安全投影并将内存 Hash Build 预算提升至每算子默认 `128 MiB`（`MORS_JOIN_BUILD_BYTES` 可设 `1–134217728` 字节，保留小预算测试溢出钩子）；内连接将同类型安全键范围（含整型/日期/定宽小数/文本）传入既有列块裁剪并复用哈希键集过滤探测行（外连接保守不裁剪）；新增 `join/codec.rs`，将 `join/external.rs` 临时溢写从 `serde_json` 替换为带版本/长度/CRC32 的全 `Cell` 紧凑二进制格式，共享溢出上限提升至 `512 MiB`。
- Added/Changed（相关子查询去关联）：`engine/subquery.rs` 对只读快照上可安全哈希的等值相关键与单个列间 `<>` 残余建立紧凑 0/1/Multi 非空值半连接/反连接索引，一般残余匹配组仅投影探测所需列并使用独立有界 `128 MiB` 索引预算（50,009 行 151 冷块双相关 `EXISTS`/`NOT EXISTS` 实测仅 2 次内表扫描、耗时从 `16.13s` 降至 `600ms`，与标量基线逐行一致）；写视图与不支持形态安全回退。
- Added/Changed（无显式主键列存与热行分页）：`write.rs`/`storage.rs`/`layout.rs` 支持无显式主键普通列存表（使用隐藏单调 `row_id` 作为物理排序键，零 SQL 语义泄漏，保留重复行、完整 DML/封存/合并/GC/重开/强杀恢复；无主键表二级索引显式拒绝，`LOAD DATA` 走普通写集）；热行扫描改为按同快照分页流式消费，解除 100,000 行未封存热表 `SELECT COUNT(*)`/聚合/JOIN 硬截断失败（实测 105,000 行通过）。
- Added/Changed（后台维护前台让核与冷块延迟物化审计）：`rocks.rs` + `engine/column_maintenance.rs` 新增无锁前台读写活跃观测（200ms 写窗口或 >=4 并发读快照触发最多 1s 可中断退避、单表限额封存并跳过合并/GC，空闲后恢复，`configure_test` 绕过）；`read.rs` 补充零命中宽列跳过与 `exec_guard` 定量回归测试。
- Validation：同步更新 2 处因新增 DECIMAL/冷块 RF 裁剪而升级的旧测试基线（`runtime_filter_tests.rs`、`column_txn_tests.rs`）；合流后在本地 `main` 运行完整 `make inventory`（零模块依赖环 + 反特判静态门禁通过）、`cargo fmt --all -- --check`、严格 Clippy 与 `RUST_TEST_THREADS=1 make check`，日志见 `round-18/integration/make-check.log`。
- Limitations：WAL Group Commit（需跨 `mvcc.rs` 协调锁外刷盘 `Unknown` 契约）、`MCOL` LZ4 压缩（需独立 Format 87 旧 reader 拒绝门禁与安全 feature 锁文件更新）、SQL 层向 `read.rs` 透传 `predicate_columns` 与 Morsel 多核聚合、批量 `AND` 空集短路以及冷块 overlay 100k/16MiB 整体预算均留待下阶段集成闭环；不声明真实断电、满盘或分布式 HA 验证完成。

### 2026-11-28 — Format 86 块目录紧凑二进制 `MCAT v2` 与批量导入选择性 Bloom 策略（第十七轮补强）

- Changed：`catalog.rs` 对 Format 86 的 `block_indexed` 块目录写入紧凑小端二进制 `MCAT v2`（带 CRC32 与精确尾长校验，`decode_block` 兼容读取 `MCAT v1` JSON 与 `MCAT v2` 二进制，Format 84/85 仍写 `MCAT v1`）；消除 `serde_json` 对 `ColumnStatistics.payload` 等 `Vec<u8>` 字段约 3.6× 字节膨胀及 `BlockPages` JSON 反序列化开销。
- Changed：`format.rs` 新增 `encode_column_with_bloom`（默认 `encode_column` 行为不变），`bulk_load.rs` 仅为业务主键列生成 10-bit Bloom，隐藏列（`ROW_ID`/`BEGIN_SEQ`）与非主键列保留完整 ZoneMap `min`/`max`/`null_count` 与保守 8 字节全 1 哨兵 Bloom，避免 16 列 600 万行宽表导入触发 256 MiB 暂存元数据上限。
- Validation：新增 `block_meta_v2_binary_roundtrip_and_damage_rejection` 往返/CRC/截断/尾垃圾测试；运行 `make inventory`、`cargo fmt`、严格 Clippy 与 `RUST_TEST_THREADS=1 make check`。
- Limitations：`bulk_load` 暂存元数据 256 MiB 峰值账本仍未覆盖旧目录迭代器与发布副本全部峰值；不声明真实断电、满盘或分布式 HA 完成。

### 2026-11-28 — 紧凑批次按需位图/定宽 DATE·DECIMAL 向量过滤与聚合、纯块级索引冷块（Format 86）与流式 `LOAD DATA` 直写 `MOBJ v2`（第十七轮合流）

- Added/Changed（向量执行与内存列数据面）：行存/列存 `DataBatch` 全部列向量转为按需 `Option<Bitmask>`（维持既有 JSON 与 packed 格式兼容）；`DATE`（`0000-01-01..9999-12-31` 定宽 `i32` 天数，保留非常规旧文本回退）与 1–38 位 `DECIMAL`（`i64`/`i128` 定标系数，宽小数与溢出自动回退）定宽化；`MCOL` 数值/日期/小数直接解码并在 `read.rs::ScanColumn::payload` 补齐 `DateDays`（10B）与旧 `Date`/文本变体的内存预算计费；扩展安全向量列过滤（Int/UInt/Float/Date/Decimal/Text 与 NULL）及全局/双键分组批量聚合（`COUNT`/`SUM`/`AVG`/`MIN`/`MAX` 及线性/乘加 Decimal 聚合，含 60,000 行冷块标量等价验证）。
- Added/Changed（Format 86 纯块级索引与流式 `LOAD DATA` 直写 `MOBJ v2`）：新增 `storage/column_engine/bulk_load.rs`，对自动提交普通文本 `LOAD DATA [LOCAL] INFILE`（非临时列存表、无外键/依赖表、无二级索引、标量单列/复合主键、非 `IGNORE`/`REPLACE`/`ON DUPLICATE KEY`）流式分块（单块上限 `8192` 行 / `16 MiB`，单次上限 `16,384` 块）直写不可变 `MOBJ v2`，零逐行 RocksDB 键；首次发布 `block_indexed` 冷块时由 `Publisher::publish_bulk_in` 原子升级至 Format 86（兼容 84/85 旧库，旧 reader fail-closed 拒绝 86）；`layout.rs` 支持块级范围/单列 Bloom 裁剪 + 块内有序主键二分点查、首次 `UPDATE`/`DELETE`/改主键保留旧快照 MVCC、同类分组 `compact` 与 GC 物理回收，失败/取消/`1062`/`Rejected` 立即清理未发布孤儿 `.mobj`，`Unknown` 保留对象并停机保护。
- Validation：合流 `ccc8fd0`（反特判静态门禁与 5 层执行守护）+ `c1cfb81` + `f0bc5b0` + `64f7e1d` + `read.rs` `DateDays` 预算修复与单测后，在本地 `main` 运行完整 `make inventory`（零模块依赖环 + 内核生产代码反特判检查通过）与 `RUST_TEST_THREADS=1 make check`（Python 36 项、格式、严格 Clippy、Rust 全量测试、release 构建、Go `-race`/`vet` 与 `./bin/mors version`），日志见 `round-17b/integration/make-check.log`。
- Limitations：`bulk_load` 的 256 MiB 元数据上限目前仅覆盖已追踪的暂存元数据，尚未完整覆盖读取旧目录、反序列化和发布峰值副本（后续需在 `rocks/column_space.rs` 补齐按剩余预算借用读取与全阶段预留）；`FLOAT`（32 位）比较与部分表达式仍回退标量路径；显式事务/带二级索引/外键/冲突改写导入回退既有路径；不声明真实断电、满盘或分布式 HA 验证完成。

### 2026-11-28 — 反特判静态门禁、统一执行观测开关与 5 层通用机制守护套件

- Added：扩展 `scripts/code_inventory.py` 对 `crates/kernel/src/` 非测试生产代码（自动排除 `*_tests.rs`、`tests.rs`、`bin/`、注释及 `#[cfg(test)]` 条目/语句）执行 benchmark 专属表名、列名与查询号特判静态拦截，并在 `scripts/test_code_inventory.py` 补全正反例单测。
- Added：新增测试期零上游内核依赖叶节点 `crates/kernel/src/exec_guard.rs`，收口 `ExecutionStats`（冷块裁剪与投影、批聚合/批探测及回退、Runtime Filter、子查询去关联/批半连接及内表扫描次数、JOIN 来源顺序与实际哈希构建侧、二级整数索引查找）与 RAII `ExecutionKnobs`/`KnobGuard`，并在 `#[cfg(test)]` 下接入 `query.rs`、`join.rs`、`aggregate.rs`、`storage.rs`、`storage/column_engine/read.rs`、`storage/column_blocks.rs` 与 `engine/subquery.rs`，不改变 release 行为与公开 ABI。
- Added：新增 `crates/kernel/src/exec_guard_tests.rs` 5 层通用机制守护套件，覆盖向量化扫描与分组聚合、列式引擎冷块裁剪与投影、Runtime Filter/批 Hash Probe/连接顺序与 EXPLAIN 一致性、子查询去关联与批 SEMI/ANTI/MARK（含 O(1) 内表扫描定量断言）、二级整数索引定位的等价变体不变性、异构场景、保守反例与关闭优化的标量差分基线，全部纳入 `make check`。
- Fixed：修正模块内 `#![cfg(test)]` 误跳过后续生产代码，补齐常见 benchmark 列名、查询号、转义字符串及执行器/计划器直接表名分支检查；守护句柄绑定线程，避免跨线程丢失开关恢复。增强冷块字节、Runtime Filter 探测行数及 EXPLAIN 与实际构建侧的定量断言。
- Validation：合流后在本地 `main` 通过 `make inventory`（零模块依赖环、内核生产代码反特判检查通过）与完整 `make check`（Python 3.14 36 项测试、格式、严格 Clippy、Rust 工作区测试含 6 项执行守护、release 构建、Go race/vet 与版本检查）。系统 Python 3.9 缺少 `tomllib`，既有深层嵌套表达式测试需 8 MiB 测试线程栈（`RUST_MIN_STACK=8388608`）。
- Limitations：静态反特判门禁基于词法和有限标识列表，任意表名分支仅在指定执行器/计划器文件中按常见变量名及直接比较或 match 模式检查；动态拼接、别名及隐式数据分布假设仍需代码评审。测试文件按命名约定排除；`exec_guard` 的统计和优化开关仅在 `#[cfg(test)]` 编译，统计限定当前线程，不覆盖并行执行。

### 2026-11-28 — 列存 INSERT SELECT、16B StringView 紧凑文本列、MCOL 直解与整型向量过滤/分组（第十六轮合流）

- Added/Changed：普通列存目标解锁 `INSERT ... SELECT`（复用既有物化、行校验、二级索引、自增、列私有写集与 `Publisher`，`IGNORE`/`REPLACE`/`ON DUPLICATE KEY`/`CTAS` 保留既有显式拒绝）；`DataBatch` 文本列升级为 16 字节 `StringView`（<=12B 内联 + 长串连续 arena + 按需空值位图，兼容旧行存 JSON 布局）；`MCOL` 整数/浮点/`TIME`/最高 38 位 `Decimal`（`i64`/`i128` 系数）与文本列直接解入紧凑扫描中间列；冷块零命中过滤跳过其余投影列；有符号整数列常量比较/`BETWEEN`/`IN`/`AND`/`OR` 走紧凑列过滤循环，至多双键紧凑分组借用列值查组并对纯 `COUNT(*)` 批量计数。
- Validation：两路合流前各自完整通过 `make inventory`、`cargo fmt`、严格 Clippy 与 `RUST_TEST_THREADS=1 make check`；合流后在本地 `main` 运行完整 `make inventory`（零模块依赖环）与 `RUST_TEST_THREADS=1 make check`，日志见 `round-16/integration/make-check.log`。
- Limitations：纯块级元数据冷块直写 `MOBJ v2`、非文本 `DataBatch` 按需位图/定宽日期与 Decimal（需改 `batch/packed.rs`）、原生 `SelectionVector` 与通用 `SUM`/`AVG`/Decimal 乘加聚合紧循环延至第十六轮续跑（round-16b）；未声明真实断电、满盘或分布式 HA 验证完成。

### 2026-11-28 — 列私有写集去平方/去 JSON、只读对象缓存、冷块定点解码与列存 Hash Join（第十五轮合流）

- Added/Changed：私有写集（`WriteBuffer` / `PrivateWrites`）新增计入缓冲预算的 `row_id`/`sort_key` 内存索引、完整复合键片段区间与二分查重、$O(F \log F)$ 堆归并提交（版本索引上限 256 MiB，超限显式报错）以及覆盖全部 `Cell` 变体的紧凑二进制 `Row v1` 编码；解锁列存源表 `CREATE VIEW` 与服务端文本 `LOAD DATA INFILE`。
- Added/Changed：新增跨实例有界只读 `ObjectCache`（128 句柄 / 32 MiB `MOBJ v2` 尾目录 LRU，`pread` 并发读），GC 物理 `unlink` 成功后同步驱逐并在安装前加锁复核文件身份；冷块投影点查接入 `MCOL` 定点单槽解码（保留完整 CRC 与边界校验，跳过未投影宽列）；列存目标普通及溢出重试 Join 均禁用逐外行主键前缀嵌套循环，改走通用 Hash Join。
- Validation：合流前两路独立通过 `make inventory`、`cargo fmt`、严格 Clippy 与完整 `make check`；合流后在本地 `main` 运行完整 `make check` 与 `make inventory`（零模块依赖环），见 `round-15b/integration/make-check.log`。
- Limitations：归并版本索引超过 256 MiB 时显式拒绝；列存目标 `INSERT SELECT`/`CTAS` 与大批量直写 `.mobj` 留待第十六轮；旧表历史位置与未封存热行仍受既有预算保护；未声明真实断电、满盘或分布式 HA 验证完成。

### 2026-11-27 — 列布局 RC 并发点写与全路径多类型冷块裁剪（第十四轮合流）

- Changed：符合行锁及索引约束的列式表 RC 点写可共享执行，封存块上的修改保留行头版本校验，自增主键显式非零插入由既有序列 owner 同步；普通列扫描、聚合批扫描与 JOIN 批探测全面接入多类型（各宽度整型、`DATE`/`DATETIME`/`TIMESTAMP`/`TIME`/`DECIMAL`/有限浮点/文本及 `IS NULL`/`IS NOT NULL`）与多合取 `AND`/`BETWEEN` 冷块 ZoneMap+Bloom 裁剪，复合主键前缀接入冷块排序键范围裁剪。
- Fixed：列发布在读取水位前进入提交互斥区并持续至 WAL 同步提交，共享事务取得列与索引快照期间排除并发提交；更新旧 `column_sql_row_lock_candidate_*` 断言以验证安全点写共享与不安全形状排他。
- Validation：合流后通过完整 `make check`（Python 24 项、格式、严格 Clippy、Rust 全量测试含 7 项列并发与多类型裁剪测试、release 构建、Go `-race`/`vet` 与服务版本检查）及 `make inventory`（零模块依赖环）；另附真实 MySQL 多连接冷块并发写及 `SIGKILL` 重开验证（见本轮协调目录）。
- Limitations：不支持安全证明以外的写入形状共享；若 `AND` 链中任一合取项无法证明无运行时错误则整链保守不裁剪；真实断电、满盘与 MO 同配置性能基准待后续对比阶段验收。

### 2026-11-27 — 列后台封存与块合并候选（第十三轮）

- Added：持久列候选 Engine 启动可唤醒维护线程，按活跃 SQL 表自动封存、合并小块并尝试非阻塞安全 GC；停机通知并等待线程退出。
- Fixed：单表封存或合并的确定读取错误停止维护线程但不使 SQL 引擎停机；预算不足跳过，目录枚举、GC 非繁忙错误、持久 ID 预留失败及未知提交结果停止引擎。
- Changed：合并同快照中存活的冷块版本，原子校验行头、位置及目录代次后替换块；全死块只摘除目录，旧对象交由保护快照和持久根的 GC 回收。
- Validation：真实 RocksDB 定向覆盖自动封存、SQL 修改及重开、持有读写事务时停机、合并冲突、旧快照、全死块、物理回收及发布前后进程强杀；`make inventory`、格式、严格 Clippy 和 `RUST_TEST_THREADS=1 make check` 通过。并行首轮索引恢复超时及维护错误分级回归均已定位并在单线程重跑通过，日志见本轮协调目录。
- Limitations：旧表缺失热索引时单轮最多扫描 16,384 个历史位置且每轮从头开始，超过该范围的热行可能长期不能自动封存；合并受行、字节和目录预算约束；真实断电和满盘未验收，不提升 MO 完整兼容声明。

### 2026-11-27 — 非阻塞列维护基础接口、列式自增与主键更新（第十二轮合流）

- Added：新增 `Database::try_begin_write`、`try_column_gc_phase`、`try_reclaim_unreachable_objects`，以及 `select_hot_candidates` 有界热行分页选择与 `try_auto_seal_table` 单表非阻塞封存入口（保留既有快照、持久根、未决封存租约与 WAL 同步保护）。
- Added/Fixed：候选列式表支持 `AUTO_INCREMENT` 自增主键（含 `LOAD`、显式插值推进、`TRUNCATE` 重建序列与溢出边界）与主键 `UPDATE`（含单/复合主键、封存冷块、链式挪位、交换、`1062` 原子回滚及跨溢写片段）；列式 `ALTER TABLE` / `CREATE INDEX` / `DROP INDEX` 明确返回 1235，`DROP TABLE`/`DROP DATABASE` 跳过旧 `ROWS`/索引范围。
- Validation：合流后通过完整 `make check`（Python、格式、严格 Clippy、Rust 全量测试、release 构建、Go race/vet 与版本检查）及 `make inventory`（无模块依赖环）。
- Limitations：后台维护线程、列块合并与崩溃恢复留待第十三轮接入；单表封存旧表位置扫描目前单轮上限 16,384 条；列式二级索引、外键、并发写及真实断电/满盘尚未完成。

### 2026-11-27 — MOBJ v2 尾目录、格式 84/85 热行 v2 门禁、安全物理 GC 与私有片段下沉（第十轮合流）

- Added：`.mobj` v2 尾部目录索引（按目录槽号 O(1) 定位并校验单列，保留 v1 兼容读）；`ReadTransaction` 物理快照水位登记、未决封存 RAII 租约及两阶段排他安全对象回收（WAL 同步后再判定并删除不可达已退役/孤儿 `.mobj`）。
- Changed：新列库启用格式 85 默认写 `MLAY v2` 紧凑二进制热行与 `MOBJ v2` 尾目录对象，已有格式 84 保持 v1 写入与旧 reader 兼容；将 `FragmentRef`、`MWRT` v2 编解码及 `PrivateWrites` 缓冲与保存点状态下沉到 `column_buffer`（零模块依赖环）。
- Validation：合流后通过完整 `make check`（Python 检查、格式、严格 Clippy、Rust 全量测试、release 构建、Go race/vet 与版本检查）与 `make inventory`（无模块依赖环）。
- Limitations：GC 在存在活动读快照或持久根时返回 `WouldBlock` 暂停；无后台自动封存、块合并或调度；SQL 大事务流式溢写提交入口尚未接通 `engine.rs::commit_sql_write`；满盘与真实断电未验证。

### 2026-11-27 — 列批扫描、多类型复合主键与冷热分离存储（第九轮合流）

- Added：候选列布局支持现有列格式的非主键字段类型以及标量复合主键；点查和事务写集使用组合排序键，部分主键前缀暂以扫描复验。新表维护快照一致的活跃热行索引，新增热行紧凑二进制 v2 编解码候选（默认仍写 v1 JSON）。
- Changed：列式聚合和 JOIN 批探测复用列引擎类型化批扫描，单表聚合和 JOIN 叶子过滤的精确整数比较可按列统计保守裁剪；列式 RC 写入显式保持排他。封存冲突改为按候选行及目录代次检查，旧表继续兼容位置扫描；标准服务新对象根与 `mors.rocks` 平级（`<data>/column-objects`），已有旧根继续沿用。
- Fixed：`BIGINT UNSIGNED` 与较窄无符号整数的 JOIN 采用通用比较，避免内部值表示不同时主键探测报错或哈希漏匹配。合流更新两处跨树测试断言以覆盖新表活跃热索引绕过历史位置、旧表回退预算限制及新服务对象根路径。
- Validation：合流后通过完整 `make check`（Python 测试、格式、严格 Clippy、Rust 全量测试、release 构建、Go race/vet 和版本检查）与 `make inventory`（无模块依赖环）。
- Limitations：`column_access` 门禁及部分持久写管线重复仍在；旧表尚无热索引迁移；热行 v2 默认写入待格式 84/85 升级门禁；`.mobj` 尾索引、活跃快照安全 GC 和大事务溢写待下一轮接入；主键变更、列式二级索引、外键、自增未支持；满盘和真实断电未验证。

### 2026-11-27 — 列服务启动与安装保护

- Fixed：所有入口校验服务标记，拒绝默认入口绕过和非空无格式库误初始化；候选启动校验持久列目录及已发布对象；首次安装前同步文件及子目录。
- Changed：明确发布事务 ID 只能用于同一逻辑事务重试，已提交重试丢弃完整暂存事务。
- Validation：服务初始化定向 7 项、列引擎定向 94 项、Go race、严格 Clippy 和完整 `make check` 通过；完整日志与忽略项见本轮 service-guard 交付记录。
- Limitations：启动校验逐列读取且单列上限 16 MiB，启动 IO 随发布数据量增长；未声明真实断电或满盘恢复已验证。

### 2026-11-27 — 列式 SQL、事务与读取修复候选

- Changed/Fixed：列式读取预算和确定的提交拒绝不再使引擎停机；未知提交保留事务 ID 并停机。点更新和删除复用已匹配行，聚合、JOIN、预处理写入及只读元数据接入列路径；自动提交的 DROP 和 TRUNCATE 保留旧身份数据供活动快照使用。逻辑保存点不再提前抢占写锁，嵌套释放回收原生保存点。投影读取和 Int32 统计裁剪按需执行。
- Validation：RocksDB SQL 会话覆盖预算、提交拒绝及未知提交、2000 次保存点、聚合、JOIN、预处理、DDL、快照与重开；最终 `make check`（Rust 1,302 通过、Go race、严格 Clippy、Python、inventory）通过，详见本轮 txn-sql 交付记录及合流验证。
- Limitations：历史注册列式表的生命周期 DDL 与显式事务内列式生命周期 DDL 仍拒绝；旧列目录及对象不回收。单表 `EXPLAIN SELECT` 限无过滤及其他子句的列式投影，聚合等计划仍拒绝；尚不声明完整 SQL 兼容或持久恢复完成。

### 2026-11-27 — 主工作树与开发工作树流程

- Changed：主工作树使用本地 `main`。每项开发在独立工作树完成并验证，合回 `main` 后清理开发工作树。
- Validation：核对工作树指南与本地 Git 分支及合并状态。本次仅更新开发文档。

### 2026-11-27 — 标准服务挂载卷初始化修复

- Fixed：在数据目录原位初始化，由 Rust 存储 owner 在卷内原子安装首次 RocksDB 创建，由事务选择和保存新库列布局，bootstrap 成功后才打开监听；旧格式仍按原布局打开。
- Validation：本机与同 UID 容器在父目录不可写、数据目录可写时验证首次启动、授权失败重试、重开和 MySQL 读写；本机另验证旧库读写。Rust 创建及授权事务故障注入与强杀重试、Go 全量 race、release Clippy、代码清单通过；完整 `make check` 因共享磁盘空间不足中止，未完成。
- Limitations：已有目标缺失 CURRENT 时保留损坏拒绝，异常中断可能留下未引用的私有子目录；未验证真实断电及满盘。

### 2026-11-27 — 标准 MySQL 服务合入列式事务

- Changed：合流服务启用和列式事务，自动提交和显式事务使用同一提交入口；格式辅助函数只有测试调用，移出生产编译。
- Validation：标准服务重启回归覆盖事务提交、保存点、更新和断开回滚。合流构建的完整检查单独记录。
- Limitations：候选表限单整型主键，后台自动封存、对象回收和完整 SQL 兼容仍待验收。

### 2026-11-27 — 标准服务列布局接线候选

- Changed：标准服务新建库和已标记候选库按持久格式启用列布局，旧库保持原路由；新库及首次授权在私有目录完成后原子发布，保留事务隔离配置。
- Validation：真实 MySQL 客户端覆盖建表、自动提交插入、扫描、点查、重复键、断开及重启；只读物理检查确认目录、热行、索引及旧 ROWS 空。旧库客户端读写及初始化时强杀后重试通过；服务 Go race 测试和 Python 3.12 的 24 项测试通过。
- Limitations：仅单整型主键候选路径，显式事务插入和其他未接入路径不支持；完整事务、对象恢复、崩溃持久性及 MO 兼容未验收。`make check` 和 `make inventory` 因基线 `storage -> rocks -> storage` 依赖环失败。

### 2026-11-27 — 列布局显式事务恢复验证

- Added：显式 INSERT 事务在发布前注入故障，以及发布前和 COMMIT 返回后子进程强杀的真实 RocksDB 会话测试。
- Validation：故障和强杀重开检查 SQL 扫描、点查、列行、索引、提交水位及旧 ROWS；发布前无新记录，提交后只保留已提交行，保存点回滚行不出现。
- Limitations：测试时点不覆盖底层提交结果未知、满盘、真实断电或所有对象发布故障；默认格式门禁不变。

### 2026-11-27 — SQL 列布局更新、删除和导入候选

- Added：受控列布局使用同一事务私有写集支持普通 UPDATE 非主键列、DELETE 和 LOAD DATA LOCAL，自动提交及显式事务均通过 Publisher 发布；封存对象上的旧行可被覆盖或删除。
- Validation：真实 RocksDB SQL 会话覆盖保存点、失败语句、跨批次重复、读己之写、权限、旧 ROWS 缺失、封存及重开；原行布局 LOAD 回归及本轮检查结果见交付日志。
- Limitations：仅受控单整型主键表，其他 LOAD 来源、主键更新、多表变更、外键、独立大事务溢写和完整 SQL/故障恢复验收尚不支持或尚未验证；显式事务内建列式表及保存点期间临时表和其他持久变更仍拒绝，默认 Engine 继续拒绝格式 84。

### 2026-11-27 — SQL 列布局显式 INSERT 事务候选

- Added：受控候选 Engine 将普通 INSERT 暂存在有界私有写集，同事务扫描和点查可读；自动提交与显式 COMMIT 共用 Publisher，在原生事务中发布行、主键索引和提交水位。
- Changed：语句失败、ROLLBACK 和 SQL 保存点回滚同时撤销原生写入与私有行；同名保存点替换旧名称。
- Validation：真实 RocksDB SQL 会话定向测试覆盖读己之写、RC/RR 跨会话可见性、重复键、保存点、回滚、旧 ROWS 缺失及正常重开；完整门禁结果见本轮日志。
- Limitations：默认 Engine 仍拒绝格式 84；显式事务内创建列式表、保存点期间临时表和非 INSERT 持久变更均拒绝，私有写集有界且无溢写，UPDATE、DELETE、LOAD 及完整崩溃恢复尚未验收。

### 2026-11-27 — SQL 列布局受控候选

- Added：显式候选 Engine 的单整型主键表支持普通 SQL 建表、自动提交 INSERT VALUES、扫描和主键点查；目录与行、索引分别在原生 SQL 事务中原子发布。
- Fixed：事务暂存类型不再造成存储模块依赖环。
- Fixed：外键依赖检查仅检查受控列表的 Schema，避免同库列表使既有行表更新和外键级联被误拒绝。
- Validation：真实 RocksDB 定向 SQL 回归覆盖新目录、热行、主键索引、旧行键缺失、重复键、权限、RC/RR 读快照、跨会话、正常重开和 SQL 提交后进程强杀重开；内部维护入口封存 SQL 写入的行后，SQL 扫描和点查及正常重开通过。完整恢复及产品门禁仍待验证。
- Limitations：默认 Engine 仍拒绝格式 84；显式写事务、其他变更和未接通查询路径不属于已验证范围。

### 2026-11-26 — 列对象发布候选

- Changed：封存候选在发布事务外编码并持久化不可变对象，目录以带版本和校验的范围引用定位列；原事务继续校验代次、表令牌和行版本，并原子提交目录、位置及水位。已有 MCOL 记录按旧格式读取；未知或损坏引用明确报错。
- Added：数据库持有专用对象目录，同一读视图可查询事务结果并核对目录；对象 ID 复用全库唯一的持久块 ID。旧热行保留，失败的对象不回收。
- Validation：合入对象 I/O 后列引擎定向 77 项通过，包含临时 RocksDB 中对象发布前后进程杀死、重开和缺失或损坏时报错；`make check` 在共同基线的 6 个列格式未使用项的严格 Clippy 报错处停止，后续门禁未执行。
- Limitations：对象 GC、真实 SQL、SQL 历史及约束、完整故障恢复和性能对比尚未验收。格式 84 保持关闭，不声明产品兼容能力提升。对象写入包括临时文件、同步及校验读，可能产生额外磁盘压力；失败预留 ID 留空号。

### 2026-11-26 — 不可变列对象 I/O 候选

- Added：独立本地对象目录按块和列持有 MCOL 字节，提供带身份、范围与 CRC 的引用、按需投影读取、预算检查、重开和不可覆盖的原子安装；相同对象内容可幂等重试。
- Validation：对象定向测试 6 项通过，含投影、重开、损坏及并发。独立进程文件大小限制触发写入中断，正式对象名未出现。格式和代码清单通过，本候选的 `make check` 在严格 Clippy 处停止。
- Limitations：此接口尚未接入列目录发布或真实 SQL；格式 84 仍关闭。正式持久化声明、跨进程故障恢复和性能验收须在合流后完成。对象目录创建及父目录持久化由调用方负责。

### 2026-11-26 — SQL 列布局回退保护（候选）

- Changed：SQL 绑定持久表目录时按实际来源租户和表身份检查权威列布局标记；尚未接通的列布局明确拒绝，未知标记按存储损坏处理，避免通过该入口静默读取旧行。`DROP DATABASE` 在范围删除前检查其持久表，防止绕过此保护。
- Validation：列相关定向 70 项通过，包括 SQL 行、LOCAL LOAD、显式事务和数据库删除的拒绝及重开回读。`make check` 的 24 项 Python 测试和格式通过，严格 Clippy 因基线列格式的 6 项未使用生产代码失败；完整证据及其余回归见本轮 SQL lane `RESULT.md`。
- Limitations：这是接线前的局部保护，其他直接访问旧行的路径尚待覆盖；正常 SQL 仍不能创建或写入权威列布局，格式 84 未开放，不增加兼容能力。

### 2026-11-26 — 列引擎事务工作区归并候选

- Changed：私有片段记录原始已提交行版本，按行有界归并内存和跨片段的末态，同一提交序每行只发布一次；插后删跳过发布，保存点和读取保留墓碑。新增同快照可见行版本定位接口。
- Validation：列写定向 14 项和列相关回归 72 项通过，覆盖 RocksDB 片段、回退、版本冲突、旧键屏蔽、注入失败和重开。`make check` 通过 24 项 Python 测试及格式检查，因既有列格式未使用项的严格 Clippy 错误停止，后续门禁未执行。
- Limitations：这些仍是内部候选，SQL Session、约束、读己之写和新表写事务视图需合流接线；格式 84 未开放。归并内存按输入预算限制；缺少原始版本的旧版私有片段明确拒绝，普通旧库布局不受影响；尚无大事务分段发布或真实新 SQL 与故障恢复验收。

### 2026-11-26 — 列引擎行身份与私有覆盖（候选）

- Changed：列扫描可返回与批次逐行对齐的 RowId 和已提交基版本，按事务最终写集覆盖热行及封存行；点查复用同一视图和残余谓词，旧 DataBatch 入口保持可用。块解码和输出批次计入局部预算。
- Validation：列引擎定向 70 项通过，真实 RocksDB 合成库覆盖封存、热行更新、私有覆盖与墓碑、旧快照、裁剪、投影、点扫一致和预算拒绝。格式、代码清单通过；`make check` 通过 Python 测试及格式，遇到既有列格式 dead-code 后停止。
- Limitations：SQL 尚未接线；点查目前扫描布局。跨事务输入、分页、元数据和调用方批次的统一预算及分页取消尚需合流；未开放格式 84 或声明对外兼容能力提升。

### 2026-11-26 — 列引擎初始化复用 SQL 写事务（候选）

- Changed：列引擎 MVCC 元数据初始化可借用调用方持有的原生写事务，避免重新获取写租约，并允许随该事务一起提交或回滚；原 `Publisher::open` 继续自行初始化并提交。
- Validation：真实 SQL Session 的写事务提交、回滚及重开定向测试 1 项和列 MVCC 回归 11 项通过。`make check` 通过 24 项 Python 测试与格式检查，因既有 Clippy 报错停止，后续门禁未运行。
- Limitations：这只是接线前置条件，普通 SQL 尚未将用户行写入新列布局，格式 84 的 Engine 安全门禁保持关闭；不改变对外兼容能力。

### 2026-11-26 — 列引擎逐列统计候选

- Added：排序封存将带稳定列 ID、Schema 版本和块行数的列统计随目录与列载荷原子发布；按身份、类型和校验信息安全使用 ZoneMap、Bloom 与 NULL 统计。
- Changed：旧目录和缺失、损坏、重复或不匹配的统计保守保留，增量、墓碑和完整残余条件继续独立求值；封存输出预算计入统计载荷。
- Validation：列相关定向 68 项、RocksDB 回归 39 项通过；临时合成库组合测试覆盖封存、扫描、重开、历史视图、旧统计目录落库重开及发布失败回滚。`make check` 在共同基线既有 Clippy 告警处停止，后续产品门禁未执行。
- Limitations：内部列引擎候选，SQL 表级路由未接线，未开放格式 84；比较裁剪仅限已证明等价的精确整数，后台 GC、真实断电、混合负载和性能未验收。

### 2026-11-26 — 列引擎严格检查候选

- Changed：收拢列扫描输入、行变更和封存预算的内部参数，固定字节夹具仅用于测试；修正严格 Clippy 的独立告警。
- Validation：本树列引擎定向 67 项和批次扫描定向 8 项通过；格式、代码清单与差异检查通过。完整 make check 仍被列格式生产待消费项的 dead_code 阻断，详见本轮 checks 交付记录。
- Limitations：真实 SQL 尚未接入新布局，生产待消费代码仍可能阻断严格 Clippy；不声明产品兼容能力提升。

### 2026-11-26 — RocksDB 列式引擎文档

- Changed：同步当前 SQL 布局、权威列布局候选、代码入口、第四轮分工和同配置性能验收条件。
- Validation：核对集成提交、定向测试与最新工作树状态，检查新增文档链接和差异格式。
- Limitations：真实 SQL 尚未启用权威列布局。严格 Clippy 阻塞完整门禁，同配置性能对比待验收。

### 2026-11-26 — 列引擎复用 SQL 读快照

- Changed：列引擎读视图可借用 SQL 会话已选定的 RocksDB 快照，在同一快照读取提交水位和目录根。保留后台调用方持有独立快照的用法。
- Validation：列引擎定向 67 项通过，含真实 SQL Session 在 REPEATABLE READ 和 READ COMMITTED 下保留或刷新原快照的交叉验证。
- Limitations：供列存路由集成使用。表级 SQL 启用、写事务读己之写和产品验收仍待接线。

### 2026-11-26 — RocksDB 列式引擎第三轮合流

- Added：私有片段和持久 ID 分配借用 SQL 权威写事务的租约。已提交热行支持点查、更新删除及有界排序封存。添加表级启用门禁及可组合的整数和 NULL 统计裁剪。
- Fixed：权威布局启用标记与表变更令牌使用不同目录子键，避免写入和封存覆盖启用状态。
- Validation：合流版本列引擎定向 66 项及 RocksDB 回归 39 项通过。组合夹具验证表级启用、写入、排序封存、扫描、更新删除和重开后仍能读取启用标记。格式、代码清单与差异检查通过。
- Limitations：真实 SQL 尚未接入新布局，格式 84 仍不能由 SQL Engine 打开。逐列统计持久绑定、旧表迁移和同配置性能验证待完成。

### 2026-11-26 — RocksDB 列式引擎第二轮合流

- Added：事务私有片段的分段持久化和保存点回退，按同一快照分页扫描目录并读取投影列，持久对象 ID 分配和表统计，复用已有快照和写事务的发布夹具。
- Fixed：列块编码的组合测试由存储层持有，保持批次模块无需依赖存储层。
- Limitations：新布局尚未接通 SQL。私有片段落盘需要复用 SQL 写事务的租约。逐列统计下推、后台封存/合并、历史回收与同配置性能待验收。

### 2026-11-26 — RocksDB 列块目录分页

- Changed：列目录根保存布局代次和块数。打开目录读取根和 Schema，按块 ID 有界获取块元数据，每页沿用同一个 RocksDB 快照。
- Validation：列存定向 39 项通过，覆盖多页顺序、发布新代次后旧游标继续读、缺失块目录报错、实际列载荷按需读取。代码清单和格式检查通过。
- Limitations：目录分页共享接口尚待 SQL 层消费。大事务片段、可恢复迁移、同配置端到端验证待合流。

### 2026-11-26 — 统一 RocksDB 列引擎发布边界

- Changed：Catalog 与 MVCC 借用同一个现有 RocksDB 事务或读视图。列引擎使用默认 Column Family 下的独立物理键前缀。发布复用已有写事务，重复事务 ID 的新尝试会丢弃。
- Fixed：打开块目录只读取元数据。列载荷按请求读取，校验预算、长度和校验和。
- Validation：列存定向 38 项、现有 RocksDB 存储定向 39 项通过。验证真实 RocksDB 的列块、目录、索引与提交记录原子发布和回滚、重开防重及惰性列读取。格式和代码清单检查通过。
- Limitations：新布局仍待真实 SQL 接线、持久片段和目录分页。完整门禁、数据库级恢复和同配置 MO 对比待合流。

### 2026-11-26 — RocksDB 列式引擎模块候选

- Added：在隔离集成分支汇集列格式及统计、有界写缓冲、版本覆盖筛选、MVCC 发布与版本化目录的局部实现。
- Validation：同一构建的列存模块定向测试 37 项通过，含 32 项新增测试和 5 项原列块回归。代码清单和格式检查通过。
- Limitations：新列引擎尚未接入 SQL。目录与发布的共享存储边界、完整扫描写入及历史回收待接线。真实 SQL、完整门禁、同配置性能对比待集成后验证。

### 2026-11-26 — RocksDB 列式引擎设计

- Changed：在 [ADR 0178](docs/adr/0178-rocksdb-column-engine.md) 记录权威列块、事务可见性、原子发布、目录统计、合并回收及迁移契约。同步架构、目录职责和五模块并行计划。
- Validation：核对固定 MO 源码与仓库文档链接。能力状态保持待实现及验收。

### 2026-11-26 — SQL 统一使用 RocksDB

- Changed：默认构建、容器、实验和测试统一使用 RocksDB，移除运行时 redb 依赖和双后端分支。
- Fixed：容器构建包含 RocksDB 保存点适配源码。合流回归覆盖 PITR 语句回滚保留既有目录前像，以及服务器文件 LOAD 读取尾部列清单中的会话变量。
- Compatibility：已有 RocksDB 主库、序列和保存结果的物理布局保持原样。旧 redb 目录拒绝打开，保留原数据。主库缓存变量为 `MORS_ROCKSDB_CACHE_MIB`。

### 2026-11-26 — 双后端物理验证夹具

- Fixed：格式版本、目录、授权、租户、历史损坏和大范围清理等集成夹具按选定后端读取或注入对应的物理数据；保留 redb 的原始断言，在 RocksDB 上检查实际表标记、键和值。全文倒排和格式门禁的原有 redb 测试也覆盖 RocksDB。
- Validation：两种后端的受影响测试目标、格式和清单检查见 rocks-gate 交付记录；中间失败及其修复保留原始日志。
- Limitations：依赖旧版读取器的测试仍按原条件忽略；双后端完整 `make check`、真实 MySQL 客户端和官方回放按 GG 的串行资源排期执行，未通过完整门禁前不据此声明产品兼容能力提升。
### 2026-11-26 — RC 主键锁的表达式与合取谓词

- Fixed：Rocks RC 主键点写的非唯一列赋值允许表达式；唯一键仍须提前确定并持锁。合取谓词保留可证明的主键锁范围，不可识别的条件不扩大该范围。
- Validation：双后端定向和具体限制见事务模块交付记录。
- Limitations：范围仍是保守上界，不按非主键过滤结果逐行加锁；无主键条件及无法提前确定唯一键的表达式继续排他。

### 2026-11-26 — Rocks 写语句检查点与 VARCHAR 唯一键并发（候选）

- Fixed：显式 Rocks 写事务对原生写批、列块提示和 PITR Pending 建立语句边界，失败时联合回退；成功释放嵌套保存点。RC 主键点写支持单列 VARCHAR 唯一索引的规范键锁。
- Changed：保留现用 Apache-2.0 rocksdb 0.25.0 绑定源码，补充对固定 RocksDB 事务 `PopSavePoint` 的内部适配。
- Validation：Rocks 受控取消、Go context 超时取消、真实 MySQL 并发与重开探针通过；pristine 官方 select_for_update 整文件仍有失败，精确结果及门禁见事务模块 RESULT。
- Limitations：不实现通用事务溢写或 redb 多语句检查点；表达式及非主键谓词的部分并发写仍保守排他，不声明完整 MO 兼容。

### 2026-11-26 — RC 共享写的表级列块检查

- Fixed：Rocks READ COMMITTED 主键点写按目标表当前视图检查列块，避免其他表的列块布局使无块表的异键写入互相阻塞；目标表有块时继续排他。
- Validation：本轮定向、真实 MySQL 和恢复证据与未通过项见事务模块交付记录。
- Limitations：不改变有块表的写入并发，不实现普通 DML 工作区溢写，也不声明完整 MO 事务兼容。
### 2026-11-26 — LOAD 文本变量列和 LOCAL 字段数

- Added：文本 LOAD 的列清单可混排表列和 `@` 用户变量，按输入字段顺序分发；成功后会话可读取最后一行的变量值，失败不发布变量值，显式事务回滚表写入但不回滚会话变量。LOCAL 与服务器文件共用文本解析。
- Fixed：LOCAL 文本导入按固定 MO 的 external reader 忽略严格模式字段数检查；服务器文件仍沿用会话严格模式。
- Validation：redb 真实 mysql 客户端和内核定向测试通过；pristine 官方 `load_data.sql` 同后端由 226 通过/137 失败/2 忽略变为 250 通过/113 失败/2 忽略，指定的十条 LOCAL 语句通过。完整门禁未运行。
- Limitations：固定 MO 的变量列源码标记为跳过字段，未确认其会话变量赋值；本实现赋值是本轮明确需求，不能声明与 MO 该行为一致。LOAD `SET`、纯变量列及 Parquet 变量列仍拒绝，Rocks 新源码与事务提交阶段取消尚待合流验证，其他 LOAD 兼容差异仍在。

### 2026-11-26 — 客户端文本 LOAD（部分验收）

- Added：MySQL LOCAL 能力协商与客户端分包接收，使用有界流和已有文本解析、写事务及 generation 暂存；空包完成，断连和取消作为错误。可通过 `--disable-local-infile` 禁用。ABI 增至 14.1。
- Changed：官方回放器增加显式 `--allow-local-infile`，供隔离测试器向其自行启动的临时服务上传夹具，并将开关写入回放清单。
- Fixed：LOCAL Parquet 拒绝诊断按固定 MO 用例对齐。
- Validation：redb 和 Rocks 临时服务的真实 mysql 流、能力关闭、事务回滚、输入断开、上传中服务上下文取消及 6 MiB 多记录通过；Rocks 上 256 MiB wire 预算越界拒绝且无残留。pristine 官方回放的指定 LOCAL Parquet 用例通过，指定 LOCAL CSV 语句均失败；完整结果见本轮 local-load RESULT。
- Limitations：LOCAL 仅支持既有文本选项，Parquet 及变量列拒绝；`local_infile` 系统变量未实现。输入总 wire 预算 256 MiB，字符串转换有既有 4 MiB 限额，单条记录及非流式目标仍有既有 16 MiB 预算；官方 CSV 默认严格模式字段数差异、合流后的提交阶段取消原子性和完整门禁仍待验收。
### 2026-11-26 — 持久视图的精确数值算术

- Fixed：普通视图中绑定为 DECIMAL 的加减乘除复用既有 SELECT 绑定和数值执行器，保存 bound 定义及其结果类型；其他旧视图限制继续检查。
- Validation：redb 定向测试和临时 loopback MySQL 客户端覆盖大整数部分、刻度、NULL、负数、溢出、嵌套、CTE、聚合与重开；定向测试另覆盖减法的正反操作数。官方 numeric 原文件 9/9，DECIMAL 主文件 520/62/8，派生视图文件 126/21/0（通过/失败/忽略）。
- Limitations：普通查询裸小数字面量仍可能走浮点；不扩展 DECIMAL 转换或其他视图形状。Rocks、旧 reader 和完整门禁尚待验收。
### 2026-11-26 — 批量 MARK 与外部 JOIN 输出

- Changed：只读分组的顶层 IN / NOT IN 对直接整数列使用批 MARK；支持已有安全整数相关组、复合相关键和残余，保留空集、NULL 和重复语义，其他形态回退行路径。
- Changed：外部 INNER JOIN 的行式分区输出可经最多 64 KiB 的独立有界缓冲接入批算子链；单行过大时在结果输出前回退既有行式外部路径。
- Validation：双后端定向及实际算子日志以本轮 RESULT 为准；官方载荷与完整门禁等待排期。
- Limitations：尚无通用批 MARK、列格式直接 spill、统一请求内存预算或完整 MO 兼容；列 NDV 不持久化。

### 2026-11-26 — 批量相关存在性与有界探测侧 NDV

- Changed：只读分组的 WHERE 顶层 EXISTS / NOT EXISTS 可从存储或 INNER JOIN 的列批按相关键探测有界哈希表，对命中组复验相关残余；不支持或预算不足时回退原行路径。NOT IN 保持既有三值 MARK 路径。
- Changed：对完整统计且不超过 1024 行的无过滤整数探测叶，在同一只读快照扫描一次去重键，结合实际构建键数按 0.1 阈值决定运行时过滤；其他情况继续原估计。
- Validation：测试与实际后端、官方回放范围以本轮 RESULT 为准。
- Limitations：不支持通用批 MARK、非分组出口、全部子查询形状或批 spill；NDV 不持久化，不对截断前缀外推，完整官方数据和服务门禁尚待验收。

### 2026-11-26 — JOIN 探测叶过滤

- Changed：只读哈希 INNER JOIN 的存储探测叶支持携带简单确定性下推谓词；批量扫描和键匹配后，以既有类型化求值器过滤受支持的批行，其他谓词使用原行求值器，再复验完整 ON；外连接沿用原有路径。
- Changed：运行时过滤执行判定使用实际哈希构建后的非 NULL 去重键数；探测端继续使用既有行数估计，无统计时保留原回退。
- Validation：redb 和 rocks-sql 定向 SQL 对照覆盖批扫描、过滤、重复和 NULL；同组 JOIN→派生表→GROUP、预算回退及写事务守护通过。官方数据用例和完整门禁尚待验收，见本轮交付记录。
- Limitations：类型化谓词仅在匹配键的批行上求值；不支持的谓词按行求值，复杂或易变表达式、写事务和不满足预算的输入继续回退；未实现探测列 NDV、通用批量 SEMI/ANTI 或完整 MO 算子链。
### 2026-11-26 — FULLTEXT json_value 与评分候选

- Added：JSON 或文本 JSON 列的 `json_value` 叶值匹配，以及独立建索引和普通持久建表内联索引的事务性倒排候选；多列限不依赖位置的布尔查询。
- Changed：完成标记可用且预算允许时从 posting 重建评分语料统计；其余情况回退原行扫描。
- Validation：redb FULLTEXT 集中测试 22 项通过，包含多列、事务回滚、重开及 default/json_value 倒排路径反证；redb 故障注入和进程强杀覆盖回填与更新的提交前后边界。真实 MySQL CLI 查询 json_value，MySQL 协议探针覆盖评分、回滚、提交后强杀和重开；完整门禁、Rocks 和官方回放尚未完成。
- Limitations：候选未验收；多列 json_value 自然语言和短语、CLONE/临时表的倒排构建及部分 UTF-8 截断未实现。统计查询期从 posting 归并，可能回退基础表扫描；旧 reader 和跨模块格式/写入合流尚未验证。事务模块已复现普通写入后取消仍残留写集，全文共同写入口须联合复验。
- Changed：在兼容记录补全固定 MO 查询期从索引聚合文档数、长度和词频的源码证据与 Rust 对照；不引入新磁盘格式。
- Validation：rocks-sql FULLTEXT 定向测试 20 项通过（含双 parser 的倒排路径反证）；真实 mysql CLI 覆盖两种 parser 的 TF-IDF/BM25、回滚及提交后强杀重开。pristine 官方 jsonvalue.sql 为 37 通过 / 1 失败（多列短语拒绝）；membership 和 pushdown 原例通过，其他官方原例有失败及大表超时，详见兼容记录。完整门禁及跨模块取消联测仍未完成。
### 2026-11-26 — Rocks 数据库 PITR 有界候选

- Added：记录事务化目录前像与策略目录基线，仅在历史和当前目录、表身份及受支持形状均一致时恢复数据库内各表；旧策略以迁移提交时点建立新基线。
- Validation：Rocks 定向、模拟 v5→v7 的迁移及目录写入故障/强杀、真实 MySQL 的基线旧库升级和旧 reader 拒绝；redb 无主键 SQL 守护通过。完整官方回放和合流验收尚未通过。
- Limitations：不重建发生变化的数据库对象、schema、权限或复杂依赖；PITR 历史不 GC，transactions 取消原子性和 branches v84 互操作须在合流树验证。

### 2026-11-26 — Rocks 无主键表 PITR 候选

- Added：受限普通无主键表使用表内物理行键保存 PITR 前像，旧层级策略在启动迁移时从真实提交点登记受支持表。
- Fixed：重复 PITR 名称及目标的错误文本按固定 MO 入口对齐。
- Validation：Rocks 定向测试、模拟 v5 故障注入及强杀迁移、真实 MySQL 临时服务窄测结果保存在任务回执；官方原文件和完整验收未通过或未完成。
- Limitations：数据库整体恢复、历史 schema 和 GC 未实现；旧二进制升级未实测，事务取消回滚和 branches 联合身份须在合流后验证。

### 2026-11-26 — 合流验证候选

- Changed：合并 SQL 装载、事务、优化器、列批和溢写、检索、数据分支与 PITR。JOIN 的 DATE 运行时范围裁剪覆盖列批探测，并保留外连接的探测输入；全文 JOIN 保留原始来源绑定。
- Changed：显式事务内的 CTE 检查与分段 LOAD 共享同一写路径。PITR 与分段写使用同一原生保存点 owner，PITR 历史与提交共享同步顺序，分支检查读取 v81/v83 边。
- Validation：合流回归覆盖 v83 分支与绑定视图的两种升级次序，以及共享提交遇到重复和回拨物理时钟时的逻辑时间。
- Fixed：PITR 保存点回退移除重复测试时钟引用，策略创建参数按字段传递。
- Fixed：依据固定 MO 的类型定义与 MySQL 元数据，更新普通查询和预处理查询的 TO_BASE64 返回类型断言为 TEXT，保留其他元数据和返回值断言。
- Validation：按固定 MO 源码和实例结果，验证 ANY_VALUE 经持久视图读取，保留非法嵌套聚合断言。MO 支持视图内 DECIMAL 算术，Rust 仍返回 1235，测试记录该限制。
- Fixed：普通租户直接读系统 PITR 目录沿用表不可见的 1146 诊断。非递归 CTE 与 UNNEST 联用测试按照固定 MO 的实际展开结果验证。
- Validation：各模块结果归档在对应交付记录，合流工程与官方用例验收另行记录。旧版容器计时只适用于相应冻结版本。

### 2026-11-26 — 普通文本 LOAD DOUBLE

- Fixed：普通无精度 DOUBLE 在文本 LOAD 中按有限十进制整字段解析，沿用既有列映射及写入路径。
- Validation：双后端文本 LOAD 和批处理守护、严格 Clippy、真实 MySQL 合成输入通过；原始主文件 222 通过、141 失败、2 忽略，详见 backend-check RESULT。
- Limitations：只接受无精度 DOUBLE 的有限十进制子集；非有限、十六进制、下划线和非零下溢到零明确拒绝，与 Go ParseFloat 支持范围不同。固定精度路径不变，OUTFILE 保持拒绝；完整门禁未运行。

### 2026-11-26 — 非严格文本 LOAD 字段数

- Fixed：会话不含 STRICT_TRANS_TABLES 时，文本 LOAD 将缺失的映射字段置 NULL、忽略多余字段；显式空字段仍按原类型和并行规则转换。
- Validation：双后端、真实 MySQL 与原始官方文件结果见 backend-check RESULT。
- Limitations：LOCAL、STRICT 子句、其他 sql_mode 和 OUTFILE 未因此支持；NOT NULL 等约束仍由既有写入路径检查，完整门禁未运行。

### 2026-11-26 — 文本 LOAD 格式子句后的目标列

- Fixed：支持在文本 LOAD 的 FIELDS、LINES 和 IGNORE 后声明目标列，复用现有列映射、权限、默认值和事务路径；变量列继续明确拒绝。
- Validation：双后端文本 LOAD、授权和回滚测试及官方文件回放见 backend-check RESULT。
- Limitations：非严格模式缺失字段、变量列和 SET 等形态仍未实现；OUTFILE 保持拒绝。完整门禁未运行。

### 2026-11-26 — OUTFILE 拒绝路径守护

- Changed：为尚未实现的 `SELECT INTO OUTFILE` 增加拒绝及文件无副作用测试，覆盖持有 SELECT 权限的用户、无权来源和不同租户，以及现有文件、路径穿越和符号链接。
- Validation：两种后端的定向测试和 Clippy 结果见 backend-check RESULT；干净 tester 回放官方 `stage/export_format.sql` 为 22 通过、79 失败，0 忽略。
- Limitations：本树尚无可复用的租户文件写入边界，OUTFILE 仍明确拒绝；没有实现导出、文件权限、CSV 写入或部分文件生命周期。完整门禁未运行。

### 2026-11-26 — 文本 LOAD 空数值转换

- Fixed：文本 LOAD 按目标列类型裁剪非文本字段，串行空数值转 NULL，显式请求并行时空数值转零；显式 NULL、文本空串及既有赋值、权限和事务约束保持原路径。
- Validation：Rocks 文本 LOAD 13 项、redb 6 项通过，两后端并行批处理守护通过。干净官方 tester 上 `issue_24211.sql` 为 11/11，`load_data.sql` 为 210 通过、153 失败、2 忽略；Parquet 文件为 142 通过、46 失败。前后结果和构建证据见 backend-check RESULT。
- Limitations：仍严格检查列数，未实现非严格缺失列、LOCAL、自定义 NULL 映射及 MO 的独立空数值配置；OUTFILE 和其他 LOAD 差异未完成。未运行完整门禁。

### 2026-11-26 — 文本 LOAD 的 CSV 逻辑记录

- Fixed：文本导入按带引号的逻辑记录分批，处理字段内分隔符、换行、双引号及默认转义；`IGNORE n LINES` 跳过完整记录，保持 NULL 与空串区分。单条记录预算及原事务、权限路径不变。
- Validation：Rocks 11 项、redb 4 项文本 LOAD 测试通过；真实 Rocks 服务回放官方 LOAD 文件 201 通过、162 失败、2 忽略，同一二进制的 TPC-H 37 文件 1305/1305。详细证据见 backend-check RESULT。
- Limitations：类型转换、OUTFILE 及其他文本选项未完成；TPC-H 原目录不含 LOAD，不能单独验证导入。未运行完整门禁。

### 2026-11-26 — 保存查询结果路径与 CTE

- Fixed：成功的零行 SELECT 保存空结果路径；WITH 后的首个保存标记生效，读取时复核展开后来源表及嵌套结果权限。Rocks 测试直接检查活动 sidecar，保留损坏、版本和租户清理检查。
- Validation：Rocks 与 redb 的 `query_results` 各 11 项通过；同一 Rocks 候选以官方 tester 回放 `benchmark/tpch` 37 文件 1305/1305。构建与逐文件证据见 backend-check RESULT。
- Limitations：官方 `query_result` 两文件各 38 项失败，`save_query_result` 文件 16 项失败；未运行完整门禁。未声明所有嵌套 WITH 或 MO 文件格式兼容。

### 2026-11-26 — 派生表视图测试对齐

- Fixed：依据 MO 原始视图用例，将派生表视图的过时拒绝断言改为创建、读取和列元数据检查；保留其他非法形态的拒绝，并验证定义者与调用者权限及重启。
- Validation：Rocks 和 redb 的派生表测试结果见本阶段 RESULT；官方 COUNT 视图片段使用合成行对照原结果。
- Limitations：未执行官方完整文件或项目聚合门禁，不据此声明完整 MO 视图兼容。

### 2026-11-26 — 事务相关物理夹具续验

- Fixed：权限缓存、发布订阅和自增序列槽测试检查或损坏活动 Rocks 存储，保留原 redb 路径、版本行为和故障断言。
- Validation：两种后端的定向测试及损坏、回滚和重启结果见本阶段 RESULT。
- Limitations：历史 reader 需要外部二进制；完整聚合门禁及派生表视图测试的契约差异待协调者和 SQL owner 处理。

### 2026-11-26 — 数据库授权与类型物理测试续验

- Fixed：数据库授权、显示与删除授权及扩展授权测试在 Rocks SQL 下破坏活动后端的原记录；日期、日期时间和小数的版本检查读取活动后端，保留原 redb 夹具与历史 reader 路径。
- Validation：两种后端的定向测试、损坏拒绝和小数回滚恢复结果见本阶段 RESULT。
- Limitations：历史 reader 需外部二进制；完整门禁及 20 万行 CLONE 用例仍待协调者在资源充足时验收。

### 2026-11-26 — 物理测试续验

- Changed：Unicode 恢复测试保留子进程标准错误，并在异常时报告退出状态及输出，便于区分进程异常与恢复失败；原检查和超时不变。
- Fixed：外键、权限、引导元数据和旧格式损坏测试访问活动存储；序列库缺失、身份、版本和损坏检查覆盖实际 Rocks 序列库，并保留原 redb 夹具。版本读取和 CLONE/LIKE 目录检查复用活动后端的物理检查 helper。
- Validation：独占构件目录下的恢复与后端测试结果见本阶段 RESULT。
- Limitations：完整 Rocks 门禁及间歇性子进程异常的根因以本阶段 RESULT 为准。

### 2026-11-26 — 活动存储的账户物理测试

- Fixed：账户授权、管理权限、目录和删除测试以及列调整的版本与索引损坏测试在 Rocks SQL 下直接检查和破坏实际 RocksDB，保留 redb 历史夹具及损坏拒绝断言，并单独检查当前版本的非法授权位和租户数据的物理清理。
- Validation：两种后端的账户授权和目录定向结果及项目门禁见本阶段 RESULT；旧 reader 测试仍需提供对应历史二进制。
- Limitations：其他集成测试中对 redb 的物理访问尚需逐项分类和验证，本次不改变生产存储或兼容声明。

### 2026-11-26 — 暂存代后的列块提示

- Fixed：成功暂存 generation 后清除事务内陈旧的列块布局和范围提示，避免后续行写漏掉新代的列块失效。
- Validation：见事务交付记录；通用语句 checkpoint 与普通事务溢写仍未实现。

### 2026-11-26 — Rocks 原生保存点深度

- Changed：generation 暂存通过写事务 owner 记录 Rocks 保存点深度，原生外层边界可逐层回退成功暂存留下的内层保存点。
- Validation：嵌套暂存、暂存中故障、外部不可见和提交后重开等验证及其限制见事务交付记录。
- Limitations：成功保存点仍保留到事务结束；该机制不恢复 PITR、列块或其他 Rust 状态，未启用 SQL 语句 checkpoint 或普通事务溢写。

### 2026-11-26 — 普通事务溢写方向与实现边界

- Changed：记录已选的 MO 式语句边界溢写及统一提交方向，不新增事务总硬上限；明确现有空表物理代和原生批重建不能实现普通事务溢写。
- Validation：固定 MO 与 RocksDB 实现及独立底层接口实验见事务交付记录。
- Limitations：本次没有生产代码或事务行为变更；通用溢写、语句回退和跨 owner 生命周期仍未实现。

### 2026-11-26 — 通用事务工作区设计边界

- Changed：记录 MO 语句 offset、配额和溢写与 Rocks 事务 owner 的差异，纠正兼容矩阵中并发点写和普通写集预算的过时描述。
- Validation：源码调用链及事务保存点绑定核对见事务交付记录；本次仅更新文档。
- Limitations：通用事务预算、语句回退和溢写尚未实现，资源上限及触限语义待决定；不改变现有运行行为。

### 2026-11-26 — 确定性历史提交顺序守护

- Fixed：历史提交顺序测试使用测试专用物理时钟，让注册、切点和逆序写者的实际提交严格有序，保留重开后同一快照及全部历史行断言。
- Validation：同刻、回拨、事务回滚及失败后的时钟和版本检查，与错误发表次序、前像丢失负对照见事务交付记录。
- Limitations：生产时钟和格式未改；旧失败中无同轮时钟的根因未确认，PITR HLC 与共享 RC 合流仍需独立验收。

### 2026-11-26 — 历史切点诊断

- Added：仅测试构建允许向单个 Rocks 写事务注入历史物理时钟，固定验证共享写者同刻逆序提交、旧值、回退拒绝和重开；原提交顺序守护保留断言并输出同轮切点与持久版本。
- Validation：一次原守护失败证实切点与提交物理时间相等；详细证据与其他检查见事务交付记录。
- Limitations：未改变生产时钟或历史格式；纯物理切点无法区分同刻提交，原守护仍可失败，HLC 与共享 RC 的合流尚未验证。

### 2026-11-26 — Rocks 物理代 Clippy 修复

- Fixed：移除物理代引用检查中的多余借用，保持引用校验行为不变。
- Validation：双后端定向检查、严格 Clippy 和事务验收结果见事务交付记录。
- Limitations：普通事务原生写批的资源预算尚未实现。

### 2026-11-26 — 受限整数索引点写并发

- Added：Rocks RC 主键点 DML 对满足准入条件的普通整数索引按唯一值旧/新键申请事务锁，不同键可同时保留未提交写；唯一键冲突返回 1205。
- Validation：真实 MySQL 多连接、提交前后强杀、索引回滚、授权、PITR 及官方原版文件结果见事务交付记录。
- Limitations：索引形状、表达式及相关依赖仍受 ADR 0174 限制；普通写批无总预算，完整索引事务和官方兼容尚未完成。

### 2026-11-26 — 物理代事务预算和启动回收

- Changed：物理代封存对单个写事务累计限制字节和代数，超限返回资源错误；数据库校验成功后在开放会话前回收无持久引用的代数据，损坏证据阻止回收。
- Validation：分段预算、SQL 事务保留、快照与克隆、回收中断重试的定向验证及官方回归状态见事务交付记录。
- Limitations：只预算分段写批，普通写批、Rocks 缓存、WAL 和磁盘使用无总上界；回收仅在重开时进行，仍保留有引用的旧代，详见 ADR 0175。

### 2026-11-26 — 显式事务空表文本 LOAD 分段

- Added：符合物理代准入的 Rocks 空表文本 LOAD 可在显式事务中分段封存，读取自己的写入，并与事务的其他写入统一提交或回滚。
- Validation：超过 16 MiB 载荷、迟发重复键、跨表 PITR 旧值和物理代故障注入的定向测试及真实 SQL 恢复结果见事务交付记录。
- Limitations：准入限制、无 GC、原生保存点累积及整体事务没有总内存或磁盘上界见 ADR 0175；通用大事务、带索引分段及完整 MO 事务兼容未实现。

### 2026-11-26 — RC 主键点写并发候选

- Changed：Rocks SQL 对满足安全准入的普通整数主键点 INSERT、UPDATE、DELETE 持事务行锁并使用独立原生写批；不同键可同时未提交，RC 每语句刷新快照并保留读己之写。其他写仍与其排他，历史时钟和同步提交按同一顺序发布。
- Validation：真实 MySQL 两连接覆盖不同键 DELETE/INSERT、提交与回滚可见性及提交前后强杀重开；行锁、唯一索引回退、历史次序与故障注入定向测试通过。官方原文件及夹具失败见事务交付记录。
- Limitations：仅 RC、单键且无二级索引、外键、自增、向量或 on-update 字段，并要求数据库没有列块布局；复杂写和索引写仍排他。尚无通用有界大事务工作区或普通 LOAD 的分段统一发布，完整 MO 事务兼容及聚合门禁未验收。

### 2026-11-26 — RC 整数主键范围锁候选

- Added：Rocks SQL 在可证明安全的单整数主键比较及合取上使用保守闭区间锁，和既有点锁共用事务 owner，重叠等待并在获取后刷新 RC 快照及重新核验表身份；不支持的形状仍使用全局互斥。
- Validation：锁 owner 单测、15 项串行行锁测试通过；真实 MySQL 三会话范围锁、提交和回滚探针及官方原文件回放的版本与结果见本次 RESULT。此前范围测试两次超时，刷新本工作树源码时间戳后通过，根因未确认。
- Limitations：原生写许可仍串行化写事务，普通 INSERT 仍使用全局锁；严格比较保守包含端点；未实现通用大事务工作区、死锁检测、分布式锁或完整 MO 事务兼容。此次不改变 Rocks 格式、持久事务和 PITR owner。

### 2026-11-26 — 编译算术的 DECIMAL 字面量

- Changed：DECIMAL 编译算术计划的直接字面量操作数复用现有精确字面量解析，避免先经通用 DOUBLE 求值；其他表达式继续原路径。
- Validation：redb 原有精确算术测试中 `SUM(d+0.25)` 基线报 1235、候选通过；刻度、宽字面量和溢出相邻测试通过。基线及候选另一 `ANY_VALUE` 测试均在后续视图断言失败，详见优化器 RESULT。
- Limitations：新增的精确聚合与参数化用例在 redb 通过；原 gateway 查询、真实 MySQL 协议、Rocks、原版用例和完整门禁均未验证，未声明兼容性通过。

### 2026-11-26 — CTE 声明绑定及权限

- Fixed：对已支持的非递归 WITH SELECT、WITH UPDATE 和持久视图，在丢弃或内联声明前按声明顺序保留检查，并在当前事务 View 和相应身份下绑定每个声明；未引用来源也检查目录、类型与 SELECT 权限，执行时重新检查撤权。
- Changed：对内联会丢失、复制或重排占位符的 CTE 查询明确拒绝；检查复用原 AST，保留已有参数、作用域和身份路径。
- Validation：双后端与 MySQL 入口及完整门禁以本轮优化器 RESULT 实际日志为准。
- Limitations：递归、嵌套 WITH 等未支持形状仍拒绝；旧视图若未保存原始声明无法恢复它们。完整 CTE 和占位符重绑定尚未实现。

### 2026-11-26 — redb 写事务中的嵌套行扫描

- Fixed：redb 写 View 的行扫描及主键前缀扫描在有界编码行批次之间释放表句柄，使同一事务中 JOIN、相关子查询可再次访问共享行表；继续使用原事务、权限和取消路径。
- Changed：相关子查询匹配组紧凑存放，JOIN 条件模式等价改写以通过对应 Clippy 检查。
- Fixed：派生表视图集成测试按已支持的行为验证 prepare、创建及查询，替换与视图权限测试冲突的旧拒绝断言。
- Validation：双后端及原版 SQL 结果见优化器交付记录；完整兼容与门禁状态以实际日志为准。
- Limitations：不改变存储格式或隔离级别；单条编码行可大于批次字节上限，其他尚不支持的查询形状不因此自动支持。

### 2026-11-26 — 有界相关 IN 的三值匹配组

- Changed：普通表达式和编译过滤入口对受限相关 IN/NOT IN 复用一次按整数等值关联键构建的有界匹配组；同组逐行复验完整 WHERE 后再计算可空 membership，否定保留 UNKNOWN。原绑定、逐来源授权及事务 View 不变。
- Validation：双存储后端的普通 SQL、三值、同一行残余、复合键、权限和事务守护及固定原文件结果见优化器交付记录。
- Limitations：单普通内表、直接整数输出和安全的简单合取；写视图、内侧视图、临时表、复杂表达式和预算不足回退，未实现通用 MARK JOIN、spill 或完整 MO 去关联。

### 2026-11-26 — 内连接运行时过滤的有界选择和 DATE 块裁剪

- Changed：普通 INNER 哈希连接在已有完整有界快照统计时估算构建与探测行数，选择原有 IN 或 PASS；未知统计保持原过滤策略。EXPLAIN 展示等值键、两种构建方向的估算与候选，实际方向及 DROP/IN/PASS 仍由执行决定。Rocks DATE 单键的非空构建键范围复用扫描块边界，缺少边界时保守读取，完整 ON 仍复验。
- Validation：真实 SQL 覆盖非主键、多表、重复、NULL、残余、区间假阳性、外连接与事务回滚；官方原文件和构件验证结果见优化器交付记录。
- Limitations：最多 1024 行的已有完整统计和固定选择率不是 NDV；尚无整数块统计、通用统计传播或 MO 消息板，外连接不应用过滤；不声明性能收益。

### 2026-11-26 — 有界 INNER JOIN 连接图规划

- Changed：对三个或更多普通来源的受限显式 INNER JOIN，先按原树绑定 ON，再把整数直接比较的合取交给连接图和同事务快照统计排序；保留通配输出原列序。多表 EXPLAIN 展示绑定后的逻辑树和哈希候选，实际构建侧仍由现有执行器决定。
- Validation：Rocks 非空 SQL 检查计划与执行顺序、实际哈希构建／探测侧、重复、NULL、残余、空表、回滚及权限撤销；官方文件和退出状态见本阶段交付记录。
- Limitations：统计只使用最多 1024 行的完整快照扫描及固定选择率估算，不是持久 ANALYZE 或 NDV；外连接、复杂谓词、聚合及排序等不进入新显式 JOIN 重排。通用统计和物理策略尚未完成。

### 2026-11-26 — 相关 EXISTS 匹配组残余复验（阶段候选）

- Changed：有界整数相关等值键支持复合键和整数列比较残余；同键候选逐行复验完整谓词。普通表达式入口复用缓存，覆盖 JOIN 和聚合路径；不支持形状及预算不足仍回退。IN/NOT IN 继续使用原三值路径。
- Validation：Rocks 合成 SQL 验证 NULL、重复、空集、复合键、日期残余、JOIN 聚合及每个子查询一次构建；Rocks 服务官方原文件、权限、事务和视图结果见本轮交付记录。尚未宣称完整去关联或性能收益。

### 2026-11-26 — 括号谓词子查询入口

- Fixed：子查询执行前去除不带任何查询子句的外层括号节点，使其中的 SELECT 或 UNION 继续通过原有绑定、来源鉴权和事务执行路径；带子句的节点保留。
- Validation：Rocks 子查询测试 46/46 通过，含权限、事务、NULL、空 UNION 和内层 LIMIT；固定 MO 官方 `subquery-with-exists.sql` 由 231 成功、4 失败变为 233 成功、2 失败（14 忽略），整文件仍未通过。其他回放见本轮交付记录。
- Limitations：该修复不实现通用去关联、统计 JOIN 策略或 Q21 去逐行执行；含外层查询子句的括号节点仍受现有能力限制。

### 2026-11-26 — 外部 JOIN 按需创建分区（待验收）

- Changed：外部哈希 JOIN 只为实际写入的分区创建临时文件；失败时关闭句柄并丢弃未完成缓冲，仅清理本执行创建的文件。
- Validation：Rocks/redb 外部分区测试各 4/4，真实 JOIN SQL、残余及双会话快照各通过 1/1；redb 上一次编译因共享盘急降中止，续跑通过。最终构件及原版官方回放待验收，结果见本模块 RESULT。
- Limitations：不改变既有 spill 预算和连接语义，不提供递归分桶、统一请求内存预算或完整 MO spill。

### 2026-11-26 — JOIN、派生投影与分组的有界列批链

- Changed：确定性只读 INNER JOIN 的匹配列批可继续经过子树哈希探测和完整主键查找，再由受限派生投影直接写入列向量，供外层既有 group ID 和聚合状态消费；完整 ON、WHERE 与结果处理沿用现有 owner。
- Validation：非空 Rocks/redb SQL、预算回退、双会话快照和原版官方文件结果见本阶段 RESULT。官方 Q9 的实际 509 行派生投影进入 60 个批分组，结果经原版 tester 接受。
- Limitations：仅支持安全的直接列、常量、既有定点运算及 EXTRACT 投影，直接列组键和受限 INNER 存储表子树；不支持的表达式、写事务和预算不足时回退。外连接仍行式，尚无统一请求级内存配额或完整云端批 spill，官方聚合和 spill 文件仍有失败。

### 2026-11-26 — JOIN 后有界列批分组候选

- Changed：受限只读 INNER JOIN 的存储列批探测将匹配列直接收集为批，经过 WHERE 选择向量送入既有 group ID 和聚合状态；分组预算不足或上游不能产批时，从同一视图回退原 JOIN 和外部聚合。
- Validation：非空多级 JOIN、NULL、重复、残余、排序、LIMIT、取消及预算回退的定向测试与官方原文件结果见本阶段 RESULT。
- Limitations：仅确定性的存储表子树、直接列组键和支持的批表达式；JOIN 中间节点、主键查找、外连接、写事务及其他形状仍走原路径。没有统一请求级内存配额或通用云端批 spill，不代表 Q9 聚合全链路批化或完整 MO 对齐。

### 2026-11-26 — 整数块统计候选

- Changed：Rocks 列块在无 NULL 的整数列上保存可选上下界，普通聚合对安全的直接列比较使用块裁剪；旧块及不适用谓词继续扫描。
- Validation：定向 SQL、旧块头、事务和原版官方回放见本阶段 RESULT。
- Limitations：目前仅整数常量比较参与该裁剪，其他类型和复杂谓词沿用既有路径；本候选不扩大持久化或完整 MO 兼容声明。

### 2026-11-26 — 有界列批分组候选

- Changed：普通单表分组对已支持的类型化列批及选择向量生成 group ID，复用现有聚合状态处理 COUNT DISTINCT、MIN/MAX、SUM/AVG 等；状态预算不足时重扫同一视图并回退已有外部聚合。
- Validation：定向 Rocks/redb SQL、原版官方聚合与 JOIN/TPC-H 验收证据见本阶段 RESULT。
- Limitations：组键限直接列，复杂表达式、GROUP_CONCAT 和顺序分组保留原路径；通用批 spill、额外类型块裁剪和完整 MO 对齐未完成。

### 2026-11-26 — JOIN 键批构建及多节点探测候选

- Changed：JOIN 哈希表以分组 ID 和构建行选择列表管理重复键；有预算时将构建行和内连接子树的键列转为类型化批处理。只读扫描探测支持有界 DECIMAL、文本投影及外连接的未匹配行，完整 ON 仍逐候选复验。
- Validation：定向 SQL 覆盖多类型、文本和复合键、NULL、重复、残余、内外连接、取消及预算回退；固定官方文件回放和最终构件证据见本阶段 RESULT。
- Limitations：文本批扫描要求同一快照的完整且有界统计；子树批化仅用于确定性的存储表内连接，写事务与复杂表达式回退。批分组、通用批 spill、多类型列块统计与完整官方对齐尚未完成。

### 2026-11-26 — 复合键内连接批探测候选

- Changed：在既有内连接批探测的固定宽度及 DATE 投影和预算边界内，使用行路径的等值键表示探测多个键列，包括整数、无符号整数、浮点、时间和 DATE。NULL 键不匹配，重复构建行与完整 ON 残余继续由原执行器处理。
- Validation：redb 和 Rocks 定向 SQL 与禁用批探测的同查询比较有符号整数/浮点/无符号整数/DATE 复合键、NULL、重复和残余；官方 JOIN、聚合和 TPC-H 原文件结果及门禁状态见本阶段 RESULT。
- Limitations：批构建、通用批分组、变长列投影、写事务、外连接和 spill 尚未贯通；逐键标准库哈希查找及已有逻辑预算仍然适用，未声明 MO 全量兼容或性能收益。

### 2026-11-26 — 单列 JSON 全文检索

- Added：单个 JSON 类型列可使用 FULLTEXT `WITH PARSER json`，按 JSON 值生成词项并复用同事务全文评分；目前扫描原表，不建立持久 posting。
- Validation：redb 与 Rocks 内核 SQL 定向通过，覆盖事务回滚、索引重建和重开。真实 MySQL、旧 reader 和官方原例待验。
- Limitations：文本型 JSON、多列 JSON、`json_value` 及截断跨越 UTF-8 字符时暂不支持；验证和最终范围见检索模块 RESULT。

### 2026-11-26 — 单表全文标量评分

- Fixed：WHERE 中 MATCH 作为标量比较、算术或 NULL 检查的操作数时使用同事务语料的实际分数；裸 MATCH 和布尔连接继续按命中判断，零分命中不会被排除。posting 仍只作为必要候选，完整条件复验。
- Validation：有区分分数的合成语料和官方文件验收范围见检索模块 RESULT；JOIN 标量过滤继续明确拒绝。固定 MO 4.2.8 参考镜像对部分嵌套 MATCH 形状报不支持，不能据此宣称与固定源码实机完全一致。
- Changed：修复已有的 IVFFLAT 匹配 guard 与 SQL 解析循环严格 Clippy 告警。

### 2026-11-26 — IVFFLAT post 与 force

- Added：根单表 rank post 按 probe、距离范围与固定版本的过滤扩量产生 ANN 候选后复验关系条件；force 禁用 IVF 计划。接受固定 MO 不读取的 `fudge_factor`，不赋予它扩量效果。
- Validation：redb 定向套件及独立 Rocks MySQL 验证候选、probe、NULL、快照和权限；固定 tester 原版 advanced 41/41、pre 33/33、membership 20/20，mode 63/87，其余结果见检索模块 RESULT。
- Limitations：ANN 不保证完整召回；nullable 向量未证明排除 NULL 时回退 SQL。auto、复杂 rank 形状和其他选项未支持，持久 GLOBAL 向量配置尚未实现。

### 2026-11-26 — 全文 JOIN 标量过滤边界

- Fixed：JOIN 的 WHERE/ON 中仅将布尔位置的 MATCH 视作命中；暂不支持的分数比较等标量过滤明确拒绝，避免将匹配布尔值误当分数。
- Validation：定向回归和最终真实 SQL 验收见检索模块 RESULT；单表路径不在本次变更范围。

### 2026-11-26 — 全文与关系 JOIN 的来源绑定

- Added：普通持久表 JOIN 的 MATCH 按来源绑定并复用原表语料评分；布尔及短语 posting 的必要候选可进入对应叶扫描，完整 WHERE 和 ON 在原位置复验。外连接 ON 仅对非保留侧下推。
- Validation：全文及普通 JOIN 定向回归、真实客户端和官方文件的实际结果见检索模块 RESULT；不声明完整 MO 兼容。
- Limitations：嵌套 JOIN ON 的 MATCH、聚合和 UPDATE JOIN 中的 MATCH 暂不支持；单表限定 MATCH 和完整 EXPLAIN 等仍待对齐，语料统计继续读取原表。

### 2026-11-26 — IVFFLAT 距离范围候选

- Changed：普通排序和 `mode=pre` 的安全合取中，与排序距离函数完全相同的数值范围在选定 centroid 的 entry 上、Top-K 截断前求值；完整 WHERE 继续复验。
- Validation：Rocks 定向测试及原版 SQL、真实 MySQL 客户端验收记录见检索模块 RESULT。范围仍受 probe 召回限制；全文 JOIN、GLOBAL 向量变量和复杂距离谓词尚未完成。

### 2026-11-26 — IVFFLAT 组合关系预过滤

- Changed：`mode=pre` 可对有界、确定性的 IN、BETWEEN、NULL 检查、NOT 及 AND/OR 组合构造同事务关系候选，并在选定 centroid 的 entry 中过滤。
- Verified：Rocks IVFFLAT 测试 13 通过、2 个旧 reader 测试忽略；真实客户端确认组合谓词下实际 centroid 探测与召回，官方 membership 20/20、pre 33/33，详见检索模块 RESULT。距离范围下推和 GLOBAL ScopeBoth 未实现。

### 2026-11-26 — 全文布尔 posting 候选

- Changed：布尔必需词、可选词、前缀和短语生成有界 posting 候选；多个可安全覆盖的 MATCH 析取取并集，最终过滤和评分继续由原执行器负责。
- Verified：Rocks 全文测试 10 通过，包括扫描对照、NULL、重复命中和事务回滚；官方与真实客户端复测结果见检索模块 RESULT。JOIN 全文绑定和全局向量配置尚未实现。

### 2026-11-26 — IVFFLAT pre 过滤候选

- Changed：为有界安全关系比较接入 `LIMIT ... BY RANK WITH OPTION 'mode=pre'` 的真实 IVFFLAT 候选，按关系键数量选择精确主键或选定 centroid 内的成员过滤；会话 `probe_limit` 控制探测数。
- Verified：Rocks IVFFLAT 测试 13 通过、2 忽略；官方 `vector_ivf_pre_bloomfilter.sql` 33/33，真实 MySQL 覆盖不同探测数、事务回滚、重启及权限；其他官方文件仍有失败，详见检索模块 RESULT。
- Limitations：目前仅支持简单比较合取和单个 mode 选项，GLOBAL 向量变量明确拒绝；固定 MO 已删除 entries 预加载路径，会话 `ivf_preload_entries` 仅保存可读值。验收与其他限制见检索模块 RESULT。

### 2026-11-26 — 全文关系身份过滤

- Added：会话变量 `fulltext_bloom_filter_pushdown` 控制同事务快照的有界关系身份集合，过滤自然语言首词 posting；原谓词、短语和全语料分数继续复验。
- Validation：Rocks 全文测试 9/9；同一候选的官方 `fulltext_pushdown.sql` 14/14，真实 MySQL 验证开关候选差异、事务回滚、重启及授权，详见检索模块 RESULT。完整 `make check` 由协调者执行。
- Limitations：仅支持安全的列与字面量比较，其他形状及超预算回退；精确集合并非完整 MO Bloom 实现，语料统计仍扫描全表。

### 2026-11-26 — 自然语言全文与关系谓词的候选检索

- Changed：持久 default FULLTEXT 在自然语言短语及 AND 关系谓词下，以首词 posting 生成必要候选；位置匹配、关系残差和分数仍由原查询路径计算，OR 等无法安全缩小的形状仍扫描。
- Validation：redb 全文测试 10/10、RocksDB 全文测试 8/8、格式检查和 `make inventory` 通过；临时 RocksDB 服务的真实 MySQL 事务、回滚、重启和授权探针通过。同一冻结程序回放 25 份官方文件，2 份严格通过、23 份失败，逐文件结果见本轮 RESULT。
- Limitations：不含通用过滤 ANN、全文 JOIN、布尔倒排计划、ngram 持久 posting 或内联索引回填；候选预算超限回退尚无独立压力测试，语料统计仍扫描原表，不声明性能收益或完整 MO 兼容。完整 `make check` 由协调者统一执行。

### 2026-11-26 — 单表 DELETE LIMIT 候选（待验收）

- Changed：单表 DELETE 候选在现有谓词筛选后限制目标行数，再交给已有事务、外键及索引写入 owner；行数表达式沿用既有求值和绑定。ORDER BY、多目标和其他未支持子句仍拒绝。
- Validation：本阶段候选的实际构建、测试及官方原文件结果见历史模块 RESULT；未通过验收前不宣称兼容。
- Limitations：扫描仍受既有物化预算限制，无主键 DATA BRANCH CREATE/MERGE、同源逐侧事件和 tombstone 仍未实现。

### 2026-11-26 — 无主键分支身份取证（未实现）

- Changed：将分支边格式类型和表定义集中到共享 `branch_metadata` owner，保留 v81/v83 严格解码与原有升级校验，为并行 PITR 合流提供一致类型。
- Changed：记录跨分支持久行身份、按侧事件、格式升级和保留引用的设计约束；无主键分支仍拒绝。
- Validation：新增普通克隆、独立插入及尾部键复用的反例，双后端结果见任务 RESULT。
- Limitations：尚未实现无主键 CREATE/MERGE、共同祖先 DIFF 或事件流；v84 仅为隔离树候选编号，尚未分配。

### 2026-11-26 — 无共同祖先无主键 DIFF 候选

- Added：无共同祖先、等价整数与 VARCHAR 表可按可见行多重集执行无主键 DATA BRANCH DIFF，逐个保留重复和 NULL。
- Validation：双后端聚焦测试、原版 SQL 与构件证据见本任务 RESULT。
- Limitations：无主键 CREATE、MERGE、有共同祖先 DIFF 和其他字段类型继续拒绝；不推断行身份或逐侧历史事件。

### 2026-11-26 — 命名快照分支候选

- Added：DATA BRANCH CREATE 和 DIFF 接受命名快照输入，复用已授权的物化副本；新快照和分支边在 v83 中保存真实源表身份及事务内顺序，旧快照不能推断来源。
- Validation：Rocks 快照、分支、旧格式及故障测试和官方原文件的实际结果、构件摘要见本任务 RESULT。
- Limitations：仅同租户、管理员和既有主键表子集；最终状态比较不能重放不同 fork 的逐侧历史事件，保护副本回收及完整 MO 权限仍未完成。v83 须与并行 PITR 格式合流协调。

### 2026-11-26 — 分支各克隆点的有界状态比较

- Changed：沿两侧分支身份读取并校验保护副本，以各自 LCA 第一子边定位克隆点，支持多层分支及不同克隆状态的最终行比较与合并。
- Validation：Rocks 聚焦 15/15、分支 delta 历史捕获与重启测试通过；官方 merge_1/2/3/7、diff_2 整份通过，diff_13 136/137、merge_8 141/172；具体失败和构件见本任务 RESULT。
- Limitations：最终状态共享基点不等同按侧历史事件及 tombstone 探针；命名快照分支、完整权限及其他分支能力仍未对齐。

### 2026-11-26 — 分支冲突与差异输出候选

- Added：在已有事务和最终状态差分路径接入冲突 FAIL/SKIP/ACCEPT 及 DIFF 的 COLUMNS、COUNT、SUMMARY、LIMIT；冲突诊断使用主键值。
- Validation：Rocks 提交前后故障注入及进程强杀重启测试通过；官方原文件和构件摘要见本任务 RESULT。
- Limitations：不同克隆点、历史事件、逐表权限、文件输出和完整类型仍未对齐；LIMIT 先排序再截断，与 MO 流式截断顺序及零值行为不同。此候选不代表通用 MO 分支兼容。

### 2026-11-26 — 无共同祖先合并候选

- Added：同结构无共同祖先表按空基点合并；源独有行插入、目标独有行保留，同键异值按默认冲突整笔拒绝。
- Validation：固定 MO 原始 `merge_1.sql` 81/81，`merge_7.sql` 17/17，`diff_2.sql` 67/67；其他 18 份 merge/diff 原文件未通过。Rocks 和 redb 聚焦测试各 12/12，完整证据见本任务 RESULT。
- Limitations：仅限现有普通表与类型子集，最终状态比较不能代替 MO 历史事件；其他冲突选项仍不支持。

### 2026-11-26 — 复合主键分支比较候选

- Added：分支合并和默认 `DATA BRANCH DIFF` 共用表身份、主键编码和受保护基点比较；支持复合主键以及现有普通字段子集，无共同祖先的 DIFF 比较两侧当前行。
- Validation：固定 MO 原始 `merge_7.sql` 17/17、`diff_2.sql` 67/67；`merge_1.sql` 75/81，其他 DIFF 文件未全部通过。Rocks 定向测试 11/11；产物及限制见本任务 RESULT。
- Limitations：按最终状态比较，不能代替 MO 历史事件；不同克隆点的保护副本不一致、无祖先合并、快照限定符和 DIFF 输出选项仍不支持。管理员、同库和普通表等边界见 ADR。

### 2026-11-26 — 分支图保守合并候选

- Added：按持久表 ID 查找最近共同祖先，在两条路径保护副本均一致时允许多层和兄弟表沿用现有三方合并。
- Validation：Rocks 和 redb 聚焦测试各 9/9；官方 `merge_1.sql` 为 63/81（固定基线 61/81），全部 27 份 PITR、merge、diff 原文件均未通过，详见本任务 RESULT。`make inventory` 通过，候选尚未完成验收。
- Limitations：不同 clone 点副本不一致及无共同祖先时拒绝；基于最终行状态，不等价于 MO 变更流；历史回收、DIFF 和通用 PITR 仍未实现。

### 2026-11-26 — Rocks 数据库策略下的删表恢复

- Added：在受限表形状下，数据库 PITR 策略保留删表生命周期与前像，并在目标名称空缺且身份匹配时恢复真实表；旧 reader 由 v5 布局拒绝。
- Fixed：保护复杂表和视图、表级策略所在数据库的删除；有分支引用的受保护表拒绝删除，避免悬空对象身份。
- Validation：Rocks PITR 与历史定向测试、redb 相邻入口、进程故障注入及真实 MySQL 重启和 v4/v5 格式交叉；官方原文件及完整证据见本模块 RESULT。
- Limitations：仅已登记单整数主键表、数据库策略覆盖且无表级策略覆盖时支持删表恢复；新对象重新分配 ID、owner，旧 grants 不恢复。复杂对象、库和账户删除恢复、整库恢复、GC 及共享 RC 合流尚未支持或验证。

### 2026-11-26 — Rocks PITR 同一物理时刻的提交顺序（受限）

- Changed：新历史记录在同步提交事务中持久化物理及逻辑时点；内部一致点携带两者，SQL 物理切点的逻辑位为零。旧历史记录保留原相等边界，新记录使用 `+pitr-v4` 防止旧 reader 误解。
- Validation：固定注入时钟验证相等物理时刻、恢复切点、重启和旧记录边界；故障注入、实际服务及官方文件的验收状态见本轮 RESULT。
- Limitations：本树仍为单写者；与共享 RC 提交闸合流后的实际并发顺序尚未验证。目录历史、被删对象恢复及 MO PITR 整体对齐仍未完成。

### 2026-11-26 — Rocks PITR 账户与库继承（受限）

- Added：普通 SQL 的当前账户、指定账户、数据库和表策略共用持久目录；受支持表按账户、数据库 ID 继承历史捕获，已存在和新建表均建立提交基线。现有单表恢复可使用覆盖目标的账户或库策略。
- Changed：重叠策略共享表规则，撤销时只有不存在其他覆盖策略才撤销规则；没有目录历史前拒绝受保护库或账户删除，并在旧 reader 不理解层级规则时用 `+pitr-v3` 阻止打开。
- Validation：定向测试覆盖范围起点、事务回滚、后建表、租户隔离、重叠撤销、重启、故障注入和强杀；真实 MySQL 和官方原文件证据见本轮 RESULT。
- Limitations：仅现有单整数主键、无索引等受限表有行历史。复杂表、已删对象、数据库及账户整体恢复、跨账户恢复、集群策略与目录历史均未实现；不执行 GC，不声明完整 PITR 或生产持久性。

### 2026-11-26 — Rocks PITR 表策略目录

- Added：`SHOW PITR` 和 `mo_catalog.mo_pitr` 从持久表策略读取，SHOW 支持普通 WHERE 及范围单位换算；按创建账户限制 SHOW，系统目录只允许系统账户读取。
- Changed：新策略在原子提交中保存创建、修改时间与身份，旧策略缺失字段保持未知；写入目录新字段时升级历史布局标记，避免旧实现改写新记录。
- Validation：定向测试覆盖重启、旧记录升级、目录创建与修改的故障注入和提交前强杀；官方 SQL、真实客户端与旧 reader 验证见本轮 RESULT。
- Limitations：仅支持现有表策略，账户、数据库和集群策略、继承及其恢复均未实现；目录旧记录无法补出原先未保存的身份与修改时间。

### 2026-11-26 — 表 PITR 等价语法

- Added：普通 SQL 入口支持 `CREATE PITR ... FOR DATABASE db TABLE t`，与已有 `FOR TABLE db t` 使用同一表策略和恢复路径。
- Validation：定向 SQL 生命周期测试覆盖该语法、重启及恢复；完整官方用例和协议验证见任务 RESULT。
- Limitations：账户、数据库层级策略、继承及可读策略目录尚未实现；不能据此声明 PITR 对齐。

### 2026-11-26 — Rocks 表级 PITR 策略生命周期

- Added：普通 SQL 入口支持现有表级策略的 ALTER、DROP 和 IF EXISTS，支持小时、天、月和年的窗口；DROP 在同一事务移除策略及该表注册，保留旧行版本，重新创建时使用新的基线。
- Changed：老策略缺省单位为小时；非小时策略使用旧 reader 会拒绝的范围值及独立单位、长度，防止旧 reader 误读。日历单位按照 MO 的 UTC 归一化计算。ALTER 支持上游允许的零范围；恢复先校验时间并查询策略，再检查目标对象，数据库级恢复仍明确拒绝。
- Validation：本树独占测试目录的 SQL 9/9、历史 6/6，覆盖重启、旧格式、失败注入与强杀；真实 MySQL 客户端验证范围修改、重启后恢复及删除。固定官方 `pitr_restore_account_clause.sql` 2/2，其余五份未通过，完整结果见本次 PITR 交付记录。全量 `make check` 按任务约定由协调者执行。
- Limitations：仅现有单整数主键、无索引等受限表；尚无账户/库/集群策略、继承、SHOW、DDL 历史、已删除对象恢复或 GC。历史无限增长；不声明生产持久性或完整 MO PITR 兼容。UTC 输入与 MO 服务本地时区可能不同。

### 2026-11-25 — 持久普通视图绑定增量

- Added：复用 SELECT／JOIN 的 prepare 输出绑定持久视图列，支持现有单来源 DATE、interval、聚合及普通底表 JOIN 的有界形状，读取重新绑定并逐来源沿用原权限 owner；检查创建时的依赖失效和环。
- Changed：合流候选使用 v82 标记及 v80/v81 的前置目录，老定义沿用旧规则，见 `docs/adr/persisted-bound-views.md`。
- Validation：redb 和 Rocks 定向测试覆盖扫描、重启、权限和依赖失效。RocksDB v8 同配置容器通过官方 SF1 建库、八表计数和两轮 22 题结果校验。正式查询合计 MO 2.921 秒、Rust 332.663 秒。混合负载的 Rust delete_insert 出现 4,270 次锁冲突错误。
- Added：普通底表视图的 WHERE 支持标量、EXISTS、NOT EXISTS、IN 和 NOT IN 子查询。创建、预编译和执行按现有权限检查查询来源，运行时继承视图的 DEFINER/INVOKER。缓存按作用域区分相同的子查询文本。
- Added：非 LATERAL 派生关系复用普通 SELECT 的绑定与执行，检查每层持久来源的授权与依赖。
- Added：接入有界 HAVING 子查询、非递归 WITH 和自动投影列名。
- Limitations：多来源中的视图和通配投影仍受限。相关查询可能逐行求值。本轮前的 Rocks reader 实际拒绝 v82，新格式的强杀和故障注入待验。

### 2026-11-26 — RocksDB 分段导入检重

- Changed：成功同步的私有行段维护最大物理键。超过上界的新键只检查当前批，其他键继续检查已封存的行。保留重复键诊断和同步发布。
- Validation：8 项 Rocks LOAD 测试及真实 MySQL 快照、重启和发布强杀通过。22,000 行合成写入的阶段计时改善，整次测试进程时间接近。同配置 SF1 收益待复验。

### 2026-11-25 — Rocks 表级 PITR SQL 候选

- Added：Rocks SQL 管理员在自动提交下可为单整数主键、无索引/外键/自增的普通表创建小时范围策略，按表 ID 保存；按切点恢复时以当前行和后续历史键并集重建，全部经同一写事务和 ROWS owner 写回。注册与恢复均拒绝入向外键；保留已有列布局与历史后缀。
- Validation：定向内核测试覆盖两切点、重开、非法范围、入向外键、索引拒绝及恢复中故障/强杀；真实 MySQL 客户端使用临时数据与随机环回覆盖两切点、重开、无权限、非法范围及表身份。`make inventory` 和 `make check STORAGE=rocks-sql` 因继承的模块依赖环失败；独立 Clippy 因继承位置的 15 项告警失败，完整门禁未通过。
- Limitations：只支持 `RANGE 1..100 'h'`、同账户管理员和 UTC 时间；不支持其他范围单位、策略修改/删除/展示、索引及自增、DDL 演化、跨表恢复或历史清理，历史会无限增长。时刻在持单写许可时、同步提交前取样。合流后的受保护表 DDL 返回 SQL 1235，普通事务可继续写入。拒绝未知布局，以及在已经分段发布的同一张表上启用历史；其他表可以使用分段导入；旧 reader 的实际拒绝、硬件掉电、完整格式演进和生产验收未验证。

### 2026-11-25 — Rocks 内核表行历史首段

- Added：内部 owner 可按目录表 ID 显式注册普通单整数主键表；typed ROWS 首次旧值与当前行在同步事务中原子提交，可按时间读取单行，拒绝错误表 ID、早于基线与未来时间。注册升级私有行布局标记，旧读者拒绝打开。
- Validation：真实 SQL 更新、同事务重复写、NULL、回滚、删除和重启历史读取通过；历史暂存后的故障注入与进程强杀、提交后的进程强杀恢复、损坏历史格式拒绝及列块回归通过。`make inventory` 和 `make check` 因继承的内核依赖环退出。
- Limitations：SQL PITR 仍拒绝；窗口、GC、取消注册、DDL 演化和整表恢复未实现，历史无限增长。时间在同步提交调用前取样，并发提交期间的外部时间与 MO 的精确提交时刻尚未对齐；硬件掉电、完整格式迁移及生产验收未完成。

### 2026-11-25 — Rocks 空表文本 LOAD 接入物理代

- Added：受限持久空表的自动提交文本 LOAD 在原事务和 Engine 许可内准入，分段同步行，编出同代列块及 DATE 区间统计，然后原子发布引用。每块列负载与头使用一次有界同步写。复用 INSERT 转换和主键编码，空列块范围沿用行读取。更新、清理和派生列块统一路由到已发布的代。
- Validation：文本 LOAD 真实 SQL 覆盖多段、迟发重复键回滚、权限、复合主键、无主键、UPDATE/DELETE 和重开；MySQL 协议覆盖旧快照，以及服务进程在发布前后强杀恢复。项目门禁及其余测试结果见本阶段 RESULT。
- Limitations：索引、外键、自增、向量及非空表使用原路径；单行超段预算拒绝。没有孤儿 GC，真实介质故障和完整兼容验收仍待完成。

### 2026-11-25 — Rocks 空表物理代 owner 候选

- Added：受限持久空表的行、列块目录与载荷可按 1 MiB 写批同步封存在隐藏有序键，原子发布代引用；typed-table 统一解析点查、双向范围和后续写，旧快照沿用原视图。代号不复用，见 ADR 0175。
- Validation：定向验证覆盖写批预算、覆盖和删除、私有与旧快照、多个代、进程强杀、SQL 行及实际列块与后续更新；完整结果和版本见本阶段 RESULT。
- Limitations：该阶段尚未接入 LOAD 或 Engine 写许可；其后的 SQL 接入见上方条目。未实现旧代和孤儿 GC；不覆盖真实介质故障、旧二进制兼容及完整持久化验收，不声明事务峰值内存或性能收益。

### 2026-11-25 — 本地 MO 机制合流

- 分支元数据使用 v81，保留 v80 全文库的读取。分支直接升级时在同一事务初始化全文元数据。
- 类型化等值键归入共享键模块。语句上下文持有聚合和 JOIN 共用的 spill 预算。快照通过会话提供的目录操作执行跨账号检查。

### 2026-11-25 — RocksDB SI 无发布事务的冲突判定

- Fixed：Rocks SQL 的纯锁定读与成功回滚不再让已有 SI 快照误判为写写冲突；锁定读后升级为写事务时仍保守追踪可能的提交。redb 行为不变。
- Validation：内核事务快照测试覆盖纯锁定读的自动提交、显式提交、回滚、写后回滚及真实写提交冲突；详细测试和环境见本阶段 `txn-locking/RESULT.md`。
- Limitations：全局写许可仍串行化原生写；逻辑点锁的覆盖范围见同日条目。提交结果未知和无法证实未发布的路径仍可能产生保守冲突；`make check`、`make inventory` 受既有依赖环阻断。

### 2026-11-25 — 有符号整数内连接批探测候选

- Changed：同一只读视图中的普通 INNER JOIN，在存储探测叶、单个有符号整数等值键、固定宽度探测投影且适用既有运行时过滤时，按有界类型化列批收集构建侧行号，只物化命中行并复验完整 ON；批解码回滚长度按批复用。其他类型、可变宽度探测投影、外连接、写视图、缓存扫描、叶谓词、超出过滤阈值和溢写保留原路径。
- Validation：redb 与 rocks-sql 定向结果和批计数、JOIN 回归及 MySQL 协议测试结果见本次 analytics-batch-probe 验收记录。`make check` 和 `make inventory` 均因共同基线的内核依赖环失败。
- Limitations：只覆盖单个安全整数键，仍逐键调用标准库哈希查找；不是完整 MO 批哈希表或通用向量 JOIN，不声明端到端性能提升。扫描预留是逻辑估算而非 RSS 上限，预算不足时回退；旧行及事务差异以定向验证范围为准。

### 2026-11-25 — WHERE 相关 EXISTS 的有界半连接 / 反连接

- Changed：外侧单表普通 SELECT 的 WHERE 顶层合取中，安全的内侧单表整数等值相关 EXISTS / NOT EXISTS 使用一次有界去重键构建和存在探测；复用 JOIN 键、原绑定、内侧残余、权限及事务视图。复杂形状、键表示不兼容或构建预算不足继续原路径，NOT IN 保持三值逻辑。
- Validation：redb 与 rocks-sql 定向 SQL 对多外行、重复、NULL、残余、空键、OR/LIMIT/外侧 JOIN/不同整数表示及预算回退检查结果和构建次数；两侧权限与事务回滚定向测试通过。RocksDB 临时 MySQL 协议服务验证 EXISTS / NOT EXISTS，上一轮运行时过滤的内核及协议守护通过。
- Limitations：仅覆盖非聚合普通 SELECT 的有限形状；通用 MARK / NOT IN、批量探测、列读取优化和完整 MO 对齐留待后续。`make check` 和 `make inventory` 在共同基线的五条依赖环处退出 2。

### 2026-11-25 — INNER JOIN 构建侧运行时过滤

- Changed：普通安全哈希 INNER JOIN 的存储探测叶在空非 NULL 构建键集时直接跳过探测；最多 10,000 个不同键使用现有存储叶预过滤，包括仅输出键的查询，超限继续普通探测。残余 ON 条件、重复、NULL 与外连接沿用原语义。
- Validation：redb、rocks-sql SQL 单测及来源权限守护通过；RocksDB 经临时本机 MySQL 协议服务测试通过。同一键投影 SQL 的基线/当前哈希探测分别为 20,001/2 行，结果均为 3 行；空构建为 0 行。`make inventory` 被共同基线依赖环阻断；完整 `make check` 沿用基线失败证据。
- Limitations：不覆盖外连接过滤、MARK/SEMI/ANTI、外部连接溢写、动态 MO 阈值或通用批量探测；未声明整体 MO 兼容或性能收益。

### 2026-11-25 — IVFFLAT 有界主键预过滤

- Changed：单列整数主键的有界常量 IN 路径，在同一事务视图按主键定位并约束 IVFFLAT 候选，保留原始谓词和精确排序。
- Validation：redb 与 RocksDB 的 IVFFLAT SQL 测试，以及独立 Rocks 服务的 MySQL TCP 与无索引精确参照通过；包含事务、回滚、旧快照、参数、重复值、NULL 与 OFFSET。详细命令和日志见本轮 fusion-vector RESULT。
- Limitations：NULL 向量、候选不足、超过 256 个键、距离参数为表达式及其他谓词回退原精确路径；不引入带过滤条件的近似召回。`make check`、`make inventory` 受共同基线的内核依赖环阻断，未对固定 MO 服务做协议对照。

### 2026-11-25 — default FULLTEXT 持久 posting（有界）

- Added：独立 CREATE FULLTEXT INDEX 的 default parser 在 v80 中事务回填词项、行身份和位置，DML 随行提交更新；顶层单词自然语言 MATCH 使用已完成的 posting 读取候选。
- Fixed：投影裁剪与表达式常量判定识别 MATCH 的列依赖，避免漏读正文或复用首行匹配结果。
- Validation：redb 与 RocksDB 定向 SQL、旧索引扫描回退、提交、回滚、重启、持久候选读取以及故障注入和进程强杀验证；独立临时 redb 服务通过真实 MySQL 客户端验证 DDL、回滚和重启。详细构建和退出码见本轮 fulltext RESULT。
- Limitations：已有索引、内联索引、CLONE、部分 ALTER、TRUNCATE 和 ngram 仍回退扫描；其他 MATCH 形状及统计仍扫描原表，未作性能承诺。旧 reader 不支持 v80，完整项目门禁受共同基线依赖环阻断。

### 2026-11-25 — Rocks RC 整数主键点行锁

- Changed：普通持久表的单整数主键无符号数字字面量等值锁定读和安全点 UPDATE/DELETE 接入事务 Row owner；等待后刷新并重验表身份，写入仍由原生单写许可串行。其他形状和 publication 写使用 Exclusive；持有原生写许可后的锁升级冲突立即返回 1205。
- Validation：Rocks 行锁测试 11/11、事务隔离 12/12、owner 5/5 及 redb 事务隔离 12/12 通过；独立 loopback MySQL 网关运行指定 Go 裁判退出 0，两个并发判据通过。`make check` 和 `make inventory` 均因既有内核依赖环退出 2；Rocks 单库 Clippy 因其他既有源码中的 16 项告警退出 101。
- Limitations：仅覆盖单整数主键不带符号的单个数字字面量等值，复杂条件、复合及其他类型主键仍保守锁定；带二级索引、外键或被外键引用的写仍用 Exclusive。无死锁检测，多个行锁持有者升级可能超时；未声明完整 MO 行锁兼容或新增持久化保证。

### 2026-11-25 — Rocks 逻辑锁 owner 阶段增量

- Added：Rocks Engine 增加事务 holder/waiter，与现有保守写入口共享 Exclusive；排队支持冲突次序、重入、超时、取消和析构释放，并先于原生写闸门取得许可。
- Validation：Rocks `cargo check` 通过；锁 owner 定向测试 5/5、Rocks 与 redb 的事务隔离测试各 12/12 通过；格式及 diff 空白检查通过。按本轮要求未重新运行项目门禁。
- Limitations：SQL 行键尚未接入，RC 不同键写仍串行；尚不能声明 MO 行锁兼容。保守许可升级、目录重验、快照推进及完整事务路径仍需后续接入和验证。

### 2026-11-25 — RC 行锁候选（未完成）

- Added：记录 MO 行锁与 RC 快照参考，增加 Rocks SQL 的不同键、同键、范围写及 DDL 并发验收测试。
- Validation：`cargo fmt --all -- --check` 通过；`make check` 和 `make inventory` 均因已有内核依赖环退出 2。新增测试尚待运行。
- Limitations：生产行锁尚未实现，测试不能视为通过或兼容性声明；保守写入口的阶段接入见上条，SQL 行锁及事务级资源回收仍须接入。

### 2026-11-25 — Data Branch 直接父子合并

- Added：管理员在自动提交下可用 `DATA BRANCH MERGE source INTO target` 对直接父子表作三方合并；采用持久保护表和表 ID，共同基点外的独立增删改保留，冲突在写入前拒绝，写入由既有行和索引 owner 事务处理。
- Fixed：分支启动校验及时释放数据库目录句柄，避免 redb 重开含分支的数据库时重复打开同一表。
- Validation：Rocks SQL 定向测试覆盖重启、双向合并、增删改、同键和唯一约束冲突、索引、身份重建拒绝；行／索引写入时注入失败及强杀后恢复。真实 MySQL 协议入口覆盖重启后合并和冲突。完整门禁以本次证据为准。
- Limitations：只支持同库相同普通 schema、单整数主键和整数／文本字段；拒绝自增、外键与被引用表、特殊索引及显式事务。多层或兄弟 LCA、无共同基点、DIFF、其他冲突策略、复杂类型及按历史事件差分尚未实现；沿用分支已有的 v81。
### 2026-11-25 — 依赖环门禁诊断

- Fixed：代码清点的依赖环检查避免在稠密依赖图上重复遍历所有路径，仍拒绝有环图并报告环路径。
- Validation：依赖检查器单元测试通过；与独立拓扑消除算法对照全部 65,536 个四节点有向图，环的接受/拒绝一致。`make check` 与 `make inventory` 均因现存依赖环退出 2。
- Limitations：现有源码依赖环仍需修复；此更改不解除项目门禁，也未实现事务、查询或检索对齐。

### 2026-11-25 — 更新 MO 对齐基线

更新 README、兼容矩阵和路线图中的真实 RocksDB 接入、事务性 IVFFlat、命名快照、发布订阅、导入及分析执行现状。记录当前三组未完成机制及实现交付后再进入同配置验收的顺序。

### 2026-11-25 — 范围列块候选（验证中）

- Changed：RocksDB 派生列块候选使用有界行键范围，按完整区间失效，LOAD 按有限前缀累计跨解析批封存，读取按投影并拆回执行批。首次封存升级私有行表标记至 v4；保留 v1–v3 读取。
- Fixed：候选在事务结束时单独封存尾前缀，避免顺序分批 LOAD 重封尾前缀时撤销前一批的大范围；此前候选在 SF1 预检中出现部分行回退。
- Validation：内核定向测试覆盖跨批物理块、区间空隙写入、回滚和旧快照；SQL 和其他测试结果以本阶段产物为准。
- Limitations：候选仍需跨版本、故障恢复、真实 SQL 读写开销与同配置 SF1 验收；旧 reader 拒绝 v4 的实际行为待验证。原始单条 LOAD 的事务内存问题未改动。

### 2026-11-25 — DATE 列载荷编码

- Changed：规范形态的 DATE 列按四字节字段及 NULL 位图封存，非规范字符串保留 JSON；首次封存升级私有布局标记，读取兼容前两版。块目录、事务预算和失效规则不变。
- Validation：编码、旧版数据读取、混合更新删除回滚、重启、事务中进程强杀及 WAL 满盘故障后的重启恢复通过；MO 与候选在分批 SF1 上各执行 22 题预热和正式轮，88 个输出与 golden SHA 一致。Q6 投影编码载荷从 253129178 降至 168409028 字节；重复计时受跨卷和缓存混杂影响，证据见 column-read-stage。
- Limitations：旧版服务拒绝首次封存后的库；DATE 写入需编码并在读取时还原字符串，尚未证明稳定耗时或写入收益。封存各阶段故障注入、断电和物理介质故障未验证；满盘时提交结果可能未知，需恢复后确认；`make check` 和 `make inventory` 均受既有内核依赖环阻断，正式独立验收待完成。

### 2026-11-25 — 列块扫描诊断与批量读取取舍

- Changed：列块扫描遥测区分列载荷读取、解码、行间隙和下游处理。此前同快照 MultiGet 候选因未证明稳定净收益而撤销。
- Validation：同私有卷、相同预热顺序 ABBA 对照的 24 次 Q6/Q9/Q21 均通过 golden 和输出哈希；耗时与主机负载见 column-read-stage 记录。
- Limitations：样本存在顺序趋势和波动，不能据此证明 MultiGet 受益或回退；完整项目门禁此前受内核依赖环阻断。

### 2026-11-25 — RocksDB 只读探测与物理列扫描

- Changed：主键探测在同一只读算子内复用已解析的表和存储句柄。密集批写可以在当前 RocksDB 事务内封存物理列块，更新原行时同步撤销派生块。聚合按投影读列并依据首个 DATE 条件的块边界剪枝。单键内连接可以在有列块的探测侧直接检查批内的键，命中后再物化 SQL 行。
- Validation：验收覆盖快照、提交、回滚、原行回退、分批 SF1 和两引擎逐题输出，实测结果记在本次 direct-sql/RESULT.md。
- Limitations：列块只覆盖能由现有批执行器表示、范围足够密集并且落在预算内的行。首次封存升级 RocksDB 私有行表标记。写事务继续读取其自身的行修改，未封存的旧库按原行扫描。

### 2026-11-25 — 有界相关 EXISTS 候选集合（验证中）

- Changed：在同一只读视图的普通内连接中，针对有等值关联键和单个不等关联谓词的 EXISTS/NOT EXISTS，达到一定探测次数后尝试从外层连接构造候选键，并用内层残余谓词及分组最小/最大值构造有界摘要。整数候选和摘要采用紧凑表示，适用时按主键前缀读取候选组；相关子查询计划中重复的单整数主键查找使用受限的算子内缓存并重验连接条件。不支持的类型、预算超限和不适用的连接形状回退已有路径，稀疏主键探测保留。
- Changed：含子查询的多表内连接在已有完整小表统计和本地过滤条件时，可优先连接该小表；实际执行仍遵循连接内存预算，其他查询保留已有选择规则。
- Fixed：连接节点隔离临时 schema 的类型求值缓存，避免不同节点复用栈地址时误用列类型；摘要对可压缩的整数极值使用窄表示，超出范围时在预算内升级为宽表示。
- Validation：针对重复、NULL、不等、残余条件、同一事务快照和超预算回退的测试已运行；真实 Q21 容器复测与完整回归尚在进行，结果以 `q21-stage/RESULT.md` 为准。
- Limitations：本优化不改变公开 SQL 契约或存储格式；写视图和不适合摘要的形状仍使用既有路径，完整项目门禁目前受既有内核依赖环影响。

### 2026-11-25 — 连接顺序候选

- Changed：逗号内连接的主键查找链以无过滤来源开始、且没有完整统计的小型已过滤来源时，允许尝试连通的过滤优先顺序；两侧统计均未完整时优先尝试构建已过滤的一侧，沿用既有预算与溢写路径。
- Validation：JOIN 套件 21/21、格式与差异空白检查通过；2 CPU / 4 GiB 容器中的 SF1 分批数据上，两侧 22 题 golden 全通过且与旧版输出逐字节一致。候选 Q9 为 25.818 秒，旧版为 65.045 秒；单轮、固定顺序，不能外推。初版造成 Q7 溢写及 Q2 变慢，经收紧规划条件后复测通过。`make check` 和 `make inventory` 因既有内核依赖环退出，完整门禁未通过。
- Limitations：本次未实现 Q21 的去相关或 Q6 的持久列投影和块裁剪；局部过滤仅是启发式，不能保证适用于所有数据分布，稀疏探测仍走既有主键路径。

### 2026-11-25 — RocksDB SQL 候选构建

- Added：`make build STORAGE=rocks-sql` 和容器构建参数 `STORAGE=rocks-sql` 将现有 Go MySQL/Rust SQL 服务接到 RocksDB。主目录、行和索引在同步事务内发布，读事务持有引擎快照。独立库目录拒绝与 redb 主库混用。
- Validation：本地跨进程 SQL 强杀恢复覆盖 partial、precommit、committed 三种状态。动态列对象和事务并行优化的边界见 [ADR 0173](docs/adr/0173-rocksdb-sql.md)。

### 2026-11-23 — 批扫描定化解码内核

- Changed：持久行的 JSON 数组在类型化批扫描中由 schema 顺序字节扫描器直接抽取投影列，未投影列跳过而不经 serde 逐 token 反序列化。引用 MO CN 列批读取的投影语义（`pkg/sql/colexec` 列批算子、`pkg/vm/engine/disttae` 列数据读路径），在现有行格式上实现投影列直取。转义字符串、非规范数字、未知变体或行超出 schema 时安全截断已写列并整行回退 serde 路径，错误语义与既有行为逐字一致。
- Validation：新增 5 项单测覆盖 fast/serde 等价（全类型、部分投影与 NULL、超精度 DECIMAL 不窄化）、转义回退、失败状态与纯 serde 一致及超 schema 拒绝。全量回归绿：lib 151 通过/0 失败/1 设计忽略，`batch_plane` 集成 4/4，五套件（ivfflat、relation/transaction snapshots、vector_metrics、vector_ops）27 通过/0 失败/2 条件忽略，`cargo fmt --check` 与 `cargo clippy --workspace --all-targets` 退出 0。官方 mo-tpch `run.sh` 原样 Q6（对等 2CPU/4GiB 无 swap 容器、8 MiB redb cache、原样 SQL 与官方 runner）：cold 14,777ms→11,199ms（-24.2%）、hot 14,475ms→9,521ms（-34.3%），官方结果 `61660051.7967` 与基线逐字一致；遥测显示收益来自 json_decode_alloc_ms 5,132→3,197（-37.6%），行数 6,001,215 与批数 5,861 不变，下游/过滤/聚合时间持平。
- Limitations：收益限于行 JSON 的解析开销；Q6 剩余大头是 redb 页迭代与全行 payload 物理读取（冷.scan_total 11.19s 中 json 解码仅 3.20s），该部分属存储底座读取成本，由树外 redb/RocksDB 公平对照覆盖，不在本块范围内。物理列裁剪格式（持久层投影裁剪）是与底座选型交互的后续独立块。本块与继承的批面/向量 dirty 同文件混合，提交边界未分割，整体 commit 待后续授权统一处理。

### 2026-11-23 — IVFFLAT 距离与嵌套读取

- Fixed：平方 L2 候选按平方值排名。NULL 和与索引列精度不同的显式向量参数交由标量 SQL 路径处理。写事务在嵌套读取前释放 ANN 回表用的行表句柄，只物化既有预算内的候选行。
- Changed：保留两处与 VECF32 标量合同对应的断言纠正。旧 reader 回归按 v68 和采用 v1 布局的 reader 分别核验退出和拒绝原因。规范化一处批执行布尔表达式排版。
- Validation：新增无索引对照、平方距离和写事务内嵌套读用例。当前改动待 gg 实跑。旧产物身份、过滤 ANN 性能、官方端到端和 4 GiB 混压仍待验证。

### 2026-11-23 — IVFFLAT 按簇扫描与过滤 Top-N

- Fixed：无 WHERE 的 IVFFLAT 仅访问选中簇，用有限堆留存候选并在同一视图流式回表。带 WHERE 的向量距离排序使用普通精确 SQL Top-N，先过滤再截断，避免固定倍数候选提前丢弃满足谓词的行。保留 F32/F64 距离、取消及 ANN probe 边界。
- Changed：IVF 物理布局 v2 将载荷按簇组织，以独立行定位表维护同事务 DML。旧 v1 在 Immediate 启动事务升级，旧 reader 会拒绝新布局。行、质心、定位、索引及目录的事务边界不变。见 [ADR 0153](docs/adr/0153-transactional-ivfflat.md)。
- Validation：固定小型 fixture 上，1,000 条未探测簇数据下解码由 1,003 次降至 3 次，过滤回归由 0/10 行恢复为 10/10。聚焦检查覆盖向量 DML、回滚、旧读视图、租户、命名快照、重开、物理布局升级及故障与进程强杀。
- Limitations：带 WHERE 的一般谓词可能扫描基表，尚未验收过滤 ANN、真实掉电/满盘或官方向量差分与性能。两条既有 IVFFLAT F32 距离断言在修复前后同样失败。聚合 check 的 inventory 阶段超时，继承的批执行格式差异继续保留。

### 2026-11-23 — 租户、账户与跨账户快照恢复

- Added/Changed：按 ADR 0172 将快照元数据升至 v79，持久化 tenant owner 与非系统账户名称；系统 `moadmin` 与普通账户 `accountadmin` 复用各自管理边界，系统账户可为普通账户创建 account 快照。新增 `RESTORE ACCOUNT source{snapshot=...} [TO ACCOUNT target]`：源 owner 与目标 tenant 分离，原地或跨账户恢复先删除目标非内建用户库再克隆源副本，保留目标认证、用户和角色目录，跨账户对象分配新身份并推进目标临时库代际。旧 v78 系统 account 快照继续按 `sys` 读取，旧二进制通过统一版本检查拒绝 v79。
- Fixed：database/table 恢复共用快照 owner 的跨账户拒绝边界，并在查找副本前拒绝虚拟系统库；普通账户 account DDL 使用统一权限错误，共有关系绑定将缺库 1049 映射为 `Unknown database`。账户恢复复用保护库、发布订阅、ownership 与普通 DROP/CREATE 约束，目标角色和用户 ID 不错误继承来源账户。
- Validation：冻结 macOS arm64 候选 SHA-256 `23e132b5c7945f4bc5606f7266d3a1d74626f4036f1b2ac79210885c03dccfbc`。同一候选在固定 MO/tester、官方比较器和 READ COMMITTED 下完整通过未修改的四份官方文件：表级 **207/207**、账户级 **457/457**、数据库级 **213/213**、集群级 **420/420**；failed/ignored/abnormal、未报告、未执行、超时、结果解析和基础设施诊断均为 0。真实 PyMySQL 探针 **34 步**通过恢复与重启后的系统目录、历史快照、在线行、主键点查和唯一键点查，两次服务 exit 0。脚本单测 **21/21**、格式检查、内核全目标 `cargo check` 及八个恢复与相邻聚焦目标（**37 通过、4 个条件忽略**）通过。详见[最终机器审计](compatibility/results/2026-11-23-snapshot-restore-followup-final-audit-macos-arm64.json)。
- Limitations：这些数字是本地 v5 回放，独立核验仍待协调方执行，不据此宣布第一道门验收完成。`make inventory` 两次有界执行均未完成；全 workspace Clippy 保留 14 个指向未修改位置的 lint 错误，Go race 为 **172 通过、2 失败**（字符串元数据与 DECIMAL 组合，相关 owner 未修改，历史归因 `Unverified`），因此聚合 `make check` 未通过；`go vet` 通过。完整 workspace 测试两次遇到测试二进制 `_dyld_start` 停滞；重试在完成 6 个目标、160 通过后停止，未计全量通过。账号拓扑变化、已删除账户恢复、cluster→account、PITR、专门 crash/fault-injection、断电与格式迁移验收未扩张。未修改官方 SQL/result/comparator，未进入 SF1 或后续阶段，未使用宿主 6001、业务容器或业务数据卷。

### 2026-11-22 — 表级与集群快照恢复

- Added/Changed：按 ADR 0172 补齐系统 `moadmin` 的 `CREATE SNAPSHOT ... FOR TABLE`、六列 `SHOW SNAPSHOTS`、`RESTORE TABLE` 和账号拓扑不变时的 `RESTORE CLUSTER`。表级副本与恢复复用统一对象身份、行、索引、IVFFLAT 和自增克隆；表恢复保留同库兄弟表，目标库不存在时先创建。集群恢复按 `(tenant, database)` 配对删除和重建同名库，并在提交后推进实际删除库的临时库代际。新快照元数据由格式 v78 门控，旧记录通过默认字段继续读取。
- Fixed：所有活动账号的数据库、表、列和索引目录投影统一跳过内部快照 tenant，避免集群快照后及重开后的目录校验 fatal。恢复写入复用保护库、发布订阅、ownership 与普通 DROP/CREATE 约束；表恢复逐项处理目标目录错误，不再把非缺表错误当作可恢复条件。
- Validation：冻结二进制 SHA-256 `72a0f4fa33da494bce2ea91f5472e0ef04827682bdb24940ef5d93c0e6a41936`。未修改的官方 `restore_cluster_simple.sql` 在固定 MO/tester 与 READ COMMITTED 下 **420/420** 严格通过，failed/ignored/abnormal、未报告、未执行、解析和基础设施诊断均为 0，runner/tester exit 0/0。真实 PyMySQL 探针 30 步通过表快照历史读取、表恢复、兄弟表保留、自增继续写入及真实进程重启后的系统目录、新连接、在线行和 table/cluster 快照读取。内核全目标检查 exit 0，`relation_snapshots` **5/5**，七个相邻目标 **31 通过、4 个既有条件忽略、0 失败**。详见[最终机器审计](compatibility/results/2026-11-22-snapshot-restore-final-audit-macos-arm64.json)。
- Limitations：接受范围限于系统 account/table/cluster 快照、系统库表恢复和账号拓扑不变的集群恢复；完整官方表级文件未回放，其普通账号及跨账号部分不记为通过。account restore、跨账号恢复、账号拓扑变化、PITR、断电/崩溃/故障注入与格式迁移验收未运行。本阶段未运行聚合 `make check`；`code_inventory.py` 确认保留查询改动中的 `aggregate` 依赖环并持续输出诊断，已停止该检查且不计通过。未进入 SF1 TPC-H 或性能阶段，不扩大为完整开发替换达标结论。

### 2026-11-21 — 冻结差异、快照共同机制与同负载复验

- Fixed：按 `8420c98` 双方原始结果登记 36 个非匹配项和 11 个共同机制。修复 VECF32 L2 最终 f32 舍入、`protected_databases` 回读类型、CREATE DATABASE 与级联 DELETE affected rows、`mo_columns` 隐藏 rowid、保存结果/PREPARE 错误码及手工 SHOW 文本 wire 类型。最终 c3 统一重放 exit 0、耗时 316 秒，28 项转为 match；保留 READ ONLY 两项真实语义差异、估计统计一项设置差异、三项双方同错及两项 MO 单侧 PREPARE 差异，未修改比较器或预期。
- Added：按 ADR 0172 新增系统 account/cluster 快照、单表快照读取和系统数据库恢复，复用现有写事务、目录、行、索引和自增克隆。只支持 `moadmin` 与单表 SELECT；视图、外键、订阅库、JOIN、子查询和快照写入等显式拒绝。
- Validation：c3 的 1071 组配对为 `1063 match / 2 row_mismatch / 1 rust_error / 2 mo_error / 3 same_error`，这些配对数不是独立能力数。官方完整 TPCH 为 MO `1305/1305`、Rust `1254/1305`（51 failed）；四份选定文件双方严格通过，snapshot 文件 `162/162`、cleanup snapshot `73/73`。Rust 的 51 项失败分解为 17 个独立查询直接失败、17 个 query-cache 同形失败和 17 个结果读取连带失败；缺库/缺表连锁已消失。角色与发布订阅窄测 12 通过、2 ignored，Go 文本协议 4 通过，快照两项集成测试通过，`make inventory` exit 0、478 个代码文件。
- Validation：mysqlslap 原始 mixed 负载在 MO 完成 smoke/tier1/tier2/tier3（并发 1/1/4/8），Rust 在 smoke setup 0 的 `CREATE SCHEMA` 返回 1235，后续阶梯停止，没有 Rust OLTP 性能结论。SF0.05 TPC-H 共 432844 行，仅 q1/q6 通过双方行值、列名和列类型 preflight；q1 正式重复出现 1/3 `query interrupted`，不进入性能结论，q6 三次均一致且 Rust 中位时延为 MO 的 430.87 倍。原始命令、输入哈希、延迟、错误和资源数据见 `target/stage103-correction/benchmark/benchmark-summary-c3.json`。
- Limitations：功能门槛和通用性能门槛均未通过。完整 `make check` 按安排取消，不能声明本候选通过全量检查。快照尚未运行专门 crash/fault-injection/format 测试，不扩大持久化验收声明；MO DISK-V2 与 redb `Durability::Immediate` 的持久性保证不可比。详见[纠偏候选 c3](docs/same-host-comparison.md#8-纠偏候选-c3)。

### 2026-11-21 — 同机同负载能力与性能对比框架

- Added：新增 `cmd/mors-compare`、`internal/compare` 和 `compatibility/workloads/stage103.json`，以同一 Go MySQL 驱动、UTC、utf8mb4、READ COMMITTED 和会话时区执行固定 MO/mo-rust 输入。工作负载覆盖第 82–101 块各一个代表场景、16 行 MOI `workflow_app` 合成数据及索引、窗口查询和官方 TPCH 小数据集；官方 DDL、八份 INSERT、计数、q1/q6 直接只读加载固定 MO 源码并逐文件哈希。原始报告保留行值、NULL/空串、列名/类型、错误、逐操作纳秒时延、批次墙钟、吞吐、资源和存储；只有双方 preflight 成功且行值和列名一致的查询才可测量，预热/正式偏差和错误会取消性能资格。详见 [ADR 0171](docs/adr/0171-same-host-comparison.md)与[操作说明](docs/same-host-comparison.md)。
- Added：`scripts/mo_compare.py` 为双方创建独立容器、空卷和动态 loopback 非 6001 端口，统一 2 CPU、4 GiB memory、8 GiB memory-swap，保存版本、镜像、二进制、输入、资源和受保护容器前后证据；Colima 端口不可达时使用本进程独立 SSH 转发。`scripts/mo_regression.py` 新增外部非 6001 端点入口，复用原 tester/comparator 回放完整 TPCH scope 并提取四份指定文件。主库格式、ABI、feature bits、预算和持久化语义不变，无新增产品依赖。
- Fixed：冻结镜像构建显式选择基础镜像已安装的 Rust 1.97.1 rustc/cargo，避免 rustup 为构建未使用的 rustfmt/clippy 组件同步远端 channel 元数据；编译工具链版本和 Docker 运行时契约不变。
- Fixed：首次双容器运行在 MO readiness 阶段因 go-sql-driver/mysql v1.10.1 默认禁用 `mysql_native_password` 而失败，未形成 SQL 或性能结果。统一客户端现显式启用并在原始报告记录 `allow_native_passwords`，缺失或禁用该参数会被拒绝；新增认证配置与报告完整性测试，失败目录保留原样。
- Fixed：首次完成 SQL 的运行暴露逐操作 `duration_ns=0` 和平均容器 CPU 超过 2 上限两个框架错误，旧性能比率全部作废。执行结果改用命名返回值让 defer 写回真实纳秒时延；平均 CPU 改用资源快照实际采样窗口作为分母并明确包含采样开销。报告现拒绝零时延、非正采样窗口及与原始批次重算不一致的汇总，新增真实 driver 时延和 CPU 窗口测试。
- Fixed：首次有效测量在官方 tester 结尾遇到能力场景遗留 publication 的双侧清库诊断。统一比较器新增 `-readiness-only`，先确认双方 SQL、认证和会话初始化可用；官方 TPCH 完整生命周期随后在空容器执行，再运行保留自定义状态的能力与性能负载。既有 tester/comparator 和四份文件严格判定不变。
- Validation：Go 对比包及 CLI 的 race 测试通过；Python 对比与既有 regression 共 21 项测试及 py_compile 通过。真实工作负载只读校验为 20 个能力场景、14 份输入和 5 个性能查询。最终产品提交 `8420c9836b694fdbd1959e288b9ee48d1bb5c981`、镜像 `mors:stage103-8420c98` 和实际 runner SHA256 `8f0dedfc555563028ab17f86c8307e4788c30e9a78d7c5bc23d51f902e2564d8` 已完成双容器测量：2132 条普通正确性结果及 10 条 preflight 组成 1071 组完整配对，状态为 1035 match、25 metadata_mismatch、4 row_mismatch、2 rust_error、2 different_errors、2 mo_error、1 same_error。五条查询均满足双方成功、行值及列名一致的性能资格；15000 次正式测量、100 次预热和 60 个批次无错误或跳过，所有时延为正且行摘要匹配 preflight。三个 MOI 小查询本批 Rust 中位时延较低；TPCH q1/q6 的 Rust 中位时延为 MO 的 **43.01–63.51 倍**。最高容器 `memory.peak` 为 MO 1,127,612,416 bytes、Rust 28,536,832 bytes；CPU、在线非原子存储样本和逐查询数据见[冻结结果](docs/same-host-comparison.md#6-历史冻结基线8420c98未通过功能门槛)。官方完整 TPCH scope 为 MO 1305/1305、Rust 917/1305（388 failed）；MO 四份指定文件全部严格通过，Rust 的 DDL 11/11 和计数 8/8 通过，q1/q6 各 0/2。Rust q1/q6 因前置 snapshot/restore 未实现且已执行 DROP 而报 `unknown database tpch`；独立重载后的比较器 preflight 行值及列名一致，官方严格失败不变。详见[最终机器审计](compatibility/results/2026-11-21-same-host-comparison-final-audit-macos-arm64.json)。
- Limitations：接受范围仅为本块固定输入、合格 SQL 批次和当次容器资源观察，`same_host_comparison_framework_accepted=true`、`all_five_performance_queries_eligible=true`，`selected_official_files_accepted_for_rust=false`、`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`、`general_rust_performance_advantage_demonstrated=false`。本批结果未通过 profiling 分离 Go 的贡献，`isolated_go_optimization_demonstrated=false`；FFI 微基准只支持批量边界设计。MO quickstart DISK-V2 与 mo-rust redb `Durability::Immediate` 不等价，真实断电和满盘恢复未验证；能力场景不是完整功能矩阵，跨账号订阅重连、S3 网络 IO、生产规模、长时和分布式结论未验证。未修改官方 case/result/tester/comparator，既有 `RSMetaData.java` 补丁保持原样；受保护容器前后逐字一致，本块容器和卷均已清理，未触碰宿主 6001、`matrixflow-mo` 或既有 MO 数据。

### 2026-11-21 — 可替换容器镜像与非 6001 Compose

- Added：`deploy/Dockerfile` 使用 Go 1.25.7、Rust 1.97.1 多阶段构建和 Debian bookworm-slim 运行时，镜像以 UID/GID 10001 运行并记录源码 revision 与 Linux 二进制 SHA256。新增 `mors ping` 真实 MySQL 认证健康检查；`mors serve --allow-non-loopback` 通过 `ServeWithOptions` 显式开放容器监听，默认 loopback 行为保持不变，所有监听继续强制非空用户和密码。`deploy/docker-compose.yaml` 默认使用 `mors:local`、`mors-mo`、`mors-mo-data`、`mors-moi` 和宿主 `127.0.0.1:16001`，空卷由服务初始化，默认隔离级别为 READ COMMITTED。`deploy/matrixflow-mo.override.yaml` 复用 Matrixflow 的 `mo` 网络身份并替换镜像、命令、认证、端口和数据卷；替换方法及 Colima loopback 隧道见[容器替换说明](docs/container-replacement.md)，监听边界见 [ADR 0170](docs/adr/0170-container-replacement-listener.md)。主库最高格式 v77、ABI 14、feature bits 31、64 列和 16 MiB 扫描/写集预算不变，无新增依赖或 spill。
- Validation：最终镜像 `mors:stage102-c5dc274` 的 revision 为 `c5dc27440fb3c29ded95e6e7cef8c0ee52d695d7`，image ID 为 `sha256:59dd5516420317c5e36001a99eea8e6574549ecca3fe5db8b1f7141ab33984c7`，Linux arm64 二进制 SHA256 为 `8829dd95b61ec7a4c184a587c3c2a943bb10a253e61647db68be16fa44a37f66`，构建 exit 0。独立空卷、容器及宿主正确认证、容器网络 `mo:6001`、DDL/DML、8 次重连、重启读回、独立卷挂载、UID 和二进制溯源等 18 项汇总断言全部通过；两个错误密码探针均按预期 exit 1。fresh focused `TestFeatureSuiteWorkspaceLifecycleUsesProductSDK` exit 0，Matrixflow override 合并配置九项断言通过，Matrixflow 服务未启动或停止。`kb-single-file-regression-mo`、`mf-pr22011-cj-mo` 的 running/StartedAt 前后不变；本块容器、卷、网络和隧道均已清理，宿主 16001 无 listener。首次容器终验因 Colima 0.10.3 的 VM loopback 发布端口未出现在 macOS 宿主而 exit 1；保留原证据后，使用独立 `ControlMaster=no`、`ControlPath=none` SSH 隧道重跑并通过。首次 override 自定义断言误查网络键而 exit 1，修正断言后九项全过，产品 Compose 配置未改。
- Validation：冻结 `bin/mors` SHA256 为 `bdb0165bbed5f59ed7479548ce6bd6f9abff00992ed818d2c9beff61675ff93b`（size 43570546，mtime `2026-11-21 16:57:46 +0800`），与 `target/stage102-verification/final-host/candidate-mors-final` 字节一致。完整 `make check` exit 0，耗时 6892.57 秒；`make inventory` exit 0，库存为 **469 个代码文件、151419 物理行**。第 82–100 块及 `comment/comment.sql` 共 **47 份**未改官方文件在同一候选串行回放：最终 **7836 total、5765 success、2041 failed、30 ignored、0 abnormal**。相对原始基线新增成功 **265**、共同错误块变化 **144**；相对第 101 块新增成功 **181**、共同错误块变化 **86**。两组丢失成功、原始及无法配对新增错误行、错误迁移均为 **0**；分别复核 423 个最终、423 个原始基线和 423 个第 101 块证据产物。7 份严格完整通过，40 份 runner exit 1，其中 39 份 tester exit 1；`metadata/information_schema.sql` tester exit 0、权限清理诊断使 runner exit 1。`window/window.sql` 相对第 101 块从 **557/509/3/1** 变为 **738/329/3/0**，其 181 条新增成功及清理诊断消失仅登记为本次回放观察，因果为 **Unverified**，不归因于部署提交。详见[逐文件机器结果](compatibility/results/2026-11-21-container-replacement-official-macos-arm64.json)、[最终机器审计](compatibility/results/2026-11-21-container-replacement-final-audit-macos-arm64.json)和[回归记录](docs/mo-regression.md#2026-11-21-可替换容器与非-6001-compose-汇集回放)。
- Limitations：`container_image_and_non_6001_compose_accepted=true`、`focused_fresh_moi_lifecycle_in_container_accepted=true` 仅覆盖上述有界范围；focused MOI 日志继续保留 `scope_full=false`、`native_complete=false`、`product_complete=false`、`native_run_passed=false`。部署行为没有直接官方 SQL 覆盖，`selected_official_files_accepted=false`、`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`。初次官方回放后核对因 MO 仓库出现未跟踪 `.worktrees/` 而 exit 1，来源为 **Unverified** 且目录完整保留；后续 tracked-only 核对 exit 0，MO tracked 工作树和索引无差异，tester revision/status/patch 与冻结二进制均未变。官方 case/result/resources/comparator 与 Matrixflow 源码未改；tester 仅保留既有 `RSMetaData.equals` null/列数防护，补丁 SHA256 `feeb04112b797ee5f55ac90baa2d3a45d9263942a6afe6954e32c06ecd00ac91`。完整 Matrixflow 产品套件、1009、make experiments、真实断电和满盘恢复未运行，第 103 块同机同载比较框架未执行；未清理 target，未触碰宿主 6001、`matrixflow-mo` 或既有 MO 数据。

### 2026-11-21 — fresh MOI 启动与开发替换集成

- Fixed：真实 fresh MOI 的生产 DSN 经透明代理使用 go-sql-driver v1.9.3 时，最后一行与 EOF 的分离读取会覆盖驱动尚未复制的 `@@max_allowed_packet` 借用切片，报 `invalid max_allowed_packet value`。受控只转发代理复现了与真实启动相同的损坏值，新版驱动在同一分包下正常。按固定 MO 的响应缓冲机制，非流式 MySQL 结果现由协议 owner 使用 16 KiB 有界写入缓冲并统一刷新，小包行值和尾部 EOF 同批交付；MySQL 包边界、序号和 Cell 编码不变，流式结果及所有输入/响应预算不变。协议回归修复前确认最后一次 socket 写入只有 EOF，修复后逐包序号及最后行+EOF 合写通过；保留上游读取批次的代理下旧新驱动均建连成功。最终验收结果见本块 Validation 与 Limitations。详见 [ADR 0017](docs/adr/0017-mysql-packet-budget.md#第-101-块补充非流式结果响应的有界合写2026-11-21)。
- Fixed：最终官方回放发现 `ALTER TABLE ... ADD FULLTEXT(column)` 的匿名索引由共同命名器分配后缀后，写入路径仍按原列名查找新定义，返回 fatal `new index definition is missing` 并使后续语句进入 engine stopped。现保留并使用实际生成的索引名完成后续回填、格式与目录提交；focused Rust 测试先在旧实现复现 fatal，修复后完整 `fulltext` 目标 **6/6** 通过。无新增存储格式、ABI、依赖或预算变化，已纳入同一冻结候选的最终验收。详见 [ADR 0091](docs/adr/0091-secondary-indexes.md#第-101-块补充匿名-alter-fulltext-使用实际生成名)。
- Fixed：最终官方回放的最小 Connector/J 8.0.15 复现与只读协议记录定位到建连语句 `SET character_set_results = NULL` 被通用变量分派拒绝。按固定 MO 字符串变量转换规则，会话现保存该变量，NULL 回读为空字符串，`DEFAULT` 与 `SET NAMES` 恢复 `utf8mb4`，普通/`SESSION`/`@@session` 作用域进入同一分派；GLOBAL、参数化、数字值和其他转码字符集继续拒绝，结果字节仍使用 UTF-8。Rust 回归先失败后通过，真实 Go MySQL 驱动的回读及 Unicode 往返、同版 Connector/J 精确参数建连通过。无新增存储格式、ABI、依赖或预算变化。详见 [ADR 0119](docs/adr/0119-string-expansion.md#connectorj-初始化与结果字符集会话状态2026-11-21)。
- Fixed：完整 no-debug 门禁发现 `string_search` 仍把 `DATE_FORMAT(...,'%V')` 列为拒绝项；该周格式自 `707cfa926126c0cc22bcb40b62fc78648efd625f` 起已由共享 `calc_week` 实现并有固定 MO 正向证据。独立 fresh 固定 MO 实测该日期 `%V=08`、`%X=2024`、`%v=09`、`%x=2024`，本次只把遗留负向断言改为 `%V=08` 的精确结果断言，保留非法日期等负向用例，生产日期实现与格式边界不变；参考实例已关闭且端口无监听。
- Fixed：完整 no-debug 门禁发现 `string_assignments` 仍按旧 DECIMAL65 上限拒绝数值字符串默认值。独立空数据固定 MO 实例实测 `TEXT DEFAULT 0.<39 个 1>` 和 66 位整数均精确保留，`1e999` 仍在 parser 拒绝；Rust schema 默认值绑定对非科学计数法的 TEXT/BINARY 数值字面量直接保留原文本，再复用既有目标类型 assignment，不再先经 DECIMAL65 转换。`string_assignments` 7/7 通过，参考实例及端口已关闭，已纳入同一冻结候选的最终门禁与回归。
- Added/Changed/Fixed：完成真实 Matrixflow fresh 启动聚焦验收。已为 MOI 系统资源和 worker 元数据分离 SQL/wire 请求 4 MiB、native JSON 请求 8 MiB、逐语句 prepared long data 4 MiB 和完整响应 8 MiB 预算，单个表达式结果、DISTINCT 状态和保存结果记录保持原预算；补齐表 COMMENT、索引前缀、SET NAMES、驱动 `_binary` 插值及带前导注释的事务设置。账号、用户、角色和授权 DDL 的自定义分派识别语句主体前的 SQL 注释，保留主体注释、权限和参数绑定边界。保存查询结果变量复用同一词法边界，带前导注释的 GLOBAL/SESSION 设置进入既有权限和持久化路径，主体注释继续拒绝。动态 `mo_account` 增加 `status/created_time/comments`，新账号在既有账号事务中持久化 UTC 创建时间并复用未发布的 v76 完整格式初始化链；当前支持的账号状态投影为 `open`，无历史时间和评论时返回 NULL。账号记录损坏时间在重开时 fail-closed。网关认证按固定 MO `GetTenantInfo` 复用同一账号/角色目录，在没有原始 `:` / `#` 时还原大写 `%3A`，支持 Matrixflow `url.QueryEscape` 的租户 DSN；原始分隔符优先，小写转义及混合分隔符不隐式接受。保护库 SHOW/SET 统一识别语句主体前的 SQL 注释，主体注释继续拒绝。CREATE TABLE 接受无参数的 canonical `ENGINE=InnoDB` 声明并在 clause-shape 比较中消除本机不存在的存储引擎字段，其他引擎和带参数形式继续返回 1235。写事务中含子查询的普通表扫描先按既有 16 MiB/100,000 行预算物化，再释放 redb 行表句柄执行嵌套读取，修复相关 EXISTS 投影导致 Engine fail-closed 的生命周期错误；UNION 分支在 EXISTS 下保留去重、排序和偏移所需列值，EXISTS LIMIT/OFFSET 的内部测试预期按既有成功行为修正。数据库级 `CREATE/DROP/ALTER TABLE`、`CREATE/DROP/ALTER VIEW` 和 `SHOW TABLES` 支持 MOI 的逗号权限列表，所有角色与权限在同一事务校验和写入，失败不留下部分授权。`GRANT/REVOKE <role> TO/FROM <初始管理员>` 复用现有 membership、grant option、grant time 和动态 `mo_user_grant`；非系统租户初始管理员在内部成员键使用保留用户 ID 0，外部目录仍为用户 ID 2，内建 `public/accountadmin` 投影保持不变。该新持久形状由 v77 门控，v76 保留键、系统租户 ID 0、孤儿身份及无效角色均 fail-closed；普通用户授权不升级格式。动态 `mo_user` 新增 `default_role`，普通用户直接投影既有持久角色 ID，root、初始管理员和 public 使用既有内建目录 ID，可与 `mo_role` 按真实角色 ID JOIN，角色重命名和重开保持同一事实；不新增存储格式。发布订阅 DDL 与 SHOW 分派接受 Matrixflow 驱动添加的前导 SQL 注释，先识别语句归属再检查主体注释；普通建表等非目标语句交还通用 parser，目标语句主体注释继续显式拒绝，发布、订阅、权限和持久化路径不变。完整 statement 的 AST 绝对深度上限从 24 调整为 128，以容纳 Matrixflow 生产 repository 固定每批 100 个身份的三项 AND / 多项 OR 查询；129 项形状仍显式拒绝，sqlparser recursion limit 24 不变。连续同一运算符的 AND/OR maximal chain 独立限 512 个操作数，parser 在小链上保留原 AST，达到阈值后按叶顺序构造平衡树，使 Visitor、Clone、Drop 和求值看到有界深度，避免仅提高深度上限后在 8 MiB 执行栈上溢出；混合嵌套和其他表达式保持原路径，64 列、16 MiB 扫描/写集及 4 MiB 表达式结果预算不变。SAVEPOINT/RELEASE SAVEPOINT 按固定 MO 返回成功空操作，ROLLBACK TO SAVEPOINT 明确拒绝，避免伪造部分回滚。集中回归同步修正 ENGINE=InnoDB、可选 INTO 的 INSERT IGNORE 和精确 DECIMAL 字符串计数的遗留断言，实际执行语义由既有能力块及固定 MO grammar/共同算术计划支持。详见 [ADR 0119](docs/adr/0119-string-expansion.md)。
- Added/Fixed：SELECT/JOIN 表源支持固定 MO grammar 的 `USE/IGNORE/FORCE INDEX|KEY`、可选作用域、多个提示、空列表和 `PRIMARY`，在授权后校验真实目录名称，未知索引返回 1176；提示不改变现有行源选择，DUAL、非 SELECT、MSSQL table hint 和启用角色 remap 的 hint 查询显式拒绝。直接 JSON 列与文本的 `=`/`<>` 按固定 MO 的 JSON→VARCHAR 转换执行：字符串去引号，object/array 使用规范化带空格文本，JSON null/布尔转为 `null`、`true/false`，SQL NULL 保持三值逻辑；直接 JSON 排序比较仍拒绝。两项修复均复用普通执行和二进制/SQL PREPARE 的共享绑定，不改变存储格式、ABI、64 列或 16 MiB 扫描/写集预算。详见 [ADR 0090](docs/adr/0090-json-columns.md)、[ADR 0091](docs/adr/0091-secondary-indexes.md) 和 [ADR 0167](docs/adr/0167-role-rewrite-rules.md)。
- Fixed：独立 MO 4.2.6 空实例证实 Matrixflow saga 依赖显式主键无冲突时的二级唯一键 ODKU 更新；固定 MO revision 对同形状返回 1062。`DuplicateState` 现把该单一旧行冲突交给既有更新路径，覆盖自增主键加复合唯一索引的 `pending → running → completed`，跨不同旧行的多唯一冲突仍保留固定 MO 的 1062。4.2.6 对后一形状选择首个冲突且更新 affected rows 为 2，Rust 本块保留既有 1062 和每替换行计 1 的合同。详见 [ADR 0127](docs/adr/0127-insert-on-duplicate-key-update.md)。
- Fixed：修复 READ COMMITTED fresh MOI 中 `SET GLOBAL protected_databases` 与持写者读取 GLOBAL 缓存的锁顺序循环。SET 等待数据库写许可时不再持有缓存写锁，取得许可后重新校验当前值，并在同一写许可内按提交顺序发布缓存；禁止直接清空、空赋值不升版及提交前后故障恢复合同不变。focused 回归先以 exit 101 复现缓存锁等待，修复后通过；真实 ai fresh 的循环等待采样和 MOI exit 1 证据保留在 `target/stage101-verification/`。
- Fixed：完整 no-debug 门禁补充覆盖三类既有断言与分派边界：空位串参与文本拼接时不再预计算整数算术类型；`large_cleanup` 的普通 SELECT 断言按 ADR 0120 的流式输入和最终响应预算验收，继续覆盖原rollback、索引及大对象清理，生产 16 MiB 扫描/写集预算不变；通用 MySQL tokenizer 无法扫描无空格 `'user'@'host'` 时，仅对 CREATE/ALTER/DROP USER 回退到既有 UserDialect，其他语句分派不变。三处均由完整门禁真实失败后定位，focused 复验通过，历史失败日志保留。Parquet 测试的 loopback S3 辅助服务在 nonblocking listener 接受连接后显式恢复带超时的阻塞读取，避免 macOS 请求尚未可读时辅助线程以 WouldBlock 退出；生产 LOAD 路径不变。
- Fixed：单表 ORDER BY 的限定源列不再被同名 SELECT alias 捕获。普通执行保留 qualifier，存储视图在去 alias 时改写为持久表名；绑定和求值共用当前 SELECT 的 scope 列元数据，本地 qualifier 优先于关联外层作用域，列歧义、缺失和跨阶段存储名检查保持显式错误。schema 只对应 JOIN 子树时不解析父上下文中的兄弟来源；聚合在既有 GROUP BY 匹配前复用同一源列解析。未限定 alias、序号、HAVING、普通表达式及关联子查询路径不变，无新增预算、存储格式、ABI 或 wire 变化。详见 [ADR 0106](docs/adr/0106-independent-predicate-subqueries.md#2026-11-21-当前-select-限定源列接续)。
- Validation：saga 原表形状 focused 测试修复前返回 `(saga_id,step_index)` 1062，修复后 ODKU、二级索引、INSERT IGNORE、INSERT SELECT 和自增相邻五目标合计 **37 通过/0 失败**；独立 4.2.6 探针及失败连接、容器清理证据位于 `target/stage101-verification/mo426-odku/`。前导注释新增账号直连、二进制 prepare/execute、SQL PREPARE/EXECUTE、用户/默认角色/授权及权限伪装回归 2/2 通过，相邻 SQL prepare 与用户 DDL 目标合计 9/9 通过，Rust fmt 通过；URL 转义账号登录回归先在旧实现复现 1449，修复后账号管理员与显式角色 focused Go race 测试 1/1 通过；查询结果前导注释回归先复现 1064，修复后 focused 1/1、完整 `query_results` 目标 9/9 通过，Rust fmt 通过。日志位于 `target/stage101-verification/`。fresh RC MOI 候选 i 真实暴露 `mo_account.status` 缺失，候选 j 暴露带 `/* cloud_nonuser */` 的账号 DDL 分派失败，候选 k 暴露 `%3A` 租户认证失败，候选 l 暴露带前导注释的 `SET GLOBAL save_query_result` 分派失败，候选 w 定位到相关 EXISTS 写事务重复打开 `rows_v1`，均未计为通过。IAM 原形状回归先复现相同存储错误，修复后完整 `predicate_subqueries` 目标 25/25 通过；修复前候选同时用于区分并确认既有 UNION EXISTS 列形状错误。数据库七项权限列表及管理员角色授权均先取得 focused red；修复后管理员授权覆盖失败原子性、grant option、跨租户隔离、重开、撤销、角色/账号删除和 v76 保留键拒绝，角色成员、授权目录、行列规则及扩展授权四个相邻目标合计 **23 通过/0 失败/3 个条件忽略**。候选 u 在真实 MOI 中越过七项权限列表并暴露初始管理员 20101，未计为通过。候选 v 越过管理员授权并暴露 `mo_user.default_role` 缺失；该查询先取得 focused red，修复后系统/租户同名身份、MOI 原 JOIN、重开及角色重命名回归通过。候选 aa 暴露 `/* cloud_nonuser */ SHOW PUBLICATIONS` 的 1235；已排除测试故障注入并用冻结候选直连复现，新增 DDL/SHOW 前导注释集中测试先失败后通过，完整发布订阅目标 **5 通过/0 失败/1 个条件忽略**。候选 ab 随后暴露带前导标记且主体含行注释的普通 `CREATE TABLE` 被误截获；新增穿透回归先复现 1235，修复后 focused **1/1**、完整发布订阅目标 **6 通过/0 失败/1 个条件忽略**。未修改的 Matrixflow 生产 repository 100 身份探针先复现 1064 `SQL expression depth exceeds 24`，focused Rust 回归也在旧实现失败；仅升至 128 后又在 8 MiB 执行栈溢出，64 MiB 仅用于定位。迭代布尔链最终形态 focused **1/1** 通过；完整 `local_sql`、`string_functions`、`string_composition` 和 `charset_collation` 初次暴露三个遗留断言，修正后合计 **44 通过/0 失败**。最终冻结 `bin/mors` SHA256 为 `91a46b46f37a50323cece0d3f01ceeffaa9af1d0a9313615a984d15023765f7d`（size 43309298，mtime `2026-11-21 11:35:00 +0800`），与 `target/stage101-verification/final/candidate-mors-final` 字节一致。完整 `make check` 以 exit 0 完成，耗时约 4704 秒；`make inventory` 以 exit 0 完成，库存为 **469 个代码文件、151315 物理行**。未修改 Matrixflow `86f6cd7fb2bc43a013d68dffa196378ca0309980` 的独立源码、生成资产和新编译测试二进制，在全新空数据及隔离端口 16101 上完成 focused `TestFeatureSuiteWorkspaceLifecycleUsesProductSDK`，进程 exit 0，覆盖 fresh system/tenant schema、seed、系统资源、账号/用户/默认角色和运行时停止；8 次重连及重启目录均为 3 accounts、1 user、2 roles、2 user grants、35 role privileges。未修改生产 work-item repository 探针完成 100 条批量、207315 字节单条写入和读回，`catalog_items=121`、`readback_count=176`，不作为性能指标。第 82–100 块及 `comment/comment.sql` 共 **47 份**未改官方文件在同一候选串行回放并逐语句比较：成功从 **5500** 增至 **5584**，新增成功 **84**，丢失成功、原始及无法配对新增错误行、错误迁移均为 **0**，共同错误块变化 **95** 处；7 份严格完整通过；其余 40 份 runner exit 1，其中 39 份 tester exit 1，`metadata/information_schema.sql` tester exit 0 但清理权限诊断使 runner exit 1。最终 7836 条中保留 **2221 failed、30 ignored、1 abnormal**；423 个最终及 423 个有效基线证据产物全部复核，`metadata_compared=true`。详见[逐文件机器结果](compatibility/results/2026-11-21-fresh-moi-official-macos-arm64.json)、[最终机器审计](compatibility/results/2026-11-21-fresh-moi-final-audit-macos-arm64.json)和[逐文件回归记录](docs/mo-regression.md#2026-11-21-fresh-moi-启动租户链路与第-82100-块汇集回放)。
- Limitations：`focused_fresh_moi_lifecycle_accepted=true` 仅覆盖上述 SDK/workspace 生命周期；日志保留 `scope_full=false`、`native_complete=false`、`product_complete=false`、`native_run_passed=false`。`selected_official_files_accepted=false`、`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`，未达到完整 MO/MOI 兼容或开发替换达标线。RR fresh MOI 在初始化写入时按既有设计返回 1205，当前集成使用固定 MO 默认的 READ COMMITTED。官方 case/result/resources/comparator 与 Matrixflow 源码未改；tester 仅保留既有 `RSMetaData.equals` null/列数防护，补丁 SHA256 `feeb04112b797ee5f55ac90baa2d3a45d9263942a6afe6954e32c06ecd00ac91`，与冻结 `tester-pj.patch` 逐字一致，本块没有新增 tester 或 comparator 修改。完整 Matrixflow 产品套件、1009、make experiments、真实断电和满盘恢复未运行，第 102、103 块未执行；未清理 target，未触碰 6001、matrixflow-mo、fy_docker_mo 或既有 MO 数据。

### 2026-11-20 — Publication / Subscription 与动态目录

- Added/Changed/Fixed：实现 `CREATE/ALTER/DROP PUBLICATION`、`CREATE DATABASE ... FROM <account> PUBLICATION ...`、8 列 `SHOW PUBLICATIONS`、9 列 `SHOW SUBSCRIPTIONS [ALL]`，以及动态 13 列 `mo_pubs`、12 列 `mo_subs`。发布、授权、候选订阅和实际订阅共用 v75 `publications_v1` / `publication_subscriptions_v1` 持久事实与事务快照；状态 0/1/2 分别表示正常、未授权和发布已删除。订阅库保留本地数据库身份，schema、表清单、行、普通/IVFFLAT 索引、视图定义和 CLONE 读取实时解析到发布者租户键；订阅目标的 DML、DDL 和 LOAD 在执行或 I/O 前拒绝。动态 `mo_tables/mo_columns` 与 information_schema 合并有效订阅关系，`ACCOUNT ALL` 覆盖后建账号。独立 `keys` 与 `publication_storage` owner 消除存储到 SQL 引擎的反向依赖。目录扫描沿用 16 MiB/100,000 条预算，64 列、16 MiB 扫描/写集、ABI 14、feature bits 31 不变，无新增依赖。详见 [ADR 0169](docs/adr/0169-publication-subscription.md)。
- Validation：最终同一 SHA256 `ec2e7ba080387df33fcd122cd32d38cc435d92b021bdb2fc2784a407021f4157`（size 43159666，mtime `2026-11-20 18:24:18 +0800`）串行回放五份未改官方文件。`pub_sub.sql` 从 **17/20/0/0** 变为 **36/1/0/0**，`pub_sub2.sql` 从 **153/201/0/0** 变为 **256/98/0/0**，`pub_sub3.sql` 从 **36/35/0/0** 变为 **59/12/0/0**，`pub_sub4.sql` 从 **5/4/0/0** 变为 **8/1/0/0**，`publish_subscribe.sql` 从 **62/193/0/0** 变为 **191/64/0/0**。合计新增成功 **277**，丢失成功、原始及无法配对新增错误行、错误迁移均为 **0**；共同错误块变化 **97** 处并完整留档。最终 25 个 Rust 目标 **124 通过/0 失败/11 个条件忽略/1 个显式排除**，发布订阅 5/5 含真实 v74 reader，故障/强杀恢复另 1/1。18 项脚本单测、make build（107.01 秒）、全目标 Clippy（389.48 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **467 个代码文件、147586 物理行**；45 个最终证据产物及 45 个基线产物纳入[机器审计](compatibility/results/2026-11-20-publication-subscription-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-publication--subscription-与动态目录)。
- Limitations：`selected_official_files_accepted=false`，五份 tester/runner exit 均为 **1**，分别保留 **1、98、12、1、64** 条失败，没有 strict complete scope。当前接受范围以 ADR 和 Matrixflow 原形状测试为界，完整 MO 发布订阅语法、分布式对象复制及全部官方结果差异未接受。既有 `account_directory::invalid_names_are_rejected_without_format_upgrade` 继续单列排除且不计通过。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；真实 Matrixflow 进程验收留到第 101 块，真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。

### 2026-11-20 — 有界 S3 Parquet LOAD DATA URL

- Added/Changed/Fixed：实现 Matrixflow 原形状的 `LOAD DATA URL S3OPTION {...} INTO TABLE db.table PARALLEL 'TRUE'`，并增加本地 Parquet option map 共用执行链路。专用有界 parser 接受多行双引号 option、反引号两段表名和末尾分号，未知选项、CSV 修饰符、LOCAL、多文件及额外子句显式拒绝。目标 INSERT 权限、ownership、protected_databases、系统表和临时表检查先于文件或网络 I/O；PREPARE 只校验语句、目标和列。S3 使用静态凭证、path-style、HEAD 大小/ETag、条件 range GET、5 秒连接及 30 秒请求总超时，10ms 轮询取消；压缩输入、转换行和最终写集均为 16 MiB，最多 100,000 行，schema 深度 32、节点 4096，既有 64 列预算不变。顶层字段大小写不敏感映射，primitive/decimal/date/time/timestamp 转为现有 Cell，nested 仅写入 JSON/TEXT 并复用 MO 风格 JSON 分隔符；TIMESTAMP NANOS 和非有限浮点明确拒绝。独立 `WriteInput::Load` 复用原子 INSERT 写事务，普通 INSERT SELECT 预算分支不变。新增锁定 `bytes 1.11.1`、`futures 0.3.32`、`object_store 0.14.2 (aws)`、`parquet 60.1.0`、`tokio 1.49.0`，未启用 Arrow；266 个解析包完成许可证清点。主库格式 v74、ABI 14、feature bits 31、wire 和 spill 不变。详见 [ADR 0168](docs/adr/0168-parquet-load-data.md)。
- Validation：最终同一 SHA256 `6aa36bc508d29c00cd1f075cf49ae016d4aee332d5959ff9ec02220f72d6465e`（size 42896178，mtime `2026-11-20 15:16:20 +0800`）串行回放两份未改官方文件。`load_data/load_data_parquet.sql` 从 **87/101/0/0** 变为 **142/46/0/0**，新增成功 **55**；`load_data/load_data.sql` 保持 **183/180/2/0**。两份丢失成功、原始及无法配对新增错误行、错误迁移均为 **0**；共同错误块变化 **32+96=128** 处，来自专用 LOAD 的显式诊断，完整留档。最终 16 个 Rust 目标 **81 通过/0 失败/6 个条件忽略/2 个显式排除**，其中 Matrixflow 原 S3 语句 focused **2/2** 并单独复验。18 项脚本单测、make build（109.93 秒）、全目标 Clippy（425.87 秒，仅四项既有命令行允许）、focused Clippy、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **462 个代码文件、144802 物理行**；18 个最终证据产物及 18 个基线产物纳入[机器审计](compatibility/results/2026-11-20-parquet-load-data-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-有界-s3-parquet-load-data-url)。
- Limitations：`selected_official_files_accepted=false`，两份 tester/runner exit 均为 **1**，官方文件分别保留 **46、180** 条失败，后者另有 **2** 条官方忽略。范围限于单文件 Parquet 和已登记选项；独立 STAGE、CSV/JSONLINE、LOCAL、多文件 glob、其他 LOAD 修饰符及完整 Parquet 类型未扩张。Parquet page 解压不提供完整压缩炸弹内存隔离。S3 验证使用临时 loopback 兼容服务，未运行真实 MinIO 或云 S3。两条未修改的 time_columns 格式断言首次失败后单列排除且不计通过。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；真实 Matrixflow 进程验收留到第 101 块，真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。

### 2026-11-20 — ALTER ROLE 行列规则与 remap hint

- Added/Changed/Fixed：实现 `ALTER ROLE ... ADD/DROP RULE ... ON TABLE ...`、`SHOW RULES`、动态 `mo_role_rule` 和 session-only `enable_remap_hint`。格式 v74 持久化 SELECT-like 规则及秒级授权时间；rewrite 按 primary、直接 secondary 和 BFS 继承角色收集规则，直接与继承分别按 `(granted_time, role_id)` 排序，该顺序不改变普通授权和 SET ROLE 的既有顺序。兼容投影使用 `UNION DISTINCT`，其他形状由后规则生效；ADD 覆盖、DROP 清空、撤权、DROP ROLE/ACCOUNT 和同事务故障恢复共用现有 owner。历史授权时间回填 0，无变化重复授权保留时间，真实 v73 reader 拒绝 v74。详见 [ADR 0167](docs/adr/0167-role-rewrite-rules.md)。无新增依赖、wire、ABI 或 spill，ABI 14、feature bits 31 不变。
- Validation：最终同一 SHA256 `bea3290ea132ffe12a95b15b513fa79f308d7f02a1003d3ddf5c8280f9355831`（size 29590546，mtime `2026-11-20 13:32:31 +0800`）串行回放未改 `zz_accesscontrol/role_rule.sql`，从 **94/42/0/0** 变为 **136/0/0/0** 严格完整通过，tester/runner exit 均为 **0**。新增成功 **42**，丢失成功、原始及无法配对新增错误行、错误迁移和共同错误块变化均为 **0**。最终 28 个 Rust 目标 **117 通过/0 失败/15 个条件忽略/1 个显式排除**，真实 v73 old-reader 另 **1/1**，故障/强杀恢复另 **1/1**。18 项脚本单测、make build（68 秒）、全目标 Clippy（514 秒，仅四项既有命令行允许）、cargo check、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **460 个代码文件、143558 物理行**；9 个最终证据产物及 9 个基线产物纳入[机器审计](compatibility/results/2026-11-20-role-rewrite-rules-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-alter-role-行列规则与-remap-hint)。
- Limitations：`selected_official_files_accepted=true` 仅覆盖本块选定官方文件；真实 Matrixflow 进程验收留到第 101 块。改写只覆盖普通 SELECT 表源，DML/DDL、带 table hints/partitions/table arguments 等表源不扩张；规则扫描限每租户 4096 条。既有 `account_directory::invalid_names_are_rejected_without_format_upgrade` 继续单列排除且不计通过。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。

### 2026-11-20 — REFERENCE、INDEX 与 SHOW TABLES 转授选项

- Added/Changed/Fixed：表级 REFERENCE、INDEX 与 SHOW TABLES `WITH GRANT OPTION` 共用既有授撤权、角色继承和动态 `mo_role_privs` 事实，支持 Matrixflow 原组合授权、独立/组合转授、重复授权去除 option、非级联撤权、重连及对象/角色/账号清理。CREATE/DROP INDEX 接受直接或继承的 INDEX，SHOW TABLES option 可转授真实 `USE`/`SHOW TABLES` 可见性；普通 SHOW TABLES 授权不升格式。修复普通角色表权限预检遗漏 REFERENCE/INDEX 导致 option 移除后仍可转授的问题。主库格式升至 v73：扩展表低位 1/2/4 对应 TRUNCATE/REFERENCE/INDEX，公开位 32/64/128 保存权限及 option；数据库非 account 作用域位 128 保存 SHOW TABLES option，并要求实际权限存在。v42–v72 新位、未知位和孤儿 option 均 fail-closed，真实 v72 reader 拒绝 v73。详见 [ADR 0166](docs/adr/0166-extended-grant-options.md)。无新增依赖、wire、ABI 或 spill，ABI 14、feature bits 31 不变。
- Validation：最终同一 SHA256 `98b910c013d356a3a090409bb02e25263a0b94ae79c6633aa3927b981a4518ca`（size 29391458，mtime `2026-11-20 12:22:55 +0800`）串行回放两份未改官方文件。`zz_accesscontrol/grant_privs_role.sql` 从 **178/48/0/0** 变为 **182/44/0/0**，恰好新增第 **187、189、192、222** 行成功；`dml/show/show6.sql` 保持 **5/0/0/0** 严格完整通过且 success/error 逐字一致。丢失成功、原始及无法配对新增错误行、错误迁移和共同错误块变化均为 **0**。24 个 Rust 目标 **103 通过/0 失败/13 个条件忽略/1 个显式排除**，真实 v72 old-reader 条件测试另 **1/1**。18 项脚本单测、make build（68 秒）、全目标 Clippy（514 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **458 个代码文件、141738 物理行**；18 个最终证据产物及 18 个基线产物纳入[机器审计](compatibility/results/2026-11-20-extended-grant-options-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-referenceindex-与-show-tables-转授选项)。
- Limitations：`selected_official_files_accepted=false`，grant_privs_role 仍保留 **44** 条失败，tester/runner exit 为 **1**；show6 tester/runner exit 为 **0**。REFERENCE 本块只交付授权、转授、撤权、继承和目录事实，固定 MO 当前没有独立执行分派。真实 Matrixflow 进程验收留到第 101 块；既有 `account_directory::invalid_names_are_rejected_without_format_upgrade` 继续单列排除且不计通过。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。

### 2026-11-20 — 授权目录动态 readback 与物理 creator

- Added/Changed：`mo_user_grant/mo_role_grant/mo_role_privs` 改为同一事务 `View` 上的动态虚拟系统表，直接投影既有用户、默认/显式 membership、角色继承、账号/数据库/表/视图权限和 ownership，不保存第二份授权副本。目录使用第 95 块稳定外部身份 ID、真实 database/Schema `obj_id` 和 MO 权限层级；删除对象或角色不产生 phantom JOIN 行，无持久事实的时间和操作者字段保持 NULL。格式 v72 在 ownership marker 增加 creator 位，authenticated DDL 保留物理创建角色，撤权后 `mo_database/mo_tables.owner` 仍可映射外部 role ID；无 principal 管理会话保持 NULL owner。Matrixflow 权限协调、IAM 授权及物理 owner 原查询由集成测试覆盖。详见 [ADR 0165](docs/adr/0165-privilege-catalog-readback.md)。无新增依赖、wire、ABI 或 spill，主库最大格式升至 v72，ABI 14、feature bits 31 不变。
- Validation：最终同一 SHA256 `949c483820dc2ed49c441298fb6bd6bd257ee41cdf6cf02f62d3a8fc3ca71371`（size 29391362，mtime `2026-11-20 11:32:10 +0800`）串行回放两份未改官方文件。`zz_accesscontrol/grant_privs_role.sql` 从 **162/64/0/0** 变为 **178/48/0/0**，新增成功 **16**；`tenant/privilege/create_user_default_role.sql` 保持 **122/5/0/0** 且 success/error 逐字一致。两份丢失成功、原始及无法配对新增错误行、错误迁移均为 **0**；首份第 **66、76、110、189** 行共同错误块随动态目录启用而变化，完整留档。tester/runner exit 均为 **1**，无 strict complete scope。最终 13 个 Rust 目标 **61 通过/0 失败/7 个条件忽略/1 个显式排除**，其中授权目录集中测试 **6/6**。18 项脚本单测、make build（65 秒）、全目标 Clippy（516 秒，仅四项既有命令行允许）、cargo check、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **457 个代码文件、141147 物理行**；18 个最终证据产物及 18 个基线产物纳入[机器审计](compatibility/results/2026-11-20-privilege-catalog-readback-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-授权目录动态-readback-与物理-creator)。
- Limitations：`selected_official_files_accepted=false`，两份官方文件分别保留 **48、5** 条失败，四个共同错误块仍与官方预期不同，未宣称整文件通过。无持久事实的 creator 用户、授权时间和操作者字段不按名称猜测；REFERENCE、INDEX 与 SHOW TABLES grant option 留到第 97 块，真实 Matrixflow 进程验收留到第 101 块。未修改的 `account_directory::invalid_names_are_rejected_without_format_upgrade` 继续单列排除且不计通过。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。

### 2026-11-20 — MOI 身份目录、隐藏列与同一事务关系统计

- Added/Changed：实现 `current_account_id()`，为 `mo_user/mo_role/mo_account` 增加 MO 兼容的稳定 ID；内建身份使用固定 ID，普通用户和角色复用持久 ID 加 2 的无损目录映射。`mo_columns` 新增 `att_is_hidden` 并由当前 Schema 派生 fake/cpkey 隐藏主键列；`mo_tables.rel_createsql` 与 SHOW CREATE 共用 DDL 渲染入口，随 ALTER 回读当前定义。新增 `mo_table_rows/mo_table_size`，在与主查询相同的租户和事务 `View` 上完整扫描，覆盖空表、NULL、未提交写入和 ROLLBACK；行数统计物理行，字节数统计 redb 行值字节。详见 [ADR 0164](docs/adr/0164-moi-identity-and-relation-statistics.md)。无新增依赖、持久字段、wire、ABI 或 spill，主库最大格式 v71、ABI 14、feature bits 31 不变。
- Validation：最终同一 SHA256 `0d74c3207eadc15175af0f335f2838e9dbd18cb5f8e41870dae707fe2fba4672`（size 29121762，mtime `2026-11-20 09:44:04 +0800`）串行回放两份未改官方文件。`metadata/information_schema.sql` 基线与最终均为 **2/0/0/0**、tester exit **0**，success/error 逐字一致，但两者均有相同的 drop database 权限清理诊断，runner exit **1**、状态 blocked；`metadata/information_schema_statistics.sql` 保持 **32/0/0/0** 严格完整通过，runner/tester exit **0**。两份新增/丢失成功、原始及无法配对新增错误行、共同错误块变化均为 **0**。最终八个 Rust 目标 **37 通过/0 失败/3 个条件忽略/1 个显式排除**。18 项脚本单测、make build（64 秒）、全目标 Clippy（411 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **455 个代码文件、138901 物理行**；18 个最终证据产物及 18 个基线产物纳入[机器审计](compatibility/results/2026-11-20-moi-identity-relation-statistics-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-moi-身份隐藏列与关系统计)。
- Limitations：`selected_official_files_accepted=false`，information_schema 的共有文件级清理诊断完整保留；两份选定官方文件没有本块新函数和字段的直接案例，直接验收来自 Matrixflow 原形状 Rust 集成测试。`mo_table_size` 不是 MO 对象存储估算或磁盘占用；完整身份目录、Publication/Subscription 和真实 Matrixflow 进程仍属后续块。未修改的 `account_directory::invalid_names_are_rejected_without_format_upgrade` 仍以 left 67/right 1 失败，单列排除且不计通过。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。

### 2026-11-20 — 保存查询结果与 result_scan/meta_scan

- Added/Changed：实现账号级 GLOBAL/SESSION `save_query_result`、`query_result_maxsize`、`query_result_timeout`，SET GLOBAL 仅允许管理角色，每语句真实 UUID 和最多 11 项 `last_query_id()` 历史。允许 marker 的 SELECT 及其他有列结果按原始 Cell/Schema 保存到独立 `query_results.redb` sidecar；支持 `result_scan` 分页/JOIN、13 列 `meta_scan`、大小/过期/关闭变量边界、事务回滚和重连读取。读取时按当前角色复核保存 SQL 来源表及实际嵌套 UUID 依赖，DROP ACCOUNT 和重开清理账号记录/orphan，损坏记录及未知 sidecar 格式拒绝打开。详见 [ADR 0163](docs/adr/0163-saved-query-results.md)。主库最大格式保持 v71，sidecar 格式 v1；无新增依赖、wire、ABI 或 spill，ABI 14、feature bits 31 不变。
- Validation：最终同一 SHA256 `78eb708d199e57edcf2b4bc306665a7059b2cce49c805b2e211609b7b59cf1d8`（size 29102322，mtime `2026-11-20 09:11:38 +0800`）串行回放三份未改官方文件。`save_query_result/save_query_result.sql` 从 **28/100/0/0** 变为 **42/86/0/0**，`query_result/query_result.sql` 从 **95/101/0/0** 变为 **158/38/0/0**，`query_result/query_result_cloud.sql` 从 **91/94/1/0** 变为 **147/38/1/0**；合计新增成功 **133**、丢失成功 **0**、原始及无法配对新增错误行 **0**，共同错误块变化 **60** 处并逐块留档。集中测试 **8/8**、故障与强杀恢复 **2/2**，十个相邻目标 **35 通过/0 失败/3 个既有条件忽略**，合计 **43 个集成测试通过**。18 项脚本单测、make build（68 秒）、全目标 Clippy（355 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **455 个代码文件、138492 物理行**；27 个最终证据产物及 27 个基线产物纳入[机器审计](compatibility/results/2026-11-20-saved-query-results-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-保存查询结果与-result_scanmeta_scan)。
- Limitations：`selected_official_files_accepted=false`，三份 runner/tester exit 均为 **1**，分别保留 **86、38、38** 条失败，cloud 另有 **1** 条官方忽略；60 处共同错误块主要随结果保存启用而改变，未宣称整文件通过。只保存已物化且有客户端列的结果，未标记 SELECT、失败语句、无列 DML 和 internal SQL 不保存；使用 JSON/redb sidecar，不兼容 MO objectio 文件路径。未运行真实 Matrixflow SQL editor/worker 进程，原 SQL 形状由 Rust 集成测试覆盖。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。

### 2026-11-20 — protected_databases 租户持久值与普通角色写保护

- Added/Changed：实现 Matrixflow 使用的 `SHOW [GLOBAL|SESSION] VARIABLES LIKE 'protected_databases'`、`SET GLOBAL` 字符串列表和 `SELECT @@...` 回读。GLOBAL 值按账号持久化并立即约束既有连接的普通角色，SESSION 保持连接建立时快照；原始列表保留空格和大小写，数据库匹配 trim 且大小写不敏感。普通角色可读保护库，CREATE/ALTER/INDEX/VIEW/DROP/TRUNCATE、INSERT/UPDATE/DELETE 和 DROP DATABASE 在执行前拒绝，包括零行写入；普通库和管理探针继续工作。非空值不能直接清空，DROP ACCOUNT 清理持久和内存状态。首次非空 SET 通过既有格式初始化 owner 升至 v71，空实例和空赋值保持旧格式；提交前后故障及子进程强杀恢复通过。详见 [ADR 0162](docs/adr/0162-protected-databases.md)。无新增依赖、wire、ABI 或 spill，ABI 14、feature bits 31 不变。
- Validation：独立 MatrixOne 4.2.6 空实例探针确认参考语义并已删除参考容器。最终同一 SHA256 `5250ee475170b66a3e7088845309be04d66ebf955bdc085967c35f38995cbce3`（size 28912962，mtime `2026-11-20 08:07:30 +0800`）串行回放未改官方 `system_variable/system_variables_new.sql`，保持 **29/111/0/0**，新增/丢失成功、原始/无法配对新增错误行及共同错误块变化均为 **0**，success/error 与第 92 块基线逐字一致。protected_databases 集中测试 **4/4**，十个相邻目标 **33 通过/0 失败/7 个条件忽略/1 个显式排除**，合计 **37 个集成测试通过**，库内故障与强杀恢复另 **1/1**。18 项脚本单测、make build（62 秒）、全目标 Clippy（386 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **453 个代码文件、136417 物理行**；9 个最终证据产物及 9 个有效基线产物纳入[机器审计](compatibility/results/2026-11-20-protected-databases-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-protected_databases-全局变量与写保护)。
- Limitations：`selected_official_files_accepted=false`，runner/tester exit 为 **1**，官方文件保留 **111** 条独立失败且没有 protected_databases 直接案例；MOI 原形状由 Rust 集成测试验收。扩大回归首次出现未修改的 `account_directory::invalid_names_are_rejected_without_format_upgrade` 断言 left 67/right 1，随后仅显式排除该条；测试和公共夹具与基线提交逐字一致，未做独立基线二进制因果实验且不计为通过。固定 MO revision 无此变量，语义来自独立 4.2.6 实测和 Matrixflow 调用。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。

### 2026-11-20 — 有界 ROW_NUMBER 窗口编号

- Added/Changed：实现 `ROW_NUMBER() OVER (PARTITION BY ... ORDER BY ...)`，在 WHERE/HAVING 后按类型化分区键从 1 编号；普通排序与窗口共享方向、NULL 和稳定同分规则，编号写回原输入位置，最终结果仍由外层 ORDER BY/LIMIT 决定。支持多窗口、JOIN、聚合输出、PREPARE、取消和 Matrixflow `data_share.go` 的 JSON 提取 + 派生表 `command_rank=1` 原形状。窗口状态限 4 MiB；命名窗口、frame、WHERE 窗口、其他窗口函数和 JSON 窗口键明确拒绝。详见 [ADR 0161](docs/adr/0161-row-number-window.md)。无新增依赖、存储格式、wire、ABI 或 spill，最大格式 v70、ABI 14、feature bits 31 不变。
- Validation：最终同一 SHA256 `f7f182a6f7c5f99afbc9cad012232e7c0fecae6622a4ce136f5db25d1c17f351`（size 28842706，mtime `2026-11-20 07:24:49 +0800`）串行回放未改官方 `window/window.sql`，从 **542/524/3/1** 变为 **557/509/3/1**，新增成功 **15**、丢失成功 **0**、原始/无法配对新增错误行 **0**；5 个共同错误块按显式保留边界变化。ROW_NUMBER 集中测试 **5/5**；最终八个 Rust 目标 **49 通过/0 失败/1 个条件忽略/0 排除**。18 项脚本单测、make build（62 秒）、全目标 Clippy（433 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **451 个代码文件、135514 物理行**；9 个最终证据产物及 9 个有效基线产物纳入[机器审计](compatibility/results/2026-11-20-row-number-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-row_number-窗口编号)。
- Limitations：`selected_official_files_accepted=false`，runner/tester exit 为 **1**，完整官方文件仍有 **509 failed、3 ignored、1 abnormal**。基线和最终各有一次相同语义的 `drop database IF EXISTS window` 写事务基础设施诊断，时间戳归一化后一致；未宣称整文件通过。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；测试二进制复制到 /tmp 串行执行。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。

### 2026-11-20 — UNNEST 派生 JSON 行源与横向展开

- Added/Changed：新增 MO 七列 `UNNEST`（`col,seq,key,path,index,value,this`），支持 JSON/文本、字面量 path/outer、对象/数组直接子成员、每输入行序号、父 `this`、SQL/JSON NULL 和空容器边界。共享 JSON 路径求值器返回具体路径及缺失候选；现有 APPLY 复用到存储表/派生左源、逗号 UNNEST 和 CROSS APPLY，EXPLAIN 使用实际函数名。复合 JSON/JSON 保留规范化文档进行相等比较，Matrixflow `export_task.go` 的父文档匹配及参数化 escaped LIKE 原语句通过。输入、路径候选和每输入行展开限 4 MiB，APPLY 沿用 pair/128 MiB/取消预算。详见 [ADR 0160](docs/adr/0160-unnest-json-row-source.md)。无新增依赖、存储格式、wire、ABI 或 spill，最大格式 v70、ABI 14、feature bits 31 不变。
- Validation：最终同一 SHA256 `18538cede0b81fbfdd7ce83d82a6c7a92f6a00890ab8fddc6128187d47d8b53d`（size 28504834，mtime `2026-11-20 06:53:00 +0800`）串行回放未改官方 `function/table_func_unnest.test`，从 **13/40/0/0** 变为 **22/31/0/0**，新增成功 **9**、丢失成功 **0**、原始/无法配对新增错误行 **0**，共同错误块变化 **26** 处并逐块留档。UNNEST 集中测试 **5/5**；最终七个 Rust 目标 **41 通过/0 失败/1 个条件忽略/0 排除**。18 项脚本单测、make build（58 秒）、全目标 Clippy（428 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **448 个代码文件、134731 物理行**；9 个最终证据产物及 9 个有效基线产物纳入[机器审计](compatibility/results/2026-11-20-unnest-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-unnest-派生-json-行源)。
- Limitations：`selected_official_files_accepted=false`，runner/tester exit 为 **1**，保留 **31** 条失败，含官方结果中的重复行/类型元数据差异、通用 SELECT CTE 和多来源持久视图边界。动态 path、OUTER APPLY、任意 lateral derived、递归 JSON 路径和其他表函数未扩张。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；测试二进制复制到 /tmp 串行执行。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。


### 2026-11-20 — JSON_VALID 与 JSON 通配路径

- Added/Changed：新增 JSON_VALID 的 JSON/文本/NULL 三值行为和 BOOL 元数据；JSON_EXTRACT 在同一候选集合求值器中支持数组 `[*]`、对象 `.*`，保留固定下标、对象 `$[0]`、嵌套路径和 JSON_UNQUOTE。单匹配保持标量，多匹配包装 JSON 数组；区分缺失对象键、数组越界空候选和文档内 JSON null。字面量路径在绑定期校验，普通执行与 PREPARE 一致拒绝递归 `**`、非法通配及后缀；动态路径仍在执行期检查。Matrixflow CASE/IN、嵌套 IF 和 `messages[*].parts` + 参数化 LIKE ESCAPE 原形状通过。详见 [ADR 0159](docs/adr/0159-json-valid-and-wildcard-paths.md)。无新增依赖、存储格式、wire、ABI 或 spill，最大格式 v70、ABI 14、feature bits 31 不变。
- Validation：最终同一 SHA256 `5f7bfbbf1a8073145e32df3cebff6aebad7fc600c2a9eff710b5ea02b59da70a`（size 28487154，mtime `2026-11-20 06:24:17 +0800`）串行回放四份未改官方文件，合计新增成功 **39**、丢失成功 **0**、原始/无法配对新增错误行 **0**，共同错误块变化 **2** 处。`function/func_json_valid.test` 从 **8/26/0/0** 变为 **34/0/0/0** 严格完整通过；`func_json_extract.test` 为 **104/98/0/0**，`dtype/json.test` 保持 **32/32/0/0**，`ddl/json_type.sql` 为 **76/38/2/0**。JSON 集中测试 **5/5**；最终十个 Rust 目标 **60 通过/0 失败/1 个条件忽略/0 排除**。18 项脚本单测、make build（57 秒）、全目标 Clippy（1263 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **446 个代码文件、133952 物理行**；36 个最终证据产物及 36 个有效基线产物纳入[机器审计](compatibility/results/2026-11-20-json-valid-wildcard-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-json_valid-与-json-通配路径)。
- Limitations：`selected_official_files_accepted=false`，只有 `func_json_valid.test` 严格完整通过，其余三份 runner/tester exit 为 1。递归 `**`、范围、`last`、多路径参数和其他 JSON_EXTRACT 变体继续明确拒绝；任意 SQL 类型到 JSON_VALID 的隐式转换、完整 ByteJSON 数值保真及其他 JSON 函数未扩张。两处共同错误块从错误的 NULL 改为非法路径拒绝，仍保留为官方失败。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；测试二进制复制到 /tmp 串行执行。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。


### 2026-11-20 — LIKE / ILIKE 显式 ESCAPE 与规范化字符串边界

- Added/Changed：LIKE 与 ILIKE 共用显式 ESCAPE 校验和执行编译，省略时使用默认反斜杠，显式值必须恰好为一个 Unicode 标量；支持转义 `%/_`、escape 自身、NULL、ASCII ILIKE 和非法值拒绝。每条语句的四条正则缓存以 `(escape, pattern)` 为键，保留 4096 字节 pattern、16 MiB 工作量、取消及编译预算。canonical AST Display 重解析关闭 MySQL 反斜杠二次解码，客户端原始 SQL 和旧持久视图 reader 不变。Matrixflow 参数化 `ESCAPE '!'` + IN 与 `ESCAPE '\\'` + EXISTS 原形状通过。固定 MO 实测仍忽略显式 ESCAPE，本块按 Matrixflow 需求实现并登记该差异。详见 [ADR 0158](docs/adr/0158-like-explicit-escape.md)。无新增依赖、存储格式、wire、ABI 或 spill，最大格式 v70、ABI 14、feature bits 31 不变。
- Validation：最终同一 SHA256 `dad2237ef4e936d97ddc4a89ba12b866c14ec03a425ccf30f45eb7bd9afed990`（size 28486290，mtime `2026-11-20 05:14:38 +0800`）串行回放未改官方 `function/func_like.test`，从 **42/6/0/0** 变为 **42/6/0/0**，新增成功 **0**、丢失成功 **0**、原始新增错误行 **0**、无法配对新增错误行 **0**，共同错误块变化 **0**。LIKE 集中测试 **9/9**；最终九个 Rust 目标 **65 通过/0 失败/1 个条件忽略/3 个既有子查询差异显式排除**，排除项经撤回 canonical 修正的对照构建复核且不计通过。18 项脚本单测、make build（59 秒）、全目标 Clippy（1629 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **446 个代码文件、133696 物理行**；9 个最终证据产物及 9 个有效基线产物纳入[机器审计](compatibility/results/2026-11-20-like-explicit-escape-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-like--ilike-显式-escape)。
- Limitations：`selected_official_files_accepted=false`，runner/tester exit 为 **1**，保留 6 条失败（第 13、46、47、48、49、50 行），包括旧结果标签和 JSON 操作数 LIKE 差异；官方文件没有直接显式 ESCAPE 案例，原形状 Rust 测试是直接验收。参数化 ESCAPE、非 ASCII ILIKE、完整 collation 和持久视图 LIKE 未扩张。三个既有子查询排除不属于本块通过范围。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；工作树内新 Rust 测试二进制的 dyld 停滞通过复制同一二进制到 /tmp 执行规避。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。


### 2026-11-20 — 外键动作、统一写入计划与动态目录

- Added/Changed：对照固定 MO `build_ddl.go` 和 `build_dml_util.go`，CREATE 与 ALTER ADD 共用外键绑定，支持同库持久表、相同 `Kind` 类型族、VARCHAR 宽度差异及 primary/unique key 非空列子集；ALTER DROP FOREIGN KEY 移除命名约束。单表 INSERT/UPDATE/DELETE 与多表 UPDATE 统一计算 root 和 CASCADE/SET NULL 最终行集，再发布物理 diff 并维护索引；RESTRICT/NO ACTION/SET DEFAULT 拒绝失去父行的写入，SET DEFAULT 遵循固定 MO 当前拒绝分支，SET NULL 继续执行 NOT NULL 校验。affected rows 只计算用户 root，最多处理 64 个级联事件。`mo_foreign_keys`、KEY_COLUMN_USAGE、REFERENTIAL_CONSTRAINTS 从同一事务快照动态投影，覆盖 Matrixflow canonical volume/file 查名到 DROP 流程。详见 [ADR 0157](docs/adr/0157-foreign-key-actions-and-catalogs.md)。复用存储格式 v70，无新增依赖、wire、ABI 或 spill，ABI 14、feature bits 31 不变。
- Validation：最终同一 SHA256 `850b31e7bb1fdec4b58ab117bafaf8b2b4f1a226468615f892680e0283fb9f9f`（size 28486034，mtime `2026-11-20 04:49:54 +0800`）串行回放三份未改官方原文件。`fk_base.sql` 从 **126/99/0/0** 变为 **162/63/0/0**，新增成功 **36**；`foreign_key.sql` 从 **149/168/0/0** 变为 **261/56/0/0**，新增 **112**；`foreign_key_multilayer.sql` 从 **74/86/0/0** 变为 **122/38/0/0**，新增 **48**。三份丢失成功、原始新增错误行、无法配对新增错误行和错误迁移均为 **0**，共同错误块变化共 **53** 处并逐块留档。最终 17 个 Rust 目标 **70 通过/0 失败/5 忽略/1 个既有文本除法差异显式排除**，其中外键行为 **6/6**、UPDATE/DELETE × 自动/显式事务 × 检查点 × 故障/强杀恢复矩阵 **16/16**。18 项脚本单测、make build（59 秒）、扩大全目标 Clippy（1282 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **446 个代码文件、133530 物理行**；27 个最终证据产物及 27 个有效基线产物纳入[机器审计](compatibility/results/2026-11-20-foreign-key-actions-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-外键动作统一写入计划与动态目录)。
- Limitations：`selected_official_files_accepted=false`，三份 runner/tester exit 均为 **1**，分别保留 **63、56、38** 条失败及相应错误文本或目录差异，未宣称严格完整通过。跨库/临时表外键、constraint characteristics、完整 MO 外键语法和无界/分布式级联未接受；目录只覆盖当前租户快照可见的持久表。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；真实断电、满盘及完整物理恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。


### 2026-11-20 — ALTER TABLE MODIFY COLUMN 的统一行转换与受限外键

- Added/Changed：对照固定 MO `build_alter_modify_column.go`、`func_cast.go` 和外键写入路径，支持 MODIFY 的类型、宽度、NULL、DEFAULT、COMMENT、AUTO_INCREMENT、FIRST/AFTER 与顺序多操作。新定义替换省略属性；既有行在同一事务完成转换，并统一重塑主键、普通/UNIQUE 索引、外键列号、视图和序号。BLOB 等二进制列经共享字符串边界转整数/浮点；JSON 接受文本/BLOB/JSON，INT/VARBINARY 到 JSON 返回固定 MO 的 20105。VECF32/VECF64 支持同维精度转换，保留 IVFFLAT 时拒绝变维，DROP IVFFLAT 后可修改声明维度。为执行官方依赖场景，`Schema.foreign_keys` 持久化同库 RESTRICT/NO ACTION 引用，并保护 child/parent DML、DROP、DROP INDEX 和 MODIFY；存储格式升至 v70，非空外键的 v69 降版或损坏元数据明确拒读。Matrixflow offset178、offset212 和 DROP IVFFLAT 后 MODIFY 原形状已覆盖。详见 [ADR 0156](docs/adr/0156-alter-modify-column.md)。无新增依赖、wire、ABI 或 spill，ABI 14、feature bits 31 不变。
- Validation：最终同一 SHA256 `4321f37c5aa1b0acf42f31339fe8d99d6c24b69a28a018246c63454f0590e95c`（size 28388978，mtime `2026-11-20 02:49:41 +0800`）串行回放两份未改官方原文件。`ddl/alter_table_modify_column.sql` 从 **474/290/0/0** 变为 **715/49/0/0**，新增成功 **241**；`ddl/alter_table.sql` 从 **139/85/4/0** 变为 **142/82/4/0**，新增成功 **3**。两份丢失成功、原始新增错误行、无法配对新增错误行及错误迁移均为 **0**，共同错误块变化 **16** 处并逐块留档。最终 11 个 Rust 目标 **46 通过/0 失败/6 忽略/1 个既有文本除法差异显式排除**，ALTER 恢复测试另 **1/1**；真实 MySQL 探针的 Matrixflow 输出与固定 MO 逐字一致，补充探针验证 BLOB 转换、20105 和失败原子性，16186/16187 均已关闭。18 项脚本单测、make build（57 秒）、扩大全目标 Clippy（551 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **444 个代码文件、132141 物理行**；18 个最终证据产物及 18 个有效基线产物纳入[机器审计](compatibility/results/2026-11-20-alter-modify-column-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-20-alter-table-modify-column-的统一行转换与受限外键)。
- Limitations：`selected_official_files_accepted=false`，两份 runner/tester exit 均为 **1**，分别保留 **49** 和 **82** 条失败，后者另有 **4** 条官方忽略。剩余差异包括 TIME/JSON/ENUM 等未接受转换、临时表 ALTER、CLUSTER BY、分区、诊断及目录显示。固定 MO 对 CREATE/MODIFY 的 ON UPDATE 在 DESC Extra 留空、SHOW CREATE 保留；本候选保留既有 DESC Extra 显示，该差异已登记。外键只接受本块所述受限子集；ADD/DROP FOREIGN KEY、CASCADE/SET NULL/SET DEFAULT、跨库/临时表和动态目录留到第 88 块。官方 ALTER 第 7 行外键插入成功是第 5 行 ADD FOREIGN KEY 尚未支持的级联，不视为完整外键验收。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；真实断电、满盘及 SQL 服务进程在 MODIFY 中强杀未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。本块不代表开发替换达标线完成。

### 2026-11-19 — 事务性 CREATE TABLE CLONE 的独立表复制

- Added/Changed：对照固定 MO `build_table_clone.go`、`frontend/clone.go`、`constructTableClone`、`table_clone.go` 和 `incrservice`，支持 Plain table `CREATE [TEMPORARY] TABLE target CLONE source`。同一授权事务 `View` 读取源 Schema 和快照，复用 LIKE 的独立身份分配，保留物理 row identity，分批复制行、普通/UNIQUE 索引及 IVFFLAT 质心/entries，FULLTEXT 继续由目标行和 Schema 派生。目录、ownership、行和索引在同一目标事务提交；覆盖跨库、临时源/目标、快照、COMMIT/ROLLBACK、同事务 DROP+CREATE、PREPARE、失败/进程强杀原子恢复及源/目标写入隔离。每个自增列独立按 `(next_assignable / 10000) * 10000 + 10001` 继承分配块高水位。原始复制每批最多 4096 项且约 1 MiB，不套用普通 DML 的 100,000 行限制。详见 [ADR 0155](docs/adr/0155-create-table-clone.md)。无新增依赖、存储字段、wire、ABI、spill 或格式变化，最大格式 v69、ABI 14、feature bits 31。
- Validation：最终同一 SHA256 `809c3e9b…`（size 28311106，mtime `2026-11-19 23:53:16 +0800`）串行回放五份未改官方原文件。`clone.sql` 保持 **303/251/1/0**，`clone_in_alter_table.sql` 保持 **17/42/0/0**；`table_clone.sql` 从 **26/46/0/0** 变为 **45/27/0/0**，新增 19 条成功；`clone_can_rollback.sql` 从 **19/23/0/0** 变为 **22/20/0/0**，新增 3 条成功；`clone_autoincrement_col.sql` 从 **16/16/0/0** 变为 **24/8/0/0**，新增 8 条成功。五份丢失成功和无法配对的新增错误行均为 **0**。rollback 的 `show tables from test` 错误由第 41 行迁移到第 54 行，完整前后块已记录；五份共同错误块分别变化 **5、0、1、1、0** 处。最终扩大 19 个 Rust 目标 **207 通过/0 失败/2 忽略**（1358.31 秒），参数归组后的最终源码再由六个 focused 目标 **28/0/0** 覆盖；真实 MySQL 探针验证 Schema/行/索引、多列自增、事务和隔离，固定 MO 多列参考结果逐值一致。18 项脚本单测、make build（115.25 秒）、扩大全目标 Clippy（615.67 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 **442 个代码文件、130419 行**；45 个最终证据产物及 45 个有效基线产物纳入[机器审计](compatibility/results/2026-11-19-create-table-clone-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-事务性-create-table-clone-的独立表复制)。
- Limitations：`selected_official_files_accepted=false`，五份 runner/tester exit 均为 **1**，分别保留 **251、42、27、20、8** 条失败，首份另有 **1** 条官方忽略。`clone_in_alter_table.sql` 没有 CLONE，只作 ALTER/索引相邻守护。固定 MO fault-injection SQL 函数仍未实现，table_clone 第 16 行和 rollback 第 52、54 行因此保留结果差；41→54 迁移不构成无法配对的新错误。只接受 Plain table CLONE；database、snapshot/account/跨租户、CLUSTER BY、HNSW、分区、外键和完整故障注入不在范围内。扩大测试在逐列自增修正后、机械参数归组前运行，最终归组源码由全目标 Clippy 和六个 focused 目标复验。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；真实断电、满盘及 SQL 服务进程在 CLONE 中强杀未验证。未修改官方输入/tester/comparator，未触碰 6001、matrixflow-mo、既有 MO 数据或清理 target。本块不代表开发替换达标线完成。


### 2026-11-19 — 单次事务的 READ ONLY / READ WRITE 访问模式

- Added/Changed：对照固定 MO 的 `ReadWriteMode` 与 begin plan 形状，并响应 Matrixflow 的真实 `START TRANSACTION READ ONLY` 调用，支持零或一个事务访问模式。`Session.transaction_read_only` 仅属于当前事务；持久表 DDL/DML 和 SELECT FOR UPDATE 在取得写者前统一返回 MySQL **1792**、SQLSTATE **25006**，普通 SELECT 保持既有 RC/RR 快照。READ WRITE、普通 BEGIN、隐式事务、嵌套 BEGIN、COMMIT/ROLLBACK 和 autocommit=0 结束均恢复正确的写能力。多个/混合 modes 与事务 PREPARE 继续明确拒绝。详见 [ADR 0154](docs/adr/0154-transaction-access-mode.md)。无新增依赖、存储字段、wire、ABI、spill 或格式变化，最大格式 v69、ABI 14、feature bits 31。
- Validation：固定 MO 独立空实例实测确认其 READ ONLY 语法仍允许 INSERT/UPDATE/DELETE、DDL 和锁读，三个只读变量均为 0；本块的严格只读是明确登记的 Matrixflow 需求差异。最终同一 SHA256 `435214e6…`（size 28275890，mtime `2026-11-19 21:03:15 +0800`）串行回放三份未改官方原文件。`set/set_transaction.sql` 保持 **4/0/0/0** 严格完整通过；`atomicity.sql` 保持 **197/13/12/0**，`transaction_enhance.sql` 保持 **279/34/0/0**。三份新增/丢失成功、新增错误行及共同错误块变化均为 **0**。最终 12 个 Rust 目标 **182 通过/0 失败/2 个条件忽略**；真实 MySQL 候选探针验证两次 1792/25006、最终行 `1/11,3/30,4/40,5/50` 和端口关闭；18 项脚本单测、make build（180.42 秒）、扩大全目标 Clippy（926.33 秒，仅四项既有命令行允许）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 441 个代码文件、129275 行；27 个最终证据产物及 27 个有效基线产物纳入[机器审计](compatibility/results/2026-11-19-transaction-access-mode-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-单次事务的-read-only--read-write-访问模式)。
- Limitations：`selected_official_files_accepted=false`，atomicity 与 transaction_enhance runner/tester exit 均为 **1**，分别保留 **13** 条失败及 **12** 条官方忽略、**34** 条失败；这些独立失败与共同错误块均逐字保持。三份官方文件没有 START TRANSACTION 访问模式直接案例，直接验收来自 Matrixflow 原形状 Rust 测试和真实 MySQL 探针。固定 MO 此处实测为语法接受而非只读执行，本块不声称该行为逐字等同。未新增 SET TRANSACTION 默认访问模式、新隔离级别或账户/角色事务语义。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 6001、MO 容器、数据或清理 target。本块不代表开发替换达标线完成。

### 2026-11-19 — 事务性 IVFFLAT DDL、目录、搜索与 LIKE 保留

- Added/Changed：对照固定 MO `pkg/vectorindex/ivfflat/`、`ivf_create.go`、`ivf_search.go` 与 metric 映射，新增事务性 IVFFLAT owner。支持 `CREATE INDEX ... USING ivfflat ... LISTS ... OP_TYPE`、DROP、非空快照回填、空索引事务内增量及 committed/in-memory 距离 ASC + LIMIT 搜索；维护 UPDATE/DELETE/INSERT、reshape、TRUNCATE 和租户清理。独立 redb centroids/entries 表升至格式 v69，主索引带两个内部目录 ID，`mo_indexes` 投影 metadata/centroids/entries 三条真实记录，information_schema 与 SHOW INDEX 仅投影用户主索引。LIKE 复用同一 Schema 克隆边界并分配独立 IVFFLAT 身份，不复制 entries。L2/L2 squared、IP、cosine 使用有界候选搜索，L1 仅建索引；VECF32 L2 与标量共用 f32 累加语义。详见 [ADR 0153](docs/adr/0153-transactional-ivfflat.md)。无新增依赖、wire、ABI、spill，ABI 14、feature bits 31。
- Validation：最终同一 SHA256 `107ea5bf…`（size 28275890，mtime `2026-11-19 19:07:32 +0800`）串行回放五份未改官方原文件。committed 从 **32/1/0/0** 变为 **33/0/0/0**，in-memory 从 **8/1/0/0** 变为 **9/0/0/0**，目录保持 **32/0/0/0**，三份均严格完整通过；f32/f64 通用 IVF 均从 **1/17/1/0** 变为 **6/12/1/0**，各新增 5 条成功。五份丢失成功和新增错误行均为 **0**。最终 17 个 Rust 目标 **187 通过/0 失败/4 个条件忽略**；18 项脚本单测、make build（150 秒）、扩大全目标 Clippy（940 秒，仅四项既有命令行允许且无本块源码豁免）、fmt/gofmt、inventory 和 diff check 通过。inventory 为 441 个代码文件、129101 行；45 个最终证据产物及 45 个有效基线产物纳入[机器审计](compatibility/results/2026-11-19-transactional-ivfflat-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-事务性-ivfflat-ddl目录搜索与-like-保留)。
- Limitations：`selected_official_files_accepted=false`，两份通用 IVF runner/tester exit 均为 **1**，各保留 **12** 条失败及 **1** 条官方忽略，包括未实现的 LOAD DATA 与后续空表/CTE 差异。两份各有 8 个共同错误块因 CREATE 已成功而从缺表级联变为空表结果，完整块已留档。训练最多取前 `max(lists*50,10000)` 个样本，不宣称大表质心与 MO 完整 SAMPLE 逐值一致；运行时 PROBES、临时表 IVFFLAT、HNSW 和完整向量优化器不在范围内。既有 16 MiB 扫描/写集预算和 100,000 候选上限不变。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表开发替换达标线完成。

### 2026-11-19 — 参数化 FULLTEXT MATCH 的共同字面量绑定

- Added/Changed：对照固定 MO `mysql_sql.y::search_pattern`、`FullTextMatchExpr::Valid` 和 `base_binder.go::bindFullTextMatchExpr`，在统一参数 AST 绑定中显式处理 sqlparser `MatchAgainst` 直接保存的 `Value::Placeholder`。普通参数执行复用既有字面量转换并写回 MATCH；准备期保留参数计数、以非空字符串推定元数据，未命名投影标题保留 `?`，SQL PREPARE 的 EXECUTE 继续编译原 SQL。SELECT score 与 WHERE 共用原 default/ngram 分词、自然语言/布尔模式、索引选择、统计缓存和评分。空串按固定 MO 返回 1064 pattern-empty 语法错误，NULL 和非字符串保持与对应字面量相同的明确错误。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0152](docs/adr/0152-parameterized-fulltext-match.md)。
- Validation：同一 SHA256 `ef998572…`（size 28122786，mtime `2026-11-19 13:29:44 +0800`）串行回放三份未改官方原文件。`fulltext/fulltext.sql` 从 **159 成功/52 失败/0 忽略/0 异常** 变为 **160/51/0/0**，新增第 **379** 行大插入成功；其依赖的第 **381** 行从空表计数 0 变为既有 `query interrupted`，其余共同错误块不变。`fulltext/fulltext1.sql` 保持 **47/18/0/0**，`fulltext/fulltext2.sql` 保持 **177/44/3/0**，两份 success/error 均与基线逐字一致。三份丢失成功和新增错误行均为 **0**，不跨文件加总。最终四个 Rust 集中目标 **17 通过/0 失败/0 忽略**；18 项脚本单测、make build（137.32 秒）、扩大全目标 Clippy（860.66 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 439 个代码文件、126766 行；27 个最终证据产物及 27 个有效基线产物纳入[机器审计](compatibility/results/2026-11-19-parameterized-fulltext-match-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-参数化-fulltext-match-的共同字面量绑定)。
- Limitations：`selected_official_files_accepted=false`，三份 runner/tester exit 均为 **1**，分别保留 **51、18、44** 条独立 FULLTEXT 失败，fulltext2 另有 **3** 条官方忽略；所选官方文件没有参数化 MATCH 直接案例，直接验收来自 MOI 原形状 Rust 测试。只接受 positional `?` search string 与既有字面量语义；query expansion、任意 search expression 和完整 FULLTEXT 能力不在范围内。首份文件首轮大插入触发 6 秒客户端超时并级联为 **150/60/0/1**，该轮未用于验收；空载复跑使用同一冻结程序并保留首轮证据。现有 4 MiB 内部读预算、16 MiB 写集边界不变，无 spill。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-19 — 事务性 CREATE TABLE LIKE 的 Schema 与索引克隆

- Added/Changed：对照固定 MO `mysql_sql.y`、`build_ddl.go` 和 `build_show_util.go::ConstructCreateTableSQL`，支持 `CREATE [TEMPORARY] TABLE [IF NOT EXISTS] target LIKE source`。同一授权事务 `View` 在 EXECUTE 时解析源 BASE TABLE，克隆当前可表示的列、默认值、自动时间属性、主键及普通/UNIQUE/default/ngram FULLTEXT 索引；清除源 relation、主键、索引、sequence 身份和稳定 sequence slot，由原 CREATE owner 分配独立身份。目标为空表且序号独立，不复制源行或高水位；覆盖跨库、临时源/目标、显式事务、SQL PREPARE、VIEW 拒绝及只要求目标 CREATE 权限。LIKE 与显式定义/AS query 混用继续报错。表 COMMENT、charset/collation 持久化、IVFFLAT/HNSW、外键、分区和 CLONE 不在本块范围。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0151](docs/adr/0151-create-table-like.md)。
- Validation：同一 SHA256 `516ec1f3…`（size 28122706，mtime `2026-11-19 12:50:50 +0800`）串行回放两份未改官方原文件。`database/create_table_like.sql` 从 **17 成功/8 失败/0 忽略/0 异常** 变为 **24/1/0/0**，新增第 **3、4、6、14、15、23、26** 行；`ddl/create_table_like.sql` 从 **77/61/0/0** 变为 **113/25/0/0**，新增 **36** 条主键、UNIQUE、临时源、自增、PREPARE 和 VIEW 拒绝相关成功。两份丢失成功及新增错误行均为 **0**；DDL 第 **59、112** 行共同错误块变为缺失源表 1146，其余共同错误块不变。最终 11 个 Rust 集中目标 **56 通过/0 失败/2 个旧 reader 条件忽略**，无排除测试；18 项脚本单测、make build（110.54 秒）、扩大全目标 Clippy（594.01 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 439 个代码文件、126620 行；18 个最终证据产物及 18 个有效基线产物纳入[机器审计](compatibility/results/2026-11-19-create-table-like-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-事务性-create-table-like-的-schema-与索引克隆)。
- Limitations：`selected_official_files_accepted=false`，两份 runner/tester exit 均为 **1**。database 保留 SHOW CREATE VIEW 第 **25** 行；DDL 保留分区及级联 **11** 条、外键及级联 **10** 条、临时表既有结果/诊断差 **3** 条及 SHOW CREATE VIEW 第 **168** 行。只接受当前可表示 Schema 的事务性 LIKE 克隆；表 COMMENT、charset/collation 没有新增持久表示，IVFFLAT/HNSW、外键、分区、CLONE 和 SHOW CREATE VIEW 不在范围内。现有 4 MiB 内部读预算、16 MiB 写集及临时会话资源边界不变，无 spill。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-19 — 会话用户变量的共同文本读取

- Added/Changed：对照固定 MO `base_binder.go`、`evalExpression.go::VarExpressionExecutor` 和 `eval_expr_util.go::GenVectorByVarValue/getVal`，会话在原值旁保存赋值 Kind 和 TIMESTAMP 赋值时区，独立 `user_variable` 模块统一执行文本读取。支持 BOOL、整数、DECIMAL、文本/二进制、JSON、DATE、DATETIME、TIME、TIMESTAMP 的直接读取及既有表达式、DML、PREPARE 组合；BOOL 输出 `true/false`，TIME/DATETIME 使用 scale 0，TIMESTAMP 保留声明 scale 和赋值时区。`EXECUTE USING` 继续传原始 Cell，FLOAT/FLOAT32 和向量读取继续拒绝。独立模块消除了求值上下文与变量模块的依赖环。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0150](docs/adr/0150-user-variable-text-reads.md)。
- Validation：同一 SHA256 `11c94156…`（size 28122594，mtime `2026-11-19 09:10:14 +0800`）串行回放四份未改官方原文件。`expression/set_variable.sql` 从 **12 成功/6 失败/0 忽略/0 异常** 变为 **18/0/0/0**，新增第 **2、5、14、16、18、24** 行；`sequence/seq_func2.sql` 从 **20/55/0/0** 变为 **33/42/0/0**，新增第 **9、12、15、18、21、24、27、30、39、42、45、54、57** 行；`prepare/prepare.test` 从 **486/22/0/0** 变为 **487/21/0/0**，只新增第 **48** 行；`prepare/prepare_transaction.sql` 保持 **101/0/0/0** 且逐字一致。四份丢失成功、新增失败行及共同错误块变化均为 **0**，均为 0 未执行、0 未报告、0 上游跳过、0 超时及 0 基础设施诊断，不跨文件加总。最终 20 个 Rust 集中目标 **126 通过/0 失败/3 个旧 reader 条件忽略/4 个显式基线差异排除**（319.61 秒），排除项经第 80、81 块冻结程序的 Go 驱动探针确认且不计为通过；18 项脚本单测、make build（55.87 秒）、扩大全目标 Clippy（541.93 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 438 个代码文件、126108 行；36 个最终证据产物及 36 个有效基线产物纳入[机器审计](compatibility/results/2026-11-19-user-variable-text-reads-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-会话用户变量的共同文本读取)。
- Limitations：`selected_official_files_accepted=false`；SEQUENCE 保留 **42** 条独立失败，PREPARE 保留 **21** 条独立失败。SET VARIABLE 和事务 PREPARE 严格完整通过。只接受上述类型及组合的有界文本读取；FLOAT/FLOAT32、向量读取、JSON/UUID CAST 赋值、标量子查询赋值、SEQUENCE 赋值和布尔比较赋值不在范围内。现有 4 MiB 内部读预算和 16 MiB 写集边界不变，无 spill。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-19 — PREPARE 的参数化 LIMIT/OFFSET 共同求值

- Added/Changed：对照固定 MO `query_builder.go::bindLimit` 和 `limit_binder.go::LimitBinder`，准备期只对直接 LIMIT/OFFSET `?` 使用中性行数并保留参数计数，EXECUTE 继续编译原 SQL 并绑定真实值。共享 `query::row_count` 复用受检 `numeric_cast` 将合法文本转为 `uint64`；普通查询、TOP-N、JOIN、派生表、UNION、CTAS、INSERT SELECT 和有序 UPDATE 复用同一入口。CTAS 分开检查建表定义与 AS SELECT 参数，内部 `Command::Create` 保存查询参数个数。显式 NULL、负数、浮点、非法文本及建表定义参数继续报错。任意行数表达式参数、完整预编译计划缓存和其他 DDL 参数不在范围内。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0149](docs/adr/0149-prepared-limit-offset.md)。
- Validation：同一 SHA256 `21ec7030…`（size 28104610，mtime `2026-11-19 08:24:41 +0800`）串行回放五份未改官方原文件。`prepare/prepare.test` 从 **477 成功/31 失败/0 忽略/0 异常** 变为 **486/22/0/0**，恰好解除第 **252、254、255、257、258、259、263、266、268** 行；`optimizer/pushdown.test` 从 **31/9/1/0** 变为 **33/7/1/0**，恰好解除第 **38、41** 行。两份丢失成功、新增失败行及共同错误块变化均为 **0**。`dml/select/limit.sql` 保持 **27/0/0/0**、`dml/update/update.test` **168/0/17/0**、`prepare/prepare_transaction.sql` **101/0/0/0**，三份 success/error 与基线逐字一致。五份均 0 未执行、0 未报告、0 上游跳过、0 超时及 0 基础设施诊断，不跨文件加总。最终 14 个 Rust 集中目标 **95 通过/0 失败/0 忽略**（1630.74 秒）；18 项脚本单测、make build（55.95 秒）、扩大全目标 Clippy（1249.12 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 436 个代码文件、125862 行；45 个最终证据产物及 45 个有效基线产物纳入[机器审计](compatibility/results/2026-11-19-prepared-limit-offset-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-prepare-的参数化-limitoffset-共同求值)。
- Limitations：`selected_official_files_accepted=false`；PREPARE 保留 **22** 条独立失败，pushdown 保留 **7** 条独立失败和 **1** 条官方忽略，UPDATE 保留 **17** 条官方忽略，忽略不计为通过。LIMIT 和事务 PREPARE 严格完整通过，UPDATE 含官方忽略通过。只接受直接 LIMIT/OFFSET 参数及列出的查询、DML、SQL/二进制 PREPARE 子范围。现有 4 MiB 内部读预算和 16 MiB 写集边界不变，无 spill。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-19 — ORDER BY NULLS FIRST/LAST 的共同排序机制

- Added/Changed：对照固定 MO `query_builder.go::bindOrderBy`、`colexec/order/order.go` 和 `colexec/top/top.go`，支持独立的显式 NULLS FIRST/LAST；ASC 默认 NULLS FIRST、DESC 默认 NULLS LAST。共享 `SortKey` 同时保存方向和空位，`RankedRow` 先比较 NULL/非 NULL 位置，再仅对非 NULL 值应用方向。全排序、LIMIT/OFFSET TOP-N、主键有序扫描、派生表、UNION、JOIN、聚合、CTAS、单表/JOIN 有序 UPDATE 和 SQL PREPARE 复用同一查询路径。UPDATE 后置子句 marker 保留并在分类层恢复空位，canonical SQL 往返不丢失。`WITH FILL`、窗口排序、`ORDER BY TRUE` 诊断、独立括号 UNION 形状和 SELECT PREPARE 参数化 LIMIT 不在范围内。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0148](docs/adr/0148-order-by-nulls.md)。
- Validation：同一 SHA256 `22649ade…`（size 28078194，mtime `2026-11-19 06:59:01 +0800`）串行回放五份未改官方原文件。`dml/select/order_by_with_nulls.sql` 从 **117 成功/15 失败/0 忽略/0 异常** 变为 **129/3/0/0**，恰好解除第 **230、231、243、244、245、262、263、264、265、280、281、282** 行；`ddl/create_table_as_select.sql` 从 **313/393/30/222** 变为 **325/381/30/222**，恰好解除第 **489–491、494–496、499–501、504–506** 行。两份新增成功各 **12**、丢失成功 **0**、新增失败行及共同错误块变化均为 **0**。`dml/select/limit.sql` 保持 **27/0/0/0**、`dml/update/update.test` **168/0/17/0**、`prepare/prepare_transaction.sql` **101/0/0/0**，三份 success/error 与基线逐字一致。五份均 0 未执行、0 未报告、0 上游跳过、0 超时及 0 基础设施诊断，不跨文件加总。最终 12 个 Rust 集中目标 **81 通过/0 失败/0 忽略**（696.18 秒）；18 项脚本单测、make build（83.10 秒）、扩大全目标 Clippy（1314.71 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 436 个代码文件、125609 行；45 个最终证据产物及 45 个有效基线产物纳入[机器审计](compatibility/results/2026-11-19-order-by-nulls-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-order-by-nulls-firstlast-的共同排序机制)。
- Limitations：`selected_official_files_accepted=false`；NULLS 文件保留第 **32** 行 `ORDER BY TRUE` 诊断和第 **151、185** 行括号 UNION 失败，CTAS 保留 **381** 条失败、**30** 条官方忽略和 **222** 条异常，UPDATE 保留 **17** 条官方忽略，忽略不计为通过。只接受上述有界共同空位排序及列出的查询、DML、PREPARE 子范围；`WITH FILL`、窗口排序和完整 ORDER BY 能力不在本块范围。现有 4 MiB 内部读预算和 16 MiB 写集边界不变，无 spill。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-19 — ON DUPLICATE KEY IGNORE 的共同冲突忽略

- Added/Changed：对照固定 MO `mysql_sql.y::insert_no_with_stmt/on_duplicate_key_update_opt`、`build_constraint_util.go` 和 `on_duplicate_key.go`，支持普通 INSERT 的 `ON DUPLICATE KEY IGNORE`。MO dialect 只规范化括号深度为零的完整词序列到既有 `Insert.ignore`，canonical SQL 使用等价 `INSERT IGNORE`；VALUES、SET、SELECT、普通执行和 SQL PREPARE 复用 `DuplicateState`，跳过持久行及批内主键/唯一键冲突。持久/临时表、序号消耗、严格 DML 除零关闭、NOT NULL 语句原子性、ROLLBACK 和重开沿用原 owner。两种 IGNORE 拼写叠加、IGNORE+ODKU、`ON CONFLICT`、ODKU 更新主键/唯一键和通用错误抑制不在范围内。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0147](docs/adr/0147-on-duplicate-key-ignore.md)。
- Validation：同一 SHA256 `8ee11cce…`（size 28078226，mtime `2026-11-19 05:17:17 +0800`）串行回放四份未改官方原文件。`dml/insert/on_duplicate_ignore.sql` 从 **7 成功/8 失败/0 忽略/0 异常** 变为 **15/0/0/0** 严格完整通过，恰好解除第 **4、5、7、8、10、11、33、34** 行，新增成功 **8**、丢失成功 **0**、新增失败行及共同错误块变化均为 **0**。`dml/insert/insert_ignore.sql` 保持 **39/5/14/0**，`dml/insert/on_duplicate_key_edge.sql` **66/0/0/0**、`prepare/prepare_transaction.sql` **101/0/0/0**，三份 success/error 均与基线逐字一致。四份均 0 未执行、0 未报告、0 上游跳过及 0 基础设施诊断，不跨文件加总。最终 10 个 Rust 集中目标 **72 通过/0 失败/0 忽略**（977.66 秒）；18 项脚本单测、make build（85.10 秒）、扩大全目标 Clippy（1298.78 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 435 个代码文件、125304 行；36 个最终证据产物及 36 个有效基线产物纳入[机器审计](compatibility/results/2026-11-19-on-duplicate-key-ignore-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-on-duplicate-key-ignore-的共同冲突忽略)。
- Limitations：`selected_official_files_accepted=false`；INSERT IGNORE 保留第 **61–63** 行分区及级联、第 **76–77** 行 `generate_series` 及结果差和 **14** 条官方忽略。只接受上述有界共同冲突忽略及既有 PREPARE、序号、事务和重开子范围；IGNORE+ODKU、两种 IGNORE 拼写叠加、PostgreSQL `ON CONFLICT`、ODKU 更新主键/唯一键、通用错误抑制、外键、分区、越界裁剪和完整 INSERT 冲突语法不在本块范围。现有 4 MiB 内部读预算和 16 MiB 写集边界不变，无 spill。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-19 — JOIN UPDATE 写前 LIMIT 与多目标去重顺序

- Added/Changed：对照固定 MO `mysql_sql.y::update_no_with_stmt`、`build_update.go::selectUpdateTables` 和 `build_dml_util.go::makePreUpdateDeletePlan`，普通 JOIN UPDATE 在单个 `table_reference` 上支持写前 LIMIT，允许 JOIN 中一个或多个实际写目标。MO dialect 记录顶层逗号扩展，只放行单 `table_reference` 的 LIMIT；分类层删除多来源 UPDATE LIMIT 的统一拒绝。既有共享 SELECT/JOIN 先执行 ORDER BY/TOP-N，`execute_multi_update` 再按真实 redb 行键逐目标去重；重复命中占用 LIMIT 名额，同一目标行只写一次。支持无 ORDER BY、参数化 SQL PREPARE、WITH UPDATE、LIMIT 0 和 ROLLBACK；顶层逗号多表 LIMIT、UPDATE FROM 后子句和负 LIMIT 保持错误。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0146](docs/adr/0146-join-update-limit.md)。
- Validation：同一 SHA256 `43c948b1…`（size 28078146，mtime `2026-11-19 04:23:57 +0800`）串行回放四份未改官方原文件。`dml/update/update.test` 保持 **168 成功/0 失败/17 忽略/0 异常**，`dml/update/update_pg_style_from.sql` **80/17/0/0**，`dml/insert/on_duplicate_key_edge.sql` **66/0/0/0**、`prepare/prepare_transaction.sql` **101/0/0/0**。四份新增/丢失成功、新增失败行及共同错误块变化均为 **0**，success/error 均与同 HEAD 基线逐字及逐行一致；均 0 未执行、0 未报告、0 上游跳过及 0 基础设施诊断，不跨文件加总。官方文件没有新路径的直接组合，只作守护；新路径由 Rust 测试证明。最终 18 个 Rust 集中目标 **116 通过/0 失败/2 个旧 reader 条件忽略**（1759.85 秒）；18 项脚本单测、make build（77.57 秒）、扩大全目标 Clippy（1435.47 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 435 个代码文件、125061 行；36 个最终证据产物及 36 个有效基线产物纳入[机器审计](compatibility/results/2026-11-19-join-update-limit-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-join-update-写前-limit-与多目标去重顺序)。
- Limitations：`selected_official_files_accepted=false`；UPDATE 保留 17 条官方忽略，UPDATE FROM 保留生成列/外键 DDL 及级联 17 条失败，`official_files_directly_cover_join_update_limit=false`。只接受上述单个 JOIN `table_reference` 的写前 LIMIT、逐目标去重顺序及既有 PREPARE/WITH/事务子范围；顶层逗号多表 LIMIT、UPDATE FROM 后 ORDER BY/LIMIT、`NULLS FIRST/LAST`、`WITH FILL`、临时关系写入和通用流式 UPDATE 不在范围内。现有 4 MiB 内部读预算和 16 MiB 写集边界不变，无 spill。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet、make experiments 或性能对比，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-19 — ODKU 非唯一自增列更新与共同高水位

- Added/Changed：对照固定 MO `build_dml_util.go::buildUpdatePlans`、`preinsert.go::shouldConvertZeroToNull` 和 `incrservice/column_cache.go::insertAutoValues/updateTo`，ODKU 在既有主键/唯一键 1105 守卫后允许更新非唯一整数自增列，复用普通 UPDATE 绑定、`updated_row` 和 `Sequences::record_update/advance_update`。各列只推进最大正数高水位，显式零和 signed 负数保留且不推进，小值及 no-op 不降低高水位，NULL 返回 3819；覆盖多列、SQL PREPARE、持久/临时表、ROLLBACK、重开、语句原子性和无符号耗尽。候选 INSERT 仍先经 `Sequences::fill`，INSERT IGNORE 行为不变。主键或唯一键目标、非常量 NULL 自动生成、完整 AUTO_INCREMENT、`auto_increment_increment` 和分布式序号不在范围内。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0145](docs/adr/0145-odku-auto-increment-update.md)。
- Validation：同一 SHA256 `7c4992d9…`（size 28078146，mtime `2026-11-19 03:12:50 +0800`）串行回放五份未改官方原文件。`dml/insert/insert_duplicate.sql` 保持 **426 成功/144 失败/0 忽略/0 异常**，`auto_increment/auto_increment.sql` **321/0/0/0**、`auto_increment/auto_increment_columns.sql` **276/10/0/0**、`dml/insert/on_duplicate_key_edge.sql` **66/0/0/0**、`prepare/prepare_transaction.sql` **101/0/0/0**。五份新增/丢失成功、新增失败行及共同错误块变化均为 **0**，success/error 均与同 HEAD 基线逐字一致；均 0 未执行、0 未报告、0 上游跳过及 0 基础设施诊断，不跨文件加总。官方文件没有新路径的直接组合，只作守护；新路径由 Rust 测试证明。最终 20 个 Rust 集中目标 **104 通过/0 失败/4 个旧 reader 条件忽略**（379.70 秒）；18 项脚本单测、make build（97.25 秒）、扩大全目标 Clippy（1406.83 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 435 个代码文件、124908 行；45 个最终证据产物及 45 个基线产物纳入[机器审计](compatibility/results/2026-11-19-odku-auto-increment-update-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-odku-非唯一自增列更新与共同高水位)。
- Limitations：`selected_official_files_accepted=false`；duplicate 保留 144 条已分类失败，columns 保留 10 条独立失败，`official_files_directly_cover_new_non_unique_auto_increment_update_path=false`。只接受上述非唯一整数自增列 ODKU 更新及共同高水位有界机制；主键或唯一键目标、非常量 NULL 自动生成、完整 AUTO_INCREMENT、`auto_increment_increment` 和分布式序号不在本块范围。现有 4 MiB 内部读预算和 16 MiB 写集边界不变，无 spill。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-19 — 会话临时表二级索引 DDL 的共同生命周期

- Added/Changed：对照固定 MO `build_alter_table.go::allowTempTableAlterForIndex`、`ResolveAlterTableAlgorithm` 和 `build_ddl.go` 索引路径，temporary owner 精确放行独立 CREATE/DROP INDEX、单操作 ALTER ADD 普通/UNIQUE/FULLTEXT INDEX，以及仅含 DROP INDEX/KEY 的 ALTER。会话临时表复用既有 Schema、backfill/cleanup、唯一约束、FULLTEXT 目录、权限、SQL PREPARE、事务 savepoint 和同名持久表隔离；其他临时表 ALTER 保持拒绝。多操作 ADD INDEX、IVF/向量、外键、分区和优化器索引选择不在范围内。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0144](docs/adr/0144-temporary-secondary-index-ddl.md)。

- Validation：同一 SHA256 `8373a15a…`（size 28078146，mtime `2026-11-19 00:59:56 +0800`）串行回放四份未改官方原文件。`table/temporary_table/temp_table_index.sql` 从 **25 成功/17 失败/0 忽略/0 异常** 变为 **38/4/0/0**，恰好解除第 **23、24、25、35、37、40、46、47、50、51、63、64、65** 行，新增成功 **13**、丢失成功 **0**、新增失败行及共同错误块变化均为 **0**。`dml/show/IndexMetadata.test` **85/0/0/0**、`ddl/index_metadata.sql` **89/0/0/0**、`prepare/prepare_transaction.sql` **101/0/0/0** 严格完整通过，三份 success/error 均与基线逐字一致。四份均 0 未执行、0 未报告、0 上游跳过及 0 基础设施诊断，不跨文件加总。最终八个 Rust 集中目标 **43 通过/0 失败/0 忽略**（1046.11 秒）；18 项脚本单测、make build（55.35 秒）、扩大全目标 Clippy（1707.58 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 435 个代码文件、124719 行；36 个最终证据产物及 36 个基线产物纳入[机器审计](compatibility/results/2026-11-19-temporary-secondary-index-ddl-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-19-会话临时表二级索引-ddl-的共同生命周期)。
- Limitations：`selected_official_files_accepted=false`；目标文件保留第 **69、78、79、82** 行四条 IVF/向量索引相关失败。只接受上述临时表二级索引 DDL 及既有共同生命周期；完整临时表 ALTER、多操作 ADD INDEX、IVF/向量、外键、分区、ALTER INDEX visibility/reindex 和优化器索引选择不在本块范围。现有 4 MiB backfill 预算、16 MiB 写集及会话临时表资源边界不变，无 spill。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-18 — INSERT IGNORE 的共同冲突忽略与除零规则

- Added/Changed：对照固定 MO `mysql_sql.y`、`build_constraint_util.go`、`on_duplicate_key.go`、`baseTemplate.go::checkDivisionByZeroBehavior` 和 `mysql_cmd_executor.go::isIgnoreStatement`，在 VALUES、SET、SELECT、普通执行及 SQL PREPARE 中保留并执行 INSERT IGNORE。写层复用 ODKU 的 `DuplicateState`，跳过持久行及批内暂存行的主键/唯一键冲突，无冲突候选继续写入；既有 `Sequences::fill` 在过滤前分配序号，被忽略行也消耗自增值，持久/临时表、自治高水位、ROLLBACK 和重开复用原 owner。IGNORE 在严格模式下将除零写为 NULL，NOT NULL、列数、目标表和类型转换等非冲突错误仍返回。IGNORE+ODKU、通用错误抑制、外键、分区和越界裁剪不在范围内。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0143](docs/adr/0143-insert-ignore.md)。
- Validation：同一 SHA256 `8d4eefa5…`（size 28078146，mtime `2026-11-18 23:41:24 +0800`）串行回放九份未改官方原文件。INSERT IGNORE 主文件从 **18 成功/26 失败/14 忽略/0 异常** 变为 **39/5/14/0**，恰好解除第 **4–7、11、12、17–20、25、26、29、45、50、70–72、90、130、133** 行；严格除零 **44/0/0/0**、PREPARE 除零 **198/0/0/0** 转为严格完整通过，普通除零为 **132/33/0/0**，YEAR 保持 **81/396/0/0**。AUTO_INCREMENT 主文件 **321/0/0/0**、columns **276/10/0/0**、ODKU edge **66/0/0/0**、事务 PREPARE **101/0/0/0**，四份 success/error 均与基线逐字一致。九份均新增失败 **0**、丢失成功 **0**、0 未执行及 0 基础设施诊断，忽略不计为通过且不跨文件加总；INSERT IGNORE 第 **62、76** 行和 YEAR 第 **301** 行共同错误块变化已审计，其余共同错误块不变。最终三个 Rust 集中目标 **13 通过/0 失败/0 忽略**（557.03 秒）；18 项脚本单测、make build（61.72 秒）、扩大全目标 Clippy（611.37 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 435 个代码文件、124561 行；81 个最终证据产物及 81 个基线产物纳入[机器审计](compatibility/results/2026-11-18-insert-ignore-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-18-insert-ignore-的共同冲突忽略与除零规则)。
- Limitations：`selected_official_files_accepted=false`；INSERT IGNORE 主文件保留分区及大结果中断 **5** 条失败和 **14** 条官方忽略，普通除零保留 **33** 条独立失败，YEAR 保留 **396** 条独立失败，columns 保留 **10** 条独立失败。只接受上述主键/唯一键冲突忽略、序号消耗及 INSERT 除零有界共同机制；完整 INSERT IGNORE、通用错误抑制、外键、分区、越界裁剪和 IGNORE+ODKU 不在本块范围。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-18 — 会话 sql_mode、DML 除零与显式零自增

- Added/Changed：对照固定 MO `variables.go::SystemVariableSetType`、`baseTemplate.go::checkDivisionByZeroBehavior` 和 `preinsert.go`，支持会话 `sql_mode` 的 `ERROR_FOR_DIVISION_BY_ZERO`、`NO_AUTO_VALUE_ON_ZERO`、`STRICT_TRANS_TABLES` 三成员字符串、DEFAULT、TEXT 用户变量及既有标量表达式赋值/readback，按 MO 顺序规范化并原子拒绝未知值。现有 `EvalContext` 传递实时模式，DML 仅在严格模式与除零错误模式同时开启时返回 1365；SQL EXECUTE 使用当时模式。唯一 `Sequences::fill` 入口在 NO_AUTO 下保留 signed/unsigned INSERT 显式零且不消耗序号，NULL/省略仍分配，覆盖 VALUES、INSERT SELECT、ODKU、多列、持久/临时表、ROLLBACK 和重开。修复 `SET @old_sql_mode=@@sql_mode` 的用户变量 RHS 求值。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0142](docs/adr/0142-session-sql-mode.md)。
- Validation：同一 SHA256 `c81696b1…`（size 28061634，mtime `2026-11-18 22:34:44 +08:00`）串行回放六份未改官方原文件。严格除零从 **20 成功/24 失败/0 忽略/0 异常** 变为 **40/4/0/0**，恰好解除第 **17–21、25–29、33、42、51、58、64、73、75–77、81** 行，新增成功 **20**、丢失成功 **0**、新增失败行及共同错误块变化均为 **0**。LOAD DATA 从 **180/183/2/0** 变为 **183/180/2/0**，只解除第 **209、210、213** 行会话赋值依赖；第 **446、454** 行仍以未知模式 20101 失败，两处共同错误块变化已审计，其余共同错误块不变。AUTO_INCREMENT 主文件 **321/0/0/0**、columns **276/10/0/0**、ODKU edge **66/0/0/0**、事务 PREPARE **101/0/0/0**，四份 success/error 均与基线逐字一致。六份均 0 未执行、0 基础设施诊断，不跨文件加总。最终 15 个 Rust 集中目标 **72 通过/0 失败/3 个旧 reader 条件忽略**（657.16 秒）；18 项脚本单测、make build（55.86 秒）、扩大全目标 Clippy（462.48 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 434 个代码文件、124239 行；54 个最终证据产物纳入[机器审计](compatibility/results/2026-11-18-session-sql-mode-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-18-会话-sql_modedml-除零与显式零自增)。
- Limitations：`selected_official_files_accepted=false`；严格除零保留三条 INSERT IGNORE 及依赖 SELECT，LOAD DATA 保留 180 条失败和 2 条官方忽略，columns 保留 10 条独立失败。只接受三个模式成员及上述有界语义；完整 SQL mode、GLOBAL 写入、数值 SET、INSERT IGNORE、LOAD DATA、`auto_increment_increment`、ODKU 自增更新和分布式序号不在本块范围。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-18 — 64 位 AUTO_INCREMENT 建表起点与分配时列范围校验

- Added/Changed：对照固定 MO `create.go::TableOptionAutoIncrement`、`build_ddl.go`、`incrservice` 和 LAST_INSERT_ID 函数 owner，支持完整 `uint64` 表级建表起点。MO dialect 只暂存超出 sqlparser 0.53 `Option<u32>` 容量的合法 `u64` 数字，小值保留原 AST；普通执行和 SQL PREPARE 共用编译结果。建表不再按目标列上限提前拒绝，现有 `Sequences::fill` 在分配后校验目标整数范围、提交自治高水位并返回具体 1690/22001。`LAST_INSERT_ID()` 按 MO 返回 `Kind::Uint64`/`Cell::UInt`，覆盖超过 `i64::MAX` 的值。持久/临时表、ROLLBACK 和重开复用原 owner。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0141](docs/adr/0141-auto-increment-create-start.md)。
- Validation：同一 SHA256 `a782ce83…`（size 28061314，mtime `2026-11-18 21:29:39 +0800`）串行回放五份未改官方原文件。`auto_increment/auto_increment.sql` 从 **300 成功/21 失败/0 忽略/0 异常** 变为 **321/0/0/0** 严格完整通过，恰好解除第 **108–114、313–319、324–330** 行，新增成功 **21**、丢失成功 **0**、新增失败行及共同错误块变化均为 **0**。`auto_increment_columns.sql` 保持 **276/10/0/0**，索引元数据 **89/0/0/0**、ODKU edge **66/0/0/0**、事务 PREPARE **101/0/0/0** 严格完整通过，后四份 success/error 均与基线逐字一致。五份均 0 未执行、0 基础设施诊断，不跨文件加总。最终 12 个 Rust 集中目标 **60 通过/0 失败/3 个旧 reader 条件忽略**（727.79 秒）；18 项脚本单测、make build（66.13 秒）、扩大全目标 Clippy（830.08 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 433 个代码文件、123768 行；45 个最终证据产物纳入[机器审计](compatibility/results/2026-11-18-auto-increment-create-start-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-18-64-位-auto_increment-建表起点与分配时列范围校验)。
- Limitations：`selected_official_files_accepted=false`；`auto_increment_columns.sql` 仍保留整数字面量诊断 2 条、LOAD DATA 及级联 4 条、AUTO_INCREMENT DEFAULT 校验诊断 4 条。只接受上述建表起点、分配时范围校验、自治高水位和 uint64 readback 有界共同机制；完整 AUTO_INCREMENT、ODKU 自增更新、NO_AUTO_VALUE_ON_ZERO、GLOBAL offset、auto_increment_increment 和分布式序号不在本块范围。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-18 — INSERT 裸浮点字面量范围检查后向零截断

- Fixed：对照固定 MO `bind_insert.go`、`eval_expr_util.go::SetInsertValueNumber` 与 `overflowForNumericToNumeric`，在现有 `assignment` 中只对整数目标列的裸 `Value::Number` 小数/科学计数 token 先复用 `numeric_cast::cast` 做范围检查，再对 `trunc()` 结果复用同一转换。INSERT SET 与 SQL PREPARE 共用该路径；表达式、UPDATE、INSERT SELECT、括号、一元号和显式 CAST 保持通用舍入。截断后的显式自增值继续驱动既有自治高水位。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0140](docs/adr/0140-insert-numeric-literals.md)。
- Validation：同一 SHA256 `a8227d33…`（size 28061458，mtime `2026-11-18 19:37:32 +0800`）串行回放九份未改官方原文件。`dtype/bigint.test` **192 成功/13 失败/0 忽略/0 异常**，`dtype/int.test` **214/5/3/0**，`dtype/smallint.test` **208/2/12/0**，`dtype/tinyint.test` **238/3/3/0**，四份 success/error 均与同 HEAD 基线逐字一致。`auto_increment/auto_increment.sql` 从 **297/24/0/0** 变为 **300/21/0/0**，恰好解除第 **164、366、367** 行，新增成功 **3**、丢失成功 **0**、新增失败行及共同错误块变化均为 **0**。`auto_increment_columns.sql` 保持 **276/10/0/0**，索引元数据 **89/0/0/0**、ODKU edge **66/0/0/0**、事务 PREPARE **101/0/0/0**，这四份 success/error 均与基线逐字一致。九份均 0 未执行、0 基础设施诊断，官方忽略不计为通过且不跨文件加总。最终 11 个 Rust 集中目标 **57 通过/0 失败/3 个旧 reader 条件忽略**（64.30 秒）；18 项脚本单测、make build（58.53 秒）、扩大全目标 Clippy（442.38 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 432 个代码文件、123501 行；81 个证据产物纳入[机器审计](compatibility/results/2026-11-18-insert-numeric-literals-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-18-insert-裸浮点字面量范围检查后向零截断)。
- Limitations：`selected_official_files_accepted=false`；四份 dtype 仍分别保留 13、5、2、3 条失败及 0、3、12、3 条官方忽略，两份 AUTO_INCREMENT 文件分别保留 21、10 条独立失败。只接受裸 VALUES 浮点/小数 token 写整数列的范围检查后截断及既有自增高水位后果；普通整数、超大整数、字符串、十六进制、DECIMAL/FLOAT 目标列、LOAD DATA 和其他写入来源不在本块范围。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-18 — 自增耗尽的分配后校验与自治高水位

- Added/Changed：对照固定 MO `incrservice/column_cache.go::insertAutoValues/applyAutoValues`，整数自增列先分配并推进序号，再校验目标类型范围；耗尽错误返回 MO 对应的 1690/22001、具体 SQL 类型和实际越界值。现有 `Sequences` 在返回列赋值错误前以 Immediate 提交自治 sidecar，失败语句及业务 ROLLBACK 不回退高水位，主行、主键和索引保持原事务原子性，`LAST_INSERT_ID()` 保持最后成功生成值。覆盖持久/临时表、重开和连续失败；`BIGINT UNSIGNED` 失败批次也保留零耗尽哨兵。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0139](docs/adr/0139-auto-increment-exhaustion.md)。
- Validation：同一 SHA256 `ea6f75bf…`（size 28061458，mtime `2026-11-18 04:34:32 +0800`）串行回放五份未改官方原文件，`auto_increment/auto_increment.sql` 从同代码基线 **292 成功/29 失败** 变为 **297/24**，恰好新增第 **86、100、122、304、305** 行 **5** 条成功；`auto_increment/auto_increment_columns.sql` 从 **265/21** 变为 **276/10**，恰好新增 **11** 条指定耗尽语句成功。两份旧成功丢失、新增失败及共同错误块变化均为 0；索引元数据 **89/0**、ODKU edge **66/0**、事务 PREPARE **101/0** 严格完整通过且 success/error 逐字一致。五份均 0 官方忽略、0 异常、0 未执行、0 基础设施诊断。最终 18 个 Rust 集中目标 **90 通过/0 失败/4 个旧 reader 条件忽略**，序号故障与强杀守卫另 **2/2**；18 项脚本单测、make build、版本、扩大全目标 Clippy（630.14 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 431 个代码文件、123329 行；45 个证据产物纳入[机器审计](compatibility/results/2026-11-18-auto-increment-exhaustion-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-18-自增耗尽的分配后校验与自治高水位)。
- Limitations：`selected_official_files_accepted=false`；两份 AUTO_INCREMENT 文件分别保留 24、10 条独立失败。只接受上述分配后范围校验、具体耗尽诊断和自治高水位/哨兵有界共同机制；完整 AUTO_INCREMENT、BIGINT 大建表起点、signed TINYINT 起点 254、显式小数赋值、LOAD DATA、ODKU 自增更新、NO_AUTO_VALUE_ON_ZERO 和分布式序号不在本块范围。首次完整回归发现四处旧 1264 断言，已按新语义更新并完整重跑。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-18 — 会话 auto_increment_offset 与建表起始序号

- Added/Changed：对照固定 MO `variables.go`、`build_ddl.go::getAutoIncrementOffsetFromVariables` 和 `incrservice/types.go`，支持会话级 `auto_increment_offset` 的直接字面量赋值、SESSION/LOCAL、DEFAULT、1–65535 校验及 readback。新会话默认 1；CREATE TABLE 将当前值固定到现有 `Sequences::create` 的首个可分配值，非零表级 `AUTO_INCREMENT` 优先，零回退到会话值，后续 SET 不改写已有表。覆盖持久/临时表、SQL PREPARE、LAST_INSERT_ID、自治高水位、ROLLBACK 和重开；GLOBAL 赋值仍拒绝，GLOBAL readback 及 `auto_increment_increment` 保持默认 1。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0138](docs/adr/0138-auto-increment-offset.md)。
- Validation：同一 SHA256 `bfa5ea30…`（size 28061378，mtime `2026-11-18 03:32:05 +0800`）串行回放五份未改官方原文件，`auto_increment/auto_increment.sql` 从同 HEAD 基线 **287 成功/34 失败** 变为 **292/29**，恰好新增第 **431、434、436、439、442** 行 **5** 条成功，旧成功丢失、新增失败及共同错误块变化均为 0；`auto_increment/auto_increment_columns.sql` 保持 **265/21**，索引元数据 **89/0**、ODKU edge **66/0**、事务 PREPARE **101/0** 严格完整通过，后四份 success/error 逐字一致。五份均 0 官方忽略、0 异常、0 未执行、0 基础设施诊断。最终 17 个 Rust 集中目标 **86 通过/0 失败/4 个旧 reader 条件忽略**；18 项脚本单测、make build、版本、扩大全目标 Clippy（592.21 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 430 个代码文件、123134 行；45 个证据产物纳入[机器审计](compatibility/results/2026-11-18-auto-increment-offset-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-18-会话-auto_increment_offset-与建表起始序号)。
- Limitations：`selected_official_files_accepted=false`；两份 AUTO_INCREMENT 文件分别保留 29、21 条独立失败。只接受上述会话直接赋值、readback 与建表起点有界共同机制；GLOBAL 写入、`auto_increment_increment` 写入、完整 AUTO_INCREMENT、BIGINT 大起始值、signed TINYINT 起始值 254、耗尽诊断、小数显式赋值截断、ODKU 自增更新、NO_AUTO_VALUE_ON_ZERO 和分布式序号不在本块范围。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-18 — 列内 UNIQUE KEY 与自增列选项的共同解析

- Added/Changed：对照固定 MO `mysql_sql.y::column_attribute_list/column_attribute_elem/keys`，在 MO dialect 的 `parse_column_option` 扩展点统一接受列内 `UNIQUE KEY`，生成与 `UNIQUE` 相同的标准 AST；删除只在逗号或右括号前删除 `KEY` 的局部 token 规范化。普通列、自增列的两种属性顺序、持久及临时表、SQL PREPARE、唯一索引、1062、自治序号、回滚后的高水位和重开均复用既有 owner。表级约束及独立 INDEX DDL 路径保持不变。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0137](docs/adr/0137-column-unique-key.md)。
- Validation：同一 SHA256 `5678368e…`（size 28061122，mtime `2026-11-18 02:46:07 +0800`）串行回放五份未改官方原文件，`auto_increment/auto_increment.sql` 从同 HEAD 基线 **267 成功/54 失败** 变为 **287/34**，恰好新增持久及临时目标语句 **20** 条成功，旧成功丢失、新增失败及共同错误块变化均为 0；`auto_increment/auto_increment_columns.sql` 保持 **265/21**，索引元数据 **89/0**、ODKU edge **66/0**、事务 PREPARE **101/0** 严格完整通过，后四份 success/error 逐字一致。五份均 0 官方忽略、0 异常、0 未执行、0 基础设施诊断。最终 15 个 Rust 集中目标 **72 通过/0 失败/3 个旧 reader 条件忽略**；18 项脚本单测、make build、版本、扩大全目标 Clippy（515.17 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 429 个代码文件、122907 行；45 个证据产物纳入[机器审计](compatibility/results/2026-11-18-column-unique-key-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-18-列内-unique-key-与自增列选项的共同解析)。
- Limitations：`selected_official_files_accepted=false`；两份 AUTO_INCREMENT 文件分别保留 34、21 条独立失败。只接受上述列选项共同语法及既有索引/自增生命周期；完整 AUTO_INCREMENT、`auto_increment_offset`、ODKU 自增列更新、外键、分区、优化器索引选择和分布式序号不在本块范围。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-18 — ALTER TABLE DROP INDEX/KEY 持久索引生命周期

- Added/Changed：对照固定 MO `mysql_sql.y::alter_table_drop`、`build_ddl.go::buildAlterTableInplace`、`build_alter_table.go::ResolveAlterTableAlgorithm` 和 `compile/ddl.go` 索引删除路径，支持持久表 `ALTER TABLE ... DROP INDEX/KEY`。MO dialect 为 sqlparser 0.53 补充通用解析适配，规范化 SQL 恢复真实 DROP INDEX 并做 AST 往返；写层复用最终 Schema、二级索引清理和有序多操作 ALTER。纯删索引不扫描行，组合 DROP COLUMN 或主键变化时由既有 reshape 统一处理；支持 FULLTEXT 目录删除、SQL PREPARE、ALTER 权限、回滚、重启及缺失索引/PRIMARY 的 1091。临时表继续明确拒绝，多操作 ADD INDEX、外键、向量和分区不在范围内。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0136](docs/adr/0136-alter-drop-index.md)。
- Validation：同一 SHA256 `cdf23bbe…`（size 28061106，mtime `2026-11-18 01:54:18 +0800`）串行回放三份未改官方原文件，`dml/show/IndexMetadata.test` **85 成功/0 失败/0 官方忽略/0 异常/0 未执行**、`ddl/index_metadata.sql` **89/0/0/0/0** 严格完整通过，后者 success/error 与第 54 块逐字一致；SI `pessimistic_transaction/select_for_update.sql` **502/103/38/0/0**，相对第 66 块新增 6 条 ALTER 和 5 条 SHOW CREATE 成功，旧成功丢失、新增失败及共同错误块变化均为 0。最终 14 个 Rust 集中目标 **64 通过/0 失败/1 个旧 reader 条件忽略**；18 项脚本单测、make build、版本、扩大全目标 Clippy（663.87 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 429 个代码文件、122842 行；27 个证据产物纳入[机器审计](compatibility/results/2026-11-18-alter-drop-index-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-18-alter-table-drop-indexkey-持久索引生命周期)。
- Limitations：`selected_official_files_accepted=false`；SI 主文件保留 103 条独立失败及 38 条官方忽略，主文件 RC 全量回放未运行。只接受上述持久表 DROP INDEX/KEY 有界共同机制；临时表、多操作 ADD INDEX、ALTER INDEX visibility/reindex、外键、向量、分区、优化器索引选择及完整 ALTER 未接受。现有 4 MiB reshape 预算和 16 MiB 写集边界不变。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-18 — SELECT FOR UPDATE 单写者锁定读

- Added/Changed：对照固定 MO `query_builder.go::bindSelect/collectLockTargets/buildUnion`、`base_binder.go::baseBindSubquery` 和 `lock_op.go::Call/performLock`，为最外层裸 `FOR UPDATE` 接入现有单写者许可。锁定读保留 SI/RC 快照，后续真实写复用许可；支持普通单表、JOIN、派生表、视图、聚合、外层子查询、ORDER BY/LIMIT 和 SQL/二进制 PREPARE。SI 保留 20619，RC 复用等待、1205、1317 和最新快照；自动提交成功/错误、事务结束及断连均释放。DUAL 无锁目标，UNION 和锁变体及嵌套锁子句明确拒绝。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0135](docs/adr/0135-select-for-update.md)。
- Validation：同一 SHA256 `9c0f08ab…`（size 28061010，mtime `2026-11-18 00:43:16 +0800`）串行回放七份未改官方原文件，主文件 **491 成功/114 失败/38 官方忽略/0 异常/0 未执行**，UPDATE **168/0/17/0/0** 含官方忽略通过，SI/RC FLUSH 各 **35/0/0/0/0**、事务 PREPARE **101/0/0/0/0**、edge **66/0/0/0/0** 严格完整通过，FROM **80/17/0/0/0** 失败。UPDATE 第 199 行新增成功 **1**，第 65 块四份重叠文件旧成功丢失及新增失败行均为 0；三份守护及两份 FLUSH 日志逐字一致。最终 23 个 Rust 集中目标 **131 通过/0 失败/3 个旧 reader 条件忽略**；18 项脚本单测、make build、版本、扩大全目标 Clippy（569.11 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 429 个代码文件、122516 行；63 个证据产物纳入[机器审计](compatibility/results/2026-11-18-select-for-update-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-18-select-for-update-单写者锁定读)。
- Limitations：`selected_official_files_accepted=false`；主文件保留 114 条已分类失败及 38 条官方忽略，UPDATE 保留 17 条官方忽略，FROM 保留生成列/外键失败 17 条。只接受单写者裸 `FOR UPDATE` 共同机制；细粒度行/目标锁、多写者、锁等待图、死锁检测、分布式锁和完整事务隔离未接受。主文件仅 SI 回放，RC 全文件未运行。内部 SELECT/JOIN 保持 4 MiB 物化预算，写集保持 16 MiB。初次扩大 Clippy 的 `question_mark` 已修正并重跑最终 Clippy 与 23 个目标。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨进程恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-17 — UPDATE 自增列显式赋值与自主高水位

- Added/Changed：对照固定 MO `bind_update.go::bindUpdate`、`preinsert.go::shouldConvertZeroToNull` 和 `column_cache.go::insertAutoValues/updateTo`，普通单表、带 ORDER BY/LIMIT 的单表、JOIN、多目标及 UPDATE FROM 允许显式更新整数自增列。各路径共用行转换和 per-column 正数高水位，显式零保持、负数不推进、NULL 返回 3819，多列和 no-op 行使用同一规则。自主 `sequences.redb` 在主键/唯一索引校验前 Immediate 提交，高水位不随冲突或业务 ROLLBACK 回退；行和索引保持主事务原子性。覆盖 SQL PREPARE、重启、无符号零和 `u64::MAX` 耗尽；ODKU 自增更新及非常量 NULL 自动生成继续拒绝。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0134](docs/adr/0134-auto-increment-update.md)。
- Validation：同一 SHA256 `4c966cc7…`（size 27995906，mtime `2026-11-17 22:33:06 +0800`）串行回放六份未改官方原文件，`dml/update/update.test` **167 成功/1 失败/17 官方忽略/0 异常/0 未执行**，`auto_increment/auto_increment.sql` **267/54/0/0/0**，`auto_increment/auto_increment_columns.sql` **265/21/0/0/0**，`dml/update/update_pg_style_from.sql` **80/17/0/0/0**，`dml/insert/on_duplicate_key_edge.sql` **66/0/0/0/0** 与 `prepare/prepare_transaction.sql` **101/0/0/0/0** 严格完整通过。UPDATE 第 133、135 行新增成功 **2**，四份有同 HEAD 基线文件的旧成功丢失及新增失败行均为 0；FROM、edge 和事务 PREPARE 日志逐字一致。两份 AUTO_INCREMENT 无同 HEAD 基线，仅记录绝对结果和完整失败分类。最终 19 个 Rust 集中目标 **110 通过/0 失败/3 个旧 reader 条件忽略**；18 项脚本单测、make build、版本、扩大全目标 Clippy（573.31 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 428 个代码文件、122113 行；54 个证据产物纳入[机器审计](compatibility/results/2026-11-17-auto-increment-update-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-17-update-自增列显式赋值与自主高水位)。
- Limitations：`selected_official_files_accepted=false`；UPDATE 保留 SELECT FOR UPDATE 1 条和 17 条官方忽略，两份 AUTO_INCREMENT 分别保留 54、21 条已分类失败，UPDATE FROM 保留生成列及外键 DDL/级联 17 条。只接受显式整数自增赋值及自主高水位的有界子范围；完整 AUTO_INCREMENT、ODKU 自增更新、非常量 NULL 自动生成、NO_AUTO_VALUE_ON_ZERO、分布式序号和通用流式 UPDATE 未接受。内部 SELECT/JOIN 保持 4 MiB 物化预算，写集保持 16 MiB。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘、两文件同恢复点及跨格式迁移未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-17 — UPDATE 写前源行排序与限额

- Added/Changed：对照固定 MO `mysql_sql.y::update_no_with_stmt`、`build_update.go::buildTableUpdate` 和 `bind_update.go::bindUpdate`，为普通单表及 JOIN UPDATE 接入写前源行 ORDER BY；普通单表可组合既有 LIMIT。分类前暂存真实表达式，有序单表 UPDATE 复用多目标 UPDATE 的旧行、真实行键及赋值投影，经 SELECT/JOIN 绑定、稳定排序和 TOP-N 后再执行原子写入；无 ORDER BY 的单表 UPDATE 保持原路径。支持多排序键及方向、JOIN 源列、参数化 SQL PREPARE、冲突回滚和 no-op affected rows。UPDATE FROM 后 ORDER BY/LIMIT 与 JOIN/多目标 UPDATE LIMIT 继续拒绝。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0133](docs/adr/0133-update-order-by.md)。
- Validation：同一 SHA256 `a58e0d34…`（size 27994594，mtime `2026-11-17 21:25:58 +0800`）串行回放四份未改官方原文件，`dml/update/update.test` **165 成功/3 失败/17 官方忽略/0 异常/0 未执行**，`dml/update/update_pg_style_from.sql` **80/17/0/0/0**，`dml/insert/on_duplicate_key_edge.sql` **66/0/0/0/0** 与 `prepare/prepare_transaction.sql` **101/0/0/0/0** 严格完整通过。UPDATE 第 88–89 行新增成功 **2**，所有文件旧成功丢失及新增失败行均为 0；FROM、edge 和事务 PREPARE 日志逐字一致。最终 16 个 Rust 集中目标 **90 通过/0 失败/2 个旧 reader 条件忽略**；18 项脚本单测、make build、版本、扩大全目标 Clippy（623.68 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 427 个代码文件、121772 行；36 个证据产物纳入[机器审计](compatibility/results/2026-11-17-update-order-by-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-17-update-写前源行排序与限额)。
- Limitations：`selected_official_files_accepted=false`；UPDATE 保留自增更新 2、SELECT FOR UPDATE 1，UPDATE FROM 保留生成列及外键 DDL/级联 17。只接受普通单表和 JOIN UPDATE 的写前源行排序、既有单目标 LIMIT 与 SQL PREPARE 子范围；JOIN/多目标 LIMIT、FROM 后子句执行、NULLS FIRST/LAST、WITH FILL、自增更新、通用流式 UPDATE 和 spill 未接受。内部 SELECT/JOIN 保持 4 MiB 物化预算，写集保持 16 MiB。初次 Clippy 的本块 `obfuscated_if_else` 已修正，最终构建、16 个目标和四份 final2 回放均重新执行。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨格式迁移未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-17 — 确定性算术常量表达式列默认值

- Added/Changed：对照固定 MO `build_util.go::buildDefaultExpr`、`build_ddl.go::buildTableDefs` 和 `build_alter_add_column.go`，在 DDL 绑定期折叠字面量、括号、一元 `+/-`、二元 `+ - * / DIV MOD %` 组成的确定性算术常量及标准 `TypedString`。新增 `default_expr.rs` 复用行式求值和既有类型转换，CREATE/ALTER 共用同一入口并写回 `ColumnDefault`；INSERT、UPDATE、多目标 UPDATE、ODKU、SQL PREPARE、ALTER 回填、目录展示和重启复用该元数据。普通字面量、直接负数字面量和 CURRENT_TIMESTAMP 保持原 owner。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0132](docs/adr/0132-arithmetic-column-defaults.md)。
- Validation：同一 SHA256 `7b98b23e…`（size 27992562，mtime `2026-11-17 19:24:01 +0800`）串行回放五份未改官方原文件，`dml/update/update.test` **163 成功/5 失败/17 官方忽略/0 异常/0 未执行**，`optimistic/insert.test` **203/41/21/1/0**，`pessimistic_transaction/insert.test` **181/17/77/1/0**，`dml/insert/on_duplicate_key_edge.sql` **66/0/0/0/0** 与 `prepare/prepare_transaction.sql` **101/0/0/0/0** 严格完整通过。相对第 62 块分别新增成功 **9、6、6**，所有文件旧成功丢失及新增失败行均为 0；edge 和事务 PREPARE 日志逐字一致。最终 17 个 Rust 集中目标 **103 通过/0 失败/4 个旧 reader 条件忽略**；18 项脚本单测、make build、版本、扩大全目标 Clippy（457.48 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 426 个代码文件、121453 行；45 个证据产物纳入[机器审计](compatibility/results/2026-11-17-arithmetic-defaults-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-17-确定性算术常量表达式列默认值)。
- Limitations：`selected_official_files_accepted=false`；UPDATE 保留 ORDER BY/LIMIT 2、自增更新 2、SELECT FOR UPDATE 1。两份 INSERT 保留 NOW()、DATE(...)、mo_ctl、大插入及其他独立缺口，各有 1 条 6000 ms 异常；pessimistic 的 4 个共同错误块保留时间相关诊断/计数差异。只接受上述确定性算术和 TypedString 子范围，任意函数、列引用、变量、参数、子查询及通用表达式默认值未接受，FLOAT 表达式写 DECIMAL 的既有拒绝保持。初次 Clippy 的两处 `redundant_guards` 已修复并重跑最终 Clippy 与 17 个目标。未跑聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments，真实断电、满盘及跨格式迁移未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。本块不代表用户第一阶段完成。

### 2026-11-17 — WITH UPDATE 的非递归 CTE 只读来源

- Added/Changed：对照固定 MO `tree/update.go::Update.With`、`build_update.go::selectUpdateTables` 和 `query_builder.go::preprocessCte/bindNoRecursiveCte/buildTable`，在 MO dialect 中接通 WITH UPDATE 与 UPDATE FROM 的共同解析入口，将非递归 SELECT CTE 按声明顺序降为现有派生来源。支持目标树/FROM CTE、链式声明列别名、SQL PREPARE 和逐来源 SELECT 权限；SET 左列仍只绑定真实目标，实际目标权限、重复命中去重、类型转换和事务回滚复用既有写层。所有 CTE 声明先做支持形状校验，新鲜展开的查询不在外层更宽作用域中重复展开。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0131](docs/adr/0131-with-update-cte-sources.md)。
- Validation：同一 SHA256 `f9b13a1e…`（size 27992194，mtime `2026-11-17 17:41:41 +0800`）串行回放四份未改官方原文件，`dml/update/update_pg_style_from.sql` **80 成功/17 失败/0 官方忽略/0 异常/0 未执行**，`dml/update/update.test` **154/14/17/0/0**，`dml/insert/on_duplicate_key_edge.sql` **66/0/0/0/0** 与 `prepare/prepare_transaction.sql` **101/0/0/0/0** 严格完整通过。两份 UPDATE 分别只新增对应 CTE 及后续 SELECT 成功 2、旧成功丢失 0；两份守护 success/error 与第 61 块逐字一致。`multi_table_update.rs` **9/9**，最终 14 个 Rust 集中目标 **84 通过/0 失败/2 个既有 reader 条件忽略**；18 项脚本单测、make build、版本、扩大全目标 Clippy（495.25 秒，仅四项既有允许）、fmt/gofmt、inventory 和 diff check 通过，inventory 为 425 个代码文件、121161 行；36 个证据产物纳入[机器审计](compatibility/results/2026-11-17-with-update-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-17-with-update-的非递归-cte-只读来源)。
- Limitations：`selected_official_files_accepted=false`；主文件保留生成列及外键 DDL/级联 17 条，UPDATE 保留 ORDER BY/LIMIT、算术 DEFAULT、自增更新和 SELECT FOR UPDATE 共 14 条。只接受 WITH UPDATE 的非递归 CTE 只读来源；通用 WITH SELECT、递归 CTE、INSERT/DELETE CTE、CTE 写入、未使用声明目录预绑定和普通单表 UPDATE 标量子查询未接受。内部 SELECT/JOIN 继续受 4 MiB 物化预算约束，多目标写集为 16 MiB，没有 spill、完整预编译 wire、完整事务锁或分布式能力。未跑聚合 make check、1009、workspace 全量测试或全量 Go race/vet，真实断电、满盘及跨格式迁移未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-17 — PostgreSQL 风格 UPDATE FROM 的只读来源与 JOIN 结合性

- Added/Changed：对照固定 MO `tree/update.go`、`build_update.go::selectUpdateTables`、`build_constraint_util.go::getUpdateTableInfo` 和 `bind_update.go::bindUpdate`，在现有 sqlparser 0.53 UPDATE 入口读取 FROM，将目标与完整 FROM 树组成内部 SELECT/JOIN。逗号保持低于右侧显式 JOIN 的优先级，右侧 JOIN 树作为 NestedJoin 保留；SET 左列只绑定 UPDATE 目标，FROM 持久、派生和视图来源保持只读并逐来源检查 SELECT 权限。支持多来源、LEFT JOIN、自连接、重复命中首个物化行、SQL PREPARE 和视图来源的 DEFINER/INVOKER 链；普通 SELECT JOIN 视图继续拒绝。重复目标仍按真实 redb 行键只写一次，DEFAULT、类型转换、主键/唯一索引、ON UPDATE 和事务回滚复用第 60 块写层。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0130](docs/adr/0130-update-from-read-only-sources.md)。
- Validation：同一 SHA256 `36db66d4…`（size 27926258，mtime `2026-11-17 01:56:07 +0800`）串行回放四份未改官方原文件，`dml/update/update_pg_style_from.sql` **78 成功/19 失败/0 官方忽略/0 异常/0 未执行**，`dml/update/update.test` **152/16/17/0/0**，`dml/insert/on_duplicate_key_edge.sql` **66/0/0/0/0** 严格完整通过，`prepare/prepare_transaction.sql` **101/0/0/0/0** 严格完整通过。主文件没有同 HEAD 前置回放，不声称新增通过数；三份守护相对第 60 块 success/error 均逐字一致，新增、丢失成功均为 0。最终 14 个 Rust 集中目标 **83 通过/0 失败/2 个既有 reader 条件忽略**；make build、版本、扩大全目标 Clippy、fmt/gofmt、inventory 和 diff check 通过，inventory 为 425 个代码文件、120812 行；36 个证据产物纳入[机器审计](compatibility/results/2026-11-17-update-from-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-17-postgresql-风格-update-from-的只读来源与-join-结合性)。
- Limitations：`selected_official_files_accepted=false`；主文件 19 条失败为 CTE UPDATE 及后续 SELECT 2、`gen_t` 生成列 DDL/级联 6、`fk_child` 生成列及外键 DDL/级联 6、`dup_t` 外键约束 DDL/级联 5，UPDATE 守护保留第 60 块的 16 条已分类失败。CTE/WITH UPDATE、生成列、外键、FROM 后 ORDER BY/LIMIT 执行、临时关系或视图目标、通用大规模 UPDATE 未接受。加入 `relation_binding` 的 15 目标命令在其既有排序断言处 exit 101，实际 `[-20,-10]`、期望 `[-10,-20]`，该目标未计入通过组。聚合 `make check`、workspace 全量测试和 Go race/vet 未运行；扩大 Clippy 仅允许四项既有诊断后通过。内部 SELECT/JOIN 继续受 4 MiB 物化预算约束，多目标写集为 16 MiB，没有 spill、完整预编译 wire、完整事务锁或分布式能力。未跑 1009，默认 8 MiB 栈绕过仍是风险；真实断电、满盘及跨格式迁移未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-17 — 多目标 UPDATE 的隐藏行键与 SELECT/JOIN 物化计划

- Added/Changed：对照固定 MO `build_update.go::buildTableUpdate/selectUpdateTables`、`bind_update.go::bindUpdate` 和 `pkg/sql/colexec/multi_update`，将逗号目标及 JOIN UPDATE 绑定为共享内部 SELECT。每个实际写入目标投影全部旧列、真实 redb 行键和赋值表达式，派生及其他只读来源留在 JOIN 输入；逗号目标规范化为左结合 CROSS JOIN。支持跨表原始行表达式、DEFAULT、主键替换、无主键重复行、重复命中去重、逐表 UPDATE/SELECT 权限、SQL PREPARE 和 ON UPDATE。隐藏键不进入 wildcard、NATURAL/USING、普通用户列、outer scope 或客户端元数据；所有目标先完成类型、主键、约束及索引预校验，再统一修改行和索引。物化目标及输入由写层持有并使用装箱枚举，保持内核模块无环。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。详见 [ADR 0129](docs/adr/0129-multi-target-update-projection.md)。
- Validation：同一 SHA256 `84afd17b…`（size 27925154，mtime `2026-11-17 00:45:13 +0800`）串行回放四份未改官方原文件，`dml/update/update.test` **152 成功/16 失败/17 官方忽略/0 异常/0 未执行**，`dml/insert/on_duplicate_key.sql` **130/9/8/0/0**，`dml/insert/on_duplicate_key_edge.sql` **66/0/0/0/0** 严格完整通过，`prepare/prepare_transaction.sql` **101/0/0/0/0** 严格完整通过。UPDATE 相对第 59 块新增成功 10、旧成功丢失 0；其余三份 success/error 与上一候选逐字一致。最终 11 个 Rust 集中目标 **67 通过/0 失败/1 个既有条件忽略**，修复后 `multi_table_update` 单独 **5/5** 复验通过且与前者不相加。make build、版本、扩大全目标 Clippy、fmt/gofmt、inventory 和 diff check 通过，inventory 为 425 个代码文件、120496 行；36 个证据产物纳入[机器审计](compatibility/results/2026-11-17-multi-target-update-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-17-多目标-update-的隐藏行键与-selectjoin-物化计划)。
- Limitations：`selected_official_files_accepted=false`；UPDATE 剩余失败为 CTE UPDATE 及级联 2、ORDER BY/LIMIT 2、算术默认值及级联 9、自增列更新 2、SELECT FOR UPDATE 1，ODKU 主文件保留分区 8 条和 SLEEP 1 条。本块不扩展 CTE UPDATE、UPDATE FROM、多目标 LIMIT、自增列更新、临时关系或视图写入及同表多 alias 写入。内部 SELECT/JOIN 继续受 4 MiB 物化预算约束，多目标写集为 16 MiB，没有 spill、完整流式 UPDATE、分布式事务/锁或完整预编译 wire 验收。完整 `make check` 在既有 `relation_catalog.rs:1062 unnecessary_map_or`、`sql.rs:1208 collapsible_if`、`string_functions.rs:113 items_after_test_module` 处 exit 2，后续 workspace/Go 全量步骤未执行；扩大 Clippy 仅允许四项既有诊断后通过。未跑 1009，默认 8 MiB 栈绕过仍是风险；真实断电、满盘及跨格式迁移未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-16 — DATETIME／TIMESTAMP 动态默认值与 ON UPDATE 共同时间列

- Added/Changed：对照固定 MO `build_util.go::buildOnUpdate`、`build_update.go`、`bind_update.go`、`bind_insert.go` 和目录投影，支持 DATETIME/TIMESTAMP 的 `DEFAULT CURRENT_TIMESTAMP`、`ON UPDATE CURRENT_TIMESTAMP` 及 0–6 可选精度。普通 UPDATE 与 ODKU 共用 `updated_row`：显式赋值读取原始行并抑制该列自动更新，未显式赋值列与动态默认值复用同一语句时钟；无精度表达式保留微秒后由目标列统一舍入。覆盖 SQL/二进制 PREPARE、ALTER ADD、SHOW CREATE/COLUMNS、information_schema 和重启。新元数据及 DATETIME 动态默认值要求格式 v68，旧无精度 TIMESTAMP 默认值形状不变，v67 reader 明确拒读。无新增依赖、ABI、wire 或 spill，ABI 14、feature bits 31。详见 [ADR 0128](docs/adr/0128-automatic-timestamp-columns.md)。
- Validation：同一 SHA256 `7ec282af…` 串行回放十份未改官方原文件，依次为 `update.test` **142 成功/26 失败/17 官方忽略/0 异常/0 未执行**、`on_duplicate_key.sql` **130/9/8/0/0**、`on_duplicate_key_edge.sql` **66/0/0/0/0**、`insert_duplicate.sql` **426/144/0/0/0**、`prepare_transaction.sql` **101/0/0/0/0**、`show.test` **130/59/0/0/0**、`datetime.test` **123/25/0/0/0**、DATETIME 精度 **89/1/0/0/0**、`timestamp.test` **101/25/0/0/0**、TIMESTAMP 精度 **61/0/0/0/0**。edge、事务 PREPARE、TIMESTAMP 精度三份严格完整通过，success/error 与上一候选逐字一致；其余七份失败，忽略不计为通过。ODKU 主文件和 duplicate 分别新增成功 5、15，旧成功丢失均为 0。相关 Rust 六目标 20 通过/4 个旧 reader 条件忽略，另有时钟过滤 1、真实 v67 reader 1、ownership 故障/强杀父测试 1；三个真实 Go/MySQL race 测试通过。make build、版本、扩大全目标 Clippy、fmt、inventory 和 diff check 通过，inventory 为 423 个代码文件、119300 行；90 个证据产物纳入[机器审计](compatibility/results/2026-11-16-on-update-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-16-datetimetimestamp-动态默认值与-on-update-共同时间列)。
- Limitations：`selected_official_files_accepted=false`；UPDATE 首差仍为多表 UPDATE，ODKU 主文件保留分区 8 条及 SLEEP 1 条，duplicate 保留动态 prepared、分区、外键等 144 条，SHOW 的 ON UPDATE 宽表仍被 UUID 阻断，DATETIME 精度保留 STR_TO_DATE 显示及元数据差。只接受 CURRENT_TIMESTAMP 有界子范围，`generic_on_update_expression_support=false`，完整 ALTER、预编译 wire、事务锁及真实持久恢复未接受。完整 `make check` 在三项既有 Clippy 诊断处 exit 2，后续 workspace/Go 全量步骤未执行；扩大 Clippy 仅允许四项既有诊断后通过。未跑 1009，默认 8 MiB 栈绕过仍是风险；真实断电、满盘及跨格式迁移未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-16 — INSERT 冲突更新的顺序暂存与唯一键共同语义

- Added/Changed：对照固定 MO `build_constraint_util.go`、`build_insert.go`、`on_duplicate_key.go::resetInsertBatchForOnduplicateKey` 与 `multi_update`，在既有 redb 写事务内实现 `INSERT ... ON DUPLICATE KEY UPDATE` 顺序冲突状态机。普通列读取冲突旧行，`VALUES(column)` 读取当前候选行；持久行和本语句新行共享暂存状态，多行可连续命中同一行，不同旧行唯一冲突保持 1062。覆盖显式/隐式主键、普通及复合唯一索引、NULL、INSERT SET/SELECT、SQL/二进制 PREPARE、回滚和语句原子性；主键或唯一键目标列在绑定期拒绝。受影响行数按 MO 每个新插入或冲突替换行计 1，包括 no-op。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。详见 [ADR 0127](docs/adr/0127-insert-on-duplicate-key-update.md)。
- Validation：同一 SHA256 `a78fcb69…` 串行回放五份未改官方原文件，`dml/insert/on_duplicate_key.sql` **125 成功/14 失败/8 官方忽略/0 异常/0 未执行**，`on_duplicate_key_edge.sql` **66/0/0/0/0** 严格完整通过，`insert_duplicate.sql` **411/159/0/0/0**，`prepare/prepare.test` **305/77/0/126/0**，`prepare/prepare_transaction.sql` **101/0/0/0/0** 严格完整通过。五份均 `metadata_compared=true`，0 未执行、解析及基础设施诊断，结果不加总。三份 INSERT 文件相对 2026-11-12 历史证据新增成功 95、50、241，旧成功丢失均为 0，该差分跨多个交付块；事务 PREPARE success/error 与第 57 块逐字一致。五个 Rust 目标 **29 通过/0 失败/0 忽略**，两个真实 Go 协议测试通过，使用既有 8 MiB 栈。make build、版本、扩大全目标 Clippy、fmt、inventory 和 diff check 通过，inventory 为 421 个代码文件、118699 行；45 个证据产物纳入[机器审计](compatibility/results/2026-11-16-on-duplicate-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-16-insert-冲突更新的顺序暂存与唯一键共同语义)。
- Limitations：`selected_official_files_accepted=false`；主文件保留分区、`ON UPDATE CURRENT_TIMESTAMP` 与 SLEEP 失败，`insert_duplicate.sql` 的 159 条失败已分为动态 SQL 变量/prepared 级联 115、分区 18、默认值 9、外键 8、users/ON UPDATE/SLEEP 7、EXPLAIN 1、TINYINT 范围诊断 1。`prepare.test` 的大插入仍有 6000 ms 客户端异常、29 条单写者级联及 125 条无有效连接异常；两份严格通过不代表完整冲突语法、预编译协议或 wire 元数据验收。完整 `make check` 在三项既有 Clippy 诊断处 exit 2，后续 workspace/Go 全量步骤未执行；扩大 Clippy 仅允许四项既有诊断后通过。开发期 `replace_dependencies` 保留既有文本除法断言差异，未纳入最终通过组。未跑 1009，默认 8 MiB 栈绕过仍是风险；真实断电、满盘及完整持久恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-16 — RC 自动提交与服务内部写的统一有界等待

- Added/Changed：对照固定 MO `pkg/frontend/mysql_cmd_executor.go::executeStmtWithWorkspace` 的自动提交语句事务，以及 `pkg/sql/colexec/lockop/lock_op.go::doLock/lockWithRetry` 和 `pkg/lockservice/waiter_queue.go` 的悲观写等待，将 RC 自动提交 SQL、显式事务首次写升级和服务内部账号/权限目录写集中到 `write_with_policy`。自动提交使用真实会话隔离、取消及 `lock_wait_timeout`；内部写使用服务默认隔离和默认超时；SI 保持立即 1205。复用既有 `Mutex + Condvar` 与 redb 4.5.0 唯一写事务，无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。
- Validation：同一 SHA256 `17f032e1…` 串行回放七份未改官方原文件，RC `pessimistic_transaction/autocommit_isolation.sql` **201 成功/7 失败/13 官方忽略/0 异常/0 未执行**、`autocommit_isolation_1.sql` **230/11/0/0/0**，两份失败；RC `flush.test` **35/0/0/0/0**、`ww_conflict.sql` **59/0/0/0/0**，SI `optimistic/autocommit.test` **50/0/0/0/0**、`optimistic/flush.test` **35/0/0/0/0**、`prepare/prepare_transaction.sql` **101/0/0/0/0**，五份严格完整通过。七份均 `metadata_compared=true`，0 未报告、解析及基础设施诊断，结果不加总。四份第 56 块守护 success/error 逐字一致；三份主文件相对 2026-11-12 历史证据分别新增成功 29、27、2，旧成功丢失均为 0，该差分跨多个已交付机制，不全归因于本块。三个 Rust 目标 **15 通过/0 失败/0 忽略**，使用既有 8 MiB 栈。make build、版本、扩大全目标 Clippy、fmt、inventory 和 diff check 通过，inventory 为 419 个代码文件、117871 行；63 个证据产物纳入[机器审计](compatibility/results/2026-11-16-autocommit-writer-wait-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-16-rc-自动提交与服务内部写的统一有界等待)。
- Limitations：`selected_official_files_accepted=false`；两份 RC 自动提交文件仍有不同主键写被全局许可等待、6000 ms 客户端取消及后续结果/元数据差。`autocommit_and_internal_writer_wait_subscope_accepted=true` 仅限本块有界机制；`multi_writer_support=false`、`full_read_committed_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_deadlock_detection_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。完整 `make check` 在三项既有 Clippy 诊断处 exit 2，后续 workspace/Go 全量步骤未执行；扩大 Clippy 仅允许四项既有诊断后通过。开发期 `account_directory` 另有 4 通过、1 个旧 v1 格式断言失败（实际 v67）、1 条件忽略，未纳入最终通过组。未跑 1009，默认 8 MiB 栈绕过仍是风险；真实断电、满盘及完整持久恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-16 — 读已提交语句快照与单写者等待

- Added/Changed：对照固定 MO `pkg/vm/engine/disttae/types.go::IncrStatementID/handleRCSnapshot` 与 `pkg/sql/colexec/lockop/lock_op.go::performLock`，显式 RC 在每条命令刷新未升级的 redb 快照，首次持久写通过 `Mutex + Condvar` 等待活跃写者，按 10 ms 上限轮询取消/停止，取得写事务后按最新已提交 Schema 和行重新绑定。`lock_wait_timeout` 使用 MO 的 1–31536000 秒范围及默认值；SI 保留稳定快照、立即 1205 和写纪元 20619。`SET [GLOBAL|SESSION] TRANSACTION` 按 `pkg/frontend/self_handle.go` 只校验语法且不改变状态，真实隔离由 `--transaction-isolation` 或事务外 `transaction_isolation/tx_isolation` 会话变量控制。现有 `engine_open` JSON 增加可选配置，C ABI 不变；无新增依赖、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。
- Validation：同一 SHA256 `b146818e…` 串行回放五份未改官方原文件，RC `pessimistic_transaction/flush.test` **35 成功/0 失败/0 官方忽略/0 异常/0 未执行**、`pessimistic_transaction/ww_conflict.sql` **59/0/0/0/0**、`set/set_transaction.sql` **4/0/0/0/0**，SI `optimistic/flush.test` **35/0/0/0/0**、`prepare/prepare_transaction.sql` **101/0/0/0/0**，五份均严格完整通过且 `metadata_compared=true`，0 超时、未报告、解析及基础设施诊断，结果不加总。相对第 55 块，悲观 FLUSH 新增成功 1、SET TRANSACTION 新增成功 4，均丢失成功 0；SI 两份 success/error 逐字一致。八个 Rust 目标 **43 通过/0 失败/2 个既有条件忽略**，真实 Go/MySQL race 守护 **3 通过**，Go 配置/取消 **2 通过**，使用既有 8 MiB 栈。make build、版本、workspace check、18 项 Python 单测、扩大全目标 Clippy、Rust/Go fmt、inventory 和 diff check 通过，inventory 为 419 个代码文件、117734 行；45 个证据产物纳入[机器审计](compatibility/results/2026-11-16-transaction-isolation-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-16-读已提交语句快照与单写者等待)。
- Limitations：只接受显式 RC 语句刷新、单写者等待、最新 Schema 重绑和 SET TRANSACTION 前端空操作子范围；自动提交及内部权限写仍立即冲突。`selected_official_files_accepted=true` 仅限五份文件；`multi_writer_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_deadlock_detection_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。当前没有行/表/范围锁、锁 owner 图、持久事务 ID、多写者语句合并或分布式事务。完整 `make check` 在三项既有 Clippy 诊断处 exit 2，后续 workspace/Go 全量步骤未执行；扩大 Clippy 仅允许四项既有诊断后通过。未跑 1009，默认 8 MiB 栈绕过仍是风险；真实断电、满盘及完整持久恢复未验证。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-16 — 只读事务稳定快照与首次持久写升级

- Added/Changed：对照固定 MO `pkg/txn/client/client.go::doCreateTxn/determineTxnSnapshot`、`operator.go::SnapshotTS`、`lock_op.go::performLock` 与 `ErrTxnWWConflict=20619`，将 `BEGIN` 即持有唯一写许可改为稳定 redb 只读快照，首次真实持久写才升级。`BEGIN` 先读进程内写纪元再建快照；活跃写者保持 1205，取得许可后发现并发收尾返回 20619，原快照仍可读取或回滚。目录和行共享快照，Snapshot 下每条命令以最新提交快照检查 tenant/user/role 撤销；PREPARE 和会话私有临时表写不升级主库事务。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。
- Validation：同一 SHA256 `3fa512a1…` 串行回放四份未改官方原文件，`optimistic/flush.test` **35 成功/0 失败/0 官方忽略/0 异常/0 未执行**、`prepare/prepare_transaction.sql` **101/0/0/0/0**，两份严格完整通过；`pessimistic_transaction/flush.test` **34/1/0/0/0**，`set/set_transaction.sql` **0/4/0/0/0**，两份失败。四份均 `metadata_compared=true`，0 超时、未报告、解析及基础设施诊断，结果不加总。两份 FLUSH 相对第 50 块记录均只新增另一会话 INSERT 成功，丢失成功 0；pessimistic 仍缺后来提交的 100，并有 `a[12,0,0]` 与 `a[4,32,0]` 元数据差。七个 Rust 目标 **38 通过/0 失败/2 个既有条件忽略**，真实 Go/MySQL race 守护 **3 通过**，使用既有 8 MiB 栈。make build、版本、扩大全目标 Clippy、fmt、inventory 和 diff check 通过，inventory 为 418 个代码文件、117196 行；36 个证据产物纳入[机器审计](compatibility/results/2026-11-16-transaction-snapshot-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-16-只读事务稳定快照与首次持久写升级)。
- Limitations：只接受稳定只读快照、首次写升级、写纪元冲突和最新身份撤销子范围；`selected_official_files_accepted=false`、`set_transaction_syntax_support=false`、`multi_writer_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。完整 RC、锁等待、死锁处理、多写者、分布式事务及 SET TRANSACTION 语法保持缺口，真实断电和满盘未验证。完整 `make check` 曾在三项既有 Clippy 诊断及本块 `large_enum_variant` 处 exit 2；本块诊断已装箱修复并经扩大 Clippy 复验，聚合命令未通过，后续 workspace/Go 全量步骤未执行。`tenant_namespaces` 两项未改断言仍与实际 `mysql` 目录和 v67 格式不符，未做 HEAD 基线复跑，不计通过。未跑 1009，默认 8 MiB 栈绕过仍是风险；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-16 — 有序多操作 ALTER 的统一 Schema／行键／索引／视图重塑

- Added/Changed：对照固定 MO `pkg/sql/plan/build_alter_table.go::buildAlterTableCopy` 及 ADD/RENAME COLUMN、ADD PRIMARY 计划绑定，将 `ADD/DROP/RENAME COLUMN` 与 `ADD/DROP PRIMARY KEY` 合并为一个有序 `Alter` 命令。所有操作先顺序改写内存中的最终 Schema 和必要旧行，再统一计算默认值、自增槽位、行键、序列化行、二级索引与多层通配视图变化；语义校验和最终主键 NULL/重复检查先于 redb 写入。纯 RENAME 不扫描行，纯 ADD/RENAME 保留索引项，DROP/PRIMARY 复用两阶段索引重塑。显式事务后半段校验失败不会保留前半段修改。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。
- Validation：同一 SHA256 `23871f24…` 串行回放四份未改官方原文件，`ddl/alter_table_AddDrop_column.sql` **312 成功/154 失败/6 官方忽略/0 异常/0 未执行**，`ddl/alter_table_add_drop_primary_key.sql` **239/26/0/0/0**，`ddl/alter_table_rename_column.sql` **184/85/0/0/0**，三份仍失败；`ddl/index_metadata.sql` **89/0/0/0/0** 严格完整通过。四份均 `metadata_compared=true`，0 超时、未报告、解析及基础设施诊断，结果不加总。Add/Drop Column 新增成功 4、丢失成功 0；Primary 与 Rename 成功日志逐字不变，Index 成功及空错误日志逐字不变。库 ALTER 故障矩阵 **4 通过/107 过滤**；九个集成目标 **44 通过/0 失败/4 个条件忽略**，COMMENT **3 通过/1 忽略**，视图撤权精确守护 **1 通过**，分组不相加，使用既有 8 MiB 栈。make build、版本、扩大全目标 Clippy、fmt、inventory 和 diff check 通过，inventory 为 417 个代码文件、116920 行；36 个证据产物纳入[机器审计](compatibility/results/2026-11-16-alter-multi-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-16-有序多操作-alter-的统一-schema行键索引视图重塑)。
- Limitations：只接受上述五种操作的有界有序组合；`selected_official_files_accepted=false`、`multi_operation_alter_support=false`、`full_alter_support=false`。三份 ALTER 文件未整份通过，MODIFY/CHANGE、RENAME TABLE、多操作索引、外键、分区、自增类型转换、大语句及完整 wire/持久恢复仍未接受。最终 `make check` 在既有 `relation_catalog.rs:1056 unnecessary_map_or`、`sql.rs:1093 collapsible_if`、`string_functions.rs:113 items_after_test_module` 处 exit 2，后续 workspace/Go 全量步骤未执行。既有 relation binding 排序、文本除法和字符串默认值三项断言差异未扩围修改，不计通过；未跑 1009，默认 8 MiB 栈绕过仍是风险。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-16 — 系统关系统一 Schema、公开目录投影与 SHOW COLUMNS

- Added/Changed：对照固定 MO `pkg/util/sysview/{predefined.go,sysview.go}`、`pkg/frontend/{predefined.go,authenticate.go,system_initialize.go}` 与 `pkg/catalog/{types.go,tuplesGen.go}`，新增 `system_relations.rs` 集中注册 41 个 `mo_catalog` 目录名、24 个 `information_schema` 关系及 6 个 mysql 表。静态 DDL 经 sqlparser 与现有 Schema binder 构造字段、约束、索引和默认值；动态用户、角色、数据库、关系、列和索引继续从事务 View 的真实目录投影。同一元数据 owner 驱动 `SELECT *`、`information_schema.tables/columns/statistics`、`SHOW TABLES/COLUMNS/INDEX`，保留 mysql 显示列名大小写、普通租户 mo_catalog 可见范围及逐来源鉴权。外键目录只提供 Schema 和真实空来源，`processlist` 等缺本地运行时来源的关系保留 1235；PREPARE 只绑定 Schema，系统视图可进入既有 JOIN。41 项目录清单不表示 41 个行源均已实现。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。
- Validation：同一 SHA256 `e5a7a499…` 串行回放四份未改官方原文件，`metadata/information_schema.sql` **2 成功/0 失败/0 官方忽略/0 异常/0 未执行**，另有 1 条 tester 删除内置库的清理基础设施诊断，runner 状态 blocked；`database/system_table.sql` **40/0/1/0/0** 含官方忽略通过；`zz_accesscontrol/inner_object.sql` **136/28/16/0/0** 失败；`ddl/index_metadata.sql` **89/0/0/0/0** 严格完整通过。四份均 0 超时、未报告及结果解析诊断，结果不加总。相对各自上一候选分别新增成功 2、28、5、0，均丢失成功 0；最终 lint 修正后重建哈希不变，final2 回放 success/error 日志逐字一致。库注册表测试 1 通过、110 过滤；8 个集成目标合计 **36 通过/0 失败/2 个既有条件忽略**，两组不相加，使用既有 8 MiB 栈。make build、版本、扩大全目标 Clippy、fmt、inventory 和 diff check 通过，inventory 为 416 个代码文件、116840 行；36 个 final2 证据产物纳入[机器审计](compatibility/results/2026-11-16-system-relations-final-audit-macos-arm64.json)。[逐文件结果](docs/mo-regression.md#2026-11-16-系统关系统一-schema公开目录投影与-show-columns)。
- Limitations：`selected_official_files_accepted=false`；只有 index metadata 严格完整通过，system table 含官方忽略通过，information schema 保留清理诊断，inner object 仍有 28 个失败。`full_information_schema_support=false`、`full_mo_catalog_support=false`、`full_mysql_system_catalog_support=false`；外键约束与真实行、完整 mysql 行源、运行时 processlist 及其他无来源关系未接受。首次完整门禁发现的本块 `relation_catalog.rs:416 collapsible_if` 已合并并复验；最终 `make check` 在既有 `relation_catalog.rs:1056 unnecessary_map_or`、`sql.rs:1089 collapsible_if`、`string_functions.rs:113 items_after_test_module` 处 exit 2，后续 workspace/Go 全量步骤未执行。一次复跑因沿用已有证据目录在 SQL 前退出，改用 final2 目录完成；未跑 1009，默认 8 MiB 栈绕过仍是风险。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-16 — 标量数学共同重载与精确 DECIMAL 取整

- Added/Fixed：对照固定 MO 数学函数重载、`generalMathMulti` 常量刻度、整数/浮点/DECIMAL 算法及 Go ParseFloat/FormatFloat，在 `scalar_math.rs`、`decimal.rs` 统一三角/反三角、COT、ATAN2、SINH/EXP、对数、DEGREES/RADIANS/PI/SIGN/POWER、SQRT 与 ROUND/CEIL/CEILING/FLOOR/TRUNCATE。定义域 NULL、EXP/SINH 溢出、LOG 双参数、动态/NULL 刻度拒绝和结果 scale 规则共用绑定/执行入口；CEIL/FLOOR 调用归一为普通 Function AST，支持负数、NULL、参数和列刻度。精确 DECIMAL 使用 BigDecimal 四种取整模式及 64/128/256 位检查，文本 CEIL/FLOOR 支持十六进制浮点和合法分隔符；UINT→FLOAT/FLOAT32 写入复用受检 CAST，标量 SQRT 与向量路径分离。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。
- Validation：同一 SHA256 `406e06eb…` 串行回放 19 份 `func_math_*` 与两份 DECIMAL 未改官方原文件，**17 份严格完整通过**，ABS **40/0/2**、ROUND **101/0/64** 含官方忽略通过，FLOOR **81 成功/14 失败/0 官方忽略/0 异常/0 未执行**、DECIMAL **518/64/8/0/0** 失败；21 份均 0 未报告、解析及基础设施诊断，结果不加总。相对 c1 新增成功 13、丢失成功 0。库窄测分组 1/1 与 3/3，12 个集成目标 **56 通过/0 失败/3 个旧 reader 条件忽略**，使用既有 8 MiB 栈。make build、版本、扩大全目标 Clippy（仅允许既有四类告警）、fmt、inventory、diff check 通过，inventory 为 414 个代码文件、115493 行；189 个证据产物纳入审计。[逐文件结果与审计](docs/mo-regression.md#2026-11-16-标量数学共同重载与精确-decimal-取整)。
- Limitations：`selected_official_files_accepted=false`，FLOOR 保留独立缺列默认值和 DECIMAL→DATE 缺口，DECIMAL 保留普通裸字面量、UINT/hex、UNSIGNED、CAST/聚合/EXPLAIN 等缺口；`full_expression_evaluation_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。首次完整 `make check` 发现本块 `manual_is_multiple_of` 后已修复、重建并重新回放全部 21 份；最终 `make check` 仅在既有 `relation_catalog.rs:867 unnecessary_map_or`、`sql.rs:1089 collapsible_if`、`string_functions.rs:113 items_after_test_module` 处 exit 2，后续 workspace/Go 全量步骤未执行。未跑 1009，默认 8 MiB 栈绕过仍是风险；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-16 — FULLTEXT default/ngram 分词、MATCH 评分与事务行集

- Added：对照固定 MO `pkg/fulltext/`、`SimpleTokenizer` 和 FULLTEXT DDL/计划绑定，在 `fulltext.rs` 统一 default/ngram 分词、自然语言与布尔 MATCH、TF-IDF/BM25 及语句级统计缓存。ASCII 小写 Latin token、23 字节上限、非 Latin 三 rune 重叠及短后缀、UTF-8 byte position、多列换行语料和 NULL 行跳过保持源码语义；布尔 `+ - < > ~`、尾部 `*`、短语与括号组复用同一评分状态。过滤保留零分匹配，直接投影采用 INNER JOIN 行集并无显式 ORDER BY 时按分数降序。FULLTEXT 目录要求真实 primary key、无序唯一列组合及 char/varchar/text，普通二级索引 entry/backfill/DML 跳过 FULLTEXT；当前事务 View 覆盖 DML、ROLLBACK 和重开后的行集。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。
- Validation：同一 SHA256 `6ddc7bb0…` 串行回放六份未改官方原文件，`fulltext/fulltext.sql` **159 成功/51 失败/0 官方忽略/1 异常/0 未执行**，`fulltext1.sql` **47/18/0/0/0**，`fulltext2.sql` **172/49/3/0/0**，`fulltext_bm25.sql` **121/73/0/1/0** 另有 1 条清理基础设施诊断，`pessimistic_transaction/fulltext.sql` **7/2/0/0/0**，`ddl/index_metadata.sql` **89/0/0/0/0** 严格完整通过；结果不加总。index metadata 相对第 41 块同输入基线新增第 594、601、602 行对应三条成功，丢失成功 0，最终 error.txt 为空。最终库窄测 **2/2**，集成与相邻守护 **37 通过/0 失败/1 个 v66 reader 条件忽略**，两组不相加。make build、版本、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 414 个代码文件、114806 行；回放后哈希不变，54 个证据产物纳入审计。[逐文件结果与审计](docs/mo-regression.md#2026-11-16-fulltext-defaultngram-分词match-评分与事务行集)。
- Limitations：仅接受 default/ngram、自然语言/布尔 MATCH、TF-IDF/BM25、投影/过滤/聚合和当前事务行集求值子范围；`selected_official_files_accepted=false`，只有 index metadata 严格完整通过。JSON/gojieba、持久或异步 posting、完整 LOAD DATA/EXPLAIN、JOIN/派生/视图及 query expansion 未接受；`full_fulltext_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。主文件和 BM25 各有 1 条大插入客户端异常，BM25 后续保留单写者级联；语句首次 MATCH 会扫描并分词当前行集，大表性能与资源未验收。`make check` 最终仅在三处既有全目标 Clippy 告警处 exit 2，后续 workspace/Go 全量步骤未执行；未跑 1009，默认 8 MiB 栈绕过仍是风险。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-16 — 单机 mo_ctl 持久化控制屏障

- Added：对照固定 MO `cmd_flush.go::handleFlush`、`cmd_checkpoint.go`、`cmd_gckp.go` 和 TN checkpoint/flush handler，扩展 `sync_commit.rs` 共同 owner，支持系统启动用户的 DN FLUSH、CHECKPOINT、GLOBALCHECKPOINT。FLUSH 按十进制表 ID 或 `db.table[.account]` 在调用者事务 View 解析真实关系，再与两种 CHECKPOINT 一样验证 fresh committed redb read snapshot；所有写事务本已为 `Durability::Immediate`，不伪造 TN/S3 队列，不隐式提交/回滚或暴露未提交数据。补齐 MO 形状 pretty JSON、自动列名、Go 兼容的表/账号 ID 与 duration 参数校验及 PREPARE metadata/空 rows，SYNCCOMMIT 保持原行为。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。
- Validation：同一 SHA256 `21abb907…` 串行回放六份未改官方原文件，`optimistic/flush.test` **34 成功/1 失败/0 官方忽略/0 异常/0 未执行**，`pessimistic_transaction/flush.test` **33/2/0/0/0**，`subquery/subquery-with-in.sql` **714/0/21/0/0**（含官方忽略通过），`dml/checkpoint/checkpoint.test` **26/6/2/0/0**，`dml/replace/replace.test` **104/80/0/0/0**，`array/array.sql` **182/18/0/0/0**；均 0 基础设施及解析诊断，结果不加总。IN 相对上一交付只新增第 1186 行 FLUSH，旧成功全部保留。Rust 库守护 2/2、控制集成 2 通过/1 个专用 helper 忽略，覆盖跨账号、事务、PREPARE 和 SIGKILL 重开；真实 Go wire 1/1。make build、版本、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 412 个代码文件、112899 行；54 个官方证据产物纳入审计。[逐文件结果与审计](docs/mo-regression.md#2026-11-16-单机-mo_ctl-flush--checkpoint--globalcheckpoint-持久化控制屏障)。
- Limitations：仅接受单机 committed storage barrier 子范围；`selected_official_files_accepted=false`，IN 文件不是严格完整通过，其余五份仍失败。专用 FLUSH 文件保留单 writer 并发事务失败，CHECKPOINT 保留 snapshot/DiskCleaner，REPLACE 与数组保留其他能力缺口；`full_mo_ctl_support=false`、`full_checkpoint_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。真实断电、满盘及跨格式恢复未测。`make check` 在未改代码的三处既有全目标 Clippy 告警处 exit 2，后续 workspace/Go 全量步骤未执行；未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — TIMESTAMPADD / DATE_ADD / DATE_SUB / TIMESTAMPDIFF 共同时间间隔

- Added/Fixed：对照固定 MO `types/interval.go::parseInts/NormalizeInterval`、`types/datetime.go::AddInterval/TimestampDiff` 和时间函数重载，在 `temporal_interval.rs` 统一 9 种简单单位与 10 种复合单位的绑定、文本数字段归一化、浮点微秒舍入、日历加减及差值。月/年按目标月末 clamp，TIMESTAMPDIFF 以 `second-first` 计算并向零截断；接入 ADDDATE/SUBDATE、隐式 `± INTERVAL`、DATEDIFF/TIMEDIFF、同类型 DATE/DATETIME 减法、NOW/CURRENT_TIMESTAMP 语句时钟及 TIMESTAMP→DATETIME session zone CAST。`sql.rs` 为 sqlparser 0.53 增加 MO 复合 INTERVAL qualifier 前缀适配；表达式形反引号列名按 MO `QUOTE_ID` 文法进入现有 DDL/ALTER owner。TIMESTAMP 日历计算经 session zone，DATE 的时间单位结果提升 DATETIME，源 scale 与复合微秒 scale 6 规则保持。无新增依赖、ABI、wire、spill 或格式变化，最大格式保持 v67。
- Validation：同一 SHA256 `886a8e5c…` 串行回放九份未改官方原文件，`function/func_datetime_date_add.test` **179 成功/0 失败/3 官方忽略/0 异常/0 未执行**，含官方忽略通过；`func_datetime_timestampadd.test` **56/0/0/0/0**、comprehensive **40/0/0/0/0**、edge cases **177/0/0/0/0**，`func_datetime_timestampdiff.test` **194/0/0/0/0**、comprehensive **24/0/0/0/0**、edge cases **117/0/0/0/0**、integration **66/0/0/0/0**，以及 `dtype/timestamp_precision_comprehensive.sql` **61/0/0/0/0**，八份严格完整通过。九份均 tester exit 0，0 未报告、上游跳过、超时、解析及基础设施诊断，结果不加总。最终库窄测 3/3、共同机制 SQL 2/2、日期守护 2/2，另七个明确目标 **32 通过、0 失败、4 个既有条件忽略**，分组不相加，使用既有 8 MiB 栈。候选 make build、版本检查、定向 Clippy、fmt、inventory、diff check 通过，inventory 为 411 个代码文件、112264 行，内核模块无环；回放后哈希不变，81 个证据产物全部复核。[逐文件结果与审计](docs/mo-regression.md#2026-11-15-timestampadd--date_add--date_sub--timestampdiff-共同时间间隔)。
- Limitations：`selected_official_files_accepted=true` 仅覆盖上述九份；DATE_ADD 仍有 3 条官方忽略，因此其严格验收为 false。共同单位、微秒间隔、差值、语句时钟和 CAST 均只接受已验证子范围，`full_temporal_interval_support=false`、`full_now_and_implicit_temporal_conversion_support=false`、`full_expression_evaluation_support=false`、`full_subquery_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。最终 `make check` 在既有 `relation_catalog.rs:867 unnecessary_map_or`、`sql.rs:1033 collapsible_if`、`string_functions.rs:113 items_after_test_module` 三处全目标 Clippy 告警退出 2；三处均为未改代码，其后的 workspace 测试、构建及 Go 检查未执行，未记为通过。最终完整 `string_functions` 与既有 REPEAT 断言未复跑；未跑 1009 或历史长清单。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — DATE_FORMAT / FROM_UNIXTIME 共同格式化与 epoch 精确转换

- Added/Fixed：对照固定 MO `func_binary.go::datetimeFormat/makeDateFormat/FromUnixTime*Format`、`types/date.go::weekMode/calcWeek` 和 `types/datetime.go::DatetimeFromUnixWithNsec`，在 `temporal_conversion.rs` 让 DATE_FORMAT 与双参数 FROM_UNIXTIME 共用格式器，改编 week mode 0–3 的 `%U/%u/%V/%v/%X/%x` 周边界算法。`decimal.rs` 将 epoch 整数与小数独立向零截断，小数保留纳秒后舍入微秒并进位；最大秒正小数、负值、超范围及超大 DECIMAL 返回 NULL。格式参数覆盖字面量、PREPARE 参数及当前 denylist 下无列、非 volatile 常量表达式，非常量列保持 20203；补齐 DATETIME 输入的 UNIX_TIMESTAMP session zone 反向转换。Rust 继续经现有表达式求值器执行常量表达式，未移植 MO 计划树、向量包装或独立折叠计划。无新增依赖、ABI、wire、spill 或格式变化，最大格式保持 v67。
- Validation：同一 SHA256 `4a4e292c…` 串行回放五份未改官方原文件，`function/func_date_format.test` **26 成功/0 失败/0 官方忽略/0 异常/0 未执行**、`function/func_date_format_1.sql` **76/0/0/0/0**，两份严格完整通过；`function/func_datetime_unixtime.test` **57/1/0/0/0**，`function/func_if.test` **88/11/10/0/0**，`dtype/timestamp_precision_comprehensive.sql` **50/11/0/0/0**。IF 相对第 46 块新增成功 2、丢失成功 0、新增失败 0，解除第 118、119 行，其余失败块逐字不变；其他四份没有同 HEAD 基线，仅报告最终计数。五份均 0 解析及基础设施诊断，结果不加总。两项日期窄测通过，另五个相关目标 **17 通过、0 失败、2 个既有条件忽略**，两组不相加，使用既有 8 MiB 栈。make build、版本检查、定向 Clippy、fmt、inventory、diff check 通过，inventory 为 410 个代码文件、110851 行，内核模块无环；回放后哈希不变，45 个证据产物全部复核。[逐文件结果与审计](docs/mo-regression.md#2026-11-15-date_format--from_unixtime-共同格式化与-epoch-精确转换)。
- Limitations：两份 DATE_FORMAT 文件严格验收为 true，共同格式化、周算法、epoch DECIMAL 及常量格式表达式仅接受上述子范围；其余三份严格验收均为 false，`selected_official_files_accepted=false`、`full_date_format_support=false`、`full_from_unixtime_support=false`、`full_expression_evaluation_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。UNIXTIME 第 67 行仍有旧元数据差及 `2147483648.1234567` 的小数期望差；固定 MO 探针与 Rust 均为 `.123457`，官方 result 为 `.123456`，未按值特判。timestamp precision 仍有 TIMESTAMPDIFF、TIMESTAMP→DATETIME CAST、CURRENT_TIMESTAMP 写入及 DATE_ADD/SUB 等缺口。最终完整 `string_functions` 未重跑；最终代码单独复跑既有 REPEAT 断言仍失败，HEAD 测试源码含相同断言但未运行 HEAD 基线，未计为通过守护。定向 Clippy 仅允许既有 `collapsible_if`、`unnecessary_map_or`，未跑 --all-targets、make check、1009 或历史长清单。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — HAVING / ORDER BY 的 SELECT alias 共同绑定与序号解析

- Added/Fixed：对照固定 MO `bind_context.go::qualifyColumnNames`、`having_binder.go` 和 `order_binder.go::BindExpr`，在 `bind.rs` 统一 HAVING 源列优先、ORDER BY alias 优先及当前 query scope 展开，替换 AST 内部不二次展开。直接 ORDER BY 名称处理重复 alias、alias 与未别名直接投影冲突；整数序号在执行前映射投影，0、负数、越界及非整数保持 1149 诊断。普通、DISTINCT、聚合、JOIN 和 PREPARE 共用入口，继续绑定现有投影或源表达式，不增加隐藏执行列。无新增依赖、执行器、ABI、wire、spill 或格式变化，最大格式保持 v67。
- Validation：同一 SHA256 `59cb9c01…` 串行回放七份未改官方原文件，`function/func_math_round.test` **101 成功/0 失败/64 官方忽略/0 异常/0 未执行**，含官方忽略通过；`function/func_aggr_count.test` **136/52/0/0/0**，`function/func_aggr_avg.test` **158/17/1/0/0**，`function/func_aggr_sum.test` **83/10/0/0/0**，三份没有同 HEAD 基线；`join/join.sql` **180/0/0/0/0** 严格完整通过；`dtype/decimal.test` **505/77/8/0/0**，`subquery/subquery-with-in.sql` **713/1/21/0/0**。ROUND 相对第 45 块新增成功 3、丢失成功 0、新增失败 0，解除第 115、124、130 行；JOIN、DECIMAL、IN 的 success/error 日志分别与第 38、46、39 块逐字一致。七份均 0 解析及基础设施诊断，结果不加总。最终受影响 Rust 守护 **34 通过、0 失败、0 忽略**，使用既有 8 MiB 栈。make build、版本检查、定向 Clippy、fmt、inventory、diff check 通过，inventory 为 410 个代码文件、110536 行，内核模块无环；回放后哈希不变，63 个证据产物全部复核。[逐文件结果与审计](docs/mo-regression.md#2026-11-15-having--order-by-的-select-alias-共同绑定与序号解析)。
- Limitations：`having_select_alias_after_column_subscope_accepted=true`、`order_by_select_alias_before_column_subscope_accepted=true`、`order_by_composite_alias_subscope_accepted=true`、`order_by_ordinal_binding_subscope_accepted=true`、`order_by_duplicate_alias_diagnostic_subscope_accepted=true` 仅接受上述子范围；`join_official_file_strict_accepted=true`，ROUND 仅含官方忽略通过，其余五份严格验收均为 false，`selected_official_files_accepted=false`、`full_having_order_by_alias_support=false`、`full_expression_evaluation_support=false`、`full_subquery_support=false`、`mo_ctl_flush_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。COUNT 的 HAVING alias 用例仍命中既有 4 MiB 状态上限并记失败，IN 仍只有 `mo_ctl FLUSH` 失败。定向 Clippy 仅允许既有 `collapsible_if`、`unnecessary_map_or`，未跑 --all-targets、make check、1009、历史长清单或其他未列官方 SQL 子块；完整协议及持久恢复未核。未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — MO 精确 DECIMAL 算术与字符串数值共同转换

- Added/Changed：对照固定 MO `fixedTypeCastRule1/2`、六种算术重载、Decimal64/128/256 kernel、Parse128/256 和 INT64 转换，在 `decimal.rs` 统一 `+ - * / DIV %/MOD` 的候选转换、结果类型/刻度、精确舍入、除零及溢出。字面量按 38/76 数字字符和首个丢弃位舍入选择 Decimal64/128/256；BigDecimal 执行保留 19 位分段 half-up、中间扩宽、DECIMAL256 原始乘积检查和 MOD 左侧声明宽度。普通 SELECT 除零返回 NULL，DML 保持 1365；DECIMAL DIV 区分 20301 十进制溢出与 1690 INT64 超界。常量、列、条件外层、字符串展开、PREPARE 和 DML 共用绑定/执行入口，字面量类型与实际值共享解析。无新增依赖、执行器、ABI、spill 或存储格式变化，最大格式保持 v67。
- Validation：同一 SHA256 `1b6ccecb…` 串行回放七份未改官方原文件，`dtype/decimal.test` **505 成功/77 失败/8 官方忽略/0 异常/0 未执行**，`dtype/decimal_256.test` **9/1/0/0/0**，`expression/case_when.sql` **117/3/0/0/0**，`function/func_if.test` **86/13/10/0/0**，`function/func_coalesce.test` **131/12/0/0/0**，`function/func_div_by_zero.sql` **118/47/0/0/0**，`function/func_div_by_zero_strict_mode.sql` **20/24/0/0/0**。CASE/IF 相对第 45 块分别新增成功 1/2，均丢失成功 0、新增失败 0；COALESCE 日志逐字一致。两份 DECIMAL 与两份除零文件没有同 HEAD 基线，不虚构差分。七份均 0 解析及基础设施诊断、均未整份通过，结果不加总。12 个 Rust 守护目标 **166 通过、0 失败、2 个既有条件忽略**，使用既有 8 MiB 栈。make build、定向 Clippy、fmt、inventory、diff check 通过，inventory 为 410 个代码文件、110232 行，内核模块无环，回放后二进制哈希不变。[逐文件结果与审计](docs/mo-regression.md#2026-11-15-mo-精确-decimal-算术与字符串数值共同转换)。
- Limitations：`decimal_arithmetic_common_plan_subscope_accepted=true`、`decimal_arithmetic_exact_rounding_subscope_accepted=true`、`decimal_string_numeric_common_conversion_subscope_accepted=true`、`decimal_arithmetic_dml_zero_policy_subscope_accepted=true` 仅接受上述子范围；七份严格验收均为 false，`selected_official_files_accepted=false`、`full_expression_evaluation_support=false`、`full_conditional_view_support=false`、`generic_json_cast_support=false`、`full_subquery_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。普通裸 DECIMAL、完整 CAST/聚合/数学函数、SQL mode、持久条件视图、协议及持久恢复未验收。定向 Clippy 仅允许既有 `collapsible_if`、`unnecessary_map_or`，未跑 --all-targets、make check、1009、历史长清单或其他官方 SQL 子块；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — CASE/IF/IFF/IFNULL/NULLIF/COALESCE 比较绑定与共同结果类型

- Added/Changed：对照固定 MO `operatorSet.go::caseCheck/iffCheck`、`func_binary.go::coalesceCheck/coalesceDecimalResult`、`type_check.go::tryToMatch/setSafeDecimalWidthAndScaleFromSource/setMaxWidthFromSource` 及重载表，在 `conditional.rs` 统一候选成本、候选顺序、混合整数、精确 DECIMAL、时间/字符串/JSON 共同结果。普通比较、简单 CASE 和 NULLIF 共用比较校验；CASE/IF/IFF/IFNULL/COALESCE 保持懒分支，以实际选中表达式的来源 Kind 转换结果。条件表达式局部恢复精确 DECIMAL、BOOL 和按 Unicode rune 计宽的字符串字面量类型，UNION 复用 COALESCE 共同类型。新增 IFF 别名及 DECIMAL256 76 位 Go 结果元数据入口，文本和 prepared 行仍传精确十进制字符串。无新增依赖、执行器、ABI、spill 或存储格式变化，最大格式保持 v67，持久条件视图旧 reader gate 保留。
- Validation：同一 SHA256 `d4ac2d31…` 串行回放未改官方原文件，`expression/case_when.sql` **116 成功/4 失败/0 官方忽略/0 异常/0 未执行**，相对第 44 块新增成功 36、丢失成功 0、新增失败 0；`function/func_if.test` **84/15/10/0/0**，`function/func_coalesce.test` **131/12/0/0/0**，`function/func_coalesce_1.sql` **54/16/0/0/0**，三份没有同 HEAD 基线，不虚构差分；`function/func_math_abs.test` **40/0/2/0/0** 含官方忽略通过，`function/func_math_round.test` **98/3/64/0/0**，两份 success/error 日志与第 44 块逐字一致。六份均 0 解析及基础设施诊断，结果不加总。16 个 Rust 守护目标 **170 通过、0 失败、8 个既有条件忽略**，另 TIME 行为窄测 1/1、Go 文本/prepared 条件 wire 测试通过，均使用最终代码；Rust 使用既有 8 MiB 栈。make build、定向 Clippy、fmt/gofmt、inventory、diff check 通过，inventory 为 410 个代码文件、109300 行，内核模块无环。[逐文件结果与审计](docs/mo-regression.md#2026-11-15-caseififfifnullnullifcoalesce-比较绑定与共同结果类型)。
- Limitations：`conditional_comparison_binding_subscope_accepted=true`、`conditional_common_result_type_subscope_accepted=true`、`conditional_exact_decimal256_result_subscope_accepted=true`、`conditional_lazy_branch_common_coercion_subscope_accepted=true`、`native_decimal256_text_and_prepared_wire_subscope_accepted=true` 仅接受上述子范围；`selected_official_files_accepted=false`、`full_expression_evaluation_support=false`、`full_conditional_view_support=false`、`generic_json_cast_support=false`、`full_subquery_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。CASE/IF/COALESCE 文件未整份通过，ABS 仅含官方忽略通过；固定 MO 与两条 IF 官方元数据期望的差异及全部剩余失败分类见证据。完整 `time_columns` 未纳入最终守护，早期两个既有格式预期失败未改，最终仅重跑 TIME 行为。未跑 --all-targets、make check、1009 或历史长清单；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — ROUND 数值重载与精确刻度共同求值

- Added/Changed：对照固定 MO `list_builtIn.go` ROUND 重载、`func_binary.go::generalMathMulti` 与整数/浮点/DECIMAL 算法、`base_binder.go` 结果 scale 规则，在现有标量求值 owner 统一有符号/无符号整数、ties-to-even 浮点及 BigDecimal half-up 精确 ROUND。普通 SELECT、DML、JOIN 共用入口；动态第二参数在绑定期拒绝，NULL/CAST(NULL) 和实际 NULL 参数在执行前拒绝，空关系覆盖且 PREPARE 推断保持。DECIMAL 区分直接 INT64 字面量与其他常量表达式的输出 scale，检查固定宽度系数；目标列 CAST 边界补齐 DECIMAL→FLOAT/FLOAT32。无新增依赖、ABI、wire、spill 或格式变化，最大格式保持 v67。
- Validation：同一 SHA256 `0e6deeb5…` 串行回放未改官方原文件，`function/func_math_round.test` **98 成功/3 失败/64 官方忽略/0 异常/0 未执行**，相对第 43 块新增成功 37、丢失成功 0、新增失败 0，剩余第 115、124、130 行为既有 HAVING alias 缺口；`function/func_math_abs.test` **40/0/2/0/0** 含官方忽略通过，`expression/case_when.sql` **80/40/0/0/0**，两份成功及失败日志均与基线逐字一致。三份均 0 解析及基础设施诊断，结果不加总。六个 Rust 守护目标 **128 通过、2 个既有条件忽略**，使用既有 8 MiB 栈。make build、定向 Clippy、fmt、inventory、diff check 通过，inventory 为 410 个代码文件、108448 行，内核模块无环。[逐文件结果与审计](docs/mo-regression.md#2026-11-15-round-数值重载与精确刻度共同求值)。
- Limitations：`round_numeric_overload_common_evaluation_subscope_accepted=true`、`round_decimal_exact_scale_subscope_accepted=true`、`round_constant_scale_validation_subscope_accepted=true`、`round_decimal_float_assignment_subscope_accepted=true` 仅接受上述子范围；`dynamic_round_scale_support=false`、`selected_official_files_accepted=false`、`full_expression_evaluation_support=false`、`full_subquery_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。ROUND 与 CASE WHEN 未整份通过，ABS 仅含官方忽略通过。定向 Clippy 允许既有 `collapsible_if`、`unnecessary_map_or`，未跑 --all-targets、make check、1009、JOIN/IN/rightjoin/fullouterjoin 或历史长清单；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — MO 未别名 SELECT 表达式自动列名共同格式化

- Added/Changed：对照固定 MO `query_builder.go::appendSelectList`、`tree.String`、`ParamExpr/UnaryExpr/FuncExpr.Format` 和 `FormatString`，新增 `labels.rs` 统一递归生成未别名表达式标题；普通投影、聚合、派生关系与 JOIN 共用入口，显式别名、直接列及变量标签保持原规则。覆盖字符串转义、操作符、谓词、CASE/CAST、函数大小写、DISTINCT、COLLATE、CEIL/FLOOR、十六进制/位字面量和子查询；最外层括号剥离，连续一元操作符保留分隔空格。PREPARE 在参数绑定为 NULL 做类型推断前保留原始 `?` 标题，实际参数值与求值不变。删除 conditional/numeric_cast/string_functions/query 中的分散标签实现，无新增依赖、ABI、wire、spill 或格式变化，最大格式保持 v67。
- Validation：同一 SHA256 `4f02b735…` 串行回放未改官方原文件，`zz_accesscontrol/inner_object.sql` **131 成功/33 失败/16 官方忽略/0 异常/0 未执行**，仅第 319、340 行新增成功，丢失旧成功 0、新增失败 0，其余失败逐字不变；`expression/case_when.sql` **80/40/0/0/0**，`operator/is_operator.sql` **183/0/1/0/0**，`function/func_math_abs.test` **40/0/2/0/0**，`function/func_math_round.test` **61/40/64/0/0**，四份成功及失败日志均与基线逐字一致。is_operator 和 func_math_abs 为 tester exit 0 的含官方忽略通过，其余三份 exit 1；结果不加总。七个库/共享目标 133 通过、1 个既有条件忽略；另以既有 8 MiB 测试栈完成六个字符串/向量/标签目标 31 通过，两组不相加。make build、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 410 个代码文件、107964 行。[逐文件结果与审计](docs/mo-regression.md#2026-11-15-mo-未别名-select-表达式自动列名共同格式化)。
- Limitations：仅接受当前可执行 AST 的自动标题共同格式化及准备参数标题子范围；`selected_official_files_accepted=false`、`full_expression_evaluation_support=false`、`full_subquery_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。case_when 和 round 的剩余失败主要是求值/类型缺口。默认测试线程栈在既有 20 层 LENGTH 校验处中止，绕过标签后仍复现，且历史 HEAD 对照已有相同记录；未扩做绑定栈重构。定向 Clippy 允许既有 `collapsible_if`、`unnecessary_map_or`，未跑 --all-targets、make check、1009、JOIN/IN 官方原文件或历史长清单；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — information_schema SCHEMATA/TABLES/VIEWS 完整列投影

- Added/Changed：对照固定 MO `pkg/util/sysview/predefined.go`，在现有系统表分派和事务目录扫描中增加 SCHEMATA 6 列、TABLES 21 列、VIEWS 10 列只读投影，覆盖当前租户隔离、关系类型、固定存储属性、原始视图文本和 creator→definer。新建表/CTAS/视图持久 `created_time`，新视图持久原始 DDL、creator、definer，格式升至 v67；旧字段缺省投影 NULL，打开时校验创建时间，真实 v66 reader 拒绝新格式。`AUTO_INCREMENT` 只读 sequences 下一值，不推进计数。三张视图开放公开 SELECT 和完整通配，SHOW TABLES 仅列出已实现目录。无新增依赖、ABI、wire 或 spill。
- Validation：同一 SHA256 `2310f4d3…` 串行回放未改 `zz_accesscontrol/inner_object.sql` **129 成功/35 失败/16 官方忽略/0 异常/0 未执行**，相对 v66 基线新增成功 36、丢失成功 0、新增失败 0；`metadata/information_schema.sql` **0/2/0/0/0**，仍缺外键目录和完整 mo_catalog 清单，另保留固定 tester 清理内置同名临时库的 1 条权限诊断；`database/system_table.sql` **12/28/1/0/0**，第 1、6 行新增成功且无旧成功回退。三份 tester exit 1，均未整份通过且结果不加总。`relation_catalog` 11 通过/1 条件忽略，真实 v66 reader 1/1；公共 `write::tests::` 故障/强杀矩阵 13/13，`view_ownership` 5/5、`view_grant_options` 4/4、`replace_dependencies` 5 通过/1 条件忽略。make build、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、107942 行。[逐文件结果与审计](docs/mo-regression.md#2026-11-15-information_schema-三张关系目录完整投影)。
- Limitations：`information_schema_schemata_6_column_subscope_accepted=true`、`information_schema_tables_21_column_subscope_accepted=true`、`information_schema_views_10_column_subscope_accepted=true`、`relation_creation_metadata_v67_subscope_accepted=true` 仅接受上述子范围；`selected_official_files_accepted=false`、`full_information_schema_support=false`、`full_mo_catalog_support=false`、`system_table_show_columns_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。完整系统目录、表达式标签、PARTITION、账号/权限、事务隔离与锁、协议和完整持久恢复未验收。定向 Clippy 允许既有 `collapsible_if`、`unnecessary_map_or`，未跑 --all-targets、make check、1009、历史长清单或其他官方 SQL 子块；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — 独立 DROP PRIMARY KEY 主键状态转换

- Added/Changed：对照固定 MO `build_alter_add_primarykey.go::DropPrimaryKey` 与 `build_alter_table.go`，在现有 SQL 命令和主键写入 owner 中支持独立删除单列/复合主键。`write.rs::alter_primary` 共用 ADD/替换/DROP 的目录、行和二级索引事务路径；DROP 清空 `Schema.primary/primary_id`，以隐藏 fake identity 重建行键，保留原列 `NOT NULL` 和用户字段，后续 SHOW 与 `information_schema.columns` 自动投影 `__mo_fake_pk_col`。SQL PREPARE/EXECUTE、ALTER 鉴权、临时表拒绝、回滚、重启及提交前后 fail/crash 复用原机制。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一 SHA256 `21d9ac06…` 串行回放未改 `ddl/alter_table_add_drop_primary_key.sql` **239 成功/26 失败/0 官方忽略/0 异常/0 未执行**，相对上一交付新增成功 31、丢失成功 0、新增失败 0；`ddl/index_metadata.sql` **86/3/0/0/0**、`zz_accesscontrol/inner_object.sql` **93/71/16/0/0**，两份成功及失败日志均与上一交付逐字一致。三份 tester exit 1，均未整份通过且结果不加总。`composite_primary_key` 6/6、ALTER 故障/强杀矩阵 1/1、`relation_catalog` 8/8，make build、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、106777 行。[逐文件结果与审计](docs/mo-regression.md#2026-11-15-独立-drop-primary-key-主键状态转换)。
- Limitations：仅接受有界独立 DROP 状态转换；`drop_primary_large_statement_accepted=false`、`selected_official_files_accepted=false`、`multi_operation_alter_support=false`、`full_alter_support=false`、`full_persistent_recovery_verified=false`、`full_wire_metadata_verified=false`。剩余失败属于 BINARY、临时/外部表、权限 SHOW、多操作 ALTER 和大语句。定向 Clippy 允许未改的 `collapsible_if` 及上一块 `relation_catalog.rs:594 unnecessary_map_or` 后通过；未跑 make check、1009、历史长清单、JOIN/IN/rightjoin/fullouterjoin 或其他官方 SQL 子块，未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — information_schema.columns 用户关系完整 22 列目录投影

- Added：对照固定 MO `InformationSchemaColumnsDDL`、`func_builtin.go` 类型/宽度函数及隐藏主键定义，在现有系统表分派与事务目录扫描中增加 `information_schema.columns` 完整 22 列只读投影。覆盖默认值原始 SQL、空性、基础及带宽度类型、字符长度与 `VarlenaSize=24` 八位长度、DECIMAL 精度、DATETIME scale、字符集、PRI/UNI、自增、注释、生成表达式和 SRS 字段；包含 MO 逻辑 `__mo_fake_pk_col` / `__mo_cpkey_col`，视图不伪造主键。复用当前租户过滤、事务 View、预算、取消和公开目录 SELECT，无第二份目录、依赖、ABI、wire 或格式变化，最大格式 v66。
- Validation：同一 SHA256 `fb204e89…` 串行回放未改 `ddl/alter_table_add_drop_primary_key.sql` **208 成功/57 失败/0 官方忽略/0 异常/0 未执行**，缺表目录错误消失，剩余两个目录断言由独立 DROP PRIMARY 缺口级联；`ddl/index_metadata.sql` **86/3/0/0/0**，成功与失败日志和上一交付逐字一致，仍为 FULLTEXT 及级联；`zz_accesscontrol/inner_object.sql` **93/71/16/0/0**，第 319、340 行全部数据行与官方一致，仅剩表达式自动列名引号差。三份 tester exit 1，均未整份通过且结果不加总。`relation_catalog` 8/8、make build、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、106572 行。[逐文件结果与审计](docs/mo-regression.md#2026-11-15-information_schemacolumns-用户关系完整-22-列目录投影)。
- Limitations：仅接受当前租户用户关系的 22 列投影、逻辑隐藏主键及公开可见性子范围；`information_schema_columns_full_support=false`、`information_schema_system_relation_projection_accepted=false`、`full_mo_catalog_support=false`、`system_table_wildcard_support=false`、`full_wire_metadata_verified=false`。系统关系自身目录、其他信息模式视图、表达式标签、FULLTEXT、独立 DROP PRIMARY、多操作 ALTER、事务隔离与锁、协议和持久恢复未验收。首次严格 Clippy 仅命中未改 `sql.rs:983 collapsible_if`，随后单独允许该项通过；未跑 make check、1009、历史长清单或其他官方 SQL 子块，未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — IN 子查询括号集合形状与共同绑定诊断

- Added/Changed：对照固定 MO `mysql_sql.y::select_with_parens/simple_select`、`base_binder.go` 的标量 IN 列数检查及 `query_builder.go::buildSelect/appendSelectList`，在现有 `sql.rs` 为 IN 中括号 UNION 左操作数接入 `MoDialect::parse_query`，并把既有多层括号 IN 归一前移到解析出口，使实际绑定与 sanitized-shape 回读共享 AST。`bind.rs` 统一标量 IN 多列结果的 `20301/HY000 invalid input: subquery returns more than 1 column` 和无表通配的 `1064/HY000 SQL parser error: No tables used`，`query.rs`、`views.rs` 及防御性执行分支复用；行值 IN 的 1241、UNION 类型对齐、MARK/NULL、OuterScope、预算和执行器不变。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一 SHA256 `31d40397…` 回放未改 `subquery/subquery-with-in.sql` **713 成功/1 失败/21 官方忽略/0 异常/0 未执行**，tester exit 1。相对 `6b2c7a94…` 仅第 **10、11、33、34、553** 行新增成功，丢失成功 0、新增失败 0，唯一剩余失败是第 **1186** 行 `mo_ctl('dn','flush',...)`。`predicate_subqueries` 为 **21 通过、3 个既有失败**，新增两项通过，三个失败仍是 EXISTS UNION 列数及两处 `rows_v1` 嵌套打开；`relation_catalog` 7/7、lib `sql::` 2/2 通过。make build、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、106094 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-in-子查询括号集合形状与共同绑定诊断)。
- Limitations：`parenthesized_union_in_subquery_shape_subscope_accepted=true`、`scalar_in_subquery_width_diagnostic_subscope_accepted=true`、`no_table_wildcard_diagnostic_subscope_accepted=true` 仅接受上述共同子范围；`subquery_with_in_official_file_strict_accepted=false`、`full_subquery_support=false`、`full_wire_metadata_verified=false`、`mo_ctl_flush_support=false`。本块未实现 FLUSH、通用集合语法或完整诊断体系，既有索引/JOIN/CTAS/IN/UNION 子范围未改。未跑 make check、1009、JOIN/rightjoin/fullouterjoin、历史长清单或其他官方 SQL 子块；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — 非唯一二级索引两阶段校验与分批维护

- Added/Changed：对照固定 MO `preinsertsecondaryindex/preinsertsecondaryindex.go::Call`、`multi_update/multi_update.go::updateOneBatch`、`insert.go` 与 `s3writer_delegate.go` 的逐批索引投影、删除后插入和有界写缓冲，在现有 `indexes.rs` / `write.rs` 增加非唯一二级索引大语句分批维护。小语句和含唯一索引的语句保持原全量 `Changes` 与预算；非唯一索引增量超过 16 MiB 或 100000 项时，重新校验完整语句，旧项必须存在，新项冲突只允许替换同一行旧项。应用阶段按索引和 4096 个行变更分块，每块最多 8192 条增删项，先删后插；批路径在旧行仍在时维护索引，再写行并在同一事务提交。Rust 没有 MO 向量 batch、隐藏索引表或 S3 writer，本块不移植这些结构，也不宣称 spill 或完整流式写入。DDL reshape/backfill、唯一索引大语句预算、小语句写序和存储格式不变，最大格式 v66，故障夹具 v58。
- Validation：同一 SHA256 `886007ce…` 串行回放未改 `subquery/subquery-with-in.sql` **708 成功/6 失败/21 官方忽略**，相对 `0d20a6c2…` 仅第 1123、1124 行新增成功，丢失成功 0、新增失败 0，剩余第 10、11、33、34、553、1186 行；`join/join.sql` **180/0/0**，成功及失败日志逐字一致，tester exit 0。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。核心 Rust 守护 **39 通过/0 失败/0 忽略**；`predicate_subqueries` 为 19 通过及 3 个既有失败，另 1 项故障/强杀矩阵通过。make build、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、105905 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-非唯一二级索引两阶段校验与分批维护)。
- Limitations：`bounded_nonunique_secondary_index_batch_maintenance_subscope_accepted=true` 仅接受上述非唯一索引两阶段校验和有界分批维护；`full_secondary_index_maintenance_support=false`、`secondary_index_spill_accepted=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`。完整二级索引写路径、唯一索引大语句、通用批量 DML、spill、事务隔离与锁、协议和完整持久恢复未验收。第 1124 行不再出现旧式类型标记文本差，但该结果文件的 tester 比较不构成完整 wire 验收。未跑 make check、1009、历史长清单、rightjoin/fullouterjoin 或其他官方 SQL 子块；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — INNER JOIN 有界 Build/Probe 侧选择与配对发射次序

- Added/Changed：对照固定 MO `pkg/sql/plan/stats.go::QueryBuilder.determineBuildAndProbeSide`、`query_builder.go`、`associative_law.go` 及 `colexec/hashjoin/join.go` / `hashbuild/build.go`，在现有 `join.rs` 为直接存储叶的等值 INNER HASH JOIN 增加 Build/Probe 侧选择。`storage.rs::View::scan_stats` 在同一事务 View 的有界 redb 范围预扫中累计实际行数和编码行值字节；每侧最多读取 1025 项，以 1024 为完整扫描阈值。左侧完整且右侧 `rows*pow(bytes,0.1)` 的精确值或真实下界更大时改为左建右探，其余情况保持原方向；派生表、生成器、APPLY、系统表、非等值 INNER 和 LEFT/RIGHT/FULL 不参与。Rust 复用加权决策形状，编码字节与 MO `SizeMap` 单位不同，不虚构 `Outcnt`。哈希桶内顺序、流式 Probe、残差复验、配对预算及 `SELECT *` 的语句列序不变，无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一 SHA256 `4caaddeb…` 串行回放未改 `join/join.sql` **180 成功/0 失败/0 官方忽略**，tester exit 0，整份原文件严格完整通过；相对 `5a869ebf…` 仅第 201 行新增成功，丢失成功 0、新增失败 0，五个 42 的 `(x2.b,x1.b)` 依次为 `(2,1),(1,1),(5,1),(4,1),(3,1)`，第 176–178、187–188、192、199、200、203 行保持成功。`subquery/subquery-with-in.sql` **706/8/21**，成功及失败日志逐字一致。两份均 0 异常、0 未执行、0 解析诊断、0 基础设施错误，结果不加总。定向 Rust **30 通过/0 失败/0 忽略**，make build、fmt check、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105625 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-inner-join-有界-buildprobe-侧选择与配对发射次序)。
- Limitations：`bounded_inner_hash_join_build_probe_side_selection_subscope_accepted=true`、`inner_join_pair_emission_order_subscope_accepted=true`、`join_official_file_strict_accepted=true`；`ctas_follow_on_join_accepted=true` 仅限未改 `join/join.sql` 第 199–203 行的既有 CTAS 行集及后续 COUNT/ORDER BY+LIMIT 配对结果。`full_join_support=false`、`full_mo_statistics_optimizer_support=false`、`full_ctas_support=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`。MO overlay 因缺 `usearch.h`/`xxhash.h` 及纯 Go 模式的既有 CGO 依赖而未运行，固定 MO 的运行时 `Outcnt/SizeMap` 与实际交换为 `Unverified`；Rust 根因由旧/新配对方向和官方结果确认。旧式 result 类型标记差未作为 wire 根因。新链接测试二进制出现首次加载延迟，最终均完成。未跑 make check、1009、历史长清单、rightjoin/fullouterjoin 或其他官方 SQL 子块；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — 有界 Top-N 并列键堆语义

- Added/Changed：对照固定 MO `pkg/sql/colexec/top/top.go::processBatch/evalInMemory` 与 `types.go::compare/Less/Push/Pop`，`query.rs::select_rows_with` 的有限 ORDER BY+LIMIT/OFFSET 改为只比较排序键的定容堆：候选严格小于堆顶才替换，并列键不追加 sequence 决胜，堆初始化、根替换和弹出次序复刻 Go `container/heap` 的 Init/Fix/Pop。无界全排序继续使用原 BinaryHeap 和 sequence 决胜；既有 RowVisitor 流式输入、聚合、预算及 LIMIT 提前停止不变。无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一 SHA256 `5742fda6…` 串行回放未改 `join/join.sql` **179 成功/1 失败/0 官方忽略**、`subquery/subquery-with-in.sql` **706/8/21**。相对 `a9500010…`，两份成功日志逐字一致，新增成功 0、丢失成功 0、新增失败 0；JOIN 第 201 行仍是同一失败但并列键实际次序改变，subquery 成功和失败日志均逐字一致。两份均 0 异常、0 未执行、0 解析诊断、0 基础设施错误，结果不加总。定向 Rust **30 通过/0 失败/0 忽略**，make build、fmt check、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105487 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-有界-top-n-并列键堆语义)。
- Limitations：`bounded_top_n_equal_key_heap_semantics_subscope_accepted=true` 仅接受有内存边界的并列键比较、堆替换和截断次序；`join_official_file_strict_accepted=false`、`ctas_follow_on_join_accepted=false`、`full_ctas_support=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`。第 201 行仍需对齐 Top-N 上游 JOIN build/probe 输入次序，本块未交换方向或添加语句特判。旧式 result 打印的类型标记差未作为 wire 根因或验收。既有混合批次 CTAS、mo_indexes、JOIN 流式、数值赋值和 IN/UNION/REAL 等子范围未改。未跑 make check、1009、历史长清单、rightjoin/fullouterjoin 或其他官方 SQL 子块；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — 混合 INSERT 批次物理行集与无序 CTAS LIMIT

- Added/Changed：对照固定 MO `objectio/const.go` 的 8192 行 block 和 `disttae/txn.go::mergeTxnWorkspaceLocked` 的 4096 行小批次合并边界，`storage.rs` 为无主键表增加 `RowIdLane`，`write.rs` 按 VALUES 或物化 SELECT 的实际输入行数选择隐藏行 ID 段。小于 4096 行从 1 追加，至少 4096 行从 `1 << 62` 追加；复用既有保序行键、二级索引、事务 View 和 staged write。Go block/batch 与 Rust 行式 redb 布局不同，因此以 ID 段表达小批次追加大批次分离的物理行集，不移植计划树或向量算子。无新依赖、执行器、ABI、wire、spill、目录字段或格式变化，最大格式 v66。
- Validation：同一 SHA256 `581a072f…` 回放未改 `join/join.sql` **179 成功/1 失败/0 官方忽略**，相对 `b1aba11e…` 仅第 200 行新增成功，丢失成功 0、新增失败 0；第 201 行保留并列键 Top-N 顺序和元数据差。`subquery/subquery-with-in.sql` **706/8/21**，成功及失败日志与基线逐字一致。两份均 0 异常、0 未执行、0 解析诊断、0 基础设施错误，结果不加总。定向 Rust **27 通过/0 失败/0 忽略**，含 16 组隐藏行段故障/强杀恢复组合；make build、fmt、inventory、diff check 和定向 Clippy 通过，最终重建 hash 不变，inventory 为 408 个代码文件、105347 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-混合-insert-批次物理行集与无序-ctas-limit)。
- Limitations：`mixed_insert_batch_physical_row_set_subscope_accepted=true`、`ctas_unordered_limit_mixed_batch_row_set_subscope_accepted=true` 仅接受无主键表的上述隐藏行段及既有扫描/LIMIT/CTAS 行集子范围；`full_ctas_support=false`、`ctas_follow_on_join_accepted=false`、`join_official_file_strict_accepted=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`。未改 ORDER BY tie 语义或官方期望，完整 CTAS/JOIN/子查询、通用物理行序、spill、事务隔离与锁、协议及完整持久恢复未验收。既有 mo_indexes 通配、JOIN 流式、数值赋值和 IN/UNION/REAL 等子范围保持。未跑 make check、1009、历史长清单、rightjoin/fullouterjoin 或其他已交付 SQL 子块；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — mo_indexes 完整 15 列通配投影

- Added/Changed：对照固定 MO `compile/util.go::genInsertMOIndexesSql` 与 `colexec/index_metadata.go` 的 15 列目录布局，`query.rs::select_with_options` 仅对已具备完整 Schema 和目录行的 `SystemTable::Indexes` 解除通配完备性门禁。复用既有持久关系 ID、索引组成列、租户可见性、同事务 View 和扫描预算；其他部分系统表通配及目录写入继续拒绝。无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `0496fcf5…` 回放未改 `join/join.sql` **178 成功/2 失败/0 官方忽略**，相对 `a75338d…` 新增成功 1、丢失成功 0、新增失败 0；第 192 行进入成功日志，第 176–178、187–188、199、203 行保持成功，第 200/201 行的 SQL、expected、actual 逐字不变。0 异常、0 未执行、0 解析诊断、0 基础设施错误。定向 Rust **18 通过/0 失败/0 忽略**，make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105094 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-mo_indexes-完整-15-列通配投影)。
- Limitations：`mo_indexes_wildcard_projection_subscope_accepted=true`、`mo_indexes_complete_15_column_projection_accepted=true` 仅接受单来源通配及既有过滤/标量子查询路径的 15 列投影；`full_mo_indexes_catalog_accepted=false`、`full_mo_catalog_support=false`、`system_table_wildcard_support=false`、`join_official_file_strict_accepted=false`、`ctas_follow_on_join_accepted=false`、`full_wire_metadata_verified=false`。固定 MO 的 CTAS LIMIT 只截断上游 batch，具体无序行集依赖 Go block/batch 物理扫描布局；当前 Rust 行式 redb 路径没有同构布局，本块未改行序或 tie 语义。subquery、rightjoin/fullouterjoin 未重跑；既有 JOIN 流式、数值赋值、CTAS、SOME/ANY、WHERE/HAVING、IN/UNION/REAL 子范围未改。未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — 子 JOIN 与派生表探测侧流式

- Added/Changed：对照固定 MO `hashbuild/build.go::build`、`hashjoin/join.go::Call` 和 `loopjoin/join.go::Call`，`join.rs::execute_node` 改为每个节点仅物化有界 build 侧，probe 侧子 JOIN 通过 `RowVisitor` 逐行接入父哈希桶或嵌套循环，保留 RIGHT 建左探右、FULL matched 补行、残差复验和父子共享候选预算。`scan_with` 直接转发叶来源并传播停止，派生执行器自身有界结果不变，但去掉 JOIN 的第二次 4 MiB 收集；APPLY 保留原收集包装。无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `8541b50f…` 串行回放未改 `join/join.sql` **177 成功/3 失败/0 官方忽略**、`subquery/subquery-with-in.sql` **706/8/21**，两份成功及失败日志均与 `dd72825…` 逐字一致，新增成功 0、丢失成功 0、新增失败 0；第 176–178、187–188、199、203 行保持成功，第 192、200/201 行及 subquery 原 8 条不变。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。定向 Rust **37 通过/0 失败/0 忽略**，定向 Clippy、make build、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、105033 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-子-join-与派生表探测侧流式)。
- Limitations：`bounded_nested_join_probe_streaming_subscope_accepted=true`、`bounded_derived_join_probe_streaming_subscope_accepted=true` 仅接受有界 build、流式 probe 子范围；`nested_join_fully_streaming_accepted=false`、`join_streaming_spill_accepted=false`。build 侧、派生执行器结果、哈希构建、聚合状态和客户端结果仍受原预算；CTAS 后续结果、完整 mo_indexes、subquery 原 8 条、完整 JOIN/派生表和 wire 未验收。既有最终 JOIN 聚合/Top-N、数值赋值、CTAS、SOME/ANY、WHERE/HAVING、IN/UNION/REAL 子范围保持。未跑 make check、1009、历史长清单、rightjoin/fullouterjoin 或其他已交付 SQL 子块；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — JOIN 最终产出流式聚合与有界 Top-N

- Added/Changed：对照固定 MO `hashbuild/build.go`、`hashjoin/join.go`、`loopjoin/join.go`、`top/top.go` 和 `limit/limit.go`，`join.rs::execute_node` 以 `RowVisitor` 逐行产出最终 JOIN，接入 `aggregate.rs::execute_with` 和 `query.rs::select_rows_with` 的流式聚合、既有定容 BinaryHeap Top-N 及 LIMIT 提前停止。保留哈希/嵌套循环、残差复验、外连接补行、APPLY、子节点物化输入和候选预算；移除失去调用方的物化包装。无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `b4acd343…` 串行回放未改 `join/join.sql` **177 成功/3 失败/0 官方忽略**，成功日志逐字一致，新增成功 0、丢失成功 0、新增失败 0；第 192 行不变，第 200/201 行从 JOIN 中间物化预算错误改分类为 CTAS 物理行序导致的结果/元数据差，仍保留失败。`subquery/subquery-with-in.sql` **706/8/21**，成功及失败日志逐字一致。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。定向 Rust **36 通过/0 失败/0 忽略**，定向 Clippy、make build、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、104905 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-join-最终产出流式聚合与有界-top-n)。
- Limitations：`bounded_join_output_streaming_subscope_accepted=true`、`bounded_join_streaming_aggregation_subscope_accepted=true`、`bounded_join_top_n_streaming_subscope_accepted=true`、`join_limit_early_stop_subscope_accepted=true` 仅指最终 JOIN 到 COUNT/分组聚合、ORDER BY+LIMIT/OFFSET 和无排序 LIMIT 的有界子范围。叶子/子 JOIN 输入、哈希构建、聚合状态和结果仍受原预算；全管线流式、通用 spill、完整 JOIN 和 wire 未验收。官方第 200/201 行 CTAS 无序扫描结果差及第 192 行完整 mo_indexes 通配保持缺口，`ctas_follow_on_join_accepted=false`。既有数值赋值、CTAS、SOME/ANY、WHERE/HAVING、IN/UNION/REAL 子范围保持。未跑 make check、1009、历史长清单、rightjoin/fullouterjoin 或其他已交付 SQL 子块；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — 数值除法/取余结果的整数目标列共同转换

- Added/Changed：对照固定 MO `bind_insert.go::initInsertReplaceStmt`、`build_constraint_util.go::forceCastExpr` 和 `func_cast.go::{floatToInteger,overflowForNumericToNumeric}`，在 `schema.rs::coerce` 的 VALUES、INSERT SELECT、UPDATE 共同写入边界，将有限 `Cell::Float` 复用到现有 `numeric_cast::cast`，按目标整数类型有符号舍入并检查范围及负值无符号。保留现有 Float `/`、浮点 `%` 执行和结果元数据，无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `fa16b07f…` 串行回放未改 `join/join.sql` **177 成功/3 失败/0 官方忽略**，第 176–178 行恢复，新增成功 3 条、丢失成功 0 条、新增失败 0 条；第 192、200、201 行失败字段逐字不变。`subquery/subquery-with-in.sql` **706/8/21**，成功及失败日志逐字一致。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。定向 Rust **21 通过/0 失败/2 个既有条件忽略**，定向 Clippy、make build、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、104832 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-数值除法取余结果的整数目标列共同转换)。
- Limitations：`bounded_numeric_division_insert_assignment_subscope_accepted=true`、`division_remainder_integer_target_assignment_accepted=true` 仅指现有有限浮点结果到整数目标列的 CAST 子范围。通用 DECIMAL 除法、完整 MO 算术类型提升、完整隐式转换、非有限值和完整数值 wire 未验收。JOIN 第 192 行完整 mo_indexes 通配及第 200/201 行 4 MiB 中间物化预算保持缺口；subquery 原 8 条诊断、括号 UNION、二级索引预算/级联和 mo_ctl 保持。既有 CTAS、SOME/ANY、WHERE/HAVING、量化 IN、epoch 比较、括号 IN、REAL、DML IN、UNION 和独立/相关 IN 子范围保持。未跑 make check、1009、历史长清单、rightjoin/fullouterjoin 或其他已交付 SQL 子块；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — CTAS SELECT 子句（含 LIMIT/OFFSET）与 Schema 推导

- Added/Changed：对照固定 MO `tree/create.go::CreateTable`、`build_ddl.go::{genAsSelectCols,buildTableDefs}` 和 `compile/ddl.go::Scope.CreateTable`，在 `sql.rs` 保留 CTAS 的完整 AS 查询并复用 SELECT 形状校验；`insert_select.rs` 在同一事务 View 推导 Schema、绑定并物化来源，`schema.rs` 校验列数和重名，`Command::Create` 仅携带执行期 Schema。`write.rs` 建表后构造内部 INSERT，复用现有类型转换、索引、约束和原子提交；`query.rs` 为通配及未限定直接列传播 nullable/default/float display。覆盖 WHERE/ORDER BY/LIMIT/OFFSET、空结果、prepare、临时表及事务回滚，无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `11e77ad7…` 串行回放未改 `join/join.sql` **174 成功/6 失败/0 官方忽略**，第 199 行 CTAS 和第 203 行 DROP 成功，新增成功 2 条、丢失成功 0 条、新增失败 0 条；第 176–178、192 行失败字段逐字不变，第 200/201 行仍由既有 JOIN 4 MiB 中间物化预算拒绝。`subquery/subquery-with-in.sql` **706/8/21**，成功及失败日志逐字一致。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。`insert_select` **6/6**、定向 Clippy、make build、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、104709 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-ctas-select-子句含-limitoffset与-schema-推导)。
- Limitations：`bounded_ctas_query_clause_subscope_accepted=true`、`ctas_limit_offset_query_clause_accepted=true`、`ctas_schema_inference_subscope_accepted=true`、`ctas_direct_column_default_inheritance_subscope_accepted=true` 仅指现有直接 SELECT 能力内的 CTAS 子范围。显式列定义/约束、集合操作来源、限定直接列默认值继承、完整 CTAS 类型/约束、无序扫描物理行序一致和后续大结果 JOIN 未验收；`full_ctas_support=false`、`ctas_follow_on_join_accepted=false`，完整 JOIN、子查询和 wire 未验收。既有 SOME/ANY、WHERE/HAVING、量化 IN、epoch 比较、括号 IN、REAL、DML IN、UNION 和独立/相关 IN 语义保持。数值 INSERT、完整 mo_indexes、诊断、括号 UNION、spill、事务隔离与锁、协议及持久恢复保持缺口。未跑 make check、1009、历史长清单、rightjoin/fullouterjoin 或其他已交付 SQL 子块；未修改官方输入/tester/comparator，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — SOME/ANY 量化比较与 WHERE/HAVING 聚合语义前置校验

- Added/Changed：对照固定 MO `flatten_subquery.go::{flattenSubquery,generateRowComparison}`、`where_binder.go::BindAggFunc` 和 `having_binder.go::BindColRef`，在 `bind.rs`/`expr.rs` 接入标量 SOME/ANY 的六种比较及三态 NULL、空集、NOT、独立/相关子查询和 prepare/execute。`context.rs` 复用现有 Subqueries 边界，`engine/subquery.rs` 的等值 ANY 直接走 IN 哈希/MARK，其余比较复用物化 rows 和原比较预算；`aggregate.rs` 在当前查询 WHERE 上先于参数及相关列绑定拒绝聚合，嵌套子查询各自校验，HAVING 继续复用既有 GROUP BY 列检查。无新执行器、依赖、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `03b99395…` 串行回放未改 `subquery/subquery-with-in.sql` **706 成功/8 失败/21 官方忽略**，第 746–753、944、952 行直接成功，新增成功 10 条、丢失成功 0 条、新增失败 0 条，其余失败字段逐字一致。`join/join.sql` **172/8/0**，成功及失败日志逐字一致，第 187–188 行共享 IN 保持。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。两项新增及八项既有 IN 守护、REAL 各 1 项通过，`aggregate` **10/10**；make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104476 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-someany-量化比较与-wherehaving-聚合语义前置校验)。
- Limitations：`bounded_any_some_scalar_quantified_comparison_accepted=true`、`any_some_quantified_comparison_accepted=true` 仅指本块有界标量子范围，已验证 INT 及现有比较路径；`where_aggregate_semantic_validation_accepted=true`、`having_group_column_semantics_subscope_accepted=true`。行值 ANY、ALL、完整量化类型系统、完整 HAVING/诊断、两文件合范围、子查询、JOIN、DML、REAL、UNION 和 wire 未验收。括号 UNION、通配符文案、CTAS、其他 JOIN 类别、spill、事务隔离与锁、协议及持久恢复保持缺口。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不计入本块。lib+predicate_subqueries+scalar_float+aggregate 的 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — IN 量化左操作数形状与 epoch 时间数值比较对齐

- Added/Changed：对照固定 MO `flatten_subquery.go::flattenSubquery/generateRowComparison`、`type_check.go::fixedTypeCastRule1` 和 `datetime.go/timestamp.go` 的 epoch 微秒规则，在 `bind.rs` 对 IN 左操作数中的 Subquery/Exists/InSubquery 统一拒绝，并开放整数/DECIMAL 与 DATETIME/TIMESTAMP 的双向标量及行值比较。`expr.rs` 复用现有时间主键微秒和 DECIMAL 比较；`engine/subquery.rs` 的 MARK、物化、哈希回退、OuterScope、事务 View 和预算不变，无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `e085fa80…` 串行回放未改 `subquery/subquery-with-in.sql` **696 成功/18 失败/21 官方忽略**，第 339、624、634 行直接成功，新增成功 3 条、丢失成功 0 条、新增失败 0 条，其余失败字段逐字一致。`join/join.sql` **172/8/0**，成功及失败日志逐字一致，第 187–188 行共享 IN 保持。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。八项 IN 相关守护及 REAL 各 1 项通过；make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104162 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-in-量化左操作数形状与-epoch-时间数值比较对齐)。
- Limitations：`quantified_in_left_operand_shape_accepted=true`、`in_epoch_temporal_numeric_comparison_accepted=true`，既有括号 IN、REAL 声明、DML IN、UNION 对齐、独立/相关 IN 子范围保持接受；完整 IN 类型系统、ANY/SOME/ALL、两文件合范围、子查询、JOIN、DML、REAL、UNION 和 wire 未验收。DATE/TIME/浮点组合、HAVING 与诊断、括号 UNION、CTAS、其他 JOIN 类别、spill、事务隔离与锁、协议及持久恢复保持缺口。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不计入本块。lib+predicate_subqueries+scalar_float 的 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — 多层括号标量 IN/NOT IN 子查询形状归一

- Added/Changed：对照固定 MO `mysql_sql.y::select_with_parens/col_tuple` 的递归 `ParenSelect` 与 `base_binder.go::baseBindSubquery`，在 `sql.rs::Bind::pre_visit_expr` 归一 sqlparser 0.53 的括号差异：`IN ((SELECT ...))` 的单元素 `InList(Subquery)` 及更深 `Nested` 链恢复为 `InSubquery`，保留左表达式与 `negated`。普通括号值和多元素列表不变；执行继续复用 `engine/subquery.rs` 的物化缓存、MARK 三态、独立哈希、OuterScope、事务 View 和预算，无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `bf843880…` 串行回放未改 `subquery/subquery-with-in.sql` **693 成功/21 失败/21 官方忽略**，相对紧邻候选第 1071、1072、1082、1083、1085、1086 行直接成功，新增成功 6 条、丢失成功 0 条、新增失败 0 条，其余失败字段逐字一致。`join/join.sql` **172/8/0**，成功及失败日志逐字一致，第 187–188 行共享 IN 保持。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。新增形状、相关 IN、UNION IN、单列哈希、行值 MARK、DML IN 和 REAL 各 1 项定向守护通过；make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104030 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-多层括号标量-innot-in-子查询形状归一)。
- Limitations：`nested_parenthesized_scalar_in_shape_accepted=true`，既有 REAL 声明、DML IN、UNION 对齐、独立/相关 IN 子范围保持接受；两文件合范围、完整子查询、JOIN、DML、REAL、UNION 和 wire 未验收。第 553 行括号 UNION 解析、IN 比较类型扩展、ANY/SOME、HAVING 与诊断、1123/1124、其他 JOIN 类别、spill、事务隔离与锁、协议及持久恢复保持缺口。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不计入本块。lib+predicate_subqueries+scalar_float 的 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — REAL → DOUBLE 容器类型声明共同机制

- Added/Changed：对照固定 MO `mysql_sql.y::column_type(REAL float_length_opt)` 的 `Width=64`、`MYSQL_TYPE_DOUBLE` 与显示参数规则，在 `schema.rs` 将普通 REAL 和 REAL(M,D) 接入现有 DOUBLE 的 `Kind::Float`、`FloatDisplay`、赋值及持久路径；`sql.rs` 复用 FLOAT/DOUBLE 的 DDL 声明参数归一化，`numeric_cast.rs` 既有 REAL→FLOAT CAST 不变。写入、行值 IN、哈希、UNION、视图和重开均复用原 owner；无新 Cell/Kind、依赖、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `9fbf8c5d…` 串行回放未改 `subquery/subquery-with-in.sql` **687 成功/27 失败/21 官方忽略**，相对紧邻候选第 290 行 REAL 建表直接成功，第 291–300、302 行共 11 条缺表级联恢复；新增成功 12 条、丢失成功 0 条、新增失败 0 条，其余失败字段逐字一致。`join/join.sql` **172/8/0**，成功及失败日志逐字一致，第 187–188 行共享 IN 保持。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。`scalar_float` **3/3**、固定浮点守护 **1/1** 通过；release build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、103948 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-real--double-容器类型声明共同机制)。
- Limitations：`real_double_alias_subscope_accepted=true`、`real_column_declaration_accepted=true`、`real_float_display_declaration_accepted=true`；完整 REAL 语义、类型系统、两文件合范围、DML、子查询、JOIN、派生表和 wire 未验收。IN 比较类型扩展、ANY/SOME、双重括号、诊断、其他 JOIN 类别、spill、事务隔离与锁、协议及持久恢复保持缺口。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不计入本块。lib+scalar_float 的 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`；insert_function 目标另允许其既有 `unused_imports` 与十进制舍入夹具的 `approx_constant`，未运行 `--all-targets`。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — UPDATE/DELETE IN/NOT IN 子查询共同机制

- Added/Changed：对照固定 MO `bind_update.go::bindUpdate`、`bind_delete.go::bindDelete` 将目标列和原 WHERE 交给 SELECT 绑定的机制，在既有行式写入上开放 UPDATE/DELETE 外层谓词中的独立及相关 IN/NOT IN 子查询。`relation_bind.rs` 将目标表名/别名映射成 `OuterColumn`，visitor 仅放行 IN 子查询；`write.rs` 共用 prepare/execute 校验，`engine.rs` 在持久 prepare、临时目标、显式事务和自动提交路径注入同一 `engine/subquery.rs` 执行器。复用物化缓存、OuterScope、MARK 三态、独立哈希、事务 View、鉴权、取消和预算；SET 标量子查询、外层 EXISTS/标量子查询、INSERT VALUES 及 LIMIT 边界不变。无新依赖、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `e22f2639…` 串行回放未改 `subquery/subquery-with-in.sql` **675 成功/39 失败/21 官方忽略**，相对紧邻候选第 651、653 行 UPDATE/DELETE 直接成功，第 652、654 行结果级联恢复，新增成功 4 条、新增失败 0 条，其余失败字段逐字一致。`join/join.sql` **172/8/0**，成功/失败日志逐字不变，第 187–188 行共享 IN 保持；两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。新增 DML IN 2 项、JOIN 9 项和 relation binding 2 项守护通过；完整 `predicate_subqueries` 为 **14 通过、3 失败**，失败为 EXISTS UNION 列数错误及两处 `rows_v1` 嵌套打开，本块未扩围修复。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、103880 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-updatedelete-innot-in-子查询共同机制)。
- Limitations：`bounded_update_delete_in_subquery_subscope_accepted=true`，既有 UNION 对齐、独立单列/行值 IN 和相关外层引用子范围保持接受；两文件合范围、完整 DML/子查询/JOIN/派生表和完整 wire 未验收。IN 比较类型扩展、ANY/SOME、REAL、诊断、双重括号标量 IN、CTAS、完整 mo_indexes、spill、事务隔离与锁、协议及持久恢复保持缺口。rightjoin/fullouterjoin 未重跑；定向 lib/test 使用 `-D warnings` 并仅允许未改的 `sql.rs collapsible_if` 后通过，未运行 `--all-targets` 严格门禁。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。


### 2026-11-15 — UNION 分支共同类型对齐

- Added/Changed：对照固定 MO `query_builder.go::buildUnion`、`utils.go::getUnionSelects`、`coalesceCheck/coalesceDecimalResult` 和 `colexec/unionall`，在既有 `engine/derived_query.rs` 行式递归 UNION 中检查分支列数、推导共同 `Kind` 并按列转换值。相同类型、NULL、既有整数/浮点、DECIMAL+整数及文本/数值子范围复用原转换 owner；首分支列名保持，nullable 合并。`sql.rs::bare_query` 展开括号 SELECT 并保留其内部 ORDER/LIMIT。未移植 MO 计划树或向量算子，未改相关/独立 IN 的 OuterScope、MARK 或哈希缓存；无新依赖、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `444a0177…` 串行回放未改 `subquery/subquery-with-in.sql` **671 成功/43 失败/21 官方忽略**，相对紧邻候选 10 条新增成功、0 条新增失败；原 11 条 UNION 类别中 9 条 TEXT 形状拒绝和 1 条括号 SELECT 分支拒绝通过，第 553 行双重括号解析边界保留。`join/join.sql` **172/8/0**，失败字段及整个成功日志逐字一致，第 187–188 行共享 IN 守护保持。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。新增 UNION 2 项、相关 2 项、独立行值 2 项、单列 IN 3 项、JOIN 9 项及文本/权限守护通过；完整 `predicate_subqueries` 为 **12 通过、3 失败**，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、103615 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-union-分支共同类型对齐)。
- Limitations：`bounded_union_branch_type_alignment_subscope_accepted=true`、`parenthesized_select_union_branch_accepted=true`，既有独立/相关子查询子范围保持接受；两文件合范围、完整 UNION/子查询/JOIN/派生表和完整 wire 未验收。DECIMAL 与浮点混合、混合有符号/无符号整数、超过 65 位的 DECIMAL 对齐、双重括号标量 IN、VALUES 和其他集合操作保持边界；REAL、诊断、表达式混合桶、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复保持缺口。rightjoin/fullouterjoin 未重跑；定向 lib/test 使用 `-D warnings` 并仅允许未改的 `sql.rs collapsible_if` 后通过，未运行 `--all-targets` 严格门禁。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — 相关子查询外层引用共同机制

- Added/Changed：对照固定 MO `base_binder.go::baseBindColRef/baseBindSubquery` 的 parent/`CorrColRef` 绑定、`flatten_subquery.go` 的相关谓词改写及 `having_binder.go` 分组约束，在既有 `engine/subquery.rs` 上增加外层作用域链和按外层行求值。本地列优先，限定/未限定引用逐层向外解析并标记经过的子查询 frame；相关条目逐行重绑定，禁止复用 rows/EXISTS/MARK 索引，独立条目继续复用原单列/行值缓存。派生表外层谓词可引用其输出，派生表内部保持非 LATERAL 隔离；HAVING 不豁免外层列。原事务 View、逐来源鉴权、取消、4 MiB 物化/哈希及比较预算保持，无新依赖、ABI、wire、spill 或格式变化，最大格式 v66。
- Validation：同一最终 `b1cc3765…` 串行回放未改 `subquery/subquery-with-in.sql` **661 成功/53 失败/21 官方忽略**，相对紧邻候选 59 条新增成功、0 条新增失败：原 58 条相关拒绝中 50 条直接通过、8 条仍由 UNION 或双重括号标量 IN 阻断，另有 9 条未限定外层名称错误通过；改分类但未通过的 14 条不计收益。`join/join.sql` **172/8/0** 保持，失败字段及成功日志逐字一致。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。新增 2 项相关窄测、独立行值 2 项、单列 IN 3 项及 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 **10 通过、3 失败**，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、103268 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-相关子查询外层引用共同机制)。
- Limitations：`bounded_correlated_outer_reference_subscope_accepted=true`，既有独立单列/行值 IN 子范围保持接受；两文件合范围、完整子查询/JOIN/派生表和完整 wire 未验收。通用 UNION、双重括号标量 IN、LATERAL/相关派生表、REAL、完整错误诊断、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复保持缺口。rightjoin/fullouterjoin 未重跑；定向 lib/test 使用 `-D warnings` 并仅允许未改的 `sql.rs:900 collapsible_if` 后通过，未运行 `--all-targets` 严格门禁。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — 独立行值 IN/NOT IN 共同机制

- Added/Changed：对照固定 MO `flatten_subquery.go::generateRowComparison/insertMarkJoin` 与 loopjoin MARK 三态，在既有子查询物化缓存上增加独立行值逐列比较和 `HashMap<Vec<aggregate::Key>, Vec<usize>>` 复合键探测。任一列确定不等优先于其他列 NULL；无确定不等且存在 UNKNOWN 比较时整行为 UNKNOWN，匹配优先于 NULL，NOT IN 只否定最终非 NULL MARK。含 NULL 右行保留残差复验，不兼容类型回退原扫描和比较预算；单列键路径、4 MiB 物化/哈希累计上限、取消、事务 View 和逐来源鉴权保持。无新依赖、ABI、wire、spill 或存储格式变化，最大格式 v66。
- Validation：同一最终 `72955c7c…` 串行回放未改 `subquery/subquery-with-in.sql` **602 成功/112 失败/21 官方忽略**，相对紧邻候选 36 条原行值拒绝转为成功、0 条新增失败，另 27 条仍由相关引用、REAL 级联、名称绑定或类型边界阻断；`join/join.sql` **172/8/0** 保持，8 条失败字段及成功日志与上一候选一致。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。新增 2 项行值窄测、单列 IN 3 项及 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 **8 通过、3 失败**，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、102756 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-独立行值-innot-in-共同机制)。
- Limitations：`bounded_independent_row_valued_in_mark_hash_subscope_accepted=true`，两文件合范围、相关外层引用、完整子查询/JOIN/派生表和完整 wire 未验收。通用 UNION、REAL、名称绑定扩展、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复保持缺口。rightjoin/fullouterjoin 未重跑，严格 `-D warnings` 未重跑，定向 Clippy 仅允许未改的 `sql.rs:900 collapsible_if`。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — 独立单列 IN/NOT IN 子查询有界哈希 MARK Probe

- Added/Changed：对照固定 MO 子查询 MARK 改写及 hashjoin/loopjoin Build/Probe，在既有每查询物化缓存上建立一次 `HashMap<aggregate::Key, Vec<usize>>`，记录 `has_null`，桶内继续原比较复验。空集、匹配优先于 NULL、未命中 UNKNOWN 和 null-only 语义保持；整数、有限浮点、文本、二进制和同表示时间类型使用可证明兼容的 typed key，DECIMAL 等不安全表示保留原扫描及比较预算。哈希构建另有 4 MiB 累计上限和取消检查，无新依赖、ABI、wire、spill 或持久格式变化。
- Validation：同一最终 `52fa6603…` 串行回放未改 `join/join.sql` **172 成功/8 失败/0 官方忽略**，原第 187–188 行进入成功日志，其余失败字段与上一候选一致；`subquery/subquery-with-in.sql` **566/148/21**，整文件仍未通过。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。新增 3 项窄测与 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 6 通过、3 失败，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、102466 行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-独立单列-innot-in-子查询有界哈希-mark-probe)。
- Limitations：`bounded_independent_single_column_in_mark_hash_subscope_accepted=true`，两文件合范围、完整子查询/JOIN/派生表和完整 wire 未验收。相关/行值/多列子查询、通用 UNION、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复保持缺口。subquery 与 11 月 13 日历史日志的成功 SQL 多重集差异不归因于本块；rightjoin/fullouterjoin 未重跑。严格 `-D warnings` 未重跑，定向 Clippy 仅允许未改的 `sql.rs:900 collapsible_if`。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — JOIN 等值哈希候选工作路径

- Added/Changed：对照固定 MO `extraJoinConditions/constructHashJoin`、hashbuild 和 hashjoin，在现有行式 Node 树为可证明同键表示的 AND 跨侧直接列等值增加有界哈希 Build/Probe。RIGHT 建左探右，其余建右探左，bucket 保持原始行序，NULL 键跳过，完整 ON 逐候选复验；不兼容类型及非等值条件保留嵌套循环。复用 typed `aggregate::Key`、标准库 `HashMap`、候选/输出预算、取消和 FULL 补行，无新依赖、ABI、wire、spill 或持久格式变化。
- Validation：同一最终 `85e5a953…` 串行回放三份未改官方原文件，均为 0 官方忽略、0 异常、0 未执行、0 解析诊断和 0 基础设施错误。`join/fullouterjoin.sql` **90 成功/0 失败**、整文件严格完整通过；`join/join.sql` **170/10**，原第 185–186 行 LEFT/RIGHT 大表等值连接成功，其余失败分类不变；`join/rightjoin.sql` **16/0** 保持严格完整通过。9 项 Rust 守护通过，release build、fmt、inventory、定向 Clippy 和 diff check 通过；inventory 为 408 个代码文件、102206 物理行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-join-等值哈希候选工作路径)。
- Limitations：`bounded_equi_hash_join_subscope_accepted=true`，三文件合范围、完整 JOIN/派生表和完整 wire 未验收。一般大结果、spill、子查询预算、CTAS、完整 mo_indexes 通配列、NestedJoin alias、LATERAL/相关派生表和其他表达式类别保持缺口。严格库 Clippy 仍只在未改的 `sql.rs:900 collapsible_if` 退出 101。未跑 make check、1009、历史长清单、leftjoin、from-subquery 或其他已交付 SQL 子块；三份结果不加总，未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — USING/NATURAL 列合并与绑定

- Added/Changed：对照固定 MO `mysql_sql.y`、`tree/select.go`、`buildJoinTable` 和 `addUsingCol/doUnfoldStar`，在现有递归 Node 树实现 USING 左右存在/歧义检查及 NATURAL 公共列复用。FULL 以 COALESCE 顺序合并并传播嵌套臂，RIGHT 选右侧，INNER/LEFT 选左侧并保留选定侧既有臂；未限定列、过滤、分组、排序和 `*` 共用节点绑定，限定列保留物理侧，通配递归恢复 sibling 分支。复用既有 View、逐对象授权、预算、取消和 `execute_node`，无新依赖、ABI、wire 或持久格式变化。
- Validation：同一最终 `c24515fc…` 串行回放三份未改官方原文件，均为 0 官方忽略、0 异常、0 未执行、0 解析诊断和 0 基础设施错误。`join/fullouterjoin.sql` **89 成功/1 失败**，15 条 USING/NATURAL 目标全部成功，仅剩候选对预算；`join/join.sql` **168/12** 且错误逐字节不变，`join/rightjoin.sql` **16/0** 整文件严格完整通过。8 项 Rust 守护通过，release build、fmt、inventory 和 diff check 通过；inventory 为 408 个代码文件、101919 物理行。[逐行结果与审计](docs/mo-regression.md#2026-11-15-usingnatural-列合并与绑定)。
- Limitations：`using_natural_column_binding_subscope_accepted=true`，三文件合范围、完整 JOIN/派生表和完整 wire 未验收。预算/大结果、NestedJoin alias、LATERAL/相关派生表、多来源持久视图、通用 EXPLAIN、CTAS、完整 mo_indexes 通配列及既有表达式类别保留。严格库 Clippy 仍只在未改的 `sql.rs:900 collapsible_if` 失败，本块测试在单独允许该既有 lint 后通过。未跑 make check、1009、历史长清单、leftjoin、from-subquery 或其他已交付 SQL 子块；三份结果不加总，未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-15 — 递归 FROM 来源树与逗号/JOIN 统一绑定

- Added/Changed：对照固定 MO `query_builder.go::buildTable/buildJoinTable` 与 MySQL grammar，复用 sqlparser 0.53 的 `TableWithJoins/NestedJoin`，在 `sql.rs` 递归校验和展开叶来源，在 `join.rs` 以带叶区间、子树列宽和局部 ON 的 Node 树执行括号 JOIN、嵌套左右来源及逗号/JOIN 混用。外连接按子树宽度补 NULL，扁平叶列表继续服务逐对象授权、系统目录和派生分派；嵌套表函数识别同步递归化。无新依赖、ABI、wire 或持久格式变化。
- Validation：同一最终 `0ea6a723…` 串行回放五份未改官方原文件，均为 0 官方忽略、0 异常、0 未执行、0 解析诊断和 0 基础设施错误。`join/join.sql` **168 成功/12 失败**，`join/fullouterjoin.sql` **74/16**，`join/leftjoin.sql` **51/17**，`join/rightjoin.sql` **16/0** 整文件严格完整通过，`subquery/from-subquery.sql` **73/2**。28 项 Rust 守护通过，release build、fmt、inventory 和 diff check 通过；inventory 为 408 个代码文件、101382 物理行。[逐文件结果与审计](docs/mo-regression.md#2026-11-15-递归-from-来源树与逗号join-统一绑定)。
- Limitations：仅接受递归来源树子范围，五文件合范围、完整 JOIN/派生表和完整 wire 未验收。USING/NATURAL、LATERAL/相关派生表、多来源持久视图、通用 EXPLAIN、预算/大结果、CTAS、完整 mo_indexes 通配列及既有表达式缺口保留；fullouterjoin 五条嵌套 USING 仅推进到约束校验诊断。严格库 Clippy 在本块未改的 `sql.rs:900 collapsible_if` 失败，本块测试在单独允许该既有 lint 后通过，不声明严格 Clippy 全通过。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；五份结果不加总，未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-14 — DROP/ADD PRIMARY 原子主键替换

- Added/Fixed：对照固定 MO `build_alter_add_primarykey.go`、`build_alter_add_column.go` 和 copy 前预检，支持有序 `DROP PRIMARY KEY, ADD PRIMARY KEY (...)`，复用现有主键校验、类型化行键、二级索引重建和 redb 单事务原子提交。DROP COLUMN 删除复合主键成员时保留剩余主键并检查剩余键重复；SHOW/mo_indexes 同源更新。无新依赖或存储字段，最大格式保持 v66，reader gate 不变。
- Validation：同一最终 `96ed07b1…` 串行回放四份未改官方原文件，均为 0 官方忽略、0 异常、0 未执行、0 解析诊断和 0 基础设施错误。`secondary_index_alter.sql` **58 成功/0 失败**，`primary_key_transfer.sql` **33/0**，`secondary_index_create.sql` **66/0**，三份整文件严格完整通过；`index_metadata.sql` **86/3**，仅剩 FULLTEXT 及级联。17 项 Rust 集成守护和 1 项故障恢复矩阵通过，1 个 v58 reader 条件测试未运行；release build、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、101079 物理行。[逐文件结果与审计](docs/mo-regression.md#2026-11-14-dropadd-primary-原子主键替换)。
- Limitations：仅接受上述有序双操作，完整 ALTER 和主键/索引 DDL 未验收。create_index 与 join 未重跑，四份结果不加总，SHOW/目录级联不计独立收益。严格 Clippy 在本块未改的 `sql.rs:900` 和 `string_functions.rs` 测试模块布局上失败，未做无关清理或抑制。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-14 — 索引选项共同绑定（COMMENT / USING BTREE）

- Added/Changed：对照固定 MO `tree.Index/IndexOption`、`buildRegularSecondaryIndexDef`、`genInsertMOIndexesSql` 和 `ConstructCreateTableSQL`，将 CREATE INDEX、表内 INDEX/UNIQUE 及单操作 ALTER ADD 的索引 COMMENT 和 USING BTREE 沿同一 sidecar → Command → `Schema.indexes` 路径绑定。现有 `mo_indexes`、statistics、SHOW CREATE 和 SHOW INDEX 复用该来源；COMMENT 与列注释分离，BTREE 持久化为 `btree`，非法算法及未知选项继续拒绝。Index JSON 新字段可缺省，最大格式保持 v66，行键、对象 ID 和 v65/v66 reader gate 不变。
- Validation：同一最终 `3785ef0b…` 串行回放六份未改官方原文件，全部 0 官方忽略、0 异常、0 未执行、0 解析诊断和 0 基础设施错误。`index_metadata.sql` 为 **86 成功/3 失败**，`create_index.sql` **98/5**，`secondary_index_create.sql` **66/0**，`secondary_index_alter.sql` **54/4**，`primary_key_transfer.sql` **33/0**，`join/join.sql` **166/14**；secondary_index_create 与 primary_key_transfer 整文件严格完整通过。最终 10 个 Rust 集成套件及词法单测共 **41 通过、3 个旧 reader 条件忽略**，release build、严格 Clippy、fmt、inventory 和 diff check 通过；inventory 为 408 个代码文件、100781 物理行。[逐文件结果与审计](docs/mo-regression.md#2026-11-14-索引选项共同绑定comment--using-btree)。
- Limitations：`index_options_common_binding_subscope_accepted=true`、`index_comment_binding_subscope_accepted=true`、`using_btree_index_option_subscope_accepted=true`；六文件合范围、完整索引选项和完整系统目录未验收。FULLTEXT、其他算法、PRIMARY KEY COMMENT、INVISIBLE、多操作 ALTER、会话变量/PREPARE 及既有 JOIN/CTAS/预算缺口保留；重复索引诊断没有独立扩展，级联行不计独立收益，不加总六份结果或推算完成率。未跑 make check、1009、历史长清单、其他已交付 SQL 子块或旧 reader 条件测试；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-14 — 持久数字关系 ID + mo_catalog 系统表 JOIN

- Added/Changed：对照固定 MO `pkg/catalog/{types.go,tuplesGen.go,catalog.go}`、`pkg/frontend/predefined.go`、`pkg/sql/compile/{util.go,ddl.go}` 与 `pkg/util/sysview/predefined.go`，在事务内为数据库、表、主键和二级索引分配持久数字 ID，打开引擎时校验并回填旧目录；复用现有 `Schema.primary/indexes/fields` 投影 `mo_indexes/mo_tables/mo_columns`，支持逐来源鉴权 JOIN，并提供有界 18 列 `information_schema.statistics`。首个新 ID 为 101，最大格式保持 v66，行键及 v65/v66 reader gate 不变，无新依赖或 ABI 变化。
- Validation：同一最终 `e5bf08f4…` 串行回放六份未改官方原文件，全部 0 官方忽略、0 异常、0 未执行、0 解析诊断和 0 基础设施错误。`index_metadata.sql` 为 **71 成功/18 失败**，`secondary_index_create.sql` **62/4**，`secondary_index_alter.sql` **54/4**，`create_index.sql` **82/21**，`primary_key_transfer.sql` **33/0**，`join/join.sql` **166/14**；仅 primary_key_transfer 整文件严格完整通过。最终 8 个 Rust 套件 **36 通过、3 个旧 reader 条件忽略**，release build、严格 Clippy、fmt、inventory 和 diff check 通过；inventory 为 407 个代码文件、100168 物理行。[逐文件结果与审计](docs/mo-regression.md#2026-11-14-持久数字关系-id--mo_catalog-系统表-join)。
- Limitations：`persistent_numeric_object_ids_subscope_accepted=true`、`system_catalog_join_subscope_accepted=true`、`information_schema_statistics_subscope_accepted=true`；六文件合范围及完整 mo_catalog/mo_columns/mo_indexes/information_schema/statistics 未验收。`mo_columns` 仅有界 8 字段，隐藏行身份、单表完整通配、目录写入和统计基数估计未实现。COMMENT、USING BTREE、FULLTEXT、多操作 ALTER、会话变量/PREPARE 和重复索引诊断保持缺口；级联失败不算独立收益，不加总六份结果或推算完成率。未跑 make check、1009、历史长清单、其他已交付 SQL 子块或旧 reader 条件测试；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-14 — mo_indexes 单来源只读虚拟目录

- Added/Changed：对照固定 MO `pkg/frontend/predefined.go`、`pkg/sql/compile/util.go::genInsertMOIndexesSql` 和普通索引隐藏主键追加逻辑，复用同一事务 View 中的 `Schema.primary/indexes` 实时生成 `mo_catalog.mo_indexes`，覆盖 12 个真实可表示字段、PRIMARY/UNIQUE/MULTIPLE、组成列顺序、普通索引隐藏主键 alias、活动租户及 DDL 读己之写/回滚；无独立目录副本。普通目录 SELECT 不改变格式，首次 `mo_indexes` 表级授权初始化既有索引元数据并升级 v66 reader gate，v65 主键语义不变。
- Validation：同一最终 `2ffe59aa…` 串行回放六份未改官方原文件，全部 0 官方忽略、0 异常、0 未执行。`secondary_index_create.sql` 为 **62 成功/4 失败**，`secondary_index_alter.sql` **54/4**，`create_index.sql` **82/21**，`index_metadata.sql` **46/43**，`primary_key_transfer.sql` **33/0**，`join/join.sql` **166/14**；仅 primary_key_transfer 整文件严格完整通过。最终 10 项 Rust 守护通过，release build、严格库及本块测试 Clippy、fmt、inventory、diff check 通过；inventory 为 406 个代码文件、99241 物理行。[逐文件结果与审计](docs/mo-regression.md#2026-11-14-mo_indexes-单来源只读虚拟目录)。
- Limitations：`mo_indexes_single_source_subscope_accepted=true`，`selected_official_files_accepted=false`、`full_mo_indexes_catalog_accepted=false`。未伪造 `id/table_id/database_id`，系统表 JOIN 和通配 `SELECT *` 保持拒绝，Rust 没有可查询的隐藏二级索引表，`index_table_name` 返回 NULL。USING BTREE、DROP PRIMARY、多操作 ALTER、索引 COMMENT、`information_schema.statistics` 和 FULLTEXT 等失败保留；级联行不算独立收益，不加总六份结果或推算完成率。未跑 make check、1009、历史长清单或其他已交付 SQL 子块；未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-14 — VARCHAR/复合主键与索引 DDL 共同机制

- Added/Changed：CREATE 与 ALTER 共用主键列绑定，覆盖 VARCHAR、浮点、DECIMAL、BINARY 及复合主键，保留声明顺序、非空、唯一性、UPDATE、二级索引和目录语义；扩展主键使用无哈希类型化行键，最低存储格式升至 v65，旧单列数值主键保持旧行键。接入 `ADD CONSTRAINT PRIMARY KEY`、列级 `UNIQUE KEY` 和固定 MO 的 1068 多主键诊断。
- Validation：同一最终 `38787818…` 串行回放八份主键/索引 DDL 和三份指定 JOIN 回归；全部 0 官方忽略、0 异常、0 未执行。仅 `ddl/primary_key_transfer.sql` 以 **33/0** 严格完整通过，其余失败保留；最终 10 项 Rust 守护通过，含 ALTER 故障/崩溃恢复、v65 reader、DML 和索引。release build、严格库及本块测试 Clippy、fmt、inventory、diff check 通过；inventory 为 406 个代码文件、98922 物理行。[逐文件结果与审计](docs/mo-regression.md#2026-11-14-varchar复合主键与索引-ddl-共同机制)。
- Limitations：八份直接 DDL 与三份回归的合范围未验收，未把缺表级联算作独立收益。`mo_indexes` 虚拟目录、索引 COMMENT、DROP PRIMARY、多操作 ALTER、外部表和 UUID 仍未实现；视图 nullability 未随 ALTER ADD PRIMARY 同步。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，不推算文件数或完成率；无新依赖或 ABI 变化，未修改官方输入/tester，未触碰 MO 容器、数据或清理 target。

### 2026-11-14 — 非 LATERAL 派生来源 JOIN 共同机制

- Added：普通表与非 LATERAL 派生查询共用有界逗号、CROSS 及 ON 内外连接的来源绑定、准备和物化路径；各派生来源独立绑定输出 schema/列别名，合并可见来源后绑定 ON。无别名派生成员只参与非限定绑定和通配展开。复用同一事务 View、逐对象鉴权、取消及既有连接预算，通过执行回调保持内核模块无环；无新依赖、ABI 或持久格式变化。
- Validation：同一最终 `adbc4015…` 串行回放五份未改官方原文件，合计 **429 条、355 成功、74 失败、0 忽略、0 异常**；仅 `join/rightjoin.sql` 以 **16/0/0/0/0** 严格完整通过，其余四份失败保留，未执行、未报告、解析诊断和基础设施错误均为 0。最终 24 项 Rust 守护通过，release build、严格库 Clippy、fmt、inventory、diff check 通过；inventory 为 405 个代码文件、98197 行。
- Limitations：本块接受有界派生 JOIN 子范围，五文件合范围及完整 JOIN/派生表能力未验收。剩余失败涉及主键及级联、CTAS/EXPLAIN、USING/NATURAL、括号连接来源、mo_ctl、表达式和既有候选对预算；LATERAL、相关派生表、混用逗号与 JOIN、多来源持久视图仍拒绝。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，不推算修复收益或完成率。[逐文件与审计](docs/mo-regression.md#2026-11-14-非-lateral-派生来源-join-共同机制)。

### 2026-11-14 — UTF8MB4 声明与 charset errors 原文件

- Added/Fixed：建表支持经白名单验证的 `CHARACTER SET utf8mb4` 与 `COLLATE utf8mb4_bin/utf8mb4_general_ci`，文本查询支持相同排序规则的 `COLLATE`；沿用既有 UTF-8 存储和字节比较。直接 SELECT 的缺表诊断对齐固定 MO，含新 `COLLATE` 的持久视图按旧读取器契约拒绝，列级字符集/排序规则声明及其他名称继续拒绝。
- Validation：旧二进制基线 31 成功/127 失败；中间 `b17d0d85…` 与最终 `3a63a2db…` 分别完整回放，最终未改 `charset_collation/charset_collation_errors.sql` 为 **158 成功/0 失败/0 官方忽略/0 异常/0 未执行**，tester exit 0，未报告、解析诊断和基础设施错误均为 0。最终 1 项自包含 Rust 守护通过，release build、严格库 Clippy、fmt、inventory、diff check 通过；inventory 为 405 个代码文件、97929 行。
- Limitations：这是原 34 新增零忽略严格完整 1 份，另 33 份未执行；其余 1008 份 case 未执行且包含这 33 份，不相加。通用字符集/排序规则、字符串整块和完整 wire 未验收。旧 `local_sql` 守护因既有 LIMIT/OFFSET 拒绝断言失败，未计入最终守护且未修改该能力。未跑 make check、1009、历史通过清单或其他已交付 SQL 子块；无新依赖、ABI 或格式变化。[逐文件与审计](docs/mo-regression.md#2026-11-14-utf8mb4-声明与-charset-errors-原文件)。

### 2026-11-14 — SPACE 原文件 tester 块

- Changed：补齐原 34 的 `function/func_string_space.test` 官方验收；现有 SPACE 的精确计数、NULL、列写入、预处理、过滤、分组和组合表达式已覆盖全部非忽略原 case，无产品或测试源码改动。
- Validation：基线与最终同一 `af3e9590…` 均为 **55 成功/0 失败/2 官方忽略/0 异常/0 未执行**，tester exit 0；未报告、上游跳过、解析诊断和基础设施错误均为 0。7 项 Rust 守护通过，release build、严格库 Clippy、fmt、inventory 和 diff check 通过；inventory 为 404 个代码文件、97682 行。
- Limitations：两条 `-- @bvt:issue#3743` 超 UINT64 正数字面量保持官方忽略，因此这是含忽略 tester 通过，零忽略严格完整为 false。原 34 本次执行 1 份、新增含忽略 tester 通过 1 份、新增严格完整 0 份，另 33 份未执行；其余 1008 份 case 未执行且包含这 33 份，不相加。字符串整块未验收，未跑 make check、1009、历史通过清单或已交付其他 SQL 子块，不跨候选加总。[逐文件与审计](docs/mo-regression.md#2026-11-14-space-原文件-tester-块)。

### 2026-11-14 — FIND_IN_SET 原文件与命名单列主键

- Added/Fixed：表级单列主键接受可选 `CONSTRAINT` 约束名和主键索引名，复用既有主键列绑定、非空、类型及唯一性检查；继续拒绝多列主键、索引类型、索引选项和约束 characteristics。FIND_IN_SET 沿用既有逗号字节拆分及 1 起始位置语义，无新依赖、ABI 或持久格式变化。
- Validation：旧二进制基线 29 成功/7 失败；同一最终 `af3e9590…` 上未改 `function/func_string_findinset.test` 为 **36 完整/0 忽略/0 失败/0 异常/0 未执行**，tester exit 0，未报告、解析诊断和基础设施错误均为 0。最终 9 项 Rust 守护通过，release build、严格库 Clippy、fmt、inventory、diff check 通过；inventory 为 404 个代码文件、97682 行。
- Limitations：该文件在原 34 外，其余 1008 份未执行，字符串整块未验收；仅接受本块单列主键形状，未扩展复合主键或索引选项。未跑 make check、1009、历史通过清单或其他已交付 SQL 子块，不跨候选加总；未修改官方 case/result/tester，未触碰 MO 容器、数据或清理 target。[逐文件与审计](docs/mo-regression.md#2026-11-14-find_in_set-原文件与命名单列主键)。

### 2026-11-14 — ABS 精确数值与共同表达式依赖

- Added/Fixed：ABS 支持精确 DECIMAL 字面量、超宽整数、DECIMAL 列/表达式及受检整数写入；BOOL 入参诊断、直接谓词 BOOL 元数据、`<>` 标签和 DISTINCT ORDER BY 别名展开对齐固定 MO。DECIMAL wire 统一保留符号和小数点位置，修复 scale=0 precision，并保持 JSON 既有 wire 宽度。
- Validation：旧二进制基线 29/11/2/0，中间候选 38/2/2/0 留档；同一最终 `12ded7fd…` 上未改 `function/func_math_abs.test` 为 **40 成功/0 失败/2 官方忽略/0 异常/0 未执行**，tester exit 0。38 项 Rust、5 项 Go 通过，release build、严格库 Clippy、fmt、gofmt、inventory、diff check 通过；inventory 为 404 个代码文件、97627 行。
- Limitations：这是含 2 条 `-- @bvt:issue#3265` 上游忽略的 tester 通过，零忽略严格完整为 false；文件在原 34 外，其余 1008 份未执行，字符串整块未验收。默认栈的既有 depth 21 溢出以 HEAD 对照确认，最终 `string_functions` 用 8 MiB 栈完成；未跑 make check、1009、历史长清单或其他 SQL 子块。无新依赖、ABI、持久格式或部署变化，未修改官方输入/tester，未触碰 MO 容器、数据或 target。[逐文件与审计](docs/mo-regression.md#2026-11-14-abs-精确数值与共同依赖)。

### 2026-11-14 — 统一事务与整体 Data Branch 后续边界

- Added：在[路线图](docs/roadmap.md)、[全功能差距清单](docs/full-capability-gaps.md)和 [ADR 0122](docs/adr/0122-single-node-transaction-evolution.md) 登记跨库/跨显式授权租户统一事务，以及单机稳定后的租户级、实例级尤其跨实例整体可写 Data Branch；明确一致快照与原子提交、身份分离、两文件一致点、保留/GC、安全闭包、传输和恢复验收。
- Reference：基于固定 MO `f964de9b…` 的 snapshot/clone parser、frontend 与 Data Branch 设计，记录其表/库/账号/集群层级、跨账号 `TO ACCOUNT` 及 branch protect snapshot 的 MVCC 历史保留机制；未采用“MO 只有表级分支”的说法。
- Validation / Limitations：仅文档变更，检查内部链接和 diff；不实现统一事务、Data Branch、分布式或存储底座改动，不预选技术栈。当前仍无 snapshot/PITR/Data Branch 实现，redb 不代表低成本整体分支；未运行产品测试、官方全量或历史长清单，未修改官方输入/tester，未触碰 MO 容器、生产数据或 target。

### 2026-11-14 — 事务存储设计取舍与候选采用门禁

- Added/Changed：扩充 [ADR 0122](docs/adr/0122-single-node-transaction-evolution.md)，按单写与锁、持久事务身份/unknown、自主序号、COW/WAL、部署拓扑、隔离报告、执行/存储形态七项记录固定 MO 证据、保留/不沿用/待验证理由、最小迁移边界及验证失败条件。新增 redb/SQLite/PostgreSQL/TiKV/DuckDB/DataFusion/Neon/raft-rs 分场景候选登记，核对许可证和维护成本；同步 ADR 0002/0004、架构及拓扑评估的交叉引用，明确完整 MO 对外能力范围不缩减。
- Validation：在当前 `583c37fd…` 复核产品代码和固定 MO `f964de9b…`，核对锁定 redb 源码及候选官方资料。有界 Rust 测试 6 通过/0 失败/1 个既有条件忽略，真实 SQL/native `TestSQLProcessCrashRecovery` 的 partial/precommit/committed 三阶段通过；五份设计文档引用、内部路径及 diff check 通过。
- Limitations：无产品代码、依赖、ABI、持久格式、官方输入或部署变化。旧 v58 reader 条件测试未运行；持久事务身份/机器 unknown/replay、多写者锁与完整隔离历史、断电/磁盘/fsync 故障、在线备份、分片复制、列批引擎和拓扑对照仍未实现或未验证。未跑 make check、官方全量或历史 case 清单，未触碰 MO 容器和数据，未清理 target。[逐项边界与实跑范围](docs/adr/0122-single-node-transaction-evolution.md#审查证据与验证边界)。

### 2026-11-14 — TEXT 完整两文件块

- Added/Fixed：完成 TEXT wire 宽度、直接字符串常量 VARCHAR/CHAR(0) 元数据、数值混合算术、直接高精度数字写入、三参数切片类型、CHAR/VARCHAR 与 TIMESTAMP CAST、主键/缺表诊断、UPDATE LIMIT、首次出现 GROUP BY 行序、RIGHT JOIN 右侧主序，以及同列数 TEXT UNION/UNION ALL 和全局排序/分页。复用单机事务视图、权限、staged apply 与既有预算，未新增分布式协议、依赖、ABI 或持久格式。
- Validation：同一最终 `111d5f11…` 上未改 `dtype/text.test` 为 **103 完整/0 忽略/0 失败/0 异常/0 未执行**，`dtype/text_1.sql` 为 **268/0/0/0/0**，新增原 34 严格完整 2 份。44 项 Rust 通过、1 个既有条件忽略，Go 7 项通过；release build、严格库 Clippy、fmt、inventory、diff check 通过，inventory 为 404 个代码文件、97344 行。
- Limitations：本候选其余 1007 份未执行，字符串整块未验收。其他 UNION 类型提升、INSERT SELECT UNION 与持久 UNION 视图仍拒绝；未跑 make check、1009、历史通过清单或已交付其他 SQL 子块。首次 Clippy 与 Cargo 编排修正留档，不跨候选加总，未修改官方 case/result/tester，未触碰 MO 容器和数据。[逐文件与审计](docs/mo-regression.md#2026-11-14-text-完整两文件块)。

### 2026-11-14 — 单机事务存储有界架构审查

- Added：新增 [ADR 0122](docs/adr/0122-single-node-transaction-evolution.md)，按 11 项范围区分当前实现、已有设计约束和未来未定；记录事务/快照/提交事实、锁与取消、unknown 重试、跨分片恢复、日志应用、fencing、目录和自主序号边界，并在架构文档建立入口。
- Decision：继续保留单机 redb、单写许可和 `sequences.redb`，没有发现需要当前代码调整的演进阻断；这些机制不承担分布式语义。未来自动重试、分片或复制必须先满足稳定身份、durable decision、幂等、应用水位与 owner fencing 门禁，不新增空框架。
- Validation：以 `6ea14408…` 和固定 MO `f964de9b…` 核对生产代码、指定 ADR 与现有测试源；仅做文档差异检查，未重新运行代码测试、全仓检查、官方全量或历史 case 清单。无实现、依赖、ABI、持久格式或部署变化，未触碰官方 case/result/tester、MO 容器或 target。

### 2026-11-14 — 日期时间、随机表函数与相关 APPLY

- Added/Fixed：完成官方 generate_series 原文件块的日期时间日历/固定间隔、文本与 DATETIME 输出、固定种子 `generate_random_int64/float64`、参数错误，以及单存储表相关整数 `CROSS APPLY` 执行和真实准备后的 EXPLAIN；随机算法保留 Go BSD 许可。
- Validation：旧二进制基线 29/27，中间候选 55/1 留档；同一最终 `c2eea141…` 上未改 `function/table_func_generate_series.test` **56/0/0/0**，异常、未执行及基础设施错误均为 0。最终 20 项 Rust 守护通过，release build、严格库 Clippy、fmt、inventory、diff check 通过；402 个代码文件、96655 行。
- Limitations：原 34 剩余 **31** 份未在本候选执行，字符串整块未验收。通用 LATERAL/OUTER APPLY、多左表 APPLY、其他相关表函数和持久表函数视图未实现。未跑 make check、1009、历史长清单或已交付 INSERT/JSON/LIMIT 子块。无新依赖、ABI、wire 结构、持久格式或部署变化，未触碰 MO 容器和数据。[逐文件与审计](docs/mo-regression.md#2026-11-14-generate_series-完整原文件块)。

### 2026-11-14 — LIMIT/OFFSET 与行流执行

- Added/Changed：支持逗号及独立 OFFSET、完整 UINT64 参数和负参数诊断；普通存储表、单派生来源、聚合及整数 generate_series 接入逐行执行。主键正反向扫描只保留实际返回行，其他排序使用稳定 Top-K；INSERT SELECT 来源与客户端结果预算解耦。
- Validation：旧二进制基线 7/20 独立留档；同一最终 `9b7c953d…` 上未改 `dml/select/limit.sql` **27/0/0/0**，异常、未执行及基础设施错误均为 0。最终 28 项 Rust 守护通过，release build、库 Clippy、fmt、inventory、diff check 通过；401 个代码文件、93937 行。
- Limitations：原 34 剩余 **32** 份未在本候选执行，字符串整块未验收。INSERT SELECT 仍保存转换行与序列化写集，无通用流式写集或 spill；其他未改造预算保持。未跑 make check、1009、历史长清单或已交付 INSERT/JSON 子块。无新依赖、ABI、持久格式或部署变化，未触碰 MO 容器和数据。[逐文件与审计](docs/mo-regression.md#2026-11-14-limitoffset-与行流执行)。

### 2026-11-14 — JSON 箭头与必要共同依赖

- Added/Fixed：支持 `->`/`->>`、JSON_OBJECT/ARRAY/EXTRACT/UNQUOTE、对象/数组路径、标量比较与查询组合；补齐该官方文件所需 TIMESTAMP `DEFAULT CURRENT_TIMESTAMP` 和多表 DROP。结果元数据按 AST 限定在含新 JSON 表达式的查询，普通查询默认值及直接 JSON 列保持原样。
- Validation：同一 `ae592551…` 上未改 `function/func_json_arrow.sql` **206/0/0/0**，严格完整新增原 34 的 1 份；失败、含忽略通过、异常、未执行和基础设施错误分别统计。最终 Rust 17 通过/2 个既有忽略、Go 4/4、build/Clippy/fmt/inventory/diff check 通过；400 个代码文件、93214 行，409 份构建输入。
- Limitations：其余 33 份原目标及全部其他 1008 份未在最终候选执行，字符串整块未验收。未扩展通配符/多路径、完整 JSON 比较排序、DATETIME/ON UPDATE 或混合临时/持久多表 DROP；未跑 make check/1009/历史长清单/上一 INSERT 子块。无新增依赖、配置、ABI、持久格式或部署变化，未触碰 MO 容器和数据。[逐文件与审计](docs/mo-regression.md#2026-11-14-json-箭头构造与共同依赖)。

### 2026-11-14 — INSERT 函数与固定精度浮点

- Added/Fixed：VALUES 常量表达式转换诊断、UNIX_TIMESTAMP 重载、DATE_ADD/DATE_SUB NULL 语法诊断，以及 FLOAT/DOUBLE(M,D) 声明、舍入、范围检查和全链路显示元数据；持久格式升至 v64，C ABI 与协议包结构不变。
- Validation：同一 `2da7f4d5…` 仅回放未改 `dml/insert/insert_with_function.sql`，从旧二进制 40/9/0/0 转为 **49/0/0/0**，新增原 34 严格完整 1 份。8 组类型声明与 6 组时间戳固定 MO 探针、12 Rust、4 Go（含普通/预处理客户端）及 build/Clippy/fmt/inventory/diff check 通过。
- Limitations：其余 33 份原目标和全部其他 1008 份未执行，字符串整块未验收。epoch 前 Decimal128 wrapping、仅 M 完整 wire 和全部宽松转换未接受；未跑 make check/1009/历史长清单。无新增依赖、配置、部署或 ABI 变化，未触碰容器。[逐文件与审计](docs/mo-regression.md#2026-11-14-insert-函数与固定精度浮点)。

### 2026-11-14 — BASE64/SERIAL 与无别名单来源派生表

- Added：有界 TO_BASE64/FROM_BASE64、SERIAL/SERIAL_FULL、SERIAL_EXTRACT 的真实 AS 类型语法；保留固定 MO 尾 NUL、类型与字节排序语义，安全解码不可信字节。
- Changed：单个非 LATERAL 派生来源允许省略别名，复用既有权限、事务视图和物化预算；原有别名/限定列与连接门闩保持。
- Validation：同一 `46e2ad26…` 串行 47 份原文件，46 份严格完整、OCT 45/0/1/0 含忽略；新增 func_encode_decode.sql 107/0/0/0，旧 45 保持。703 组生产 SQL 源码对照、32 Rust/1 客户端及 build/Clippy/fmt/inventory 通过。
- Limitations：47 合范围、原 34 与字符串整块仍未接受；JSON LIKE 探索失败与历史失败不提升。SERIAL 不支持时间/JSON/DECIMAL256，不新增持久视图；完整 wire 未核，未跑 make check/1009/历史守护。新增 base64 0.22.1，无 ABI、格式、配置或部署变更。[逐文件与审计](docs/mo-regression.md#2026-11-14-base64serial-与无别名单来源派生表)。

### 2026-11-14 — SPLIT_PART 计数列转换与四文件验收

- Fixed：有界直接 SPLIT_PART 投影先验证整数计数列的 UINT32 范围，匹配固定 MO 的转换阶段、整数宽度诊断与零值错误优先级；保留 scalar 拆分和持久 gate。
- Validation：同一 `5ebc737c…` 串行 46 份原文件，45 份严格完整，OCT **45/0/1/0** 含官方忽略、不算严格完整；新增四份，旧 41 份保持。840 组源码/原型/生产 SQL 一致，13 Rust/1 客户端及 build/Clippy/fmt/inventory 通过。
- Limitations：仅一个直接 SPLIT_PART 及纯列/常量、无 WHERE/LIMIT 的转换阶段；不宣称通用向量执行。46 合范围、原 34 与字符串整块仍未接受，BASE64/SERIAL、历史失败不提升。未跑 make check/1009/历史守护，完整 wire 未核；无新依赖、ABI、格式或部署。[逐文件与审计](docs/mo-regression.md#2026-11-14-split_part-计数列转换与四文件验收)。

### 2026-11-14 — 有界 OCT/UNKNOWN 与 LOCATE 验收

- Fixed/Added：OCT 有界文本与日期年份转换、浮点取整/越界诊断；IS UNKNOWN/IS NOT UNKNOWN 共用 NULL 检查，返回 BOOL、传播错误，持久视图继续拒绝。文本上限 64 字节；不宣称完整宽松日期转换。
- Validation：同一 `e8c0e2dd…` 串行 42 份原文件，41 份严格完整，OCT **45/0/1/0** 含上游忽略、不算严格完整；仅 LOCATE 新增验收 **95/0/0/0**（已有实现），旧 40 份保持。336 组源码/原型一致，生产 SQL 328 同义与 8 处既有入口拒绝；54 Rust/1 客户端及 build/Clippy/fmt/inventory 通过，1 项旧 reader 条件测试未运行。
- Limitations：42 文件合范围、原 34 和字符串整块仍未接受；BASE64/SERIAL 与历史失败不提升。完整 wire 未核；未跑 make check/1009/历史守护。无新依赖、ABI、持久格式或部署。原型差异、命令与测试假设修正留证，重复回放不相加。[逐文件与审计](docs/mo-regression.md#2026-11-14-有界-octunknown-与-locate-验收)。

### 2026-11-14 — DATE LIKE 与四份字符串原文件验收

- Fixed：普通 LIKE/NOT LIKE 的 DATE 两侧参数复用 YYYY-MM-DD 规范文本转换，消除 LEFT 原文件行 98 的真实绑定拒绝；DATE ILIKE、其他时间类型及新增持久 LIKE 视图仍拒绝。LPAD/RPAD、CONCAT_WS、UPPER/LOWER 基线已完整，未重做实现。
- Validation：同一 `64826fd3…` 串行 40 份未改官方原文件全部严格完整；四份新增验收，36 份保持；原 34 执行 12、新增 2、另 22 未在最终范围执行。404 组源码/原型/生产 SQL 一致，18 Rust/1 客户端及 build/Clippy/fmt/inventory 通过；1 项旧读取器条件测试未运行。
- Limitations：OCT 探索 **39/6/1/0** 保留，历史失败不提升；只接受 40 文件子范围，字符串整块仍未通过。完整 wire 未核；未跑 make check/1009/历史守护。无新依赖、ABI、持久格式或部署；两处编排/命令错误已留证。[逐文件与审计](docs/mo-regression.md#2026-11-14-date-like-与-padding-拼接大小写四文件验收)。

### 2026-11-14 — POSITION 与有界标量 EXPLAIN

- Added：POSITION 的 IN 语法复用 LOCATE 转换/搜索/预算；无来源、无额外子句的标量 EXPLAIN 走真实准备绑定，输出实际 Project/Values Scan，不求投影值。逗号调用、其余 EXPLAIN 形状和新持久表达式明确拒绝；无新依赖、ABI、格式或部署。
- Validation：同一 `b7fc8fc2…` 串行 36 份未改官方原文件全部严格完整；仅 POSITION **19/0/0/0** 新增（原 34 外），35 份保持。403 组源码/原型/生产 SQL 一致，21 Rust/1 客户端、build/Clippy/fmt/inventory 通过。原 34 执行 10、另 24 未在最终范围执行。
- Limitations：只接受 36 文件子范围，BASE64/SERIAL 与历史失败不提升，字符串整块未通过。官方/tester/wire 未改，完整 wire 未核，未跑 make check/1009/历史守护；实验原包编译与首轮测试/命令错误已如实保留。[逐文件与审计](docs/mo-regression.md#2026-11-14-position-与有界标量-explain-子范围验收)。

### 2026-11-14 — 字符串搜索与切片七份官方原文件验收

- Changed：补齐当前已交付二进制的 REVERSE/OCTET_LENGTH/INSTR/MID/SPLIT_PART/SUBSTRING_INDEX/SUBSTR 七份原文件验收，均在原 34 内；七份当前头基线已完整，无函数重做或产品源码变动。
- Validation：同一 `627e64cd…` 新一轮串行回放 35 份未改官方原文件全部严格完整通过，七份新增验收、28 份保持；原 34 执行 10、另 24 份未在最终范围执行。397 项构建输入保持，inventory 通过且物理行数报告无变化。[逐文件与审计](docs/mo-regression.md#2026-11-14-字符串搜索与切片七份原文件验收)。
- Limitations：另行探索 encode_decode 混合文件 **46/61/0/0**、POSITION **6/13/0/0** 失败保留，不在最终 35 子范围；不提升旧失败合范围或字符串整块。不改官方输入/tester/wire，无依赖、ABI、格式或部署变化；完整 wire 未核，未重编译或运行单测/Clippy/make check/1009/历史守护。

### 2026-11-14 — 有界 CRC32 与 TEXT/NULL 用户变量读取

- Added：CRC32 按 IEEE 计算文本/BLOB/非数字 JSON 的 MO ByteJSON，UINT32 返回值遵循既有 Cell::Int 契约；复用会话变量 owner 接入动态 TEXT/NULL 读取、staged SET 与隔离。新持久表达式、数字 JSON 及未接入转换拒绝；输入/输出各限 4 MiB，逐节点/64 KiB 取消。新增锁定 crc32fast 1.5.3，无 ABI、权限策略、持久格式或部署变化。
- Validation / Limitations：同一 `627e64cd…` 串行 28 份未改原文件全部严格完整通过，仅新增 CRC32 **68/0/0/0**（原 34 外），其余 27 份保持。147 组固定源码/原型/生产 SQL 对照、22 Rust/1 客户端、Clippy/build/fmt/inventory 通过。初次测试假设及真实客户端发现的 UInt/UINT32 返回值冲突已修复留证。旧失败合范围、原 34 阶段与字符串整块不提升；未跑 make check/1009/历史守护，完整 wire 未核。[逐文件与审计](docs/mo-regression.md#2026-11-14-crc32-子范围验收)。

### 2026-11-14 — DUAL 单行来源与 RIGHT/前后缀原文件验收

- Added：Rust 编译入口依据固定 MO 将未限定库名 DUAL 归一为单行无列来源，保留限定库名真实表鉴权、完整形状校验、参数/子查询/DML 路径。DUAL JOIN/修饰及新持久视图拒绝，旧持久定义解释保持；无新依赖、ABI、格式或部署变化。
- Validation / Limitations：同一 `79f42b71…` 串行 27 份未改官方原文件全部严格完整通过；新增前后缀 **31/0/0/0**、RIGHT **28/0/0/0** 两份验收（原 34 外，RIGHT 无重做），此前 25 份保持。54 组源码/原型/生产 SQL 对照、20 Rust/1 客户端、Clippy/build/fmt/inventory 通过。CRC32 旧候选基线 39/29/0/0 保留，未实现；此前四失败未重跑、不提升，旧 29 文件及字符串整块未验收。未跑 make check/1009/历史守护，完整 wire 未核。[逐文件与审计](docs/mo-regression.md#2026-11-14-dual-与-right-前后缀子范围验收)。

### 2026-11-14 — 有界 CONV 与 EMPTY 原文件验收

- Added：CONV 复用字符串 owner，基于固定 MO 和 Rust 标准库保留完整文本解析、补码、小写及数字来源语义；进制限常量 INT64 子集、输入 4 MiB、结果最多 64 字节，无新依赖、ABI、格式或部署变化。未接入类型/进制、越界浮点与新增持久视图显式拒绝。
- Validation / Limitations：同一 `66237924…` 串行 29 份原文件严格完整 25、失败 4，27 条上游忽略保留；新增 CONV other-file **27/0/0/0** 和 EMPTY **11/0/0/0** 两份验收（原 34 外，EMPTY 无重做），既有 23 份保持。CONV 大文件/BIN 的正确值元数据冲突、FIND_IN_SET 命名主键/级联及 REGEXP_REPLACE 旧标签失败保留。1,805 组对照、60 匹配器、40 固定 tester 反射、19 Rust/11 客户端、库 Clippy/build/fmt/inventory 通过。首次新测试 SUM 类型假设和两次诊断断言修正留证。29 文件、历史失败与字符串整块未验收；未跑 make check/1009/历史守护，完整 wire 未核。[逐文件与审计](docs/mo-regression.md#2026-11-14-conv-与-empty-子范围验收)。

### 2026-11-14 — 有界 AES_ENCRYPT / AES_DECRYPT

- Added：默认 AES-128-ECB、AES-256-CBC、会话级 block_encryption_mode 字面量/DEFAULT 设置及读取，双函数返回 BLOB；复用类型化转换与 RustCrypto，保留固定 XOR key folding、padding/NULL/IV 语义。输入/密钥/IV/输出各限 4 MiB，每 64 KiB 检查取消。新增锁定 cbc/ecb 两项依赖，无 ABI、格式、认证或部署变化。
- Validation / Limitations：同一 `d7698037…` 上 24 份未改官方原文件严格完整 23、失败 1；仅 AES **32/0/0/0** 新增（原 34 外），既有 22 份保持，REGEXP_REPLACE **46/2/0/0** 的两处表头尾空格冲突保留。1,410 组 Go/原型/生产 SQL 一致，210 匹配器、19 项 Rust、10 项普通/预处理客户端及库 Clippy/build/fmt/inventory 通过。首次实验/编译错误已修正，审计记录日志覆盖限制。仅 AES 子范围验收，24 文件、历史失败范围及字符串整块未通过；GLOBAL/复杂或参数化 SET、未接入转换/新持久视图拒绝。未跑 make check、1009、历史守护、Go race/vet 或旧读取器，完整 wire 未核。[逐文件与审计](docs/mo-regression.md#2026-11-14-aes_encrypt--aes_decrypt-子范围验收)。

### 2026-11-14 — REGEXP_INSTR / REGEXP_REPLACE

- Added：基于固定 MO 实现有界字节位置查询及字面替换，保留 INT64/INT8 参数、NULL、空匹配和特殊区间重匹配规则；复用现有正则缓存/工作预算及取消，逐段检查输出预算，无新依赖、ABI、持久格式或部署。负返回选项、INSTR 切开 UTF-8 和既有差异语法/转换及新持久视图仍拒绝。
- Validation / Limitations：同一 `d16b168a…` 上 23 份未改官方原文件严格完整 22、失败 1；仅新增 INSTR **101/0/0/0**（原 34 外），既有 21 份保持，REPLACE **46/2/0/0** 的两处原 result 尾空格表头差异保留。反射证明不是精度差异，不改 tester/expected/wire 或忽略状态。440 组输入、863 次支持内 Go/原型/生产 SQL 操作一致，546 条匹配器、18 项 Rust、9 项真实客户端及库 Clippy/build/fmt/inventory 通过；首轮两处测试断言和实验比较器修正，日志保留。仅 INSTR 子范围通过，23 文件整组及字符串整块仍未通过；原 34 新增 0。未跑 make check、1009、历史守护、Go race/vet 或旧读取器，完整 wire 未核。[逐文件与审计](docs/mo-regression.md#2026-11-14-regexp_instr--regexp_replace-子范围验收)。

### 2026-11-14 — REGEXP_LIKE / REGEXP_SUBSTR

- Added：按固定 MO 实现有界正则谓词/提取，保留 i/c/m/n、NULL、左优先/空匹配、字节位置及 BOOL/VARCHAR。复用 regex，直接声明已锁定传递包 regex-syntax 检查共同语法、转换 Go ASCII 类/词边界；独立语句缓存/累计预算和取消，不改既有 LIKE、wire、ABI 或存储。差异语法、Unicode property/非 ASCII 折叠、非法 UTF-8/中间字节位置及新持久视图明确拒绝。
- Validation / Limitations：同一 `2c108c49…` 上两份原文件为 60/0/0/0、52/0/0/0，另 19 份直接回归保持；新增严格完整通过 2 份，均在原 34 外，原 34 新增 0。932 组支持内 Go/原型/生产 SQL 对照一致、238 组支持边界及 294 条匹配器记录，40 项不同 Rust/8 项真实客户端窄测、库 Clippy/build/fmt/inventory 通过。初次编译、测试断言、lint 和官方前置启动中止均保留，修正或独立探针验证后通过；启动初因 Unverified。仅本次 21 文件子范围通过，字符串整块未通过。未跑 make check、1009、历史守护、Go race/vet 或旧读取器，完整 wire 未核；官方 case/result、tester/comparator 未改。[逐文件与审计](docs/mo-regression.md#2026-11-14-regexp_like--regexp_substr-子范围验收)。

### 2026-11-14 — UUID 校验与字节转换

- Added：基于固定 MO 实现 IS_UUID、UUID_TO_BIN、BIN_TO_UUID，严格格式及时间段交换，保留非零小数/DECIMAL 标志、NULL、原字节和默认返回类型。沿用字符串 owner、4 MiB 预算、DML 原子性及新增持久视图拒绝；无新依赖、ABI、格式、认证或部署变化。
- Validation / Limitations：已交付 `a0215a94…` 上原文件基线 4/57/0/0；最终同一 `1183ddc4…` 上为 61/0/0/0，另 18 份直接回归保持严格完整通过。新增 1 份在原 34 外，原 34 新增 0，不跨候选加总。730 组解析/交换 Go/Rust 实验、18 组标志实验（15 匹配，3 明确拒绝）和 105 条匹配器记录、36 项 Rust、7 项真实客户端窄测及库 Clippy/build/fmt/inventory 通过。实验 JSON 读取器首次因 U+0085 分割失败、修正后通过，记录保留，产品测试无失败。十六进制/分隔符浮点标志文本及未接入转换仍拒绝；未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核，字符串整块仍未验收。[逐文件和代码实验](docs/mo-regression.md#2026-11-14-uuid-校验与字节转换子范围验收)。

### 2026-11-14 — ENCODE / DECODE 字符串编码

- Added：基于固定 MO 的 AES-256-CTR、SHA256 密钥/长度派生 IV 规则实现 ENCODE/DECODE；复用类型化字符串和原字节转换，保留 BLOB/VARCHAR、NULL 及无认证标签语义。新增锁定 RustCrypto aes/ctr 依赖，输入/密钥各限 4 MiB，无认证、ABI、格式或部署变化。
- Validation / Limitations：已交付 `b320b9a9…` 实跑基线为 0/13/0/0；最终同一 `a0215a94…` 上该文件 13/0/0/0，另 17 份直接回归保持严格完整通过，无失败、忽略、异常或 infra。新增完整通过 1 份，在原 34 外；原 34 新增 0。93 组 Go/Rust 对照、84 条匹配器记录、最终 44 项 Rust 和 6 项普通/预处理真实客户端窄测、库 Clippy/build/fmt/inventory 通过。首次边界测试误将 4 MiB 完整值直接投影，触发既有总结果预算；仅改为短摘要校验完整内容后通过，保留失败日志。JSON、未接入转换和新增持久函数视图仍拒绝；未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核，字符串整块仍未验收。[逐文件与实验审计](docs/mo-regression.md#2026-11-14-encode--decode-子范围验收)。

### 2026-11-14 — SOUNDEX 字符串语音编码

- Added：以固定 MO SoundexString 为依据，复用 Unicode 简单大写及现有字符串转换实现四字符语音编码、NULL 传播及原始字节输入。保留固定 MO 去重规则，不展开 ß/连字；单次输入受 4 MiB 限制，新增持久视图仍拒绝。无新依赖、ABI、格式或部署变化。
- Validation / Limitations：已交付 `302c8fb1…` 实跑基线为 6/15/0/0；最终同一 `b320b9a9…` 上 SOUNDEX 为 21/0/0/0，另 16 份直接回归保持严格完整通过，无忽略、异常或 infra。新增完整通过 1 份，在原 34 外；原 34 仅执行 FORMAT/LENGTH/REPLACE，新增 0，不跨候选加总。301 组非 NULL Go/Rust 实验、21 条匹配器记录、40 项 Rust 和 5 项普通/预处理真实客户端窄测，以及库 Clippy/build/fmt/inventory 通过。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；完整 wire 未核，历史失败及字符串整块状态不提升。[逐文件与实验审计](docs/mo-regression.md#2026-11-14-soundex-子范围验收)。

### 2026-11-14 — MD5、SHA/SHA1 与 SHA2 字符串摘要

- Added：复用 RustCrypto 和已有类型化字符串转换实现摘要，小写十六进制 VARCHAR、SHA 别名、NULL 和 SHA2 位数规则；保留原始二进制字节与精确数值展示。新增 md-5 0.10.6 / sha2 0.10.9，共用现有 digest 依赖，无认证、ABI、格式或部署变化。
- Validation：同一 `302c8fb1…` 上串行回放 16 份未改官方原文件，全部严格完整通过；新增 MD5 19/0/0/0、SHA/SHA1 28/0/0/0、SHA2 12/0/0/0 三份，均在原 34 外。十三份既有回归保持，不计新增；本次子范围通过，字符串整块及历史未通过整组不提升。81 组固定 Go/Rust 摘要实验一致、80 条匹配器记录、32 项 Rust 和 4 项普通/预处理真实客户端窄测、库 Clippy/build/fmt/inventory 通过；首次类型名测试断言修正，失败日志保留。[逐文件和实验](docs/mo-regression.md#2026-11-14-字符串摘要子范围验收)。
- Limitations：输入受 4 MiB 预算，BOOL/日期等位数、未接入二进制数值转换及新增持久函数视图拒绝。原 34 新增 0、另 31 份及其余 993 份未在最终候选执行，重叠不加总。不跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；完整 wire 未核，官方输入/tester/wire 未改。

### 2026-11-14 — ELT、FIELD 与字符串位集合

- Added：ELT 的类型化索引/候选选择、FIELD 的字符串简单折叠及类型化数字比较、MAKE_SET/EXPORT_SET 位集合生成。沿用字符串 owner、精确转换、4 MiB 预算、失败写入原子性及新增持久视图拒绝；ELT/MAKE_SET 二进制候选保持 BLOB，无新依赖、ABI、格式或部署。
- Fixed：固定 MO parser 实验核准后，CAST 内 INT32 在解析期复用通用位置诊断拒绝；投影别名、字符串、SIGNED/UNSIGNED INTEGER 与旧格式读取保持原路径。
- Validation：同一 `6d71bb82…` 串行 14 份未改官方原文件，严格完整 13、失败 1；ELT `52/0/0/0`、MAKE_SET `33/0/0/0`、EXPORT_SET `37/0/0/0` 新增严格完整通过，均在原 34 外，既有十份保持。三函数子范围已验收，FIELD `61/15/0/0` 仍失败，14 文件整组与字符串整块不通过。56 组 Go/Rust 对照、56 条匹配器记录、固定 parser 和 tester 反射实验完成；最终输入 28 项 Rust、普通/预处理客户端窄测、库 Clippy/build/fmt/inventory 通过。[逐文件与代码实验](docs/mo-regression.md#2026-11-14-字符串选择与位集合子范围验收)。
- Limitations：FIELD 剩余 CHAR/DOUBLE 主键建表 4 处、9 处级联及 2 处 tester 将表头 CR 转 LF 的失败，不改工具/expected/wire/忽略状态。DECIMAL 位掩码、非有限/越界浮点位掩码及未接入二进制数值转换明确拒绝；不扩全类型转换或主键能力。原 34 新增 0、另 31 份及其余 995 份未在最终候选执行，重叠不加总。不跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；完整 wire 未核。

### 2026-11-14 — ASCII、ORD、CHAR 与 UNHEX 字节转换

- Added：ASCII 返回 UINT8 首字节，ORD 按固定 MO 首字符 UTF-8 字节小端次序返回 INT64；CHAR 以数值参数生成原字节，UNHEX 解码奇数位十六进制、非法输入返回 NULL，并保持 BLOB 类型。沿用预算、类型化转换和写入原子性，新增持久函数视图仍拒绝；无新依赖、ABI、格式或部署。
- Validation / Limitations：先在已交付 `4e23b53f…` 串行复现五份原文件，再完成固定源码匹配器及 37 组 Go/Rust 标准库对照实验。最终同一 `3b52375a…` 上 ASCII `41/0/0/0`、ORD `16/0/0/0`、CHAR `21/0/0/0`、UNHEX `7/0/0/0` 新增严格完整通过，均在原 34 外；上一轮六份保持通过。HEX/UNHEX `138/1/0/0` 仍失败，行 80 的表头拆列经固定 tester 反射确认，不改忽略状态；11 文件整组不通过，不提升既有五/六文件阶段或字符串整块。27 项 Rust 窄测、普通/预处理客户端窄测、库 Clippy、build/fmt/inventory 通过；首次 CHAR 谓词测试失败后复用条件 owner 修正，日志保留。不跑 make check、1009、历史守护或全仓 Go race/vet，完整 wire 未核；不改官方输入/tester/wire。[逐文件与实验](docs/mo-regression.md#2026-11-14-字符串字节转换子范围验收)。

### 2026-11-14 — QUOTE、STRCMP 与 INSERT 字符串子范围

- Added：QUOTE 复用固定 MO 转义规则，STRCMP 按字节比较并返回 INT8，INSERT 按字符位置替换；BINARY 字面量接入既有转换。保留 NULL、精确展示、结果预算、失败写入原子性及新持久视图拒绝，无新依赖、ABI、格式或部署。
- Validation：同一 `4e23b53f…` 串行六份官方原文件全部严格完整通过；新增 QUOTE `18/0/0/0`、STRCMP `50/0/0/0`、INSERT `22/0/0/0` **3 份（原 34 之外）**，FORMAT/LENGTH/REPLACE 保持，不计新增。原 34 新增完整通过 0、另 31 份未在最终候选执行。29 项相关窄测通过，等价字节切片修正后新增 4 项窄测再过；最终库 Clippy、普通/预处理客户端、build、fmt、inventory 通过。[逐文件与实验](docs/mo-regression.md#2026-11-14-字符串编辑函数子范围验收)。
- Limitations：源码提取 Go 与 Rust 标准库实验 23 组一致；极端 INSERT 长度在固定 Go 源码溢出 panic，本地安全截到末尾。五/六文件历史阶段及字符串整块仍未通过；TEXT 两份仅在起点候选复现失败，未扩修或作最终验收。不跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；完整 wire 未核，不改官方 case/result/tester/wire 凑过。实验夹具首次编译及首轮库 Clippy 失败已修，日志保留。

### 2026-11-14 — 数值 LIKE、OCT NULL 与 CHAR 写入边界

- Added / Fixed：LIKE/ILIKE 数值参数复用精确、类型化字符串转换，保留 UINT64、FLOAT32 和 DECIMAL scale；OCT(NULL) 不再在绑定期误拒绝。CHAR 写入不再静默截断超长尾空格，合法尾空格保留；零宽 CHAR 按固定 MO 源码保留原文。已有截断数据不迁移，无新依赖、ABI、格式或部署。
- Validation：固定 MO 匹配器/格式化/长度谓词实验完成；最终相关 Rust 窄测 34 通过、0 失败、1 旧读取器条件忽略，库 Clippy、build、fmt、inventory 通过。同一 `7986f924…` 串行五文件：FORMAT、LENGTH、REPLACE 严格通过 3 份，LIKE `156/4/0/0`、INSERT with function `40/9/0/0` 仍失败，新增严格完整通过 **0**。原 34 另 29 份未执行，不加总旧候选。
- Limitations：五文件阶段、先前六文件阶段及字符串整块仍未通过；保留派生表连接、变量过滤、TEXT 元数据、日期/浮点声明与常量诊断缺口。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核；失败实验/编译日志保留。官方输入、tester 和比较器不改。[本次逐文件及源码实验](docs/mo-regression.md#2026-11-14-数值-likeoct-null-及-char-写入边界定向核查)。

### 2026-11-14 — 直接 IN 投影修正及六文件核查（整块未通过）

- Fixed：Rust 直接 IN/NOT IN 投影返回逻辑 BOOL，并复用字符串表达式标签格式；普通、JOIN、聚合共用投影 owner。持久视图 schema 和嵌套表达式保留旧类型契约，无格式或 wire 特判。
- Validation：19 项字符串窄测（含视图重启）、库 Clippy、构建、fmt、inventory 通过；五组固定 MO 标签实验及三组固定 tester 反射实验完成。最终 `c97b8827…` 串行六文件：FORMAT/LENGTH 严格通过 2 份，SPACE 含忽略，REPEAT/RTRIM/LTRIM/SUBSTRING 仍失败。SUBSTRING 253/6 降至 255/4，新增完整通过 0；本轮仅 FORMAT 相对起点新增 1 份，不重复计数，另 28 份原目标未跑。
- Limitations：六文件阶段/字符串整块仍未通过；三处 tester 表头拆列及四处 BLOB/旧 VARCHAR 预期冲突保留 failed，不改忽略、官方输入或比较器。未跑 make check、1009、历史守护、旧读取器或全仓 Go race/vet；完整 wire 未核。源码探针首次转义夹具失败已修，原 stderr 保留。无新依赖、ABI、格式或部署。[逐文件及实验](docs/mo-regression.md#2026-11-14-in-投影修正及指定六文件定向核查)。

### 2026-11-14 — FORMAT 数学组合子范围

- Added / Fixed：有限 f64 数学与默认 scale 舍入接入表达式绑定/求值，文本 MOD 按另一操作数的数值类型转换；复用 std 和已有受检转换。按固定 MO 源码修复重复建表、科学字面量溢出与 NOT NULL 写入诊断，保留拒绝及原子性。
- Validation：同一 `be039156…` 串行回放 FORMAT `219/0/0/0`、LENGTH `55/0/0/0` 均严格完整通过，新增 FORMAT 1 份；另 32 份原目标未跑，不与历史候选相加。9 项窄测、库 Clippy、构建、fmt、inventory 通过；371 份构建输入一致。源码实验及初期失败日志归档，不跑 make check、1009 或历史守护。
- Limitations：有限子范围通过，字符串整块未通过；DECIMAL 舍入、scale/日期单位、BOOL/二进制数学、非有限结果及新持久函数视图仍拒绝。无新依赖、ABI、格式或部署，完整元数据未核验。官方原 case/result/tester 不改。[逐文件和实验](docs/mo-regression.md#2026-11-14-format-数学组合子范围验收)。

### 2026-11-14 — LENGTH、切片语法及 FORMAT 接续

- Added / Fixed：复用现有 JOIN/SQL owner 支持无条件 INNER JOIN、省略 INTO 的 INSERT，以及 MID/SUBSTR 的 FROM/FOR 语法；单表 HAVING 未分组列诊断保留表/别名，嵌套 unsigned CAST 标签复用数值 owner。新增有界 FORMAT locale/前缀/科学计数/舍入实现，移植固定 MO 算法并保留来源许可；文本写入 BIGINT 接上已有受检整数转换，无新增依赖、ABI、格式或部署。
- Validation：先在 `7b9d2722…` 通过 35 项相关 Rust 窄测；补齐 BIGINT 后在最终输入通过 20 项受影响窄测，不相加。最终库 Clippy、构建、格式和 inventory 通过，8 组固定 MO FORMAT 源码实验与真实 MySQL 预处理客户端逐项一致。首次新表头断言大小写及一次测试目标名错误已更正，原日志保留。本接续不跑 `make check`、1009 或历史守护，不把此前门禁当作新源码验证。
- Validation：最终 `3fa16f8b…` 只串行跑 LENGTH `55/0/0/0`（新增严格完整通过 1 份）和 FORMAT `207/12/0/0`（仍失败）；原 34 另 32 份未执行，无 infra。前一 `7b9d2722…` 上 SUBSTRING `253/6/0/0` 仍失败，最终候选未重跑；不与已推送 `f9e8c78` 的 bbd 十文件通过数或旧守护相加。仅 LENGTH 子范围新验收通过，整块仍未通过。[逐文件、源码依据及限制](docs/mo-regression.md#2026-11-14-length-子范围及-formatsubstring-定向接续)。
- Limitations：IN 的 BOOL 类型涉及存量视图目录，保留现有类型并登记差异；BLOB 切片按固定源码返回 BLOB，不迎合旧 VARCHAR 结果。FORMAT 受 4 MiB 预算，非 ASCII 数字明确拒绝，持久函数视图仍拒绝；未声明完整数学/类型转换或整块字符串通过。官方对应文件结果单独登记，不改 case/result/tester。

### 2026-11-14 — 字符串函数十文件子范围验收

- Added / Fixed：收口累计字符串扩展及其已有共同依赖，交付边界为 SPLIT_PART、CONCAT_WS、LPAD/RPAD、OCTET_LENGTH、REPLACE、REVERSE、SUBSTR、INSTR、MID、SUBSTRING_INDEX 十份官方原文件。包含已有类型化文本/字节转换、嵌套和聚合、标量子查询、会话临时表、DECIMAL 中间值及 DML 准备期绑定等实现，不宣称其所有外部能力完成。
- Validation：本轮在同一二进制 `bbd67008…` 严格串行重跑上述十份未改官方文件，十份均严格完整通过，无忽略、异常或基础设施错误；原 34 另 24 份未执行，不与历史候选或守护加总。368 份构建输入与此前已通过的工程门禁完全一致，沿用该门禁证据（Rust 433 通过、46 条件忽略），本轮不重跑 `make check`、历史守护或 1009。详见[统一验收](docs/mo-regression.md#2026-11-14-字符串十文件子范围统一验收)。
- Limitations：仅验收十文件子范围，字符串整块与 MO 替代均未完成；其余字符串文件及已登记协议/转换差异保留。候选 ABI 14、最低读取格式最高 v63 的变更随实现纳入，旧读取器不能读取对应新格式；不部署、不操作现有 MO 容器。历史失败、冻结和未提交接续记录保留为当时事实，不作为当前通过数。

### 2026-11-14 — 字符串 DML 准备期绑定（未提交、两文件子阶段通过，整块未验收）

- Added / Fixed：SQL/协议 PREPARE 与执行共用 DML 目标/schema、UPDATE 赋值、WHERE、默认值及字符串转换类型检查；空表、无匹配行和准备期均不能绕过现有静态校验。INSERT SELECT 准备期跳过执行专用字面量转换，准备不扫描/写入或消耗自增序号；EXECUTE 重新绑定实际参数、当前 schema 和权限。
- Validation：冻结 `bbd67008…` 的一次集中 `make check` 返回 0（Rust 433 通过、0 失败、46 条件忽略；Go race/vet、真实客户端及恢复检查通过）。14 项相关 Rust 窄测和真实客户端窄测通过，不与门禁计数相加；359 个代码文件、82261 行，368 份构建输入与回放一致。旧读取器条件项本轮单独执行 0 项。
- Validation：仅串行回放 SPLIT_PART 102/0/0/0、预处理事务 101/0/0/0，两份严格完整通过，实际 d5f 基线亦均通过。原 34 仅执行 SPLIT_PART、另 33 份未执行，本轮新增严格完整通过 0；预处理事务不在原 34 范围内。全部其余 1007 份及历史守护未执行，官方 case/result、资源和 tester 未改，无忽略、异常或基础设施错误。[逐文件及冻结证据](docs/mo-regression.md#2026-11-14-字符串-dml-准备期绑定共同依赖定向验收)。
- Fixed / Validation：窄测曾返回 101，原因是旧 string_slices 断言仍要求非法 UPDATE 延迟到 EXECUTE 才报错；改为检查准备期缺列错误后通过，失败日志保留。这两份官方文件是功能/事务回归守护，不能代替新增非法 PREPARE 边界的窄测或证明完整 DML 兼容。
- Limitations：参数准备仍沿用 NULL 代入，无完整参数类型推导；长度、溢出与除零等值错误在执行期检查。完整非字符串转换、TEXT/字符集/完整协议元数据及其余已登记缺口保留；无新依赖、ABI、格式或部署，字符串整块未验收，不提交推送、不跑全量。

### 2026-11-13 — 字符串组合聚合及精确中间计算（未提交、单文件子阶段通过，整块未验收）

- Added / Fixed：接续 e202 冻结，补齐 ANY_VALUE 与分组校验、字符串参数所需的 DECIMAL64/128 加减乘，以及语句内稳定的 UTC_TIMESTAMP(0–6)；复用现有 aggregate/decimal owner 和锁定 BigDecimal，保留精确值、scale、状态预算及写入原子性。
- Validation：冻结 `d5f0c1a7…` 的 `make check` 返回 0（Rust 428 通过、0 失败、46 条件忽略；Go race/vet、普通/预处理真实客户端及恢复检查通过）。357 个代码文件、81843 行，366 份构建输入与官方回放一致；本轮未单独补跑旧读取器条件项。
- Validation：仅串行回放 CONCAT_WS 原文件，实际 e202 基线 46/7/0/0，新候选 53/0/0/0，新增严格完整通过 1 份（原 34 内），无忽略、异常或基础设施错误。原 34 另 33 份、全部其余 1008 份及历史守护未执行，不继承或加总旧结果。单文件子阶段通过，字符串整块仍未验收，未提交推送、未启动全量。[逐文件与冻结证据](docs/mo-regression.md#2026-11-13-字符串组合共同依赖定向验收)。
- Limitations：两次工程门禁分别中止及失败，原因是尚未修正的本地旧拒绝断言；改为精确值、类型及事务回滚检查后最终门禁通过，所有失败日志和来源保留。DECIMAL256/完整混合转换、除法取余、TEXT 类型绑定、预绑定、字符集和完整协议元数据等仍有缺口；动态 UTC 精度和新增表达式持久视图继续拒绝。无新依赖、ABI 或持久格式，未部署，未改官方 case/result 或 tester。

### 2026-11-13 — 字符串切片及绑定共同依赖（未提交、两文件子阶段通过，整块未验收）

- Added / Fixed：SUBSTRING/SUBSTR/MID 接入 CHAR 默认返回宽度及 BLOB 重载，Unicode 切片与逐无效 UTF-8 字节替换按固定 MO；位置/长度复用受检数值 CAST 与精确字面量入口，LEFT/RIGHT、SPLIT_PART 共用转换。
- Fixed：缺列表达式统一由 bind owner 返回 MO InvalidInput；单表、聚合、JOIN 与关系绑定共用去最外层括号的投影标签规则，显式别名、内部括号、求值及底层 DDL/DML 目标查找契约保留。
- Validation：最新冻结 `e202c722…` 的 `make check` 返回 0（Rust 424 通过、0 失败、46 条件忽略；Go race/vet、普通/预处理真实客户端及恢复检查通过）。355 个代码文件、80937 行，364 份构建输入与回放一致；本轮未单独补跑旧读取器条件项。
- Validation / Limitations：只串行回放 SUBSTR 89/0/0/0、MID 91/0/0/0，两份均严格完整通过，无忽略、异常或基础设施错误。相对真实执行的首个切片冻结 `eda52db9…`（SUBSTR 85/4、MID 91/0），新增严格完整通过 SUBSTR 1 份，MID 保持；首个冻结及其审计/错误保全。原 34 另 32 份、全部其余 1007 份及历史守护未执行，不加总。两文件子阶段通过，字符串整块仍未验收，未提交推送、未启动全量。
- Limitations：新增窄测因 UPDATE PREPARE 延后绑定的过度假设曾失败（101），修正夹具并保留该产品兼容缺口；首次 inventory 因 helper 的 aggregate/sql 依赖环返回 2（记录脚本 1），make check 未启动，移动至 bind owner 后检查通过，原日志保留。TEXT 三参数结果类型、完整转换、字符集、完整协议元数据及 DECIMAL 中间计算/类型化参数等缺口保留。无新依赖、ABI 或持久格式，持久切片视图仍拒绝，未部署；既有 RTRIM/LTRIM、REPEAT 的 tester 失败不改记忽略。[逐文件及冻结证据](docs/mo-regression.md#2026-11-13-字符串切片及绑定共同依赖定向验收)。

### 2026-11-13 — 字符串数值转换与位运算依赖（未提交、两文件阶段未通过）

- Added：显式 DECIMAL/NUMERIC/DEC CAST 接入既有精确列转换、直接十进制字面量、整数/文本/BOOL/DECIMAL 来源，以及 DECIMAL 到受检整数和浮点 CAST；保留精度、scale、资源预算及失败写入原子性。参数仍沿用既有文本替换契约。
- Fixed / Added：按固定 MO 统一 DECIMAL 的 ASCII 空格解析和 DATE 失败诊断去空白；原 XOR 入口扩展为整数及等长 BINARY/VARBINARY 的 AND/OR/XOR，保留原字节和 NULL。
- Validation：冻结 `8ae8fcf6…` 的 `make check` 返回 0（Rust 420 通过、46 条件忽略；Go race/vet、普通/预处理真实客户端及 native/SQL 强杀恢复通过），新增 3 项内核测试及五目标窄测试分别通过。353 个代码文件、80478 行，362 份源码/构建输入与官方回放一致；本轮未单独执行旧读取器条件项。
- Validation / Limitations：仅串行回放两份未改原文件：REVERSE 79/0/0/0 保持严格通过；RTRIM/LTRIM 152/2/0/0 仍失败，剩余第 173、174 行表头误拆列。本轮新增严格完整通过 0，原 34 另 32 份、全部其余 1007 份及历史守护未执行，不与旧候选加总。旧格式标签跳过及旧错误文本被当作零行结果的 tester 比较盲区已独立复现，不能用匹配数证明完整元数据或旧拒绝一致；比较器、原文件和失败状态未改。两文件阶段和字符串整块未验收，未提交推送、未启动全量。
- Limitations：FLOAT/DOUBLE 到 DECIMAL、完整转换、字符集、完整协议元数据、位聚合与通用 DECIMAL 中间计算及类型化参数仍有缺口。新增持久 CAST/位运算视图拒绝，无新依赖、ABI 或持久格式变动，未部署。开发标签断言曾失败（101），首轮门禁因修正 BINARY 默认结果宽度主动中止（-15），修复后的检查通过，原日志和冻结输入保留。[逐文件及冻结证据](docs/mo-regression.md#2026-11-13-字符串数值转换及位运算共同依赖定向验收)。

### 2026-11-13 — Unicode 名称共同依赖（未提交、两文件阶段未通过）

- Added / Fixed：字符串原文件所需 Unicode 库/表/列/索引/视图名称复用现有目录与权限 owner，统一普通读写、JOIN、GROUP BY、别名和子查询绑定的简单大小写规则；64 码点长度，Unicode 字母/数字/组合标记子集，结构分隔符仍拒绝，无规范等价归一，不宣称完整字符集或完整标识符兼容。
- Changed：首次有效持久化非 ASCII 名称与格式前置表同事务提升最低读取版本到 v63；失败、无操作、回滚和临时表不升级 durable 数据，旧 v62 必须拒读。授权恢复仅要求数字租户前缀为 ASCII，仍校验后缀名称及角色、对象存在性。复用已有 Unicode 15 映射与字符类别包，无依赖或 ABI 变动，无部署。
- Validation：冻结 `0ea7413d…` 的集中 `make check` 通过（Rust 417 通过、46 条件忽略；Go race/vet、普通/预处理真实客户端及恢复通过）。Unicode 集成、54 个故障/强杀场景及真实 v62 拒读 v63 的四场景通过；其余旧读取器条件项未逐一补跑。352 个代码文件、80021 行，361 份构建输入与官方回放一致。既有包和 ABI 14 不变，v63 数据不能由旧 v62 程序读取，未部署。
- Validation / Limitations：只集中跑两份未改官方原文件：REVERSE 79/0/0/0，新增严格完整通过 1 份（原 34 内）；RTRIM/LTRIM 147/7/0/0，仍失败。剩余为 DECIMAL CAST 2 处、位运算/旧诊断 2 处、非法日期错误空白 1 处、固定 tester 表头误拆两列 2 处；后者独立复现但仍记失败，不改标签、原文件、比较器或忽略状态。原 34 另 32 份、全部其余 1007 份及历史守护未跑，不加总旧结果；两文件阶段及字符串整块仍未通过，未提交推送、未启动全量。开发夹具测试曾返回 101，首两条交互失败无独立 raw log，后续日志与修正均如实保留。原 HAVING 投影别名限制、完整转换、字符集及完整协议元数据等缺口仍在。[逐文件与冻结证据](docs/mo-regression.md#2026-11-13-unicode-名称共同依赖定向验收)。

### 2026-11-13 — REPLACE 目录与时间提取共同依赖（未提交、四文件子阶段通过）

- Added / Fixed：保存 CREATE/ALTER ADD 的列注释并由 SHOW COLUMNS/FULL COLUMNS/CREATE 展示；按固定 MO 限制 1024 个字符，非空注释同事务提升最低读取版本到 v62，空注释、无操作、失败、回滚及会话临时表不升级主存储。复用 redb、DDL/ALTER 和权限 owner，无新增依赖或 ABI。
- Added：EXTRACT 按固定 MO 区分 DATE 的 UINT32 与文本/日期时间/时长/时间戳的 VARCHAR，保留零填充、组合单位和会话时区；文本除法及 DIV 复用 DOUBLE 转换、除零和原子写入策略。新持久表达式视图、MOD 文本转换、DECIMAL 中间计算及其它未实现来源继续拒绝。
- Validation / Limitations：开发窄测试中发现并修复列注释含反斜杠/引号的 AST 形状比较，以及 sqlparser 未开放 MO 组合 EXTRACT 单位的入口；首次编译缺测试 trait 导入也已修复，日志保留。首轮工程门禁主动中止：直接已编译内核探针发现 ALTER ADD 仍拒绝同样注释，现与 CREATE 共用仅用于克隆 AST 的注释形状归一，并补实际元数据及重启回读。真实 v61 拒读已单独通过；后续修正的工程门禁及四文件子阶段结果见本节末，字符串整块未交付，未跑全量。
- Validation：第二次工程门禁返回 2（Rust 测试 101），旧 scalar_division 仍断言文本 DIV 必须拒绝；按固定 MO INTEGER_DIV 的 fixedTypeCastRule2 更新为 `'1' DIV 2 = 0`、`'1'/2 = 0.5` 及结果类型断言，同时保留文本 MOD 拒绝和其它无效输入检查。失败日志与冻结来源保留，后续修正的冻结门禁结果见本节末。
- Fixed / Validation：第三次工程门禁返回 2（Rust 测试 101），发现新增文本除法提前截获向量/文本向量字面量，使既有除零错误变成不支持。标量分派现排除向量，继续由原 vector_ops owner 绑定/执行；补普通及参数化 VECF32/VECF64 与文本标量混合查询，保留原错误码、原子性与恢复断言。失败证据保留，后续冻结工程与四文件结果见本节末。
- Fixed：按固定 MO 对齐列依赖文本超长诊断，UPDATE/显式投影 INSERT SELECT 共用转换 owner，码点检查、原字节长度及语句原子性保持；常量、直接 VALUES、显式 CAST、非 UTF-8 和 wildcard 保留各自原路径。
- Validation / Limitations：Confirmed：未提交冻结候选 `e62c97ac…` 的四份直接官方原文件均严格完整通过：REPLACE 119/0/0/0、INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0、LOCATE 95/0/0/0，无忽略、异常或基础设施错误。原 34 目标实际执行三份、新增严格完整通过 REPLACE 1 份，另 31 份未执行；LOCATE 在范围外。其余全部 1005 份及历史守护未重跑，不与旧候选或重叠范围加总。四文件子阶段通过，字符串整块仍未验收、未提交推送、未启动 1009 全量。工程门禁通过（Rust 409 通过、45 条件忽略；Go race/vet、真实客户端及恢复通过），真实 v61 读取器拒读 v62 已单独通过；其余旧读取器条件项未逐一补跑，完整协议元数据仍未核验。[逐文件与冻结证据](docs/mo-regression.md#2026-11-13-replace-目录与时间提取共同依赖定向验收)。 前一冻结 `8379a7e3…` 工程门禁通过（Rust 408 通过、45 条件忽略），同组四文件中 REPLACE 118/1/0/0，其余三份严格通过；该阶段失败证据保留，不与本候选加总。唯一 REPLACE 差异是 UPDATE 超长 CHAR 的列来源转换诊断，原非法写入已被拒绝；对照固定 MO `strToStr/formatCastError` 与原 result 后修正。常量表达式、显式 CAST、数字来源、二进制目标及 wildcard 投影的完整转换诊断仍有缺口，未扩大成功写入范围。

### 2026-11-13 — 字符串临时表及解析共同依赖（未提交、整块未验收）

- Added / Fixed：会话私有内存 redb 临时表、临时序列、同名遮蔽及事务保存点，复用现有查询、DML、索引、类型和鉴权路径；数据库删除重建以提交代际使旧临时表失效，持久视图不捕获临时来源。目录隐藏临时表，普通 DROP 后永久对象重现；MO 语法诊断在解析入口适配并保留本地深度预算错误。
- Validation / Limitations：冻结候选 `61d323a6…` 三份直接官方原文件 INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0、LOCATE 95/0/0/0 均严格完整通过，无忽略、异常或基础设施错误。新增 LOCATE 在原 34 之外，原范围仅执行两份、新增严格完整通过 0，另 32 份未执行；其余 1006 份及历史守护未重跑，不加总。三文件子阶段通过，整块未验收，未提交推送、未跑全量。最终 `make check` 返回 0（Rust 401 通过、44 条件忽略；Go race/vet、真实客户端及强杀恢复通过），同归档关闭会话探针通过；旧读取器未补跑。两次失败门禁分别为深度预算诊断回归及 rustfmt，已修复并保留日志；相关修复小测试 22 项通过。`make inventory` 为 346 个代码文件、78214 行。本接续无新依赖、ABI 或格式；每会话 128 张表、主存储 64 MiB 和序列 8 MiB 页预算不等同 RSS 上限。临时 ALTER/TRUNCATE/后建索引/DROP TEMPORARY TABLE、CTAS、外键及未实现查询仍拒绝，完整转换、字符集和完整协议元数据仍有缺口。[逐文件与工程证据](docs/mo-regression.md#2026-11-13-会话临时表及解析共同依赖定向验收)。

### 2026-11-13 — 类型化字符串赋值共同依赖（未提交、整块未验收）

- Added / Fixed：统一文本与二进制赋值的类型化转换入口，补齐数值、日期及时间来源的文本列写入和 INSERT SELECT，并按固定 MO 区分直接字面量与一般表达式；保留长度、UTF-8 和失败批次原子性。设计见 ADR 0119；此前 0d5922df 候选完整保留为冻结历史。

- Validation / Limitations：冻结候选 `9963233b…` 的三份官方原文件为 INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0、LOCATE 82/13/0/0；严格完整通过 2 份、失败 1 份，无忽略、异常或基础设施错误。原 34 仅执行两份，新增严格完整通过 SUBSTRING_INDEX 1 份，另 32 份未执行；LOCATE 在原范围之外。其余 1006 份及历史守护未重跑，不与旧结果或重叠范围加总。三文件阶段与整块仍未通过，未提交推送、未启动全量。最终 `make check` 返回 0：Rust 393 通过、44 条件忽略，Go race/vet、真实客户端和恢复检查通过；43 项相关小测试通过、2 条件忽略，旧读取器未单独补跑。开发中两次失败（101）为 BOOL 预期错误和 FLOAT 参数 CAST 造成的比较回退，已修正并保留日志。`make inventory` 为 343 个代码文件、77057 行。LOCATE 剩余解析错误文案、临时表及 11 处级联；完整转换、字符集及协议元数据等缺口仍在。[逐文件与工程证据](docs/mo-regression.md#2026-11-13-类型化字符串赋值共同依赖定向验收)。

### 2026-11-13 — 字符串标量表达式共同依赖（未提交、阶段未通过）

- Added：基于原 INSTR/SUBSTRING_INDEX/LOCATE 失败接续独立单列标量子查询与 ISNULL，复用已有子查询事务、鉴权、预算及表达式 owner；相关、行值、LIMIT、持久视图及 UPDATE/DELETE 子查询仍拒绝，不新增 ABI、存储格式或依赖。标量值保留内核类型、空查询返回 NULL、多行按固定 MO 返回 internal error；JOIN 未限定列错误按固定 binder 保留无引号名称。
- Validation / Limitations：冻结候选 `0d5922df…` 三份直接官方原文件为 INSTR 91/0/0/0、SUBSTRING_INDEX 95/2/0/0、LOCATE 80/15/0/0（匹配/失败/忽略/异常）；严格完整通过 1 份、失败 2 份，无忽略、异常或基础设施错误。原 34 只执行两份，新增严格完整通过 INSTR 1 份，另 32 份未执行；LOCATE 在原范围之外。其余 1006 份及历史守护未重跑，不与前一搜索候选或重叠范围加总。三文件阶段及整块未通过，未提交推送、未启动全量。最终 `make check` 返回 0，Rust 389 通过、44 条件忽略，Go race/vet、真实客户端和恢复检查通过；旧读取器条件测试未单独重跑。`make inventory` 为 342 个代码文件、76657 行，逐文件行数、边界与无环检查通过。SUBSTRING_INDEX 剩余两处 DML 错误文案，LOCATE 剩余超长/解析文案、临时表及级联；完整转换、字符集及协议元数据仍有缺口。小测试三次失败和一次过早工程检查中止（143）的日志保留；最终 19 项小测试通过，[逐文件及工程证据](docs/mo-regression.md#2026-11-13-字符串标量表达式共同依赖定向验收)。

### 2026-11-13 — 字符串搜索、替换及切分冻结候选（未提交、整块未验收）

- Added：接续 REPLACE、INSTR/LOCATE、SUBSTRING_INDEX 与共用 FIND_IN_SET/FINDINSET、EMPTY、STARTSWITH/ENDSWITH、BIN；复用已有类型化转换、固定 Unicode 15 简单映射、绑定和 wire owner。原始字节匹配、字符位置、计数截断及 BIN 文本 signed CAST 按固定 MO 源码实现，增长结果在分配前受 4 MiB 预算检查；`memchr = 2.8.3` 从锁文件中的间接依赖提升为直接依赖。
- Added：补齐同组原文件所需 DATE_FORMAT 常用日历/时钟 token、标量 ABS 的整数/浮点/文本子集及 UINT64 取余。UINT64/BIGINT MOD 精确提升为 DECIMAL(38,0)，用 Rust i128 计算；窄整数 unsigned 转换、除零及失败批次沿用既有检查。周格式、动态格式表达式、ABS DECIMAL 及通用 DECIMAL 运算仍拒绝。
- Validation / Limitations：冻结候选 `9286ae29…` 的 `make check` 返回 0，Rust 386 通过、44 条件忽略；六份定向原文件严格完整通过 1（EMPTY，原 34 之外）、失败 5，无忽略、异常或基础设施错误。原 34 执行 3 份、严格通过 0、另 31 份未执行；历史守护和全量未重跑，后续标量接续须独立验收。新函数持久视图、普通 binary 列到数值及完整类型转换仍拒绝；外键、CTE、临时表、位聚合、持久 JOIN 视图、LOAD_FILE、DECIMAL 中间计算、字符集与完整协议元数据等缺口仍在。无 ABI、持久格式或部署变更，整块未交付。

### 2026-11-13 — 字符串扩展字面量共同入口冻结候选（未提交、整块未验收）

- Fixed / Added：接续 HEX 原文件的实际失败，保留 B'...' 与 0b... 的字节宽度及前导零，数值 CAST、XOR 和整数比较复用受检转换；普通二进制列不隐式取得字面量数值属性。DATE/TIME/TIMESTAMP 类型化字面量按 MO 对应单参数函数接入既有日期、时长与会话时区 owner，并用于字符串转换。新表达式持久视图仍拒绝，无新依赖、ABI 或存储格式变动。
- Fixed：CHAR_LENGTH 的 UINT64 结果可按 MO fixedTypeCastRule1 与 UINT64、较窄整数做受检加、减、乘；NULL 传播，溢出及负数转无符号拒绝，失败 DML 保持原子性。BIGINT 混合需 DECIMAL128、除法及新算术持久视图仍明确拒绝。
- Fixed：字节字面量在字符串计数、截取位置、OCT、数值算术、一元正负号、整数及浮点赋值与默认值中按数值上下文转换；字符串输入保留原始字节，两个字符串相加仍按 MO 的 CONCAT 规则。INSERT SELECT 只给显式投影中的直接字面量保留数值属性，不将普通二进制列或派生表达式误作数字。默认数值归一存储，补失败批次和重启回读验证；通配符投影的字节到数值转换仍明确拒绝。
- Validation / Limitations：本未提交候选 SHA `35d38860…` 仅串行运行 4 份直接相关官方原文件：严格完整通过 2 份、失败 2 份。其余 1005 份未执行，原 34 目标中另 32 份未执行；历史守护未重跑，不与旧候选或重叠范围加总。整块尚未验收通过，未提交推送、未启动 1009 全量。最终 `make check` 返回 0：Rust 381 通过、44 条件忽略，Python 18 项、格式、Clippy、发布构建、Go race/vet、真实客户端及 native/SQL 强杀恢复检查通过。真实 v60 读取器拒读 v61 的建表/ALTER/视图条件测试已单独通过；其余旧读取器条件项未逐一补跑。`make inventory` 为 341 个代码文件、75486 行，逐文件物理行数、跨语言边界及模块无环检查通过。 [逐文件与限制](docs/mo-regression.md#2026-11-13-字符串扩展字面量共同入口定向验收)。

### 2026-11-13 — 字符串扩展二进制持久列接续（未提交、验收中）

- Added：BINARY(0..255)、VARBINARY(0..65535)、BLOB 及三种 BLOB 别名，复用类型化 JSON 行、redb 事务、默认值、ALTER、普通视图和二级索引；首次有效持久化同事务提升最低读取版本至 v61，失败、回滚和无操作不升级，删除不降级。BLOB 索引及非整数主键继续明确拒绝。
- Changed：文本/二进制 CAST 和 BINARY 标量复用既有精确数值及时间展示。按固定 MO 源码区分显式 BINARY CAST 的字节截断/补零、普通字符赋值的 rune 长度检查和数字/时间赋值的字节长度检查。二进制组合、REPEAT、TRIM、SPLIT_PART 和 GROUP_CONCAT 保留原始字节，按 rune 操作的函数对每个无效字节生成替代字符。Go 增加显式 Binary 参数，保留普通 []byte 的 UTF-8 文本契约，支持 BLOB wire 参数、空值及原始字节结果和有限 metadata；仍属于未发布 ABI 14 候选。
- Fixed：旧向量边界测试改为验证真实向量到 TEXT 仍拒绝，并明确断言合法字符串到 TEXT 成功；第二次工程门禁因该过时断言失败，修正后重新验证，失败日志保留。
- Fixed / Added：根据冻结候选原文件失败，整数列赋值复用数值 owner 接收受检 UINT64（含 CHAR_LENGTH 结果）；新增原始字节及有限数值 HEX，BINARY/VARBINARY/BLOB 有效 UTF-8 可进入现有 LIKE 路径。非 UTF-8 LIKE 明确拒绝，常量模式优化与完整 Unicode 语义仍有差异；见 ADR 0119。
- Validation / Limitations：最终候选（SHA `473b4333…`）集中执行 6 份直接原文件：严格完整通过 2、失败 4，无忽略、异常或基础设施错误；其余 1003 份（含原 34 目标另 31 份）未执行，历史守护未重跑。整块未通过验收，未提交推送、未启动全量。最终 `make check` 返回 0，Rust 377 通过、44 条件忽略，Go race/vet、真实客户端及恢复检查通过；真实 v60 读取器拒读 v61 单独通过，其余条件项未逐一补跑。 `make inventory` 为 341 文件、74780 行，边界及无环检查通过。非 UTF-8 LIKE/文本列赋值、完整转换和协议元数据仍有缺口；[逐文件及工程证据](docs/mo-regression.md#2026-11-13-字符串扩展二进制列与表达式定向验收)。

### 2026-11-13 — 字符串扩展共同依赖接续（未通过阶段验收）

- Added：复用 TEXT 的三种类型别名、TRIM、SPLIT_PART、数值 OCT 和真正的 GROUP_CONCAT 聚合路径，支持多参数、NULL、tuple DISTINCT、SEPARATOR 及预算检查；无新增依赖或持久表示，原 case/result 不改。三份直接原文件定向验收结果见下，整块能力尚未验收。
- Fixed：空表上的整数/文本比较仍校验常量转换；新混合比较持久视图拒绝。OCT 按 MO 的 DECIMAL → DOUBLE 及偶数舍入处理，并拒绝未实现的纯 DECIMAL 中间计算。
- Fixed：明确历史守护的文件状态 passed 45 包含严格完整通过 42、含忽略 3；忽略不计完整通过。未启动全量，当前候选新增严格完整通过 1 份 LPAD/RPAD；SPACE 含忽略、REPEAT 仍失败，不加总历史守护。

- Changed：2026-11-13 共同依赖接续：新增 FROM_UNIXTIME 单数值参数、TO_DATE/STR_TO_DATE 字符串解析，复用 chrono 日历校验、bigdecimal 精确拆秒及会话时区；支持数字年月日、月份名、时分秒、小数秒、12 小时制、复合时间及跳过字符 token，未实现的格式化版 FROM_UNIXTIME 明确拒绝。动态格式按 MO binder 返回 DATE。解析失败返回 NULL；零年不在现有日期类型范围。新增 BINARY 标量及十六进制字节字面量，普通/预处理结果可携带零字节和非 UTF-8；该阶段填充转换只接受有效 UTF-8，二进制列与二进制 GROUP_CONCAT 未实现；后续接续见本文件首条记录。IS TRUE/FALSE 族、二进制整数字面量、signed XOR 及整数/文本比较复用检查转换。新增定义继续拒绝持久视图，不变更现有存储格式。Go/Rust JSON ABI 因 binary 值变体升至 14，双向混链门禁已验证；工程门禁结果另行登记，三文件阶段仍未通过。

- Validation / Limitations：三份直接原文件为 LPAD/RPAD 110/0/0/0、REPEAT 107/1/0/0、SPACE 55/0/2/0（匹配/失败/忽略/异常）；原输入未改，无基础设施错误。REPEAT 的原表头连续空格被固定 tester 解析为两列，独立复现且保留 failed；不改产品输出或比较器迎合。其他 1006 份未运行，历史守护未重跑；阶段未全部通过，未提交推送。ABI 13/14 同版本两组成功、混版本两组拒绝；最终 `make check` 返回 0，Rust 366 通过、43 条件忽略，Python 18 项、格式、Clippy、构建、Go race/vet、真实客户端及恢复检查通过；旧读取器条件测试未单独执行。`make inventory` 记录 337 文件、73212 行，边界和无环检查通过；源码、构建产物及官方输入摘要均已核对。详见[定向验收](docs/mo-regression.md#2026-11-13-字符串扩展共同依赖定向验收)。

### 2026-11-13 — 有界字符串填充和重复

- Added：`LPAD`、`RPAD`、`REPEAT`、`SPACE` 的有界类型子集，复用字符串转换并检查 Unicode 位置、重复字节数和长度上限；未改变依赖、ABI 或存储格式。支持精确 DECIMAL 计数、字面量与显式浮点的不同转换、浮点及日期时间字符串展示；字符串 `+` 复用连接预算。复合 DECIMAL 表达式、二进制字符串及持久视图仍受限；固定源码与隔离镜像的部分转换不同。[设计和参考](docs/adr/0119-string-expansion.md)。
- Fixed：绑定层区分 FLOAT 与小数字面量混算和纯 DECIMAL 中间计算，恢复 `REPEAT(s,float_column*0.2)`，并在常规查询及绕过绑定的赋值入口保留纯 DECIMAL 拒绝。
- Fixed：70 段相加的预算测试暴露左结合 AST 绕过 parser 递归上限而栈溢出；SQL owner 在 infix 克隆和绑定前限制 AST 表达式深度为 24，宽而浅的相加仍按结果预算拒绝。超过深度的其他 SQL 和旧持久定义也会显式拒绝，属于资源兼容限制。
- 接续验证：本轮完成转换和表达式共同依赖后集中验收；结果见下方接续记录。首次编译因闭包生命周期失败，已修复；定向测试发现日期时间展示与预处理入口限制，已核对并修正；首次 `make check` 因 Clippy 拒绝临时分配比较返回 2，修复后重跑；第二次门禁在新增长链测试中以 SIGABRT 失败，补齐深度保护后再次验证。
- 继承阶段证据：34 份目标官方文件仍全部失败，同夹具新增 195 次匹配、丢失 0 次，45 份既有通过文件保持；范围内其他文件存在异常及清理连接错误，526 份未进入本阶段运行范围。原 case/result 和资源树前后摘要一致；详见[阶段回归](docs/mo-regression.md#2026-11-13-字符串填充与重复阶段回归)。
- 接续结果：`make check` 返回 0，Rust 362 项通过、43 项条件忽略，Python 18 项、格式、Clippy、发布构建、Go race/vet、真实客户端及恢复检查通过；旧版读取器条件测试未单独运行。`make inventory` 记录 [336 个代码文件、71939 行及逐文件物理行数](docs/code-size-report.md)。最终二进制 `67b74e74bca68dbf3fc0f2ca6ef84261c71762b63c822fb75662fb3155bd06c3` 的 34 份目标仍全部失败，45 份既有通过文件保持，**新增完整通过为 0**；相对继承候选新增 27 次匹配、丢失 0 次，不能当作能力完成。范围内无记录的基础设施错误，526 份未选，未启动 1009 文件全量。[最终证据及剩余依赖](docs/mo-regression.md#2026-11-13-字符串扩展接续验收)。

### 2026-11-13 — 日期时间字段提取二进制全量回归

- Changed：固定最终二进制的 72 领域对 1009 份官方原文件均取得报告，234 份含异常文件逐份隔离复跑；混合口径 **45 通过、952 失败、7 上游忽略、4 异常、1 未执行**，语句匹配/不一致/忽略/异常 **43081/50013/1179/2029**。两份失败文件另有清理写事务冲突；既有 42 份通过项和阶段新增的 3 份保持。混合口径不是一次跨领域端到端执行，详见[全量回归和聚类](docs/mo-regression.md#2026-11-13-日期时间字段提取二进制全量与隔离复跑)。
- 验证：本记录不修改程序；二进制与上一阶段 `make check` 所验版本一致，原 case/result 清单及资源树前后核对一致。从同二进制、范围和夹具且经摘要核验的报告复用 15 个领域和 13 个单文件；领域及隔离编排分别因用例失败和清理错误返回 1，未将忽略、异常或未执行计为通过。

### 2026-11-13 — 有限日期时间字段提取

- Added：`YEAR`、`MONTH`、`DAY`、`DAYOFMONTH`、`DAYOFWEEK`、`DAYOFYEAR`、`WEEKDAY`、`QUARTER`、`HOUR`、`MINUTE`、`SECOND`、`MICROSECOND` 的有限类型子集；TIMESTAMP 使用会话时区，绕过常规绑定的求值入口也检查类型及参数个数。无需新依赖、ABI 或存储格式；部分转换、持久视图、错误和协议元数据仍受限，TIME `HOUR` 与隔离 MO 镜像存在差异。[参考与边界](docs/adr/0118-temporal-components.md)。
- 官方原 case：最终二进制的 33 份目标为 3 通过、30 失败，语句匹配/不一致/上游忽略/异常为 1932/1321/6/0，无目标文件基础设施错误或未执行；此前 42 份通过项按原上下文保持。目标同夹具新增 313 次匹配、丢失 0 次，匹配含预期错误和清理；守护范围内其他文件仍有异常或未执行，未选范围未在此统计。[原用例和补充差分](docs/mo-regression.md#2026-11-13-日期时间字段提取阶段回归)。
- 验证：`make check` 返回 0，Rust 358 项通过、43 项按条件忽略，Python 18 项、格式、Clippy、发布构建、Go race/vet、真实客户端及恢复检查通过；构建与原用例二进制 SHA-256 均为 `ba70c2b64c0a5c920eed0dc477c560d24cc52fc157b4795b77e1314497bef04d`。`make inventory` 记录 [335 个代码文件、71158 行](docs/code-size-report.md)；旧版读取器条件测试未单独运行。逐行重复绑定的性能及完整 MO 对外行为尚未验证。

### 2026-11-13 — 有限标量除法与取模

- Added：有符号整数、32 位及以下无符号整数和有限 FLOAT/DOUBLE 子集支持 `/`、`DIV`、`%`、中缀及函数 `MOD`；修正解析器的结合性和无效输入 panic，普通查询已求值除零返回 NULL，严格 DML 返回错误，失败写入保持语句原子性。未增加依赖、ABI 或存储格式；精确十进制、部分混合类型、动态 SQL 模式及新算术持久视图仍受限。参考及边界见 [ADR 0117](docs/adr/0117-scalar-division.md)。
- 官方原 case：固定最终二进制运行 72 领域的 1009 份原文件，并隔离复跑 234 份含异常文件；混合口径为 **42 通过、955 失败、7 上游忽略、4 异常、1 未执行**，语句匹配/不一致/忽略/异常 **42768/50326/1179/2029**，另有两份失败文件清理写事务冲突。此前 42 份通过项保持，45 份目标同夹具新增 162 次匹配、丢失 0 次，均仍失败；匹配含预期错误和清理，混合口径不是跨领域端到端执行。[全量、阶段范围及异常](docs/mo-regression.md#2026-11-13-标量除法二进制全量与隔离复跑)。
- 验证：最终源码的 `make check` 已完成，Rust 353 项通过、43 项按条件忽略，Python 18 项、格式、Clippy、Go race/vet、真实客户端及恢复检查通过；`make inventory` 记录 [332 个代码文件的物理行数](docs/code-size-report.md)。工程构建与最终原用例二进制 SHA-256 均为 `6fcfcc4d5ba7625f6a5d6a61938d4f7c108c84f94a7715f13ab6060861520b18`；旧读取器条件测试未在本阶段单独运行。

### 2026-11-13 — 数值 CAST 二进制全量回归记录

- Changed：固定数值 CAST 二进制执行 72 领域的 1009 份官方原文件，234 份含异常文件逐份隔离复跑；混合口径 **42 通过、955 失败、7 上游忽略、4 异常、1 未执行**，语句 **42601/50493/1179/2029**，两份清理写事务冲突与失败状态重叠，既有 42 份通过项保持。11 份按原文件声明系统身份补跑后仍失败但异常为零，未替换主口径。领域和隔离编排均返回 1；混合结果不是跨领域端到端运行。[逐文件、复用、聚类及限制](docs/mo-regression.md#2026-11-13-数值-cast-二进制全量与隔离复跑)。
- 验证：本记录未修改程序；最终二进制与上一阶段 `make check` 和 `make inventory` 所验版本摘要一致，原 case/result 清单及资源树前后核对一致。复用同二进制、同范围并核验过的 28 个 tester 报告；异常、上游忽略、未执行和基础设施错误未计为通过。

### 2026-11-13 — 数值 CAST 子集

- Added：整数、浮点、布尔和字符串到整数及浮点的有限显式 CAST，含 SIGNED/UNSIGNED 的 INT/INTEGER 别名；复用现有绑定、求值、预处理及事务路径，不新增依赖、ABI 或存储格式。负浮点转无符号、带精度的类型、DECIMAL/日期时间来源、持久视图及完整错误和元数据仍未对齐；十六进制浮点文本与含下划线的浮点文本暂明确拒绝。[参考和边界](docs/adr/0116-numeric-cast.md)。
- 官方原 case：固定二进制的 484 份已选原文件为 **42 通过、424 失败、1 上游忽略、16 异常、1 未执行**，语句匹配/不一致/忽略/异常为 **16194/17277/416/1500**，无记录的基础设施错误；当时另 525 份未在该二进制重跑，后续已有全量领域报告。此前 42 份通过项保持，43 份目标同夹具新增 77 次匹配、丢失 0 次，均仍失败；`function/func_cast.test` 从 48/74 变为 68/54。匹配含预期错误和清理，混合范围不是跨领域端到端执行。[原用例与口径](docs/mo-regression.md#2026-11-13-数值-cast-阶段回归)。
- 验证：最终 `make check` 返回 0，Rust 352 通过、43 按条件忽略，Python 18 项、Clippy、格式、Go race/vet、真实客户端及恢复检查通过；`make inventory` 记录 [329 个代码文件、69943 行](docs/code-size-report.md)。工程构建与最终原用例二进制 SHA-256 均为 `1c381f839719fabe686c11c356bea23ec7ea85ccfc84fa3b6b86fb153a725ae0`。首次门禁因 Clippy 返回 2，之后两次发现转换边界问题而主动中断，均未计通过；旧读取器条件测试未在本阶段单独运行。

### 2026-11-13 — 有界整数 generate_series 与官方全量回归

- Added：非相关整数 `generate_series` 接入既有来源绑定、逐表鉴权和事务路径，支持有限过滤、聚合、JOIN、预处理和 INSERT SELECT；生成前检查长度与预算，执行中检查取消。不新增依赖、ABI 或存储格式；日期时间系列、相关 APPLY、其他表函数和大结果流式执行仍未实现。[设计与参考](docs/adr/0115-integer-series.md)。
- 官方原 case：72 个领域的 1009 份文件均有报告，234 份含异常文件逐份隔离复跑；混合口径 **42 通过、955 失败、7 上游忽略、4 异常、1 未执行**，语句 **42524/50570/1179/2029**，另有 2 份清理写冲突，既有 41 份通过项保持。原 `function/table_func_generate_series.test` 的同夹具对照从 5/51 到 26/30（匹配/不一致），文件仍失败；`dml/update/update_workspace.sql` 从 41/4 到 45/0。此前 480 份范围中，232 份同范围可比文件新增 43 次匹配、丢失 10 次；丢失涉及已有扫描和连接中间结果预算，另外 248 份不可比。混合结果不是跨领域端到端执行。[逐文件证据与聚类](docs/mo-regression.md#2026-11-13-整数系列二进制全量与隔离复跑)。
- 验证：`make check` 返回 0，Rust 350 项通过、43 项按条件忽略，Python 18 项、格式、Clippy、Go race/vet、真实客户端和恢复检查通过；工程构建与官方回归二进制 SHA-256 均为 `38c73a8bbeeb143c9b834975ff011f726f5d6fdae9b6620c9df981ff94ccfa08`。`make inventory` 通过，记录 [326 个代码文件、69366 行](docs/code-size-report.md)；旧版读取器条件测试未单独运行。

### 2026-11-13 — 大对象事务范围清理

- Fixed：`DROP TABLE`、`DROP DATABASE`、`TRUNCATE` 和 `DROP INDEX` 在现有 redb 写事务中按租户和对象范围删除行或索引，不再因预先物化对象键集而受到 16 MiB/10 万条扫描预算拒绝。显式事务仍可回滚，首次修改后不再响应取消；存储错误丢弃事务并停用引擎。redb 仍有资源成本，无新存储格式、ABI 或依赖；范围及参考见 [ADR 0114](docs/adr/0114-range-cleanup.md)。
- 官方原 case：30 个范围共 480 份文件为 **41 通过、421 失败、1 上游忽略、16 异常、1 未执行**，另有 1 份带同步连接错误；此前 41 份通过项保持，529 份本阶段未选。相同上下文下，`window/window.sql` 中原先丢失的删表和删库重新匹配；两个事务插入文件仍失败，但未再出现删库清理错误。[结果与口径](docs/mo-regression.md#2026-11-13-事务范围清理阶段回归)。
- 验证：最终 `make check` 返回 0，Rust 347 项通过、43 项按条件忽略，Python、格式、Clippy、Go race/vet、真实客户端及恢复检查通过；跨租户测试在检查期间补强，已单独运行并复跑全目标 Clippy。超过 100000 行、超过 16 MiB、事务回滚、索引恢复、故障注入及进程强杀测试通过；真实断电、满盘与完整迁移回退未验证。`make inventory` 通过，记录 [323 个代码文件、68817 行](docs/code-size-report.md)；工程构建与官方回归二进制 SHA-256 均为 `f246bd3cc0fd42f1c3886b07a41e55edab29a5d245d914582468806ba1cc5557`。
- 开发验证记录：首次 `make check` 因旧测试仍预期超预算删库失败而返回 2，改为验证新行为的事务回滚和提交后通过。大对象定向测试最初分别因缺少 trait 导入和 `SHOW INDEX` 的主键计数预期错误失败，修正后通过。

### 2026-11-13 — 有界 INSERT SELECT 及官方全量回归

- Added：`INSERT ... SELECT` 复用既有查询、来源鉴权及目标事务和约束路径，来源在写入前物化；覆盖自读、空结果列数、预处理、权限撤销、事务回滚及失败原子性。不新增依赖、ABI 或存储格式；CTE、UNION、表函数、IGNORE、冲突更新、完整转换和大结果 spill 尚未实现。[设计与参考](docs/adr/0113-insert-select.md)。
- 官方原 case：72 领域的 1009 份文件均有报告，234 份含异常文件逐份隔离复跑；混合口径 **41 通过、956 失败、7 上游忽略、4 异常、1 未执行**，语句 **42258/50836/1179/2029**，5 份另有基础设施错误；既有 41 份通过项保持。153 份同夹具可比目标新增 258 次匹配、丢失 4 次，另 52 份不可比。丢失涉及并发重试及超过扫描预算后删表、删库失败；不是无回退，混合结果也不是跨领域端到端执行。[逐文件与失败原因](docs/mo-regression.md#2026-11-13-insert-select-二进制全量与隔离复跑)。
- 验证：最终 `make check` 返回 0，Rust **340 通过、43 按条件忽略**，Python、格式、Clippy、Go race/vet、真实客户端和恢复检查通过；首次检查因 Clippy 参数数量失败，调整后重跑。`make inventory` 通过，记录 [322 个代码文件、68618 行](docs/code-size-report.md)，构建二进制和官方回归 SHA-256 均为 `0ad3f8d67f97743b8eb4c8afddf0b8b1c3753fd4ddc48624a557f12ed7fb6eae`。隔离 MO 4.2.8 / Connector-J 的 30 步探针，旧版/本版完整输出分别有 21/9 步不同；镜像与固定源码是否同版 **Unverified**。另一个 11 步探针验证所测显式事务唯一冲突未留下部分写入，完整并发和故障行为仍未验收。

### 2026-11-13 — TIME 二进制全量回归记录

- Changed：冻结 `9eee1dc` 二进制的 72 领域和 234 份异常文件隔离复跑已完成；1009 份官方原文件混合口径 **41 通过、956 失败、7 上游忽略、4 异常、1 未执行**，另两份有清理写冲突，既有 41 份通过项保持。混合结果不是一次跨领域端到端运行。原 case/result 和资源树摘要一致，逐文件及共同根因见[全量记录](docs/mo-regression.md#2026-11-13-time-二进制全量与隔离复跑)。
- 验证：本记录汇总已经执行的测试，不修改程序；领域与隔离编排均返回 1。未执行、异常、上游忽略和基础设施错误没有计为通过。

### 2026-11-12 — TIME 列和客户端协议子集

- Added：有符号 TIME 持续时间、0–6 位精度、有限赋值/默认值/CAST、比较、单列主键及二级唯一索引、分组、MIN/MAX 与文本和预处理协议路径。复用现有解析、事务和存储组件，不增加依赖；完整输入、转换、函数和算术仍有缺口。[参考、存储和兼容边界](docs/adr/0112-time-columns.md)。
- Fixed：初版 TIME 格式升级遗漏 v58 必需索引目录，会使无索引表和视图重启失败；现将目录和 v60 升级放在同一事务。真实 v59 读取器拒读 v60；格式不降级，真实断电、满盘及完整迁移回退未验证。Go/Rust ABI 升至 13，真实 ABI 12/13 双向混链均拒绝。原 result 空字符串预期为 NULL，而实现保存零；固定源码对应服务行为 Unverified。
- 官方阶段回归：114 份相关及守护原文件 **41 通过、73 失败**，语句匹配/不一致/上游忽略/异常 **5406/4696/63/214**；214 条异常集中于一份系统身份连接失败文件，此前 41 份通过项保持，另外 895 份未在最终二进制重跑。同夹具的 41 份目标新增 327 次匹配、丢失 0 次；包含预期错误和清理，不等同新增能力数。[逐文件与初版记录](docs/mo-regression.md#2026-11-12-time-列阶段回归)。
- 定向验证：TIME 建表、加列、视图和索引目录初始化经过故障注入与进程强杀恢复，验证格式与行状态；无索引重启、主键/唯一冲突、回滚、上下界、真实客户端 TIME 二进制参数和非法报文通过。隔离 MO 4.2.8 / Connector-J 的 26 步中旧版/最终版分别有 25/8 步完整输出不同；镜像与固定源码是否同版 Unverified。
- 工程验证：`make check` 日志已执行至最终版本命令，Python 18 项、Rust **342 通过、43 按条件忽略**、格式、Clippy、Go race/vet、真实客户端及恢复检查无失败；最终版本命令另行确认返回 0，原 `make check` 的进程退出码未留存。43 项中 41 项需旧读取器；v59 的 TIME 读取门禁已单独验证，其余本阶段未补跑。`make inventory` 通过，记录 [319 个代码文件共 68243 行](docs/code-size-report.md)；工程构建与最终官方阶段回归二进制 SHA-256 均为 `d02093e925092dc445bf63e5c6e84a350de408dd24ee711e249b8548ab98bc5c`。

### 2026-11-12 — 主键更新二进制全量回归记录

- Changed：冻结 `2e73ff2` 二进制执行 1009 份官方原文件，234 份含异常文件逐份隔离复跑；混合口径 **41 通过、956 失败、7 上游忽略、4 异常、1 未执行**，3 份另有同步超时或清理写冲突，既有 41 份通过项保持。领域与隔离命令均返回 1；混合结果不是一次跨领域端到端运行。原 case/result 及资源树摘要未变，逐文件、异常和根因聚类见[全量记录](docs/mo-regression.md#2026-11-12-主键更新二进制全量与隔离复跑)。
- 验证：本记录未修改程序；冻结二进制与上一阶段 `make check`、`make inventory` 所验版本摘要一致。未执行、异常、上游忽略和基础设施错误没有计为通过。

### 2026-11-12 — 非自增单列主键更新

- Added：BOOL、整数、DATE、DATETIME、TIMESTAMP 非自增单列主键的有限更新，支持批量键交换，主键和二级唯一索引冲突时保持整句原状，行与索引在同一事务提交或回滚。复用 redb 与现有行键，不新增依赖、ABI 或存储格式；复合主键、外键、自增列更新、UPDATE JOIN 和完整错误仍有缺口。[参考、边界及恢复条件](docs/adr/0111-primary-key-update.md)。
- Changed：单表 UPDATE 的赋值从原始行求值，匹配但未改变的行也计入影响行数；这是面向 MO 的用户可见语义变化。隔离参考中主键置 NULL 的错误码仍与本实现不同。
- 官方阶段回归：121 份相关及守护原文件 **41 通过、80 失败**，语句匹配/不一致/上游忽略/异常 **7793/4702/222/0**，无文件级异常、未执行或基础设施错误；此前 41 份通过项保持，其他 888 份本阶段未重跑。48 份目标相同夹具的成功 SQL 多重集新增 177 次、丢失 0 次；匹配包括预期错误和清理。[范围、差分和逐文件证据](docs/mo-regression.md#2026-11-12-非自增单列主键更新阶段回归)。
- 定向验证：真实客户端服务端预处理和重启通过；主键交换和迁移均经过自动、隐式、显式事务的故障注入与进程强杀测试，校验恢复后的行和二级索引。隔离 MO 4.2.8 / Connector-J 三组探针分别有 4/39、1/30、1/13 步输出不同；镜像与固定源码是否同版 **Unverified**。真实断电、满盘和完整迁移回退未验证。
- 工程验证：`make check` 通过，Rust **338 通过、42 按条件忽略**，Python、Go race/vet 及真实客户端通过；其中 40 项忽略需要指定旧版读取器，未单独复测。检查期间仅补充了键迁移故障测试，随后已单独运行该完整故障测试及全目标 clippy。`make inventory` 通过，[316 个代码文件共 67456 行](docs/code-size-report.md)；工程构建与阶段回归二进制摘要一致。

### 2026-11-12 — 字符串截取二进制全量回归记录

- Changed：冻结 `621c8ee` 二进制执行 1009 份官方原文件，234 份含异常文件逐份隔离复跑；混合口径 **41 通过、956 失败、7 上游忽略、4 异常、1 未执行**，3 份另有同步超时或清理写冲突，此前 41 份通过项保持。领域和隔离命令均返回 1；混合结果不是一次跨领域端到端运行。原始输入与资源摘要一致，逐文件、异常和根因聚类见[全量回归](docs/mo-regression.md#2026-11-12-字符串截取二进制全量与隔离复跑)。
- 验证：本阶段仅汇总已完成的运行，不修改程序；二进制与上一阶段 `make check`、`make inventory` 所验版本摘要一致。未执行、异常、上游忽略和基础设施错误没有计为通过。

### 2026-11-12 — 字符串截取

- Added：`SUBSTRING`/`SUBSTR`/`MID`、`LEFT` 和 `RIGHT` 的有界子集，支持 Unicode 码点、正负位置、NULL、整数和部分文本/浮点索引，以及既有过滤、分组、写入、事务和预处理。参数转换错误不会被其他 NULL 参数吞掉。DECIMAL 等转换、持久视图、字符集及部分字段标签仍有缺口；复用现有依赖与预算，无新 ABI 或存储格式，参考和边界见 [ADR 0110](docs/adr/0110-string-slices.md)。
- 官方阶段回归：95 份相关及守护原文件为 **41 通过、54 失败**，语句匹配/不一致/上游忽略/异常 **2851/1777/24/0**；此前 40 份通过项保持，另有 914 份本阶段未重跑。23 份目标同夹具新增 193 次匹配、丢失 0 次；`function/func_string_right.test` 从 9/19 变为 28/0 并通过。匹配包括预期错误与清理。[逐文件和回归口径](docs/mo-regression.md#2026-11-12-字符串截取阶段回归)。
- 定向验证：字符串函数测试 6 项通过。隔离 MO 4.2.8 / Connector-J 的主探针由 21/24 步完整输出不同降为 5/24；整数转换探针由 10/10 降为 1/10，NULL 与错误顺序探针由 5/6 降为 0/6。参考镜像与固定源码是否同版 **Unverified**；[探针](compatibility/results/2026-11-12-string-slice-probe-macos-arm64.json)、[转换](compatibility/results/2026-11-12-string-slice-conversion-macos-arm64.json)和 [NULL](compatibility/results/2026-11-12-string-slice-null-macos-arm64.json) 不替代官方原 case。
- 工程验证：`make inventory`、`make check` 通过；Rust 测试默认忽略 42 项，其中 40 项需要指定旧版读取器，本阶段未单独复测旧版读取器。

### 2026-11-12 — 字符串裁剪、反转及大小写转换

- Added：`LTRIM`、`RTRIM`、`REVERSE`、`UPPER`/`LOWER` 及别名的有界字符串、整数、BOOL、DATE 和 NULL 子集；支持既有过滤、分组、写入、事务和预处理路径。裁剪只去 ASCII 空格，反转按 Unicode 码点，大小写使用 Unicode 15 简单映射；复用现有包与 4 MiB 预算，无新依赖、ABI 或存储格式。DECIMAL 等隐式转换、持久视图、完整字符集和部分元数据仍有缺口，参考与取舍见 [ADR 0109](docs/adr/0109-string-transformations.md)。
- 官方阶段回归：92 份相关及守护原文件为 **40 通过、52 失败**，语句匹配/不一致/上游忽略/异常 **2544/2167/50/0**；此前 40 份通过项保持，其他 917 份本阶段未重跑，无基础设施错误。20 份目标同夹具新增 59 次匹配、丢失 0 次；匹配包含预期错误和清理。[逐文件及口径](docs/mo-regression.md#2026-11-12-字符串转换阶段回归)。
- 定向验证：字符串函数 4 项测试通过；实际简单大小写实现与 Go 1.25.7 Unicode 15 的 1,112,064 个有效码点一致。隔离 MO 4.2.8 / Connector-J 的 22 步探针中旧版/新版分别有 19/5 步完整输出不同，新版唯一数据或错误码差异是明确拒绝的 DECIMAL 转换；镜像与固定源码是否同版 **Unverified**。[探针](compatibility/results/2026-11-12-string-transform-probe-macos-arm64.json)和[Unicode 证据](compatibility/results/2026-11-12-string-simple-unicode-macos-arm64.json)不替代官方原 case。
- 工程验证：`make check` 通过，Rust 334 项通过、42 项按条件忽略，Go race 和 vet 通过；`make inventory` 通过，报告 314 个代码文件、66768 行。最终构建与官方阶段回归冻结二进制 SHA-256 均为 `763f070edcc54843ea5b5382a92754df37ca884f37d06d7195c45adda796601f`。

### 2026-11-12 — 删列与重命名二进制全量回归记录

- Changed：冻结 `d15b35d` 二进制，运行 72 领域的 1009 份官方原文件并隔离复跑全部 234 份含异常文件；混合口径 **40 通过、957 失败、7 上游忽略、4 异常、1 未执行**，两份清理写事务冲突与失败状态重叠，此前 40 份通过项保持。领域命令因不一致返回 1，隔离编排因清理错误返回 1；混合结果不是一次跨领域端到端运行。原 case/result 和资源树前后摘要一致。[逐文件与聚类证据](docs/mo-regression.md#2026-11-12-删列与重命名二进制全量与隔离复跑)。
- 验证：本阶段未修改程序；冻结二进制与上一阶段 `make check`、`make inventory` 所验版本摘要一致。测试器的异常、上游忽略、未执行和基础设施错误均未计为通过。

### 2026-11-12 — 单列删除与重命名

- Added：有限 `ALTER TABLE ... DROP COLUMN` 和 `RENAME COLUMN`，复用数据库 ALTER 权限并在同一事务调整表、索引、行和嵌套通配视图；删除复合唯一索引中的列会检查剩余键，删除主键列重建内部行身份。移动的自增列保留原计数器槽位，首次保存槽位沿用 v59 格式门禁；最后一个自增列删除后旧 sidecar 对象不再引用。扫描受预算限制，外键、复合主键、多列、MODIFY/CHANGE、完整视图依赖及在线大表变更仍未实现，详见 [ADR 0108](docs/adr/0108-alter-column-reshape.md)。
- 官方阶段回归：113 份相关及守护原文件 **40 通过、73 失败**，语句匹配/不一致/上游忽略/异常 **6177/5680/147/214**，此前 40 份通过项保持，另外 896 份本阶段未重跑；214 条异常来自一份原文件的系统会话连接失败。41 份目标同夹具成功 SQL 多重集新增 147 次、丢失 0 次，包含预期错误和清理；无超时或预备/清理错误。[逐文件与口径](docs/mo-regression.md#2026-11-12-删列与重命名阶段回归)。
- 开发验证：定向测试先确认旧程序返回 1235；新增测试首次编译缺少 `ReadableTable` 导入，修复后通过。首次 `make check` 在 Clippy 的测试局部变量检查处失败，修复后重新执行。已验证事务、租户授权、索引损坏拒绝、真实 v58 读者拒读及错误注入/进程强杀恢复。隔离 MO 4.2.8 / Connector-J 46 步补充探针，旧版/新版分别有 30/13 步完整输出不同，差异含自增预分配、视图错误码与元数据；沿用的参考输出未记录当时 Gson 摘要，镜像与固定源码是否同版 **Unverified**。[逐步证据](compatibility/results/2026-11-12-alter-reshape-probe-macos-arm64.json)不替代原 case。
- 补充回归：使用原文件声明的 `dump` 身份独立回放 `ddl/create_table_as_select.sql`，得到 **447 匹配、481 不一致、30 上游忽略、0 异常**，文件仍失败；该夹具不计入主统计。[补充证据](compatibility/results/2026-11-12-alter-reshape-dump-macos-arm64.json)。
- 最终验证：`make check` 返回 0，Rust 332 通过、42 项按条件忽略，Python 18 项、格式、Clippy、Go race/vet、真实客户端及恢复检查通过；`make inventory` 返回 0，记录 [314 个代码文件的物理行数](docs/code-size-report.md)。最终构建与官方阶段回归二进制 SHA-256 均为 `e96a2ee82144f23c1cf1f2f59319f5cdc098819608a06cfcf0eeae9088c11761`。真实断电、满盘和完整备份/迁移回退未验证。

### 2026-11-12 — 加列后保留自增计数器身份

- Fixed：在自增列前添加列时，将原计数器槽位随 schema 原子持久化，避免后续插入因位置变化找不到 sidecar 计数器而停止实例；回滚、重启及 TRUNCATE 维持各列计数。首次写槽位将主库存储格式提升至 v59，真实 v58 读取器拒读；已被旧程序错误重排的既存 schema 无法无歧义自动修复。依赖、参考和限制见 [ADR 0107](docs/adr/0107-stable-sequence-columns.md)。
- 官方阶段回归：122 份相关及守护原文件为 **40 通过、82 失败**；语句匹配/不一致/上游忽略/异常为 **8419/9101/196/417**，此前 40 份通过项保持，其他 887 份本阶段未重跑。417 条异常集中在四份文件的测试会话连接失败及后续语句未执行；无测试器超时或预备/清理错误。三份以原文件声明的系统身份补跑后异常为零但仍失败，不混入主口径。50 份目标同夹具的成功 SQL 多重集均无增减，包含预期错误和清理，不能当作新增能力数。[逐文件及补充回放](docs/mo-regression.md#2026-11-12-加列自增计数器阶段回归)。
- 验证：`make check` 返回 0，Rust 325 通过、41 按条件忽略，Python、格式、Clippy、Go race/vet、真实客户端和恢复检查通过；v58 旧二进制拒读另行实测通过。加列前后故障注入、进程强杀、格式损坏、回滚及重启检查通过；`make inventory` 记录 [313 个代码文件](docs/code-size-report.md)。最终构建与阶段回归二进制 SHA-256 均为 `05fa41e0da759309860a428969914d974b7a8336896518eed3d835856e6569e3`。隔离 MO 4.2.8/JDBC 探针修复了加列后的插入故障，50 步中仍有 27 步完整输出不同；镜像与固定源码是否同版 **Unverified**。真实断电、满盘和完整备份/迁移仍未验证。

### 2026-11-12 — 谓词子查询二进制全量回归记录

- Changed：冻结已通过工程门禁的 `e672556` 二进制，运行 72 领域的 1009 份官方原文件，再逐份隔离复跑全部 234 份含异常文件。混合口径 **40 通过、957 失败、7 上游忽略、4 异常、1 未执行**，两份清理写事务冲突与失败文件状态重叠；此前 40 份通过项保持。混合结果不是一次跨领域端到端运行，领域和隔离编排分别因不一致及清理错误返回 1。原 case/result、资源树摘要前后一致。[逐文件及聚类证据](docs/mo-regression.md#2026-11-12-谓词子查询二进制全量与隔离复跑)。
- 验证：未修改程序；冻结二进制摘要与上一阶段 `make check`、`make inventory` 构建产物一致。没有把异常语句、上游忽略或基础设施错误记为通过。

### 2026-11-12 — 独立谓词子查询

- Added：SELECT 中不引用外层列的 `EXISTS` / `NOT EXISTS` 和单列 `IN` / `NOT IN`，复用现有事务视图、来源绑定和逐对象鉴权，支持 NULL、空集合、部分嵌套与聚合。普通 `EXISTS` 在校验原查询后跳过未使用的输出值，保留去重、排序及分组所需求值；聚合/HAVING 消除及序号排序存在差异。相关、行值、标量及量词子查询、写入和持久视图仍未实现；逻辑资源上限和参考见 [ADR 0106](docs/adr/0106-independent-predicate-subqueries.md)。无新增依赖、ABI 或存储格式。
- 官方阶段回归：125 份相关及守护原文件为 **40 通过、85 失败**，语句匹配/不一致/上游忽略/异常为 **6332/4892/259/66**；此前 40 份通过项保持，其余 884 份未在本阶段重跑。66 条异常来自三个原文件中租户会话连接失败后的未执行语句；同夹具 54 份目标新增 142 次匹配、丢失 0 次，匹配包含预期错误和清理。[逐文件及口径](docs/mo-regression.md#2026-11-12-独立谓词子查询阶段回归)。
- 开发验证：`cargo test --locked -p mors-kernel --test predicate_subqueries` 初次因视图预处理未拒绝子查询失败；修复中一次因 visitor 调用不匹配而编译失败。投影修复后，首次编译因另一个会话上下文缺字段失败，补齐后 5 项定向测试通过。发现投影差异时主动中止了一次 `make check`，不计通过。隔离 MO 4.2.8 / Connector-J 的 29 步探针中候选 15 步完整输出不同，三处数据行差异为明确拒绝的相关、行值和跨类型空集合查询；另一个 29 步投影探针有 24 步完整输出不同，聚合/HAVING 另有一处行与错误差异。镜像与固定源码是否同版 **Unverified**。
- 最终验证：`make check` 返回 0；Rust 323 项通过、40 项按条件忽略，Python 检查、格式、Clippy、Go race/vet、真实客户端及恢复检查通过。`make inventory` 返回 0，记录 [312 个代码文件的物理行数](docs/code-size-report.md)；`git diff --check` 通过。最终构建与官方阶段回归的二进制 SHA-256 均为 `e4955a22d670f126654cf02ba0dd2fb696f1ae211697828fd62aafe57f5b315d`。

### 2026-11-12 — 数据库与表目录过滤

- Added：`SHOW DATABASES`、`SHOW TABLES` 支持 `LIKE` 和有限 `WHERE`，`SHOW TABLES FROM/IN` 可查询指定库；沿用租户事务视图、过滤表达式和指定库的权限检查。`SHOW FULL TABLES`、参数化过滤、快照及发布订阅等仍未实现，目录元数据与参考存在差异；无新依赖、ABI 或存储格式，见 [ADR 0105](docs/adr/0105-show-catalog-filters.md)。
- 官方阶段回归：93 份相关及守护原文件为 **40 通过、53 失败**，语句匹配/不一致/上游忽略/异常为 **3234/2141/37/0**，无基础设施错误；此前 40 份通过项保持，另 916 份本阶段未重跑。21 份目标在同夹具下新增 70 次匹配、丢失 0 次，匹配包含预期错误和清理。[逐文件证据及口径](docs/mo-regression.md#2026-11-12-数据库与表目录过滤阶段回归)。
- 验证：最终 `make check` 返回 0，Rust **318 通过、40 项按条件忽略**，Python 检查、格式、Clippy、Go race/vet、真实客户端和恢复检查通过；`make inventory` 返回 0，记录 [310 个代码文件物理行数](docs/code-size-report.md)。最终构建与原 case 回归二进制的 SHA-256 均为 `d962f910a599b99cd20e78ba5ab1358c36f26818a8921cb7f2848e03e47bd4a1`。隔离 MO 4.2.8 / Connector-J 探针的 23 步中 17 步完整输出不同，已支持查询的数据行一致；镜像与固定源码是否同版 **Unverified**。开发初期一次定向测试因 `Command::Show` 签名尚未同步而编译失败，修正后定向测试和最终门禁通过。

### 2026-11-12 — DISTINCT 二进制全量回归记录

- Changed：固定 DISTINCT 二进制运行 72 领域的 1009 份官方原文件，并隔离复跑全部 234 份含异常文件。混合口径为 **40 通过、957 失败、7 上游忽略、4 异常、1 未执行**；3 份基础设施错误与文件状态重叠。此前 40 份通过项保持；混合口径不是一次跨领域端到端运行。领域命令因不一致返回 1，隔离编排因清理错误返回 1；原 case/result 和资源树摘要前后一致。补充隔离回放两份有基础设施错误的文件，连接超时不再出现，另一份写事务冲突仍存在；两份均仍失败。范围及逐文件证据见[全量回归](docs/mo-regression.md#2026-11-12-distinct-二进制全量与隔离复跑)。
- 验证：未修改程序；该冻结二进制与前一阶段 `make check`、`make inventory` 的构建产物摘要一致。原始 tester 运行和隔离复跑的失败与清理错误没有计作通过。

### 2026-11-12 — 有界 SELECT DISTINCT

- Added：普通 SELECT 在投影后、排序和 LIMIT 前进行有界标量去重，支持现有单表、普通表连接、聚合和单派生来源；NULL 与浮点正负零复用分组相等键。排序支持有限别名和列位置，重复输出名、非投影排序、裸排序参数、JSON/向量去重及持久视图定义明确拒绝；去重状态单独限制为 4 MiB，不支持 spill。无新增依赖、ABI 或存储格式；完整 collation、排序和类型行为仍未完成，见 [ADR 0104](docs/adr/0104-select-distinct.md)。
- 官方阶段回归：147 份相关及守护原文件 **40 通过、107 失败**，语句匹配/不一致/上游忽略/异常为 **7151/6465/204/214**；此前 40 份通过项保持，其余 862 份未在本阶段重跑。214 条异常来自一份原文件的系统会话夹具；使用原文件声明的身份另行补跑后异常为零，文件仍失败。同夹具的 75 份目标新增 31 次匹配、丢失 0 次，匹配包括预期错误和清理；范围及证据见[回归记录](docs/mo-regression.md#2026-11-12-select-distinct-阶段回归)。
- 验证：最终 `make check` 返回 0，Rust 315 项通过、40 项按条件忽略，Python 检查、Go race/vet、真实客户端和恢复检查通过；`make inventory` 返回 0，记录 [309 个代码文件物理行数](docs/code-size-report.md)。构建与原 case 回归二进制 SHA-256 均为 `8d1df216266e161b9ffee3174b2a50b4053a6e63fa29b794a5f59e3282c48ad2`。隔离 MO 4.2.8 / Connector-J 的 23 步合成探针复用参考输出，最终候选数据行一致、15 步完整输出不同；镜像与固定源码是否同版 **Unverified**。`ORDER BY NULL` 和重复输出名的定向测试先失败，修正后通过；一次 `make check` 在发现后者时主动中止，不计为通过。

### 2026-11-12 — 派生表二进制全量回归记录

- Changed：固定派生表二进制，72 领域运行 1009 份官方原文件，再隔离复跑全部 234 份含异常文件。混合口径为 **40 通过、957 失败、7 上游忽略、4 异常、1 未执行**；另两份清理写事务冲突与文件状态重叠。此前 40 份通过项保持；混合口径不是一次跨领域端到端执行。领域命令因不一致返回 1，隔离编排因清理错误返回 1；原 case/result 和资源目录摘要前后一致。逐文件状态及口径见[全量回归](docs/mo-regression.md#2026-11-12-派生表二进制全量与隔离复跑)。

### 2026-11-12 — 有界单派生表来源

- Added：SELECT 支持一个带别名的非 LATERAL 派生来源，包括嵌套、部分列别名、内层现有普通表连接及内外层已有聚合。共享调用会话的事务视图，准备和执行时检查真实对象权限，物化结果累计超过 4 MiB 拒绝；不新增依赖、ABI 或存储格式。外层 JOIN、相关及表达式子查询、CTE、UNION、DISTINCT 和持久派生视图尚未实现，元数据仍有差异；参考及边界见 [ADR 0103](docs/adr/0103-derived-table-sources.md)。
- 官方阶段回归：163 份相关及守护原文件为 **40 通过、123 失败**，语句匹配/不一致/上游忽略/异常为 **8072/7091/201/0**，无基础设施错误；此前 40 份通过项保持，其余 846 份本阶段未重跑。98 份目标同夹具的成功 SQL 多重集新增 55 次、丢失 0 次，包含预期错误和清理；`from-subquery.sql` 从 39/75 增至 52/75 匹配，仍失败。[回归记录](docs/mo-regression.md#2026-11-12-派生表阶段回归)保留逐文件证据及口径。
- 验证：`make check`、`make inventory`、派生表和相邻能力定向测试及 `git diff --check` 通过；包括真实客户端、Go race/vet 和恢复检查。隔离 MO 4.2.8 / Connector-J 主探针 24 步中 18 步完整输出不同，11 步布尔探针数据行相同但元数据均不同；镜像与固定源码是否同版 **Unverified**。[机器证据](compatibility/results/2026-11-12-derived-probe-macos-arm64.json)记录差异。工程构建及回归二进制 SHA-256 均为 `eaa7607394fb8b699bae77730e33d593d06f50bf2192ba69589eeeb50095d1a1`；[308 个代码文件物理行数](docs/code-size-report.md)。

### 2026-11-12 — 回归夹具私有复制优化

- Changed：官方回归器在 macOS 优先使用 `cp -RcpL` 创建私有写时副本，复制失败时清理临时部分副本并回退 `copytree`；其他平台仍走原路径，不使用硬链接。Apple M5/macOS 26.6.2 上对固定 case 与资源树各交错复制 5 次，复制阶段中位数为 **0.437863 秒 / 0.310981 秒**；没有测量完整回归耗时。输入、样本、源码和同夹具结果见[证据](compatibility/results/2026-11-12-fixture-copy-benchmark-macos-arm64.json)。
- 官方守护：此前通过的 40 份全部保持，7 份 benchmark 保留领域上下文；另比较 `case_when.sql`，前后均为 **69 匹配、51 不一致**，`prepare_like.sql` 均为 **51 匹配、0 不一致**，两份的成功及错误文件前后逐字节一致。守护无超时或基础设施错误，原始输入树摘要未改变；其余 968 份本阶段未重跑，[范围及逐文件证据](docs/mo-regression.md#2026-11-12-回归夹具复制开销)。
- 验证：`make check`、`make inventory` 和 `git diff --check` 通过；Rust **311 通过、40 按条件忽略**，Python 18 项、Go race/vet、真实客户端及恢复检查通过。一次临时结果摘要命令误读 JSON 的 `runs` 字段而以 `KeyError` 退出，改读 `records` 后完成核对，不影响 tester 运行。该优化没有改变兼容能力、存储格式或部署。

### 2026-11-12 — 条件表达式二进制全量回归记录

- Changed：固定条件表达式二进制，72 领域运行 1009 份官方原文件，再隔离复跑全部 234 份含异常文件。混合口径为 **40 通过、957 失败、7 上游忽略、4 异常、1 未执行**；另两份清理写事务冲突与文件状态重叠。此前 38 份通过项保持；混合口径不是一次跨领域端到端执行。领域命令因不一致返回 1，隔离编排因清理错误返回 1；原 case/result 和资源目录摘要前后一致。逐文件状态、失败聚类和口径见[全量回归](docs/mo-regression.md#2026-11-12-条件表达式二进制全量与隔离复跑)。
- 对 11 份包含原文件声明的系统测试身份的文件另用该身份独立补跑，语句 **1218 匹配、991 不一致、72 上游忽略、0 异常**，11 份均失败；夹具不同，未混入领域或隔离统计。[补充证据](compatibility/results/2026-11-12-conditional-fixtures-macos-arm64.json)包含逐文件和产物摘要。
- 首次运行输入树指纹脚本漏传输出路径，命令以 `IndexError` 退出；补齐参数后执行成功，运行前后 case 和资源摘要一致。该失败不计入原用例结果。

### 2026-11-12 — 有界条件表达式

- Added：`CASE`、`IF`、`IFNULL`、`NULLIF`、`COALESCE` 的有限整数、文本、布尔与 NULL 绑定和求值，覆盖投影、过滤、连接、写入谓词及有限预处理；只求值选中分支。复用现有 SQL、鉴权与事务路径，无新增依赖、ABI 或存储格式；为兼容旧读取器，持久视图定义暂拒绝这些表达式。完整类型/排序规则、混合有符号/无符号结果、布尔与整数比较、`CASE WHEN ?` 和持久视图仍有缺口；参考和界限见 [ADR 0102](docs/adr/0102-conditional-expressions.md)。
- 官方阶段回归：100 份相关及守护原文件为 **40 通过、60 失败**，语句匹配/不一致/上游忽略/异常为 **3239/2028/31/0**；此前 38 份通过项保持，其余 909 份未在阶段选择中重跑。同夹具 30 份目标新增 65 次匹配、丢失 0 次，匹配含预期错误和清理；详细数据见[回归记录](docs/mo-regression.md#2026-11-12-条件表达式阶段回归)。
- 验证：最终 `make check`、`make inventory`、定向 Rust 测试和 `git diff --check` 通过；Rust 311 项通过、40 项按条件忽略，Python 检查、Go race/vet 和真实客户端检查通过。隔离 MO 4.2.8 / Connector-J 四组 34、38、20、23 步分别有 9、11、3、14 步完全一致；镜像与固定源码是否同版 Unverified，差异见[探针](compatibility/results/2026-11-12-conditional-probe-macos-arm64.json)。此前两次工程检查在发现类型规则差异后主动中止，修正后重新执行。最终构建与阶段回归二进制 SHA-256 均为 `c41b1e5e291cb7c64546da898e3301a486f42a638cb039737378f67a38c846b8`；[306 个代码文件物理行数](docs/code-size-report.md)。
- 对默认夹具下 12 条语句全部异常的 `git4data/clone/clone_dup.sql`，另以原文件声明的系统会话、同一冻结二进制和独立临时服务补跑，**8 匹配、4 不一致、0 忽略、0 异常**，文件仍失败；无超时和基础设施错误。不同夹具的[补充结果](compatibility/results/2026-11-12-conditional-root-fixture-macos-arm64.json)不覆盖全量领域统计。

### 2026-11-12 — LIKE 二进制全量回归记录

- Changed：冻结 `9fc5378` 的二进制，72 领域执行 1009 份官方原文件，再隔离复跑全部 234 份含异常文件；混合口径 **38 通过、959 失败、7 上游忽略、4 异常、1 未执行**，另两份存在清理写事务冲突。此前 37 份通过项保持；混合口径不是一次跨领域端到端运行。领域与隔离命令分别因不一致和清理错误返回 1；原 case/result 和资源目录摘要前后一致。逐文件、错误聚类及口径见[全量回归](docs/mo-regression.md#2026-11-12-like-二进制全量与隔离复跑)。

### 2026-11-12 — 有界 LIKE 与字符串转义

- Added：`LIKE` / `NOT LIKE` 的有限文本匹配、NULL、过滤、连接、写入谓词及预处理参数，ASCII `ILIKE`，并修正普通 SQL 字符串中 `\_` 和 `\%` 的解码。复用现有 SQL 绑定和鉴权路径，以固定 `regex 1.13.1` 提供有界编译和语句内模式缓存；资源上限、参考与尚未支持的语义见 [ADR 0101](docs/adr/0101-like-and-string-escapes.md)。
- Changed：旧视图按旧字符串解析语义读取；为兼容旧读取器，暂拒绝持久化 LIKE 定义及旧读取器无法无损解码的视图定义。未改变 ABI 或存储格式，交叉读取验证见[探针](compatibility/results/2026-11-12-like-probe-macos-arm64.json)。
- 官方阶段回归：96 份相关或守护原文件为 **38 通过、58 失败**，语句匹配/不一致/上游忽略/异常为 **4429/2058/86/0**；其余 913 份本阶段未重跑，此前 37 份通过项保持。27 份目标同夹具新增 167 次匹配、丢失 0 次，匹配含预期错误和清理；具体结果见[回归记录](docs/mo-regression.md#2026-11-12-like-阶段回归)。
- 验证：最终 `make check`、`make inventory` 与 `git diff --check` 通过；Rust 307 项通过、40 项按条件忽略，Python 16 项、Go race/vet、真实客户端及恢复检查通过。首次 `make check` 因新增依赖环失败，第二次在发现旧视图读取回退后主动中止，修复后最终检查通过。隔离 MO 4.2.8 / Connector-J 的 37 步中 25 步完整一致，镜像与固定源码是否同版 Unverified；完整差异见[探针](compatibility/results/2026-11-12-like-probe-macos-arm64.json)。构建与回归二进制 SHA-256 均为 `ea8fe5ad6a9a6bc06255428d4eb19d612da2103df5e20f15527b0c5d4b48df45`；[303 个代码文件物理行数](docs/code-size-report.md)。

### 2026-11-12 — BETWEEN 二进制全量回归记录

- Changed：冻结 `bd92374` 的二进制，72 领域执行 1009 份官方原文件，并隔离复跑 234 份含异常文件；混合口径 **37 通过、960 失败、7 上游忽略、4 异常、1 未执行**，另两份有清理写冲突。此前 37 份通过项保持；混合口径不是一次跨领域端到端运行。领域和隔离命令均返回 1，原 case/result 和资源目录摘要前后一致；逐文件、错误聚类和未执行原因见[回归记录](docs/mo-regression.md#2026-11-12-between-二进制全量与隔离复跑)。

### 2026-11-12 — 有界 BETWEEN 表达式

- Added：`BETWEEN` / `NOT BETWEEN` 的标量范围比较、三值逻辑，以及过滤、连接条件、写入谓词和参数子集。复用现有绑定与比较，无新增依赖、ABI 或存储格式；元组、完整类型转换和持久视图定义仍有缺口，见 [ADR 0100](docs/adr/0100-bounded-between.md)。
- 官方阶段回归：121 份相关及守护原文件为 **37 通过、84 失败**，语句匹配/不一致/上游忽略/异常为 **5998/4204/126/0**，其余 888 份未在阶段选择中重跑；此前 37 份通过项保持。52 份目标同夹具新增 146 次匹配、丢失 0 次，匹配含预期错误和清理；详情见[回归记录](docs/mo-regression.md#2026-11-12-between-阶段回归)。
- 验证：`make check` 和 `make inventory` 通过；Rust 303 项通过、40 项按条件忽略，Go race/vet、真实客户端和恢复检查通过。首次 `make check` 因测试未格式化失败，格式化后重跑通过。隔离 MO 4.2.8 / Connector-J 的 26 步中 23 步完全一致，镜像与固定源码是否同版 Unverified，差异见[探针](compatibility/results/2026-11-12-between-probe-macos-arm64.json)。最终构建及回归二进制 SHA-256 `ad54556cf2c42422b794366961216da2f749acfb7d966642db4b79a89c1052f1`；[301 个代码文件物理行数](docs/code-size-report.md)。

### 2026-11-12 — 普通表连接全量回归记录

- Changed：冻结 `7382387` 的二进制，72 领域执行 1009 份官方原文件，再隔离复跑 234 份含异常文件；混合口径 **37 通过、960 失败、7 上游忽略、4 异常、1 未执行**，三份另有同步超时或清理写冲突。此前 35 份通过项保持；混合结果不是一次跨领域端到端运行。逐文件证据、错误聚类与重复执行审计见[回归记录](docs/mo-regression.md#2026-11-12-普通表连接二进制全量与隔离复跑)。

### 2026-11-12 — 有界普通表连接

- Added：普通表支持逗号来源、CROSS 和带 ON 的 INNER/LEFT/RIGHT/FULL JOIN，限定列、歧义检查、聚合子集与预处理复用现有执行器；在同一租户事务视图逐表鉴权。来源、候选对与中间结果有界，视图/系统表连接、USING/NATURAL 和 spill 等仍未实现；参考及边界见 [ADR 0099](docs/adr/0099-bounded-table-joins.md)。没有更改 ABI、依赖或持久格式。
- 官方阶段回归：99 份相关及守护原文件 **36 通过、63 失败**，语句匹配/不一致/上游忽略/异常 **4040/2833/50/110**；此前 35 份通过项保持，另 910 份未在阶段选择中重跑。同夹具 32 份目标文件新增 107 次匹配、丢失 0 次；110 条异常集中在一份文件，以其声明的测试身份补跑后为 87 匹配、87 不一致、0 异常，不混入默认夹具统计。详见[回归记录](docs/mo-regression.md#2026-11-12-普通表连接阶段回归)。
- 验证：最终源码的 `make check`、`make inventory` 及连接与关系绑定定向测试通过；Rust 300 项通过、40 项按条件忽略，Python 16 项、Go race/vet、真实客户端及恢复检查通过。隔离 MO 4.2.8 / Connector-J 29 步中 28 步一致，镜像与固定源码是否同版 Unverified，差异见[探针](compatibility/results/2026-11-12-join-probe-macos-arm64.json)。最终构建与回归使用同一二进制摘要；[300 个代码文件物理行数](docs/code-size-report.md)。

### 2026-11-12 — 数值聚合全量回归记录

- Changed：冻结 `9ed05e3` 的二进制，72 领域执行 1009 份官方原文件，再隔离复跑 234 份含异常文件；混合口径 **35 通过、962 失败、7 上游忽略、4 异常、1 未执行**，两份另有清理写冲突。此前 35 份通过项保持；混合结果不是一次跨领域端到端运行。逐文件及共同根因证据见[回归记录](docs/mo-regression.md#2026-11-12-数值聚合二进制全量与隔离复跑)。

### 2026-11-12 — 有界 SUM/AVG 聚合

- Added：复用单表聚合路径，增加整数、无符号整数、浮点、DECIMAL 列和直接十进制字面量的有限 SUM/AVG；支持 NULL、DISTINCT、分组、HAVING 和已有预处理形式。保留 4 MiB 分组状态预算与取消检查，不新增依赖或存储格式；完整类型转换、溢出语义和聚合视图仍有差异，见 [ADR 0098](docs/adr/0098-numeric-aggregates.md)。
- 官方阶段回归：94 份相关及守护原文件为 **35 通过、59 失败**，语句匹配/不一致/上游忽略/异常 **4151/2421/134/0**，另外 915 份在此二进制阶段未重跑；原先 35 份通过项均保持。同夹具 27 份目标文件新增 68 次匹配、丢失 0 次；匹配包含预期错误和清理，不等于新增能力数。见[回归记录](docs/mo-regression.md#2026-11-12-数值聚合阶段回归)。
- 验证：`make check` 和 `make inventory` 通过；Rust 294 项通过、40 项按条件忽略，Go race、vet、真实客户端和恢复检查通过。隔离 MO 4.2.8 / Connector-J 32 步有 21 步输出完全一致；镜像与固定源码是否同版 Unverified，差异见[探针](compatibility/results/2026-11-12-numeric-aggregation-probe-macos-arm64.json)。[298 个代码文件物理行数](docs/code-size-report.md)。

### 2026-11-12 — 有界字符串函数与关系别名全量回归

- Added：`LENGTH`/`OCTET_LENGTH`、`CHAR_LENGTH`/`LENGTHUTF8` 和 `CONCAT`/`CONCAT_WS` 的有界字符串、整数、BOOL、DATE 和 NULL 子集；直接投影的简单标签按已测 MO 结果格式化。其他转换和持久视图明确拒绝，返回值、参考差异、4 MiB 预算和限制见 [ADR 0097](docs/adr/0097-string-functions.md)。
- Fixed：复用函数参数的绑定结果，避免新函数嵌套时重复递归；原 sqlparser 上限 64 下，40 层函数在独立测试线程栈溢出，因此将所有 SQL 解析递归上限降至 24，过深输入返回错误。这会拒绝部分以前可能被接受的深层 SQL。
- 官方全量：关系别名二进制的 72 领域 1009 份原文件均有报告，领域口径为 **23/751/7/227/1**；234 份异常文件隔离复跑后的混合口径为 **35/962/7/4/1**（通过/失败/上游忽略/异常/未执行），语句 **39960/53134/1179/2029**。另有两份清理写冲突与文件状态重叠，混合口径不是一次跨领域端到端运行；详情见[全量记录](docs/mo-regression.md#2026-11-12-关系别名二进制全量与隔离复跑)。
- 字符串阶段官方回归：131 份相关及守护文件为 **35 通过、96 失败**，语句 **4561/5827/40/0**，35 份历史通过项保持；64 份目标文件同夹具新增 54 次匹配、丢失 0 次。[逐文件证据](docs/mo-regression.md#2026-11-12-字符串函数阶段回归)。
- 最终二进制全量回归：领域口径 **23/751/7/227/1**，234 份异常文件隔离复跑后的混合口径 **35/962/7/4/1**，语句 **40016/53078/1179/2029**；两份清理写冲突与状态重叠。此前 35 份通过项保持，同一领域上下文的成功 SQL 多重集新增 56 次、丢失 0 次；混合结果不是单次端到端执行。[全量记录](docs/mo-regression.md#2026-11-12-字符串函数二进制全量与隔离复跑)。
- 验证：`make check` 和 `make inventory` 通过；Rust 291 项通过、40 项默认忽略，Go race、vet 和真实客户端检查通过。隔离 MO 4.2.8 / Connector-J 25 步中 16 步完全一致，镜像与固定源码是否同版 Unverified，差异见[探针](compatibility/results/2026-11-12-string-functions-probe-macos-arm64.json)。[297 个代码文件物理行数](docs/code-size-report.md)。完整字符串函数、类型转换、持久视图及解析深度兼容仍未完成。

### 2026-11-12 — 单来源关系绑定

- Added：单表 SELECT、过滤、分组、排序及 UPDATE/DELETE 支持关系别名和有限列限定，别名遮蔽原表名，授权仍检查真实对象；有限视图持久化为旧读取器可解析的等价定义。复用现有 sqlparser、事务和权限路径，没有新增依赖或存储格式；连接、派生表、子查询及完整元数据/错误仍有缺口。参考与限制见 [ADR 0096](docs/adr/0096-single-relation-binding.md)。
- 官方回归：96 份相关及守护原文件为 **35 通过、61 失败**，语句匹配/不一致/上游忽略/异常为 **5281/4342/220/0**，此前 35 份通过项保持；另 913 份本阶段未重跑。同夹具目标文件新增 8 次匹配、丢失 0 次，仍失败的用例及全部口径见[阶段记录](docs/mo-regression.md#2026-11-12-单来源关系绑定阶段回归)。
- 显式事务 DDL 上一二进制的官方全量混合报告为 **35/962/7/4/1**（通过/失败/上游忽略/异常/未执行），3 份基础设施错误与状态重叠；该报告用隔离复跑替换异常文件，不是跨领域端到端运行。逐文件证据见[全量记录](docs/mo-regression.md#2026-11-12-显式事务-ddl-二进制全量与隔离复跑)。
- 验证：`cargo test --locked -p mors-kernel --test relation_binding`、`make inventory` 和 `make check` 通过；Rust 289 项通过、40 项默认忽略，Go race、vet 和真实客户端检查通过。隔离 MO 4.2.8 / Connector-J 41 步有 39 步一致；旧读取器可读取新建的两级别名视图及加列后的结果，完整迁移回退未验证。[295 个代码文件物理行数](docs/code-size-report.md)。

### 2026-11-12 — 显式事务内的有限 DDL

- Added：已支持的库、表、视图和索引 DDL 在显式事务内复用已有 redb 写事务，与行写入共同提交或回滚；真实客户端的预处理、事务状态和跨连接可见性已覆盖。没有新增依赖或持久格式；单写者、账号/角色/授权 DDL、当前库会话状态和完整 MO 事务语义的限制见 [ADR 0095](docs/adr/0095-explicit-transaction-ddl.md)。
- 官方回归：101 份相关及守护原文件为 **35 通过、66 失败**，语句匹配/不一致/上游忽略/异常 **5177/3104/287/89**，另 908 份本阶段未重跑；32 份历史通过项保持。37 份目标文件按完整 SQL 多重集新增 415 次匹配、减少 1 次；减少项为单写者冲突引起的后续删库差异。89 条异常来自一份文件的测试身份不匹配，补充使用其声明身份后全部进入比较但仍有 39 条不一致，未混入默认夹具统计；详见[回归记录](docs/mo-regression.md#2026-11-12-显式事务-ddl-阶段回归)。
- 另完成删除索引二进制的官方全量回归：领域口径 **20/754/7/227/1**，234 份含异常文件隔离复跑后的混合口径 **32/965/7/4/1**；两份清理写冲突与文件状态重叠，混合口径不是一次跨领域端到端执行。逐文件状态及实际错误聚类见[全量记录](docs/mo-regression.md#2026-11-12-删除索引后二进制全量回归)。
- 验证：`make check`、`make inventory` 通过；Rust 287 项通过、40 项默认忽略，包含故障注入及进程强杀恢复，Go race/vet 和真实客户端通过。首次 `make check` 因旧测试仍要求显式事务删库失败而失败；修正该测试及同类 FLOAT 回滚测试后重跑通过。隔离 MO 4.2.8 / Connector-J 47 步中 40 步完全一致，镜像与固定源码是否同版 Unverified；差异见[机器证据](compatibility/results/2026-11-12-explicit-ddl-probe-macos-arm64.json)。最终构建及回归二进制 SHA-256 为 `f0051341b6a8b38d59cb51660e2232ca5d6a1243db7ea7f4dd8a613308127e23`；293 个代码文件物理行数见[清单](docs/code-size-report.md)。真实断电、满盘和完整迁移回退未验证。

### 2026-11-12 — 事务性删除有限二级索引

- Added：支持 `DROP INDEX [IF EXISTS] name ON [database.]table` 删除已支持的普通和唯一二级索引，在同一 redb 写事务中清理条目并更新目录；回滚保留索引及唯一约束，表 ALL/OWNERSHIP 和系统管理员可操作。支持服务端预处理；单项 INDEX 授撤、ALTER INDEX、优化器扫描和完整事务语义仍有缺口，详见 [ADR 0094](docs/adr/0094-drop-index.md)。
- 官方回归：81 份相关及守护原文件为 **32 通过、49 失败**，语句匹配/不一致/上游忽略/异常 **3162/2263/39/0**，另 928 份本阶段未重跑；32 份历史通过项保持。17 份目标文件按完整 SQL 多重集新增 38 次匹配、丢失 0 次，前一阶段丢失的两次匹配恢复；无超时、漏报或准备/清理错误。详情见[回归记录](docs/mo-regression.md#2026-11-12-删除索引阶段回归)。
- 另完成前一二进制的官方全量回归：领域口径 **20/754/7/227/1**，234 份异常文件隔离复跑后的混合口径 **32/965/7/4/1**；2 份清理写冲突与文件状态重叠，混合口径不是一次跨领域端到端执行。实际根因聚类和未执行原因见[全量记录](docs/mo-regression.md#2026-11-12-对已有行创建索引后二进制全量回归)。
- 验证：`make check`、`make inventory` 和 `git diff --check` 通过；Rust 285 项通过、40 项默认忽略，含故障注入与进程强杀恢复，Go race/vet 和真实客户端/预处理通过。隔离 MO 4.2.8 / Connector-J 40 步中 32 步完全一致，镜像与固定源码是否同版 Unverified；差异见[机器证据](compatibility/results/2026-11-12-drop-index-probe-macos-arm64.json)。构建与回归二进制 SHA-256 为 `34dda8621791c593ef6bcacf136fe7f0846c4b1a87036f79654611ca0662420e`；292 个代码文件的物理行数见[清单](docs/code-size-report.md)。没有引入新格式；真实断电、满盘及完整迁移回退未验证。

### 2026-11-12 — 对已有行事务性创建有限索引

- Added：`CREATE [UNIQUE] INDEX` 的有限列及类型子集，对已有行先完整校验并回填，再在同一 redb 写事务中更新条目及目录；重复值、取消和预算超限不留下部分索引。支持表 ALL/OWNERSHIP 和系统管理员路径；独立 INDEX 授撤、DROP/ALTER INDEX、优化器扫描及完整语义仍缺失，参考与限制见 [ADR 0093](docs/adr/0093-create-index.md)。
- Changed：旧格式首次成功提交索引提升至既有 v58，真实 v57 读取器拒读；失败及回滚不升级。回填故障注入、进程强杀与重启检查通过；需一致备份，真实断电、满盘及完整迁移回退未验证。
- 官方回归：101 份相关或守护原文件为 32 通过、69 失败，语句匹配/不一致/忽略/异常 **4520/3221/70/89**，另 908 份本阶段未运行；32 份历史通过项保持。37 份相关文件新增 238 次匹配、减少 2 次，减少项源于新建索引成功而后续 DROP INDEX 未实现；89 条异常使用原文件的 dump 夹具另行补跑后进入比较。具体口径及失败见[回归记录](docs/mo-regression.md#2026-11-12-对已有行创建索引阶段回归)。
- 验证：`make check`、`make inventory` 通过；Rust 283 项通过、40 项默认忽略，含 Go race/vet、真实客户端及恢复测试。隔离 MO 4.2.8/Connector-J 47 步中 32 步完全一致，镜像与固定源码是否同版 Unverified；差异及旧读取器实测见[机器证据](compatibility/results/2026-11-12-create-index-probe-macos-arm64.json)。291 个代码文件物理行数见[清单](docs/code-size-report.md)。

### 2026-11-12 — 有限 SHOW INDEX

- Added：`SHOW INDEX|INDEXES|KEYS` 从当前租户和事务中的真实 schema 展示已支持的二级索引及单列主键，支持库名前缀、后缀和预处理；无索引表及视图返回空结果。无 SELECT 权限的普通角色可查询，仍校验身份与租户；未实现的过滤和尾随子句明确拒绝。复用 sqlparser、现有目录与协议路径，无新增依赖或存储格式变化；参考与限制见 [ADR 0092](docs/adr/0092-show-index.md)。
- 官方回归：99 份相关或守护原文件 **32 通过、66 失败、0 上游忽略、1 异常**，其余 910 份本阶段未重跑；语句匹配/不一致/忽略/异常为 **4260/4939/70/425**。三份文件的 425 条异常与测试身份认证失败后连接不可用有关，与文件状态重叠；无启动、超时或准备/清理错误。31 份历史通过项保持，`dml/show/show6.sql` 从 4/5 变为 5/5；同上下文 36 份相关文件新增 41 条匹配、未丢失旧匹配。逐文件记录和口径见[回归记录](docs/mo-regression.md#2026-11-12-show-index-子集阶段回归)。
- 验证：`make check`、`make inventory` 和 `git diff --check` 通过；Rust 281 项通过、40 项默认忽略，Python 16 项、Go race/vet、真实客户端及恢复检查通过。真实 MySQL wire 普通/预处理元数据与行编码测试通过；隔离 MO 4.2.8/Connector-J 的 37 步有 24 步完全一致，镜像与固定源码是否同版 Unverified；`WHERE`、系统表索引、独立索引 DDL 和部分错误文本仍有差异。回归与最终构建二进制 SHA-256 均为 `e30c7f2ed683634363bac40168454904f78c90b45c2c999cd2e0b8d6b68467e6`；290 个代码文件物理行数见[清单](docs/code-size-report.md)。

### 2026-11-12 — 建表二级索引子集与官方全量回归

- Added：建表时的有限普通和唯一二级索引、复合索引及 NULL 唯一性；在同一 redb 事务内维护行、索引条目与唯一性，覆盖批量增删改、回滚、加列、截表和对象清理。`DESCRIBE` 与 `SHOW CREATE TABLE` 展示支持的索引；不支持的加唯一列明确拒绝。复用现有解析器和存储，不新增依赖，参考和限制见 [ADR 0091](docs/adr/0091-secondary-indexes.md)。独立索引 DDL、SHOW INDEX、外键及索引查询优化仍未实现。
- Changed：首次提交带索引的表时事务性升级存储至 v58，真实 v57 读取器拒读；失败/回滚建表及被拒加列不升级。升级前需一致备份，格式不降级；满盘、真实断电和完整迁移回退未验证。
- 官方回归：72 领域的 1009 份未改原文件均有报告，领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 31/966/7/4/1，语句匹配/不一致/忽略/异常为 39193/53901/1179/2029。此前 31 份通过项保持，2 份有清理写冲突；混合报告不是一次跨领域端到端运行。按文件和完整 SQL 多重集比较新增 1594 条匹配、丢失 2 条；两条与前置建表及后续不支持的 DDL 所留下的状态有关，见[回归记录](docs/mo-regression.md#2026-11-12-二级索引子集及全量回归)。领域及隔离命令均返回 1。
- 验证：最终 `make check` 和 `make inventory` 通过，包含 Rust 279 项通过、40 项默认忽略，Python 16 项、Go race/vet、真实客户端、故障注入与进程恢复；第一次最终检查因新增测试未格式化失败，格式化后复验通过。隔离 MO 4.2.8/Connector-J 两组分别 40/46、38/40 步一致，镜像与固定源码是否同版 Unverified；构建和回归二进制 SHA-256 为 `58d9dce7dddbe4f754fa4a0e71a7c9cb3b3a7f0a91ecc192d264bde8b6c4ffcf`，288 个代码文件物理行数见[清单](docs/code-size-report.md)。未部署替换。

### 2026-11-12 — JSON 二进制官方全量回归

- 官方回归：1009 份原文件在 72 领域均有报告，领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 31/966/7/4/1，语句匹配/不一致/忽略/异常为 37601/55493/1179/2029。此前 31 份通过项保持；2 份清理写冲突与文件状态重叠。额外 11 份显式 root/dump 夹具补充运行均失败；其中 `clone_dup.sql` 的 12 条原先异常进入比较。领域和隔离编排均返回 1，混合口径不是端到端通过；原文件摘要不变。逐文件证据和 AST 根因聚类见[回归记录](docs/mo-regression.md#2026-11-12-json-二进制全量与隔离复跑)。
- 验证：本阶段记录已提交 JSON 二进制 `686e1249aaf1348bf67e4cb12ca869a8cf7b44cced255c9284e736711218b45a` 的实际运行结果，不改变代码、存储或部署；该二进制的 `make check` 和 `make inventory` 结果见下一节。

### 2026-11-12 — JSON 列有限读写与官方阶段回归

- Added：JSON 列建表、加列、文本及预处理读写、SQL NULL 和 JSON null 区分、COUNT、视图及目录展示。复用 serde_json、redb 和现有 MySQL 协议路径，无新依赖；比较、排序、分组、JSON 函数及完整转换仍缺失。MO 源码与适配取舍见 [ADR 0090](docs/adr/0090-json-columns.md)。
- Changed：首次有效持久化 JSON 表、加列或相关视图时同事务升级存储至 v57；真实 v56 程序拒读，失败 DDL 不升级。ABI 12.0 新增 JSON 列和值标签，11/12 两方向实际混链拒绝。加列故障注入、进程强杀及重启通过；升级前须一致备份，格式不降级，真实断电、满盘和完整迁移回退未验证。
- 官方回归：新二进制回放 118 份不同原文件，31 通过、87 失败、0 上游忽略、0 异常、891 未执行；语句匹配/不一致/忽略/异常为 5741/6574/76/0，无超时或基础设施错误。55 份 JSON 相关失败文件同夹具旧/新对照新增 456 条匹配、未丢失旧匹配，但仍全部失败；31 份历史通过项均保持，其中 7 份保留 benchmark 领域前置顺序。原文件前后摘要一致，失败命令返回 1。逐文件和未执行范围见[原始回归](docs/mo-regression.md#2026-11-12-json-列子集阶段回归)。
- 验证：`make check`、`make inventory` 通过，含 Go race/vet、真实客户端及恢复检查；旧版本专用忽略测试未逐项重跑，v56 读取器和 11/12 ABI 单独验证。隔离 MO 4.2.8/Connector-J 30 步中 28 步一致，比较和排序仍拒绝；18 个额外数字/字符串探针一致，镜像与固定源码是否同版 Unverified。冻结二进制 SHA-256 为 `686e1249aaf1348bf67e4cb12ca869a8cf7b44cced255c9284e736711218b45a`；285 个代码文件物理行数见[清单](docs/code-size-report.md)。未部署替换。

### 2026-11-12 — BIGINT UNSIGNED 列子集与官方全量回归

- Added：全 u64 范围的有限列赋值、字面量默认值、比较、单列主键、分组和最值、自增、文本及预处理结果。复用 sqlparser、redb 和现有协议路径，无新依赖；完整转换、无符号算术、CAST、主键更新及超过 i64 最大值的 `LAST_INSERT_ID()` 仍缺失。参考与边界见 [ADR 0089](docs/adr/0089-unsigned-bigint.md)。
- Changed：首次有效持久化相关表、加列或视图时事务性提升存储至 v56，真实 v55 读取器拒读；JSON 类型扩展使 ABI 升至 11.0，10/11 双向混链拒绝。加列和无符号自增耗尽覆盖故障注入与进程强杀；升级前须一致备份主库和序列文件，格式不降级，真实断电、满盘及完整迁移回退未验证。
- 官方回归：72 领域、1009 份原文件的领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 31/966/7/4/1，语句匹配/不一致/忽略/异常为 37145/55949/1179/2029。31 份历史通过项保持；两份有清理写冲突，首次一份隔离超时后延长时限取得失败报告。领域及最初隔离命令均返回 1。逐文件证据、额外 root/dump 夹具回放与口径限制见[原始回归](docs/mo-regression.md#2026-11-12-bigint-unsigned-子集与全量回归)。
- 验证：`make check`、`make inventory` 通过，含真实客户端、Go race/vet、存储故障和进程恢复；真实 v55 读取器测试单独通过。隔离 MO 4.2.8/Connector-J 31 次调用中 30 次一致，1 次 CAST 差异；镜像与固定源码是否同版 Unverified。回归二进制 SHA-256 为 `9cf144390b94726f238a82b7f55477fae70a8f2baec143fd754e9f4a4c9d96f6`；283 个代码文件物理行数见[清单](docs/code-size-report.md)。未部署替换。

### 2026-11-12 — BOOL 列子集与官方全量回归

- Added：BOOL/BOOLEAN 建表、加列、NULL、有限默认值和赋值、比较、单列主键、分组/MIN/MAX、普通与预处理结果；Go 参数支持 JDBC 解码的窄整数及 float32。复用 sqlparser、redb 和现有 boolean 协议编码，无新依赖或 ABI 版本变化。参数绑定当前丢失来源，对非 0/1 整数赋值明确拒绝；完整转换、算术和错误仍有缺口，取舍和源码参考见 [ADR 0088](docs/adr/0088-boolean-columns.md)。
- Changed：首次有效持久化 BOOL 表、加列或相关视图时同事务提升存储格式至 v55；真实 v54 程序拒读。加列故障注入和进程强杀、Go SQL 进程强杀恢复及失败/空 DDL 不升级已测；视图测试以已有 BOOL 表为前置。升级前需一致备份，格式不降级；真实断电、满盘及完整迁移回退未测。
- 官方回归：72 领域、1009 份原文件的领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 31/966/7/4/1，语句匹配/不一致/忽略/异常为 36649/56445/1179/2029。混合报告有 23 份含异常语句、两份清理冲突；此前 30 份通过项均保持。领域命令因不一致返回 1，隔离复跑因清理冲突返回 1。详细口径、未执行原因、根因聚类及逐文件证据见[原始回归](docs/mo-regression.md#2026-11-12-bool-列子集及全量回归)。
- 验证：最终 `make check`、`make inventory` 通过，含真实客户端、Go race/vet、存储故障及进程恢复；真实 v54 读取器测试单独通过。隔离 MO 4.2.8/Connector-J 86 步中 32 步完全一致，其余包含已知整数转换及其连锁差异；镜像与固定源码是否同版 Unverified。首次差分命令因输出目录已存在而未启动，使用新目录完成。构建和全量回归二进制 SHA-256 均为 `7699510ce4fe171332c0227342eaf14de2c60e8fc02f7c2d4f9ba820d77225fe`；280 个代码文件物理行数见[清单](docs/code-size-report.md)。未部署替换。

### 2026-11-12 — 原始回归的系统会话临时夹具

- Changed：单文件回放可显式使用原 case 所列的唯一 `root` 或 `dump` 测试会话夹具；多口令、目录及不受支持的口令格式明确拒绝，默认夹具不变。临时服务仍仅有一个系统启动用户，报告不记录口令，不代表完整 MO 多系统用户实现。
- 官方回归：11 份原文件的异常语句由 1081 变为 0，11 份仍失败；此前 30 份通过项均按原上下文保持。切换了夹具的补充回放单独记录，不覆盖原全量统计。1009 对原 case/result 前后哈希一致，详情与逐文件证据见[回归记录](docs/mo-regression.md#2026-11-12-系统会话夹具补充回放)。
- 验证：`make check` 和 `make inventory` 通过，含 16 项 Python 测试、Go race/vet、真实客户端及恢复测试；274 个代码文件的物理行数见[清单](docs/code-size-report.md)。未更改产品认证或存储，未部署替换。

### 2026-11-12 — TIMESTAMP 列与会话时区子集

- Added：TIMESTAMP 0–6 位精度、会话固定偏移及有限 IANA 时区、UTC 持久化、字面量默认值、单列主键、有限比较和聚合、文本及预处理结果。复用 chrono、sqlparser、redb，新增固定版本 `chrono-tz`；取舍和差分见 [ADR 0087](docs/adr/0087-timestamp-session-time-zone.md)。完整时区设置、夏令时歧义、CAST、日期时间函数和运算仍有缺口。
- Changed：有效持久化 TIMESTAMP 表、加列或相关视图时事务性提升最低存储格式至 v54；真实 v53 程序拒读。JSON 值及列类型使 ABI 升至 10.0，实际 9/10 双向混链拒绝。升级前需一致备份，格式不降级；满盘、真实断电和完整迁移回退未验证。
- 官方回归：72 领域 1009 份原文件有报告，18 通过、756 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后混合口径为 30/967/7/4/1，语句匹配/不一致/忽略/异常为 36434/56660/1179/2029。此前 30 份通过项保持；2 份有清理写事务冲突，另有显式 root 会话未取得连接的异常语句。混合报告不是跨领域端到端运行；详见[原始回归](docs/mo-regression.md#2026-11-12-timestamp-与会话时区阶段回归)。
- 验证：最终 `make check` 和 `make inventory` 通过，含真实客户端及建表、加列故障注入/进程强杀恢复；真实 v53 读取器拒读单独通过。首次 `make check` 发现类型模块与时区模块依赖环，拆出语句上下文后复验通过。隔离 MO 4.2.8/Connector-J 54 步中 50 步一致、4 步差异，镜像与固定源码是否同版 Unverified；最终二进制 SHA-256 为 `55b7f855ad0bc4b89fdb18cd0c10de3e9bd0e20b45679b98eb0fa859cba1d9f3`。未部署替换。

### 2026-11-12 — 列字面量默认值子集

- Added：有限标量字面量默认值、省略列及 `INSERT/UPDATE ... DEFAULT`、加列时对已有行回填，并在 SHOW COLUMNS/SHOW CREATE 中展示；视图字段不继承写入默认值。动态表达式、向量默认值、完整类型转换和其他 ALTER 仍未实现，带参数的 CREATE TABLE 明确拒绝。复用 sqlparser、已有类型转换与 redb 事务；设计和参考依据见 [ADR 0086](docs/adr/0086-literal-column-defaults.md)。
- Changed：首次有效持久化非 NULL 默认值的表或加列在同一事务升级存储格式至 v53，空操作、失败及回滚不升级；真实 v52 二进制拒读两种 v53 数据。升级前需一致备份，格式不降级；真实断电、满盘及完整迁移回退未验证。
- 官方回归：72 领域的 1009 份原文件均有报告，为 18 通过、756 失败、7 上游忽略、227 异常、1 未执行；语句 23357/42325/1179/29441，测试命令因真实不一致返回 1。234 份含异常文件独立复跑后混合口径为 30/967/7/4/1，语句 35560/57534/1179/2029；此前 30 份通过文件全部按原上下文守住，2 份文件有清理写事务冲突，与状态重叠。混合结果不是一次跨领域端到端运行。详情见[原始回归](docs/mo-regression.md#2026-11-12-字面量默认值阶段回归)。
- Changed：对 688 条表约束实际错误使用现有 sqlparser AST 分类，区分外键、唯一约束、普通索引和全文索引；文件可重叠且仍有其他阻塞，不等于修复后的通过数。[机器证据](compatibility/results/2026-11-12-defaults-table-constraint-clusters-macos-arm64.json)保留逐语句及分类器。
- 验证：最终 `make check`、`make inventory` 通过，包含 Go race/vet、真实客户端、建表与加列的故障注入及进程强杀恢复；真实 v52 读取器拒读测试单独通过。隔离 MO 4.2.8/Connector-J 探针 27 步中 22 步输出一致，5 步错误码或文本不同；镜像与固定源码是否同版 Unverified。最终构建和回归二进制 SHA-256 均为 `95af6b27a07618d70c908902bfe0bf2476ea05e5bb92fe513b1051db86261035`；267 个代码文件的物理行数见[清单](docs/code-size-report.md)。

### 2026-11-12 — DATETIME 二进制全量原始回归与可续跑隔离

- 官方原 case/result 未改，启用元数据比较。冻结二进制的 1009 份领域报告为 18 通过、756 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 30/967/7/4/1、语句 35014/58080/1179/2029。2 份有准备或清理错误，与文件状态重叠；混合结果不是一次跨领域端到端运行。此前 30 份通过项均保持。逐文件证据及限制见[全量回归](docs/mo-regression.md#2026-11-12-datetime-二进制全量及隔离复跑)。
- Changed：对真实列选项错误使用现有 sqlparser MySQL AST 分类，区分字面量默认值、唯一约束、注释和其他选项；214 条/87 份首个被拒选项为字面量默认值，不能推断修复后的通过数。[机器证据](compatibility/results/2026-11-12-datetime-ddl-option-clusters-macos-arm64.json)保留逐语句和分类器源码。
- Added：隔离复跑编排基于领域报告和冻结二进制，增量原子保存、支持续跑，拒绝输入变化并暴露超时和基础设施错误。此前一次性编排和完整目录复制的实际开销及保留副本的原因见回归记录，不声称未测量的加速。
- 验证：领域及隔离运行均有报告、无超时，1009 对原始输入的前后摘要一致；续跑核对正确因一份清理冲突返回 1。Python 脚本测试覆盖续跑、输入变化、超时和选择；`make check`、`make inventory` 通过，代码物理行数见[清单](docs/code-size-report.md)。未部署替换，也未修改现有 MO 容器和数据。

### 2026-11-12 — DATETIME 列、精度和客户端子集

- Added：DATETIME 默认精度 0 和 0–6 位小数精度、有限日历输入和舍入、单列主键、字符串/跨精度比较、分组及 MIN/MAX；普通和预处理结果提供对应字段及文本/二进制编码，预处理接受有限日历二进制参数。复用已有 `chrono`、sqlparser、redb 和 Go 协议路径；依据、适配及边界见 [ADR 0085](docs/adr/0085-datetime-columns.md)。完整输入、日期时间函数及运算、整数比较、TIMESTAMP 和主键更新仍未实现。
- Changed：首次有效持久化 DATETIME 表、加列或 DATETIME 字段视图时同事务升级 redb 至 v52，真实 v51 读取器分别拒读；跨语言 JSON 值新增类型，ABI 升至 9.0，实际 8/9 双向交叉链接均拒绝。升级前需一致备份，格式不降级；真实断电、满盘及完整迁移回退未测。准备后结果 DATETIME 类型或精度变化时要求重新准备。
- 官方回归：66 份原文件中 30 通过、36 失败，语句匹配/不一致/上游忽略/异常为 1676/693/28/0；无未执行、超时或基础设施错误。30 份历史通过项全部按原上下文守护，其中 7 份 TPC-H 随 benchmark 领域执行；其他 943 份未在新二进制上执行。两个 DATETIME 原文件分别从 17/131/0/0、15/75/0/0 改善为 74/74/0/0、74/16/0/0，仍失败。逐文件输入、报告摘要及参考差分见[机器证据](compatibility/results/2026-11-12-datetime-columns-macos-arm64.json)与[回归记录](docs/mo-regression.md#2026-11-12-datetime-列子集阶段回归)。
- 验证：`make check`、`make inventory` 通过；Go race/vet、真实客户端和恢复检查通过，建表、加列、视图的故障注入与强杀通过，失败/空 DDL 不升级。真实 v51 读取器和 ABI 交叉链接分别单独验证；默认忽略的其他历史读取器与数值 oracle 未逐项重跑。隔离 MO 4.2.8/Connector-J 所测日期时间输出一致，精度超限错误文本不同；镜像与固定源码是否同版 Unverified。最终构建与回归二进制 SHA-256 均为 `716da219362a98c4b8e8ca93b51e574f32be3a73b4f44235bbdacd19ed37805c`；264 个代码文件的物理行数见[清单](docs/code-size-report.md)。

### 2026-11-12 — DATE 二进制全量原始回归与结果合并

- 官方原 case/result 未改，启用元数据比较。冻结 DATE 二进制对 72 领域 1009 文件的报告为 18 通过、756 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 30/967/7/4/1，语句 34287/58807/1179/2029。3 份有准备或清理错误，与状态重叠；混合结果不是一次跨领域端到端运行。上一混合口径 28 份通过项均保持，TPC-H 两份新增通过项保留领域前置状态。具体错误、未执行及逐文件证据见[全量回归](docs/mo-regression.md#2026-11-12-date-二进制全量及隔离复跑)。
- Added：可复用的领域/隔离报告合并工具，核对每个运行范围的 case/result 摘要、测试二进制和测试器版本，保留未完成复跑、异常及基础设施错误；失败路径和跨报告聚类有 Python 测试。此前多次阶段各有独立的一次性汇总脚本，这次固化相同统计流程；未测量由此节省的时间。
- 验证：领域及 234 份隔离运行均有报告、无超时，1009 对原 case/result 执行前后摘要一致；Python 13 项通过，`make check`、`make inventory` 通过；代码文件物理行数见[清单](docs/code-size-report.md)。该证据不代表全量 MO 能力通过或允许部署替换。

### 2026-11-12 — 隔离 Go 检查与实验产物

- Fixed：`make check` 的 Go race 测试和 vet 限定到主模块维护的 `cmd/`、`internal/` 包；实验模块仍由 `make experiments` 单独检查。此前 `go list ./...` 实际还发现 `target/` 下三份临时 ABI/密码探针包，导致常规检查意外遍历构建产物；现有四个维护包均保留检查。该修改隔离检查范围，不宣称数据库性能改善。
- 验证：对比 `go list ./...` 与 `go list ./cmd/... ./internal/...`，确认四个主模块维护包均保留、三个生成目录不再列入；修改后 `make check` 全部通过。以后主模块如增加其他 Go 源码目录，需同步扩展 Makefile 检查范围。

### 2026-11-12 — DATE 列与客户端编码子集

- Added：DATE 列、NULL、单列主键、有限赋值和比较、分组及 MIN/MAX，普通和服务端预处理返回 DATE 元数据与文本/二进制行；服务端预处理接收有限 DATE 二进制参数，并在结果类型进入或离开 DATE 时要求重新准备。使用 `chrono` 0.4.45 的公历校验，MO 适配与依赖取舍见 [ADR 0084](docs/adr/0084-date-columns.md)。完整日期函数、运算、默认值、主键更新、DATETIME/TIMESTAMP 和转换仍缺失。
- Changed：首次有效持久化 DATE 表、加列或 DATE 字段视图时同事务升级 redb 至 v51，实际 v50 读取器分别拒读；ABI 升至 8.0，实际 7/8 双向交叉链接均拒绝。升级前需一致备份，格式不降级；真实断电、满盘和完整迁移回退未测。DATE 预处理参数在绑定时转换为文本，不能据此声明独立参数投影类型兼容。
- 官方回归：64 份原文件中 30 通过、34 失败，语句匹配/不一致/上游忽略/异常为 1528/603/28/0；无未执行、超时或基础设施错误。28 份历史通过文件按原上下文全部守住；benchmark 领域从 94 条匹配增至 849 条，仍有 482 条不一致。`dtype/date.test` 从 16/113/0/0 到 57/72/0/0，仍失败。[机器证据](compatibility/results/2026-11-12-date-columns-macos-arm64.json)及[回归记录](docs/mo-regression.md#2026-11-12-date-列子集阶段回归)保留逐文件、夹具和输入摘要；本阶段不是新二进制全量回归。
- 对外差异：固定官方 result 预期整数 DATE 谓词不匹配、对应 DELETE 不删除；当前实现及隔离 MO 4.2.8 均会匹配并删除。隔离镜像与固定源码是否同版、固定源码实际运行行为均 Unverified。UTC 下 Connector/J 日期绑定与取值等所测路径一致；NULL 约束错误码和 CAST 列标签仍不同，对照脚本因此返回 1。
- 验证：`make check`、`make inventory` 通过；Rust 默认 254 项通过、35 项忽略，真实 v50 reader 拒读另行运行，其余历史 reader/数值 oracle 未逐项补跑；Python 10 项、Go race、vet、真实客户端及进程恢复检查通过。建表、加列及视图的故障注入和强杀测试通过。最终构建与回归二进制 SHA-256 均为 `ca17221cf533540e80acf94c9e8af065d85f67a86d12331e07f7f973806a71b5`；258 个代码文件的物理行数见[清单](docs/code-size-report.md)。未修改实验 feature，未运行 `make experiments`。

### 2026-11-12 — 带连字符的标识符子集

- Added：库、表、列和视图支持带连字符的反引号名称，复用现有目录与授权路径；普通及分组查询修正引用列的结果标签。首次有效持久化此类名称时同事务升至 redb v50，真实 v49 读取器拒读；无需修改 ABI 或新增依赖。带点、空格、Unicode 和转义反引号等仍未完成；升级前需一致备份，格式不降级，真实断电、满盘及完整迁移回退未测。[ADR 0083](docs/adr/0083-hyphen-identifiers.md)记录参考和取舍。
- 官方原始回归：94 份独立文件为 23 通过、70 失败、1 异常，语句匹配/不一致/上游忽略/异常为 5880/5702/240/70；无文件未执行、超时及准备/清理错误。先前 9 份自动建库阻塞解除但仍失败；28 份通过守护项按原上下文均保持通过，其中 5 份 TPC-H 加载文件必须随 benchmark 领域运行。输入、夹具、前后结果及日志摘要见[机器证据](compatibility/results/2026-11-12-hyphen-identifiers-macos-arm64.json)和[回归记录](docs/mo-regression.md#2026-11-12-连字符标识符阶段回归)。这不是新二进制的全量回归。
- 验证：`make check`、`make inventory` 通过；Rust 默认 252 项通过、34 项忽略，单独运行真实 v49 拒读 v50 测试，其余历史 reader/数值 oracle 未逐项补跑；Python 10 项、Go race、vet、真实客户端及进程恢复检查通过。隔离 MO 4.2.8/JDBC 的 21 步有 3 步差异：重复建库错误文本，以及带点库名创建/删除；镜像与固定源码是否同版 Unverified。原 case/result 未改，未操作现有 MO 容器和数据，未部署替换。

### 2026-11-12 — DECIMAL 二进制全量原始回归

- 官方原 case/result 未改，启用元数据比较。冻结二进制对 72 领域 1009 文件的报告为 16 通过、758 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 28/969/7/4/1、语句 31177/61917/1179/2029。11 份有准备或清理错误，与状态重叠；混合结果不是单次端到端运行。上一混合口径的 21 份通过项保持通过，完整口径与逐文件证据见[全量回归](docs/mo-regression.md#2026-11-12-decimal-二进制全量及隔离复跑)。
- 验证：领域及隔离运行均有报告、无超时，逐文件及语句总数与原报告核对；1009 份 case/result 的前后哈希一致。仅更新证据与文档，未修改代码或部署；该二进制的 `make check` 和 `make inventory` 结果见下文。

### 2026-11-12 — 精确 DECIMAL 列及预处理参数复用

- Added：DECIMAL/NUMERIC 列的有限精确赋值、比较、分组和 MIN/MAX；保留声明精度及 scale 到普通与预处理结果，使用 `bigdecimal` 0.4.11 和显式 HalfUp，并限制输入与指数。源码参考、依赖取舍、行为对照和尚未实现的算术、CAST、主键及隐式转换见 [ADR 0082](docs/adr/0082-decimal-columns.md)。超过 38 位的数值字面量及科学记数法数值字面量与 DECIMAL 列比较明确拒绝。
- Fixed：服务端预处理语句缓存自己的参数类型，每次按新的 NULL 位图和参数值解码；此前客户端复用类型时后续值被静默写成 NULL。长数据优先、执行失败后保留及 reset/预算行为有协议和网关测试；真实 Connector/J 同一语句连续写入五个不同 double 与隔离 MO 输出一致。
- Changed：首次有效建表或加列使用 DECIMAL 时与目录、数据同事务升级至 v49；实际 v48 旧读取器拒读，建表与加列故障注入及进程强杀恢复测试通过。升级前需一致备份，格式不降级；真实断电、满盘和完整迁移回退未验证。新增精确值和精度/scale 原生响应将 ABI 升至 7.0，实际 6/7 双向交叉链接均拒绝；C 布局、释放协议和能力位不变。
- 官方回归：65 份原文件分别独立执行，22 通过、43 失败，匹配/不一致/上游忽略/异常为 3534/2889/88/0，21 份先前通过项全部守住；同夹具成功日志行新增 288、丢失 0。额外 4 份预处理文件仍失败，成功日志新增 38、丢失 0；无未执行、超时、准备或清理错误。[逐文件证据](compatibility/results/2026-11-12-decimal-columns-macos-arm64.json)及[回归记录](docs/mo-regression.md#2026-11-12-decimal-列子集阶段回归)给出输入与输出摘要。这不是新二进制的全量结果。
- 验证：`make check`、`make inventory` 通过；Rust 默认 248 项通过、33 项默认忽略，其中实际 v48 reader 拒读已单独运行，其余历史 reader/数值 oracle 未逐项补跑；Python 10 项、Go race、vet、真实客户端和进程恢复检查通过。冻结二进制与最终构建 SHA-256 均为 `fae6ab67921b1463469f4172c25d5af3a151fbf7e2f91e313c9956ef933f2aab`。隔离 MO 镜像与固定源码是否同版 Unverified；未修改实验 feature，未运行 `make experiments`。
- 检查过程：首轮 `make check` 在代码清单阶段发现 DECIMAL 对表达式求值器的循环依赖；将赋值求值移回写入模块后消除。第二轮在两条仍假定 DECIMAL 列全部不支持的旧测试失败；改为验证 DECIMAL 主键拒绝和非法混合 DDL 不升级格式后，定向测试及最终检查通过。

### 2026-11-12 — CHAR 列子集

- Added：CHAR(0..255)、默认长度 1、Unicode 字符数限制、长度外 ASCII 空格截断及长度内尾空格保留；复用现有事务、过滤、分组、MIN/MAX 和 text 单元值，普通和服务端预处理返回 CHAR 类型及声明精度。MO 源码、对照及边界见 [ADR 0081](docs/adr/0081-char-columns.md)；数字隐式转换、字符串主键、CAST/LIKE/函数和完整 collation/约束仍缺失，没有新依赖。
- Changed：首次有效建表或加列使用 CHAR 时同事务升级存储读取门禁至 v48，真实 v47 reader 拒读；建表、加列的故障注入和强杀验证格式、目录、行和视图恢复。升级前需一致备份，格式不降级；真实断电、磁盘满及完整迁移回退仍未验证。原生响应增加 CHAR 类型与允许为零的长度，ABI 提升至 6.0；实际 ABI 5/6 双向交叉链接均拒绝，C 结构和所有权不变。
- 官方回归：61 份相关及守护原文件为 21 通过、40 失败，匹配/不一致/上游忽略/异常为 3178/2619/80/0，21 份先前通过项守住；同夹具成功日志行新增 103、丢失 0。`dtype/char.test` 从 12/92/8/0 到 34/70/8/0，仍失败。[逐文件证据](compatibility/results/2026-11-12-char-columns-macos-arm64.json)保留首轮错误夹具导致的 45 条异常及五份重跑；无文件未执行、超时或准备/清理错误。该阶段未全量复跑。
- 隔离 MO 4.2.8/Connector-J 的 20 步普通/服务端预处理对照在所测值、字段和错误上输出一致；镜像与固定源码是否同版 Unverified。首次 ABI 探针调用因 Python 模块路径未设置而未启动，修正调用后双向测试通过。
- 验证：`make check`、`make inventory` 通过；Rust 默认 245 项通过、32 项默认忽略，其中单独运行实际 v47 reader 拒读，其余历史 reader/数值 oracle 未逐项补跑；Python 10 项、Go race、vet、真实客户端和进程恢复检查通过。最终构建与官方回归二进制 SHA-256 均为 `71c400e548b260096af418b801813232ec902d4a76b9727495c65467260b9ee6`；代码文件实际物理行数见[清单](docs/code-size-report.md)。未修改实验 feature，未运行 `make experiments`。

### 2026-11-12 — 32 位整数阶段全量原始回归

- 官方原 case/result 未改，启用元数据比较。冻结二进制对 72 领域 1009 文件的报告为 9 通过、765 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 21/976/7/4/1、语句 28260/64834/1179/2029。11 文件有准备或清理错误，与状态重叠；混合结果不是单次端到端运行。上一混合口径的 19 份通过项保持通过。详细口径、局限和逐文件证据见[全量回归](docs/mo-regression.md#2026-11-12-32-位整数二进制全量及隔离复跑)。
- 验证：领域及隔离运行均有报告、无超时，逐文件和语句总数与原报告核对；未修改代码或部署。此前该二进制的 `make check` 和 `make inventory` 结果见下文。

### 2026-11-12 — 32 位无符号与 MEDIUMINT 基础

- Added：INT/INTEGER UNSIGNED、MEDIUMINT 有符号和无符号子集，复用现有整数值、主键、自增、过滤、聚合及协议路径；MEDIUMINT 按隔离 MO 实测保存完整 i32/u32 范围，目录保留 24 位声明。已支持整数声明接受更大显示宽度，修正此前误将源码注释 255 当实际上限的实现；INT/BIGINT 结果字段精度改为 32/64，整型越界保留 `1690/22001`。参考、边界和取舍见 [ADR 0080](docs/adr/0080-integer-32-types.md)。
- Changed：首次有效持久化新类型时，建表/加列与读取门禁同事务升至 v47；实际 v46 旧 reader 拒读，建表及加列的故障注入、进程强杀、目录/行/视图和格式边界测试通过。需升级前一致备份、不能在线降级；真实断电、磁盘满和完整迁移回退未测。没有新依赖或 ABI 变化。
- 官方回归：53 份相关及守护文件各在独立临时服务/JVM 执行，20 通过、33 失败，匹配/不一致/上游忽略/异常为 2930/1917/72/0；无文件未执行、超时或准备/清理错误。此前 19 份通过文件均守住，嵌套视图权限文件新增通过；成功 SQL 多重集新增 155、丢失 0。`dtype/int.test` 从 63/156/3/0 到 113/106/3/0，仍失败；[逐文件证据](compatibility/results/2026-11-12-integer-32-macos-arm64.json)与[回归记录](docs/mo-regression.md#2026-11-12-32-位整数阶段回归)保留同夹具结果，未用此前旧二进制全量结果冒充本次全量。
- 隔离 MO 4.2.8/Connector-J 的 26 步普通/服务端预处理对照在已测值、字段和错误上输出一致；镜像与固定源码是否同版 Unverified。完整 BIGINT UNSIGNED、默认值、整数 CAST/隐式转换、十六进制字面量及其他完整能力仍缺失；声明宽度超过 i64 最大值明确拒绝，而隔离 MO 在该边界返回内部 panic 错误。
- 验证：`make check`、`make inventory` 通过；Python 10 项、Rust 默认 243 项通过，31 项默认忽略中单独运行了实际 v46 reader 拒读 v47 的测试，其余历史 reader/浮点 oracle 未逐项补跑。Go race、vet、真实客户端和进程恢复检查通过；最终构建与原始回归二进制 SHA-256 均为 `03dbcf1edcc8a9fdd32468c1a13f3b89f12c616d7798b3a2696cd70eab43a98e`。首次完整检查因旧 INT 越界断言仍要求 SQLSTATE `22003` 而失败，按隔离 MO 所测 `1690/22001` 更新断言后重跑通过。

### 2026-11-12 — 全量原始回归与窄整数基础

- Added：TINYINT/SMALLINT 有符号及无符号子集覆盖范围检查、单列主键/自增、过滤和既有聚合；服务端预处理返回真实列定义，包装的 MySQL 错误保留错误码。列数或 signedness 在准备后变化时返回 `1615/HY000` 要求重新准备，避免 Connector/J 使用旧 signedness 静默读错。具体边界、MO 源码和 sqlparser 参考及取舍见 [ADR 0079](docs/adr/0079-narrow-integer-types.md)；无新依赖或 ABI 变化。
- Changed：首次有效建表或加列使用窄整数时，在同一 redb 写事务准备旧格式依赖目录并升至 v46；实际 v45 reader 拒读，创建和加列的故障注入与进程强杀测试通过。升级前需一致备份、格式不降级；真实断电、磁盘满及完整迁移回退未验证。
- Fixed：官方回归统计区分整文件上游 skip，并把官方测试器准备/清理错误归属到实际文件；新增测试覆盖，避免将一个文件的错误标给整个领域。先前已实测修复的启动就绪判断减少了 72 次无效 JVM 和累计 736.249955 秒等待；该数字仅适用于当时受限环境，不代表一般性能收益。
- 原始全量：聚合阶段二进制对 72 领域 1009 文件的报告为 9 通过、765 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 19/978/7/4/1、语句 27251/65843/1179/2029，另有 11 文件准备或清理错误，与状态重叠。混合结果不是单次端到端运行；[逐文件证据](compatibility/results/2026-11-12-full-suite-macos-arm64.json)和[回归记录](docs/mo-regression.md#2026-11-12-官方全量执行与隔离复跑)保留原始口径、超时重跑及基础设施细节。
- 窄整数新二进制单独重跑 48 份受影响或已通过原文件：19 通过、29 失败，语句 2434/1651/69/0；无未报告、未执行、超时或准备/清理错误。此前 19 份通过项全部保持通过；TINYINT/SMALLINT 原文件仍分别为 130/111/3/0、111/99/12/0。具体结果、前后夹具和哈希见[逐文件证据](compatibility/results/2026-11-12-narrow-integer-macos-arm64.json)。新二进制没有全量复跑。
- 验证：`make check`、`make inventory` 通过；Python 10 项、Rust 默认 241 项通过，30 项默认忽略中单独运行了真实 v45 旧 reader 拒读，其他历史 reader/浮点 oracle 未逐项补跑；Go race、vet、真实客户端和进程恢复检查通过。最终构建与官方回归二进制 SHA-256 均为 `469dbeecce08b12c98f7444dffb61f3a83d14117845fe3d09411818ef764269d`。20 步隔离 MO 4.2.8/JDBC 对照前 19 步一致，重建表改变 signedness 时 MO/Connector-J 返回错误值 `255`、本实现报重准备；镜像与固定源码是否同版 Unverified。
- 局限：完整类型转换、日期/DECIMAL、约束、元数据、连接和聚合等仍有大量原 case 失败，不能替代 MO。未修改原 case/result，未操作现有 MO 容器和数据，未做部署替换。

### 2026-11-12 — 聚合阶段恢复验证

- Fixed：官方回归的临时用例、资源和数据改放系统私有临时目录，避免并行 `go vet ./...` 在仓库内遍历时遇到删除中的目录；本次首次 `make check` 因该竞争在 vet 阶段报 `no such file or directory`，Go race 已通过。修改后官方 `owner.sql` 以 37/37 通过，完整 `make check` 重跑通过。
- 原始回归：同一夹具的 30 份历史守护文件为 8 通过、22 失败，匹配/不一致/上游忽略/异常=1884/862/24/0，无文件级未执行、超时或预备/清理错误；此前 8 份通过项保持通过，成功 SQL 多重集新增一条 COUNT 查询且无丢失。COUNT/MIN/MAX 三份聚合原文件分别为 28/160/0/0、11/53/7/0、20/206/2/0，均失败；存在 COUNT 字段标签/precision 不同及混合类型建表失败等前置缺口。详见[回归记录](docs/mo-regression.md#2026-11-12-聚合阶段恢复执行)与[逐文件证据](compatibility/results/2026-11-12-aggregation-verified-macos-arm64.json)。
- 验证：`make check`、`make inventory` 通过；Rust 默认测试 238 通过、29 项忽略，Python 9 项通过，Go race、vet 及真实 MySQL 客户端/进程恢复检查通过。测试二进制与最终构建 SHA-256 均为 `bcdaf8c9dbb36a495cc8ff8030cb10135bcb871e8dc276ad42c2c49b7f9e3153`。29 项历史读取器/浮点 oracle 等默认忽略未逐项补跑；本阶段未修改实验 feature，未运行 `make experiments`。原始全量仍须重新执行，不能据这 33 份推算；未接触现有 MO 容器或部署。

### 2026-11-12 — 接续全量证据与有界分组聚合基础

- Added：统一 COUNT(*)/COUNT(expr)/单参数 COUNT DISTINCT、MIN/MAX、有限 GROUP BY/HAVING 与别名/位置排序，复用现有快照、授权、标量投影及结果路径；状态超过 4 MiB 明确拒绝，空表/NULL、参数、回滚重启、授权撤销、正负零、取消和预算有内核测试。[ADR 0078](docs/adr/0078-bounded-grouped-aggregation.md)记录实际 MO、SQLite/sqlparser 参考、取舍与边界。没有新增依赖、ABI、磁盘格式或凭证；持久分组/聚合视图明确拒绝，SUM/AVG、spill、完整类型/排序规则及 COUNT JDBC precision=64 仍缺失。
- Fixed：回归工具只接受活进程的正式就绪日志，避免把 bind 失败里的端口 0 当作就绪；全部未报告文件计入未执行，单范围和套件均保留真实原因，全量执行前记录逐文件 case/result 哈希。1009 份 case/1010 份 result（含一份无 case 的孤立 result）、72 领域全部重新清点并尝试启动；本轮全部受沙箱 `bind: operation not permitted` 阻塞，匹配/不一致/上游忽略/异常=0/0/0/0、未执行=1009，不声称原 case 已跑或先前八份通过文件已守护。
- Fixed：Go 测试夹具在监听失败时关闭此前打开的内核，避免耗尽 bridge 的 8 个引擎槽位。实际前后 Go race 都有 37 个失败，原为 10 个 bind 拒绝及 27 个连锁引擎耗尽，修正后均保留真实 bind 原因、引擎耗尽为 0。执行器同条件下从 72 次无效 JVM/736.249955 秒累计等待降到 0 次；不作为 SQL 吞吐或一般资源收益。[机器证据](compatibility/results/2026-11-12-grouped-aggregation-macos-arm64.json)包含全量逐文件输入、状态及实验口径。
- 验证：Python 9 项通过；Rust fmt、Clippy 和 workspace 默认测试通过（238 passed、29 ignored），其中新增聚合 7 项、原有 local_sql 14 项通过；release/Go 构建、Go native/race 包、`go vet ./...`、版本及 `make inventory` 通过。每个代码文件实际物理行数见[自动清单](docs/code-size-report.md)。`make check` 未通过：37 个真实网络测试因沙箱端口限制失败；修正夹具后的 Go race 重跑仍有上述环境失败，不能提升为完整门禁通过。29 项原有忽略（旧读取器/浮点 oracle 等）没有另行补跑，实验 feature 未修改，未额外运行 make experiments。
- 首次 `cargo check` 因分组键 Clone 要求失败，改为 BTreeMap entry 后解决；后续 normalize visitor 使用了只读接口，改用 VisitMut。首轮新增排序断言放错合成表、以及既有测试仍要求 GROUP BY 拒绝导致定向测试/首轮 make check 失败，已分别修正夹具和将拒绝边界改为 ROLLUP，最终受影响测试全部通过。新二进制单独尝试官方 `func_aggr_count.test`，同样在启动时阻塞，没有用旧二进制全量尝试冒充新功能回归。
- 交付限制：`git add` 被沙箱拒绝创建共享 Git 目录 `index.lock`，未 commit/push，HEAD 保持 `524ecee`；改动留在指定 `codex/rust-kernel` 工作树。没有新建开发线、操作现有 MO 容器/数据或部署替换；完整 MO 回归、迁移回退和同负载资源比较仍未完成。

### 2026-11-11 — 会话当前角色函数子集

- 普通查询和有限视图支持 `current_role()` / `current_role_name()`；视图在授权身份切换时仍返回调用会话的角色，主角色变化即时生效。`current_role()` 的 SQL/服务端预处理暂时拒绝：默认 Connector/J 可能回退为客户端执行并返回与 MO 不同的结果；`current_role_id()` 和副角色后主角色选择仍有差异。[ADR 0077](docs/adr/0077-current-role.md)记录参考、实验和取舍；无新增依赖、存储格式或 ABI。
- 未修改 `grant_view.sql` 从 48/8/0/0 到 49/7/0/0、`grant_view_complex.sql` 从 26/11/0/0 到 27/10/0/0，均仍失败。30 文件共 8 通过、22 失败，1883/863/24/0；24 条为上游忽略，异常、文件级未执行、预备/清理错误和超时为 0。五份既有通过文件继续通过，见[原始回归](docs/mo-regression.md#会话当前角色阶段复测)和[机器证据](experiments/results/2026-11-11-current-role-macos-arm64.json)。
- 补充隔离 MO/JDBC 52 步，前后分别为 15/33/4 和 37/14/1（相同/不同/未执行），未执行因预处理被拒；仅比较状态、首值、错误码、SQLSTATE 和指定步骤的部分元数据，镜像与固定源码是否同版 Unverified。首次 `cargo test --locked -p mors-kernel --test session_roles --test sql_prepare` 发现预处理视图时把不支持误当存储故障；修复后保留损坏视图的存储故障边界并重测。同时区分严格服务端预处理和驱动自动回退。定向测试修订期间还遇到测试代码访问私有字段及误用尚不支持的多对象授权、`SELECT @var`；已改为现有接口与可观察行为，最终定向测试通过。
- 最终 `make check` 和 `make inventory` 通过，回归与最终构建二进制的 SHA-256 一致；默认忽略的历史读取器及 Go 浮点 oracle 未逐项重跑。真实 v44 读取器拒绝 v45 的独立验证见上一阶段。

### 2026-11-11 — 视图所有权与底表权限子集

- 支持视图 OWNERSHIP 的具体对象、库通配及全局授撤，继承、副角色和有限转授；分别检查 `ON VIEW` 与指向视图的精确 `ON TABLE` 别名。底表 OWNERSHIP/ALL 可支持有限单来源视图链读取，但不会由此授予转授能力；普通底表 SELECT 不自动授予视图读取。[ADR 0076](docs/adr/0076-view-ownership.md)记录 MO、PostgreSQL、MySQL 参考、实验和取舍。完整视图 SQL、视图 ALL、非管理员撤权及 ALTER VIEW 尚未完成。
- 首次有效视图所有权或精确 TABLE 别名授撤在同一事务升级 redb 至 v45。真实 v44 数据升级、授权保留、重启、旧 reader 拒读，以及提交边界故障注入和进程强杀通过；对创建者的旧 TABLE 别名授权因与隐式记录不可区分，需要管理员重新显式授予。升级前需一致备份，暂不支持在线降级；真实断电、满盘及完整迁移回退未测，无新增依赖或 ABI。
- 未修改 `grant_view_complex.sql` 从 25/12/0/0 到 26/11/0/0，仍失败；`role.test` 为 158/20/0/0、`role3.sql` 为 112/88/0/0，均仍失败。30 份原始文件中 8 份通过、22 份失败，合计 1881/865/24/0；24 条忽略为上游标记，异常、文件级未执行、预备/清理错误和超时为 0。五份既有通过文件继续通过，详见[原始回归](docs/mo-regression.md#视图所有权阶段复测)及[机器证据](experiments/results/2026-11-11-view-ownership-macos-arm64.json)。
- 补充隔离 MO/JDBC 的 23 步目标类型和转授边界无差异；最初候选错误允许 VIEW 所有权转换为 TABLE 授权，修正后重跑。66 步范围实验保留 7 处目录及函数差异；只比较状态、首值、错误码和 SQLSTATE，镜像与固定源码是否同版 Unverified。一次回归脚本复用了已有目录并读取旧摘要，已改用新标签重跑，并校验二进制哈希、夹具、测试器退出码和元数据。
- 最终 `make check` 和 `make inventory` 通过；默认忽略的其他历史读取器和 Go 浮点 oracle 未逐项重跑，v44 旧 reader 的拒读已另行验证。

### 2026-11-11 — 视图 SELECT 转授子集

- 普通角色可对具体视图、库通配或全局范围的 SELECT 凭 `WITH GRANT OPTION` 在相同或更窄范围转授，支持继承和副角色；表通配授权不混入视图，撤权及重复授权的选项变化按隔离 MO 实测生效。视图创建者身份不能替代显式转授权；显式视图 OWNERSHIP/ALL、非管理员撤权及完整视图仍缺失，见 [ADR 0075](docs/adr/0075-view-select-grant-option.md)。
- 选项与视图授权在同一事务中持久化并校验；首次有效写入升级 redb v44。真实 v43 数据升级、原有授权保留、重启和旧 reader 拒读，以及提交边界故障注入和进程强杀通过。升级前需一致备份，暂不支持在线降级；真实断电、满盘和完整迁移回退未测，无新增依赖或 ABI。
- 未改 `role_inherited_table_view_wgo.sql` 从 24/2/0/0 到 26/0/0/0，测试器返回 0。29 文件共 8 通过、21 失败、24 条上游忽略、0 异常、0 文件级未执行；五份既有通过的权限及用户名文件继续通过，详见[原始回归](docs/mo-regression.md#视图-select-转授阶段复测)和[机器证据](experiments/results/2026-11-11-view-select-grant-option-macos-arm64.json)。
- 34 步隔离 MO/JDBC 对照差异从 13 降至 0；21 步所有权实验仍有 4 处差异。只比较状态、首值、错误码及 SQLSTATE；镜像与固定源码是否同版 Unverified。初次编译需补闭包参数生命周期，首次 `make check` 因 Clippy 的条件嵌套失败，均已修正并重跑。
- 最终 `make check` 与 `make inventory` 通过；默认忽略的其他历史读取器和 Go 浮点 oracle 未逐项重跑。首次候选版本与最终构建哈希不同，已以最终产物重新执行升级、官方回归和隔离对照。

### 2026-11-11 — 单项表权限转授子集

- 普通角色可在具体表、当前库/指定库及全局范围，基于单项 SELECT/INSERT/UPDATE/DELETE/TRUNCATE 的 `WITH GRANT OPTION` 转授；支持角色继承、副角色和混合权限，作用域不足或缺少任何一项时拒绝。重新无选项授权会去掉选项，上游撤权不级联已转授权限。视图自身转授、非管理员撤权及完整权限仍缺失，见 [ADR 0074](docs/adr/0074-individual-table-grant-option.md)。
- 新增的选项记录与实际授权在同一事务提交，启动拒绝损坏或孤儿选项；首次有效单项转授选项升级 redb v43，真实 v42 数据升级、重启及旧 reader 拒读通过。升级前需一致备份，暂不支持在线降级；故障注入、进程强杀、跨租户和对象清理已覆盖，真实断电、满盘及完整迁移回退未测；无新增依赖或 ABI。
- 未修改 `grant_privs_role.sql` 从 156/70/0/0 到 160/66/0/0，`role_inherited_table_view_wgo.sql` 从 21/5/0/0 到 24/2/0/0，均仍失败。29 文件共 7 通过、22 失败、24 条上游忽略、0 异常、0 文件级未执行；五份既有通过的权限及用户名文件继续通过，详见[原始回归](docs/mo-regression.md#单项表权限转授阶段复测)和[机器证据](experiments/results/2026-11-11-individual-grant-options-macos-arm64.json)。
- 隔离 MO/JDBC 40 步差异从 17 降至 0，另 26 步边界无差异，均无未执行；仅比较执行状态、首值、错误码及 SQLSTATE，镜像和固定源码是否同版 Unverified。首次定向测试因测试辅助函数接收 `&Engine` 而编译失败，改为 `&Arc<Engine>` 后通过；边界实验脚本把步骤数误写为 27，修正为 26 后重跑。
- `make check`（含 Rust 格式、clippy、默认测试及 Go race/vet）和 `make inventory` 通过；默认忽略的其他历史读取器与 Go 浮点 oracle 未全部单独运行。

### 2026-11-11 — 单项截表权限授撤子集

- 普通角色可按具体表、当前库/指定库或全局范围授撤 `TRUNCATE`，与现有表数据权限混合授权；真实截表判权检查当前及继承角色，撤权生效，对象或角色删除清理对应记录。单项转授选项、视图权限和完整授权仍未实现。[ADR 0073](docs/adr/0073-truncate-privilege.md)记录 MO、PostgreSQL/MySQL 参考与取舍。
- 对存在的角色首次执行支持的单项授撤会升级至 redb v42，撤权即使原无记录也可能升级；真实 v41 数据升级、重启及旧 v41 程序拒读通过。升级前需一致备份，不支持在线降级；无新增依赖或 ABI。混合授撤/批量角色的提交前后故障注入和进程强杀、跨租户及对象清理测试通过；真实断电、满盘和完整迁移回退未测。
- 未修改 `role3.sql` 从 107/93/0/0 变为 112/88/0/0，`grant_privs_role.sql` 从 154/72/0/0 变为 156/70/0/0，均仍失败；五份既有通过的权限及用户名文件继续通过。28 份文件合计 7 份通过、21 份失败，24 条上游忽略、0 异常、0 文件级未执行，完整结果见[回归记录](docs/mo-regression.md#单项截表授权阶段复测)和[机器证据](experiments/results/2026-11-11-truncate-privilege-macos-arm64.json)。
- 隔离 MO/JDBC 31 步差异从 18 降至 1，未执行为 0；仅比较状态、首值、错误码及 SQLSTATE，镜像与固定源码是否同版 Unverified。首版遗漏单项语法分支导致撤权失败，修复后重测；首条定向命令因 `--exact` 未使用全名匹配到 0 条，已改用正确筛选重跑。`make check`、`make inventory` 通过；默认忽略的其他历史读取器及 Go 浮点 oracle 未全部单独运行。

### 2026-11-11 — 列目录隔离实验

- 使用隔离的 MO 4.2.8 与当前二进制、合成数据和 JDBC 比较列目录：25 步中 11 处不同，无未执行；MO 暴露隐藏行身份列，系统表的真实列序也不同于当前部分投影。[实验记录](experiments/results/2026-11-11-column-catalog-probe-macos-arm64.json)和 [ADR 0071](docs/adr/0071-relation-catalog.md#列目录后续实验)列明语句、参考、比较范围和后续约束。镜像与固定源码是否同版 Unverified。
- 当前行身份仅用于存储，未注册 `mo_columns`，避免伪造或静默遗漏列；未改变实现、存储格式、ABI 或原始回归结果。上阶段 `make check` 和 `make inventory` 已通过，本次仅记录实验，未重复构建。

### 2026-11-11 — 带引号角色名子集

- 在创建、删除、改名、角色及权限授撤和会话切换中支持带引号的现有 ASCII 角色名；角色来源折叠大小写，用户接收方保留现有大小写规则，并复用实际授权、成员和租户边界。`$`、点、Unicode 等角色名及完整错误和管理员角色切换仍缺失。无新增依赖、磁盘格式或 ABI；参考与取舍见 [ADR 0072](docs/adr/0072-quoted-roles.md)。
- 未改 `inner_object.sql` 从 40/72/16/52 变为 72/92/16/0，仍失败：原 52 条连接阻塞中 22 条匹配、30 条不一致，另有 10 条原失败转为匹配。`create_role.sql` 从 48/57/0/0 变为 54/51/0/0，仍失败；五份既有通过的权限和用户名文件继续通过。26 份文件共 7 份通过、19 份失败，24 条上游忽略，异常、文件未执行和预备/清理错误均为 0。完整摘要和逐行转换见[回归记录](docs/mo-regression.md#带引号角色阶段复测)与[机器证据](experiments/results/2026-11-11-quoted-roles-macos-arm64.json)。
- 隔离 MO/JDBC 37 个参考步骤差异由 32 降至 10；初次扩展实验因旧版连接失败未捕获而中断，补充记录后重跑。首次原始回归中两个文件误用了 fixture 夹具，核对后均以基线 root 夹具另起标签重跑。镜像与固定源码是否同版 Unverified，完整 MO 套件、迁移回退及同负载资源比较未执行。
- `make check`、`make inventory` 和角色授权、撤销、跨租户、重启定向测试通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行。

### 2026-11-11 — 数据库和关系系统目录只读子集

- 从实际数据库、表和视图状态投影 `mo_database.account_id/datname` 与 `mo_tables.account_id/reldatabase/relname/relkind`；系统租户在获得授权后可查询各租户，普通租户仅可查看自身及共享系统目录。其余列、`SELECT *` 和完整结果元数据明确拒绝，`mo_columns` 等尚未实现的表不会伪造；扫描设有预算，超限明确失败。[ADR 0071](docs/adr/0071-relation-catalog.md)记录 MO、PostgreSQL 和 MySQL 的参考与取舍。
- 系统租户对两张目录表的具体授权或撤权首次生效时升级至 redb v41；真实 v40 数据升级、重启与旧版拒读，以及提交边界故障注入和进程强杀通过。升级前需一致备份，不支持在线降级；历史物理同名库继续优先，不自动覆盖。无新增依赖或 ABI；真实断电、满盘、完整迁移和回退未验证。
- 26 份未改原始文件中 7 份通过、19 份失败；24 条上游标记忽略，`inner_object.sql` 因角色连接阻塞有 52 条未执行并由测试器计为异常；未执行文件、预备/清理错误和超时均为 0。`inner_object.sql` 从 39/73/16/52 变为 40/72/16/52，五份既有通过文件继续通过。详情见[回归记录](docs/mo-regression.md#库表目录阶段复测)及[机器证据](experiments/results/2026-11-11-relation-catalog-macos-arm64.json)。
- 隔离 MO/JDBC 42 步差分从 18 降至 2，剩余均为 `mo_columns` 未实现；比较状态、错误码、SQLSTATE、列名和小结果集全部行，不比较完整字段元数据，镜像与固定源码是否同版 Unverified。初次实验确认现有内核不支持显式事务内 DDL，测试改为验证其拒绝及目录不变，未声称支持 DDL 回滚。
- `make check` 和 `make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行，v40 旧程序拒读 v41 已另行验证。

### 2026-11-11 — ALTER TABLE 授权与可空列子集

- 支持数据库级 ALTER TABLE 权限授撤、继承与有限转授，以及单个可空列的 ADD、FIRST/AFTER；旧行、主键列序和依赖的嵌套通配视图在同一事务更新。非空、非 NULL 默认、多列、DROP/MODIFY 和在线大表变更仍缺失，冲突和预算超限明确拒绝。[ADR 0070](docs/adr/0070-alter-table-add-column.md)记录 MO、SQLite 和 PostgreSQL 的参考与取舍。
- 对已有角色执行该权限授撤升级至 redb v40；真实 v39 数据升级、新版重启和旧版拒读通过。升级前需一致备份，不支持在线降级；授权和表结构/旧行/嵌套视图的提交边界注入错误与进程强杀通过。真实断电、满盘、完整迁移和回退未验证；无新增依赖或 ABI。
- 未修改原始 `role.test` 从 152/26/0/0 变为 158/20/0/0，`role3.sql` 从 104/96/0/0 变为 107/93/0/0，均仍失败；原始 DDL 文件从 179/287/6/0 变为 185/281/6/0，复合主键是首个建表阻塞。24 份文件中 7 份通过、17 份失败，8 项为上游标记忽略；异常、未执行文件及预备/清理错误为 0。完整摘要见[回归记录](docs/mo-regression.md#alter-table-阶段复测)和[机器证据](experiments/results/2026-11-11-alter-table-macos-arm64.json)。
- 隔离 MO/JDBC 21 步授权和加列差分为 0；19 步位置、嵌套视图及错误实验保留 1 处差异（非空列），镜像与固定源码是否同版 Unverified。初次视图差分发现底表加列使通配视图失效，补充事务维护后重测；初次编译错误已修复。完整 MO 能力及替换门禁未完成。
- `make check` 和 `make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行，v39 旧程序拒读 v40 已另行验证。

### 2026-11-11 — 密码历史策略和用户 host

- 支持租户级密码历史次数与重用间隔、真实创建/改密校验、重启保留与用户/租户删除清理；拒绝操作不改变当前凭据。`CREATE USER name@host` 持久化实际 host，并从 `mo_user.user_host` 只读投影；重用历史验证器不对 SQL 公开。参考和差异见 [ADR 0069](docs/adr/0069-password-history.md)。
- 未改的 `password_reuse.sql` 从 5/102/0/0 变为 83/24/0/0，24 项均为敏感历史列未实现；`alter_user_password.sql` 从 64/6/0/0 变为 65/5/0/0。23 份原始文件中 7 份通过、16 份失败；`operate_catalog.sql` 有 2 条上游标记忽略，其余忽略、异常、文件级未执行及预备/清理错误均为 0，详见[原始回归](docs/mo-regression.md#密码历史与-host-阶段复测)及[机器证据](experiments/results/2026-11-11-password-reuse-macos-arm64.json)。
- 密码历史使用现有无盐双 SHA-1 验证器而非现代抗离线猜测哈希；数据库文件和备份需按敏感凭据保护。每用户历史超过 4096 条或 1 MiB 显式失败。完整密码管理和目录列仍缺失；并未更改原始预期或伪造列值。
- 首次设置历史变量或创建非默认 host 用户升级至 redb v39；两条真实 v38→v39 路径的重启及旧版拒读、提交前后注入失败及进程强杀通过。升级前需一致备份，不支持在线降级；无 ABI 或依赖变更，真实断电、满盘及完整迁移回退未测。
- 隔离 MO/JDBC 密码历史 26 步差异从 16 降至 0，host 19 步为 0，只比较状态、错误码、SQLSTATE 和首值；镜像与固定源码是否同版 Unverified。最终 `make check`、`make inventory` 通过；其他默认忽略的历史读取器及 Go 浮点 oracle 未全部单独运行。
- 首次全量检查因旧版升级实验共享 `target` 而链接了旧归档，已隔离历史构建并重建，最终二进制 SHA 与全部原始用例及探针一致。初次汇总脚本误读旧目录，另一次升级实验输出文件重名；修正后分别重跑并核验摘要。


### 2026-11-11 — 账号和角色系统目录只读子集

- 从真实身份状态按租户投影 `mo_role.role_name`，系统租户投影 `mo_account.account_name`，沿用授权及撤权检查；完整系统表、其他字段、`SELECT *` 和结果元数据仍未完成。没有新增依赖或 ABI；参考与取舍见 [ADR 0068](docs/adr/0068-account-role-catalog.md)。
- 修复 v37 持久授权虚拟 `mo_user` 后无法重启；首次有效虚拟系统库/表授撤升级至 v38，真实旧数据恢复、新版重启和旧版拒读通过。升级前须一致备份，不支持在线降级；旧物理同名库仍优先，不自动覆盖或迁移。
- 未改 `tenant/role.test` 从 10/1/0/0 变为 11/0/0/0，账号创建、删除及角色创建、删除用例匹配数增加但仍失败。22 份文件中七份通过、十五份失败；`operate_catalog.sql` 两条上游标记忽略，异常、文件级未执行和预备/清理错误均为 0，详见[原始回归](docs/mo-regression.md#账号与角色目录阶段复测)与[机器证据](experiments/results/2026-11-11-account-role-catalog-macos-arm64.json)。
- 隔离 MO 28 步目录探针差异由 18 降至 0，仅比较状态、错误码、SQLSTATE 和首值；镜像与固定源码是否同版 Unverified。重启、角色授权撤销故障注入和进程强杀通过；旧物理库无格式升级路径的前后读写通过，真实断电、满盘、完整迁移及回退未验证。
- 首次重启回归重现旧版虚拟授权校验失败；首版修复又触发 redb 重复打开表，复用现有句柄后通过。首次强杀测试使用未实现的批量默认角色语法，拆成支持的两条建用户语句后通过。
- 最终 `make check`、`make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行，v37→v38 的真实旧程序拒读已另行验证。

### 2026-11-11 — 认证重试和临时锁子集

- 实现租户级失败阈值、临时锁及解锁、真实握手计数和 `mo_user.login_attempts` 只读投影；未知用户和无效角色不计数，现有会话不主动断开。启用策略时认证受单写者约束，长写事务可能令新连接返回 1205；完整密码历史、有效期和分布式认证仍未实现。[ADR 0067](docs/adr/0067-login-retry.md)记录 MO 与 MySQL 参考、已验证语义和限制。
- 首次有效设置重试变量升级 redb 至 v37；真实 v36→v37 升级、重启及旧版拒读通过。Go/Rust ABI 提升至 5.0，4/5 双向交叉链接拒绝；升级前须一致备份，不支持在线降级，无新增依赖。
- 未改 `password_retry.sql` 从 29/7/0/0 改为 35/1/0/0，仍失败；其余 15 份原始文件结果不变，六份通过，忽略、异常、未执行及预备/清理错误均为 0。[回归记录](docs/mo-regression.md#认证重试阶段复测)和[机器证据](experiments/results/2026-11-11-login-retry-macos-arm64.json)保留完整摘要。
- 隔离 MO 49 步重试对照保留 1 处角色错误码差异，另 30 步密码探针无差异；重启、租户隔离、用户重建、认证并发和写竞争、损坏拒读、提交前后故障注入及进程强杀通过。首次网关测试因未选择数据库失败，补充真实 `USE default` 后通过；真实断电、满盘和完整迁移回退未测。
- 最终 `make check`、`make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行，针对 v37 的真实 v36 旧读者拒读已另行验证。

### 2026-11-11 — 租户密码强度策略子集

- 创建用户及改密按租户持久化的 `validate_password` 策略在授权写事务中执行实际校验；支持 LOW/MEDIUM、长度、用户名和字符条件，真实文本与预处理协议返回变量元数据。未持久化密码明文，拒绝消息不回显密码；这与部分 MO 错误文案有明确差异。[ADR 0066](docs/adr/0066-password-validation.md)记录参考、取舍和限制。
- 首次有效设置升级 redb 至 v36；真实 v35 数据读取、升级、重启及旧版拒读已验证，升级前须一致备份，不支持在线降级。新增 Apache-2.0 `unicode-general-category` 1.1.0；未改变 ABI，真实断电、满盘及完整迁移回退未测。
- 未改原始 `password_management_system_variable.sql` 从 0/48/0/0 变为 48/0/0/0，测试器与包装命令均返回 0；创建和改密策略文件从 29/30、8/23 分别变为 47/12、18/13，仍失败。16 份守护用例及失败/忽略/异常等见[原始回归](docs/mo-regression.md#密码强度策略阶段复测)。登录重试和历史策略尚未实现。
- 初次完整门禁发现模块依赖环，修复后通过；追加变量名支持后 Clippy 检出重复分支，已合并并重测。提交前后注入失败及进程强杀测试通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行。

### 2026-11-11 — 调用者视图子集

- 增加会话级视图安全模式，持久化 INVOKER；嵌套调用按同一活跃角色检查整条权限链，定义者节点切换至定义角色，撤权即时生效。[ADR 0065](docs/adr/0065-invoker-views.md)记录 MO 与竞品参考、角色拼接实验及剩余安全差异。
- 首次有效创建调用者视图升级 redb v35；真实 v34 数据的回滚、升级、重启和旧版拒读通过，升级前需一致备份，不支持在线降级。未引入新依赖；实际断电、满盘和通用迁移回退未测。
- 未修改 `grant_view.sql` 从 45/11/0/0 改为 48/8/0/0，`grant_view_nested_security.sql` 从 62/5/0/0 改为 65/2/0/0，仍失败；`view.test` 仍为 62/39/0/0。五份原本通过的权限文件继续通过，十份文件忽略、异常、未执行及预备/清理错误均为 0；详见[原始回归](docs/mo-regression.md#调用者视图阶段复测)。

### 2026-11-11 — 定义者视图对象及读取子集

- 支持单个有限 SELECT 视图的创建、删除、动态读取，以及视图 SELECT 的具体和通配授撤；对嵌套视图逐层在相同快照检查定义角色权限。表与视图的通配授权隔离，删除角色、库、租户和回滚均清理或保留相应事务状态。依赖列名/类型变化明确拒绝；完整 SQL、INVOKER、视图转授、ALTER VIEW、完整元数据和重绑定仍未实现。参考与取舍见 [ADR 0064](docs/adr/0064-definer-view-slice.md)。
- 首次有效创建视图或视图 SELECT 授权升级至 redb v34；真实 v33 数据升级、重启和旧版拒读通过，升级前需一致备份，不支持在线降级。无新增依赖或 ABI；提交前后故障注入及进程强杀通过，真实断电、满盘和完整迁移回退未验证。
- 三份未修改视图原 case 仍失败：`view.test` 47/54/0/0 → 62/39/0/0，`grant_view.sql` 37/19/0/0 → 45/11/0/0，`grant_view_nested_security.sql` 55/12/0/0 → 62/5/0/0。`grant_view.sql` 还有 1 次先前匹配变为失败，源于 `SET INVOKER` 未实现后继续创建默认定义者视图；五份原本通过的权限文件仍通过。十份文件忽略、异常、未执行及预备/清理错误均为 0，其他失败和对照见[原始回归](docs/mo-regression.md#定义者视图对象阶段复测)。
- `make check` 通过。初次门禁的模块依赖环、初次 clippy 优先级告警以及初次故障恢复校验重复打开表均已修复并复测；常规测试默认忽略的历史读取器和 Go 浮点 oracle 未全部重跑，v33 旧程序拒读 v34 已另行验证。

### 2026-11-11 — 无前缀系统用户名连接子集

- 普通系统用户可按用户名连接，复用 `sys:user` 的认证、锁定和角色会话，不搜索其他租户；启动用户名仍走原有入口。密码错误、锁定、重启、同名租户隔离及普通用户拒绝启动用户权限经过真实网关验证；删除用户后的连接错误码仍与 MO 不同。[ADR 0063](docs/adr/0063-unqualified-system-user.md)说明参考和边界。
- 未改原始 `grant_view.sql` 从 12/3/0/41 变为 37/19/0/0，`grant_view_nested_security.sql` 从 28/0/0/39 变为 55/12/0/0，均仍失败；先前异常包括连接阻塞及其后未执行语句，不是逐条 SQL 缺陷。`view.test` 仍为 47/54/0/0。五份原先通过的权限文件继续通过，两份角色文件仍分别为 152/26/0/0、104/96/0/0；见[原始回归](docs/mo-regression.md#无前缀系统用户连接阶段复测)。
- `make check` 通过；补充隔离 MO/JDBC 实验及范围见 ADR。

### 2026-11-11 — 视图数据库权限授撤子集

- 支持按数据库或通配范围授撤 CREATE、DROP、ALTER VIEW 权限及 grant option，复用角色继承、副角色和事务授权；撤权生效，删库、角色和租户清理记录。视图对象与 SELECT/依赖授权尚未实现，不能据此声称视图可用。[ADR 0062](docs/adr/0062-view-privileges.md)记录 MO 与竞品参考、实验和取舍。
- 首次有效授撤升级 redb 目录至 v33；真实 v32 程序创建的数据可由新版读取并授撤，新版重启保留数据与转授，旧版拒读 v33。升级前需一致备份，不支持在线降级；无新增依赖或 ABI。
- 未修改的 `role.test` 从 134/44/0/0 改为 152/26/0/0，`role3.sql` 从 95/105/0/0 改为 104/96/0/0，均仍失败；五份已通过文件继续通过。十一份的忽略、异常、文件级未执行及预备/清理错误均为 0；其余失败及首个差异见[原始回归](docs/mo-regression.md#视图数据库权限阶段复测)。
- 隔离 MO/JDBC 32 步授权实验无差异、无未执行；镜像与固定源码是否同版 Unverified。跨租户、删库重建、角色/租户删除、损坏拒读以及批量提交前后故障注入和强杀已验证；断电、满盘及完整迁移回退未测。实验中的编码、夹具和构建失败及修正见 ADR；完整 MO 能力未完成。
- `make check` 和 `make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 通过。常规套件中的旧版本读者用例默认忽略；针对 v33 的真实 v32 旧读者用例已单独运行并通过。

### 2026-11-11 — 租户用户目录只读子集

- 新增受授权的 `mo_catalog.mo_user` 用户名和锁定状态查询，读取同一租户、同一事务快照中的真实身份与锁定记录；授权撤销后立即拒绝，系统库直接写入受限。其他列、`SELECT *` 和完整元数据明确拒绝，其他系统表尚未实现。未新增依赖、存储格式或 ABI；参考、权限边界和取舍见 [ADR 0061](docs/adr/0061-user-catalog-slice.md)。
- 既有用户自建的物理 `mo_catalog` 保持优先，避免升级隐藏数据；其租户不能同时使用虚拟系统目录，仍需显式迁移。独立实验中旧版创建的物理数据经新版读写后旧版仍可重新打开，另一个无冲突租户可查询虚拟目录；这不是通用迁移或降级保证。
- 未修改的 `alter_user_password.sql` 从 57/13/0/0 改为 64/6/0/0、`create_user_default_role.sql` 从 110/17/0/0 改为 111/16/0/0，均仍失败；五份权限及用户名文件连同预备/清理通过，另六份仍失败。十一份文件的忽略、异常、文件级未执行及预备/清理错误均为 0，见[原始回归](docs/mo-regression.md#租户用户目录阶段复测)。
- 补充的隔离 MO/JDBC 39 步从 19 处差异降为 0，无未执行；仅比较状态、错误码、SQLSTATE 及最多两列数据，镜像与固定源码是否同版 Unverified。初次 `cargo check` 缺少导入、初次 `make check` 本地租户测试未包含新系统库，均修正后复测；未修改 MO 原始预期。
- 初次原始回归的清理尝试删除 `mo_catalog` 并各报错一次，包装器漏记了这些错误；已改为读取固定官方测试器的内置库列表，并将删除库失败单列为基础设施错误。重跑 11 份文件后清理错误为 0，SQL 匹配摘要不变；首次错误保留在机器记录中。
- 最终 `make check`、`make inventory` 通过；`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 在包装器修正前通过，之后内核未改动。默认忽略的历史读取器及 Go 浮点 oracle 未逐项重跑，上述隔离旧版→新版→旧版目录实验另行通过。

### 2026-11-11 — 单机提交可见性屏障子集

- 系统启动用户可在独立常量查询中调用 `mo_ctl(...,'synccommit',...)`；单机实现创建 redb 已提交快照作为可见性屏障，不提交或刷新现有事务，其他身份和未支持的命令受限。无新增依赖、磁盘格式或 ABI；参考 MO 和 redb 的取舍见 [ADR 0060](docs/adr/0060-single-node-synccommit.md)。
- 未修改的 `owner.sql`、`owner1.sql`、`role5_inherit.sql`、`role6_createuser.sql` 及其预备/清理均已通过，`create_user_case_sensitive.sql` 继续通过；六份复测文件仍失败。十一份文件的预备/清理错误、忽略、异常和文件级未执行均为 0，详见[原始回归](docs/mo-regression.md#单机提交可见性屏障阶段复测)。
- 补充的隔离 MO/JDBC 28 步差异从 12 降为 7，均为返回值：MO 返回真实 CN 提交时间戳，本实现返回单机快照屏障状态。官方预备/清理没有比较该结果，不能据此声称完整兼容；多 CN 同步及其他 `mo_ctl` 命令仍缺失，镜像与固定源码是否同版 Unverified。`make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 本阶段未单独重跑。
- 初次 JDBC 临时实验因 MO 的多行 JSON 导致输出解析失败，修正转义后通过；首次 `cargo check` 因返回引用的闭包生命周期推导失败，改为具名函数后通过。

### 2026-11-11 — 客户端会话初始数据库子集

- 未指定库的客户端连接从无当前库开始；握手显式选库和 `USE` 仍经原有权限及存在性校验。无当前库的 `SHOW TABLES` 在权限检查后返回 1046，删除当前库后同样生效；`DATABASE()` 保留 MO 实测的空字符串。[ADR 0059](docs/adr/0059-session-default-database.md)记录 MO/MySQL 参考与取舍。
- Go/Rust ABI 提升至 4.1，无磁盘格式或依赖变化。新 Go 拒绝 4.0 内核；4.0 Go/4.1 Rust 的版本及三类身份 JDBC 查询、4.1 Go/4.0 Rust 的启动拒绝已实际交叉链接验证，其他混用路径未验证。
- 未改官方 `create_user_default_role.sql` 从 109/18/0/0 改为 110/17/0/0，仍失败，首处剩余差异为 `mo_catalog` 缺失；四份 SQL 全匹配的权限文件仍被 `mo_ctl` 预备/清理阻塞。大小写用例完整通过，其他文件及失败/忽略/异常见[原始回归](docs/mo-regression.md#客户端会话缺省库阶段复测)。隔离 JDBC 33 步差异从 9 降至 0，无未执行；`make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过，默认忽略的其他历史读取器和 Go 浮点 oracle 未单独重跑。
- 初次临时 JDBC 实验因遗漏 `CheckConnect` 辅助类超时，补齐后复测通过；初次租户连接测试因驱动 DSN 将用户名中的冒号当作分隔符而失败，改用结构化连接配置后通过。

### 2026-11-11 — 用户名标识符子集

- 用户名创建、删除、角色授撤、锁定和登录支持经验证的 `$`、点、斜杠、Unicode 等名称；普通/反引号名称折叠，单引号名称保留大小写，登录按目录名称精确匹配。系统启动用户与仅大小写不同的单引号用户可共存。
- 固定使用 Apache-2.0 的 `unicode-case-mapping` 0.5.0 / Unicode 15；1,112,064 个 Unicode 标量与本机 Go 1.25.7 逐个比较一致。首次存储旧格式不支持的用户名升级至 redb v32，真实 v31 程序拒读；升级前需一致备份，不支持在线降级，无新增 ABI。
- 未改官方 `create_user_case_sensitive.sql` 从 5/12/0/0 改为 17/0/0/0，测试器及包装命令返回 0；其他 10 份原始文件仍失败或因 `mo_ctl` 预备/清理阻塞，详见[原始回归](docs/mo-regression.md#用户名标识符阶段复测)。
- 77 步 MO/JDBC 同标签差异从 71 减为 17；扩展后的 91 步余 23 处，均无未执行。已验证跨租户、重启、v31 升级/旧读取器拒读以及提交前后故障注入和强杀；未知用户错误码、空反引号、超长名称冲突错误、控制字符和全部 MO 能力仍有缺口，镜像和源码版本等价 Unverified。[ADR 0058](docs/adr/0058-user-identifiers.md)记录取舍。

记录实际交付。日期使用 Asia/Shanghai；未实现能力记录在能力矩阵和路线图中。
每次变更都应补充用户可见变化、验证、已知限制以及格式/接口兼容性影响。

## [Unreleased]

### 2026-11-11 — 用户永久锁定子集

#### Added / Changed

- 支持普通用户、租户初始管理员及系统启动用户的 `ALTER USER ... LOCK/UNLOCK`，锁定拒绝新连接而保留已有连接；授权检查、密码组合、身份删除及租户隔离见 [ADR 0057](docs/adr/0057-user-lock.md)。非空密码与 LOCK 组合拒绝，UNLOCK 组合仅解锁。
- 首次永久锁定升级 redb 目录到 v31，真实 v30 程序拒读；升级前需一致备份，不支持在线降级。无新增依赖或 ABI。

#### Validation / Limitations

- 未改的 `alter_user_password.sql` 从 52/18/0/0 改为 57/13/0/0，仍失败；两份新增密码策略原始文件为 29/7/0/0 与 8/23/0/0，均失败。四份原始文件 SQL 全匹配但被 `mo_ctl` 预备/清理阻塞；详见[原始回归](docs/mo-regression.md#用户锁定阶段复测)。
- 隔离 MO/JDBC 60 步差异从 28 降为 2，剩余系统用户目录；镜像与固定源码是否同版 Unverified。三种身份锁定/解锁的故障注入、提交前后强杀、重启和跨租户隔离，损坏/孤儿拒读及真实 v30 数据升级/旧程序拒读 v31 已验证；真实断电、满盘及跨进程握手并发未测。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 已执行；除单独执行的 v30 旧读取器外，默认忽略的其他历史读取器和 Go 浮点 oracle 本阶段未单独重跑。临时锁、重试计数、用户系统目录和其他 ALTER USER 选项仍缺失。

### 2026-11-11 — 库表 OWNERSHIP 授撤子集

#### Added / Changed

- 支持对具体库表和通配范围向普通角色或 public 授撤 OWNERSHIP，参与实际操作、继承、副角色和有限转授；数据库所有权不再错误地赋予 CONNECT，也不包含他人表的数据权限。账户和函数对象按 MO 拒绝；视图仍明确不支持。[ADR 0056](docs/adr/0056-ownership-grants.md)记录源码参考、竞品取舍与范围。
- 有效授撤升级 redb 目录到 v30，旧 v29 程序拒读；升级前需一致备份，不支持在线降级。无新增依赖或 ABI。

#### Validation / Limitations

- 未改的 `role.test` 从 131/47/0/0 改为 134/44/0/0，`role3.sql` 从 73/127/0/0 改为 95/105/0/0，均仍失败；其余七份原始文件和 `mo_ctl` 阻塞见[原始回归](docs/mo-regression.md#ownership-授撤阶段复测)。忽略、异常、文件级未执行均为 0。
- 隔离 MO/JDBC 113 步实验差异从 63 降为 4，均涉及尚不支持的视图；镜像与固定源码是否同版 Unverified。真实 v29 数据升级、旧程序拒读、损坏目录、跨租户、删库重建及授撤多角色故障注入/强杀通过；实际断电和满盘未测。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 已执行；除单独执行的 v29 旧读取器外，默认忽略的其他历史读取器和 Go 浮点 oracle 本阶段未单独重跑。初次故障测试发现启动时重复打开元数据表，首次 Clippy 发现表达式优先级及参数数目问题，均已修复并复测。

### 2026-11-11 — 用户 DDL 拒绝边界

#### Changed

- 对已支持的多用户改密列表先检查 ALTER USER 权限，再按 MO 拒绝，不修改任何用户凭据；密码中的逗号仍按字符串处理。补齐不存在用户的改密错误，以及系统与普通租户各自管理员默认角色对普通用户的拒绝，跨租户管理员角色报不存在。[ADR 0055](docs/adr/0055-user-ddl-boundaries.md)记录参考和取舍；无新增依赖、存储格式或 ABI。

#### Validation / Limitations

- 未修改的 `alter_user_password.sql` 从 48/22/0/0 改善到 52/18/0/0，仍失败；`role6_createuser.sql` 从 22/1/0/0 改善到 23/0/0/0，测试器返回 0，但 3 个 `mo_ctl` 预备/清理错误使包装器仍返回 1。其余七份原始权限文件、忽略/异常和阻塞见[原始回归](docs/mo-regression.md#用户-ddl-拒绝边界阶段复测)。
- 隔离 MO/JDBC 21 步对照从 8 处差异降为 0，比较状态、错误码、SQLSTATE、文案及重连；镜像与固定源码是否同版 Unverified。账号锁定/解锁、用户系统目录、密码策略和复杂用户选项仍未实现。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过；默认忽略的历史读取器与 Go 浮点 oracle 本阶段未单独重跑。

### 2026-11-11 — 权限拒绝错误对齐

#### Changed

- 将已实现权限检查的通用拒绝消息对齐 MO，保留 20101/HY000 及原有鉴权范围；具体错误仍按各自路径返回。参考 MO 与竞品错误约定及实验边界见 [ADR 0054](docs/adr/0054-privilege-denial.md)。无新增依赖、存储格式或 ABI。

#### Validation / Limitations

- 未改的 `owner.sql`、`owner1.sql`、`role5_inherit.sql` 原始 SQL 对照分别为 37/0/0/0、21/0/0/0、118/0/0/0，官方测试器返回 0；但预备/清理有 11、6、2 个 `mo_ctl` 错误，包装命令返回 1 并标记阻塞，不能算完整通过。其余六个原始权限文件仍失败，详见[原始回归](docs/mo-regression.md#权限拒绝错误阶段复测)。
- 隔离 MO/JDBC 实验由 10 处差异降为 1 处，剩余 `SET ROLE` 的专用错误；比较首列及错误码、SQLSTATE 和文案，镜像与固定源码是否同版 Unverified。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 本阶段未单独重跑。

### 2026-11-11 — 账号管理权限转授子集

#### Added / Changed

- 普通角色支持账号级 `CREATE/DROP/ALTER USER/ROLE` 单项及混合 `WITH GRANT OPTION`；按发起者实际启用角色与带选项的继承路径检查，重复普通授权清除相应转授选项，来源撤权不级联已转出的独立授权。权限与选项在同一事务内修改，删除角色或租户时清理。范围、MO 与竞品参考和取舍见 [ADR 0053](docs/adr/0053-account-management-grant-option.md)。
- 首次使用该转授选项升级 redb 存储至 v29，旧 v28 程序拒绝打开；升级前需一致备份，不支持在线降级。无新增依赖或 ABI。

#### Validation / Limitations

- 九个未修改 MO 原始权限文件仍全部失败，匹配数与上一阶段相同；忽略、异常、文件级未执行及预备/清理 `mo_ctl` 错误见[原始回归](docs/mo-regression.md#账号管理权限转授阶段复测)。
- 40 步账号转授实验差异从 19 降为 0，34 步混合授权实验差异从 6 降为 0；仅比较执行状态及错误码/SQLSTATE，参考镜像与固定源码是否同版 Unverified。v28 数据升级、真实旧程序拒读、损坏目录拒读、故障注入和强杀通过；实际断电、满盘及完整测试集未测。
- 包含 CONNECT/SHOW DATABASES 的混合授权仍拒绝 `WITH GRANT OPTION`，其他权限转授、内置角色和完整权限语义仍未完成。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过；除单独执行的 v28 旧读取器外，默认忽略的历史读取器和 Go 浮点 oracle 未重跑。

### 2026-11-11 — 账号混合权限授撤子集

#### Added / Changed

- 支持在一条账号级语句中组合 `CONNECT`、`SHOW DATABASES`、`CREATE/DROP/ALTER USER/ROLE`，向多个普通角色授予或撤销，`REVOKE IF EXISTS` 跳过缺失角色。权限、角色及操作者在同一写事务中检查；错误或取消不留下部分授权。[ADR 0052](docs/adr/0052-mixed-account-privileges.md)记录 MO 和竞品参考、隔离实验及范围。
- 无新增依赖、存储编码或 ABI；操作按已有权限所需的版本门槛升级目录。既有 v28 数据不能由 v27 读取，升级前仍需一致备份。

#### Validation / Limitations

- 九个未修改原始权限文件均失败；`alter_user_password.sql` 从 40/30/0/0 变为 45/25/0/0，`create_user_default_role.sql` 从 98/29/0/0 变为 99/28/0/0，其余汇总不变。预备/清理 `mo_ctl` 错误、忽略、异常和文件级未执行分别见[回归记录](docs/mo-regression.md#账号混合权限阶段复测)。
- 34 步隔离 MO/JDBC 对照从 22 处差异降为 6 处，均涉及账号管理权限转授；只比较执行状态和错误码/SQLSTATE，镜像与固定源码是否同版 Unverified。多权限多角色注入故障/强杀和真实 v27 旧数据的授撤往返通过；实际断电、满盘、v28 降级及完整测试集未测。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 和 `make inventory` 通过；常规测试中要求单独指定旧版二进制的历史格式测试仍标记为忽略。
- 账号管理单项 `WITH GRANT OPTION` 和其他混合权限仍未实现；带选项的混合授权明确拒绝。初次故障测试的 `--exact` 过滤器未匹配任何测试，已改用目标过滤器实际运行。

### 2026-11-11 — 事务截表子集

#### Added / Changed

- 支持普通表的 `TRUNCATE [TABLE]`，按表所有权或表级 ALL 检查权限，保留表定义及其他角色授权；事务可回滚，自增列重置至 1。参考 MO、PostgreSQL 和 MySQL 的语义及取舍见 [ADR 0051](docs/adr/0051-truncate-table.md)。
- 通过已有 redb 主事务和独立序列对象实现原子切换，不新增依赖、存储格式或 ABI；两个持久化文件仍须一起备份，v28 授权数据无法由 v27 读取。

#### Validation / Limitations

- 16 个未修改官方原始文件均失败：`owner.sql` 从 32/5/0/0 变为 34/3/0/0，截表权限文件从 27/9/0/0 变为 29/7/0/0，事务截表文件从 14/24/0/0 变为 19/19/0/0。`truncate_table_2.sql` 有 3 条上游 issue 忽略，其余文件忽略为 0；预备/清理 `mo_ctl` 错误、异常及文件级未执行分别记录，详见[原始回归](docs/mo-regression.md#事务截表阶段复测)。
- 45 步隔离 MO/JDBC 对照无差异、无未执行，只比较首行首列、状态及错误码/SQLSTATE；镜像与固定源码是否同版 Unverified。主事务/序列切换检查点故障注入和进程强杀、真实 v27 数据往返、权限撤销、回滚及重启通过；真实断电、满盘及大表未测。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过；完整 MO 测试集未运行。截表受 16 MiB/10 万行扫描预算限制，单独 `GRANT TRUNCATE`、视图/外键/索引及完整 DDL 尚未实现。

### 2026-11-11 — 表级 ALL 授权子集

#### Added / Changed

- 支持向普通角色按具体表、当前库和全局通配符授撤 `ALL ON TABLE`；表所有者或持该范围转授选项的角色可在范围内转授 ALL 及已支持的单项表数据权限，支持继承和启用的副角色。ALL 与单项权限分开撤销，删除对象清理相关记录；[ADR 0050](docs/adr/0050-table-all.md)记录参考、权限边界和取舍。
- 首次对有效目标授撤将 redb 目录提升至 v28；真实 v27 程序拒绝打开，缺表、非法标记和旧格式意外出现新表均拒读。无新增依赖或 ABI；升级前需一致备份，不支持在线降级。

#### Validation / Limitations

- 九个未改官方原始权限文件仍全部失败；`role.test` 从 121/57/0/0 变为 131/47/0/0，`role3.sql` 从 68/132/0/0 变为 73/127/0/0，`owner.sql` 从 30/7/0/0 变为 32/5/0/0，其余汇总不变。预备/清理的 `mo_ctl` 错误、异常、忽略及文件级未执行分别记录，见[回归记录](docs/mo-regression.md#表级-all-阶段复测)。
- 表级 ALL 86 步隔离 MO/JDBC 对照从 45 处差异降至 0，单项表权限 64 步复测无差异，均无未执行；前者只比较状态及错误码/SQLSTATE，后者比较首行及错误码/SQLSTATE，镜像与固定源码是否同版 Unverified。跨租户、重启、删表重建、损坏目录、批量授撤故障注入和强杀、真实旧程序拒读通过；实际断电、满盘未测。单项表权限的转授选项、TRUNCATE、关联查询权限和完整权限仍缺失。
- 首次 `make check` 因 Clippy 要求明确表达式优先级而失败，已补括号；`make check` 重跑、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 和 `make inventory` 通过。门禁后补充了 v27 数据库 ALL 升级至 v28 仍保留授权的目标测试并通过；除单独执行的 v27 reader 外，默认忽略的历史读取器和 Go 浮点 oracle 未重跑。

### 2026-11-11 — 数据库级 ALL 授权子集

#### Added / Changed

- 支持普通角色按具体库、`*` 和 `*.*` 授予、撤销及条件撤销 `ALL ON DATABASE`，并支持继承、副角色与范围内有限转授。覆盖已实现的建表、删表和查看表；不授予连接、删库或其他角色持有的表数据权限。参考与作用域取舍见 [ADR 0049](docs/adr/0049-database-all.md)。
- 首次对有效目标授撤将 redb 目录提升至 v27；真实 v26 程序拒绝打开，旧格式的新权限位及孤立选项拒读。无新增依赖或 ABI；升级前需一致备份，不支持在线降级。

#### Validation / Limitations

- 九个未改 MO 原始权限文件仍全部失败；`role.test` 从 115/63/0/0 变为 121/57/0/0，`role3.sql` 从 65/135/0/0 变为 68/132/0/0，其余汇总不变。预备/清理的 `mo_ctl` 错误、异常、忽略及文件级未执行分别记录，详见[回归记录](docs/mo-regression.md#数据库级-all-阶段复测)。
- 库级 ALL 62 步和账号级 ALL 69 步隔离 MO/JDBC 对照均无差异、无未执行；仅比较状态及错误码/SQLSTATE，镜像与固定源码是否同版 Unverified。跨租户、重启、删库并同名重建、损坏目录、批量授撤故障注入和强杀、真实旧程序拒读通过；真实断电、满盘未测。表级 ALL、视图、其他权限转授及完整库权限仍未完成。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 和 `make inventory` 通过；补充的删库重建断言在独立目标测试中通过。除单独执行的 v26 reader 外，默认忽略的历史读取器和 Go 浮点 oracle 未重跑。

### 2026-11-11 — 账号级 ALL 授权子集

#### Added / Changed

- 支持普通角色的 `GRANT/REVOKE [IF EXISTS] ALL ON ACCOUNT *`，并检查账号管理、角色成员、建库/删库和目录访问；支持继承、副角色和账号 ALL 的有限转授。账号级 ALL 不自动授予库表权限，单项权限和 ALL 可独立撤销，具体范围和参考见 [ADR 0048](docs/adr/0048-account-all.md)。
- 首次对有效目标授撤将 redb 目录提升至 v26；真实 v25 程序拒绝打开，旧格式的新权限位及孤立选项拒读。无新增依赖或 ABI；升级前需一致备份，不支持在线降级。

#### Validation / Limitations

- 九个未改 MO 原始权限文件仍全部失败；`role.test` 从 113/65/0/0 变为 115/63/0/0，`role3.sql` 从 64/136/0/0 变为 65/135/0/0，其余汇总不变。预备/清理的 `mo_ctl` 错误、异常、忽略及文件级未执行分别记录，详见[回归记录](docs/mo-regression.md#账号级-all-阶段复测)。
- 隔离 MO/JDBC 的账号 ALL 69 步和角色管理 57 步对照均无差异、无未执行；仅比较执行状态或首行及错误码/状态，镜像与固定源码是否同版 Unverified。跨租户、重启、损坏目录、批量授撤故障注入和强杀、真实旧程序拒读通过；真实断电、满盘未测。数据库级 ALL、public 自定义授权、其他权限的转授选项和完整权限语义仍未完成。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 和 `make inventory` 通过；补充的去除转授权断言在独立目标测试中通过。
- 初次 `make check` 因旧测试仍预期账号 ALL 不受支持而失败，改为检查仍未实现的数据库 ALL 后重跑。除单独执行的 v25 reader 外，默认忽略的历史读取器和 Go 浮点 oracle 未重跑。

### 2026-11-11 — MANAGE GRANTS 角色管理子集

#### Added / Changed

- 支持账号级 `MANAGE GRANTS` 的普通角色授撤、条件撤权和转授选项，实际角色成员授撤在同一写事务中校验主角色、启用的副角色和继承。该权限不能绕过对其他具体权限的授撤检查；继承链转授要求各边带选项。[ADR 0047](docs/adr/0047-manage-grants.md)记录 MO 源码、竞品和隔离实验取舍。
- 首次授撤该权限升级目录至 v25；旧格式中的新位及没有权限的转授选项拒读，真实 v24 程序拒绝打开 v25。无新增依赖或 ABI，升级前需要一致备份，不支持在线降级。

#### Validation / Limitations

- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 和 `make inventory` 通过；跨租户、重启、坏目录、授撤前后故障注入和进程强杀、真实旧程序拒读通过。真实断电、满盘未测；除真实 v24 拒读外，默认忽略的其他旧读取器及 Go 浮点 oracle 本阶段未单独运行。
- 九个未改官方原始文件全部仍失败；`role3.sql` 从 62/138/0/0 变为 64/136/0/0，其余八个汇总不变。预备/清理 `mo_ctl` 错误与异常、忽略和文件级未执行分别记录，详见[回归记录](docs/mo-regression.md#角色管理权限阶段复测)。隔离 MO/JDBC 扩展 57 步无未执行，7 步不同与尚未实现的账号级 `ALL` 有关；只比较首行及错误码/状态，镜像与固定源码是否同版 Unverified。
- 账号级 `ALL`、public 自定义授权、其他账号权限转授和完整角色管理仍缺失。首次编译因权限枚举的类型定义报错，修正后通过；初次测试过滤器未匹配到测试，已改用准确过滤器执行。

### 2026-11-11 — ALTER ROLE 权限与改名子集

#### Added / Changed

- 实现账号级 `ALTER ROLE` 授权、撤权及继承，并在同一个写事务内检查后执行 `ALTER ROLE [IF EXISTS] ... RENAME TO ...`。改名保留角色 ID、已有权限和成员关系，同事务更新默认角色与继承引用；旧会话按 ID 识别改名后的角色，旧名称复用不会继承原会话权限。[ADR 0046](docs/adr/0046-alter-role.md)记录参考和取舍。
- 首次授撤该权限升级目录至 v24；新权限位在旧格式中拒读，真实 v23 程序拒绝打开 v24。无新依赖或 ABI，无在线降级；升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；跨租户、并发读与改名、旧名复用、260 个用户的默认角色更新、重启、改名与批量授撤的事务前后故障和进程强杀通过。旧会话查找新角色会扫描其租户角色目录，未做生产规模性能测试；真实断电、满盘未测。除真实 v23 拒读外，默认忽略的其他旧读取器及 Go 浮点 oracle 本阶段未单独重跑。
- 九个未改官方原始文件全部仍失败，`role.test` 从 111/67/0/0 到 113/65/0/0、`role3.sql` 从 60/140/0/0 到 62/138/0/0，其余七个汇总不变。`mo_ctl` 预备/清理错误单列；详见[回归记录](docs/mo-regression.md#角色改名与授权阶段复测)。隔离 MO/JDBC 扩展 47 步无未执行，旧角色名重连被拒绝的错误码有一处差异；仅比较首行及错误码/状态，镜像与固定源码是否同版 Unverified。
- 角色规则、`ALTER ROLE` 权限转授和完整改名语义尚未实现；现有 MO 容器及其数据未动。首次编译遇到模块可见性错误，修正后目标测试又发现旧格式初始化重复，已修复并重测。

### 2026-11-11 — 权限缓存变量与有限缓存

#### Added / Changed

- 实现 `enable_privilege_cache` 的租户全局值、会话值、新连接继承和真实的单表 SELECT 正向授权缓存；关闭时清空并绕过，任何写事务使缓存代数失效，查询身份仍在同一快照复核。会话缓存键有限长且最多一个，其他语句维持实时鉴权；详见 [ADR 0045](docs/adr/0045-privilege-cache.md)。
- 首次修改全局值将 redb 格式提升至 v23，全局值重启恢复，删除租户同事务清理；真实 v22 程序拒绝打开。无新依赖或 ABI，无在线降级，升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；缓存命中/关闭、角色切换、并发写入、撤权、跨租户、重启、坏记录、提交前后故障与进程强杀、真实 v22 读取器拒读通过。真实断电、满盘、跨进程共享写入和性能收益未验证；其他历史旧读取器和 Go 浮点 oracle 的默认忽略项未重跑。
- 九个未改原始权限文件仍全部失败，每个文件仅增加两条与同一缓存开关相关的匹配；异常、未执行和 `mo_ctl` 预备/清理错误见[回归记录](docs/mo-regression.md#权限缓存阶段复测)。48 步隔离对照零差异，仅比较首行及错误码/状态；镜像与源码版本是否一致 Unverified。事务内全局设置、其他权限缓存及 `clear_privilege_cache` 未实现。
- 首次完整门禁被 Clippy 奇偶判断风格阻止，修正后重跑；一次旧版本归档构建覆盖了共享静态库，错误对照已作废，当前程序强制重建后重新执行原始用例和实验。

### 2026-11-11 — 删除权限与转授子集

#### Added / Changed

- 支持普通角色的账号级 `DROP DATABASE` 和数据库级 `DROP TABLE` 授撤、条件撤权、实际删除及有限转授；检查作用域、当前/继承/已启用副角色，账号级转授通过的继承链每条边须带选项。授权与写入在同一事务内检查，删除库或租户时清理相关记录；具体语义和参考见 [ADR 0044](docs/adr/0044-drop-privileges.md)。
- 首次相关授撤将 redb 格式提升至 v22，v21 读取器实测拒绝打开；无新依赖或 ABI，无在线降级，升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；跨租户、删除并重建、重启、坏记录、批量授撤故障注入/强杀恢复及真实 v21 读取器拒读通过；真实断电和满盘未测。默认忽略的其他历史读取器和 Go 浮点 oracle 未重跑。
- 九个未改原始权限用例仍全部失败；`role5_inherit.sql` 从 65/53/0/0 变为 81/37/0/0，`role.test` 从 101/77 变为 109/69，`role3.sql` 从 54/146 变为 58/142，默认角色文件从 90/37 变为 96/31；其他范围和 `mo_ctl` 预备/清理情况见[回归记录](docs/mo-regression.md#删除权限与转授阶段复测)。初版 55 步对照未发现差异，但原始 `role5` 暴露角色链遗漏；扩展实验出现 2 项差异后修复，最终 68 步零差异，仅比较首行与错误码/状态，镜像与固定源码是否同版 Unverified。

### 2026-11-11 — 普通角色转授子集

#### Added / Changed

- 管理员和具有转授资格的普通用户可向普通角色或用户授予角色并携带 `WITH GRANT OPTION`；当前启用角色到目标角色的每条继承边均须带选项，直接成员须启用且自身带选项。上游撤销不回收已转出的成员，再次不带选项授予会取消选项；普通用户不能仅凭转授权撤销成员。原子检查、角色/用户/租户删除清理及取舍见 [ADR 0043](docs/adr/0043-role-grant-option.md)。
- 首次写入角色转授权将 redb 升至 v21；实际 v20 程序拒绝打开，旧格式里意外出现的选项表也拒绝。无新依赖或 ABI，无在线降级，升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；角色链、副角色、批量操作、跨租户、重启、损坏目录、实际 v20 读取器拒读，以及故障注入和进程强杀恢复通过。真实断电和满盘未测；除单独执行的 v20 reader 外，默认忽略的历史读取器和 Go 浮点 oracle 未重跑。首次完整门禁因新增函数参数触发 Clippy 失败，按同文件既有授权方法修正后重跑。
- 九个未改原始权限用例均失败，`role5_inherit.sql` 从 40/78/0/0 变为 65/53/0/0，其他汇总不变；异常、未执行和 `mo_ctl` 预备/清理错误见[回归记录](docs/mo-regression.md#角色转授阶段复测)。31 步角色转授与 38 步建表/角色转授隔离 MO/JDBC 对照均无差异，只比较首行和错误码；镜像与固定源码是否同版 Unverified。其他权限转授、完整功能、迁移回退和同负载资源验收仍未完成。

### 2026-11-11 — 库级建表权限转授子集

#### Added / Changed

- 普通用户可用已启用角色及其继承角色持有的 `WITH GRANT OPTION`，在相同或更窄的库范围授予 `CREATE TABLE`；上游撤权后既有下游授权保留，同一授权再次不带选项授予会去掉转授权。身份、角色、范围与实际写入在同一事务内检查。角色转授和其他权限转授尚未实现，见 [ADR 0042](docs/adr/0042-create-table-grant-option.md)。
- 首次写入选项将 redb 升级至 v20，之后 v18/v19 操作不会降级；实际 v19 程序拒绝打开。无新依赖或 ABI，无法在线降级，升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；作用范围、继承/副角色、撤权、重启、损坏目录、实际 v19 读取器拒读，以及批量授权的故障注入和进程强杀恢复通过。真实断电、满盘未测，除单独执行的 v19 reader 外，默认忽略的历史读取器及 Go 浮点 oracle 未重跑。
- 九个未改原始权限用例仍全部失败，`role5_inherit.sql` 从 32/86/0/0 变为 40/78/0/0，其余汇总不变；预备/清理错误、异常和未执行分别记录在[原始回归](docs/mo-regression.md#库级建表转授阶段复测)。隔离 MO/JDBC 对照 38 步无未执行，其中 4 项角色转授差异；只比较首行和错误码，镜像与固定源码是否同版 Unverified。完整功能、迁移回退和同负载资源验收均未完成。

### 2026-11-11 — 账号管理授权子集

#### Added / Changed

- 管理员可向普通角色授予或撤销账号级 `CREATE/DROP/ALTER USER`、`CREATE/DROP ROLE`，持权用户在相同写事务中检查当前及继承/副角色权限后执行相应操作；撤权立即影响现有连接，保护内置管理员。禁止授予账号创建、删除和修改权限，并支持经角色校验后的对应撤权。对象类型错误按 MO 返回，详情见 [ADR 0041](docs/adr/0041-account-management-grants.md)。
- 首次相关授撤将 redb 目录升级至 v19，修复其后的表授权可能覆盖更高格式版本；实际 v18 程序拒绝打开 v19。无新依赖或 ABI；无在线降级，升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；41 步隔离 MO/JDBC 对照无差异。跨租户、继承/副角色、撤权、坏目录、旧 reader 拒读及批量授撤故障注入和进程强杀恢复通过；真实断电、满盘未测。除单独执行的 v18 reader 测试外，其他默认忽略的历史读取器和 Go 浮点 oracle 未重跑。
- 九个未改原始权限用例均失败，`role.test` 从 84/94/0/0 变为 101/77/0/0，`role3.sql` 从 38/162/0/0 变为 54/146/0/0，其余汇总不变；错误、异常、未执行和 `mo_ctl` 预备/清理错误见[回归记录](docs/mo-regression.md#账号管理授权阶段复测)。镜像与固定 MO 源码是否同版 Unverified。public 自定义授权、ALTER ROLE、转授、多权限列表和其他通用权限仍缺失；不具备替换条件。

### 2026-11-11 — 条件撤权子集

#### Added / Changed

- `REVOKE IF EXISTS` 支持已实现的表数据、库级建表/展示、账号级连接/展示/建库权限及角色成员：不存在的目标被跳过，存在目标的权限在原有写事务内撤销；缺失对象、管理员目标和缺失来源角色仍拒绝。建库授权/撤权支持一次操作多个普通角色。无新依赖、存储格式或 ABI，见 [ADR 0040](docs/adr/0040-revoke-if-exists.md)。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；多角色建库授撤的写入和提交边界故障注入、进程强杀及恢复通过。真实断电和满盘未测；默认忽略的旧读取器与 Go 浮点 oracle 未单独重跑。
- 未改原始 `role3.sql` 从 8/192/0/0 变为 38/162/0/0（匹配/不一致/忽略/异常），其他七项权限范围汇总不变；八项均失败且命令返回 1，预备/清理错误和未执行情况另列，见[回归记录](docs/mo-regression.md#revoke-if-exists-阶段复测)。
- 隔离 MO/JDBC 对照 43 步无差异、无未执行；查询只比较首行，镜像与固定源码是否同版 Unverified。初次对照发现普通批量建库撤权错误码不一致，修正后复测通过。初次格式检查因未格式化失败、结果汇总因步数断言错误失败，修正后重跑通过。其他通用权限、public 自定义授权、转授和完整错误仍缺失；迁移回退及同负载资源验收未完成，不能替换现有容器。

### 2026-11-11 — 表数据权限子集

#### Added / Changed

- 管理员可将 `SELECT`、`INSERT`、`UPDATE`、`DELETE` 单项或组合，对具体表、当前库/指定库全部表或全库授予/撤销多个普通角色；执行时在事务快照中检查主角色、继承和已启用的副角色。等价范围保留首次授权的级别；删表、库、角色或租户时在同一事务清理相关授权。无新依赖、ABI 或能力位，见 [ADR 0039](docs/adr/0039-table-data-grants.md)。
- 首次表数据授权或撤权将 redb 升至 v18，旧 v17 读取器拒绝打开。无启动身份的独立内核升级时记录未初始化状态，首次网关启动原子登记身份，名称冲突则拒绝。升级前须一致备份，尚无在线降级。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；跨租户隔离、回滚、重启、损坏记录拒绝、批量授撤及删表/库/角色/租户的故障注入与强杀恢复均通过，实际 v17 读取器拒绝 v18。旧读取器测试首次因相对路径失败，改为绝对路径后通过。真实断电、满盘和大目录压力未测；其他默认忽略的历史读取器与 Go 浮点 oracle 未单独重跑。
- 未改原始 `role.test` 从 42/136/0/0 变为 84/94/0/0，默认角色用例从 77/50/0/0 变为 90/37/0/0；`role3.sql` 首次为 8/192/0/0（匹配/不一致/忽略/异常）。八个原始范围均失败并返回 1，预备/清理错误与未执行情况另列，见[回归记录](docs/mo-regression.md#表数据权限阶段复测)。
- 隔离 MO/JDBC 实验 64 步无差异、无未执行；查询只比较首行，镜像与固定源码是否同版 Unverified。public 自定义授权、转授、`REVOKE IF EXISTS`、列/视图及关联查询授权等仍缺失；迁移回退及同负载资源验收未完成，不能替换现有容器。

### 2026-11-11 — 系统启动用户改密

#### Added / Changed

- 系统启动用户支持 `ALTER USER ... IDENTIFIED BY ...`；持久摘要在每次新握手时读取，支持原有无前缀用户名、`sys:用户名` 与显式 `moadmin`，改密后既有会话继续有效。禁止同名系统用户/角色和删除启动用户；旧目录存在身份冲突时拒绝升级。
- 首次服务启动将目录升级至 v17 并登记用户名与初始摘要；之后 `MORS_PASSWORD` 不覆盖持久密码，`--user` 必须与目录匹配。旧读取器不能打开 v17；Go/Rust ABI 从 3.4 升至 4.0 以阻止旧网关绕过持久改密，部署前应备份并配套升级，详见 [ADR 0038](docs/adr/0038-system-bootstrap-credentials.md)。无新依赖。
- 原始回归脚本新增 `--fixture-user root` 选项，使原样写死 `sys:root` 的用例可以用匹配的系统身份运行；默认仍是 `fixture`，原始 case/result 和测试器预期未修改。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；认证真实重连、重启、并发提交后登录、初始化和改密故障注入与进程强杀、损坏记录拒绝、旧 v16 读取器拒绝 v17，以及 ABI 3.4/4.0 双向交叉链接拒绝通过。真实断电、满盘和已进行握手与改密的并发边界未验证；其他默认忽略的历史读取器和 Go 浮点 oracle 未单独重跑。
- 未改原始 `alter_user_password.sql` 相同 root 夹具前后为 11/14/0/45 → 38/32/0/0（匹配/不一致/忽略/异常），仍失败，预备/清理有 14 次 `mo_ctl` 错误。`role6_createuser.sql` 20/3/0/0、`role.test` 42/136/0/0，其他四项权限原用例同样失败，详情和机器记录见[回归记录](docs/mo-regression.md#系统启动用户改密阶段复测)。
- 隔离 MO/JDBC 16 步有两项显式 `public` 登录差异、1 项依赖该登录的操作未执行；查询只比较首行，镜像与固定源码是否同版 Unverified。完整改密选项与授权、初始库握手、角色和目录等仍有缺口；迁移回退及同负载资源验收未完成，不能替换现有 MO。

### 2026-11-11 — CONNECT 与目录展示授权子集

#### Added / Changed

- 支持管理员对多个普通角色原子授撤账号级 `CONNECT`、`SHOW DATABASES` 和库级 `SHOW TABLES`，支持继承与副角色；`public` 主角色或全部副角色具备内建 CONNECT，`SHOW TABLES` 返回 MO 风格列名。角色/库/租户删除清理相关授权。首次上述授撤升级 redb 格式至 v16，旧读取器拒绝；无新依赖或 ABI，参考与限制见 [ADR 0037](docs/adr/0037-connect-and-show-grants.md)。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；实际 v15 二进制拒绝 v16、损坏记录拒绝、重启、跨租户删除、批量 CONNECT 授撤写入及提交边界的错误注入和进程强杀通过。真实断电、满盘、大规模压力未测；默认忽略的其他历史读取器及 Go 浮点 oracle 未单独重跑。首次编译缺少闭包类型标注、启动校验重复打开 format 表和 Clippy 可折叠分支均已修正并复测。
- 未改原始 `role.test` 42/136/0/0、默认角色 77/50/0/0、`owner.sql` 28/9/0/0、`owner1.sql` 18/3/0/0、`role5_inherit.sql` 32/86/0/0、`role6_createuser.sql` 20/3/0/0、`alter_user_password.sql` 11/14/0/45（匹配/不一致/忽略/异常），均失败且命令返回 1；预备/清理错误依次 0/45/11/6/2/3/2。末项异常含系统启动用户改密后的连接阻塞，见[回归记录](docs/mo-regression.md#连接与目录展示授权阶段复测)。
- 隔离 MO/JDBC 65 步无未执行、1 项初始数据库连接差异；查询只比较首行，镜像与固定源码是否同版 Unverified。完整目录、public 自定义授权、转授、多权限列表、系统启动用户改密和其他权限仍缺失；迁移回退及同负载资源验收未完成，不能替换现有 MO。

### 2026-11-11 — 会话副角色子集

#### Added / Changed

- 普通用户支持非事务 `SET SECONDARY ROLE ALL/NONE`：ALL 激活直接成员及其继承权限，并选择主角色；NONE 保留主角色、关闭副角色；成功执行 `SET ROLE` 关闭副角色。对象由当前主角色持有，角色授撤在新的事务快照中生效，会话之间独立。无新依赖、存储格式或 ABI；参考、固定源码与镜像差异及创建次序近似见 [ADR 0036](docs/adr/0036-secondary-roles.md)。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；定向测试覆盖副角色选择、授权撤销、会话隔离、切换关闭副角色及对象所有权。
- 未改原始 `owner.sql` 28/9/0/0、`owner1.sql` 18/3/0/0、`role.test` 30/148/0/0、默认角色 74/53/0/0、`role5_inherit.sql` 29/89/0/0、`role6_createuser.sql` 18/5/0/0、`alter_user_password.sql` 11/14/0/45（匹配/不一致/忽略/异常），均失败且命令返回 1；预备/清理错误依次 11/6/0/45/2/3/2。最后一项异常含系统启动用户改密后的连接阻塞，见[回归记录](docs/mo-regression.md#会话副角色阶段复测)。
- 隔离 MO/JDBC 67 步无未执行、14 项差异；镜像与固定源码的主角色选择行为不一致，同版性 Unverified。默认忽略的旧读取器、Go 浮点 oracle 未单独重跑；管理员/事务/预处理角色切换及通用授权仍有缺口。迁移回退、同负载资源验收未完成，不能替换现有 MO。

### 2026-11-11 — 库级建表授权子集

#### Added / Changed

- 管理员可按具体库或 `*`/`*.*` 将 `CREATE TABLE` 原子授予/撤销多个普通角色；当前角色及继承角色在执行快照检查，表所有者可在撤权后操作自有表，删库/角色/账号同事务清理授权。首次授撤将 redb 格式提升至 v15，旧读取器拒绝；无新依赖或 ABI。参考与边界见 [ADR 0035](docs/adr/0035-database-create-table-grants.md)。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory`、实际 v14 二进制拒绝 v15、目录损坏拒绝、跨租户删除、回滚和重启验证通过。批量授撤、角色及库删除在写入/提交边界分别注入失败和强杀，重启后验证授权与对象一致；真实断电、磁盘满和大规模压力未测。最初误用显式 `BEGIN` 测 DDL 回滚（当前路径明确拒绝），改用已支持的 `autocommit=0` 后通过；旧读取器首次运行将环境赋值误传给 `rtk`，改用 `env` 后通过。
- 未改原始 `owner.sql` 26/11/0/0、`owner1.sql` 16/5/0/0、`role.test` 30/148/0/0、默认角色 74/53/0/0、`role5_inherit.sql` 24/94/0/0、`role6_createuser.sql` 18/5/0/0、`alter_user_password.sql` 11/14/0/45（匹配/不一致/忽略/异常），均失败且命令返回 1；预备/清理错误依次为 11/6/0/45/2/3/2，见[回归记录](docs/mo-regression.md#库级建表授权阶段复测)。末项异常包含系统启动用户改密后的连接阻塞。
- 隔离 MO/JDBC 最终 58 步无差异、无未执行，交叉通配授撤曾有两处差异后已修正；镜像与固定源码是否同版 Unverified。public 授权、其他通用权限、副角色及系统启动用户改密仍缺失；迁移回退与同负载资源对比未完成，不能替换现有 MO。

### 2026-11-11 — 会话主角色切换子集

#### Added / Changed

- 普通用户可在非事务会话执行 `SET ROLE <直接授予角色或 public>`；失败保持原角色，角色已被撤销时仍可切回其他有效角色，每条后续语句继续按快照核验身份和授权。会话之间独立；无新增依赖、存储格式或 ABI，参考与取舍见 [ADR 0034](docs/adr/0034-set-role.md)。

#### Validation / Limitations

- `make check`、`make inventory`、权限撤销后切换、未授权/仅继承角色、会话隔离及已删除用户的定向测试通过；初次编译缺失 redb trait 引用，补充后通过。真实 JDBC 对照 31 步无未执行，4 处副角色相关差异；镜像与固定源码是否同版 Unverified。
- 未改 `owner.sql` 21/16/0/0、`owner1.sql` 12/9/0/0、`role.test` 23/155/0/0、默认角色 73/54/0/0、`role5_inherit.sql` 24/94/0/0（匹配/不一致/忽略/异常），均失败并返回 1，预备/清理错误依次 11/6/0/45/2；`role5` 本阶段首次运行，见[回归记录](docs/mo-regression.md#会话主角色切换阶段复测)。
- 管理员及事务中切换、预处理、`SET SECONDARY ROLE ALL/NONE` 和通用授权未实现；迁移回退与同负载资源对比未验收，不能替换现有 MO。


### 2026-11-11 — 角色继承子集

#### Added / Changed

- 多个角色可原子授予/撤销多个用户和角色，支持多级继承、环拒绝及删除时清理；继承权限参与现有建库、表读写、建表/删表判断，撤权在后续新快照中生效。切库与删库按已测 MO 行为仍检查当前角色；仅继承不能显式登录。首次角色对角色授撤提升存储格式到 v14，旧读取器拒绝；无新增依赖或 ABI，取舍见 [ADR 0033](docs/adr/0033-role-inheritance.md)。

#### Validation / Limitations

- `make check`、`make inventory`、实际 v13 二进制拒绝 v14、损坏/孤儿/环目录拒绝、跨租户账号删除和图边预算测试通过。角色图授撤、角色删除的写入/提交三个边界注入错误及强杀，账号删除多边界注入与强杀，重启后验证图和用户成员一致；真实断电、磁盘满、大规模并发未测。旧读取器首次测试相对路径错误，改用绝对路径后通过。
- 未改原始 `role.test` 从 18/160/0/0 变为 23/155/0/0；`role6_createuser.sql` 18/5/0/0、默认角色 73/54/0/0、`owner.sql` 19/18/0/0、`owner1.sql` 10/11/0/0（匹配/不一致/忽略/异常），全部失败且命令返回 1；预备/清理错误依次 0/3/45/11/6，见[回归记录](docs/mo-regression.md#角色继承阶段复测)。
- 隔离 MO/JDBC 53 步无差异、无未执行，镜像与固定源码是否同版 Unverified；每租户角色边上限 4096，角色切换、通用授权、内建角色、完整对象权限等仍缺失；迁移回退及同负载资源验收未完成，不能替换现有 MO。


### 2026-11-11 — 批量用户角色授撤子集

#### Added / Changed

- 支持一条 GRANT/REVOKE 将多个角色原子授予或撤销多个用户，目标和来源均预先验证；重复成员幂等，取消或出错整体回滚。复用 v13 redb 事务，无新增依赖、ABI 或存储格式；单语句笛卡尔积上限 4096。源码参考及取舍见 [ADR 0032](docs/adr/0032-batch-role-membership.md)。

#### Validation / Limitations

- `make check`、`make inventory` 通过；授权/撤权三个写入和提交边界分别注入错误、强杀进程并验证重启后的整批一致性；真实断电、磁盘满和大目录未测。默认忽略的旧读取器与 Go 浮点 oracle 本阶段未单独重跑。
- 未改原始 `role.test` 从 17/161/0/0 变为 18/160/0/0；`role6_createuser.sql` 18/5/0/0、默认角色 73/54/0/0、`owner.sql` 19/18/0/0、`owner1.sql` 10/11/0/0（匹配/不一致/忽略/异常）。五条命令均返回 1、整体失败；预备/清理错误依次 0/3/45/11/6，详见[回归记录](docs/mo-regression.md#批量用户角色授撤阶段复测)。
- 隔离 MO/JDBC 39 步中继承仍有 8 项差异，镜像与固定源码是否同版 Unverified。角色继承、切换和通用授权仍未完成；迁移回退及同负载资源验收未完成，不能替换现有 MO。


### 2026-11-11 — 用户改密子集

#### Added / Changed

- 支持管理员对租户初始管理员及系统/非系统普通用户执行单用户 `ALTER USER [IF EXISTS] ... IDENTIFIED BY ...`；重连校验新摘要，已建立的连接继续有效。更新凭据和租户校验在现有 redb 写事务内完成，不新增依赖、ABI 或存储格式。固定 MO 与 MySQL/PostgreSQL 参考、实验及取舍见 [ADR 0031](docs/adr/0031-alter-user-password.md)。

#### Validation / Limitations

- `make check`、`make inventory`、真实客户端 race、重启恢复，以及两类凭据各 3 个写入/提交边界的故障注入与进程强杀通过；真实断电、满盘和改密与握手并发未测。默认忽略的旧读取器和 Go 浮点 oracle 未单独重跑。
- 未改 MO 原始 `role6_createuser.sql` 从 14/4/0/5 变为 18/5/0/0；`alter_user_password.sql` 本轮基线 7/18/0/45，复测 11/14/0/45（匹配/不一致/忽略/异常）；两条命令均返回 1、整体失败，`mo_ctl` 预备/清理错误分别为 3/2。系统启动用户改密仍未支持，后续 45 条异常包含连接阻塞，详见[回归记录](docs/mo-regression.md#用户改密子集阶段复测)。
- 隔离 MO/JDBC 34 步中 1 个锁定错误码不同，参考镜像与固定源码是否同版 Unverified。改密授权、系统启动用户、密码策略/锁定、完整错误及预处理仍未完成；角色继承/切换与通用授权仍缺失。迁移回退及同负载 CPU/内存验收未完成，不能替换现有 MO。

### 2026-11-11 — 批量用户 DDL 子集

#### Added / Changed

- 支持单条 `CREATE USER [IF NOT EXISTS]` 创建多个带密码用户和语句级默认角色，以及批量 `DROP USER [IF EXISTS]`。角色检查、用户/ID 写入、必要的 v13 升级和成员清理复用现有事务，任一条目失败整批回滚；未新增依赖、ABI、能力位或格式。MO、MySQL 参考与取舍见 [ADR 0030](docs/adr/0030-batch-user-ddl.md)。

#### Validation / Limitations

- `make check`、`make inventory` 通过；首轮 `make check` 因 Clippy 重复分支告警失败，消除告警后重新通过。批量创建及删除第一条、提交前后共 6 个边界分别注入错误和强杀，重启验证用户与成员关系。默认忽略的旧读取器和 Go 浮点 oracle 本阶段未单独重跑；断电、满盘和大目录未验证。
- 未改原始 `role.test` 17/161/0/0、`role6_createuser.sql` 14/4/0/5、大小写敏感用户 3/14/0/0、默认角色 73/54/0/0、`owner.sql` 19/18/0/0、`owner1.sql` 10/11/0/0（匹配/不一致/忽略/异常），均失败并返回 1；预备/清理错误依次 0/1/0/45/11/6。`role6` 的 5 个异常是改密未实现后的连接阻塞；其他范围与全套未重跑，见[回归记录](docs/mo-regression.md#批量用户-ddl-阶段复测)。
- 隔离 MO/JDBC 22 步状态与错误码匹配，镜像与固定源码是否同版 Unverified；内建角色同名、完整用户选项、改密、角色继承/切换和通用授权仍不兼容或未验证。迁移回退与同负载 CPU/内存验收未完成，不能替换现有 MO。

### 2026-11-11 — public 与直接角色成员子集

#### Added / Changed

- 支持无显式默认角色的普通用户，以及普通用户选择 `public`；管理员可对一个用户原子授予/撤销一个或多个直接角色。查询和写入重查用户、角色及成员关系，撤权立即生效，同名重建不继承旧授权。基于现有 redb 事务和固定 MO 语义实现，未新增依赖、ABI 或能力位；首次需要写入此类数据时升级到 v13，旧读取器拒绝，详见 [ADR 0029](docs/adr/0029-public-and-role-membership.md)。
- 网关启动参数 `--max-connections` 默认 32、范围 1–64；原硬编码 8 会阻断官方多会话用例。64 受全进程原生会话上限约束，超限仍直接断连，尚无 MySQL 1040 或 SQL 动态配置。

#### Validation / Limitations

- `make check`、`make inventory`、Go 真实客户端与 race 测试、v12 读取器拒绝 v13、public/成员写入及删除故障注入和提交前后进程强杀通过。初轮故障测试发现系统租户授权清理范围错误，修复后复测通过；真实断电、满盘和生产并发未验证。默认忽略的其他旧读取器及 Go 浮点 oracle 本阶段未单独重跑。
- 未改原始 `role.test` 14/164/0/0、默认角色 73/54/0/0、`owner.sql` 19/18/0/0、`owner1.sql` 10/11/0/0（匹配/不一致/忽略/异常），全部失败且命令返回 1；预备/清理错误依次 0/45/11/6。三个文件原先的连接异常已解除，继续执行暴露更多不一致；见[回归记录](docs/mo-regression.md#public-与直接角色成员阶段复测)。
- 隔离 MO/JDBC 41 步中有 1 个实际差异、2 步未执行：默认角色撤销后，MO 省略角色名可登录，本实现会在客户端初始化时报权限错误；镜像与固定源码是否同版 Unverified。批量用户 DDL、角色继承/切换、完整 public 和通用授权仍缺失；迁移回退与同负载 CPU/内存验收未完成，不能替换现有 MO。

### 2026-11-11 — 批量角色 DDL 子集

#### Added / Changed

- 支持 `CREATE ROLE [IF NOT EXISTS] a,b` 与 `DROP ROLE [IF EXISTS] a,b`；单个语句的角色、所有权清理及退役 ID 同事务提交，重复、缺失和保留角色等错误回滚整批。新建角色检查已有用户/初始管理员同名，新建用户检查已有角色同名；系统启动管理员名称尚不在内核目录中，不能检查该冲突。无新依赖、ABI、能力位或存储格式；系统角色的 `IF NOT EXISTS` 即使全部跳过也会初始化 v12，详见 [ADR 0028](docs/adr/0028-batch-role-ddl.md)。

#### Validation / Limitations

- `make check`、`make inventory`、真实客户端及隔离 MO/JDBC 28 步对照通过所测结果；含批量创建逐条写入/提交前后进程强杀、3 个注入失败点，批量删除及所有权回滚提交前后故障和强杀。默认忽略的旧读取器与 Go 浮点 oracle 本阶段未重跑；参考镜像是否与固定源码同版 Unverified，真实断电/满盘未测。
- 未改原始 `role.test` 14/164/0/0、默认角色 70/53/0/4、`owner.sql` 16/6/0/15、`owner1.sql` 6/4/0/11（匹配/不一致/忽略/异常），均失败并返回 1；预备/清理错误依次 0/43/6/3，连接阻塞不拆成独立缺陷。详见[回归记录](docs/mo-regression.md#批量角色-ddl-阶段复测)。
- 多用户批量 DDL、public 用户、角色成员关系与切换、通用授权和完整用户管理仍缺失；多角色删除逐角色扫描所有权，大目录性能未测。迁移/回退及同负载 CPU/RSS 验收未完成，不能替换现有 MO。

### 2026-11-11 — 系统默认角色与用户/角色删除子集

#### Added / Changed

- 系统租户可创建有限角色和显式默认角色用户，用户经过真实密码挑战登录并使用已授权的自有库表；非系统账号同样支持单个 `DROP USER/ROLE [IF EXISTS]`。受限系统用户不能沿租户 ID 0 冒充启动管理员；删除角色、所有权清理和退役 ID 在一个 redb 事务内完成，同名重建不复活旧用户、权限或会话。删除用户后的旧会话也失效，这与实测 MO 不同。无新增生产依赖或能力位；ABI 3.4 支持受限系统用户，首次系统角色或实际删除角色升级存储为 v12，旧读取器拒绝。参考及取舍见 [ADR 0027](docs/adr/0027-system-roles-lifecycle.md)。

#### Validation / Limitations

- `make check`（含 Rust、Go race、clippy、vet）、`make inventory`、真实 Go/MySQL 客户端、系统与非系统角色创建提交前后强杀及用户/角色删除 12 组故障注入/强杀通过；单独验证实际 v11 读取器拒绝 v12。默认忽略的更早旧读取器和 Go 浮点 oracle 未在本阶段单独重跑，ABI 3.3/3.4 交叉链接、Linux、断电和满盘未验证。
- 原始默认角色用例从 0/5/0/122 变为 69/54/0/4；`role.test` 9/169/0/0、`owner.sql` 16/6/0/15、`owner1.sql` 6/4/0/11、配置用例 14/12/0/27（匹配/不一致/上游忽略/异常），全部失败且命令返回 1；预备/清理错误依次 43/0/6/3/4。连接阻塞不拆成独立 SQL 缺陷，原始 case/result 未更改，见[回归记录](docs/mo-regression.md#系统角色与删除生命周期阶段复测)。
- 隔离参考 MO/JDBC 29 步仍有 5 处差异，包括旧会话和认证错误码；参考镜像是否与固定源码同版 Unverified。`public`、批量 DDL、角色继承、通用授权、CONNECT 和系统目录等未完成；角色删除扫描所有所有权记录，大目录延迟未测。数据迁移/回退与同负载 CPU/RSS 仍未验收，现有 MO 不可替换。

### 2026-11-11 — 库与表所有权子集

#### Added / Changed

- 非系统租户普通用户可切换自建库、建表、写入和读取；同角色共享对象权限。库与表分别授权，撤销建库不影响已有对象；表/库删除、账号删除与权限清理使用同一事务。准备和执行时重新按实际快照验证权限。首次建立所有权提升存储格式到 v11，旧读取器拒绝；v10 既有对象因没有可信 owner 仍只能由管理员访问。无新增生产依赖、ABI 或能力位。设计、参考项目和刻意保留的对外差异见 [ADR 0026](docs/adr/0026-object-ownership.md)。

#### Validation / Limitations

- `make check` 和 `make inventory`；独立执行 v10 读取器拒绝 v11 测试；所有权创建包含 16 组故障注入/提交前后进程强杀、重启及损坏引用检查。默认忽略的其他旧格式读取器及 Go 浮点 oracle 未单独重跑；未验证磁盘满、断电和生产故障。
- 原始 `owner.sql` 从 12/10/0/15 改为 16/6/0/15，`owner1.sql` 仍为 6/4/0/11（匹配/不一致/忽略/异常）；两个命令均返回 1，分别有 6/3 个 `mo_ctl` 准备/清理错误，异常含未执行的连接阻塞。未改变原始测试或预期，详见[回归记录](docs/mo-regression.md#对象所有权子集阶段复测)。
- 隔离 MO 4.2.8 的 34 步 JDBC 对照剩余 3 个差异；镜像与固定源码是否同版 Unverified。`TRUNCATE`、系统角色、public、多角色、通用 GRANT 和用户/角色生命周期仍缺失；完整功能、迁移/回退和同负载资源对比未完成，不可替换现有 MO。

### 2026-11-11 — 普通用户默认角色与建库授权子集

#### Added / Changed

- 非系统账号初始管理员可以创建有限角色及默认角色普通用户，授予/撤销该角色建库权限；普通用户通过真实 MySQL 密码挑战进入受限会话，建库写事务重新验证用户、角色及权限，撤权后已准备语句也不得继续建库。其他表访问与管理操作保守拒绝，未实现库所有权。未新增生产依赖或能力位；ABI 升至 3.3，首次角色操作原子升级存储至 v10，旧读取器不能读取。参考和取舍见 [ADR 0025](docs/adr/0025-default-role-login.md)。

#### Validation / Limitations

- `make check` 通过（含 Rust、Go race、clippy、vet）；真实 Go/MySQL 客户端验证登录、拒绝和撤权；用户/角色写入提交前后进程强杀、损坏元数据拒绝、真实 v9 读取器拒绝 v10 已测。`make check` 默认忽略 v7/v8/v9/v10 旧读取器和 Go 浮点 oracle；本阶段单独运行 v9→v10，未单独重跑其余忽略项。ABI 3.2/3.3 交叉链接、Linux、安全审计、磁盘满及断电未验证。
- 六个 MO 原始范围均失败且回归命令返回 1：配置 12/14/0/27、所有权 12/10/0/15、默认角色 0/5/0/122、角色 9/169/0/0、账号访问 71/79/0/0、PREPARE 323/185/0/0（匹配/不一致/上游忽略/异常）；工具预备/清理错误依次为 4/6/0/0/4/5。配置与所有权各从 1 次匹配增加到 12 次，默认角色文件仍有连接阻塞；文件级未执行为零不代表异常语句均已执行。全套未跑，见[原始回归](docs/mo-regression.md#默认角色连接子集阶段复测)。
- 隔离 MO 4.2.8 和 SQLite 的实验记录了动态撤权行为及未执行分支；参考镜像与固定源码是否同版 Unverified，见[实验记录](experiments/results/2026-11-11-default-role-macos-arm64.json)。系统租户用户、`public`、多角色、对象所有权、表权限、用户删除/改密和初始库连接尚未支持；ANN、完整功能、迁移/回退以及相同数据/持久性/负载 CPU/RSS 验收未完成。没有修改现有 MO 容器或数据，当前不能替换。

### 2026-11-11 — 标量与行值 IN 列表子集

#### Added / Changed

- SQL 表达式支持有限的标量及行值 `IN/NOT IN`，按三值逻辑处理 NULL；查询、过滤、UPDATE/DELETE 和预处理复用相同校验及求值，空表和短路前先检查列表类型与行长度。复用现有解析器、单值比较及 FLOAT 比较规则；无新生产依赖、ABI、能力位或磁盘格式。设计和参考见 [ADR 0024](docs/adr/0024-in-list.md)。

#### Validation / Limitations

- `make inventory`、`make check`（含 Rust、Go race、clippy、vet）通过；默认忽略的 v7/v8/v9 旧读取器及 Go 浮点 oracle 本阶段未单独运行，租户夹具由 Go 集成测试运行。隔离 MO 4.2.8、mors 与 SQLite 的 24 条表达式实验可复现；mors 有 4 条混合类型结果/错误码不同，镜像与固定源码是否同版未确认，见[实验记录](experiments/results/2026-11-11-in-list-macos-arm64.json)。
- 四个 MO 原始范围的回归命令均返回 1：行值 22/145/0/0、IN 优化器 15/25/0/0、运算符 22/98/0/0、PREPARE 320/188/0/0（匹配/不一致/上游忽略/异常），预备/清理错误依次为 0/0/0/5。行值原始文件的 10 条 IN 查询全部匹配；成功 SQL 多重集新增 10/6/0/0、丢失 0/0/0/0 次。优化器用例的数据准备仍因 `INSERT ... SELECT`/`generate_series` 失败，不能将空表匹配当作能力通过；其余范围与全套未重跑，详见[回归记录](docs/mo-regression.md#in-列表阶段复测)。
- 混合数字/字符串的转换及错误码、其他类型与 collation、子查询、索引和大列表性能未完成。普通用户/角色和授权仍阻塞官方连接，向量 ANN、迁移/回退及相同持久性负载的 CPU/内存对照也未完成；现有 MO 容器和数据未改动，当前不能替换。

### 2026-11-11 — 参数化账号创建子集

#### Added / Changed

- 系统启动身份可通过 SQL 和二进制预处理，在有限 `CREATE ACCOUNT` 的账号名、初始管理员和密码位置绑定字符串；参数只按值处理，准备阶段不创建账号，执行沿用现有隔离目录、权限检查及事务。普通租户、无效参数、空密码和注入式账号名被拒绝。未新增依赖、ABI、功能位或磁盘格式；依据和取舍见 [ADR 0023](docs/adr/0023-account-prepared-creation.md)。

#### Validation / Limitations

- `make inventory`、`make check` 及真实 Go 客户端 race 测试通过；隔离的 MO 4.2.8 与 mors JDBC 差分在所测参数化创建、真实登录和拒绝路径上观察一致。镜像与固定源码是否同版未确认，见[实验记录](experiments/results/2026-11-11-account-prepare-macos-arm64.json)。`make check` 默认忽略 v7/v8/v9 旧读取器和 Go 浮点 oracle，本阶段未单独重跑；租户夹具由 Go 集成测试运行。
- 四条 MO 原始范围命令均返回 1：账号访问 71/79/0/0、PREPARE 320/188/0/0、查询类型 PREPARE 16/0/0/0、账号大小写 7/2/0/0（通过/不一致/上游忽略/异常），预备/清理错误依次为 4/5/2/0。账号访问此前为 44/78/0/28，成功 SQL 多重集新增 27 次、丢失 0 次；新增执行也暴露更多不一致。查询类型 PREPARE 虽 SQL 均匹配，因 `mo_ctl` 预备/清理失败仍阻塞。原始输入和预期未改，其他范围、向量及全套未重跑，详见[回归记录](docs/mo-regression.md#参数化账号创建阶段复测)。
- 参数化删除、账号全部选项和其他类型的完整转换与错误契约未实现；普通用户、角色/权限、向量索引和复杂查询仍有缺口。Linux、安全审计、MO 数据迁移/回退及同数据/持久性/负载 CPU 与内存比较未验证，现有 MO 容器和数据未改动，不能替换。

### 2026-11-11 — 初始管理员显式角色登录

#### Added / Changed

- 已创建账号的初始管理员可使用 `account:admin:accountadmin` 和 `account#admin#accountadmin` 登录，仍按账号目录校验身份与密码并绑定租户；错误身份、未知角色、额外身份段和其他角色均拒绝。不能用管理员权限冒充 `public` 等低权限角色。没有新增生产依赖、ABI、格式或能力位；来源与取舍见 [ADR 0022](docs/adr/0022-explicit-account-admin-role.md)。

#### Validation / Limitations

- `make inventory`、`make check`、真实客户端 race 测试和隔离 MO/JDBC 差分通过所测的显式管理员路径；默认忽略的 v7/v8/v9 旧读取器和 Go 浮点 oracle 未在本阶段单独运行，租户夹具由 Go 集成测试运行。隔离参考镜像上的 `public` 可登录但无建库权限，当前实现拒绝；大写账号名在该镜像和当前实现也有差异。镜像与固定源码是否同版未确认，见[实验记录](experiments/results/2026-11-11-admin-role-macos-arm64.json)。
- 七条 MO 原始范围命令均返回 1：系统目录 2/14/0/0、外键列 3/96/4/0、账号访问 44/78/0/28、查询类型 PREPARE 16/0/0/0、数据库配置 1/6/0/46、PREPARE 320/188/0/0、账号大小写 7/2/0/0（通过/不一致/上游忽略/异常）；预备/清理错误依次为 2/2/2/2/1/5/0。查询类型 PREPARE 虽 16 条均匹配且测试器返回 0，因 `mo_ctl` 预备/清理失败仍标记阻塞；其余均失败。账号访问等剩余异常包含连接阻塞，不算独立 SQL 缺陷。全套及其他范围未重跑，详见[原始回归](docs/mo-regression.md#显式账号管理员角色阶段复测)。
- 普通用户、通用角色/授权、`public`、账号完整生命周期、主动断连、TLS、向量索引和复杂查询仍未完成。Linux、安全审计、MO 数据迁移/回退以及同数据/持久性/负载 CPU 与内存比较未验证；未修改现有 MO 容器和数据，不能替换。

### 2026-11-11 — 账号删除与旧会话失效子集

#### Added / Changed

- 系统启动身份支持有限 `DROP ACCOUNT [IF EXISTS]`；以现有 redb 范围删除在一个事务内清理账号、初始管理员、租户、数据库、表目录和行键，其他租户保持隔离。后续租户 SQL 和事务检查身份，删后重建使用新 ID；写事务竞争返回 1205，删除不会主动关闭空闲连接，协议 PING 不检查身份。设计和 MO/redb 源码、已知差异见 [ADR 0021](docs/adr/0021-account-deletion.md)。
- 首次实际删除账号将主库升级至 v9，允许最后一个账号和租户被删后正常重启；v7/v8 旧读取器拒绝 v9，不支持降级。空账号 `IF EXISTS` 不升级。ABI/功能位不变，无新依赖；删除后的自增 sidecar 计数器沿用现有策略不回收，不提供磁盘安全擦除或在线备份。

#### Validation / Limitations

- `make inventory`、`make check` 和真实客户端 race 测试通过；覆盖实际租户键清理、旧会话及重建隔离、其他租户、写者竞争、三个提交前注入失败和四个强杀点。使用上一阶段 v8 二进制实际验证拒绝 v9，当前读取器能打开。默认忽略的 v7/v8 旧读取器和 Go 浮点 oracle 未单独重跑，租户夹具由 Go 集成测试运行。
- 初版 `retain_in` 谓词写反导致目录键残留，物理键检查失败后已修正并重跑官方回归；初版结果不作为最终验收。隔离 redb 实验前两次编译分别缺读取 trait；旧读取器测试首次使用相对路径找不到二进制，改绝对路径后通过。
- 七组 MO 原始范围命令均返回 1：大小写敏感账号 7/2/0/0、大小写不敏感账号 7/2/0/0、配置 1/6/0/46、改密 2/23/0/45、PREPARE 320/188/0/0、密码 0/10/0/140、自动提交 203/79/0/0（通过/不一致/上游忽略/异常），预备/清理错误依次 0/0/1/2/5/0/0。原始账号用例剩余的两项是权限缓存变量，连接阻塞仍包含在后续异常中。其他范围、向量及全套未跑，见[回归记录](docs/mo-regression.md#账号删除子集阶段复测)。
- 普通用户、角色/授权、账号修改/状态、主动断连和完整并发仍未对齐；删除范围较大时内存和延迟未测。Linux、断电/满盘、数据迁移/回退和同负载 CPU/RSS 对照未验证，现有 MO 容器和数据未改动，不能替换。

### 2026-11-11 — 账号创建与初始管理员登录子集

#### Added / Changed

- 系统启动身份可执行有限 `CREATE ACCOUNT [IF NOT EXISTS]`，Rust 在已有 redb 事务中原子创建账号、初始管理员摘要及租户空间；Go 验证真实 MySQL 密码挑战成功后打开对应租户会话。支持 `account:admin` / `account#admin`，`IF NOT EXISTS` 保留原凭证；未知选项、注释、事务及预处理形式明确拒绝。真实驱动验证跨账号数据隔离和重启。启动用户名现不能包含 `:` 或 `#`，以避免和租户身份冲突。完整范围与来源见 [ADR 0020](docs/adr/0020-account-login-slice.md)。
- 新增 RustCrypto `sha1` 0.10.6（MIT OR Apache-2.0）及其锁定的间接依赖，复用协议要求的双 SHA-1；该传统摘要不能防止离线口令猜解。ABI 从 3.1 升至 3.2，增加受信任进程内管理员摘要查询和 minor 门禁，能力位不变；敏感摘要经有所有权的短生命周期响应复制/释放，不保证内存擦除。SQL 首次创建账号会升级到既有 v8 格式，旧读取器无法打开或降级。

#### Validation / Limitations

- `make inventory`、`make check`、Rust 账号目录测试和真实驱动 Go race 测试通过。3.1 Go/3.2 Rust 与 3.2 Go/3.1 Rust 交叉链接的系统 `SELECT 1` 通过，旧 Rust 对新查询被 minor 门禁拒绝；交叉链接实验首次生成的 Go 探针因换行转义错误编译失败，修正后通过。`make check` 默认忽略的 v7/v8 旧读取器和 Go 浮点 oracle 本阶段未单独重跑，租户夹具由 Go 集成测试运行。
- 六组 MO 原始范围命令均返回 1：账号 3/6/0/0、配置 1/6/0/46、改密 1/24/0/45、PREPARE 317/191/0/0、密码 0/10/0/140、自动提交 203/79/0/0（通过/不一致/上游忽略/异常），预备/清理错误依次 1/2/3/6/1/1。PREPARE 前一阶段为 232/151/0/125，本阶段按文件及完整 SQL 的成功多重集新增 85 次、未丢失，连接解除后暴露了更多不一致。连接/租户阻塞包含在后续异常中，不逐条计为独立 SQL 缺陷；其他范围、向量及全套未跑。原始用例和预期未修改，见[回归记录](docs/mo-regression.md#账号创建与初始管理员登录阶段复测)。
- 尚无普通用户、角色/权限、账号状态/删除/改密及撤权；无 TLS，摘要不构成现代安全密码存储。Linux、磁盘满/断电、完整安全审计、MO 数据迁移/回退及同数据/持久性/负载 CPU 和内存对照未验证。现有 MO 容器和数据未改动，当前不能替换。

### 2026-11-11 — 原生密码摘要协议基础

#### Added / Changed

- 本地网关对原有单身份使用固定长度的 `mysql_native_password` 摘要验证；初始握手和认证插件切换使用 `crypto/rand` 生成挑战，畸形响应长度会被拒绝。仍沿用 go-mysql v1.16.0 的命令实现及既有资源限制；为支持验证此前无法从接口取得的认证挑战，在仓库内维护其 server 源码局部分支和 MIT 许可证，没有新增模块依赖。上游安全更新同步的维护负担及选型实验见 [ADR 0019](docs/adr/0019-native-hash-protocol.md)。
- 环境变量和 Go 进程内字符串仍可能包含启动密码；未实现 TLS 或账号目录认证，仍只监听 loopback、只允许已有启动身份。ABI、磁盘格式及功能位不变；代码行数清单现在明确包含仓库内维护的第三方源码。

#### Validation / Limitations

- `make inventory`、`make check` 和针对两个 Go 包的 race 测试通过；覆盖真实驱动、错误密码/未知身份、严格响应长度、一次认证切换及二进制预处理。两个摘要身份仅在隔离组件测试中存在，不表示实际网关支持多身份。首次隔离实验将默认插件设为 `caching_sha2_password` 时因缺少库要求的 RSA/TLS 失败，使用内存生成的合成测试密钥后通过。`make check` 默认忽略的 v7/v8 旧读取器和 Go 浮点 oracle 未单独运行，租户夹具由 Go 集成测试运行。
- 五个 MO 原始范围的回归命令均返回 1：账号 0/9/0/0、连接 0/1/0/52、密码 0/10/0/140、SQL PREPARE 232/151/0/125、自动提交 203/79/0/0（通过/不一致/上游忽略/异常），各有一个预备/清理错误。除密码范围无同阶段基线外，其余成功 SQL 多重集均无新增或丢失；连接/租户阻塞导致的异常不能计作独立 SQL 缺陷。其他范围、向量和全套未运行，见[原始回归](docs/mo-regression.md#原生密码摘要协议阶段复测)。
- 账号生命周期、目录绑定、跨租户授权与撤销、完整 MO 功能、迁移回退及同数据/持久性/负载 CPU 和内存对照仍未完成；Linux、TLS 和安全审计未验证。当前不能替换现有 MO 容器。

### 2026-11-11 — 实现会话 SQL 预处理子集

#### Added

- 支持会话内字符串或 MO 直接 SQL 形式的 `PREPARE`、部分 `SET @var`、`EXECUTE ... USING @var` 和 `DEALLOCATE PREPARE`，复用现有 SQL 解析、编译和参数绑定。语句与变量随连接隔离，执行使用准备时选中的库，事务回滚不清除变量；失败后恢复调用方当前库。同名语句的替换和错误路径、数量及内容预算见 [ADR 0018](docs/adr/0018-session-sql-prepare.md)。没有新增依赖、ABI 或磁盘格式变更。

#### Validation / Limitations

- `cargo test --locked -p mors-kernel --test sql_prepare`、`make inventory` 和 `make check` 通过；覆盖参数数据与 SQL 注入边界、会话隔离、数据库切换/错误恢复、失败赋值及事务回滚。`make check` 默认忽略的 v7/v8 旧读取器和 Go 浮点 oracle 本阶段未单独运行，租户夹具由 Go 集成测试运行。Linux CI 和同负载性能未验证。
- 五个 MO 原始范围的回归命令均返回 1：账号 0/9/0/0、连接 0/1/0/52、SQL PREPARE 232/151/0/125、预处理事务 66/35/0/0、自动提交 203/79/0/0（通过/不一致/上游忽略/异常），各有一个预备/清理错误。PREPARE 之前为 70/313/0/125，新旧成功 SQL 多重集新增 162 次、没有减少；它不等于逐行覆盖或能力全部通过。连接/租户失败导致的后续异常单列，其他范围、向量及全套未跑，详见[原始回归](docs/mo-regression.md#sql-预处理子集阶段复测)。
- 用户变量作为 PREPARE 源或普通查询表达式、完整数据类型/元数据/DDL 重绑定、权限及完整错误契约尚未实现。账号登录与授权仍是大面积原用例的前置阻塞；数据迁移回退和相同持久性/负载的 CPU、内存验收尚未完成，不能替换现有 MO 容器。

### 2026-11-11 — 降低账号目录启动校验的额外内存

#### Changed

- 用 redb 写事务内临时表检查账号租户 ID 唯一性，校验后在同一事务提交前删表；不再为全部账号在应用堆中建立 `HashSet`。已存在的同名临时表直接拒绝，避免覆盖未知数据。没有新增生产依赖、ABI 或持久格式；启动需要额外写入和可用磁盘，耗时增加，redb 缓存及进程整体内存没有严格上限。详见 [ADR 0016](docs/adr/0016-internal-account-directory.md)。
- 增加只使用新建合成目录的启动实验，记录锁定依赖的旧/新版本交替样本：100 万账号的峰值 RSS 中位数为 52,477,952 → 15,155,200 字节，启动耗时中位数为 947 → 1286 ms；不是与 MO 的同负载性能对比。认证选型补充记录 go-mysql 随机挑战来源及客户端认证切换次数限制。

#### Validation / Limitations

- `make inventory`、`make check` 和 `make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 通过。15 类目录损坏、两个校验阶段各一次故障注入和 SIGKILL 后重启通过；旧 v8 内核实验程序与新程序交替打开同一合成库。默认忽略的 Go 浮点 oracle、v7/v8 旧读取器门禁本阶段未单独运行，租户夹具由 Go 集成测试运行。
- 开发期间账号目录测试先因将 redb `Result` 当作普通值、后因测试缺少 `TableHandle` 导入而无法编译，修正后通过。实验初次共享 Cargo 输出目录时发现同名基线产物可能覆盖候选；随后将构建产物分离并按锁定依赖重测，结果记录在[实验报告](experiments/results/2026-11-11-account-open-macos-arm64.json)。
- 四个 MO 原始范围全部返回 1：账号 0/9/0/0、连接 0/1/0/52、SQL PREPARE 70/313/0/125、自动提交 202/80/0/0（通过/不一致/忽略/异常），各有一个预备/清理错误；成功文件与上一阶段逐字节相同。连接/租户失败造成的后续异常不能计为独立 SQL 缺陷；其他范围、向量和全套未跑，见[原始回归](docs/mo-regression.md#账号启动校验阶段复测)。
- 磁盘满、断电、Linux 及实际负载资源比较未验证。账号 SQL、登录与权限、迁移回退和完整 MO 能力仍未完成，不能替换现有 MO 容器。

### 2026-11-11 — 限制预处理长参数的累计数据

#### Fixed / Changed

- 在协议库累计 `COM_STMT_SEND_LONG_DATA` 之前按语句计费：单语句最多 64 KiB，单连接最多 32 个语句；非法语句 ID 也保守计费。成功执行、重置和关闭释放对应预算，执行失败保留预算；超限连接提前关闭。正常分片仍可写入并读回。该限额与现有内核请求上限关联，是暂时的兼容限制，不代表严格的进程内存上限；MO 的包大小配置和错误行为仍须对齐。没有更改 ABI、存储格式或生产依赖。

#### Validation / Limitations

- 真实连接在旧版基线上复现跨命令超额累计；修复后的五个长参数生命周期测试、分片和流水线测试通过 race 检查。开发时测试先后因错误的变量遮蔽和重构后的未声明变量失败，修正后通过。`make inventory` 和 `make check` 通过；完整检查首次误将保留在 `target` 的旧版基线纳入 Go 测试而失败，移出扫描范围后通过。Rust 的旧读取器和 Go 浮点对照本阶段未单独运行，租户夹具由 Go 集成测试运行。
- 四个 MO 原始范围全部返回 1：账号 0/9/0/0、连接 0/1/0/52、SQL PREPARE 70/313/0/125、自动提交 202/80/0/0（通过/不一致/忽略/异常），各有一个预备/清理错误；成功文件与上一阶段逐字节相同。连接/租户阻塞导致的后续异常单列；其他范围、向量及全套未运行，见[原始回归](docs/mo-regression.md#预处理长参数预算阶段复测)。
- 未验证 Linux CI、TLS、压缩、严格进程内存上限及同负载 CPU/RSS；账号登录、权限、迁移与回退和完整 MO 能力仍未完成，不能替换现有 MO 容器。

### 2026-11-11 — 在协议库分配前限制包头

#### Fixed / Changed

- Go 网关先检查未经压缩的 MySQL 帧声明长度，再交给 go-mysql 分配包体，阻止仅发送四字节包头就绕过现有每命令 128 KiB 读取限额。已有正常分片、流水线、握手、查询和预处理仍通过相关测试；超限连接会更早关闭。每连接新增 4 KiB 缓冲，没有引入生产依赖或更改 ABI、存储格式。该固定上限及错误行为尚未对齐 MO 动态 `max_allowed_packet`，见 [ADR 0017](docs/adr/0017-mysql-packet-budget.md)。
- 增加独立 Vitess 长参数和超大声明包头实验：3 个 64 KiB 分片在执行时累计为 192 KiB；声明 8 MiB 而不发送包体时，尽管 socket 读取预算 128 KiB，堆增长至少 4 MiB。现有 go-mysql 源码有同类跨命令参数累计路径，仍待处理；没有切换生产协议库。

#### Validation / Limitations

- 修改前真实网关测试的认证前和认证后超大包头均等待包体而失败；修改后两者立即拒绝。分片、空帧、流水线及真实 MySQL 客户端事务和预处理通过；`make check`、`make inventory` 和 `make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 通过。首次修改后的握手测试错误地假设不会先发送错误包，按实际协议允许错误包后通过。Rust 默认忽略旧读取器和 Go 浮点对照，租户夹具由 Go 集成测试运行；本阶段未单独重跑前两者。
- 四个原始范围全部返回 1：账号为 0/9/0/0、连接为 0/1/0/52、SQL PREPARE 为 70/313/0/125、自动提交为 202/80/0/0（通过/不一致/忽略/异常），均有一个预备/清理错误；各自成功文件与上一轮逐字节一致。账号连接失败阻塞的后续异常不可计作独立缺陷；其他范围及全套未跑，见[原始回归](docs/mo-regression.md#包头资源边界阶段复测)。
- 多次 `COM_STMT_SEND_LONG_DATA` 的累计内存仍未受预算控制；未验证 TLS、压缩、Linux、真实负载 CPU/RSS 和 MO 同等包大小/错误语义。账号登录、权限和全功能迁移均未完成，不能替换现有 MO 容器。

### 2026-11-11 — 原子持久化内部账号目录

#### Added / Changed

- 在 Rust 内部将账号名、初始管理员的 20 字节认证摘要、非零租户标记、初始数据库、单调分配的 ID 和 v8 格式门禁放在一个 redb 立即持久事务中；重名、内部空间 ID 冲突、回滚和重启均有覆盖。账号目录与租户空间一致性在启动时校验，损坏直接拒绝，不静默修补。老版本不会误读 v8，系统单身份使用时不会因本改动升级格式。详见 [ADR 0016](docs/adr/0016-internal-account-directory.md)。
- 摘要只供受信任内部接口读写，不输出或记录；没有新增生产依赖、公开 ABI、SQL 或网络入口。SHA-1 是传统协议兼容格式，不保护离线读取/猜解；内部名称规则不代表已验证 MO 的外部大小写或归一化语义。

#### Validation / Limitations

- `make check` 和 `make inventory` 通过；实际覆盖 4 个提交前故障注入点、5 个强杀点、12 类元数据损坏、并发创建及隔离，单独运行的真实 v7 二进制拒绝 v8 测试通过。默认忽略的租户夹具由 Go 集成测试运行；v8 旧读取器单独运行，v7 旧读取器和 Go 浮点 oracle 本阶段未重跑。启动校验的内存随账号数增长，公开创建前需解决并验证预算。
- 开发中首次 `cargo check --locked -p mors-kernel` 因缺少 redb 的 `ReadableTableMetadata` 导入失败，首次格式检查因新增代码未格式化失败；修复后以上检查均通过。
- 原始账号、连接、密码与自动提交四个范围全部返回 1，依次为 0/9/0/0、0/1/0/52、0/10/0/140、202/80/0/0（通过/不一致/上游忽略/异常），各有 1 个预备/清理错误；成功文件与上一轮相同。连接/租户失败导致的后续异常单列，不能当独立 SQL 缺陷；其余范围和全套未跑。见[原始回归](docs/mo-regression.md#内部账号目录阶段复测)。
- 客户端创建账号、摘要挑战认证、角色/权限、账号修改/删除及撤销仍未实现；没有真实数据迁移/回退或同负载 CPU/RSS 测试。现有 MO 容器和数据未改动，不能替换。

### 2026-11-11 — 认证后选择初始数据库

#### Fixed

- 升级 go-mysql 到 v1.16.0，复用认证成功钩子，把握手请求的初始数据库查找推迟到密码验证之后、成功包之前；错误口令不再通过 1045/1049 区分库是否存在，认证成功后缺库仍返回 1049。`COM_INIT_DB` 保持已认证会话的正常行为。显式保留 `mysql_native_password`，并转换该版本预处理的 `TypedBytes`，避免改变内核参数接口。见 [ADR 0015](docs/adr/0015-authenticated-initial-database.md)。
- 更新 `go.mod`/`go.sum` 的协议库及其间接依赖，新增 Apache-2.0 的 `go-semver`；其他更新项见版本锁文件。该升级不增加持久凭证、TLS、多账号或授权功能；发布包仍需完整传递依赖许可证和 notice。

#### Validation / Limitations

- 隔离实验首次 `go test -race` 因缺少新依赖校验和失败；执行 `go mod tidy` 后，默认认证插件变化导致旧客户端握手 panic，显式指定原插件后又有 8 项预处理测试因 `TypedBytes` 类型变化失败；适配后真实驱动的网关 race 测试通过。正式实现的 `go mod verify` 和网关 `go test -race -count=1 ./internal/gateway` 通过，覆盖错误口令、正确口令、初始库、认证后切库及后续正常连接。先后两个隔离候选可执行文件的大小分别为 18,901,218 和 19,308,706 字节，这不是 CPU/RSS 测量。
- `make check` 和 `make inventory` 通过；Rust 默认忽略旧读取器兼容测试、Go 浮点 oracle 和由 Go 集成测试主动调用的租户夹具。旧读取器在前一阶段单独通过，本阶段没有重跑；Go 浮点 oracle 本阶段未跑。Linux CI 与同负载资源测试未执行。
- 固定 MO 原始测试器的账号、连接、自动提交、向量、密码策略、SQL PREPARE 六个范围均返回 1；依次为 0/9/0/0、0/1/0/52、202/80/0/0、352/620/2/0、0/10/0/140、70/313/0/125（通过/不一致/上游忽略/异常），预备/清理错误依次为 1/1/1/5/1/1。前四组通过文件与上一阶段逐字节相同；后两组上一阶段未单独复跑。连接失败造成的后续异常不能当成独立 SQL 缺陷；未跑其他范围和全套。见[原始回归](docs/mo-regression.md#认证握手阶段复测)。
- 账号/用户创建、持久摘要认证、租户登录及权限仍缺失，未知用户错误码是否对齐 MO 未验证；持久数据迁移/回退和相同负载 CPU/RSS 对照仍未验证。不能替换现有 MO 容器。

### 2026-11-11 — 受信任的跨语言租户会话

#### Added / Changed

- 原生接口增加 `tenant_session_open`，只允许受信任的 Go 内部调用为已存在的非零空间创建绑定会话；客户端仍无法通过 SQL 或网络指定空间。Go 会检查 ABI minor，版本由 3.0 升为 3.1；C 布局、能力位、持久格式和生产依赖不变，不提供单独的空间创建 ABI。账号身份必须在未来的认证和持久目录中可信绑定，不能把客户端输入直接传作 ID。详见 [ADR 0014](docs/adr/0014-tenant-storage-isolation.md) 和[原生契约](docs/native-api.md)。
- bridge 读取租户元数据时不持全局句柄锁，读取后再次确认引擎仍公开；已登记会话保持原有引擎保活、取消和关闭回滚规则。新增 Go→C→Rust 真正的多空间同名表隔离、拒绝其他空间切库、未提交回滚、父子生命周期和重启测试，以及并发创建会话/关闭引擎测试。测试专用 Rust fixture 创建内部空间，不进入发布 ABI。

#### Validation / Limitations

- `make inventory` 和 `make check` 通过，包含 Rust 检查、Go race、现有真实客户端和恢复测试；Go 集成测试实际调用了默认忽略的 Rust 专用 fixture。旧读取器拒绝 v7 的独立测试、Go 数值对照默认忽略，本阶段未重跑；前者上一阶段已单独通过。实际 3.0 Go/3.1 Rust 与 3.1 Go/3.0 Rust 交叉链接时，系统会话 `SELECT 1` 均成功，后一组合的新租户接口按 minor 门禁拒绝；不推定所有混用场景兼容。
- 原始账号大小写用例 0 通过/9 不一致/0 忽略/0 异常，`database/config_1.sql` 为 0/1/0/52，事务用例为 202/80/0/0，向量用例为 352/620/2/0。四条回归命令均返回 1，预备/清理错误依次为 1/1/1/5，成功文件与上一轮逐字节一致。账号创建与新身份连接仍阻塞后续原始用例；其他原始用例及 72 领域全套未复跑。见[原始回归](docs/mo-regression.md#租户会话-abi-阶段复测)。
- 现有网关仍使用单一系统身份；账号持久目录、认证、用户角色与权限、撤销和租户网络隔离均未完成；不能替换现有 MO 容器。Linux CI 和同负载 CPU/内存比较未验证。

### 2026-11-10 — 认证接口长度边界实验

- 真实握手复现 Vitess v0.22.4 静态摘要认证处理 1 字节响应时 panic 后断连、21 字节且前 20 字节有效时接受；后者需要有效凭证。增加[可重现的实验](experiments/README.md#7-使用密码摘要进行-mysql-认证的最小实验)，并在实验 `HashStorage` 边界校验固定长度：0/1/19/21/255 字节均返回 1045、有效 20 字节成功，随后正常登录仍成功。生产网关、依赖及账号能力未改变。
- `go run -race -mod=readonly .`、`make check`、`make inventory` 和 `make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 通过；首次加入空响应时未处理服务端认证切换，实验命令返回 1，修正后通过。静态认证器复现命令会按预期输出捕获的 panic。需要后续验证凭证持久化、权限、会话生命周期、预处理与资源边界，才能决定生产协议接入。

### 2026-11-10 — 租户存储隔离基础与全功能缺口

#### Added / Changed

- 对照现有矩阵、路线图和固定版本 MO 原始 case/result，增加[全功能缺口账本](docs/full-capability-gaps.md)，列出对外影响、阻塞/可并行关系、候选组件、真实源码位置和取舍；连接/租户阻塞单列，不能将未执行结果冒充独立 SQL 缺陷。
- Rust 内核会话绑定内部数字命名空间；数据库、目录、行读写、数据库/表删除与隐式行 ID 都在存储边界隔离，自增复用全局唯一持久对象 ID。系统空间保留已有键；这只是账号功能的前置基础，尚未接入 Go/ABI，客户端仍不能创建账号或切换租户。
- 首次创建非系统空间时，在同一 redb 立即持久事务中写入空间标记、默认数据库和最低读取版本 v7，v1–v6 仍可读取，旧二进制拒绝 v7。启动时拒绝缺失/损坏的 v7 租户元数据；没有自动降级工具。说明见 [ADR 0014](docs/adr/0014-tenant-storage-isolation.md)、[能力矩阵](docs/compatibility.md)及[目录职责](docs/code-layout.md)。生产依赖和 C ABI 未变。
- 增加独立 Go 模块中的 [Vitess 认证握手实验](experiments/README.md#7-使用密码摘要进行-mysql-认证的最小实验)，真实驱动验证双重 SHA-1 摘要与两种身份；它没有接入生产网关，不代表协议库选型已经完成。实验依赖独立锁定，不进入生产构建。

#### Validation / Limitations

- `make check`、`make inventory`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 均通过；默认测试忽略需要旧二进制的 v7 门禁用例和既有 Go 浮点数值对照，前者以保存的上一版真实二进制单独运行并通过，后者本轮未运行。租户测试覆盖同名库表、点查/扫描、无主键、DDL/DML、自增、事务隔离、回滚、重启、冲突、损坏元数据；3 个初始化故障注入点及 4 个提交前后进程强杀点均通过。
- 四条固定 MO 原始 case 回归命令全部返回 1：账号大小写为 0 通过/9 不一致/0 忽略/0 异常；`database/config_1.sql` 为 0/1/0/52，账号创建失败及后续连接错误仍阻断测试；事务用例为 202/80/0/0，向量用例为 352/620/2/0。预备/清理错误依次 1/1/1/5；事务和向量通过文件与上一版逐字节相同。详情及逐项摘要见[原始回归记录](docs/mo-regression.md#租户存储空间阶段复测)。其他领域和 72 领域全套本轮未执行。
- 原生格式 v7 一旦创建其他空间不能被旧版读取；启用自增后主库和 sidecar 必须整体保留。账号目录、认证绑定、权限/撤权及生命周期、多租户资源隔离、ANN、完整 MO 能力、迁移/回退和同负载 CPU/内存对照仍未完成，不能替换现有 MO 容器。

### 2026-11-10 — FLOAT 与向量混合查询子集

#### Added / Changed

- Rust 内核支持 `FLOAT` 列、binary32 存储精度、NULL、负零、比较、加减乘和现有向量标量运算；按已验证参考路径处理数值溢出以及字符串数字前缀和钳位。Go 为文本与预处理结果生成 FLOAT 元数据及不同 wire 编码，修正 DOUBLE 的结果字段。没有新增依赖。
- 创建 FLOAT 表时在同一 redb 事务把最低读取版本提升到 v6，不降级；v1–v5 仍可读取，旧版无法读取 v6。原生接口增加 `float32` 列类型，ABI 主版本由 2 升至 3，Go 与 Rust 必须一起更新；C 布局、值标签和所有权规则不变。
- 新增 Rust/Go、真实 JDBC、格式及 ABI 门禁和 SQL 强杀恢复验证；更新 [ADR](docs/adr/0013-scalar-float.md)、[能力矩阵](docs/compatibility.md)、[原始用例记录](docs/mo-regression.md)、[差分证据](compatibility/results/2026-11-10-scalar-float-macos-arm64.json)和代码清单。

#### Validation / Limitations

- `make check` 通过，包含 Rust fmt/Clippy/测试、Go race/vet、真实驱动及提交前后强杀恢复；旧版二进制拒绝 v6、新版重启保留数据，ABI 2 Go/3 Rust 和 3 Go/2 Rust 实际交叉链接双向拒绝。将临时旧 Go 源文件改为非 `.go` 后重跑，避免其被 `go test ./...` 当作项目包。
- 独立 MO 4.2.8/JDBC 43 步从 3 步完全一致增至 37 步；剩余建库影响行数及 INT 字段 metadata。参考镜像与固定源码是否同版 Unverified。六组 MO 原始用例中 vector 335→352/974，按文件和完整 SQL 多重集新增 17、丢失 0；array 795/1272、auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变。
- 六组既有向量探针的本地 smoke 通过，与已保存参考结果比较时，切片探针因 DOUBLE metadata 修正从 77/83 增至 78/83，其余五组输出不变；本次没有重新启动参考实例执行这些旧探针。
- 六条 `scripts/mo_regression.py` 仍均返回 1，不一致依次为 array 477、vector 620、自增 275、autocommit 80、varchar 78、show 116；忽略 0/2/0/0/0/0，测试器预备/清理错误 1/5/1/1/1/1，未重跑 72 领域。首次窄 Rust 测试误以为显式事务支持 DDL、Go 测试误判驱动的 float32 扫描结果、ABI 探针参数顺序和回归命令 `--quiet` 参数错误，修正后重跑通过相应检查。
- 最终二进制 SHA-256：`1adb6f81f767b2df4f694e968bee9a451430f55b9cf0f8c60c84791557ba6537`。`FLOAT(n)`/`REAL`、NaN/Inf、完整隐式转换及错误、标量除法、ANN、完整 SQL/事务/权限、数据迁移/回退、Linux/远端 CI 和 CPU/内存收益仍未对齐或未验证，不能替换 MO 容器。

### 2026-11-10 — 向量十六进制浮点文本

#### Added / Changed

- Rust 向量文本入口支持有限的十六进制 f32/f64 元素，按目标精度舍入，并校验 MO 使用的 Go 语法、下划线和极大指数。已有 4096 维及有限值限制不变。SQL、向量运算、写入及参数复用同一入口，ABI、磁盘格式和事务协议不变。
- 新增固定版本的纯 Rust `fhex` 2.0.2 运行时依赖（Apache-2.0，无运行时传递依赖），用现有 65,536 字节请求限制约束输入；转换没有额外主动取消点，长输入取消延迟未单测。同步 [ADR](docs/adr/0012-vector-literal-errors.md)、[兼容矩阵](docs/compatibility.md)、代码清单与[差分证据](compatibility/results/2026-11-10-vector-hex-macos-arm64.json)。

#### Validation / Limitations

- `make check` 与 `make inventory` 通过；额外显式运行 Go 数值基准，100,036 个固定种子输入的 f32/f64 位表示或拒绝结果一致，覆盖舍入、次正规数、长尾数、极大指数及非法语法。该抽样不是穷举；数值测试需 Go，默认被日常 Rust 测试忽略。
- 一次性 MO 4.2.8 与 mors 由 Connector/J 8.0.15 执行 67 步，完全一致从 25 增至 65；剩余建库影响行数及预处理错误码。此前 77 步文本探针对已保存 MO 参考从 69 增至 71；算术、指标、abs/sqrt、切片探针结果不变。参考镜像与固定源码是否同版 Unverified。
- 固定原始用例：array 795/1272、vector 335/974、auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189，按文件和完整 SQL 多重集均无新增或丢失。六条 `scripts/mo_regression.py` 均返回 1，分别仍有 477/637/275/80/78/116 条不一致，忽略 0/2/0/0/0/0，测试器预备/清理错误 1/5/1/1/1/1；未重跑全套 72 领域。
- 首次 `cargo fmt --all -- --check` 发现新测试未格式化，格式化后通过；首次 `make check` 在 Clippy 报测试模块之后仍有代码，移动测试模块后通过。排除了临时数值实验目录误入 `go test ./...`，随后重新通过完整检查。实验使用隔离临时服务及合成数据。
- 最终二进制 SHA-256：`cabb4a21acb06997c402a23859c8d7e4928120575e11d0828c359f967e0b13ad`。NaN/Inf、预处理错误码、完整 SQL/事务/权限、ANN、数据迁移/回退、Linux/远端 CI 和 CPU/内存收益仍未对齐或未验证，不能替换 MO 容器。

### 2026-11-10 — 向量文本解析与错误对齐

#### Added / Changed

- Rust 向量文本从 JSON 数组解析改为按目标 f32/f64 精度逐项转换，支持已验证的正号、前导零、小数点、数字间下划线及 ASCII 空格。类型化空向量仍可用，文本空数组仍报错；4096 维与有限值限制不变。
- 按隔离 MO 实测区分格式错误、非法元素和列/CAST 声明维度不符；错误码、SQLSTATE 和消息均有可见变化。L2 距离维度不符也采用单独验证过的错误。失败语句不应修改行或覆盖事务先前写入。
- 新增 Rust、真实 MySQL 驱动和独立 MO/JDBC 差分测试；记录 [ADR](docs/adr/0012-vector-literal-errors.md)、[可移植证据](compatibility/results/2026-11-10-vector-literal-macos-arm64.json)、能力矩阵和代码职责。ABI 仍为 2.0，持久编码、读取版本、C 布局和依赖不变。

#### Validation / Limitations

- `make check` 通过：6 个 Python 测试、Rust fmt/Clippy、3 个单元及 33 个 SQL 集成测试、Go race/vet、真实客户端和 SQL 强杀恢复。新增测试覆盖 f32/f64 转换、异常文本及维度、预处理参数、失败语句和事务回滚。
- 独立 MO 4.2.8 与 mors 的 Connector/J 8.0.15 执行 77 步，完全一致从 14 增至 69；余下 8 步为建库影响行数、f32/f64 的 NaN/Inf/十六进制文本及预处理错误包装。参考镜像与固定源码是否同版 Unverified。此前算术、指标、切片探针分别减少 1、1、5 处差异，abs/sqrt 结果不变。
- 固定原始用例及官方测试器：array 789→795/1272、vector 322→335/974；auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变。完整 SQL 多重集新增 19、丢失 0。六条 `scripts/mo_regression.py` 均返回 1，依次不一致 477/637/275/80/78/116，忽略 0/2/0/0/0/0；测试器预备/清理错误 1/5/1/1/1/1，包含 `DROP ACCOUNT` 和 `mo_ctl`。未重跑全套 72 领域。
- `go-mysql` v1.13.0 的预处理执行路径包装内核错误，协议响应只识别直接的 `*mysql.MyError`，因此已验证样例返回 1105 而非 20301；尚未修复。MO 接受 NaN/Inf 和十六进制浮点文本，该轮实现仍拒绝；完整向量、SQL/事务/权限、ANN、数据迁移/回退、Linux/远端 CI 和 CPU/内存收益未验证，不能替换 MO 容器。实验仅使用随机命名、无挂载的临时参考实例及合成数据。
- 最终二进制 SHA-256：`90535d201a01709c220c2256f6777145606c99c58e1513422f83c9517700ddd0`。

### 2026-11-10 — 向量切片、空值和读取版本门禁

#### Added / Changed

- Rust 增加 `subvector` 已验证子集：1 起始正索引、尾部负索引、可选长度、越界/非正长度空向量、NULL、f32/f64 精度、嵌套与数值参数；空向量可参与现有算术、指标和真实 MySQL 文本/预处理结果。修正空向量求和及 L2 距离的正零。
- 按隔离 MO 实测区分字面量和类型化向量写入：字面量继续校验列维度，类型化结果可写入不同长度或空向量，保留列的 f32/f64 精度。写入长度与列声明不同的值时，在相同 redb 事务将最低读取版本提升到 v5；失败或回滚不升级、提交后不降级。无新增依赖，已有自增 sidecar 身份规则不变。
- 空向量跨 Rust/Go 的行为与旧接口不兼容，原生 ABI 从 1.8 升至 2.0，双方不得混用；C 布局和释放规则不变。旧版无法打开升级为 v5 的数据目录；无自动降级工具。
- 新增 Rust/Go、强杀恢复、独立 MO/JDBC 和新旧二进制读取门禁实验，记录 [ADR](docs/adr/0011-vector-slice.md)、[差分证据](compatibility/results/2026-11-10-vector-slice-macos-arm64.json)、能力矩阵及代码职责。

#### Validation / Limitations

- `make check` 通过：6 个 Python 测试、Rust fmt/Clippy、3 个单元及 31 个 SQL 集成测试、Go race/vet、真实客户端与进程强杀恢复。覆盖不同起点/长度、NULL、精度、空结果、参数、类型化写入、失败批次、回滚、重启及提交前后强杀。隔离临时 Go 包实际交叉链接验证：P0 Go 代码拒绝 Rust ABI 2.0，当前 Go 代码拒绝本地留存的 Rust ABI 1.2；未取得上轮完整 ABI 1.8 archive，故没有验证该版本的实际交叉链接。
- 独立 MO 4.2.8 与 mors 的 Connector/J 8.0.15 运行 83 步，完全一致从 4 增至 72；剩余 11 步包含建库/UPDATE 影响行数、非法字面量错误、INT 和距离字段 metadata。旧二进制实际拒绝 v5，当前二进制重新打开并读出短向量及空向量；此前 83 步算术、58 步 abs/sqrt、34 步指标对照均无变化。镜像与固定源码是否同版 Unverified。
- 固定原始用例及官方测试器：array 773→789/1272、vector 291→322/974；auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变。按完整 SQL 多重集新增 47、丢失 0。六条 `scripts/mo_regression.py` 均返回 1，依次不一致 483/650/275/80/78/116，忽略 0/2/0/0/0/0；测试器预备/清理错误 1/5/1/1/1/1，包含 `DROP ACCOUNT` 和 `mo_ctl`。未重跑全套 72 领域。
- 首次 `make check` 发现旧测试仍要求拒绝长度不同的类型化写入；按 MO 实测改为校验不匹配字面量失败且保留事务先前值后通过。一次回归将 `autocommit` 误写成不存在的 scope，命令返回 1 且未执行用例；改为 `optimistic/autocommit_1.sql` 后已回放。
- 最终二进制 SHA-256：`74116e057a35e81d2fddf252690e69c8069fa285b43fda1d61233ed1af30dfb0`。当前向量上限仍为 4096，非有限数拒绝，部分隐式转换和错误语义未对齐；完整 SQL/事务/权限、ANN、业务迁移/回退、Linux/远端 CI 和资源收益未验证，不能替换 MO 容器。实验仅使用随机命名、无挂载的临时参考实例及合成数据。

### 2026-11-10 — 向量 abs/sqrt 与表达式类型

#### Added / Changed

- Rust 支持类型化 VECF32/VECF64 的逐元素 `abs`、`sqrt` 及嵌套向量表达式；按隔离 MO 实测保留负零，`sqrt` 遇负元素返回整行 NULL、返回 f64 并使用声明维度 65535。字段类型在绑定阶段确定，空结果与 NULL 保持相同元数据。
- 修正 f32/f64 混合向量运算的声明维度：取 f64 操作数的维度；实际元素数仍在运行时校验。直接投影的向量 abs/sqrt 和 CAST 标签按已验证样例输出。
- 新增 Rust 与真实 Go/MySQL 驱动回归、隔离 MO/JDBC 差分、[ADR](docs/adr/0010-vector-unary.md) 和[可移植证据](compatibility/results/2026-11-10-vector-unary-macos-arm64.json)；更新矩阵、回归记录、代码职责及行数清单。ABI 仍为 1.8，无新增依赖、存储格式或 C 布局变化。

#### Validation / Limitations

- `make check` 通过：6 个 Python 测试、Rust fmt/Clippy、3 个单元及 29 个 SQL 集成测试、Go race/vet、真实客户端与既有强杀恢复。覆盖 f32/f64 精度、负零、NULL、空结果、混合精度、参数和嵌套；未单独注入这些函数的 I/O 故障。
- 独立 MO 4.2.8 与 mors 的 Connector/J 8.0.15 运行 58 步，完全一致的步骤从 9 增至 45；余下为 12 个标量重载步骤及建库影响行数。新旧 83 步向量算术探针结果完全相同。参考镜像与固定源码是否同版 Unverified。
- 固定原始用例及官方测试器：array 768→773/1272，vector 291/974、auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变；完整 SQL 多重集新增 5、丢失 0。六条 `scripts/mo_regression.py` 均返回 1，依次不一致 499/681/275/80/78/116，忽略 0/2/0/0/0/0；测试器预备/清理错误 1/5/1/1/1/1，包含 `DROP ACCOUNT` 和 `mo_ctl`。未重跑全套 72 领域。
- 最终二进制 SHA-256：`2d48bec53fe7786bb5ff53f3576d32876ead15ebf9a84c612a07e8765c812f67`。标量 abs/sqrt 未实现；`subvector` 可产生空向量，相关值和存储约束未对齐。完整 SQL/事务/权限、ANN、迁移/回退、真实业务、Linux/远端 CI 与资源收益未验证，当前不能替换 MO 容器。
- 环境只读核对发现 `matrixflow-mo` 在 21:12 至 21:19（Asia/Shanghai）间多次 stop/destroy/create/start，最后一次核对时运行；来源和业务数据状态 Unverified。本次探针使用随机 `mors-auto-probe-*` 容器，代码和执行命令只停止该临时容器，未执行针对 `matrixflow-mo` 的操作。

### 2026-11-10 — 向量算术、比较和客户端类型

#### Added / Changed

- Rust 支持 VECF32/VECF64 逐元素 `+ - * /`、向量与数字的加减乘除、六种比较及向量排序；混合精度、维度检查、NULL、除零、结果溢出和操作数方向按已验证的 MO 行为处理。INSERT 值在求值前进行表达式类型校验，失败不会写入。
- ABI minor 1.7 → 1.8：新增类型化 `vector` 和 `boolean` 列；普通向量列、CAST 和运算结果的 MySQL 字段修正为 VARCHAR，直接向量比较为 TINY，文本与二进制行均按内核 schema 编码；Go 要求 minor≥8，旧 Go 不支持新增类型。C 布局、值标签、能力位、磁盘格式和依赖不变。
- 新增 Rust/Go 真实路径回归、隔离 MO/JDBC 向量算术差分、[ADR](docs/adr/0009-vector-operators.md) 和[可移植证据](compatibility/results/2026-11-10-vector-operators-macos-arm64.json)；参考 pgvector 的向量操作与维度检查设计，但未引入依赖或复制实现。同步能力矩阵、接口契约、目录职责及代码行数清单。

#### Validation / Limitations

- `make check` 通过：6 个 Python 测试、Rust fmt/Clippy、3 个单元及 27 个 SQL 集成测试、Go race/vet、真实客户端与既有强杀恢复。新增测试覆盖参数、空/全 NULL 字段、混合精度、运算方向、失败语句原子性、事务回滚和重启。开发中 `cargo test -p mors-kernel --locked` 因旧测试仍期待向量通用 text 字段失败；按新 ABI 和参考字段更新断言后完整检查通过。
- 隔离的 `matrixorigin/matrixone:4.2.8` 与 mors 的 Connector/J 8.0.15 运行 83 步，81 步结果、错误和字段完全一致；剩余差异为建库影响行数和非法字面量错误。之前的 34 步向量指标探针前后输出完全一致，其 9 个参考差异仍存在；参考镜像与固定源码是否同版 Unverified。
- 固定原始用例与官方测试器：array 707→768/1272，vector 259→291/974，auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变；完整 SQL 多重集新增 93、丢失 0。六条 `scripts/mo_regression.py` 均返回 1，依次不一致 504/681/275/80/78/116，忽略 0/2/0/0/0/0；测试器预备/清理错误 1/5/1/1/1/1，包含 `DROP ACCOUNT` 和 `mo_ctl`。未重跑全套 72 领域。
- 最终二进制 SHA-256：`2224959bf58a69aafc572eaf977a9d43c965ac3b7896fa949d350600ca8e3acd`。非有限向量结果显式拒绝，部分类型组合、错误及预处理初始字段未全面对齐；ANN、完整 SQL/事务/权限、迁移/回退和真实业务未验收，Linux/远端 CI 与 CPU/内存收益未验证。本次实现与探针未主动修改现有 MO 容器或数据，当前不能替换。

### 2026-11-10 — 精确向量指标与归一化

#### Added / Changed

- Rust 内核增加 `summation`、`l1_norm`、`l2_norm`、`inner_product`、`cosine_similarity`、`cosine_distance`、`normalize_l2`；负内积可用于升序检索，支持已实现的过滤、排序、事务和重启。f32/f64 的数值计算及混合类型按已验证的标量路径处理，NULL 传播，坏维度和非有限结果显式报错。
- ABI minor 1.6 → 1.7：新增直接标量指标 `vector_metric` 和归一化 `vector_normalized` 语义字段及维度；Go 按内核类型生成真实 MySQL 字段/文本及二进制结果，Go 现在要求 minor≥7。C 布局、值标签、能力位、磁盘格式和依赖不变；旧 Go 不支持新增 kind。
- 新增复用隔离服务生命周期的 JDBC 向量差分工具、Rust 和 Go 端到端测试、[ADR](docs/adr/0008-vector-metrics.md) 与[完整可移植证据](compatibility/results/2026-11-10-vector-metrics-macos-arm64.json)；同步能力矩阵、原生契约、目录职责及行数清单。

#### Validation / Limitations

- `make check` 通过：Python 回归测试、Rust fmt/Clippy、3 个单元和 24 个 SQL 集成测试、Go race/vet、真实客户端与既有强杀恢复。独立向量探针有 34 步，参考 MO 与本实现 25 步完全一致；归一化的数值及文本/预处理返回字段覆盖 f32/f64、零、NULL、字面量及嵌套。另执行原自动提交探针 99 步 smoke 通过，验证共用隔离实例接口没有退化。
- 固定原始用例和参考工具：array 684→707/1272，vector 205→259/974，auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变；完整 SQL 多重集比较新增 77、丢失 0。六条 `scripts/mo_regression.py` 均返回 1，依次不一致 565/713/275/80/78/116，忽略 0/2/0/0/0/0；测试器预备/清理错误 1/5/1/1/1/1，包含 `DROP ACCOUNT` 及 `mo_ctl`。未重跑全套 72 领域。
- 首轮归一化差分发现数值一致但 wire type 误发为 253，修成参考类型 15 后重跑；初次上游路径查询和一次补丁应用因路径/上下文不匹配失败，核实后修正。MO 标量与无 NULL 批处理的余弦舍入、零向量行为不同，本轮实现标量路径；非法字面量错误、建库影响行数和整数字段仍不同，不能声明这些路径完全兼容。
- 最终二进制 SHA-256：`6315047dbb18e101fdbf7aec9db1f64c96d6fd04c0b7a10d92800249cb0a18d3`。镜像 `matrixorigin/matrixone:4.2.8` 与固定源码是否同版 Unverified；完整 SQL/向量与 ANN、权限、多写者、业务迁移、Linux/远端 CI 及 CPU/内存收益仍未验证。现有 MO 容器及数据未修改，当前不能替换。

### 2026-11-10 — 会话自动提交与 JDBC 事务

#### Added / Changed

- Rust 会话持有自动提交状态：关闭后支持隐式事务、提交/回滚和重复 `BEGIN`，重复设置自动提交先提交已有事务；连接关闭回滚。部分建表及删库支持在自动提交关闭的事务中回滚。
- 事务内删库先按总计 16 MiB/10 万记录上限收集全部删除键并检查取消，再应用删除，避免失败后部分修改事务；取消和存储致命错误沿已有路径处理。当前库删除后 `DATABASE()` 为空字符串，回滚不恢复会话选库，按隔离 MO 实例行为实现。
- Go 将 Rust 返回的自动提交与事务状态写入协议标志；对直接查询的自动提交及只读状态变量输出参考实例的文本/预处理结果字段。补齐默认 Connector/J 读取的 `transaction_read_only`/`tx_read_only`；其写入及只读事务未实现。
- ABI minor 1.5 → 1.6：新增 `reply.autocommit` 与 `system_bool` 语义列类型，当前 Go 要求 minor≥6；C 布局、值标签、磁盘格式和能力位不变，无新增依赖。更新 ADR、原生契约、能力矩阵、路线图、代码职责、原始回归及[可移植证据](compatibility/results/2026-11-10-autocommit-macos-arm64.json)。

#### Validation / Limitations

- `make check` 通过：6 个 Python 测试、Rust fmt/Clippy、3 个单元及 21 个 SQL 集成测试、Go race/vet、真实客户端和已有 SQL/native 强杀恢复。新增测试覆盖跨连接隔离、重复设置、失败赋值、事务 DDL、断连、重启以及超过删库预算时先前数据和待提交写入不被部分删除。
- 隔离 `matrixorigin/matrixone:4.2.8` 实例与 mors 使用 Connector/J 8.0.15 运行 99 步；保持默认会话状态选项，另设 UTC 和 `useServerPrepStmts=true`，连接、setAutoCommit/commit/rollback 和事务可见性断言通过。仍有 29 个步骤存在差异，其中 21 个含元数据差异，重复步骤不等于独立问题；完整数据见证据。参考容器无挂载、随机 loopback 端口、2 GiB/1 CPU，使用合成数据并在结束后移除；现有 MO 容器未改动。镜像与固定源码提交是否同版仍 Unverified。
- 六组原始用例前后：autocommit 151→202/282、array 684→684/1272、vector 203→205/974、auto_increment 332→332/607、varchar 35→35/113、show 70→73/189；按文件和完整 SQL 多重集比较新增 56、丢失 0。六条 `scripts/mo_regression.py` 命令均返回 1：仍分别有 80/588/767/275/78/116 条不一致，忽略 0/0/2/0/0/0，测试器预备/清理错误 1/1/5/1/1/1，包含不支持的 `DROP ACCOUNT`。未重跑全套 72 领域。
- 初次参考容器实验在 Docker 映射端口后、SQL 服务就绪前连接，EOF 退出；已改为 SQL 握手就绪后重跑。一次误用 `--scope show` 因路径不存在返回 1、未执行用例，改为 `dml/show/show.test` 后完成回放。
- 关闭自动提交后的 SELECT/USE 也占用唯一写者，其他写者收到 1205；不具备 MO 多写者和完整隔离。多项/全局/预处理 SET 尚不支持，重复 `SET autocommit=0` 的即时 OK 标志仍有差异；自动提交开启时显式事务内 DDL 仍拒绝。删库总预算相比原逐表预算更严格，超过时返回资源错误。建删库影响行数、INT/BIGINT metadata 和部分错误仍不同。
- 最终二进制 SHA-256：`c4bc7d8f23baf8cf722ca5ac9af149a004f8b047ad138a2c9c7c6d5277f79fb2`。本轮未注入删库扫描过程中的取消；完整 SQL/向量及 ANN、租户/权限、业务迁移、Linux/远端 CI、额外 I/O 故障注入和 CPU/内存收益尚未验证，当前不能替换 MO 容器。

### 2026-11-10 — 参考 MO 目录字段与重复键差分

#### Changed / Fixed

- 在无挂载、随机 loopback 端口、合成数据的独立 4.2.8 实例上，使用 Connector/J 8.0.15 和原始 MySQL 字段对照；上限 2 GiB/1 CPU，实例结束后移除，既有容器及数据未改动。
- `DESC`、`SHOW [FULL] COLUMNS/FIELDS`、`SHOW CREATE TABLE` 的指定样例普通/二进制执行字段与参考一致；按参考行为拒绝对 DESC/DESCRIBE/EXPLAIN table 的服务端 prepare，使 JDBC 可回退文本执行。准备失败的错误文本仍有差异。
- 单列整数主键冲突返回具体冲突值与列名；已存在键、批内重复、负数和 i64 边界测试保持 1062/23000 与语句原子性。VARCHAR 字段 charset 由 46 修正为参考的 33，长度和内部 Unicode 值不变；真实 JDBC 验证中文/emoji 字面量、预处理参数及文本/二进制读取。
- ABI minor 1.4 → 1.5，新增目录字段语义 kind，Go 要求 minor≥5，能力位仍为 31。C 布局、值标签、磁盘格式及事务规则不变；旧 Go 会拒绝未知 kind，旧内核不能与新 Go 混用。无新增依赖。
- 同步 ADR 0006、原生接口、能力矩阵、路线图、原始回归与 [可移植差分证据](compatibility/results/2026-11-10-catalog-wire-macos-arm64.json)，更新代码文件行数清单。

#### Validation / Limitations

- `make check` 通过：fmt/Clippy、3 个 Rust 单元和 17 个 SQL 集成测试、6 个 Python 测试、Go race/vet、真实客户端及 SQL/native 强杀恢复。隔离参考实例以真实 wire 比较的 71 个结果字段一致，3 个 prepare 错误码/状态一致；错误文本不完全一致。
- 原始用例回归：auto_increment 323→332/607；array 684→684/1272；vector 203→203/974；varchar 35→35/113；show 68→70/189。按文件和完整 SQL 多重集比较，新增 11、丢失 0。五条命令均返回 1，分别仍有 275/588/769/78/119 条不一致，忽略 0/0/2/0/0；工具预备/清理错误 1/1/5/1/1。未重跑全套 72 领域。
- 最终二进制 SHA-256：`90d9449a8ded0790189d579001aac87ed5be14ec594f36d4e7937548d29d791c`。首次默认 JDBC 探针因 `SET autocommit` 未实现失败；使用测试器相同会话参数重跑差分，但默认 JDBC 连接本身仍未修复。参考 MO 的建库影响行数与 INT precision 也与本地不同。
- 开发中一次直接 prepare 探针因 MO 返回 1064 退出，后改为采集错误并完成对照；一次 `cargo test` / `make build` 因漏引 `bad` 编译失败，修正后重跑通过。
- 镜像没有源码 revision 标签，与固定源码提交是否同版仍 Unverified。初始 COM_STMT_PREPARE metadata 是占位，部分 prepared 执行错误会被协议库包装为 1105；标识符大小写、完整 SQL/目录/权限、向量函数及 ANN、业务迁移和资源收益仍未验证，不能替换 MO。

### 2026-11-10 — 目录查询及本地替换阶段安排

#### Added / Changed

- Rust 目录读取新增 `DESC`/`DESCRIBE`/`EXPLAIN table`、无过滤 `SHOW [FULL] COLUMNS` 与 `SHOW CREATE TABLE` 子集；复用会话当前事务视图，返回已有表类型、主键、自增、NULL 和列顺序；未知库/表显式报错。
- SHOW CREATE 按核对的 MO 源码格式构造已支持的表定义；Rust 回归覆盖生成 DDL 重新建表、事务内读取和重启，真实 MySQL 驱动覆盖普通和预处理查询。不增加依赖、不改变 ABI 或磁盘格式。
- 在现有路线图按本地容器替换安排目标基线、客户端/目录、业务 SQL/事务与权限、向量融合、迁移/回退及资源验收。只读确认目标容器使用 4.2.8、linux/arm64 和 digest `sha256:eec6cee1ab0d1ddaa5c81cbc9d79ef6a59ecf13f2b5835631ef3b03ee6822fc6`；镜像无 OCI 源码 revision 标签，与回归源码提交是否同版未验证。
- 同步 ADR、兼容矩阵、代码职责、README、原始回归记录与可移植证据，刷新每文件行数清单。

#### Validation / Limitations

- `make check` 通过：16 个 Rust SQL 集成测试、3 个 Rust 单元测试、6 个 Python 报告测试、fmt/Clippy、Go race/vet、真实驱动及三个 SQL/native 强杀边界。
- 固定原始用例前后：auto_increment 320→323/607，array 683→684/1272，vector 203→203/974，varchar 35→35/113，dml/show/show.test 68→68/189；按文件与完整 SQL 多重集比较无旧成功项丢失。五组均返回 1，分别有 284/588/769/78/121 条不一致，忽略 0/0/2/0/0，异常均 0；工具预备/清理错误 1/1/5/1/1。未重跑全套 72 个领域。
- auto_increment_columns.sql 的首处差异从 SHOW CREATE 推进至重复键错误文本，array.sql 从 DESC 推进至 `SET save_query_result`。show.test 第 236 行的数据值匹配但字段元数据不同：原始结果要求 JDBC CHAR，而当前返回 VARCHAR；MO 当前源码目录将 attname 定义为 VARCHAR，尚需固定参考实例核实，不能仅依据历史结果推断目标行为。
- 首次尝试回放的 `dml/show/show.sql` 不存在，命令返回 1 且未运行 case；改用真实 `dml/show/show.test` 后分别完成新旧二进制回放并如实报告失败。
- 当前目录保存小写标识符，无法还原 MO 原始大小写；过滤/EXTENDED、指定列的 DESC、非 NULL 默认值、索引、视图、完整 metadata 和权限均未对齐。SHOW CREATE 未输出表级自增起始值/当前水位，不是备份或迁移方案。
- 未启动参考 MO 做实时差分，没有业务迁移、故障注入或资源收益结论；现有 MO 容器和数据未改动，仍不可替换。

### 2026-11-10 — VARCHAR、读取门禁及原始回归增量

#### Added / Fixed

- VARCHAR(1..65535) 及无长度默认 65535；Rust 按 Unicode 标量计数，保留中文/emoji/组合字符、空串、尾空格和 NULL，超长返回 1406/22001，INSERT/UPDATE 批次语义失败保持原子性。
- 值复用 Cell::Text，schema 增加 Varchar(n)，Go 只编码类型；ABI 1.4、能力位 31。沿用源码核对的 MO VAR_STRING/u32::MAX 长度元数据路径，空结果及二进制执行保留类型，C 结构/值标签不变；无新增依赖。
- 首次 VARCHAR DDL 与目录同事务将最低读取版本提升至 v4，既有 v1/v2/v3 可读、不重写行，后续向量/自增建表和删表不降级。无自增 v4 不创建序号文件；已有自增身份及文件仍必须匹配，部分/全部身份丢失拒绝。
- 新增独立 VARCHAR Rust/真实驱动验收文件；仅将两组 SQL 测试实际共用的临时引擎 Fixture 放入 common，保留既有测试用例。三个 SQL/native 强杀边界纳入 VARCHAR 值与恢复后的约束。
- 新增 ADR 0005、可移植回归/读取实验证据；同步能力矩阵、原生契约、架构/代码组织、README/路线图和每文件规模清单。

#### Validation / Limitations

- `make check` 通过：15 个 Rust SQL 集成测试、3 个 Rust 单元测试、6 个 Python 报告测试、fmt/Clippy、跨语言构建、Go race/vet、真实驱动及三个 SQL/native 强杀边界。
- 原始 case/result 和工具摘要不变：varchar 12→35/113（+23）、auto_increment 223→320/607（+97）、array 609→683/1272（+74）、vector 203→203/974；文件＋完整 SQL 多重集比较无旧成功项丢失。
- 四组均 failed、命令返回 1；不一致分别 78/287/589/769，忽略 0/0/0/2，异常均 0。预备/清理工具错误分别 1/1/1/5；无漏文件、未执行文件、超时或报告解析异常。未重跑全套 72 领域，不能用历史全套统计代表当前二进制。
- 最终二进制 SHA-256：`cb3ddebb5bc569f99a7034a000a494c969503af1effebcca0f2d2ff3aa6b344d`。独立旧/新服务＋mysql CLI 验证旧 v3 数据读取、v4 升级、向量/序号保留、回滚/重开、超长拒绝、旧版拒绝和删表不降级；无自增 v4 单文件重开通过。仅使用临时目录/随机端口和合成数据，未改现有 MO 或上游用例。
- 原始 VARCHAR 首处差异是混合类型运算；自增列用例的 VARCHAR 建表已匹配，下一处为 SHOW CREATE。VARCHAR(0)、显式字符集/排序规则、长度单位、字符串主键、隐式数字转换、CAST/LIKE/字符串函数及非 NULL 默认值仍有 Gap。MO 部分 cast 错误为 1105，本地超长错误为 1406/22001，错误契约未对齐；初始 prepare metadata 缺口保留。
- 仍缺完整 SQL/类型、向量函数/ANN、租户/权限、业务迁移及资源收益证据。两个自增文件必须一起保留，不能识别同身份旧序号快照回退；未验证短写/满盘/mid-fsync/断电、Linux/远端 CI 或 native sanitizer。当前不能替换本机 MO 容器。

### 2026-11-10 — 自增序号、生成键及原始回归推进

#### Added / Fixed

- signed INT/BIGINT AUTO_INCREMENT，支持多个自增列、默认起始值/表级起始值、VALUES()、省略列、NULL/零值生成，以及显式正负值。按 MO 返回最后一列的最后生成值，非 MySQL 首个值。
- Rust 会话 LAST_INSERT_ID()、OK packet 生成键，覆盖文本/预处理插入和向量列组合；失败语句不更新会话值，回滚不恢复旧值。主键等值定位也使用当前会话上下文，避免 LAST_INSERT_ID() 被错误折叠成零。
- sequences.rs 独立持久序号：按需打开的 redb sidecar（512 KiB cache），序号先自主提交，业务回滚/断连/失败批次/重启/强杀不重发；表对象 ID 不重用，删除/重建不串号，无新增依赖。
- 最低读取格式 v3 与序号文件身份绑定，缺失、错配、未知序号格式或损坏文件拒绝打开；首次成功自增 DDL 才提升主库版本，VECF64 DDL 改为单调升级，防止 v3 被降回 v2。
- ABI 1.3 增加 reply.insert_id、能力 bit 3，当前能力位 15；Go 校验最低版本及全部必需能力。C 布局与所有权协议不变。
- ADR 0004、兼容矩阵、原生契约、架构/目录/README/路线图、原始回归及可移植证据同步更新；每文件行数清单刷新。

#### Validation / Limitations

- 最终 `make check` 通过：13 个 Rust SQL 集成测试、原生契约、6 个报告测试、Rust fmt/Clippy、Go race/vet；真实驱动验证生成键/会话隔离/预处理向量，三个 SQL/native 强杀边界验证序号不重发。
- 原始 case/result 和测试器摘要保持相同：auto_increment 50→223/607（+173）、vector 149→203/974（+54）、array 599→609/1272（+10），按文件＋完整 SQL 多重集比较无旧成功项丢失。三组仍失败（384/769/663 条不一致，忽略 0/2/0，异常均 0）；预备租户清理仍有 1/5/1 条工具错误。命令均返回 1，未重跑全套 72 领域。
- 最终二进制 SHA-256 为 `32e8fd5f95316bb454a6dcc49ba83e1017681577d57d7dee92aa7fdf73ca8d58`。首轮 `445f87cc…` 结果相同，之后补齐源码确认的“负数过滤批内候选空洞”路径及测试，并重新执行完整门禁和三组回归；最终报告不混用中间二进制。
- 真实旧/新服务＋mysql CLI：旧版创建 v2 → 新版保留向量并启用自增 → 回滚消耗序号 → 旧版拒绝 v3 → 新版重启继续发号 → 删表后旧版仍拒绝，通过。仅使用临时端口/目录和合成数据，未改现有 MO 或上游用例。
- 首次基线命令的 LABEL 与预先冻结二进制目录重名，FileExistsError；改用独立 LABEL 后成功完成基线，失败尝试不计 SQL 统计。
- 序号与主库是两个文件，必须整体保留；没有在线备份/复制能力，身份检查不能发现同身份旧快照回退。失败 DDL 可留孤儿序号对象，当前不回收；每批同步提交的成本尚无吞吐/资源收益证据。
- 其他整数类型、更新自增列、NO_AUTO_VALUE_ON_ZERO、超过 parser u32 的表起始值、MO 预分配边界影响的混合批次、完整错误/metadata 尚有 Gap；VARCHAR/日期、完整向量函数/ANN、多租户/权限等仍缺失。
- 未验证短写/满盘/mid-fsync/断电、Linux/远端 CI/native sanitizer 或真实业务迁移。不能替换本机 MO 容器。

### 2026-11-10 — VECF64、向量类型链路与原始回归增量

#### Added / Fixed

- VECF64(1..4096) 持久列、向量 CAST、vector_dims、l2_distance_sq；f64 列/原生参数不经过 f32，混合向量按较宽类型计算，保留 NULL/维度/有限值和溢出检查。
- 向量 MySQL 输出使用元素位宽、最短 fixed notation 与逗号空格，修正此前直接返回 JSON 的格式差异。编码展开后重新检查 4 MiB wire 预算，错误走协议转换。
- ABI 1.2 新增 vector64 值，能力位为 7；Go 校验最低版本和必需能力。C 结构/释放与原有值类型不变。
- 逐位存储回读实验发现默认 JSON 解析损失 2 ULP；kernel/bridge 启用现有 serde_json 的 float_roundtrip，补充固定种子位模式/极值/次正规数/负零和真实 C 请求回归，无新增依赖包。
- 首次 VECF64 DDL 与目录同事务提升最低读取版本到 v2；v1 数据可继续读取、不改写，失败 DDL 不提升，删表/重开不降级，旧 alpha 拒绝打开。
- 更新 ADR、兼容矩阵、接口、目录、README、路线图、原始回归报告及可移植增量证据，刷新每文件行数清单。

#### Validation / Limitations

- `make check` 通过：10 个 Rust SQL 集成测试、原生契约、6 个报告测试、Rust 格式/Clippy、Go race/vet/真实驱动、f32/f64 三边界 SQL 进程强杀恢复；未改动现有 MO 容器或上游 case/result。
- 相同输入/工具下，array 542→599/1272（+57），vector 147→149/974（+2）；成功 SQL 多重集无减少。两组仍失败，分别 673/823 条不一致，忽略 0/2，异常均为 0，预备租户操作仍有错误；本轮未重跑全套 72 领域。
- 真实旧/新二进制 + mysql CLI：旧版写 v1 → 新版读取/写 f64 → 旧版以 unsupported storage format 拒绝 → 新版重开/删表后旧版仍拒绝，通过；这不是通用迁移工具，也没有验证 MO 磁盘格式。
- 新测试首次 `cargo test --locked -p mors-kernel --test local_sql` 因缺少 ReadableDatabase trait 导入编译失败；补齐后通过。之后定向 `f64_vector_elements_roundtrip_bit_exactly_across_storage` 确实发现精度失败；启用 float_roundtrip 后定向及完整门禁通过，最终二进制重新回放 array/vector 原始用例。
- AUTO_INCREMENT、VARCHAR/日期等类型、DESC、向量算术/其他函数、ANN 与租户/权限仍为 Gap；MO 的完整类型推导/浮点舍入和 65535 维上限未对齐。距离累加溢出显式拒绝；没有新增依赖或性能收益声明。
- 未验证满盘、短写、mid-fsync、断电、Linux/远端 CI 或真实业务切换。v2 自有目录不能回退到旧 alpha；本机 MO 仍不可替换。

### 2026-11-10 — MO 原始用例回归与基础兼容修复

#### Added / Fixed

- 固定官方 mo-tester 版本，直接复用 1009 个原始 SQL/test 及结果文件；保留会话、等待、metadata、排序/正则、预期错误及上游 issue/skip 规则。
- 单范围回放和全套分领域隔离运行器，冻结服务二进制、独立临时端口/数据、超时、输入/工具/产物摘要、原始失败明细、文件级第一处差异及可移植 JSON。
- JDBC 初始化所需的 Rust 只读系统变量，明确当前配置；未知变量及未实现 SET 继续报错。
- 原子 DROP DATABASE，删除行及目录；当前库删除后返回无选库状态；内建 default 暂不能删，显式事务内 DDL 继续拒绝。
- 无主键表采用内部行标识，保留重复行、不增加可见主键；覆盖 CRUD、NULL、批次语义失败原子性、回滚、重启追加与强杀恢复。
- 官方测试器唯一比较补丁：列数不等时返回不相等，防止 metadata 越界中止；Java 独立回归验证，没有削弱比较。
- 6 个 Python 报告回归测试；零执行、漏文件、重复文件、汇总不一致、全忽略、异常和超时均不能误报通过。新增 Make 入口、回归记录、来源说明、能力矩阵和每文件规模清单。

#### Validation / Limitations

- 全套 72 个领域/1009 个文件/96,302 条语句：5,544 通过、24,706 不一致、1,179 上游忽略、64,873 异常或未执行，整体失败；649 个文件没有语句比较，不能宣称全量 SQL 已跑通。
- 固定相同输入和工具的 70 个公共领域：无主键表修复使通过数从 4,079 增至 5,541（+1,462），异常和忽略未减少。新版另补两个仅含 test 的目录，避免混用不同分母。
- 向量原始用例 147/974 通过、825 不一致、2 忽略；AUTO_INCREMENT、VECF64、常用类型、完整向量函数/索引仍有明确缺口。
- dataXtest 原始 SQL 从 5/7 到 7/7；预备 DROP ACCOUNT 仍不支持，整体保留 blocked。认证失败后的连接阻塞单列，不能当成独立 SQL 缺陷或通过项。
- 首轮 JDBC/编码配置、官方结果路径替换、空 outfiles、metadata 越界均有实际失败记录并修正；这些失败没有混入正式能力统计。详见 docs/mo-regression.md。
- `make check`、测试器准备/Java metadata 回归通过；进程强杀覆盖新增无主键行及确认提交后的删库恢复。未测短写/满盘/mid-fsync/断电/升级，不作生产耐久性结论。
- 回归使用固定源码的结果文件，未启动参考 MO 做实时差分；没有修改现有 MO 容器、数据或端口。旧磁盘格式不兼容目标不变，仍不可替代本地 MO。

### 2026-11-10 — 本地 SQL/事务/精确向量服务与文件工程标准

#### Added

- `mors serve`：独立 loopback 端口、必需环境密码、单身份 MySQL 接入、8 连接准入、超时和信号关闭。
- Rust SQL 子集：建库/切库/SHOW、整数主键表、CRUD、WHERE/投影/排序/LIMIT、NULL、参数化执行和精确 i64。
- redb 4.5.0 正式本地事务：8 MiB cache、Immediate durability、目录/行/主键同提交、格式 v1、目录独占。
- VECF32 与精确 L2 查询、维度/有限值检查，向量与行统一提交、回滚和恢复。
- ABI 1.1 有界 JSON 请求/整批响应、整数句柄、显式释放、独立取消、会话关闭回滚和父子生命周期。
- Rust SQL、真实 MySQL 驱动、认证拒绝、prepared 二进制结果、并发关闭、SQL/native 三个边界强杀恢复、损坏头/未知格式拒绝测试。
- 独立 mysql CLI 服务实验与原始结果；仅使用合成数据和临时目录/端口。
- `make inventory` 每代码文件物理行数、职责/依赖图与规模复查标准；语言边界和内核直接模块依赖环纳入 `make check`。
- ADR 0003，更新架构、代码组织、原生接口、替代矩阵、README、依赖来源与路线图。

#### Changed / Fixed

- 正式能力位从 0 到 3（本地 SQL/精确向量子集），stage 从 architecture 到 local-alpha；不代表 MO 完整兼容。
- 主键整数等值谓词直接定位 redb；LIMIT 0 校验后返回，避免全表扫描/表达式求值。
- 先完整校验有界写集合再应用，重复键等语义失败不留半条语句；存储失败停用引擎，commit 错误标记结果未知。
- 真实参数引号/反斜杠测试首次失败：原实现绑定后重新解析 canonical SQL 会误拒绝参数。改为先检查 AST 形状、后绑定，测试通过；文本不作为 SQL 重新执行。
- 修正协议库处理 QUIT/read error 后已清空连接造成的重复关闭 panic；保留畸形协议隔离。
- Clippy 首轮因 6 处可合并分支失败，按诊断修正后通过。
- Rust archive/ABI 头文件摘要纳入 cgo 编译缓存键，防止 Go 缓存复用旧原生内核；测试禁用结果缓存，不清空用户全局构建缓存。
- 按用户更新的工程规则，行数/文件数/diff 仅作人工提示，不设统一硬上限，不作为质量目标或验收依据；共同维护事务/资源生命周期的代码优先放在一起，不机械拆分或压行。

#### Validation / Limitations

- 本地 `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、独立 mysql CLI 实验、每文件清单/边界检查通过；Rust 格式/Clippy/测试、跨语言构建、Go race/vet、真实驱动/恢复测试及版本输出纳入门禁。
- SQL 路径部分修改/提交前/确认提交后进程强杀、正常重启、损坏头和格式版本拒绝通过；不包含 mid-fsync、短写/满盘/fsync 故障或断电，尚不能作生产耐久性验收。
- 独立 mysql CLI 9.7.1 建表、事务回滚、向量排序返回 0/5。3 秒空服务样本 RSS 13,744 → 10,096 KiB、CPU time 未增长到采样精度；不是同功能 MO 对比或资源峰值结论。
- 已确认本机运行镜像为 matrixorigin/matrixone:4.2.8；未改变其服务、端口或数据，参考源码 SHA 保持独立记录。
- 已知 Gap：部分 prepared 执行错误被协议库包装为 1105、prepared 初始 metadata、握手事务标志、完整 SQL/类型/目录、权限/多租户、ANN/全文、Arrow 流/全局预算、复杂查询和集群。
- 仍不能替代 MO；没有业务切换、迁移/回退验收、全量 MO 差分或完整服务性能收益证明。Linux/远端 CI、native sanitizer 尚未验证。

### 2026-11-10 — 可执行组件实验与向量优先验证

#### Added

- `make experiments`：隔离的 Go/Rust 批量调用、原生取消/释放、上游前端依赖图、存储和向量实验运行器。
- redb 4.5.0 COW 与 bundled SQLite 3.54.1 WAL 转账、回滚、读快照、SIGKILL 恢复、损坏文件头拒绝及静止进程资源采样。
- USearch 2.26.6 Rust binding：128 维 L2 精确基线、HNSW 召回/租户过滤、保存重载、删除重插和维度校验。
- redb MVCC 与向量版本候选组合：旧/新快照、更新删除、未提交及回滚索引条目过滤。
- 固定合成负载、源码 SHA-256、3 次重复测量与原始 JSON；实测见 `experiments/README.md`。
- CI 实验步骤与结果 artifact；实验依赖和许可证说明。

#### Changed

- 依据两种组件均通过进程强杀恢复，撤销“本地必须先自研 WAL”，优先复用组件持久提交和恢复。
- 向量选型前移到 P1：强选择性过滤不能仅在全局 top-k 后处理，需比较精确扫描与过滤 ANN 的代价及召回。
- 将目录规划收敛为已有文件与下一条纵向路径的职责，不预先列出几十个自研模块文件。
- 实验仅通过 feature/build tag 启用，正式 `mors version`、ABI major 和能力位不变。

#### Validation / Limitations

- 本地 macOS arm64：`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make check` 通过。
- 每组件 15 次、合计 30 次提交前后 SIGKILL 恢复通过，逐项校验 10,000 个账户；不包含提交 I/O 中途或断电。
- 32 次已进入 Rust 的操作均取消成功，另验证关闭活跃操作时先取消再释放及 Go race 检查。
- 10,000 × 128 维实验中，无过滤 HNSW ef=64 召回 70%，ef=256 召回 95%；1% 租户过滤时全局 top-k 后过滤召回约 2%，结果明确记录未达目标的配置。
- 开发中的 rusqlite u64 编译失败、未用 import 的 Clippy 失败均已修复并重跑通过，详见实验记录。
- actionlint 1.7.12、50 处本地文档链接及源码 hash 校验通过；Apple `nm` 存在 LLVM bitcode 版本不匹配，改用 C 链接探针确认默认库不含实验求和入口。
- 没有 SQL 服务、业务数据库切换、MO SQL 差分、向量持久化原子性/恢复协议、集群实验或完整服务资源收益证明；远端 CI 和 native sanitizer 未验证。

### 2026-11-10 — MO 复用与 CN/TN/LogService 拓扑评估

#### Added

- 源码评估报告：区分客户端切换、源码复用、数据迁移与旧节点混跑，列出可抽取资产及需要 Rust 实现/适配的模块。
- 核对 CN 的事务/锁/Logtail 与快照路径，TN 的 TAE/提交/存储配置，LogService 的 WAL/Raft/租约和 HAKeeper 职责。
- 借鉴 DuckDB、TiKV、Neon、DataFusion 与 raft-rs 的官方设计资料，形成 ADR 0002。

#### Changed

- 本地保持单进程、进程内调用与本地 WAL；集群优先评估分片存储和复制日志共同部署，独立共享日志保留为需测量证明的云端候选。
- 补充跨分片事务协调、集群 placement/epoch 和副本应用位点的规划 owner；不创建空实现或新运行依赖。
- 修正架构图的目录持久化依赖为经过事务；明确客户端协议与 Rust 内部集群传输边界。
- 同步架构、目录规划、路线图、能力矩阵及文档入口。

#### Validation / Limitations

- 已在固定 MO 参考 SHA 核对相关调用方、owner 与配置分支；行业资料于 2026-11-10 查阅，来源链接附在报告中。
- 本地 macOS arm64：`make check` 通过，验证仍仅覆盖原有跨语言构建与版本接口。
- 11 份 Markdown 的 38 处本地链接/锚点、13 处固定 SHA 源码路径/行号及 `git diff --check` 检查通过。
- 本轮仅架构评估；没有源码搬迁、数据库新能力、分布式实现、数据迁移或性能对比。协议/存储/共识库均未定案，原有远端 CI 验证缺口仍保留。

### 2026-11-10 — 架构基线与跨语言构建骨架

#### Added

- 创建 `fangyuan468/matrixone-rs` 私有仓库。
- 明确最终目标：替代 MO 的对外能力；Go 应用层、Rust 完整数据库内核。
- 架构、目录及文件职责、原生接口、能力矩阵、实施阶段与 ADR 文档。
- 固定 MO 参考提交 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`。
- 两个 Rust crate：`mors-kernel`、`mors-bridge`；Go 的唯一原生适配包 `internal/kernel`。
- C ABI 版本、内核版本和能力标识查询；`mors version` 命令。
- Rust 格式、Clippy、测试、Go race/vet 与跨语言链接检查；Linux/macOS CI 配置。
- Apache-2.0 许可证、来源说明和仓库开发规则。

#### Changed

- 设计定位从“兼容 MO 内部实现”收敛为“外部能力对齐、内部独立设计”。
- 按用户要求先交付架构；早期未完成的 SQL/存储草稿不纳入提交。

#### Validation

- 本地 macOS arm64：`make check` 通过，Go 能调用 Rust 静态库并读取 ABI/版本。
- 固定工具链后的首次 `make check` 因并行触发 rustup 安装冲突失败；串行恢复工具链后完整复验通过。
- `rustup toolchain install 1.97.1 --profile minimal --component rustfmt --component clippy` 完成工具链恢复，但附带自更新因缺少 `rustup-init` 返回 1；之后已实际运行 Cargo 与完整构建确认可用，未调整全局配置。
- 9 份 Markdown 文档中的 27 处本地链接/锚点检查通过；仅 `internal/kernel` 使用 cgo。
- 版本输出 `stage=architecture`、`feature_bits=0`，不声明数据库能力。
- `git diff --cached --check` 首次发现末尾空行，修正后通过。
- `actionlint v1.7.12` 检查 CI 工作流通过；仅作为开发验证工具，未加入项目运行依赖。
- [首次远端 CI](https://github.com/fangyuan468/matrixone-rs/actions/runs/42763813532) 对提交 `bf745be` 返回 `startup_failure`，没有 job 或 check-run 日志；GitHub CLI 提示可能是工作流问题，但 API 未给出具体错误，错误页读取超时，根因为 **Unverified**。Linux/macOS 远端构建均未执行，不能声明跨平台验证通过。

#### Limitations / Compatibility

- 尚未实现数据库服务、SQL、认证授权、事务、存储、索引或 MO 迁移工具。
- 当前不能替代 MO，未测量数据库性能、内存或 CPU 收益。
- C ABI v1 当前仅三个只读查询函数；未来查询接口仍是设计草案。
- Arrow、SQL parser、执行器、存储引擎和共识组件均未引入运行时依赖。
# Data Branch CREATE TABLE (in progress)

- Added the bounded same-database `DATA BRANCH CREATE TABLE dst FROM src` path with independent target and internal protection copies, table-ID edges, and format v81 validation. Explicit transactions, disabled autocommit, prepared statements, non-administrators, advanced syntax, non-primary-key tables and foreign keys are rejected. MO's branch quota and catalog projections, diff, merge, PITR and protection reclamation remain unsupported.
- Validation: RocksDB targeted SQL and snapshot regression tests, protected-base/version checks, injected failures and process kills at three creation stages, and a private-loopback MySQL client/restart probe passed. `make check` and inventory are blocked by existing dependency cycles; full storage durability and power-loss recovery are not certified. Detailed evidence is in the task RESULT.md.

### 2026-11-27 — 列式 SQL 私有写集分片候选

- Added：列式事务批次同步溢写、跨片段保存点及读己之写；SQL 发布逐批归并末态，事务结束清理已知片段。
- Changed：点查、扫描和列批查询按私有写集覆盖快照，存在私有行时批查询暂不裁剪块；私有键构造下沉公共缓冲模块。
- Validation：真实 RocksDB 列相关定向回归及提交前强杀重开测试通过；65,540 行 LOCAL 导入在提交和重开后通过计数及点查。完整检查以本轮验收日志为准。
- Limitations：归并和点查可能重复扫描片段，片段身份有上限；崩溃孤儿不自动回收，满盘与真实断电未验证。

### 2026-11-27 — 列式自增、主键更新与 DDL 边界候选

- Added/Fixed：候选列式表使用现有自治序列支持自增主键；主键更新先暂存旧行删除，再检查并写入新身份，列式 ALTER 和索引 DDL 明确拒绝；TRUNCATE 重建自增序列。
- Validation：真实 RocksDB 列引擎回归 128 项通过、1 项忽略；make inventory、fmt、严格 Clippy 和完整 make check 通过。workspace 1,335 项通过、58 项按既有条件忽略，详细日志见本轮协调目录。
- Limitations：事务回滚允许序列空号；多表列式变更、二级索引、外键及完整故障恢复未声明支持。

### 2026-11-27 — 列式普通二级索引候选（第十三轮）

- Added：列式表接入普通、唯一、复合和前缀二级索引，复用原 RocksDB 索引键与事务；支持冷热行和事务私有片段回填、DML 唯一性及索引维护。
- Fixed：列式 DROP、DROP DATABASE 与 TRUNCATE 同事务清理索引，并保留旧快照可见性；整数等值条件可选择二级索引并通过列视图回表及复验。
- Validation：真实 RocksDB SQL 定向测试覆盖 Sysbench 表、封存、保存点、溢写、LOAD、跨会话 RC/RR、失败回滚、前缀、生命周期与重开；进程强杀及完整门禁结果见本轮交付记录。
- Limitations：JOIN 和其他条件仍走扫描；非整型或复合主键的索引回表当前扫描列视图，语句写入和回填受既有预算限制；全文、向量及外键不支持，真实断电和满盘未验证。

### 2026-11-27 — 列式冷块多谓词与主键前缀裁剪候选

- Added：普通行扫描、聚合和 JOIN 批探测下推已证明安全的多类型统计条件，复合主键前缀按封存块排序键范围裁剪。
- Fixed：合取项均须证明无错误后才下推，保留现有各执行路径的 AND 报错行为；热增量和私有插入独立读取，私有更新或删除时保守扫描。
- Validation：真实 RocksDB SQL 定向测试及项目门禁的结果见本轮协调目录。
- Limitations：不能精确编码的转换及存在未知或可能报错合取项时保守回退；存在私有更新或删除时不裁剪冷块；未声明性能收益或完整持久恢复。

### 2026-11-28 — 批次按需空值位图（续跑候选）

- Changed：行存派生批次向量采用按需空值位图，并维持原 JSON 与 packed 编码；有符号整型过滤和 JOIN 直接读取位图。MCOL 固定列直接解码避免构造中间列值。
- Validation：具体测试及门禁结果见 round-16b `compact-batch-v2/RESULT.md`，尚未通过的项目不视为已验证。
- Limitations：后续定宽 DATE/DECIMAL 向量执行与 Format 86 块级批量导入见文首第十七轮合流条目。

### 2026-12-12 — 显式事务创建带普通索引的列存表

- Fixed 显式事务建表的整数单键准入限制，对整数和 VARCHAR 组成的主键及普通非唯一索引复用已有原子目录和索引写入路径。
- Validation Linux 定向 8/8，Darwin 普通构建真实驱动完成原始 MOI 首表、两连接事务可见性、重复键、回滚、提交和 SQL 服务强杀重开。其余诊断和未清点范围见[差分记录](compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)。

- Fixed 同一建表路径现可创建普通唯一索引、默认自增列及隐式行标识表。保留外键和特殊索引等既有拒绝边界。
- Validation 第二批普通构建双连接重放了第一批事务记录并通过服务强杀重开。复合唯一冲突的语句原子性、无显式主键的重复值和默认自增首号与固定 MO 的 SQL 观测匹配。make inventory 记录 645 个代码文件。[复验记录](compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

- Added 显式事务的新表可声明默认分词的内联全文索引。第三候选的 MATCH 对更新前后和回滚的观测与固定 MO 相同，两个 local-dev 空库均越过第 83 张全文表。
- Changed 第四候选扩展 CHAR 复合键及同数据库内默认动作的表级外键，复用列存键编码、父键绑定和行约束检查。固定 MO、前一候选及每个业务定义的依据见[逐项证据](compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)。

### 2026-12-12 — MOI 正规初始化与重复列诊断

- Fixed：显式事务接受 CHAR 主键列及绑定到同一数据库已可见父表的默认外键；单项 ADD COLUMN 命中已有列时，在授权核对后返回重复列诊断。
- Validation：固定 MO 和第四候选均从空库完成 226 表、290 配置行的正规初始化；第四候选通过 Linux 事务建表专项 11/11，进程强杀后重开读回。真实业务的下一处阻塞为重复列诊断。第四版固定官方套件 72 域均有汇总，1,009 份原件中 206 份通过，7 份上游忽略。[三项验收和逐项证据](compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

### 2026-12-12 — MOI 租户全文表

- Fixed 显式事务可创建带内联 ngram 全文索引的新表。私有目录、写入、更新、MATCH、提交与回滚沿用现有引擎路径。
- Validation 固定 MO 与第六候选对真实租户第 46 张表的中英文检索输出一致。第六候选通过 13 项 Linux 专项、Go race 与 vet，账户组件重连读回 200 张表。第五版 local-dev 已通过系统空库初始化、HTTP 就绪和数据库强杀后重开。第五版官方 1,009 份原件仍有差异，另有三份原件在两版单跑中仍出现成功行变化。[分批证据](compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

- Validation 第六候选在 local-dev 完成强杀重开、合成用户正规登录、工作区创建及列表读回。工作区权限判定返回 503。4.2.8 对照读回 200 张租户表，立即重启 MOI 时注册进程租约失败。第六版固定套件 206 份通过、567 份失败、228 份异常、1 份未执行、7 份上游忽略。[八域与实测边界](compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

- Validation 4.2.8 空库对照已完成权限判定、知识库元数据读写与工作流发布。第六候选在这三个入口均返回 503，并在各自请求窗口记录未实现 SQL 表达式。原版库重开后等旧进程租约失效，真实租户删除并读回不存在。[分项结果](compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

### 2026-12-12 — 固定 MO 正则谓词及 MOI 使用记录

- Added 增加 `REGEXP`、`RLIKE`、否定谓词和 `REG_MATCH`、`NOT_REG_MATCH` 入口，支持在角色键转换前用 CASE 过滤无效值。
- Validation Linux 正则专项 9/9。七份固定原件比第六候选多匹配 130 条，原有 317 条通过均保留。非法模式诊断、否定原件一项字段差异、两个既有替换函数差异仍开放。[原例明细](compatibility/results/2026-12-12-moi-bootstrap/seventh-regexp-delta.tsv) · [MOI 使用记录](compatibility/results/2026-12-12-moi-bootstrap/moi-business-status.md)

### 2026-12-12 — 列存对象校验与点写实验

主干采用对象校验修复。下述 VARCHAR 点写实验在 MOI 上仍出现约 6 秒长尾，独立候选的结果留作后续归因。

- Fixed 在缓存命中时核对对象文件的实际头部、尾部与所选列目录项，覆盖相同 inode、长度及时间戳下的损坏。旧版 v1 目录和 v2 格式的读写契约沿用既有实现。
- 实验候选中的列存表按单列 VARCHAR 主键和字符串字面量等值更新、删除时复用主键访问路径。通过剩余条件的记录继续走原有写入、索引维护、约束与事务提交路径。
- Validation [同驱动 SQL、业务入口和已知限制](compatibility/results/2026-12-12-moi-bootstrap/point-dml-comparison.md)。
- Validation 第九候选在真实 MOI 上恢复了当前工作区权限和知识库基础记录读写。语义模型创建仍为 500，工作流发布未达标。[逐请求与性能](compatibility/results/2026-12-12-moi-bootstrap/moi-business-status.md)

### 2026-12-22 — C-09.1a typed batch codec 契约

- **Added** 固定版本化 typed column batch 的测试 codec 边界、Rust/Go golden bytes 和非法帧拒绝测试。
- **Validation** 覆盖头部、长度、sequence、NULL bitmap、定长列、错误 UTF-8 和资源上限。生产 SQL 路由、JSON 通道、ABI 和存储均未改变。
- **Limitations** 本轮没有性能收益结论，schema/decimal/temporal/vector/status 完整 golden fixture 和生产 SELECT 接入留待下一刀。

### 2026-12-22 — C-09.1a codec 补修完成

- **Fixed** Rust/Go 共同读取版本化二进制 golden fixture，补齐 NULL-aware batch、变长列、Vector/Vector64、STATUS、ERROR 和非法帧拒绝边界。
- **Validation** Docker Rust/Go 窄测、`make check-docker`、inventory、Python unittest 和 diff 检查均通过。
- **Limitations** typed batch 仍未接入默认 JSON SQL 路径，没有 ABI 变更和性能收益结论。

### 2026-12-22 — C-09.1a semantic codec closure

- **Fixed** Rust and Go now decode shared typed-batch fixtures into structured semantic results and compare NULL positions, values, vectors, STATUS and ERROR fields.
- **Validation** Both language narrow suites consume the same legal and illegal fixture files.
- **Limitations** This remains codec-only. Default SQL stays JSON and C-09.1b negotiation/SELECT integration is pending.
### 2026-12-23 — C-09.2 typed prepared SELECT 窄接入

- Added：新增 `Session.ExecutePreparedTyped`，复用 plain typed SELECT 的参数转换、取消、pending fetch、Reply 状态和 token 生命周期。prepare 阶段继续使用 JSON，prepared execution 使用 `prepare: false`、`prepared_execution: true`、`result_format: "typed_batch"`。
- Validation：覆盖整数、NULL、文本/VARCHAR、JSON、JSON/typed Reply hash 对照、多帧 frame 顺序和 sequence、prepare/执行错误 code 与 SQLSTATE、typed DML 和 boolean 无副作用、失败 pending 清理、JSON/typed 格式隔离、fetch 中取消、连接关闭清理及 session 重用。默认 JSON、MySQL 网关协议、ABI 和 capability bit 未改变。
- Limitations：非 NULL boolean、UInt、Float、Decimal、日期时间、Binary、Vector、其他未列 Cell 类型以及 ERROR typed frame 仍未接入。本轮没有性能收益结论。
