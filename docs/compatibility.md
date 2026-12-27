# MO 替代能力矩阵

> [架构现状](architecture.md) · [开发路线](roadmap.md) · [证据口径](#基线与证据口径) · [最终替代判定](#最终替代判定)。以下各批记录仅适用于所列版本和用例。旧阶段编号、旧存储布局和当时的未提交候选不代表当前主线。

<a id="e14-row-any"></a>

**E-14.1 多列量化比较（`0e84457c`，独立验收通过）。** 同宽行值支持六种常规比较及 ANY、SOME、ALL 和外层 NOT。对齐固定 MO 的逐列绑定、三值逻辑及字典序。本次验收限于 SELECT 的投影与 WHERE，涵盖独立和相关右侧子查询、聚合和 UNION。受测 UPDATE 量化子查询在修前和修后均返回 1235/0A000，未写入。行 IN 与 ANY/ALL 按实际展开后的投影位置校验各列类型，支持限定和非限定星号与字面 NULL 混用。[ADR 0197](adr/0197-unify-vector-executor-p3c1.md#多列量化比较e-141)记录类型、NULL 与资源规则。

三种 MySQL 入口通过 96 组多列、48 组标量、18 组含 NULL 的投影和 4 组混合符号查询。固定 MO 四份子查询原例共 1,333 条，匹配从 1,276 增至 1,287，含 8 条合法查询和 3 条宽度错误的修正。余下 8 条差异、38 条忽略保持不变。前后回放均退出 1，定版无异常，未见新增回归。

<a id="e14-logtail"></a>

**E-14.2 本地提交可见进度（`d12be4fe`，应用增强，独立验收通过）。** `mo_logtail_applied_time()` 返回适配 MOI 的零参 VARCHAR。在同一数据库历史中，普通查询、SQL PREPARE 和二进制预处理按执行时的本地发布位置采样。未知提交或辅助写同步结果不明时返回存储错误。既有 RR 的表读点保持原语义。函数不提供跨实例位置或墙钟值。[ADR 0212](adr/0212-local-logtail-admission.md)记录契约和证据边界。

直接 SET 和标量子查询可把本次采样保存到会话变量，提交后再次赋值才更新。准备 SET 仍报 1235/0A000。真实 MOI 事务组件在读已提交和可重复读下各完成 10 轮提交后采样、跨连接等待和回滚。两组并发检查合计 144 次提交可见、36 次回滚不可见，正常重开和确认提交后强杀重开均未见水位回退。

固定 MO f964de9b 无该函数原例，4.2.9 三入口实测 20105/HY000。本项新增 MO 匹配为零。相邻 `set/set_transaction.sql` 修前修后回放均退出 1，1 条匹配、3 条既有差异，4 条原始响应逐条一致。

<a id="e14-upsert-lock"></a>

**E-14.3 跨表写准入（`b3360321`，独立验收通过）。** READ COMMITTED 下，符合[单表条件](adr/0174-local-row-locks.md#e-143-自动提交-upsert-与缺表-drop)的自动提交 VALUES UPSERT 可在另一张表持有行锁时发布状态。目标须有主键、无外键依赖，语句不含子查询。单目标缺表 `DROP TABLE IF EXISTS` 和已有持久表的普通 `CREATE TABLE IF NOT EXISTS` 可在[限定范围](adr/0174-local-row-locks.md#e-143-已有表的幂等建表)内经当前视图和授权复核后完成空操作。临时对象、重映射、保存点和原生写事务等沿用原路径。三个 MySQL 入口覆盖绑定参数、回读、同表冲突、真实建删表、回滚及准备后撤权。

固定 MO 4.2.9 的三组异表并发对照通过。原版系统核对在持有和释放版本行锁时均完成。五份固定 MO 原例的 428 个协议命令和响应与基点相同。330 项中 288 项匹配，保留 33 项差异、8 项忽略和 1 项异常。另测重复键实际更新，固定镜像返回影响行数 2，mors 按 ADR 0127 返回 1。

<a id="e14-for-share"></a>

**E-14.4 工作区列表共享锁定读（`6bad68a7`，独立验收通过）。** READ COMMITTED 下，具有声明主键的持久单表可用带过滤、排序和参数的顶层 FOR SHARE。多个读者共持同键，冲突写入或 FOR UPDATE 等待，醒来按当前授权、表身份和可见数据重新求值。有限的物理键追踪使用现有事务预算。RR 执行、无物理身份的来源及其他锁语法仍明确拒绝。[ADR 0203](adr/0203-service-repeatable-read.md#rc-的-select-for-share)

固定源码 f964de9b 的查询规划只处理 FOR UPDATE。正式 4.2.9 镜像的普通三入口共享读为行为对照。镜像在共享升独占时的 7 项显式事务、4 项自动提交冲突异常单独记录，依据相同显式事务探针的 MySQL 8.0.46 对照保留独占冲突语义。三入口均验证了 1,024 个键可锁，超限报 1037/HY001 后能重试。三份固定 MO 原例的 990 条协议命令及响应与修前一致。745 项中 678 项匹配，保留 29 项差异和 38 项忽略。

<a id="e14-charset"></a>

**E-14.5 显式文本列二进制排序配对（`45dd00f0`，独立验收通过）。** CREATE TABLE 和 CREATE TEMPORARY TABLE 的 CHAR、VARCHAR 及现有四种 TEXT 拼写可在类型后、其他列属性前声明一个相邻的字符集及二进制排序配对。支持 ascii/ascii_bin、utf8/utf8_bin、utf8mb4/utf8mb4_bin，名称大小写不敏感。范围比较、键和排序按 UTF-8 字节处理，目录输出 utf8/utf8_bin。单项、重复、冲突和非文本声明继续显式拒绝。ALTER 和带显式列定义的 CTAS 的范围保持原限制。[ADR 0213](adr/0213-binary-column-declarations.md)

三种入口的 36 次分页及四种 TEXT 的读写与固定 MO 4.2.9 一致。固定原例 243 项中 212 匹配、31 项差异，288 条协议命令和回包与修前相同。部分越界声明在固定版可建表，mors 仍拒绝。重复键的 SQLSTATE 为 HY000，固定版为 23000。带限定名的非法声明均遭拒绝，错误码或 SQLSTATE 仍有差异。

<a id="e14-recovery"></a>

**E-14.6 工作流恢复短期读点（`37e9ca7b`，独立验收通过）。** 系统管理员用 `mo_ctl('cn','GetSnapshot','')` 取已确认提交的读点。后续连接用同一 `MO_TS` 读取持久表，覆盖单表、内连接、左连接、索引、聚合和分页。同名重建的对象与旧点隔离。最多 64 个读点共用最长 15 分钟的窗口，可能提前淘汰。窗口到期后须等在途读者释放和维护线程尝试回收，繁忙时可能暂时无法取点。重启后旧点失效。跨进程唯一性依赖时钟和随机分量。[ADR 0214](adr/0214-short-lived-read-points.md)

固定 MO 的时间戳库能逐字还原三入口的 15 个样本。两种隔离级别下，工作流恢复的数据访问代码能跨连接分页和关联读取，更新后旧点保持原值。每次准备和执行都检查当前授权。任一历史来源命中启用的角色规则时，三入口均拒绝 `1235/0A000`。普通读仍应用规则。

五份固定原例相对 `45dd00f0` 保持 98 匹配、26 差异。214 条命令仅 20 条 `JSON_UNQUOTE` 响应的类型改为与 MO 一致的 VARCHAR，值未变。单独对照返修前后，角色规则原例 136 条均匹配。工作区字段来源标签及 `version_offset` 标志仍与 MO 不同。部分取点参数和同名重建的读取在固定版成功，mors 显式拒绝。

<a id="e14-tenant-start"></a>

**E-14.7 显式事务建表的自增起点（`adfc8f25`，独立验收通过）。** 原有显式事务建表支持范围内的持久表可使用表级 `AUTO_INCREMENT`，包括跨 `u32` 的宽起点。非零表选项优先，零和省略沿用建表会话的起点。目录和业务行在事务提交时对外可见，撤销建表后可重建并从指定起点分配，重开后已提交的表续号。[ADR 0141](adr/0141-auto-increment-create-start.md#e-147-显式事务建表)

READ COMMITTED 和 REPEATABLE READ 下，三入口的四种起点共 24 组均通过回滚、重建、提交可见和重启续号检查。另测事务中强杀恢复，已提交的表和行保留，未提交的表和行不可见。原版工作流模板数据访问代码的首号为 1099511627776，重启后为 1099511627777。

固定 MO 的自增与预处理事务三份原例共 698 项匹配。保留 10 条既有差异，涉及越界字面量、文件导入及后续空结果、自增列默认值诊断。修前修后 812 条命令的服务端响应逐字相同。

<a id="e14-json-distinct"></a>

**E-14.8 非数字 JSON 的 SELECT DISTINCT（2026-12-27，独立验收通过）。** 在现有单表、普通连接、聚合和派生来源的投影去重范围内，支持 SQL NULL 和非数字 JSON 键。对象键序与等价转义按内容归一，保留首个输入值、JSON 类型、数组顺序、字符串大小写与尾空格。键中含数字（含嵌套）在执行期报 `1235/0A000`。准备和 `LIMIT 0` 仍检查列和类型。按已有规则拒绝 JSON 的 GROUP BY、聚合 DISTINCT、排序、极值和集合去重。[ADR 0104](adr/0104-select-distinct.md#e-148-select-distinct-的非数字-json-键)

原版默认模型列表在固定 MO 和 `b95977c8` 上 8 组结果相同。三入口验证预处理参数、事务自读、回滚、撤权和失败原子性。独立跨批测试从 4,399 行中过滤掉含数字的一行，得到 2,199 个唯一值，重开后一致。内核计数另证实分区溢写、取消及资源释放。部分整数字段、COUNT 宽度和标志、JSON_EXTRACT 字符集与固定 MO 有既有差异。重复主键返回 `1062/HY000`，固定 MO 同例为 `1062/23000`。

固定 MO 的 `distinct.sql`、`json_type.sql`、`func_json_array.sql` 修前修后均为 215 项匹配、70 项差异、1 项超时、2 项跳过。百万行写入在两边均超出 6 秒，后续连接查询均缺预期行。385 条协议命令中两条请求和一条错误回显的临时资源目录名变化，未见新增回归。

<a id="e14-zero-time"></a>

**E-14.9 全零日期时间比较（`ab023acb`，独立验收通过）。** DATE、DATETIME 和 TIMESTAMP 与规范全零文本比较时，文本按目标类型转换成 SQL NULL。覆盖等值、不等值、范围、IN 列表、BETWEEN 与条件分支。识别规范日期、空格或 T 连接的完整日期时间、紧凑写法及全零小数。显式 CAST 的结果保留目标时间类型，直接写入报 `1366/HY000`。两版客户端驱动各 405 项绑定对照与固定 MO 一致。去除首尾空白后仍限制为 64 字节，固定 MO 还接受部分更长输入。非法 DATE 比较、非法 TIMESTAMP 转换、时间范围下限和部分字段标志仍有差异。混合时间与文本的 IN 子查询、NULL 安全等号未覆盖。[ADR 0085](adr/0085-datetime-columns.md#全零文本的日期时间转换)

<a id="e14-moi"></a>

**MOI 本机隔离空库（知识库和语义规则已回读，作业运行未通过）。** 应用固定为 `0ca93b2a`，使用临时配置和合成账号，关闭外部模型目录。通过应用自带的 Astra 注册测试夹具注册两个系统包，未验证外部服务。用户中心在 `45dd00f0` 已通过 47 张表首建和重开、注册、登录、修改中文姓名及重启回读。

`37e9ca7b` 上 Studio 登录和工作区列表可用，创建租户时因工作流模板的起点失败并回滚。`adfc8f25` 上独立调用原版建表流程，95 张系统表和 275 张租户表首建、重开均无缺失。应用首启和重启后用户中心与 MOI 均就绪。真实浏览器登录后，默认工作区和手动新建工作区均成功，两个工作区均跳过默认资源初始化。手动创建返回 202，工作流保存返回 200。重启后重新登录，工作区与工作流的标识分别保持一致，能打开工作流列表和编辑器。示例节点目录返回 404，工作流运行未验。

在同一套合成模型元数据和 `embed_text` 允许名单下，`adfc8f25` 查询系统默认模型报 `1235/0A000`，空知识库创建返回 500。`b95977c8` 创建知识库和导入一条业务规则均返回 201。重启 mors、用户中心和 MOI，重新登录后工作区、知识库、语义规则、内置 JQ 工作流的标识保持一致，规则正文和编辑器节点可回读。仅使用回环端点元数据，未验外部模型推理。

`b95977c8` 提交 JQ 作业返回 200，此后工作流列表因全零时间比较报 `20301/HY000`，HTTP 500。`ab023acb` 在空库启用用户中心原生服务账号，提交前工作流作业总数和活跃数均为 0。提交后和重启后，工作流列表与详情均返回 200，作业总数及活跃数均为 1。作业列表与详情指向同一实例。汇总时间和作业更新时间分别与运行状态表和执行记录一致。重新登录还能读回工作区、知识库和语义规则。

作业仍停在就绪。运行身份请求返回 200，调度日志中的实例与页面一致，`MarkCaseRunning` 的 UPDATE 因 EXISTS 子查询报 `1235/0A000`。未验证作业完成、时长及输出。管理员 SET ROLE 探测仍失败，应用关闭行列权限能力。目录发现受 JSON 转文本限制。另见引导文件、资源列表、启动死锁、示例数据源及外部依赖告警。整体替代尚未放行，后续顺序见[路线图](roadmap.md#阶段接续)。

**C-08.3 单整数等值关联（2026-12-26，独立验收通过）。** [存在性集合](adr/0210-correlated-exists.md)沿用原 SQL 范围。Verified 限于[专项报告](benchmarks/c083-correlated-exists.md)的正反例和 SF1。真实 MySQL 直查、SQL PREPARE 和二进制预处理覆盖重复、NULL、有符号边界、事务自读、回滚和授权。缺少内表权限时直查和两种准备均返回 20101/HY000。

固定 MO f964de9b 的 subquery 目录四份原例在修前和候选均为 1,276 匹配、19 差异、38 忽略、0 异常。无新增匹配、增强、缺陷修正或回归。Gap 包含 subquery-with-exists.sql 第 210 行分组 HAVING 关联和第 275 行 DECIMAL 与 BOOL 乘法的错误差异。两项均未转为成功，忽略项未验证。

<a id="d13a-cosine"></a>

**D-13a 余弦距离（2026-12-26，独立验收通过）。** [ADR 0211](adr/0211-scaled-cosine.md)记录固定 MO f964de9b 的四组错序。F32 的 1e20、1e-30 和 F64 的 1e200、1e-200 与查询同向时距离为零，精算与 IVFFlat 均应将其排在斜向向量之前。四组单列为已确认的 MO 缺陷修正。零向量距离为 1，相似度仍报 20101/HY000。历史分桶保留，有限探测仍可能漏召回。

在 C-08.3 基线 `e140d13d` 和 D-13a 候选上重放原输入。候选普通查询、SQL PREPARE 和二进制预处理在原始 51 条查询上返回值、列名与类型一致。合成补测覆盖训练、写入回读、失败原子性、回滚、NULL 及错误阶段。内核计数验证索引候选解码、强制精算、分桶及权限拒绝。固定版官方原例 9 份逐条对照，前后均为 1,242 条匹配、290 条既有差异、42 条官方忽略、0 条异常。未忽略项的实际读回无变化。四组缺陷修正独立登记，无新增匹配、增强或回归。

**M-01 单组 COUNT(DISTINCT)（2026-12-26）。** [HashAggregate](adr/0078-bounded-grouped-aggregation.md) 在同一查询预算内对去重键分区溢写。固定 MO f964de9b、DuckDB 2.0.1 和 mors 对单组 32,768、32,769、65,536 个不同整数计数一致。分区递归深度、内存和临时空间仍有限，不能完成时返回资源错误。未扩大多参数 COUNT 或其他 DISTINCT 聚合的支持范围。

在 512 字节测试配额下，8 个不同整数从 8 行扩展到 8,192 行，连续重复、交错重复和换序的溢写记录均为 147 字节。两个组的宽文本混合计数从 8 行扩展到 4,096 行，均写入 32,920 字节。统计不含文件头。分区截断返回 1105/HY000，原会话可重试。相同键仍须读盘核对，未评估吞吐量变化。

同一普通 release 上，MySQL 普通查询、SQL PREPARE、二进制预处理的结果和列元数据一致。按[历史基线](benchmarks/m01-mo-baseline.md)固定的原始输入与比较器逐文件重跑，以下计数仅覆盖本次两份文件，未改写历史全量数字。

| 文件 | 匹配（修前 → 修后） | 新匹配行 | 仍有差异的行 | 忽略行 |
|---|---|---|---|---|
| func_aggr_avg.test | 169 → 171 | 203、208 | 172、217、232、243 | 229 |
| func_aggr_count.test | 184 → 186 | 245、248 | 158、251 | 无 |

四处均由 1037/HY001 变为一行 (1, 65536)，其中 208、248 为 M-01 登记的回退。其余差异涉及相关列、DECIMAL 转换、无符号算术、嵌套聚合和元组错误，逐句预期与实际均未变。另有八条 EXPLAIN ANALYZE 仅执行时间不同。两份均无异常、无新增回归，未登记增强或 MO 缺陷修正。

**D-12b HNSW（设计审计，未接入）。** [ADR 0209](adr/0209-hnsw-correctness-first-design.md) 要求候选与基表使用同一授权快照，回表重算 SQL 距离。未改变建索引拒绝、精确查询或 IVFFlat 行为，未新增匹配。

**D-12a HNSW（2026-12-25，未接入）。** [固定服务取证](adr/0208-hnsw-contract-audit.md)覆盖三入口、双会话和正常重启。MO 实测存在准备期错误差异、异步漏读和旧快照距离不一致。mors 的建索引拒绝和无索引精确查询已复核，不计作 HNSW 匹配。

**D-12 HNSW（2026-12-25，未接入）。** [ADR 0208](adr/0208-hnsw-contract-audit.md) 记录基线 `794b9e78` 的三入口实测。简单 USING HNSW 返回 1235/0A000，带 M 或 ASYNC 的样例返回 1064/HY000，预处理在准备期拒绝。无索引距离查询可执行。固定 MO 仅核对源码与原例预期，未计入匹配。

<a id="d11c-ivfflat"></a>

**D-11c IVFFlat 回填预算（2026-12-25，部分验证）。** [ADR 0207](adr/0207-ivfflat-training-publication.md) 记录事务和实例两级计费。工作区不足可在 16 MiB 或 10 万非空行之前返回 1037/HY001。显式事务仍需按业务意图回滚先前操作。实测 F32/F64、空表写入、取消、检查点错误、回滚与重启。未增加自动重训、在线重建、并行写入或 HNSW，未改 MO 匹配统计。

<a id="d11b-ivfflat"></a>

**D-11b IVFFlat 取消（2026-12-25，部分验证）。** [ADR 0207](adr/0207-ivfflat-training-publication.md) 记录每 64 项的检查边界和成功路径对照。冻结样本 3 次 TCP 断连后，竞争写者重试成功耗时从 225–231 ms 降至 3.66–3.93 ms。原连接关闭，内核主动取消返回 1317/70100 后可继续读写。两种列宽的回填、查询字段、资源错误和重启结果保持一致。未承诺固定时延、自动重训、在线重建或并行写入。

<a id="d11a-ivfflat"></a>

**D-11a IVFFlat（2026-12-25，部分验证）。** 基线 `f7835831`，Linux arm64 服务，显式 REPEATABLE READ。[审计与复验方法](adr/0207-ivfflat-training-publication.md)列出 30 组同库重启与独立落盘核对。以下为合成数据结果，未计入固定 MO 匹配。

| 场景 | 实测 | 能力边界 |
|---|---|---|
| 训练 | 两种列宽、LISTS=4，空表建索引后写到 9 个非空值仍无质心。已有 4 个非空值再建可分簇。10001 个值时尾部离群值入索引，未改变质心 | 无自动训练。分批写至 100001 条后可读，但重新回填报 1037/HY001。事务内先 DROP 再建失败，须整体回滚以保留原索引 |
| 漂移与过滤 | 跨簇移动后单簇 Recall@8 从 8/8 降至 0/8。该样本探测两簇恢复 8/8，但过滤后只取到 64/128 行 | 原质心不变。全簇也没有 NULL 条目，未保证并列顺序和任意数据召回 |
| 取消 | 训练内发 COM_QUIT，客户端收到 EOF 后仍采到约 233–242 ms 的训练活动。内核会话独立取消报 1317/70100，可继续读写。重启无半成品 | 原 TCP 会话已关闭，无错误包。未给出最坏取消时延 |
| 发布与并发 | 同事务 DROP 后 CREATE，旧 RR 仍读旧候选，提交后新读者见新候选。首次建索引期间另一事务可暂存 DELETE，提交超时。已有索引时同一 DELETE 在语句阶段超时 | 仅验证阻塞式替换。无在线 REINDEX 或该场景的并行写入承诺 |

<a id="d11-ivfflat"></a>

**D-11 IVFFlat（2026-12-25，部分验证）。** [ADR 0153](adr/0153-transactional-ivfflat.md) 记录精确回退与固定 MO 函数匹配依据。以 `164b8414` 为修前基线，复验 `b31ed46f`。依据 `crates/kernel/src/ivfflat.rs` 与[集成测试](../crates/kernel/tests/integration/ivfflat.rs)。

| 场景 | 已实现或本轮修正 | 缺失或待核实 |
|---|---|---|
| 空表后写入与回填 | 非 NULL 数小于 LISTS 时用默认簇 1，足量时在当前视图采样训练。最多回填 10 万个非空向量，行键与向量按列宽合计不超过 16 MiB | 缺少写入达到阈值后的自动训练。与 MO 抽样、质心逐值等价待核实 |
| 增删改与漂移 | 按现有质心维护条目和定位，包含跨簇更新与 NULL 转换 | 缺少漂移触发的重训和在线重建发布，未量化长期召回 |
| 过滤与探测 | pre 小键集（≤100）按定位读取，大集合按簇过滤。post 有界取候选后复验，force 精确执行。会话 probe_limit 默认 5 | 有限探测与后过滤可能不足 K，未实现完整 auto 策略 |
| 精确回退 | 修正 ROUND 包装排序及别名，当前读和历史读保留 SQL 的 NULL 顺序。直接距离仍可命中索引 | 未扩展其他函数的索引匹配，未测回退开销 |
| 并发、回滚与恢复 | 写事务自读、旧读快照、提交和回滚、重启及故障注入已有覆盖。REPEATABLE READ 下两事务写不同主键，第二个写者超时（1205/HY000）并回滚，等首个提交或回滚后重试成功。直接距离和 ROUND 查询均在重启后核对 | 未支持该场景并行写入，重建交错和断电恢复待核实 |
| 取消 | 单测覆盖预置取消的扫描。直接距离与 ROUND 排序分别验证 TCP 正常断开与连接重置。未提交更新回滚，旧快照写入报 1235/0A000，重开事务后在 2 秒内写成功，再回滚并重启核对 | 训练内循环取消延迟和重建中断待核实 |

在独立空库运行以下 SQL，把 probe_limit 改为 2 再查询一次。

```sql
CREATE TABLE vt(id INT PRIMARY KEY, v VECF32(1));
INSERT INTO vt VALUES (1,'[1]'),(2,'[10]'),(3,NULL);
CREATE INDEX vi USING ivfflat ON vt(v) LISTS=2;
SET probe_limit=1;
SELECT id, round(l2_distance(v,'[0]'),1) AS d FROM vt ORDER BY d LIMIT 3;
```

- 固定 MO `f964de9b`（Linux ARM64，二进制 SHA-256 前缀 `88643898`）与修后 mors 均返回 `(3,NULL),(1,1),(2,10)`，与无索引参照一致。修前 mors 分别只返回 id `[1]`、`[1,2]`。直接按 L2 排序仍分别返回 `[1]`、`[1,2]`。两端的 id 列 flags 分别为 0、32896，修前已有此差异。
- mors 的普通查询、SQL PREPARE 和二进制预处理各执行 19 组，另用向量占位符复验。行值和所测列元数据在三个入口一致，维度错均在执行期报 20101/HY000。固定 MO 仅对照上述核心查询。解码计数见 `derived_topk_probes_only_when_executed`，真实客户端记录见工作树 `target/d11/{fixed,wire-before,wire-after,bind-after,retry-before,retry,disconnect,concurrent,cancel}.log` 和同名 `.exit`。旧版 concurrent 和 cancel 的退出 2 已复现，不能作为通过证据。
- [七份原例回放](mo-regression.md#2026-12-25-d-11-ivfflat-排序回退)前后均为 206 匹配、24 失败、2 忽略、0 异常。未重算全库兼容率。

**C-09.4b Rust 列批直出。** 已对照普通 SELECT、二进制预处理、SQL EXECUTE、JOIN、分组、窗口、排序、UNION、派生表、generate_series、空结果、混合类型和 4096 维向量的帧字节。该阶段单表、视图和派生表 FOR UPDATE 保留行路径，FOR SHARE 报 1235/0A000。后续支持范围见 [E-14.4](#e14-for-share)。请求保存结果时验证回读。第 2 行和跨帧第 72 行通过投影绑定 4.5 MiB 文本，+08:00 下的 JSON 与默认路径逐字节一致，写入限制不变。未扩大下列类型范围，typed ERROR 帧未接入，feature_bits 保持 31。M-01 数字不变。

**C-09.4a 网关结果传输。** 文本查询、二进制预处理对照原 JSON 路径的状态、字段和行字节，覆盖有符号和无符号整数、布尔、普通浮点、Decimal、日期时间、Binary、VARCHAR、TEXT、JSON 及定长 VECF32/VECF64。SQL PREPARE/EXECUTE 另以真实客户端核对。BLOB、CHAR、带显示精度的浮点、向量度量和归一化、动态维度、附带未编码元数据的列及超限单行保留 JSON。未广告 typed capability，未重新计算 M-01 匹配率。

**M-01 全量固定 MO 基线摸底。** 源码 `a8e6e9774bc54b059e812e8c26e9910308b11d0e`，冻结 `binary_sha256` 为 `9fcb3db7b9fcd1f15e46e2486d434d0a2d530f001476d3e7fd3d39b148faaf35`。REPEATABLE READ 下，72 域的 1,009 份原例中，域直跑 281 份通过、42 份未报告，91,072 条语句中 65,508 成功、18,944 失败、796 忽略、5,824 异常。替换 45 份隔离重跑结果后，283 份通过、42 份未报告，91,072 条语句中 69,521 成功、20,357 失败、796 忽略、398 异常。阶段 A 3a 的 8 份核心原例保持已登记计数。相对第 29 版有 5 份文件、13 条新增报差，`pessimistic_transaction` 为唯一超时域。 [报告与逐文件对照](benchmarks/m01-mo-baseline.md)

**C-09.3c 原生结果通道。** 显式 plain 和 prepared typed SELECT 支持 1–4096 维 VECF32/VECF64。以默认 JSON 结果验证完整 Reply 内容，覆盖浮点边界、0 行、全 NULL、参数化宽表、高维和首批全 NULL 的多帧结果。规范化向量、动态维度、vector_metric、BLOB、CHAR、带显示精度的浮点和 ERROR typed frame 仍未接入。验证限于原生结果通道，MySQL 网关协议与能力广告保持原样。见 [ADR 0206](adr/0206-typed-select-result-bridge.md)。

**C-09.3b 原生结果通道。** C-09.3b 的 plain 和 prepared typed SELECT 支持 Decimal（精度 1–76）、Date、DateTime、Timestamp、Time 和 Binary。保留零 scale、会话时区显示和二进制长度有无，原始字节还原为 JSON 整数数组。该阶段仍拒绝 BLOB、CHAR、带显示精度的浮点、向量与 vector_metric。

**C-09.3a 原生结果通道。** 显式 plain 与 prepared typed SELECT 新增boolean（含 NULL）、uint8/16/32/64、无显示精度的 float32/float。验证范围是与默认 JSON 的 Reply 一致性，未扩大 MySQL 协议能力。见 [ADR 0206](adr/0206-typed-select-result-bridge.md)。

**B-07 RR INSERT SELECT（Partially confirmed）。** 普通 INSERT SELECT 在有显式主键、普通或唯一索引且符合暂存准入的本租户持久表上复用事务快照和私有写集。合成回归覆盖事务复制并提交 30,000 行整数、5,000 行 1 KiB 文本和 300,002 字节 JSON 字符串。JSON 文本暂存预算按结构与重叠缓冲估算，现有事务和实例预算仍约束更大的工作集。定向测试覆盖三种 MySQL 入口、转义字符串与复合主键、复合字符串主键的冲突对照、语句失败与资源错误回滚、保存点和执行前撤权及对象重建。固定 MO 乐观 SI 的合成三连接对照中，复制使用旧快照并在提交后可见。目标临时表、共享映射、隐藏主键、外键、向量和专用索引，以及 IGNORE、REPLACE、去重更新继续受原路径约束。受影响的固定 MO 原例中，乐观隔离 198 条、写冲突 12 条、INSERT 函数 49 条匹配；悲观隔离 235 条匹配，保留一条既有未知列错误文案差异，另有 13 条上游忽略。 [事务契约](adr/0203-service-repeatable-read.md)

**B-07 服务事务隔离（Partially confirmed）。** 配置缺省为 RC。显式 RR 提供固定快照和私有写自读，乐观提交校验受影响的对象、行版本及唯一键。隔离变量别名、DEFAULT、会话和下一笔事务语法实际生效。接受 READ ONLY、READ WRITE 和一个访问模式与 RC/RR 的组合。访问模式独立于只读变量和写权限。已验证普通 MySQL 查询和两种预处理、RC 行锁持有期间的 RR 独立键提交、同键与唯一键冲突、撤权与目录变化。字符串主键和由整数、字符串组成的完整复合主键字面量等值可按键并发。长库表名的 35,000 行 RR 更新可在现有预算下提交。超过表内点锁开销阈值时，同表其他键可能等待。固定 MO 的乐观隔离与写冲突原例分别匹配 198/198、12/12。悲观隔离原例匹配 235/236，既有未知列文案差异仍在。官方 SET TRANSACTION 原例为 1/4。余下三条含 GLOBAL、重复或冲突选项、未支持隔离级别，服务返回 1235/0A000。 [事务契约与原生提升限制](adr/0203-service-repeatable-read.md)

**阶段 A 第 4 刀。** 移除执行引擎选择变量。普通查询及两种 MySQL 预处理共用列批计划的类型和结果列定义，执行按当前授权与事务视图读数据。物理算子保留索引访问、锁身份、溢写和取消契约。验证范围与明确拒绝的查询形状见 [ADR 0200](adr/0200-single-query-executor.md)。

**阶段 A 第 4 刀全文评分。** 直接 MATCH、两类预处理和 CTAS 使用 FLOAT，mors 的协议类型码为 4、宽 23。DISTINCT 按输出列去重后用隐式评分排序，显式 ORDER BY 优先。持久视图和派生来源保留未命中行及 NULL。集合分支也保留未命中行及 NULL，使用各分支的显式过滤、排序和分页。该集合写法在固定 MO 返回 20105 / HY000，按 [mors 已有语义](adr/0200-single-query-executor.md#a-4-集合分支的全文评分)验收。固定 MO 和 mors 均在绑定时用 20203 / HY000 拒绝裸 MATCH 的 CASE 条件。显式 CASE 比较、视图投影和 CTAS 见 [ADR 0200 的实测边界](adr/0200-single-query-executor.md#a-4-全文评分去重和关系读取)。

**集合混合数值。** FLOAT 与有符号或无符号的 TINYINT、SMALLINT 合并保持 FLOAT，与 MEDIUMINT、INT、BIGINT 或整数字面量合并为 DOUBLE。三种 MySQL 入口验证 16777216 和 16777217 在集合比较时保持区分。未定型 NULL 延续 mors 的类型与空值语义。固定 MO 对照见 [ADR 0200](adr/0200-single-query-executor.md#a-4-集合列的混合数值类型)。

**混合数值子查询。** FLOAT、DOUBLE 与 DECIMAL 双向比较使用 DOUBLE，可能舍入。直查、SQL EXECUTE 和二进制执行验证了 IN、NOT IN、量词、空集、NULL 和换绑。恢复主线 UPDATE 和 SET，新增支持主线报 1235 的科学计数法 IN 投影。标量整数与定点的 IN、SET 预处理仍报 1235。26 份固定回放与主线逐句无变化，范围见 [ADR 0199](adr/0199-unify-vector-executor-p3c3.md)。

**定点子查询补修。** SET 标量空集覆盖旧值为 SQL NULL，非空裸小数与显式 DECIMAL 分别读回 1.2 和 1.20。直查、SQL EXECUTE 和二进制执行验证标量重绑、关联投影、IN、ANY、ALL 和定点 UPDATE 过滤。SET 预处理和浮点变量读回仍报 1235。38 个整数 9 后接 .9 的进位单列为固定 MO 缺陷修正，详见 [ADR 0199](adr/0199-unify-vector-executor-p3c3.md)。

**阶段 A 第 3c-3 刀（实施中）。** 同名来源的关联标量分别绑定，运行时检查零行、一行和多行。关联表达式支持按依赖排序、去重和分页。量词、行值 IN 和 EXISTS 使用物理探测，保留空集和 NULL 语义。跨级依赖按作用域传递，易变结果按外行计算。受测范围见 [ADR 0199](adr/0199-unify-vector-executor-p3c3.md)。

工作树实测同名列 JOIN 的两个标量分别读取各自来源。无 LIMIT 标量在准备后新增第二条匹配记录，直查、SQL EXECUTE 和二进制执行均报 20101/HY000。清除匹配后可在同一会话继续执行。此处记录执行路径验证，尚未计入固定 MO 回放匹配。

**阶段 A 第 3c-2 刀。** 含可识别的内外列直接比较时，单层确定性关联可进入列批。候选依赖供给复用同一 SELECT 的过滤、聚合、HAVING 和每组切片；集合谓词保留 NULL 三值语义。候选覆盖、旧路径及验证范围见 [ADR 0198](adr/0198-unify-vector-executor-p3c2.md)。

阶段 A 第 3c-2 补修覆盖三个 MySQL 入口的关联标量算术与 DISTINCT 排序切片。INT 算术按 mors 的有符号 BIGINT 契约返回，包括值落在 INT 范围内的结果。直接列、专用算术重载和运行期溢出分别保留其类型与错误语义。列批已接管的 DISTINCT 查询在准备阶段解析相同的投影、排序和列身份，包括普通表的外层 DISTINCT。独立核验范围见 [ADR 0198](adr/0198-unify-vector-executor-p3c2.md#补修一的输出类型和准备绑定)。

**阶段 A 第 3c-1 刀。** 独立标量、EXISTS、IN 及单列六种常规比较的 ANY、SOME、ALL 接入列批。同一查询块中单层、单内表的等值关联支持上述结果，纯内表过滤在计数前执行。标量零行返回对应类型的 NULL，第二条匹配触发 20101 / HY000。关联键为 NULL 时没有等值候选，个别组内的 NULL 只影响该组的比较。3c-1 阶段的关联聚合、非等值关联及每组 LIMIT 沿用当时的执行能力。多来源关联 EXISTS 仍可使用有界候选键过滤。CREATE VIEW 中持久化量词表达式沿用独立限制。固定 MO 原例、保留差异和验证数据见 [ADR 0197](adr/0197-unify-vector-executor-p3c1.md)。

**分组绑定。** 普通表、视图和派生表使用同一查询块内的列和分组位置。等价括号和限定符写法具有相同结果，分组后使用的 SELECT、HAVING 和 ORDER BY 可读取已求值的键。原始问号各有独立身份。在普通查询和集合分支中，引用未分组列的独立参数表达式在 SQL 和二进制准备期报 20302 / HY000。别名或序号引用同一投影时仍可复用一个参数，按列分组后的合法运算支持重新绑定。固定 MO 在分组子查询返回 20102，部分重复参数表达式的报告参数数量亦有差异。参照实例和适用边界见 [ADR 0197](adr/0197-unify-vector-executor-p3c1.md)。

**普通分组。** 普通表、视图和派生表在直查及两种预处理共用分组绑定。支持同一来源的三级限定名、同型且安全的纯整数加减乘常量子树，以及重复写出的含易变调用的分组键。聚合后复用分组位置，独立投影和聚合参数仍各自求值。固定 MO 对本轮单独核对的 12 条限定名或常量算式写法报 1149，六条重复 SLEEP 写法正确。错误限定名按已有兼容边界处理，仅验证到同一库与来源的限定列与短写视为同一绑定。详见 [ADR 0197](adr/0197-unify-vector-executor-p3c1.md#普通分组的绑定与结果引用)。
- 普通分组可识别 CAST、条件和其他确定常量产生的同型字面量。原样 F/G 的 38 条三种入口与分层改写一致，固定 MO 原样返回 1149/HY000，分层改写成功。独立参数、会话依赖、类型差异及运行时异常继续按原绑定和执行规则处理。

分组子查询补修以 74158735 为修前对照。A1 的简单等值关联 HAVING 使用列批在准备期绑定，在执行期读取分组结果。文本与两种预处理入口均返回 (1,1)、(1,3)，固定 MO 对该形状的 1149 仍保留为差异。未分组的外层引用在准备期返回 20302/HY000。普通表、视图和派生表的标量、存在性、成员及量词表达式可按别名、位置或相同表达式分组。七种表达式覆盖恢复 51 条、补齐 12 条，按 NULL、值和频数验证。固定 MO 的抽测及 GroupBinder 拒绝属于已验证增强的依据。子查询的多行错误在执行期报告。复杂关联和已登记的 MO 原例差异仍需后续阶段处理。


**阶段 A 第 3b 刀。** 集合、表函数、派生查询、非递归 CTE 和视图进入物理计划。与固定 MO 一致拒绝 EXCEPT ALL 和 MINUS ALL（1235 / 0A000）。INTERSECT ALL 保留重复度，集合键按 NULL 等值比较。含 IVFFlat 索引的来源支持普通扫描和符合条件的向量近邻检索。视图外层支持相关标量、IN 及多列 IN。派生、集合和 CTE 绑定保留缺对象的错误码及 SQLSTATE。第二轮补修恢复相关子查询的缺列、缺别名及 GROUP BY 错误，以及标量子查询列数、无 FROM 分支和 ORDER BY 位置错误。用文本查询、SQL PREPARE 和二进制 PREPARE 对照 3a，IN 的列数规则保持独立。第三轮补修恢复嵌在标量表达式和 ORDER BY 中的本层聚合，统一分组、WHERE 聚合、函数参数、CAST 与元组宽度诊断。写入和持久视图沿用同一绑定；分组后引用原始输入行的关联求值仍显式受限。沿用现有递归 CTE 限制。集合键超出预算时显式报资源错误。见 [ADR 0196](adr/0196-unify-vector-executor-p3b.md)。

**阶段 A 第 3a 刀（Implemented）。** 普通多表 SELECT 和多表 UPDATE、DELETE 的连接读取统一使用向量化物理树。派生表、视图和子查询调用同一 JOIN 入口，主体按第 3b/3c 刀演进。已实现范围见 [ADR 0195](adr/0195-unify-vector-executor-p3a.md)。

**3a 补修的边界。** 以下反例保留主线 `65c1e8ba` 的预期。另用固定源码 `f964de9b` 的本机构建、独立空库和 REPEATABLE READ 做二进制协议及文本 SQL 对照。两边四条 JOIN 均在 PREPARE 返回一列可空 INT，列名 k、字符集 63、宽度 32、小数位 0。固定 MO 的 flags 为 0，本项目为 32896。下列差异仍未对齐。

| 场景 | 本项目的回归断言 | 固定 MO 实测 |
|---|---|---|
| 跨库同名表、临时表遮蔽 | 视图分别读 10 和 99。UPDATE 各写 1 行，错误来源值的 DELETE 均为 0 | 分别读 10 和 777。两条 UPDATE 均报 20301 / HY000，DELETE 分别为 0 和 1 |
| 派生 UNION ALL、视图派生表达式溢出 | 执行报 1264 / 22003 | 执行报 1690 / HY000 |
| generate_series 零步长 | 执行报 20101 / HY000 | 执行报 20301 / HY000 |
| generate_series(1,2,1) 等值连接 | 返回 1、2 | 返回 1、1、2、2。两侧单查均为 1、2 |

上表的错误阶段按二进制 PREPARE、EXECUTE 分开核对，普通查询另测。JOIN EXPLAIN 只绑定序列，依赖派生回退的上述两个 EXPLAIN 仍报 1235 / 0A000。无源表权限的 INVOKER 视图参与写入时，`852db609` 曾允许 UPDATE 和 DELETE 各影响 1 行，补修后在准备及执行时均拒绝，目标内容不变。证据保留在 `target/fix852/`。

**3a 补修回放。** 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`，tester `309a0ca650e0c55e90292767fd61e4976818d66d`。普通 Linux ARM64 发布构建 SHA-256 为 `bb5cc283709695c0eb5f8c0511b772b57a22c903d18fded192012d3e9e9d77e9`。逐文件独立服务，fixture 用户，REPEATABLE READ，严格比较元数据。与 `852db609` 的同配置报告和错误内容一致。共比较 794 项，751 项匹配，43 项既有差异，另有上游忽略 3 项，无异常或漏跑。

| 原始文件 | 匹配 / 实比 | 忽略 | 退出码 | 既有差异 |
|---|---:|---:|---:|---|
| join/rightjoin.sql | 16/16 | 0 | 0 | 无 |
| join/fullouterjoin.sql | 90/90 | 0 | 0 | 无 |
| join/leftjoin.sql | 56/68 | 0 | 1 | 第 23、25、27、29、31、33、35、37、129 行 EXPLAIN，第 103 行 GROUP_CONCAT 修饰符，第 113、114 行热点键保护 |
| join/markjoin.sql | 14/14 | 0 | 0 | 无 |
| dml/update/update_multiple_table.sql | 76/76 | 0 | 0 | 无 |
| dml/delete/delete_multiple_table.sql | 89/89 | 2 | 0 | 上游 #5219 |
| view/view-from-subquery.sql | 130/147 | 0 | 1 | 第 68 行起 17 项，首差为不支持派生来源的视图定义 |
| prepare/prepare_all.sql | 280/294 | 1 | 1 | 第 36 行起 14 项，上游 #7278 忽略 1 项 |

本地证据 `target/mo-regression/fix852-WKh6zNRv-*`。前三个文件的基线为 `p3a-mo-3bIEboHE-*`，其余文件由同一旧候选 `e12b777c` 补跑至 `fix852-u4R3cDjW-*`。逐行差异见 `target/fix852/release-verify.log` 和各文件的 `error.txt`。

第六十七版普通单来源视图中的条件表达式可在创建时通过全分支绑定并写入 v82 bound 定义。按持久列重绑定并核对来源权限，旧定义读取仍保持原限制。其他标量约束继续生效。见[持久绑定视图](adr/persisted-bound-views.md)。

第六十五版显式主键全整数 INSERT SELECT 满足条件时可把最多 8 个 8192 行块写入同一 MOBJ v2。受 2 MiB 分组容量与原元数据预算限制，保留逐块校验、待提交保护及重叠时刷出查重。LOAD 和恢复写入沿用单块。第六十六版已支持的 mo_ctl 命令共用 VARCHAR 返回列，沿用现有网关映射。

第六十四版无条件单表 DELETE 在自提交排他锁下对至少 4096 可见行的普通二级索引列存表可核对完整索引并重建空物理表。保留自增、授权、旧读视图和受影响行数，排除历史保护、命名快照、分支和外键等。新建 Packed 单整数等值键由 compact 标志选择可变长度，旧键维持原长度。

第六十版集合运算保留直接定点字面量精度、嵌套全 NULL 及数值布尔转换，字符一元负号先作有符号整数转换。第六十一版新建默认单整数二级键用目录选择等值编码，显式 BTREE 与旧目录沿用原编码。第六十二版重复键探测按语句复用布局。第六十三版支持会话 max_allowed_packet 的整数赋值、DEFAULT 和变量读取，保留 4 MiB 本地默认及上限。GLOBAL 写与更高有效值未开放，网络预算不随会话变量动态变更。

第五十七版普通列块对象在有界队列满、读取、发布和清理前完成同步，私有恢复保持原路径。第五十八版对事务内大批量 REPLACE 的单整数主键按最新私有行版本检查，保留删除重插和失败回滚语义。第五十九版有符号单整数主键的二级索引等值候选达到一批且不少于冷行数的 1% 时共享可见性扫描，应用 LIMIT 前恢复索引顺序。维持原候选数和字节上限。

第五十三版正式回放确认四份账号删除后的集群快照恢复、prepare_transaction、drop_table2 及 truncate_table_3、truncate_table_4 通过。第五十四版普通列存批量加载使用独占创建，进程强杀覆盖只写头部的文件。第五十五至五十六版空表自动提交序列可同时生成普通二级索引和含完整单射整数列的唯一二级索引。保留逐键冲突检查、整条语句预算、回滚和目录原子发布。历史策略、带索引 IGNORE 和非空表继续走原路径。

第五十三版对合成集合结果中的通配符投影和按序号排序保留实际列位置。重复标题下不同列的值与外连接 NULL 分开传递，去重使用完整行。第五十二版单文件验证覆盖删除账号后的集群快照及恢复到新账号，仍缺分区表和跨库外键，不扩大域通过声明。

第五十版显式事务无待写列行时可对已提交单表执行 DROP 和 TRUNCATE。同一事务内允许多次替换私有身份，丢弃旧私有行并校验被替换的已提交身份。保留历史保护、依赖与保存点限制。第五十一版仅在 SHOW TABLES 过滤订阅库视图。第五十二版管理员 SHOW ACCOUNTS 支持系统管理员按 LIKE 筛选和非系统管理员只看本账号。空间按已封存的列块编码字节统计，命名快照独占的块去重单列，不含热行、私有增量、索引、WAL、文件系统开销。系统账号无创建时间时返回 NULL。暂不支持预处理、暂停账号状态和内部指标专用列。

普通批量加载至多四个对象文件同步任务，发布或清理前等待全部退出，恢复仍单个。命名快照 SHOW CREATE TABLE 按冻结目录读取原持久表定义，保留鉴权，支持当前同名临时表遮蔽、删表重建与重开后的历史查询。旧格式及历史视图原始定义不在此范围。集合查询混合日期时间先按会话时区转换，隐式 DATETIME 目标截断至秒。混合 DECIMAL 与浮点按 DOUBLE 比较。

普通批量加载器可先持久预留至多 16 个块及对应的行身份，失败与重开不复用剩余范围。第四十六版有界 EXCEPT、MINUS、INTERSECT 和 INTERSECT ALL 使用现有分支鉴权、共同类型、NULL 等值与排序规则。右侧不同键使用 DISTINCT 内存限额，超限明确拒绝。该版本仍拒绝 EXCEPT ALL 和 MINUS ALL。

第四十二至四十四版对已绑定的纯整数序列直接投影、事务内无约束隐藏行号表的整数及常量文本追加、直接有符号整数列与整数常量的算术使用专用路径。保持逐值类型检查、溢出与 NULL 规则、取消、写集预算和事务可见性。取余仅对非零常量使用批量过滤。未扩大分区表、定点聚合或并发隔离声明。

第四十版允许外层括号 SELECT 合并内外互不冲突的排序与限行，重复子句报 1149/HY000。UNION 分支可独立声明非递归简单 SELECT 的 WITH，检查未使用声明、权限和占位符顺序，递归及重排仍拒绝。第四十一版对批量大块重叠文件同步与下一块处理，发布与恢复保持 ADR 0178 同步顺序，未改变协议与持久化格式。

第三十八版修订按 ADR 0152 对同文档、稠密整数主键、默认单文本列的新全文索引使用区间倒排与逐键例外。支持同快照按文档数评分和独立 MATCH 过滤的 COUNT(*)。异文档、NULL、主键空洞保留原路径。第三十九版仅简化无索引、无双向外键依赖的整数或文本隐藏行号 INSERT SELECT 的私有暂存，事务、权限和预算不变。仍未全量通过。

第三十五、三十六版按 ADR 0091 对新建的完整同序无前缀且类型受支持的主键等价 UNIQUE 复用主键，对新建可空 UNIQUE 排除含 NULL 的键。保留名称、权限、目录和约束，失去等价时事务内回填。旧读者拒绝新目录对象。第三十七版按 ADR 0178 复用逐项验证的连续整数块定位，非连续退回原查找。仅第三十五版正式 226 / 1009 份通过，单跑不合并计分。

第三十四版定向支持固定前后缀与单个十进制整数的嵌套 CONCAT 或 || 序列投影，并允许有界整数无损写入 BIGINT。必须通过宽度、单射性及原有目标检查。两次 50 万行字符串主键写入单跑匹配，同列唯一索引回填仍超预算。第三十三版两份全文单跑各多匹配 20 条，不能外推全域。

**[第二十九版修订正式回放](../compatibility/results/2026-12-12-official-sql/twentyninth-b-full-summary.json)** 仍为 226 份通过，134 份未报告。对第十九版净增 34 条匹配，ddl/alter.sql 有三条退化。第三十二版修订仅对达到一批且不少于冷行提示量 1% 的全文候选共用一次列扫描，按原候选顺序复验。第三十三版 WITH PARSER json 接受文本和 JSON 混排，按原文本字节或 ByteJSON 长度定位，建索引和写入均验证完整文档。非法文本的错误诊断尚未双端核准。

**序列批量写入和 JSON 分词。** 第三十版对双引号常量及 REPEAT 沿用相同的字节宽度上界和回退。单跑 3840001 行写入已匹配，索引回填仍失败。第三十一版 WITH PARSER json 支持多列原生 JSON，按索引顺序和 ByteJSON 字节偏移组合叶词元，任一 SQL NULL 跳过整行。现有 json_value 物理键保持原样，多列自然语言与短语限制不变。

**INSERT IGNORE 与全文错误。** 第二十七版只对自动提交、全列 INT、无冷块及其他索引且已证明主键单射的独立整数序列过滤可见主键，墓碑允许重插。第二十八版不改变块格式、预算或提交原子性。两版的千万行原件均未过限时。第二十九版修订后重复全文列集合及无匹配索引返回固定 MO 的 20105 / HY000。未支持 gojieba。

**大批量写入和事务可见性。** 第二十四版单跑 generate_series 56 条全匹配，三份全文原件仍有超时。第二十五版按 [ADR 0178](adr/0178-rocksdb-column-engine.md) 在格式 89 内复用追加路径。独立 delete_workspace 的两轮 8192000 行写入、限量删除、计数和回滚均匹配，故障注入的启用、注册、停用仍不支持。第二十六版复用编码缓冲区，未更改格式、校验和、可见性或恢复规则。

**单表计数执行分析。** [ADR 0078](adr/0078-bounded-grouped-aggregation.md) 限列存表、单个 COUNT(*) 或 COUNT(直接列)，支持 WHERE 和别名。非空列使用逐行计数，其他列排除 NULL。准备阶段绑定，执行阶段遵守当前视图和权限。未扩展至任意聚合、分组或连接分析。第二十三版独立 delete.test、subquery-with-in.sql 有效语句通过，func_aggr_count.test 仍有 10 条差异。派生表深度边界不变。

**文本和空值的序列写入。** 第二十四批按目标表键和投影类型判断流式准入，限制及回退见 [ADR 0178](adr/0178-rocksdb-column-engine.md)。需维护物理倒排表或普通二级索引的写入仍走原路径。第十九版正式回放结果与后续定向证据[分列](../compatibility/results/2026-12-12-official-sql/README.md)。

**UPDATE 和字符串连接（部分验证）。** 第十九版在单个写视图中复用 UPDATE 的目标表布局，十万行二级索引更新、旧键清除及重开通过。第二十批按固定 MO 解析双竖线，与 OR 同优先级、左结合，使用 CONCAT 的转换和 NULL 规则。普通单竖线保留位运算。未据此扩大其他语法和完整文件的兼容声明。

**大事务提交（定向验证）。** 单张无主键、无索引的普通整数列存表在严格追加后可剔除事务内已删除的行并保留原行号，其余删除逐行校验版本。仅限 [ADR 0178](adr/0178-rocksdb-column-engine.md) 的适用范围。格式 89、每批读写上限和 256 MiB 归并预算保持不变，未声明任意写集均可提交。

**批量删除与括号查询源（部分验证）。** 按 [ADR 0178](adr/0178-rocksdb-column-engine.md) 校验隐藏行号、事务私有片段和基表版本。单层括号 INSERT SELECT 已通过独立原件对应语句，未声明完整嵌套语法。无主键宽文本序列特例限自动提交、独立整数源、受限常量文本和全列匹配，第十六版单跑 table_func_generate_series 已 56 条匹配。第十七批对无零字节的变长排序键直接复制内容，保留零字节转义和终止符。分批估算增加隐藏列和单元格开销，实际编码和读取限额不变。

**文本时间序列（定向验证）。** 自动提交空表可流式写入三个文本字面量构成的日期时间序列，要求原值写入足够宽的 VARCHAR 且占至少一个主键位置，其他列仅 INT 常量。限制、回退与取消见 [ADR 0178](adr/0178-rocksdb-column-engine.md)。第十二版独立事务建表原件 23 条匹配，三份账号及集群快照原件仍有差异。

**无主键批量插入（定向验证）。** 自动提交时完整求出源行，再用隐藏行号区分重复值。仅覆盖达到块大小、全列赋值的普通 INT 列存表，排除额外索引、外键依赖、序列、历史策略和冲突处理。显式事务仍走原写集。首次发布提升到格式 89，若仍有未冻结代次的旧命名根则拒绝升级。[定向证据](../compatibility/results/2026-12-12-official-sql/README.md)。

**发布关系恢复（定向验证）。** [ADR 0180](adr/0180-column-named-snapshots.md) 支持列存集群快照中的发布清单、按恢复范围解绑和完整集群恢复时重建。账号恢复不将源发布转授给目标，已有订阅按实时授权判定。暂不处理集群内订阅库拓扑恢复，无法核验被授权人身份时拒绝重建。

**视图恢复和复合键写入（部分验证）。** [ADR 0180](adr/0180-column-named-snapshots.md) 限定整库、账号及集群快照恢复的视图必须由管理员创建，且只引用本库实体列存表。历史视图行读取、跨库和嵌套依赖仍拒绝。[ADR 0178](adr/0178-rocksdb-column-engine.md) 在自动提交空表、INT 全列供值和复合主键含未变序列列等条件下使用现有批量发布，继续检查重复键。尚无性能对齐结论。

**ALTER ACCOUNT（验证中）。** 支持系统管理员对普通账号执行单独的 COMMENT 或 ADMIN_NAME ... IDENTIFIED BY，支持 IF EXISTS 及账号、用户名、口令参数。应用目标租户现有口令策略和历史检查。暂停、限制、重新开放及完整授权管理尚未覆盖。见 [ADR 0016](adr/0016-internal-account-directory.md)。

**集群快照（部分实现）。** 按 [ADR 0180](adr/0180-column-named-snapshots.md) 在完整普通库中恢复同库列存外键。集群快照可定向恢复成员。完整恢复仅允许移除空闲、无额外授权状态且没有用户对象的新增账号。缺失账号需要可校验的重建材料。单表依赖、默认库外键、非空新增账号、视图及复杂权限状态仍有限制。见[交接页](archive/2026-12-17/mo-regression-handoff.md)。

**账号快照、列名及删库（开发验证中）。** V2 账号快照中的可选重建材料只覆盖初始管理员及可完整表达的授权状态。系统管理员可在源账号删除后读取快照，并恢复到新分配的租户。隐式恢复到同名新账号须校验目标数据库身份。管理员名相同且凭据不同时，拒绝带有活跃管理员会话的恢复。显式 TO 要求目标存在，目标权限与凭据保持现态。默认库用户对象、复杂安全配置、不同管理员和跨账号完整授权还原仍有差距。新建表和新增列保留声明拼写供 DESC 使用，旧记录不猜测原大小写。事务删库要求没有待发布的列存行，空暂存事务仍检查写升级和保存点。见 [ADR 0178](adr/0178-rocksdb-column-engine.md)、[ADR 0180](adr/0180-column-named-snapshots.md)。

**账号注释和私有表 DDL（部分实现）。** CREATE ACCOUNT 支持可选 OPEN 后的字符串 COMMENT。mo_catalog.mo_account 的 comments 按现有可见性读取，超长诊断尚待固定 MO 对照。事务内新建的空列存表可以追加一列，已写行、指定列位置和已发布表仍有限制。单表 DROP 和表级 utf8、utf8_bin 声明正在验证。见[分批证据](../compatibility/results/2026-12-12-official-sql/README.md)。

**事务中新表的普通索引。** 在当前事务创建的表上可建立普通或唯一索引、删除普通或唯一索引，并随建表一起回滚或提交。重复键的写入和回填诊断按固定 MO 返回 1062/HY000。早期记录中的 23000 属于历史构件。显式事务加列、全量变量查询及等待后首次冲突仍有差异。[对照方法和范围](../compatibility/results/2026-12-12-moi-vector-transaction/test-quality.md)

READ COMMITTED 下，整数主键列存表的无子查询单表文本等值锁读可锁定多个命中行。显式事务的单表 VALUES 重复键更新在有主键、普通索引、无外键依赖及无实际重映射等条件下使用表内范围。不同事务首次写入相同唯一键的冲突处理仍有差异。具体限制见 [ADR 0174](adr/0174-local-row-locks.md)。

MOI 登记原生数据库 ID 时，用 READ COMMITTED 对当前账号的新库行执行 FOR UPDATE。当前批次按库名验证异表写、同名和异名并发、未命中以及删库重建后的 ID。[逐项结果与边界](../compatibility/results/2026-12-12-moi-vector-transaction/catalog-locking-read.md)

READ COMMITTED 下，自动提交建库按租户和库名锁定。复合主键、缺省自增主键和带自动更新时间列的单表写，正在按表范围复验跨表并发、同键等待及回滚。同表异键并发和显式事务 DDL 另行登记。[本批条件、对照与缺口](../compatibility/results/2026-12-12-moi-vector-transaction/lock-scope.md)

### MOI 通过创建标记确认数据库身份

固定 MO 的普通建库语句在 `mo_catalog.mo_database.dat_createsql` 中保留内部标记，SQL 和协议预处理建库写入空串。Rust 在同一事务内记录新库 ID 和原文，区分已提交库、同名新库和回滚库。历史目录缺少创建原文时保留 NULL。真实产品读取、进程恢复及官方原件分别取证。[行为和验证范围](../compatibility/results/2026-12-12-moi-vector-transaction/database-create.md)

### MOI 工作流中的事务性向量索引（Implemented）

固定 MO 接受同一事务内建表、追加 IVFFLAT、写入及提交或回滚。新树实现初始列存目录和索引的同步发布，具体驱动验证与剩余业务缺口见[本批记录](../compatibility/results/2026-12-12-moi-vector-transaction/README.md)。

普通构件 956f0bda 在 local-dev 通过空库初始化、登录、工作区、知识库基础读写及向量 DAO 的提交和回滚。初始管理员以显式角色登录后，表授权前读取被拒，授权后可读，撤销后现有会话和重新登录都被拒。此构件在带来源注释的角色初始化上报 1235，语义模型返回 500，工作流发布超时，重启读回未通过。两连接独立表并发从 5/24 改善到 20/24，固定 MO 为 24/24；重复键更新仍阻塞无关表。28 份固定原件尚有 326 条差异和 11 条异常。[双端证据](../compatibility/results/2026-12-12-moi-vector-transaction/README.md)


**默认框架的窗口函数与混合整数。** 有界窗口可执行 COUNT、SUM、MIN、MAX、FIRST_VALUE，覆盖分区、排序同值行与 NULL。显式框架仍受限。BIGINT 与 BIGINT UNSIGNED 的加、减、乘、取余按 DECIMAL(38,0) 返回，包含超过 i64 正上限的结果。验证范围见 [ADR 0161](adr/0161-row-number-window.md) 和 [ADR 0119](adr/0119-string-expansion.md)。

**向量的二进制写入和读回。** 固定 MO `f964de9b` 与普通服务 `bea7daba…` 在两连接预处理 INSERT、事务回滚与提交、维数错 20301/HY000、BLOB 列转换、类型化 HEX、过滤后精确 Top-3 上一致。候选进程强杀重开后六行 f32/f64 字节逐位一致。原版 20 份 array/vector 文件逐语句重放的结果见[证据](../compatibility/results/2026-12-12-vector-blob.md)。常量 CAST 错误、维度上限、XC 距离和 HNSW 仍有差异。

**官方 SQL 正式门禁（主干对齐中）。** 编排已能区分领域超时日志、悲观事务用例身份与已读取的无语句文件。历史 `578cc73b…` 普通制品的受控回放仍退出 1；当前 `36af55c0…` 构建及复验状态见[缺口账本](full-capability-gaps.md#2026-12-10--主干回放的领域超时与身份阻塞)。这些编排证据没有增加产品能力的 `Verified` 计数；UDF、HNSW、DML/optimizer 执行耗时和第 5 节两道门禁仍待关闭。

**单语句执行式 SQL 注释（Implemented）。** 普通 `c6a502c4…` 通过真实网关的普通语句、预处理和 `LOAD DATA LOCAL` 路径，固定原件确认 11 个直接修复位置。后续 `09ee6a39…` 验证活跃查询的 `SQL_NO_CACHE` 修饰词、预处理和引用标识符，`tenxcloudtest.sql` 6/6。持久定义、权限语句及部分词法边界仍有独立缺口。见 [ADR 0189](adr/0189-executable-sql-comments.md)及[同件证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#可执行版本注释)。

**JSON 构造字段（Implemented）。** `JSON_ARRAY` 和 `JSON_OBJECT` 的结果字段使用字符集编号 63，保持 JSON 类型及宽度 `4294967295`。普通冻件 `d1398148…` 通过真实 MySQL 文本、预处理及二进制结果验证，五份隔离原件确认 51 处 JDBC 字段宽度恢复。JSON 提取及其他差异继续跟踪。见[同件证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#json-构造字段字符集)。

**JSON 修改函数（Implemented）。** `JSON_SET`、`JSON_INSERT` 和 `JSON_REPLACE` 支持多组简单路径及值，按参数顺序执行。修饰路径支持 `last` 和 `last-N`，通配、递归、范围和持久视图定义仍受限。独立 `main` 候选的固定 MO 原件与 Linux 集成结果待登记。见 [ADR 0159](adr/0159-json-valid-and-wildcard-paths.md#2026-12-13-json-修改函数)。

**事务私有批写（Implemented）。** 支持符合条件的无主键、无二级索引列存表直接复制整数列和独立整数序列。已启用格式 89 时，符合条件的本事务新建空表可把同租户已提交源的完整 `INT` 列投影暂存在现有列对象中，保持保存点、回滚、事务内可见性和保留表时的原子提交。兼容工作树在固定 Linux 原件两轮验证了 2,000 万行复制、计数、删表和提交；基于 `main` 的候选独立复验。含索引表批写、一般事务 DDL 与全量兼容继续单列。见 [ADR 0178](adr/0178-rocksdb-column-engine.md#2026-12-13-事务内直接-int-列复制)。

**字符串切片重载和结果列（Verified，限已测范围）。** `SUBSTRING`、`SUBSTR` 和 `MID` 区分字符串字面量与实际 TEXT、BLOB、二进制字段，准备阶段确定结果类型。TEXT 和 BLOB 结果列使用计划宽度零，沿用原存储和载荷上限。普通查询、预处理和空结果的字段元数据通过真实客户端验证；固定 MatrixOne 三份切片原件共匹配 387/387。见 [ADR 0110](adr/0110-string-slices.md)与[回放记录](../compatibility/results/2026-12-13-string-slices-linux-arm64.md)。

**中位数和按位分组聚合（Verified：目标原件）。** `MEDIAN` 支持整数、浮点和最高 38 位的受支持定点类型，跳过 NULL，支持 DISTINCT，并在分组预算内选择中位数。`BIT_AND`、`BIT_OR`、`BIT_XOR` 接受整数和等长二进制值，整数输出 `BIGINT UNSIGNED`。窗口、持久视图、角色规则、BIT 列和 DECIMAL256 中位数超出本批范围。目标原件分别通过 118/118 和 104/104（另有 6 条上游忽略）。见 [ADR 0098](adr/0098-numeric-aggregates.md)及[对照证据](../compatibility/results/2026-12-13-grouped-aggregates-linux-arm64.md)。

**分组方差与标准差（Implemented）。** 支持总体和样本聚合、别名、`DISTINCT`，以及现有逐行查询的分组、JOIN、HAVING 和 ORDER BY。普通冻件 `0e12f918…` 的 19 项固定 MO 对照通过，隔离官方回放确认 189 处改善。窗口、持久视图、角色改写、持久 BIT 类型和 DECIMAL256 单列。见 [ADR 0188](adr/0188-statistical-aggregates.md)及[同件证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#分组方差与标准差)。

**SLEEP 表达式（Implemented）。** 常规表达式支持按行等待与无符号 `TINYINT` 结果；空源和准备阶段保留无等待，客户端断连沿用会话取消。冻结普通件 `be979b34…` 通过真实客户端、专用原件 64/64、整仓 `make check` 和字节复核。另一个原件的 `SLEEP(15)` 在固定 MO 上也超过 6 秒客户端上限；正式 72 域仍失败。SQL `KILL QUERY`、`DO`、持久视图和角色规则不在本次范围内。见 [ADR 0187](adr/0187-cancellable-sleep-expression.md)和[证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#sleep-的固定-mo-对照)。

**表约束目录（Implemented）。** 冻结普通 `d462cbb3…` 的 `information_schema.table_constraints` 按当前账号和事务视图返回索引列，两轮真实客户端验证回滚、租户隔离和底层权限。`mo_cloud/information_schema.sql` 严格 8/8，新增匹配第 54 行。全系统计数仍为 0 对原件的 134；`SHOW COLUMNS` 和星号列标签仍有差异。见[批次证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#只读表约束目录)。

**安全域回放身份。** 隔离的正式域入口按 `security/password.sql` 使用 `dump` 引导身份。固定 `359e56fa…` 的两轮真实客户端和严格原件均消除原有的 140 条连接异常，保留 63 条产品差异；比较规则保持。见[安全域账本](full-capability-gaps.md#安全域原件首轮人工审阅)。

**暂存列存 UPDATE 的行血缘（Implemented）。** `4071ee13…` 将 129 个目标的来源探测从 8,385 次降至 129 次；保持原行身份、主键变更、重复键和语句回滚。索引 UPDATE 原件 148/148、metadata 34/34；大型 UPDATE 六秒时限及显式事务工作区仍有缺口。[逐项证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#暂存列存-update-的目标行血缘)。

**同表列存发布（Implemented）。** `7d6bdf42…` 将 25,000 行提交的表变更序号和热索引标记分别集中为一次写入。真实复合键提交和 16 路恢复通过；同件正式套件仍有 239 份零比较，DML、optimizer 和悲观事务的大写入 6 秒要求仍有缺口。[逐项证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#同表列存发布集中刷新目录)。

**批量主键目录读取（Implemented）。** `359e56fa…` 在同一快照复用目录，对 48 行复合键写入减少 47 次目录读取；保留逐键版本与唯一性校验、冷块和事务私有覆盖。双轮实际客户端、16 路恢复、`make check` 及普通重建逐字节核对通过；optimizer 原件保留聚簇语法差异和大写入超时。[逐项证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#批量主键查找的目录读取)。

**会话 SET 标量读取（部分验证）。** `1d21258f…` 的用户变量和已支持的三个系统变量入口复用常规查询的会话视图、角色过滤和授权。空集、单列、多行拒绝、撤权和事务可见性均有真实客户端证据；同件 `make check` 通过，正式 SQL 套件仍有三个域超时。[原件逐断言记录与剩余差异](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#set-与普通查询共用会话读取)。

**列存暂存提交。** 普通 `ecb8c8a7…` 共用有界版本索引完成净变化判断和最终发布。真实双会话验证提交可见性、回滚与重开；同件通过 `make check`、16 路 RESTORE 进程强杀和普通制品同字节审计。`metadata` 34/34；DML 自复制和 optimizer 仍有时限及独立语义差异。[已验范围与正式回放](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#暂存写集合版本索引)。

**向量热行点读（Implemented）。** 同一 RocksDB 快照复用位置、行头与载荷的点读游标。普通 `2afd088b…` 两次真实 MySQL 探针验证向量热行、DECIMAL SUM、私有更新、回滚、提交和重开；同件 `make check` 通过。旧分页聚合、官方领域超时及完整固定版兼容继续跟踪。[证据和原件结果](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#同快照的热行点读游标)。

**共享列扫描的热行载荷（Implemented）。** DML 来源查询与 optimizer 聚合复用布局层已校验的热行载荷。冻结普通候选 `b5d3ca6f…` 的真实 MySQL 过滤读取和事务回滚两次通过；RocksDB 路径覆盖快照、删除、旧索引回退和提前停止。大型 DML 写入仍有语句超过 JDBC 6 秒。同一制品的正式套件审计了 72 域和 1,009 对原件，退出 1，四域超时；独立完成的 `function` 回放证明 `udf.sql` 的零语句分类，领域仍失败。见[缺口与证据](full-capability-gaps.md#当前主干的受控回放与下一个共享机制)。

**列存 SQL 暂存提交（Implemented）。** 同一份有界暂存版本索引用于判断净变化与发布最终行。真实 RocksDB SQL 回归的六份碎片从 24 次读取降至 12 次，保存点、取消、损坏拒绝、空发布水位和重开守护通过。冻结普通候选 `ecb8c8a7…` 两次双连接提交、回滚和重开结果一致，`delete.test` 首个超时移到第 184 行；`group.test` 保留聚簇键差异，`metadata` 34/34。发布证据和未验场景见[缺口账本](full-capability-gaps.md#当前主干的受控回放与下一个共享机制)。

**同表行发布元数据（Implemented）。** 普通提交与 RESTORE 的行发布共用表级元数据：冻结候选将真实 25,000 行提交的三项读取各降至 1 次。真实客户端提交、隔离、回滚与重开通过；同件通过 `make check`、16 路 RESTORE 进程强杀和普通重建逐字节核对。正式 SQL 套件仍有三个域超时。见[批次证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#同表行发布复用元数据)。

**MySQL 字段列表命令（Implemented）。** `COM_FIELD_LIST` 使用 Rust 会话的当前库状态；无库返回 `1046/HY000`，有库返回空字段 EOF 和当前事务状态。冻结普通 `f3f36ec9…` 通过两次真实线包、ABI 15.2 混链和 `make check`。同件正式全套退出 1，三个领域超时；列目录与 `mysqlshow` 的元数据差异继续单列。见[实现边界](adr/0186-mysql-field-list.md)和[批次证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#字段列表使用当前库状态)。

**MySQL 客户端选项命令。** `COM_SET_OPTION` 的成功响应与连接标志变更已验证：选项 1 清除多语句标志，其他请求保留原值。MySQL C 客户端在两种握手请求下均可执行选项命令并继续查询。文本多语句、预处理多语句错误码和 OK 包扩展字段仍有差异。见 [ADR 0185](adr/0185-mysql-set-option.md) 和[冻结证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#com_set_option-命令)。

**全能力对齐第一批（2026-12-10）。** 固定 MO 的目录两份原文件 34/34；测试器复用内置库清单，显式 DROP 系统库仍返回 20101/HY000。`MIN(NULL)`、`MAX(NULL)` 的结果为 NULL、类型为无符号 `TINYINT`；真实客户端核对长度、标度和 `UNSIGNED`/`NUM`，`BINARY` 标志仍有差异。多表 DELETE 的原文件 89 匹配、2 官方忽略；已覆盖目标归属、逐表权限、非递归 CTE、外连接、回滚及外键级联。单目标无 `WHERE` 的默认 truncate 优化、外键拒绝诊断、大批量 INSERT 耗时和完整会话契约仍有缺口。列存自动提交的逐行发布准备已加入取消检查，已进入原生持久提交后的结果遵循现有提交分类。证据与逐项状态见[缺口账本](full-capability-gaps.md#2026-12-10-全能力对齐第一批)。

**密码策略变量展示（Implemented）。** `SHOW [SESSION|GLOBAL] VARIABLES LIKE` 支持密码校验、历史及登录限制共 12 项。当前租户的会话显示值固定于连接建立时；显式 GLOBAL 读取该租户当前已提交值。普通 `4373b74f…` 的两轮真实客户端及固定安全域的 22 条显示语句通过。通用 SHOW 变量过滤和密码写入差异继续跟踪。见 [ADR 0066](adr/0066-password-validation.md) 与[批次证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#密码策略变量复用会话和全局读视图)。

**角色语句尾随普通注释（Implemented）。** 普通 `8a0a7d56…` 接受单条角色语句末尾的 `--`、`#` 与普通块注释；两轮真实客户端验证权限、连接可用性和第二语句拒绝。安全域 123 匹配、27 差异、零异常；内部注释、可执行版本注释和严格密码诊断仍有缺口。见[同件证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#角色语句尾随普通注释)。

**MySQL 会话空闲时限。** 普通和交互连接默认 86400 秒；会话 `SET wait_timeout` 从下一次等待命令起生效，`SET interactive_timeout` 更新当前变量。`@@` 与精确 `SHOW … LIKE` 读取同一会话状态。全局持久设置、通用 SHOW 过滤及部署自定义上限仍有缺口。会话子范围已通过完整门禁、真实 MySQL 客户端差分和原文件对应断言，见 [ADR 0184](adr/0184-mysql-session-idle-timeout.md) 与[冻结证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#mysql-会话空闲时限)。

**列存 FLUSH 按名解析。** 已验证系统管理员按库、表和可选账号查找列存表，数字 ID 和普通租户拒绝保持；FLUSH 在事务内保留私有写入和回滚语义。官方 `pessimistic_transaction/flush.test` 35/35；其他文件的列定义、DATA BRANCH 前置路径以及物理封块与跨节点控制仍有缺口。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#列存-flush-按名解析)。

**暂存事务中的重复主键。** 已验证含二级索引的列存表在主键冲突时返回语句级 1062/23000，事务内先前写入可继续提交，连接及重开读回正常。官方 `atomicity_1.sql` 的提交及清理恢复。固定 MO 的乐观重复键行为和悲观 SQLSTATE 仍有差异。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#暂存事务中的重复主键)。

**索引 DDL 后的列存命名快照。** 已验证索引增删后创建快照、冷热数据历史读、重开和按冻结定义恢复二级索引与唯一约束。固定 MO 真实客户端对照一致，三份原文件均通过曾导致引擎停止的账户快照断言；历史系统目录和 `CREATE CLUSTER TABLE` 仍有差异。[结果与 16 项强杀恢复证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#索引-ddl-后的命名快照)。

**单表有序 DELETE。** `DELETE … ORDER BY … LIMIT` 复用查询排序器。在行存、列存和临时表覆盖排序取行、空值顺序、可见列序号、参数、索引与回滚。固定 MO 客户端基本用例逐字一致，DELETE 原文件第 99–100 行通过。隐藏行标识序号及非主键自增等后续差异见[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#单表有序-delete)。

**无主键列存批量 INSERT。** 普通 INSERT 直接使用本语句持久预留的新隐藏行号。定向测试覆盖回滚、提交强杀和取消；真实 MySQL 客户端核对六次自读取后数据一致。单次对照中第六轮从 9.173 秒降至 8.027 秒，官方 DELETE 原文件第 184 行仍超过客户端 6 秒预算。[对照与回放](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#新隐藏行号批量-insert)。

**相关子查询的外层谓词分组。** 相关 `NOT EXISTS` 的外层条件含 `AND (… OR …)` 时，共享的预筛选保留分组，已覆盖真假值、NULL 及有效和过期的关联行。相关聚合 `HAVING` 的既有兼容差异仍保留。

**S3B 分级启动校验、`ROW_NUMBER` 优化、`DISTINCT` 外排与单机可靠性加固。** 启动校验默认启用 `InspectMode::Fast`（检查 SQL 目录与 `.mobj` `MOBJ`/`MEND` 头尾校验和及目录边界，首读再校验列 payload 与 LZ4），将 733 MiB / 1,063 `.mobj` 块 TPC-H SF1 库冷启动就绪从 `10.148 s` 压至 `0.488 s`；同时提供 `mors verify --data DIR` 按需全量解码校验命令（同库 `9.823 s`）。`ROW_NUMBER()` 引入零分配 `estimated_row_bytes`、预绑定列槽位 `EvalSlot::Column` 与 0/1/多列单态化执行并保留 `4 MiB` 有界物化上限；`SELECT DISTINCT` 移除 `4 MiB` 硬上限，接入基于 `256 MiB` 共享 `SpillBudget` 的 32 路外部去重（支持衔接 `ORDER BY` / `LIMIT` / `OFFSET`）。显式写事务 `Transaction::Write` 语句失败/取消时同步回滚语句级 `self.logical` 锁，并在 `write.rs` 密集写循环检查取消以减少广域 DML/DDL 残留 `1205`，通过断连取消、长快照跨封存/压缩/重开与按表可达性 GC 及 `RESTORE` 强杀恢复验证。与 MO 4.2.9 的同机三轮 AB/BA 终验收与 MOI 空库联调留待 S3C 执行。

**S2C 相关子查询去关联、`HashSemi`/`HashAnti` 与 `MORS_EXEC_ENGINE` 默认 `Auto`。** 在 `PhysicalOp` 执行树接入 `HashSemi`、`HashAnti` 与基于全局 `scan_id` 作用域的相关 `EXISTS`/`NOT EXISTS`（含残余谓词）及相关标量聚合（`MIN`/`MAX`/`SUM`/`AVG` 及严格比例算术，跳过 `COUNT`/`COALESCE`/`CASE`）去关联优化；`MORS_EXEC_ENGINE` 未显式设置时默认进入 `auto`（可随时通过 `MORS_EXEC_ENGINE=legacy` 回退），单句预算上限调至 `640 MiB`（共享上限 `1280 MiB`）并将 `AggTable`、扫描流水线及编码探测路径批处理化，实现 Linux ARM64 2C4G TPC-H SF1 22/22 全量物理树执行（`18.010 s`）。`RIGHT`/`FULL OUTER JOIN`、窗口函数 `ROW_NUMBER` 优化与 `SELECT DISTINCT` 外部溢写仍留待后续切片，不支持形态保持回落 `legacy`。

**S3A OLTP 索引更新、`auto` 点查旁路与 `MORS_PAIRED_WAL` 实证收敛。** 规则二级索引等值查询与 DML 行级锁查找支持 `CHAR`/`VARCHAR`/`TEXT` 字面量等值谓词与优先唯一索引匹配，普通非唯一二级索引不阻塞自动提交主键共享行锁；`MORS_EXEC_ENGINE=auto` 下单表主键/主键前缀/二级索引等值查询回流索引路径执行（不再全表扫描）；只读不可变 `block_indexed` 代次启用有界目录缓存并透传块定位以消除重复目录扫描，同时将默认服务并发连接上限 `DefaultMaxConnections` 由 `32` 调整为 `64`（与 `MaxConnections = 64` 对齐）。可选双槽 WAL 开关已移除，写事务保持普通同步提交，不扩大事务组提交兼容宣称。

**S1.2 默认列存外键、FULLTEXT 与 IVFFLAT 接线。** 默认列存表已接入表级/列级外键（`RESTRICT`/`NO ACTION`/`CASCADE`/`SET NULL` 及跨冷热行/混合表级联写）、`FULLTEXT` 索引（`default`/`ngram`/`json_value` 与实时 posting 维护）与 `IVFFLAT` 向量索引（有/无主键建表、`CREATE INDEX ... USING ivfflat`、增删改增量维护、`TRUNCATE` 保留质心、`ALTER`/`CLONE` 重建及 Savepoint/重开一致性），均经原生事务与主数据原子提交。`CREATE TABLE ... CLONE` 携带外键、显式事务内建表/生命期 DDL 及历史保护列表的 `ALTER`/`DROP`/历史索引查询仍保持受限。

**W4 P2 S2B 通用物理算子扩展与双轨退场（按能力接入 `auto`/`vector`）。** 在既有 `PhysicalOp` 树基础上补充 `LimitOp`、`SpoolNode`（非递归 CTE/重复派生表一次物化与外排）、`LEFT JOIN`（内存与多级分片外排）、`AVG`/`COUNT(DISTINCT)`、`HAVING`、`SELECT DISTINCT`、聚合组合表达式、`ORDER BY` 隐藏列、`CASE`/`SUBSTRING`/`/`/`DATE +- INTERVAL`/`OR`/`NOT`/`BETWEEN`/`IN`/预编译常量 `LIKE`、`Text`/`Date`/`Decimal` 等值连接及无关联标量/`IN` 子查询，并退场窄 `CteShape`/`ProfitShape` 双轨；单句预算 128 MiB（进程共享 256 MiB）并保留 256 MiB 共享外排上限。仍不包含相关子查询去关联/`HashSemi`/`HashAnti`、`RIGHT`/`FULL OUTER JOIN`、窗口函数，默认 `legacy` 及不支持形态回落既有路径（不扩展既定公开 SQL 兼容宣称）。

**W4 内部诊断已删除。** `MORS_SCAN_DIAGNOSTIC`、`MORS_CTE_TELEMETRY`、`MORS_JOIN_EVENTS`、`MORS_JOIN_DIAG`、`MORS_BATCH_TELEMETRY`、`MORS_BATCH_OPERATOR_TRACE`、`MORS_JOIN_BUILD_BYTES`、`MORS_EXEC_ROUTE_TRACE` 以及对应模块已从内核移除，测试构建也不再读取。SQL 结果不因此改变。Hash Join 构建上限仍是代码中的 128 MiB。说明见 [扫描诊断](scan-diagnostic.md)。

**W4 P1-E 相关谓词测试原语。** 测试域中的 Typed 候选槽位逐行复用定长比较与三值逻辑，并与同一临时合成数据的 legacy SQL 比对；Q21 沿既有 SQL 路由执行。该原语未接入生产执行，不扩展 SQL 兼容性或性能声明；最终候选的 Linux SF1 与独立验收由调用方执行。

**W4 P1-D2 共享 CTE 候选。** `auto` 和 `vector` 对已鉴权、同一读视图中的窄 Q15 形态按 D1 声明身份执行一次类型化 producer，封存带 schema 的批次后由标量 MAX 和 supplier 等值连接独立读取；支持已绑定的整数分组键、`DECIMAL(15,2)` 金额乘积、定长日期过滤、无别名的直接列投影和直接绑定到 supplier 键的升序排序。合法重复、NULL 与并列最大值保留；超预算和取消直接报错并回收。`auto` 对未支持形态保留旧路，严格 `vector` 对已识别但无法绑定的候选报不支持；默认 `legacy`、历史读、视图、订阅、临时表、私有写及准备语句沿用原有规则。生产与消费不再通过 `MORS_EXEC_ROUTE_TRACE` 或 `MORS_BATCH_TELEMETRY` 输出，这两个开关已删除。Linux 冻结 Q15 和独立复审待调用方执行，不据合成测试声明性能收益。

**W4 P1-D1 内部声明身份。** `auto` 和 `vector` 模式的普通非递归 SELECT 在既有展开中记录声明身份和原始引用，在原读视图检查全部声明。可安全复查的声明保留实际参数绑定输入及其检查结果，相同输入复用检查得到的 schema。默认 `legacy` 使用原编译和检查流程。递归、嵌套 WITH、历史查询、角色重写、视图、CTE UPDATE 和准备语句沿用原有规则。

**W4 P1-C3 六表执行候选。** 同一读视图上完成授权及无行采样的元数据绑定后，`auto` 与 `vector` 可执行冻结 Q9 形状的六叶内连接、金额 SUM、文本与年分组排序。小订单表在可见行及重复放大上界可证明 SUM 安全时采用有界反向构建；其余继续原明细构建。仅接受能证明两条等值推导、定点金额范围和末端键唯一性的计划。瞬时语句与共享资源上限沿用 B3，资源或取消错误直接返回。冻结 SF1 的正确性和资源上界按最终提交验收。详细准入、诊断及待验证边界见 [ADR 0182](adr/0182-vectorized-execution-engine.md#p1-c3-六表路由)。

**W4 P1-C2 内部原语：** 局部测试覆盖固定子串 LIKE、YEAR 和精确 DECIMAL 表达式、文本与年分组及小结果排序。生产准入以 C3 的完整计划为准。

**W4 P1-C1 内部原语：** 定长整数 JOIN 构建和探测支持复合键、NULL 拒配与整数、定点小数、日期天数及 UTF-8 载荷。生产准入以 C3 的完整计划为准。

**历史记录 · W4 P1-B3 单表执行候选。** 当时 `MORS_EXEC_ENGINE` 默认 `auto`。已鉴权的普通列存单表可用 `auto` 或 `vector` 执行受支持的定长谓词，以及无分组的单列 DECIMAL SUM 或两列 DECIMAL 乘积 SUM。单列求和不开冷块双扫描。准备元数据、角色重写、锁定读、显式 RC 工作区和其他关系使用既有路径。未引用的会话变量不绑定为同名列；主键前缀查找由 `auto` 保留旧路由，`vector` 返回 1235。严格模式对进入该候选形状但缺少算子支持的语句返回 1235。同步存储读取期间协调者让出 CPU 许可；B3 单扫描计费上限 64 MiB、进程共享上限 128 MiB，其他执行路径与 RocksDB 缓存不计入此上限；生产配置、并行边界及验收见 [ADR 0182](adr/0182-vectorized-execution-engine.md#p1-b3-单表路由)。派生查询路由不再另写诊断事件。

对可安全局部归并的 Q6 窄 DECIMAL 乘积，存在空闲 CPU 与父账本额度时，同一快照可按相邻冷块双扫描。归并保持窗口顺序。每个扫描者最多 64 MiB，进程共享上限仍为 128 MiB。单扫描诊断采集已删除。

列 DROP 同事务将旧表头推进到空代次，命名根和其他持久根仍保护历史对象；本轮隔离 RESTORE、GC 和重开验证状态见接续报告。此前已解除绑定的旧表头不自动迁移。V2 RESTORE 使用单 native 事务 256 MiB 序列化写集上限，含提交时 history 和发布元数据；既有 SQL 事务和保存点准入规则继续适用，自治 ID 和序列预留不在此限内。定向资源拒绝验证状态见本轮报告；该上限不代表 RSS 上限，2C4G TPCH 尚未重验。

**列存命名快照 Slice 2A-2：** `CREATE SNAPSHOT` 支持表、库、账号和集群四级，`SHOW SNAPSHOTS`、逐关系历史 SELECT 和 DROP 读取同一目录。合成数据回归覆盖 6005 条未封块热行在删表后的历史计数。表级快照支持声明库中兄弟表的历史读。表级和库级快照读取其他库时返回 1235。MO 4.2.8 隔离探针在其他库历史尚在时曾读成功，这是已登记的兼容差异。V2 接入表、数据库和账号快照成员的表级恢复，列成员和列目标仅支持自动提交；列恢复可创建缺失目标库并记录身份，拒绝同名重建库、跨账号、集群快照及租户内用户视图或订阅；纯行存沿用原身份库约束，恢复身份记录暂不回收。库、账号、集群级 V2 RESTORE 已接线，验收状态见下文；基于快照建分支、历史全文和显式向量索引检索暂不支持。历史查询的结果保存按下文保存结果条款重新授权。表级恢复的故障和 SQL 服务强杀验收状态见本轮交接记录。旧 V1 行存快照沿用原单表历史读和恢复语义。见 [ADR 0180](adr/0180-column-named-snapshots.md)。

V1 直接恢复 `default` 库会被拒绝；账号和集群恢复保留当前 `default` 库及其表。旧 V1 空账号快照恢复时可预检并删除后来创建的列目标，继续沿用 V1 格式；恢复后 GC 和历史引用仍待验收。V2 的库、账号、集群范围恢复已接线并处于验收中：直接恢复 `default` 原位替换其表，账号和集群范围保留 `default`。跨范围特殊索引、视图、外键和订阅受限；完整验证及真实 SQL 服务强杀状态见交接记录，内部暂存测试不构成持久恢复能力验收。

**列存历史读原语：** 列存测试覆盖位置迁移前像、历史冷热扫描和点查、冻结私有覆盖、GC 与重开。释放根后的前像精细回收尚未实现。

**列存命名快照 Slice 2A-1c1（内部原语）：** 空列命名空间可跳过维护 GC，元数据不完整或存在未初始化列键时拒绝 GC；格式 88 支持冻结目录、命名保留根及私有差量原语和重开校验。GC 按表标记当前目录和冻结代次，提交历史目录裁剪并同步 WAL 后重新校验，再按全库可达性回收对象；活跃物理读者仍阻止 GC，其他类型的持久根保守保留其表的全部历史目录；持久下界为 watermark 与全部根水位的最小值，兼容旧 v88 读取器；存在命名根时，普通根只能登记已有普通根覆盖、当前水位或能由完整退休链证明可用的历史，已裁剪或无法证明完整的历史会被拒绝。命名根所在表的热行及仍可达块的覆盖版本仍保留；旧格式无冻结清单的命名根阻止回收。

**暂存事务提交工作区（Implemented）。** 原生重放借用暂存写集，保留原生缓冲计费和同步发布。在 32 MiB 单事务、128 MiB 实例上限及六秒客户端时限下，两轮双连接确认分批 UPDATE 38,000 行提交，45,000 行报告 1037 并完整回滚，进程强杀重开通过；更大工作区仍存在限制。见[独立冻件证据](../compatibility/results/2026-12-11-staged-commit-replay-macos-arm64.md)。

**W3A 切片 1（2026-12-03，悲观 RC + `Transaction::Staged` 延迟发布）：** 显式 RC 事务采用有界私有工作区（32 MiB/事务）与延迟原子发布；两节点/三节点写死锁由逻辑等待图检出并返回 `20701` 同时整笔回滚；自增分配取逻辑排他锁；提交准入超时/取消/回放失败保留事务供重试；向量表写入提升原生路径（保留 staged `DELETE`），已提升行存 RC 事务拒绝 `SAVEPOINT`/`ROLLBACK TO`/`RELEASE`。实例级双层锁预算、三处发布边界进程强杀及 Linux 2C4G `mixed_10_100000` 验收留待 W3A 切片 2，当前不声明完整 MO 事务兼容。见 [ADR 0154](adr/0154-transaction-access-mode.md) 和 [ADR 0181](adr/0181-single-node-pessimistic-rc.md)。

**Partially confirmed（2026-12-02，默认列存）：** Engine 集成测试覆盖表级 SELECT/INSERT 授权、撤权与重开、REFERENCE/INDEX 授权目录；本地 Parquet 导入、重复主键及唯一约束拒绝、事务回滚、正常重开、提交前后进程强杀恢复和发布前故障注入。`save_result` 覆盖两表 JOIN、结果与更新后表 JOIN、重开后重扫、撤权重扫拒绝及空结果不产生可扫结果。建表对外键、特殊索引和无主键二级索引报告各自原因。授权记录仍按租户及名称范围存储；S3 回归因沙箱监听限制未通过，真实断电、MySQL 服务及完整 MO 行为未在本次验证。

**Partially confirmed（2026-12-02，P3A 多来源相关标量聚合）：** 多普通来源相关标量聚合仅对内表等值条件连通、JOIN ON 闭合的 MIN/MAX/COUNT 尝试共享分组；SUM/AVG、算术包装和无界笛卡尔形状回退逐行路径。分组按固定类型列键执行，缓存和探测按精确数值比较键执行，规范键重复时在发布前回退。三轮独立复审 `Approve`，各表物理扫描次数及性能未验收，不改变现有兼容性声明。见 [ADR 0179](adr/0179-general-correlated-subquery-decorrelation.md)。

**已确认限制（2026-12-02）：** 分组后的 HAVING 中，相关标量聚合引用外层分组列的回归目前返回 1235，尚不支持；对应测试暂时忽略，不能计为通过。

**Round 21 JOIN 选侧与溢写移交。** 简单只读 INNER 哈希 JOIN 可使用扫描统计或同快照冷块目录提示选侧。构建子树超限时继续消费该次执行并交给既有外部分区。修复前冻结组合候选本机 `make check` 退出 0，Linux arm64 2C4G SF1 22/22；Q18 9 行 build、0 分区，Q21 397 行 build，Q6 复用 2 个 worker。本次两处 P2 修复的本机回归、cascade、round18、列读取、JOIN 全集及集成测试、格式、盘点和严格 Clippy 通过；Go 服务测试因沙箱禁止监听回环地址失败；本次完整 `make check` 因共享磁盘剩余降至 48 GiB 而中止（退出 130），Linux 未重验。正式三臂性能计时未运行，不宣称耗时收益。见 [ADR 0099](adr/0099-bounded-table-joins.md)。

**已移除（原 Round 21 双槽候选）：** 服务不再读取 `MORS_PAIRED_WAL`。写事务保持普通同步 WAL 提交，不提升事务组提交兼容声明。

**Unverified（Round 21 WAL 就绪入口）：** 测试构造可在正常 RC 自动提交列式点 UPDATE 的逻辑锁前选择有界就绪组，并尝试预留两项业务行锁、Engine 写许可和 Rocks 写租约；生产没有外部开关，仍逐笔同步。真实 Session 并发测试及完整门禁待执行，不提升兼容或持久性声明。见 [ADR 0174](adr/0174-local-row-locks.md)。

**Unverified（2026-11-29，Round 21 叶批 PASS 候选）：** 无叶谓词的只读 INNER JOIN 在同类型有符号整数键和既有批消费者条件下，可独立于运行时过滤器选择叶批。复合键、NULL、重复和 `ANY_VALUE` 的定向差分测试通过；完整门禁因沙箱拒绝本地测试监听而未完成。外部 JOIN 仍为行式分区，不提升 MO 兼容或性能声明。见 [ADR 0099](adr/0099-bounded-table-joins.md)。

**第二十轮候选（IN_RANGE 与系列块写入）：** 按同一比较域绑定 `IN_RANGE` 的探测值和上下界，保留 NULL 与回退语义。既有空持久表、单主键、完整映射、自动提交的整数字面量系列块写入涵盖 INT、可精确表示源整数的普通 FLOAT、满足精度与标度的 DECIMAL，以及实际首尾十进制文本可容纳的 VARCHAR。VARCHAR 按目标字节键排序，仍检查跨块重复。准入、格式和预算限制见 [ADR 0178](adr/0178-rocksdb-column-engine.md)。独立候选在固定 JDBC 6000 ms 下通过官方 `operator/in_range_operator.sql` 368/368。

**部分验证候选（2026-11-29）：** SQL `PREPARE ... FROM @var` 在准备时读取单个会话文本变量并复用字符串准备路径；未设置、NULL、非文本、系统变量及混合尾部明确拒绝，失败替换保留旧语句。合成会话的 `sql_prepare` 10 项与完整 `make check` 通过；独立服务的 MySQL 客户端探针验证准备后修改变量并切库仍执行原 SQL 和准备时库。固定 MO 对非文本使用类型断言，其错误表现未实证；不声明错误码或 MySQL 失败替换兼容。参见 [ADR 0018](adr/0018-session-sql-prepare.md)。

**第二十轮分析执行：** 只读单表 Morsel 聚合支持 DATE 和最高 38 位 DECIMAL 的受限常量比较及非否定 BETWEEN。内 Join 可在受限子树级联运行时过滤，或在父子 Join 间传递列批，对受支持的整数等值键直接探测。只读 SELECT 可在同快照与安全语境内复用符合条件的独立聚合，并让兼容的相关半连接和反连接共享内表扫描。候选的独立诊断与延迟证据按各自构建记录，组合版性能以同口径实测为准。

**第十九轮合流（2026-11-29）：** 已启用纯安全 Rust `lz4_flex`（零 `unsafe`）MCOL 压缩码 2 与 Format 87 发布/读取门禁（旧 reader 与未来格式版本 fail-closed 拒绝）；只读单表列式扫描与批聚合支持受限整数、DATE、DECIMAL 合取谓词下推延迟物化，受限全局与整型双键分组聚合接入冷块 Morsel 多核并行（worker 仅支持最多 8 节点固定栈整型谓词，DATE/DECIMAL 与写视图/相关子查询保守回退，预算不足逐级降级 worker 数）；`MORS_JOIN_DIAG=1` 输出内存 Hash Join probe JSON 诊断；网关在途查询持续监听 FIN/RST 并按 4 MiB 有界重放流水线命令（完整 `COM_QUIT` 触发取消）；后台列维护按读写负载实施高水位节奏并保持 `sync=true`。WAL Group Commit、`write.rs` 慢写取消持锁析构、DATE/DECIMAL 多核并行与溢写 Join 诊断尚未交付；不宣称完整 MO 兼容、真实断电、满盘或分布式 HA 完成。

**第十八轮合流（2026-11-28）：** Hash Join 内存构建默认每算子 `128 MiB`（`MORS_JOIN_BUILD_BYTES` 可配）、内连接安全键范围接入列块裁剪、外部溢写改为带 CRC32 的紧凑二进制并设 `512 MiB` 上限；只读快照上可安全哈希的等值相关键与单列 `<>` 残余相关 `EXISTS`/`NOT EXISTS` 构建紧凑半连接/反连接索引（语句共享 `256 MiB` 有界预算，写视图回退）；后台列维护新增前台活跃感知让核限速（保留既有同步持久语义，未放宽 `sync=true`）；无显式主键列存表与热行分页扫描见文末第十八轮条目。WAL Group Commit、MCOL LZ4 格式门禁、SQL 谓词下推延迟物化、Morsel 多核聚合与批量 AND 空集短路留待后续跨模块闭环；不宣称完整 MO 兼容、真实断电或分布式 HA 完成。

**第十四轮 RC 列写候选（待验收）：** 符合既有主键、唯一键和索引限制的列式点写允许共享事务，发布顺序和语句快照由提交互斥保护；旧排他断言及完整门禁需协调，尚不提升 MO 完整兼容声明。

**第十三轮后台维护候选：** 持久列候选按活跃 SQL 表自动封存和合并小块，旧快照及持久根保护旧对象直至安全 GC；定向 RocksDB 测试覆盖冲突、空块、物理回收和发布前后进程强杀。旧表缺失热索引时每轮从头扫描最多 16,384 个位置，后续热行可能饿死；合并受预算约束，真实断电及满盘未验收，不提升 MO 完整兼容声明。

**部分验证候选（2026-11-27，第九轮列批、类型与冷热分离存储）：** 聚合扫描和 JOIN 批探测直接消费列引擎的类型化批次，精确整数范围与等值过滤可保守裁剪封存块；真实 RocksDB 会话验证聚合两块读取 392 字节过滤后降至一块 147 字节、JOIN 批探测从两块 4390 字节降至一块 2195 字节，热更新和事务私有覆盖仍参与结果（这是扫描量而非耗时基准）。`BIGINT UNSIGNED` 与较窄无符号整数的 JOIN 使用通用比较。候选新增组合主键和列格式支持的字段类型，实测复合 VARCHAR/INT 主键与 VARCHAR、DECIMAL、DATE、DATETIME、TIMESTAMP、FLOAT、UINT64 字段及单列主键的封存、点查、非主键更新、删除、LOAD 与重开。新列目录维护快照一致的活跃热行索引，旧目录继续兼容扫描历史位置；封存按候选行版本和目录代次校验；热行 v2 编解码已就绪但待格式门禁接入后才默认写入（v1 JSON 保持可读）；标准服务新对象根位于 `<data>/column-objects`，已有旧根继续沿用。主键更新、二级索引、外键和自增仍拒绝；前缀查暂走全表扫描；`column_access` 开关、写管线合并、`.mobj` 尾索引、活跃快照安全 GC、大事务溢写与完整崩溃恢复门禁仍待完成，不提升 MO 完整兼容声明。

列候选启动保护（第八轮）：服务标记为 1 的新库在首表前也拒绝默认 Engine；服务和显式候选可重开，显式候选将旧库升至格式 84 后服务按 84 打开。无标记未升级旧库保持行布局。候选启动检查已发布列目录及对象，缺失、损坏或单列超过 16 MiB 时拒绝启动；启动 IO 随发布数据量增长。不增加 MO 产品兼容声明。

**部分验证候选（2026-11-27，第八轮列式事务与 SQL）：** 受控单整型主键列式表接入聚合、JOIN、预处理 DML、只读元数据和自动提交的生命周期 DDL；新表身份切换保留旧数据及活动快照，历史注册表及显式事务的列式生命周期 DDL 仍拒绝。列扫描预算超限及确定提交拒绝不应停机，提交结果未知继续停机并包含事务 ID。保存点在纯读阶段不申请写锁。`EXPLAIN TABLE` 和无过滤等附加子句的列式单表投影 `EXPLAIN SELECT` 已接入；其他 EXPLAIN 限制、真实 RocksDB 会话覆盖范围和完整门禁以本轮交付记录为准；旧列对象尚无 GC，不提升完整 SQL 或持久恢复兼容声明。

**本地服务 SQL 候选（2026-11-27）：** 本分支标准 `mors serve` 对新库或标记的候选库启用列布局，未标记旧库保持原布局。服务候选的 MySQL CLI 已验证单整型主键表的 CREATE、自动提交 INSERT VALUES、扫描、点查、重复键、真实列键及重启，也验证了旧库读写和初始化中断重试。合流版接入下文的显式事务、更新、删除和文本导入，完整产品验收以合流构建为准。标准服务直接使用数据目录，可使用父目录不可写的数据卷；授权事务失败后不宣布就绪，重启可重试，未完成初始化可能留下物理文件。首次 RocksDB 创建在卷内私有子目录完成并原子安装，中断后可重试；已有目标缺失 CURRENT 时按损坏拒绝重建，未引用的私有子目录不会自动清理。真实断电和满盘未验证。常规非服务 Engine 仍拒绝格式 84。

**内部显式事务恢复证据（2026-11-27）：** 真实 RocksDB 会话在显式 INSERT 事务发布前注入错误、发布前强杀及 COMMIT 返回后强杀，重开核对 SQL 结果、列行与主键索引、提交水位和旧 ROWS 缺失；提交前无泄漏，提交后保存点已回滚的行不出现。这不覆盖底层提交结果未知、满盘、真实断电或全部对象恢复边界。

**内部 DML 候选（2026-11-27）：** 在受控单整型主键列式表上，普通 SQL UPDATE 非主键列、DELETE 和 LOAD DATA LOCAL 复用事务私有写集与 Publisher；真实 RocksDB 测试覆盖保存点、LOAD 跨批次重复失败、跨会话隔离、权限、列物理键、封存对象上的覆盖与正常重开。其他 LOAD 来源、主键更新、多表变更、外键、大事务溢写和完整恢复仍未接通或验收；默认 Engine 拒绝格式 84，不提升对外兼容声明。

**内部事务候选（2026-11-27）：** 候选列布局的普通 INSERT 可在显式事务中读己之写，COMMIT 原子发布，ROLLBACK 和保存点回滚撤销私有行；定向 RocksDB 会话测试覆盖跨会话 RC/RR 可见性、重复键、旧 ROWS 缺失及正常重开。保存点生效期间的临时表和非 DML 持久变更明确拒绝；默认 Engine 仍拒绝格式 84。完整 SQL 和恢复验收尚未完成。

**第 20 轮候选（2026-11-29）：** 显式事务或 `autocommit=0` 中，已有库内直接定义列且具有单列整数主键的普通持久列存表可建表、读己之写并随事务提交或回滚。无主键、复合主键、额外索引或 UNIQUE、外键、自增、CTAS、LIKE/CLONE 和活动保存点下的 DDL 仍拒绝；新建私有表提交前也不支持 ALTER 和索引 DDL。空表和带行分别使用既有原生同步写批和列发布器；损坏的已发布目录继续报存储错误。本轮上游原文件回放及完整门禁的具体范围以交付证据为准，未声明全部兼容或真实断电、满盘通过。

**内部 SQL 候选（2026-11-27）：** 显式选择候选 Engine 后，真实 RocksDB SQL 会话定向测试覆盖单整型主键表的 CREATE、自动提交 INSERT VALUES、扫描与点查、重复键、权限、RC/RR 读快照、跨会话、正常重开及提交后进程强杀重开，断言列目录、热行、索引存在且旧 ROWS 无该表记录。内部维护入口封存 SQL 写入的行后，SQL 扫描和点查及正常重开通过；SQL 自动封存尚未接通。默认 Engine 仍拒绝格式 84；显式写事务、对象发布崩溃恢复和完整 SQL 兼容尚未验收。

同库混合布局定向测试覆盖既有行表的插入、更新、外键约束和删除级联；外键依赖发现只读取列式表的 Schema，列数据访问仍按布局门禁执行。

**第六轮对象布局候选（2026-11-26）：** 目标封存载荷改为不可变本地对象，RocksDB 保存引用与热增量；SQL 格式门禁保持关闭。对象、发布和 SQL 分支尚需合流验证，不能据此声明 SQL 兼容或持久恢复能力。旧候选 MCOL 列值按旧格式识别，新对象引用损坏不回退。见 [ADR 0178](adr/0178-rocksdb-column-engine.md)。

**Partially confirmed（2026-11-26，RocksDB 列式引擎）：** 集成提交 `37a2015` 的 67 项定向测试通过。真实 RocksDB 夹具覆盖候选表的热行写入、点查、排序封存、扫描、更新删除和重开。内核 SQL 会话测试覆盖 READ COMMITTED 与 REPEATABLE READ 复用选定快照。生产 SQL 仍以行记录为权威，SQL Engine 仍拒绝候选格式 84。常规 SQL 建表、写入、查询、重启及同配置性能对比待验收。见 [ADR 0178](adr/0178-rocksdb-column-engine.md#实现与验证状态)。

**内部候选（2026-11-26，逐列统计）：** 列引擎封存候选将统计绑定列 ID、Schema 和块行数随目录提交；只在同类型整数比较和 NULL 条件具备安全证据时裁剪，存量未绑定统计保守读取。该候选尚未接入真实 SQL，格式 84 仍受门禁限制，不提高对外兼容声明；验证及缺口见本轮 stats 交付记录。

**部分验证（2026-12-10，列存过滤锁与隐藏行 INSERT）：** 读已提交的有界单表锁定读等锁后重验命中行键；带唯一索引的隐藏行表允许不冲突的普通单行自提交 INSERT，重复键仍返回 1062。真实客户端及重开验证通过，原版 `select_for_update.sql` 第 204、205 行匹配。Rust 全套通过；聚合门禁一次网关断连时限失败，同一静态库的串行 Go 全套通过。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#隐藏行锁与普通自提交-insert)另列纯主键空范围及仍有差异的锁形状。

**本机验证（2026-12-10，大批 `INSERT SELECT` 断连）：** 普通单整数主键行存批写采用分块临时缓冲。原有七种断连模式以 Go 竞态检测各运行五轮，均满足一秒内回滚及后续写入的门槛；延迟 FIN 后的写入耗时 13–56 毫秒。同一冻结件通过完整 `make check`；固定 MO 两份 INSERT 用例相对上一候选没有新增差异。源查询仍可物化；断连时延证据限于本机负载与覆盖的表形状。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#延迟断连的写锁释放)。

**部分验证（2026-12-10，隐藏行 UPDATE）：** 带窄普通唯一索引的本租户列存表支持整数 `BETWEEN`、整数及字符字面量比较的隐藏行锁定读。符合有界条件的单表自提交 UPDATE 按实际隐藏行及旧、新唯一键加锁；在原生写视图上重验后执行。真实客户端验证未命中行可更新、命中行等待，重开后新唯一键可查且重复拒绝。短字面前缀 `LIKE 'prefix%'` 的不相交点 UPDATE 已通过真实客户端、重开和原版第 344–345 行。其他复杂谓词、显式事务无主键写入与 UPDATE 多行匹配另行验收；自提交 DELETE 单列。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#隐藏行过滤锁的前缀-like-与表达式栈)。

**部分验证（2026-12-10，有界整数 `IN`）：** 单整数主键的本租户列存表复用过滤行锁，支持非主键整数列上的非空有界字面量列表（无 NULL）。有无二级索引时，真实客户端均验证未命中行写入、同普通索引值的新主键插入、命中行冲突及空结果的结构变更保护。原版第 357–358 行和同冻结完整门禁通过。含 NULL 的结果仍有差异。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界整数-in-与空结果-ddl)。

**部分验证（2026-12-10，整数 `BETWEEN` 和显式范围 UPDATE）：** 单整数主键的本租户列存表使用过滤行锁执行字面量 `BETWEEN` 锁定读。无唯一索引、外键及生成值的有界显式 UPDATE 复用同一锁后重验。真实客户端验证不相交写入先于放锁完成，匹配行仍等待；新旧二级键在提交和重开后正确。原版第 451、461 行通过，本轮首个超时在第 503 行；后续冻结已覆盖该行。空二级范围的加列和 TRUNCATE 仍有差异；纯主键比较合取另见下段。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#后续二级索引-between-的对照)。

**有界纯主键比较合取（2026-12-10）：** 暂存列存事务中，已分类为非单点范围的纯整数主键比较合取复用命中行锁和锁后重验。真实 MySQL 双连接确认严格边界上的更新和间隙内的插入可在放锁前完成，命中行仍等待。独立 `DROP INDEX … ON` 仍有差异。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界纯主键比较合取)。

**部分验证（2026-12-10，无显式主键列存 DELETE）：** 普通持久列存表的有界单表自提交 DELETE 按实际命中的隐藏行键和旧唯一键加锁，取得原生写许可后重验。真实 MySQL 三连接及重开通过，原版第 503、504、507 行严格匹配，同冻结候选完整 `make check` 通过。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#无显式主键-delete-的独立对照)。

**部分验证（2026-12-10，无显式主键列存暂存 DELETE）：** 有界单表 DELETE 在本租户读已提交暂存事务中按隐藏行键和旧唯一键加锁。真实三连接及定向回归验证无冲突删除、私有可见性、保存点、索引和回滚；提交前后强杀及重开通过。该冻结候选的完整门禁受延迟 FIN 释放超时阻塞。其他无主键写入和复杂 DELETE 形状继续跟踪。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#无显式主键列存表的暂存-delete)。

**部分验证（2026-12-10，递归 CTE 锁定读）：** 顶层 `SELECT ... FOR UPDATE` 直接引用单个、含一个 `UNION ALL` 递归成员的 CTE 时，支持固定 MO 的 `20105/HY000` 拒绝诊断。真实客户端和原版第 984 行验证通过。普通递归查询和其他声明形状仍有差异。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#递归-cte-锁定读诊断)。

**有限锁范围增量（2026-11-26）：** Rocks RC 点写在不修改主键且唯一索引新键可提前确定时，允许其他列使用表达式；合取谓词保留可证明的主键范围。未识别条件只收窄匹配集合，锁仍覆盖主键范围上界，不保证精确匹配行锁。纯非主键谓词及计算出的唯一键仍走保守排他；官方整文件本增量未重放，详见 [ADR 0174](adr/0174-local-row-locks.md) 与事务模块 RESULT。

**部分验证（2026-12-10，预处理 `IN` 删除与算术锁定读）：** 单整数主键列存表的有界自提交 `DELETE WHERE k IN (...)` 在参数绑定后按实际命中行和旧唯一键加锁；暂存事务的有界整数算术比较同样按结果行加锁。真实 MySQL 三连接、重开及原版 `select_for_update.sql` 第 698、722 行符合固定 MO 的行为；同一冻结候选完整 `make check` 通过。显式 `IN` 删除和其他复杂谓词单独跟踪。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界整数-in-删除与算术谓词锁定读)。

**部分验证候选（2026-11-26，Rocks 语句回退）：** 显式写事务建立原生保存点并追踪历史新增前像与列块提示；错误回退，成功释放保存点。RC 单列 VARCHAR 唯一索引的主键点写使用既有唯一键编码加锁。受控取消、真实超时取消及 MySQL 并发和重开探针通过；pristine 官方 select_for_update 整文件为 509 成功、74 失败、38 忽略、22 异常，表达式和非主键谓词等形状仍有并发差异。此候选不覆盖 redb 多语句检查点或通用事务溢写，完整门禁结果详见 [ADR 0175](adr/0175-rocks-load-workspace.md) 和事务模块 RESULT。

**部分验证（2026-12-10，子查询锁定读）：** 本租户单整数主键列存表的有界正向 `EXISTS` / `IN` 锁住外表命中行。真实三连接对照允许引用表、未命中和 NULL 外表行更新；命中仍等待。锁交接、授权、行数回退、重开及原版第 906、920 行通过。CTE、派生表与视图的有界行锁见下段。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界子查询谓词锁定读)。

**部分验证（2026-12-10，LIMIT 视图、派生表和 CTE 的锁定读）：** 有界列存锁定读按物理行键锁住内层 LIMIT/OFFSET 留下且通过外层 WHERE 和 JOIN 的行。正数顶层 LIMIT 只裁剪返回值，顶层 LIMIT 0 不取行锁。冻结候选的 34 项真实 MySQL 客户端断言与固定 MO 一致，原版第 969、994 行与后续读回新增匹配，完整 `make check` 通过。超出 65,536 次物理键扫描或 1,024 个不同锁键，以及聚合、DISTINCT、表达式子查询等形状，沿用原分类。普通 SELECT 直接 JOIN 持久视图仍受既有执行限制。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#limit-视图派生表和-cte-的锁定读)。

**待验收候选（2026-11-26，RC 跨表列块与共享点写）：** Rocks RC 共享点写准入按目标表在事务视图的块头检查，不再将另一表的列块布局视为目标表有块；目标表有块时仍排他，块与行扫描使用既有快照和失效规则。固定 MO 参考 `lockop`、`lock_table_local` 和 `disttae/txn.go`；该有限修复不提供 MO 通用事务工作区、一般并发写或完整事务兼容。实际测试与恢复证据见事务模块 RESULT 和 [ADR 0174](adr/0174-local-row-locks.md)。

Rocks 事务在成功暂存 generation 后重新判定列布局和失效范围，避免此前空范围提示掩盖新列块；失败不减免累计代预算。语句检查点候选范围和验收见上，普通事务溢写尚未实现。
**Partially confirmed（2026-11-26，持久视图精确数值算术）：** 普通视图中结果类型为 DECIMAL 的加减乘除走已有 bound SELECT 绑定和执行，保存结果类型并在读取时重绑定；redb 定向及 loopback MySQL 客户端覆盖大数、刻度、NULL、溢出、嵌套与重开，CTE 和聚合视图也有定向测试。官方 numeric 原文件 9/9，DECIMAL 主文件 520 通过、62 失败、8 忽略，派生视图文件 126 通过、21 失败；普通查询裸小数字面量仍可能按浮点处理。受原表达式及视图形状限制，完整 MO 视图兼容未因此扩展；Rocks、旧 reader 和完整门禁尚待验收。见 [持久视图 ADR](adr/persisted-bound-views.md)。
当前构建只包含 RocksDB，使用原 RocksDB 主库、序列和查询结果目录。旧 redb 数据目录会被拒绝，迁移需另外实现和验收。以下历史条目按实际测试版本保留。

Rocks 事务在成功暂存 generation 后重新判定列布局和失效范围，避免此前空范围提示掩盖新列块；失败不清除提示或减免累计代预算。通用语句 checkpoint 及普通事务溢写尚未实现。

**部分验证（2026-12-11，暂存 COMMIT）：** 普通 `24e58e0b…` 的两轮六秒真实客户端验证 38,000 行分批 UPDATE 的提交前隔离、提交后全量读回，以及 45,000 行预算拒绝后的完整回滚；强杀重开后逐键和值一致。单事务 32 MiB、实例 128 MiB 上限和同步 WAL 保持。正式 72 域仍退出 1；与 07:32 基线相同的 212 份通过文件、239 份零比较文件及 4 个受阻域均保留。定向 UPDATE 原件 148/148 和 45/45；同件 `make check` 通过，源码差异和普通重建件逐字节核对一致。自读 INSERT、原生发布和事务内 DDL 仍有独立缺口。[冻结证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#暂存-commit-复用写集)。

**部分验证（2026-12-11，事务私有追加与稀疏覆盖）：** 普通 `d1520fee…` 逐片读取单调追加前缀，从首个覆盖起建立版本索引。两轮真实客户端验证 430 万行追加、1,000 行删除的精确聚合、外部隔离与回滚；数据校验、非致命读额度错误与提交边界保持。官方 `update_workspace.sql` 45/45、`metadata` 34/34；原 DELETE 工作区的 819.2 万行 INSERT 仍触发客户端时限。[冻结证据与剩余缺口](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#私有列存读取的稀疏覆盖)。

**待验收候选（2026-12-11，显式整数序列 INSERT）：** 同租户无主键列存基表的普通显式事务可将独立整数序列的直接列与字面值逐行接入现有私有片段，沿用正式赋值校验和语句检查点。目标需完整供值且无索引、外键、自增、向量字段。保持默认持久格式、一般查询和自动提交写入入口；私有读取及提交版本合并的规模上限单独验收。见 [ADR 0178](adr/0178-rocksdb-column-engine.md#显式事务中的独立整数序列暂存)。

**待验收候选（2026-11-26，单表 DELETE LIMIT）：** 在已有单表 DELETE 路径对 WHERE 筛选后的目标行数设上限，并复用行数表达式、权限、事务、外键及索引 owner；无 ORDER BY 的受限形状才进入该路径。ORDER BY、多表和 LIMIT 子查询继续拒绝，原候选仍受行集物化约束。当前列存基表扫描候选在无排序、无嵌套读取且未选二级索引入口时，改为匹配够行后停止；Rust 会话回归与两轮真实双连接通过，固定 `delete.test` 的整文件仍超时。普通冻结件完整 `make check` 通过，正式原件和套件仍有缺口。见[实际验证和未覆盖项](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#无序列存-delete-的有界选行)。

**Partially confirmed（2026-11-26，JSON 全文子范围）：** 单个 JSON 类型列的 `WITH PARSER json` 通过原全文评分 owner 对值分词，不使用持久 posting；文本型 JSON 和多列仍不支持。`json_value` 后续候选见本文件末尾。双后端内核 SQL 定向通过，真实 MySQL 和官方原文件待验证，不能据此声明 MO 兼容；进展见检索模块 RESULT。

**Partially confirmed（2026-11-26，单表全文标量评分）：** 单表 WHERE 中作为标量操作数的 MATCH 使用实际语料分数，裸 MATCH、AND/OR/NOT 维持命中语义，零分命中仍可通过布尔过滤；不安全 posting 裁剪仍回退。JOIN WHERE/ON 的标量 MATCH 保持明确拒绝。固定 MO 源码绑定分数类型，隔离 4.2.8 参考镜像对部分标量比较等形状返回不支持，该镜像与固定源码构件等价尚未验证；完整边界和验收证据见检索模块 RESULT。

**Partially confirmed（2026-11-26，IVFFLAT post/force）：** 根单表 `mode=post` 按 probe 和过滤扩量生成有限 ANN 候选，再复验关系条件；`mode=force` 禁用 IVF 计划。对无法证明排除 NULL 向量的 nullable 列回退 SQL 扫描；固定 MO 中 `fudge_factor` 不参与扩量，本树接受该选项但不赋予额外行为。近似候选不保证召回；复杂查询、auto 和其他选项未支持，GLOBAL ScopeBoth 持久配置仍欠缺。官方文件和真实客户端结果见检索模块 RESULT。

**Partially confirmed（2026-11-26，全文关系 JOIN）：** 受限普通持久表 JOIN 的 MATCH 按真实来源绑定并使用原表语料评分；安全的布尔、短语 posting 候选进入对应叶，完整 WHERE 和 ON 仍在原作用域复验。外连接 ON 只筛非保留侧。JOIN WHERE/ON 中 MATCH 的标量比较、嵌套 JOIN ON 的 MATCH、聚合或 UPDATE JOIN 与单表限定 MATCH 未覆盖；官方完整结果和真实客户端验证范围见检索模块 RESULT。不代表完整 MO 全文兼容。


**Partially confirmed（2026-11-26，IVFFLAT 距离范围）：** 顶层合取中与排序完全相同的距离函数和数值上下界可在候选截断前过滤；保留完整 SQL 复验，选定 centroid 之外的召回仍受 probe 限制。复杂形状回退，全文 JOIN 和 GLOBAL 向量变量仍未完成；验收及范围见检索模块 RESULT。

**Partially confirmed（2026-11-26，IVFFLAT 组合预过滤）：** 在既有 `mode=pre` 中，确定性的 IN、BETWEEN、NULL 检查、NOT 和 AND/OR 可进入关系身份预过滤；Rocks 测试覆盖 NULL 三值语义及不同 probe 数的真实 ANN 召回。GLOBAL 向量变量、距离范围下推和更复杂表达式仍未完成，官方与客户端证据见检索模块 RESULT。

**Partially confirmed（2026-11-26，全文布尔候选）：** 布尔必需项及正向可选项、前缀、短语和安全 MATCH 析取可走持久 posting；排除、位置、完整谓词和分数仍复验。Rocks 扫描对照覆盖 NULL、重复命中和事务回滚。JOIN 全文绑定、复杂未覆盖形态与官方完整兼容未完成，官方及客户端结果见检索模块 RESULT。

**Partially confirmed（2026-11-26，IVFFLAT pre 候选）：** 安全关系比较支持按键数选择主键或 centroid 内成员过滤，会话探测数可配置；官方 `vector_ivf_pre_bloomfilter.sql` 33/33，真实 MySQL 验证探测数与召回差异、事务回滚、重启及权限。全局变量、复杂选项与更广泛谓词未实现，取消和预算压力未独立验证；其他官方文件仍有失败，见检索模块 RESULT。

**Partially confirmed（2026-11-26，全文关系身份过滤）：** 默认关闭的会话开关可对安全列与字面量比较建立有界行身份集合并过滤持久首词 posting，完整条件与全语料评分仍复验；其他形状回退。Rocks 全文测试 9/9，同一候选的官方 `fulltext_pushdown.sql` 14/14；真实 MySQL 验证开关的候选数差异、事务回滚、重启及授权。详细证据见检索模块 RESULT；不声明完整 MO 对齐。

**Partially confirmed（2026-11-26，全文短语候选）：** 持久 default FULLTEXT 的自然语言短语及 AND 关系过滤可按短语首词读取 posting 候选，原 MATCH 复验位置并评分，关系谓词在原执行器复验；OR 保留扫描。redb 和 rocks-sql 定向全文测试、真实 MySQL 事务回滚重启及授权探针通过。同一冻结程序的 25 份官方文件有 2 份严格通过、23 份失败；候选预算回退未做独立压力测试，语料统计仍扫描原表，JOIN、布尔倒排、通用过滤 ANN、内联索引回填和官方完整兼容尚未完成；官方逐文件证据见本轮 RESULT。

**Unverified（外部 JOIN 分区资源）：** 工作树候选使既有外部 JOIN 的临时分区按首次写入创建，仅清理成功创建的路径；Rocks/redb 分区测试与真实 JOIN SQL 已验证，最终构件回放仍待完成。此变化不代表官方 spill 文件已通过，也不提供完整 MO spill 或统一请求内存预算。见 [ADR 0099](adr/0099-bounded-table-joins.md)。

**本地候选（2026-11-26，整数块裁剪）：** Rocks 新封存块可保存无 NULL 整数向量的可选上下界；单表聚合的首个合取条件为直接整数列和整数常量的比较时，可据此跳过不匹配的块。旧块、含 NULL 的块和其他谓词保守扫描；更新失效和快照沿用列块 owner。持久化与完整 MO 兼容仍待全门禁验证，见 [ADR 0173](adr/0173-rocksdb-sql.md)。

**部分验证候选（2026-11-26，编译 DECIMAL 算术）：** 编译计划中的直接十进制字面量复用精确解析；redb 一条现有聚合 SQL 从 1235 转为通过，相关 `ANY_VALUE` 测试在视图断言仍失败。新增反例、Rocks、协议和原版用例尚未运行；不提高已有 DECIMAL 或网关兼容性声明。详情见优化器阶段交付记录。

**redb 写事务嵌套扫描（2026-11-26，阶段候选）：** 写 View 的同表别名 JOIN 和相关子查询可在有界批次间释放底层行表句柄，保留事务内读取与回滚；适用范围和双后端、原文件结果以阶段交付记录为准。详见 [ADR 0124](adr/0124-read-snapshot-first-write-upgrade.md)。

**有界相关 IN（2026-11-26，阶段候选）：** 单普通内表、直接整数输出及安全整数相关等值键可按当前只读 View 建立一次匹配组；完整关联谓词对同一候选行复验，IN/NOT IN 保留 NULL、空集和 UNKNOWN。写视图、内侧视图、复杂形状及预算不足沿用原路径；不代表通用 MARK JOIN。详见 [ADR 0106](adr/0106-independent-predicate-subqueries.md) 和本阶段官方回放记录。

**有界 INNER JOIN 规划（2026-12-05）。** 三至八个普通来源的显式 INNER 链与逗号连接可使用同快照行数、单列主键及有界键统计比较连接顺序。显式链转换限于直接整数比较合取及支持的投影，保留原 ON 作用域与 `SELECT *` 列序。普通多表全局 `COUNT(*)` 支持逻辑 EXPLAIN，并沿用查询的权限和绑定校验。EXPLAIN 显示逻辑树、过滤及哈希候选，实际构建侧、精确过滤和溢写由执行器决定。完整适用条件见 [ADR 0099](adr/0099-bounded-table-joins.md)。

**相关 EXISTS 匹配组（2026-11-26，阶段候选）：** 单内表、整数等值相关键及简单列比较残余可在普通表达式路径缓存同键候选并逐行复验完整谓词，覆盖外层 JOIN 和聚合；NULL 键不匹配，NOT EXISTS 反转存在性。复杂形状、内侧视图、深层相关及预算不足回退，IN/NOT IN 保持既有三值路径。Rocks 合成 SQL 验证结果和构建次数；官方原文件、权限、事务、视图及尚未对齐范围以本轮交付记录为准，不代表完整 MO 去关联或性能验收。详见 [ADR 0106](adr/0106-independent-predicate-subqueries.md)。

**括号谓词子查询入口（2026-11-26，部分验证）：** 对不携带查询子句的外层括号，子查询执行器继续验证和执行其中的 SELECT/UNION，保留原有作用域、来源鉴权和事务视图；不会消除带 ORDER BY、LIMIT 等子句的节点。固定 MO `pkg/sql/parsers/dialect/mysql/mysql_sql.y::select_with_parens` 支持嵌套括号；此处只修复现有执行路径，不移植 MO 关系计划。Rocks 子查询测试 46/46 通过，含权限和事务；官方 `subquery-with-exists.sql` 从 231 成功、4 失败变为 233 成功、2 失败（14 忽略），整文件仍未通过。通用去关联、MARK/ANTI、统计计划和 Q21 仍未验收。

Rocks generation 暂存的原生保存点由事务 owner 跟踪深度，允许原生外层边界逐层回退内层暂存。该基础机制不提供 SQL 保存点或语句回滚，也不回退历史、列块和代预算等批外状态；成功保存点仍保留到事务结束。见 [ADR 0175](adr/0175-rocks-load-workspace.md)。

普通事务工作区的后续方向已确定为按语句边界溢写并统一原子提交，不新增事务总硬上限；此方向尚未实现。当前空表 LOAD 的物理代预算不约束普通写批、历史前像或进程总内存。具体所有权与未决实现边界见 [ADR 0175](adr/0175-rocks-load-workspace.md)。

**Partially confirmed（RC 整数索引点写并发，2026-11-26）：** Rocks RC 对受限单整数主键点 DML 和至多 16 个普通单列整数索引，按唯一值旧/新键持事务锁；不相交写入可并存，同一唯一值冲突立即返回 1205。真实 MySQL 会话及强杀恢复范围见事务交付记录；不支持的索引、表达式和依赖仍排他。普通写批预算、带索引大批工作区和完整 MO 兼容尚未完成，详见 [ADR 0174](adr/0174-local-row-locks.md)。

**Partially confirmed（物理代预算与启动回收，2026-11-26）：** 每个 Rocks 写事务最多封存 256 MiB 物理代写批及创建 256 个代，超限报资源错误；重开数据库通过格式校验后，在接受会话前回收没有任何持久引用的代。旧活动快照、持久快照和克隆的验证范围及恢复证据见本轮事务交付记录。普通原生写批、Rocks 内存、WAL 和磁盘没有总上界；在线回收、一般事务工作区和带索引分段未实现。详见 [ADR 0175](adr/0175-rocks-load-workspace.md)。

**Partially confirmed（显式事务空表文本 LOAD，2026-11-26）：** Rocks 显式事务中符合物理代准入的持久空表可分段封存文本 LOAD，并与其他事务写入统一发布；失败语句不发布已封存的段，事务可读取自己的已暂存数据。目标表、外键和 PITR 等准入限制，以及仅启动时回收、保存点累积、整体事务无总上界等边界见 [ADR 0175](adr/0175-rocks-load-workspace.md)。本轮真实 SQL、故障注入和官方原文件的结果与未执行项见事务交付记录；不声明通用有界事务或完整 MO 兼容。

**Partially confirmed（RC 主键点写并发，2026-11-26）：** Rocks SQL 对单整数主键字面量点 UPDATE/DELETE 和单行普通 INSERT，在无二级索引、外键、入向引用、自增、向量及 on-update 字段且整个数据库无列块布局时，允许不同键的事务同时持有原生写批；读己之写、外部隔离、提交和回滚通过真实 MySQL 两连接及提交前后进程强杀重开验证。同键沿用事务锁等待或既有错误规则；复杂写、目录、分支、索引及其他副作用仍排他。历史记录与同步提交按同一锁串行发布，PITR owner 不变。悲观写冲突官方文件 59/59；乐观写冲突、原子性、范围锁和 LOAD 官方文件仍未完整通过，定向测试及夹具失败见本轮 RESULT。通用有界大事务工作区、带索引并发和普通 LOAD 分段统一发布未实现，不声明完整 MO 兼容。详见 [ADR 0174](adr/0174-local-row-locks.md)。

**Partially confirmed（RC 整数范围锁候选，2026-11-26）：** Rocks SQL 对可识别的单整数主键与非负、最多 i64 最大值的整数字面量比较及其合取使用闭区间，与现有点锁共享事务所有者；不相交范围可共存，重叠锁等待，RC 等待后刷新快照并校验表身份。严格不等式保守包含边界，复杂表达式和不安全写入仍使用全局锁。真实 MySQL 会话覆盖重叠等待、独立范围点写、提交和回滚；官方完整文件通过情况及超时见本次 RESULT。范围锁本身不改变原生写准入；主键点写的后续并发子集见上文。详见 [ADR 0174](adr/0174-local-row-locks.md)。

**Partially confirmed（普通文本 LOAD DOUBLE，2026-11-26）：** 无精度 DOUBLE 接受有限十进制整字段，包括符号和指数，复用原列映射、权限及事务路径。双后端及真实 MySQL 合成输入通过；原始主文件 222 通过、141 失败、2 忽略，完整兼容未验收。非有限、十六进制、下划线和非零下溢到零明确拒绝；固定 MO 调用的 Go ParseFloat 还支持特殊值、十六进制和下划线，当前 Go 实现对极小值可下溢为零，故不宣称完整一致。固定精度和仅宽度声明的 DOUBLE 沿用原路径；OUTFILE 仍拒绝。详见 [ADR 0175](adr/0175-rocks-load-workspace.md)。

**Partially confirmed（LOAD 尾部列清单，2026-11-26）：** 文本 LOAD 可在字段与行格式及 IGNORE 子句后、PARALLEL 前声明目标列，沿用原列映射、授权、默认值与事务检查；变量列和 SET 仍拒绝，非严格缺失字段未实现。双后端及原始官方文件的范围和退出状态见 backend-check RESULT。

**Unverified（OUTFILE 导出，2026-11-26）：** 现有解析拒绝 `SELECT INTO OUTFILE`，未实现文件写入；两后端的定向守护验证不同权限、租户及隔离临时路径不会创建或覆盖文件。当前本地 LOAD 读取未提供租户写入根目录或可复用的文件写授权，不能据此开放 OUTFILE。固定 MO 使用 ETL 文件服务，提供 CSV、stage 等不同路径和选项；本树均未验收。干净 tester 的官方 `stage/export_format.sql` 为 22 通过、79 失败、0 忽略，详细失败见 backend-check RESULT。

**Partially confirmed（LOCAL 文本客户端流，2026-11-26）：** redb 与 Rocks 临时服务由真实 mysql 客户端验证正常导入、回滚、畸形输入、客户端及服务端能力关闭，以及上传中服务上下文取消无残留；上传中断与权限前置拒绝另经协议探针验证，6 MiB 多记录可跨越普通命令的 4 MiB 限额。Rocks 的 256 MiB wire 总预算越界协议探针拒绝上传且无残留；5 MiB 字段在两后端均触及现有 4 MiB 字符串转换限制并返回 1037。固定 MO 官方文件 pristine 回放中，指定 LOCAL Parquet 拒绝用例通过，指定 10 条 LOCAL CSV 语句失败（变量列未实现或默认严格模式字段数差异）。MO `local_infile` 系统变量尚未实现，事务提交阶段取消原子性须在合流后复验，完整门禁未运行；最终 redb 上 Parquet 诊断修正后的重建受磁盘预警中断。见 [ADR 0177](adr/0177-local-infile-stream.md)。

**Partially confirmed（文本 LOAD 变量列与 LOCAL 字段数，2026-11-26）：** 后续 redb 源码已按 MO external reader 对 LOCAL 使用非严格字段数规则；服务器文件仍遵循会话严格模式。文本列清单支持混排表列与 `@` 变量，成功后发布最后一行变量值，失败保留原变量；真实 mysql 验证 LOCAL/服务器文件值与事务回滚。pristine 官方 `load_data.sql` 同后端回放指定十条 LOCAL 语句通过（完整文件 250 通过、113 失败、2 忽略）。固定 MO `build_load.go` 对变量列标记跳过，尚无证据证明会话变量赋值与 MO 一致；LOAD `SET`、纯变量列和 Parquet 变量列未实现。本条更新上述上一阶段的 CSV 及 redb 重建状态，不代表 Rocks 新增行为或完整门禁已验收。

**Partially confirmed（文本 LOAD，2026-11-26）：** 默认双引号与反斜杠的字段可包含分隔符、换行和引号，`IGNORE n LINES` 按完整记录跳头。字段按目标类型处理：文本保留空串和空白，非文本裁剪空白，空数值在串行模式为 NULL、显式请求并行时为零；显式 `\\N` 和未引用 `NULL` 保持 NULL。两后端验证列映射、约束与批后错误回滚，Rocks 另覆盖原权限与写入路径。干净 tester 的官方 `issue_24211.sql` 为 11/11，`load_data.sql` 为 210 通过、153 失败、2 忽略；完整兼容未验收。LOCAL 客户端流验收、自定义 NULL 映射、独立空数值配置、OUTFILE、多字节终止符及其他 CSV 选项仍未完成，空行和注释行的 MO 处理尚未对齐；TPC-H 原目录无 LOAD 语句。见 [ADR 0175](adr/0175-rocks-load-workspace.md)。

**持久普通视图增量（2026-11-25，部分验证）：** 复用 SELECT／JOIN 绑定列并保存可重绑定义。支持有界单来源聚合、多普通底表的显式列 JOIN，以及视图 WHERE 中的标量、EXISTS、NOT EXISTS、IN 和 NOT IN。标量查询支持多表相关 MIN/MAX。创建与预编译检查查询来源，运行按视图定义者或调用者权限逐来源校验。相关查询仍可能逐行求值。普通非 LATERAL 派生表复用 SELECT 作用域和持久来源授权。支持有界 HAVING 子查询、视图内非递归 WITH 和自动投影列名。完整持久视图、多来源视图对象及通配投影仍受限。使用 RocksDB 的 v8 冻结 Linux arm64 构建，官方 SF1 的建库、八表导入和两轮各 22 题均通过，双方 88 份输出与固定 MO 参考 SHA-256 一致。合流候选使用 v82，并初始化 v80/v81 所需的目录。详见 [ADR](adr/persisted-bound-views.md)。

**RocksDB SI 冲突候选（2026-11-25）：** 锁定读单独结束或原生写事务成功回滚不再使已有 SI 快照因写纪元变化而报假冲突；锁定读升级为写事务并提交后，SI 仍按全局纪元保守报冲突。提交结果未知及其他不能证明未发布的路径仍保守推进纪元。redb 行为不变。目录、索引、跨表约束和列块继续受排他写许可保护；RC 点写的后续并发子集见上文。见 [ADR 0173](adr/0173-rocksdb-sql.md)。

**Partially confirmed（Rocks 文本 LOAD，2026-11-25）：** 自动提交的无索引、外键、自增和向量字段的持久空表可使用物理代分段封存，同批写入列块头和负载，并同步发布统一引用。支持现有主键、复合主键和隐藏行号的受限子集。适用列块提供投影和 DATE 范围裁剪，其余范围按行扫描。单行物理段超限会报错，未准入的目标使用原生事务。孤儿与旧代尚未回收，介质故障、旧二进制和项目门禁仍待验收。定向验证及缺口见 [ADR 0175](adr/0175-rocks-load-workspace.md)。

**本地候选（2026-11-26，列批分组）：** 普通单表直接列分组可消费类型化列批和选择向量，使用 group ID 更新现有 COUNT DISTINCT、MIN/MAX、SUM/AVG 等聚合状态；预算不足时从同一视图回退既有外部聚合。复杂组键、GROUP_CONCAT 和顺序分组仍走原路径；通用批 spill 和完整 MO 聚合兼容未完成。见 [ADR 0078](adr/0078-bounded-grouped-aggregation.md)。

**本地候选（2026-11-26，JOIN 后列批分组）：** 确定性的只读存储表 INNER JOIN 可将匹配列批继续传给子树哈希探测、完整主键查找及受限派生表投影，复核完整 ON 和 WHERE 后交给既有 group ID 聚合。支持直接列、常量、既有定点运算和 EXTRACT 投影，组键仍限直接列；其他表达式、非列批上游、外连接、写事务及预算不足时从同一视图回退原执行与外部聚合。原版 Q9 非空输入观察到 509 行派生投影和 60 个批分组，原版 tester Q9 为 2/2。通用批 spill、统一请求预算及整体兼容未完成，其他官方文件失败见 RESULT。见 [ADR 0078](adr/0078-bounded-grouped-aggregation.md)。

**本地候选（2026-11-26，JOIN 批键构建与探测）：** 已有只读 JOIN 的存储叶探测可使用固定宽度、DATE、DECIMAL（精度至 38）以及经同一快照完整统计和预算准入的文本投影；INNER JOIN 的简单确定性下推谓词在批键匹配后的候选批行上复用类型化求值器，不支持的谓词复用原行求值器。外连接逐行保留未匹配结果，并在完整 ON 成功后标记构建行。构建侧键批按分组 ID 保留重复构建行；简单确定性的内连接子树可按有界行组提取键列批。NULL、重复与残余仍遵循原执行器。写事务、复杂表达式和预算不足时回退；通用批 SEMI/ANTI、spill、NDV 与多类型块统计未完成，详细官方结果见本阶段 RESULT，不代表完整 MO 兼容。

运行时过滤执行阶段使用实际哈希表的非 NULL 去重构建键数；EXPLAIN 仍显示计划估计，无统计时沿用原回退。没有新增持久统计或改变列块写入、失效与锁。

**本地候选（2026-11-26，批相关存在性）：** 只读分组的顶层 WHERE 合取中，支持既有安全相关键/残余范围的 EXISTS 与 NOT EXISTS 可直接从输入列批探测有界键集或匹配组，命中组按原谓词复验；无法建立或预算不足时回退行式分组。OR 中的 EXISTS 沿用原三值路径；没有通用批 MARK 或批 spill。对完整且不超过 1024 行的无过滤整数探测叶，运行时过滤额外在同一快照计算非 NULL 键的精确 NDV；其他形态沿用原估计，不外推前缀，也不增加持久统计。验收以本轮 RESULT 为准。

**本地候选（2026-11-26，批 MARK 与外部 JOIN 输出）：** 只读 GROUP 的顶层 WHERE IN / NOT IN 在直接整数列、独立成员索引或已证明的整数相关组上支持批三值 MARK；空集、NULL、重复和相关残余按原执行器处理，表达式键和不可证明计划回退。外部 INNER JOIN 的既有行分区可经有界缓冲接入批 MARK/GROUP，缓冲不足回退行路径；并非列格式 spill。通用批 MARK、统一内存预算及官方载荷验收仍未完成。

**本地候选（2026-11-25，相关 EXISTS）：** 外侧单表普通 SELECT 的 WHERE 顶层合取中，受限内侧单表整数等值相关 EXISTS / NOT EXISTS 可按内侧残余构建一次有预算的去重 JOIN 键集合，再按外行探测；NULL 不匹配，重复内键不增加结果。复杂形状、预算不足、不同单元表示的无符号整数及 NOT IN 保持原路径。redb 与 rocks-sql 合成 SQL 已核对构建次数、结果、权限和事务；RocksDB 临时 MySQL 协议服务通过。`make check` 和 `make inventory` 被既有依赖环阻断。本候选未证明完整 MO MARK、所有子查询或性能等价。设计和边界见 [ADR 0106](adr/0106-independent-predicate-subqueries.md#2026-11-25-where-相关-exists-半连接与反连接)。

本地候选（2026-11-25）：普通哈希 INNER JOIN 复用构建键过滤存储探测叶，存储探测叶空键 DROP、最多 10,000 个不同键 IN、超限 PASS；仅已证明 hash 兼容的等值列，完整 ON 仍复验。外连接、非哈希、外部溢写及非存储叶保持现有路径。redb 与 rocks-sql 定向 SQL、权限守护及 RocksDB MySQL 协议测试通过；同一键投影查询的基线/当前哈希探测分别为 20,001/2 行。独立验收与完整 MO 运行时过滤尚未完成。上游源码与边界见 [ADR 0099](adr/0099-bounded-table-joins.md)。

本地候选（2026-11-26）：普通 INNER JOIN 依据已有完整有界行数和固定谓词选择率估算过滤候选；统计未知沿用原路径。Rocks 单 DATE 等值键的构建范围可保守裁剪已有日期块，行级键查找和完整 ON 仍复验；EXPLAIN 报告候选与估算而非运行结果。非主键整数仍无块统计或块裁剪，NDV、完整 MO 成本传播与消息板未实现。原版用例结果和未通过项见优化器交付记录。

**Partially confirmed（2026-11-25，default FULLTEXT posting）：** 独立 `CREATE FULLTEXT INDEX`（及相同 ALTER ADD owner）构建事务持久的词项、文档身份和位置；顶层单词自然语言 MATCH 按已提交 posting 取候选，再由原 owner 计算匹配与分数。redb 和 RocksDB 的 SQL、已提交候选、故障注入与进程强杀已做定向验证，真实 MySQL 客户端还验证了独立临时 redb 服务的事务与重启。已建立的旧全文索引没有完成标记时继续扫描，内联索引、ngram、CLONE、重塑后的 ALTER/TRUNCATE 和其他查询形状仍回退扫描。首次构建把数据库最低 reader 版本升为 v80；没有 posting 表的 v80 库拒绝打开。统计仍扫描整表，未声明加速或完整 MO 全文兼容。具体验证范围见本轮 RESULT 和 [ADR 0152](adr/0152-parameterized-fulltext-match.md)。

**RocksDB v4 范围列块候选（验证中）：** 块目录存储完整行键区间并在区间内写入时失效，按行数与原行字节限制物理块，读取旧 v1–v3 布局。首次封存升级私有行表标记至 v4。冻结候选已验证 v1–v3 库升级、旧二进制拒绝升级后的库、SQL 进程强杀与一次 WAL 满盘后的恢复。完整同配置验收仍待执行。单条大 LOAD 仍受事务写集预算限制。见 [ADR 0173](adr/0173-rocksdb-sql.md)。

**RocksDB 候选构建（2026-11-25）** 用独立数据目录承接现有 SQL 事务，沿用单实例写许可、行编码和 SQL 命名快照副本。密集批写可在同事务维护投影列块与日期范围。第三版 DATE 列编码读取兼容前两版，首次封存后旧 RocksDB 构建无法打开该行表；第三版旧数据、更新删除回滚、重启、进程强杀及一次 WAL 满盘故障恢复已验证；封存各阶段故障注入和断电未验证，满盘时提交结果可能未知，需恢复后确认。MO 列对象格式、物理介质故障和跨实例原子性仍待验证。见 [ADR 0173](adr/0173-rocksdb-sql.md)。


**Confirmed（2026-11-23 快照恢复续作，本地有界）：** 冻结 macOS arm64 二进制 SHA-256 `23e132b5c7945f4bc5606f7266d3a1d74626f4036f1b2ac79210885c03dccfbc` 完成租户、账户与跨账户恢复实现及本地回放。新快照元数据使用格式 v79 保存 tenant owner 和非系统账户名称；系统 `moadmin`、普通账户 `accountadmin` 各按 MO 角色边界管理快照，系统账户可代建普通账户 account 快照。`RESTORE ACCOUNT` 支持既有账户原地恢复及系统账户 `TO ACCOUNT` 跨账户复制，源 owner 与目标 tenant 分离，目标认证、用户和角色目录保留，目标旧用户库删除及源库克隆在同一事务执行。database/table 恢复共享 owner 跨账户检查，旧 v78 系统记录继续读取。设计边界见 [ADR 0172](adr/0172-durable-account-cluster-snapshots.md)。

同一候选使用固定 MO `f964de9b…`、tester `309a0ca…`、未修改官方 SQL/result/comparator 和 READ COMMITTED 完整回放四份文件：`snapshot_restore_table_level.sql` **207/207**、`snapshot_restore_account_level.sql` **457/457**、`snapshot_restore_database_level.sql` **213/213**、`restore_cluster_simple.sql` **420/420**。四份 tester/runner exit 均为 0/0，failed/ignored/abnormal、未报告、未执行、超时、结果解析及基础设施诊断均为 0。真实服务探针 **34 步**通过恢复及真实重启后的系统目录、information schema、在线行、历史快照、新连接、主键等值点查和唯一键等值点查，两次进程 exit 0。逐命令、输入哈希和证据文件见[最终机器审计](../compatibility/results/2026-11-23-snapshot-restore-followup-final-audit-macos-arm64.json)。

本块只接受上述本地有界结果，`complete_official_table_file_accepted=true`、`complete_official_account_file_accepted=true`、`complete_official_database_file_accepted=true`、`unchanged_official_cluster_file_accepted=true` 均特指该候选与这四份文件；独立核验仍待执行，第一道门状态不由本会话宣布。内核全目标 `cargo check` 与八个聚焦目标通过；`make inventory` 两次有界执行未完成，全 workspace Clippy 有 14 个指向未修改位置的 lint 错误，Go race 为 **172 通过、2 失败**（字符串元数据与 DECIMAL 组合，相关 owner 未修改，历史归因 `Unverified`），`go vet` 通过，聚合 `make check` 未通过。完整 workspace 测试两次遇到 `_dyld_start` 停滞，重试完成 6 个目标、160 通过后停止，未计全量通过。账号拓扑变化、已删除账户、cluster→account、PITR、专门 crash/fault-injection、断电及格式迁移不在接受范围。SF1 与后续阶段未开始，`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`。未使用宿主 6001、业务容器或业务数据卷。

**Confirmed（2026-11-22 快照恢复第一道门，有界）：** 冻结 macOS arm64 二进制 SHA-256 `72a0f4fa33da494bce2ea91f5472e0ef04827682bdb24940ef5d93c0e6a41936` 完成集群与表级恢复验收。系统 `moadmin` 可创建 table/cluster 快照、执行六列 `SHOW SNAPSHOTS`、恢复单表，并在账号 tenant 集合不变时恢复集群。内部快照命名空间从活动系统目录统一隔离；新元数据使用格式 v78，旧记录由 serde 默认字段兼容。表恢复只替换目标表，集群恢复按 `(tenant, database)` 处理同名库并推进实际删除库的临时库代际。设计边界见 [ADR 0172](adr/0172-durable-account-cluster-snapshots.md)。

未修改的官方 `snapshot/cluster/restore_cluster_simple.sql` 使用固定 MO `f964de9b…`、tester `309a0ca…` 和 READ COMMITTED 完整通过 **420/420**，failed/ignored/abnormal、未报告、未执行、结果解析及基础设施诊断均为 **0**，runner/tester exit **0/0**；官方输入聚合哈希与历史 392/420 失败基线一致。真实服务探针 **30 步**通过表级历史读取和恢复、兄弟表保留、自增继续写入，以及同一数据目录真实进程重启后的 `mo_catalog`、information schema、普通查询、新连接和 table/cluster 历史读取。`relation_snapshots` **5/5**，七个相邻目标 **31 通过、4 个既有条件忽略、0 失败**，全目标 `cargo check` exit 0。逐命令、退出码、输入及日志哈希见[最终机器审计](../compatibility/results/2026-11-22-snapshot-restore-final-audit-macos-arm64.json)。

本块只接受上述有界范围。完整官方表级文件未回放，`complete_official_table_file_accepted=Unverified`；普通账号/跨账号恢复、account restore、账号拓扑变化、PITR、断电/崩溃/故障注入及格式迁移未验收。聚合 `make check` 未运行；`code_inventory.py` 确认保留查询改动中的 `aggregate` 依赖环，检查已停止且不计通过。SF1 TPC-H 与性能阶段未开始；`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`。未修改官方 case/result/comparator，未使用宿主 6001、业务容器或业务数据卷。

**Partially confirmed（2026-11-21 纠偏候选 c3）：** 同一冻结镜像 `mors:stage103-correction-c3` 已完成统一重放，wrapper exit 0、耗时 316 秒。1071 组配对为 `1063 match / 2 row_mismatch / 1 rust_error / 2 mo_error / 3 same_error`，相对 `8420c98` 有 28 项转为 match、无新增非匹配项；配对数不是独立能力数，`compare_exit=0` 也不代表功能对齐。最终八项按五类机制保留：READ ONLY 写入及连带行差异、MO 默认估计统计、protected_databases 双方同错、saved-result 两项双方同错，以及 MO 对 PREPARE `meta_scan` 的两项单侧错误。原始双方结果和分类见 `target/stage103-correction/final-difference-ledger-c3.json`，`framework_or_comparison_issues=[]`。

官方完整 TPCH 中，MO `1305/1305`，Rust `1254/1305`、51 failed；四份选定文件双方严格通过，snapshot 前置 `162/162`、cleanup snapshot `73/73`。Rust 剩余失败为 17 个独立查询直接失败、17 个 query-cache 同形失败和 17 个结果读取连带失败，直接机制包括 JOIN/扫描预算、`query interrupted` 和 q15 未支持形状；`query interrupted` 根因仍为 **Unverified**。未提高预算或逐语句修改预期，完整台账见 `target/stage103-correction/tpch-failure-ledger-c3.json`。

现成负载复验已完成并保留原始命令、版本、输入哈希、吞吐、p50/p95/p99、错误率和 CPU/内存/IO。MO 完成 mysqlslap smoke→tier3；Rust 在 smoke setup 的 `CREATE SCHEMA` 返回 1235，未形成 OLTP 性能对照。SF0.05 TPC-H 仅 q1/q6 通过 preflight；q1 因一次 `query interrupted` 取消性能资格，q6 三次结果完全一致，Rust 中位时延为 MO 的 430.87 倍。详见[纠偏候选 c3](same-host-comparison.md#8-纠偏候选-c3)及 `target/stage103-correction/benchmark/benchmark-summary-c3.json`。

本轮完整 `make check` 按安排取消，`make inventory` exit 0、库存 478 个代码文件。快照的专门 crash/fault-injection/format 测试未运行，不声明完整持久化验收；双方持久性配置不可比。`official_selected_accepted=true` 只覆盖四份选定文件，`feature_alignment_accepted=false`、`official_full_tpch_accepted=false`、`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`、`general_rust_performance_advantage_demonstrated=false`。

Partially confirmed（历史小数据基线）（第 103 块同机同负载对比框架，`8420c9836b694fdbd1959e288b9ee48d1bb5c981`）：`cmd/mors-compare`、`internal/compare` 与 `scripts/mo_compare.py` 已在独立双容器完成固定输入、统一 MySQL 客户端、逐语句正确性、原始时延、吞吐、cgroup 资源和在线存储测量。20 个能力场景覆盖第 82–101 块的代表形状，五个性能查询全部通过双方行值及列名 preflight，没有跳过。详见 [ADR 0171](adr/0171-same-host-comparison.md)与[冻结结果](same-host-comparison.md#6-历史冻结基线8420c98未通过功能门槛)。

1071 组配对比较保留 `match=1035`、`metadata_mismatch=25`、`row_mismatch=4`、`rust_error=2`、`different_errors=2`、`mo_error=2`、`same_error=1`，差异未计为通过。15000 次正式操作、100 次预热及 60 个批次错误均为 0。三个 MOI 小查询的 Rust 中位时延较低；TPCH q1/q6 的 Rust 中位时延为 MO 的 **43.01–63.51 倍**。最高容器 `memory.peak` 为 MO 1,127,612,416 bytes、Rust 28,536,832 bytes。持久性配置不等价，不能据此宣称通用 Rust 优势或量化解决 Go 性能问题。

官方完整 TPCH scope 中，MO 为 `1305/1305`、wrapper/tester exit 0/0，四份指定文件全严格通过；Rust 为 `917 success/388 failed`、exit 1/1，DDL `11/11` 与计数 `8/8` 通过，q1/q6 各 `0/2`。Rust 的 snapshot/restore 未实现并在后续产生 `unknown database tpch`，该失败不属于已观测的 q1/q6 值不一致；比较器独立重载后的原始行值和列名一致，官方严格结果仍不通过。

`same_host_comparison_framework_accepted=true`、`all_five_performance_queries_eligible=true` 仅接受本页固定范围。`selected_official_files_accepted_for_rust=false`、`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`、`general_rust_performance_advantage_demonstrated=false`、`equivalent_durability_demonstrated=false`。完整 MOI 产品、1009、make experiments、真实断电、满盘、生产规模和分布式场景未验收。未修改官方 case/result/tester/comparator，既有 `RSMetaData.java` 补丁保持原样。完整证据见[最终机器审计](../compatibility/results/2026-11-21-same-host-comparison-final-audit-macos-arm64.json)。

Confirmed（第 102 块可替换容器与非 6001 Compose）：`deploy/Dockerfile` 固定 Go 1.25.7、Rust 1.97.1 多阶段构建，Debian 运行时以 UID/GID 10001 执行；镜像记录源码 revision 和二进制 SHA256。`mors ping` 使用真实 MySQL 连接和 Ping 做认证健康检查。`ServeWithOptions` 仅在显式 `--allow-non-loopback` 时接受非 loopback listener，所有模式强制非空用户及密码；原 `Serve` 和 CLI 默认继续保持 loopback。独立 Compose 默认容器 `mors-mo`、卷 `mors-mo-data`、网络 `mors-moi`、宿主 `127.0.0.1:16001` 和 READ COMMITTED；Matrixflow override 保留 `mo` 服务网络身份并替换数据卷和启动配置。详见 [ADR 0170](adr/0170-container-replacement-listener.md)与[操作说明](container-replacement.md)。

最终镜像 `mors:stage102-c5dc274` 对应提交 `c5dc27440fb3c29ded95e6e7cef8c0ee52d695d7`，Linux arm64 二进制 SHA256 为 `8829dd95b61ec7a4c184a587c3c2a943bb10a253e61647db68be16fa44a37f66`。容器 fresh 空卷、双向宿主/容器网络认证、错误密码拒绝、DDL/DML、8 次重连、重启读回、独立卷挂载及镜像溯源等 18 项断言通过；focused fresh MOI 生命周期 exit 0，Matrixflow override 九项配置断言通过。两个并行 MO 容器 running/StartedAt 不变，本块资源及独立 Colima SSH 隧道已清理。首次容器验收因 macOS 宿主无 16001 listener 返回 2003 并 exit 1，最终通过独立 loopback 隧道完成；首次 override 断言误查网络键的失败也完整保留。宿主冻结候选 SHA256 为 `bdb0165bbed5f59ed7479548ce6bd6f9abff00992ed818d2c9beff61675ff93b`，完整 `make check`、`make inventory` 均 exit 0，库存为 **469 个代码文件、151419 物理行**。

同一宿主候选串行回放第 101 块的 **47 份**未改官方文件，最终为 **5765 success、2041 failed、30 ignored、0 abnormal**。相对原始基线新增成功 **265**、丢失成功 **0**、共同错误块变化 **144**；相对第 101 块新增成功 **181**、丢失成功 **0**、共同错误块变化 **86**。两组原始及无法配对新增错误行、错误迁移均为 **0**。7 份严格完整通过；40 份 runner exit 1，其中 39 份 tester exit 1，`metadata/information_schema.sql` 保留权限清理诊断并使 runner exit 1。`window/window.sql` 相对第 101 块新增 181 条成功且异常由 1 变为 0；本块产品范围为部署与监听，该变化的因果为 **Unverified**，完整窗口文件仍未通过。逐文件计数和退出码见[机器结果](../compatibility/results/2026-11-21-container-replacement-official-macos-arm64.json)及[回归记录](mo-regression.md#2026-11-21-可替换容器与非-6001-compose-汇集回放)。

`container_image_and_non_6001_compose_accepted=true`、`container_fresh_reconnect_restart_and_parallel_mo_preservation_accepted=true`、`matrixflow_override_config_accepted=true`、`focused_fresh_moi_lifecycle_in_container_accepted=true` 仅接受上述范围。部署行为没有直接官方 SQL 覆盖，`selected_official_files_accepted=false`、`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`。focused MOI 的 full/native/product/native-run 标记均保持 false。完整 Matrixflow 产品套件、1009、make experiments、真实断电、满盘恢复及第 103 块未运行。初次回放后核对记录未跟踪 `.worktrees/` 并 exit 1，来源为 **Unverified** 且现场保留；后续 tracked-only 核对 exit 0，MO/tester 输入及冻结候选未变。tester 仅保留既有 `RSMetaData.java` 补丁，官方输入和 Matrixflow 源码未改。完整证据见[最终机器审计](../compatibility/results/2026-11-21-container-replacement-final-audit-macos-arm64.json)。

Confirmed（第 101 块非流式结果响应合写）：真实 fresh MOI 经透明代理使用 go-sql-driver v1.9.3 时，`SELECT @@max_allowed_packet` 的最后一行和 EOF 分离读取会触发该版本已确认的借用缓冲覆盖。按固定 MO 响应缓冲机制，非流式结果由协议 owner 通过 16 KiB 有界缓冲统一刷新，小结果行和 EOF 同批交付；包边界、序号、字段、行值和流式 owner 不变。受控分包下旧驱动红、新驱动绿，协议 red/green 及保留批次代理下旧新驱动均已验证；真实 fresh MOI、完整 make check 和 47 份官方冻结回放均已在最终候选上完成，保留差异见本块汇集结果。详见 [ADR 0017](adr/0017-mysql-packet-budget.md#第-101-块补充非流式结果响应的有界合写2026-11-21)。

Confirmed（第 101 块匿名 ALTER FULLTEXT 修复）：`ALTER TABLE ... ADD FULLTEXT(column)` 的匿名索引可能由共同命名器分配带后缀的实际名称；写入路径现使用该名称定位新定义，不再按原列名产生 fatal 存储错误。官方同形 focused Rust 回归修复前复现 `new index definition is missing`，修复后完整 `fulltext` 目标 **6/6** 通过；最终冻结二进制与 47 份官方文件审计已完成，`fulltext2.sql` 为 **181/40/3/0**，较基线新增 4 条成功且丢失成功为 0。无存储格式、ABI、依赖或预算变化。详见 [ADR 0091](adr/0091-secondary-indexes.md#第-101-块补充匿名-alter-fulltext-使用实际生成名)。

Confirmed（第 101 块 Connector/J 初始化）：`character_set_results` 是会话状态，接受 `NULL`（按固定 MO 回读为空字符串）、`DEFAULT`、`SET NAMES` 和 `utf8mb4`，普通/`SESSION`/`@@session` 写法共用同一分派。当前 wire 保持 UTF-8，GLOBAL、参数化、数字值和其他转码字符集返回 1235，不接受完整 MySQL 结果转码。最小 Connector/J 8.0.15 建连、Rust red/green 及 Go 驱动 Unicode 往返已验证；完整门禁、focused MOI 和最终官方回归已在同一冻结候选上完成。详见 [ADR 0119](adr/0119-string-expansion.md#connectorj-初始化与结果字符集会话状态2026-11-21)。

Confirmed（第 101 块数值字符串默认值精度）：固定 MO `base_binder.go` 在目标类型已知时把十进制字面量原文作为字符串转换到目标类型。独立 fresh 固定 MO 实测 39 位小数和 66 位整数的 TEXT DEFAULT 分别精确保留 41、66 字节，`1e999` 在 parser 拒绝。Rust 非科学计数法的 TEXT/BINARY 数值默认值现复用该原文绑定及既有目标 assignment，不再受旧 DECIMAL65 中间转换限制；字符串写入 focused 7/7 通过，最终完整门禁和 focused MOI/官方回归均已完成。详见 [ADR 0119](adr/0119-string-expansion.md#数值-textbinary-默认值精确保留2026-11-21)。

Confirmed（第 101 块 MySQL index hint 与 JSON 文本等值）：SELECT/JOIN 支持 `USE/IGNORE/FORCE INDEX|KEY`、三种可选作用域、多个提示、空列表和 `PRIMARY`；表可见性及授权之后校验真实索引目录，未知索引返回 1176。提示不改变既有序扫描、主键或专用索引行源选择；DUAL、非 SELECT、普通 MSSQL table hint 和启用角色 remap 的 hint 查询显式拒绝。直接 JSON 列与文本只放行 `=`/`<>`，按 MO 的 JSON→VARCHAR 规则去字符串引号、规范化 object/array 空格并转换 JSON null/布尔，SQL NULL 和排序比较边界不变。独立 MO 4.2.6 实测与 focused red/green 证据位于 `target/stage101-verification/`；索引、JOIN、DUAL、JSON 和角色 remap 相邻测试通过，真实 focused MOI 与最终冻结回归已完成。详见 [ADR 0090](adr/0090-json-columns.md)、[ADR 0091](adr/0091-secondary-indexes.md)。

Confirmed（第 101 块 `protected_databases` 并发锁顺序）：真实 READ COMMITTED fresh MOI 采样确认 `SET GLOBAL` 持有缓存写锁并等待数据库写者时，持写者读取 GLOBAL 会形成循环等待。当前实现等待写许可前释放缓存锁，取得许可后重新校验值，并在同一写许可内按提交顺序发布缓存。focused 回归修复前 exit 101，修复后通过；focused MOI fresh 和最终冻结回归已完成。详见 [ADR 0162](adr/0162-protected-databases.md)。

Confirmed（第 101 块 ODKU 版本差异与 saga checkpoint）：独立 MO 4.2.6 空实例实测确认，自增主键无冲突而 `(saga_id,step_index)` 复合唯一索引冲突时，MOI 的 `INSERT ... ON DUPLICATE KEY UPDATE` 更新既有步骤行；普通显式主键表的单个二级唯一冲突也更新。固定 MO revision 的官方用例对这些形状保留 1062。Rust 复用同一 `DuplicateState`，在主键无冲突且所有唯一冲突指向同一行时选择该行更新，覆盖 saga `pending → running → completed`，不添加表名或语句特例；跨不同旧行的多个唯一冲突仍按固定 MO 返回 1062，而 4.2.6 实测选择定义顺序的首个冲突。4.2.6 探针的冲突更新 affected rows 为 2，Rust 保持既有每替换行计 1。focused red 已复现 1062，修复及相邻五个测试目标合计 37/37 通过；focused MOI fresh 与最终冻结回归已完成。详见 [ADR 0127](adr/0127-insert-on-duplicate-key-update.md)。

Confirmed（第 101 块有界布尔链）：Matrixflow 生产 repository 每批 100 个身份的 `(三项 AND) OR ...` 查询由完整 statement 的 128 绝对 AST 深度上限容纳，sqlparser recursion limit 24 保持不变。相同 AND/OR 的 maximal chain 独立限制 512 个操作数；parser 在小链上保留原 AST，达到阈值后按从左到右的叶顺序构造平衡树，避免递归 Visitor、Clone、Drop 和求值在 8 MiB 栈上溢出。深度和宽度错误分开，100/256 项原形状通过，513 项显式拒绝。混合嵌套及其他表达式不变，64 列、16 MiB 扫描/写集和 4 MiB 表达式结果预算不变。真实生产 repository 修复前已复现 `SQL expression depth exceeds 24`；最终二进制上的生产 repository 和 focused MOI fresh 验收已完成。

Confirmed（fresh MOI 启动与租户链路，第 101 块）：动态 `mo_account` 现包含 `account_id/account_name/status/created_time/comments`。新账号保存 UTC 创建时间，目录状态为当前实现支持的 `open`；内建 `sys` 和历史账号没有可证明的创建时间时返回 NULL，评论保持 NULL。账号、用户、角色和授权 DDL 的自定义分派接受语句主体之前的 SQL 注释，主体注释及未支持选项继续显式拒绝。认证用户名在没有原始 `:` / `#` 时接受大写 `%3A` 账号分隔符，与固定 MO 和 Matrixflow `url.QueryEscape` DSN 一致；原始分隔符优先，小写 `%3a` 及混合分隔符不隐式解码。保存查询结果变量接受语句主体前的 SQL 注释，主体注释、参数和未支持选项仍显式拒绝。数据库级七项 MOI DDL 权限支持逗号列表并在同一事务完成全部角色和权限写入。初始管理员可被授予或撤销自定义角色，动态 `mo_user_grant` 保留内建 `public/accountadmin` 并回读真实 membership/grant option；内部保留成员用户 ID 0 仅在 v77 的非系统租户有效，目录外部用户 ID 仍为 2。普通用户授权保持原格式路径。动态 `mo_user.default_role` 复用普通用户持久角色 ID 和内建身份目录 ID，可按真实角色 ID JOIN `mo_role`，角色重命名与重开保持一致，不新增存储格式。真实 fresh MOI RC、8 次重连、重启目录和生产 repository 已在最终冻结候选完成 focused 验收；接受范围不含完整 Matrixflow 产品套件或完整开发替换达标线。协议侧 SQL 文本和单 wire 命令各限 4 MiB，native JSON 请求信封限 8 MiB，每语句 prepared long data 保持 4 MiB。完整排序/native/wire 响应独立限 8 MiB，单个表达式结果、DISTINCT 状态和保存查询结果记录仍使用原有预算。SAVEPOINT 与 RELEASE SAVEPOINT 按固定 MO 返回成功空操作，不在 autocommit=0 时独立创建隐式事务；ROLLBACK TO SAVEPOINT 明确返回 1235，完整 ROLLBACK 语义不变。

Confirmed（第 101 块发布订阅分派补充）：Matrixflow 租户连接器添加的 `/* cloud_nonuser */` 等语句主体前注释可进入 CREATE/ALTER/DROP PUBLICATION、CREATE DATABASE FROM PUBLICATION 及 SHOW 分派；语句主体注释、PREPARE 和参数仍按原边界拒绝，不改变 v75 事实、权限或目录语义。

最终同一 SHA256 `91a46b46f37a50323cece0d3f01ceeffaa9af1d0a9313615a984d15023765f7d`（mtime `2026-11-21 11:35:00 +0800`，size 43309298）完成完整 `make check` 和 `make inventory`，库存为 **469 个代码文件、151315 物理行**。未修改 Matrixflow `86f6cd7f…` 的 fresh `TestFeatureSuiteWorkspaceLifecycleUsesProductSDK` 在 READ COMMITTED、空数据和隔离端口 16101 上 exit 0，覆盖 system/tenant schema、seed、系统资源、三类 worker、账号/用户/默认角色和运行时停止。8 次重连及重启目录均为 3 accounts、1 user、2 roles、2 user grants、35 role privileges；生产 work-item repository 的 100 条批量及 207315 字节单条写入和读回通过。日志保留 `scope_full=false`、`native_complete=false`、`product_complete=false`、`native_run_passed=false`，接受范围仅为 focused 生命周期。

同一候选串行回放第 82–100 块及 `comment/comment.sql` 共 **47 份**未改官方文件，`metadata_compared=true`。合计成功从 **5500** 增至 **5584**，新增成功 **84**，丢失成功、原始及无法配对新增错误行、错误迁移均为 **0**，共同错误块变化 **95** 处。7 份严格完整通过，40 份 tester/runner exit 均为 1；`metadata/information_schema.sql` tester exit 0 但清理权限诊断使 runner exit 1。最终保留 **2221 failed、30 ignored、1 abnormal** 和两处与基线一致的文件级清理诊断，423 个最终及 423 个基线证据产物全部复核。逐文件计数、真实退出码和剩余失败见 [MO 回归记录](mo-regression.md#2026-11-21-fresh-moi-启动租户链路与第-82100-块汇集回放)、[逐文件结果](../compatibility/results/2026-11-21-fresh-moi-official-macos-arm64.json)及[最终机器审计](../compatibility/results/2026-11-21-fresh-moi-final-audit-macos-arm64.json)。

`focused_fresh_moi_lifecycle_accepted=true`、`fresh_account_user_default_role_reconnect_accepted=true`、`production_workitem_repository_probe_accepted=true`、`official_no_lost_success_or_unmatched_added_error_rows=true` 只接受上述有界范围。`selected_official_files_accepted=false`、`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`。官方 case/result/resources/comparator 与 Matrixflow 源码未改；tester 仅保留既有 `RSMetaData.equals` null/列数防护，补丁与冻结 `tester-pj.patch` 逐字一致。未跑完整 Matrixflow 产品套件、1009、make experiments、真实断电或满盘恢复；未清理 target，未触碰 6001、现有 MO 容器或既有数据，第 102、103 块未执行。

Confirmed（Publication / Subscription 与动态目录，`ec2e7ba0…`，2026-11-20）：v75 在同一 redb 事务保存发布定义和实际订阅，订阅库保留本地 `DATABASES/DATABASE_IDS` 身份，读取时以发布者租户键解析实时 schema、表、行、索引、视图和 CLONE 来源。支持发布 DDL、授权、目标账号订阅库、固定 8/9 列 SHOW、动态 13/12 列 `mo_pubs/mo_subs` 和状态 0/1/2；`mo_tables/mo_columns` 与 information_schema 使用相同事实合并有效订阅关系。写路径在目标分类阶段拒绝订阅库 DML、DDL 和 LOAD。目录扫描限 16 MiB/100,000 条，既有 64 列和 16 MiB 扫描/写集预算不变。详见 [ADR 0169](adr/0169-publication-subscription.md)。ABI 14、feature bits 31 不变，无新增依赖、wire 或 spill。

订阅库中的表别名不支持表级 GRANT、REVOKE 或 GRANT OWNERSHIP；这些操作在写入权限元数据之前明确拒绝。

最终同一 SHA256 `ec2e7ba080387df33fcd122cd32d38cc435d92b021bdb2fc2784a407021f4157`（mtime `2026-11-20 18:24:18 +0800`，size 43159666）串行回放五份未改官方文件，`metadata_compared=true`：pub_sub 从 **17/20/0/0** 变为 **36/1/0/0**，pub_sub2 从 **153/201/0/0** 变为 **256/98/0/0**，pub_sub3 从 **36/35/0/0** 变为 **59/12/0/0**，pub_sub4 从 **5/4/0/0** 变为 **8/1/0/0**，publish_subscribe 从 **62/193/0/0** 变为 **191/64/0/0**。合计新增成功 **277**，丢失成功、原始及无法配对新增错误行、错误迁移均为 **0**，共同错误块变化 **97** 处。五份 tester/runner exit 均为 **1**，没有 strict complete scope。45 个最终产物及 45 个基线产物见[逐文件结果](../compatibility/results/2026-11-20-publication-subscription-official-macos-arm64.json)。

最终 25 个 Rust 目标 **124 通过、0 失败、11 个条件忽略、1 个显式排除**，其中发布订阅 **5/5** 含真实 v74 reader，故障/强杀恢复另 **1/1**。集中测试覆盖 Matrixflow 原 SHOW/JOIN/聚合形状、跨租户实时读取、表子集、事务快照和回滚、只读边界、授权状态、后建账号、重开、DROP 清理、损坏记录和旧 reader 拒绝。候选 make build（107.01 秒）、版本检查、全目标 Clippy（389.48 秒）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **467 个代码文件、147586 物理行**。聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。详见[机器审计](../compatibility/results/2026-11-20-publication-subscription-final-audit-macos-arm64.json)。

`matrixflow_publication_subscription_shapes_accepted=true`、`live_read_only_subscription_and_dynamic_catalogs_accepted=true`、`v75_fault_and_sigkill_recovery_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=false`、`selected_official_files_accepted=false`、`user_development_replacement_line_complete=false`。

五份官方文件保留 **1、98、12、1、64** 条失败，完整 MO 发布订阅语法和分布式对象复制未接受。真实 Matrixflow 启动留到第 101 块；既有 account_directory 格式断言继续单列排除且不计通过。未跑 1009 或 make experiments，真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-publication--subscription-与动态目录)。

Confirmed（有界 S3 Parquet LOAD DATA URL，`6aa36bc5…`，2026-11-20）：专用 parser 接受 Matrixflow 多行双引号 S3OPTION、反引号两段表名和 `PARALLEL 'TRUE';`，本地 option map 与 S3 共用 Parquet 记录转换。INSERT 权限、ownership、protected_databases、临时表和系统表检查先于 I/O，PREPARE 无文件或网络请求。S3 使用静态凭证、path-style、HEAD/ETag 条件 range GET、禁用重试、5 秒连接和 30 秒请求总超时，并每 10ms 检查取消。输入、转换行和最终写集限 16 MiB，最多 100,000 行、schema 深度 32、节点 4096；64 列预算不变。目标类型 assignment、默认值、约束、索引、外键和事务原子性复用 INSERT owner，nested JSON 使用现有 MO 分隔符。新增五个锁定直接依赖，Arrow 未启用；主库格式 v74、ABI 14、feature bits 31、wire 和 spill 不变。详见 [ADR 0168](adr/0168-parquet-load-data.md)。

最终同一 SHA256 `6aa36bc508d29c00cd1f075cf49ae016d4aee332d5959ff9ec02220f72d6465e`（mtime `2026-11-20 15:16:20 +0800`，size 42896178）串行回放两份未改官方文件，`metadata_compared=true`：load_data_parquet 从 **87/101/0/0** 变为 **142/46/0/0**，新增 **55** 条成功；load_data 保持 **183/180/2/0**。两份丢失成功、原始及无法配对新增错误行、错误迁移均为 **0**，共同错误块变化 **128** 处。两份 tester/runner exit 均为 **1**，没有 strict complete scope。18 个最终产物及 18 个基线产物见[逐文件结果](../compatibility/results/2026-11-20-parquet-load-data-official-macos-arm64.json)。

最终 16 个 Rust 目标 **81 通过、0 失败、6 个条件忽略、2 个显式排除**，其中 Matrixflow 原 S3 语句 focused **2/2**。覆盖本地/S3、类型/NULL/nested、时间与 DECIMAL、事务 ROLLBACK、重复键原子性、权限先于网络、直接与 SQL PREPARE 无 I/O、取消、16 MiB 和诊断脱敏。候选 make build（109.93 秒）、版本检查、全目标 Clippy（425.87 秒）、focused Clippy、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **462 个代码文件、144802 物理行**。聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。详见[机器审计](../compatibility/results/2026-11-20-parquet-load-data-final-audit-macos-arm64.json)。

`matrixflow_s3option_original_shape_subscope_accepted=true`、`typed_transactional_parquet_write_subscope_accepted=true`、`authorization_cancellation_budget_and_redaction_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=false`、`selected_official_files_accepted=false`、`user_development_replacement_line_complete=false`。

官方文件保留 **46、180** 条失败及后者 **2** 条官方忽略。单文件 Parquet 之外的 LOAD 来源和修饰符继续显式拒绝，Parquet page 解压不构成完整压缩炸弹隔离；真实 MinIO/云 S3 和 Matrixflow 进程留待对应集成验收。两条 time_columns 旧格式断言单列排除且不计通过。未跑 1009 或 make experiments，真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-有界-s3-parquet-load-data-url)。

Confirmed（ALTER ROLE 行列规则与 remap hint，`bea3290e…`，2026-11-20）：格式 v74 在 `role_rewrite_rules_v1` 持久化租户、稳定角色 ID、规范化表名和 SELECT-like 规则，在 `role_rewrite_grant_times_v1` 保存秒级授权时间。`SHOW RULES` 与动态 `mo_role_rule` 读取同一事务事实；session-only `enable_remap_hint` 在 Bind 前把普通 SELECT 表源替换为规则派生查询。rewrite 使用 primary → 直接 secondary → BFS 继承顺序，直接和每层继承按 `(granted_time, role_id)` 排序；普通授权、SET ROLE 和既有继承遍历保持原顺序。兼容输出列及表达式的规则使用 `UNION DISTINCT`，不可合并形状由后规则生效。历史授权时间回填 0，新增或 option 改变刷新时间，无变化重复授权保持时间，撤权与对象/账号删除清理规则和时间。真实 v73 reader 拒绝 v74。详见 [ADR 0167](adr/0167-role-rewrite-rules.md)。ABI 14、feature bits 31 不变，无新增依赖、wire 或 spill。

最终同一 SHA256 `bea3290ea132ffe12a95b15b513fa79f308d7f02a1003d3ddf5c8280f9355831`（mtime `2026-11-20 13:32:31 +0800`，size 29590546）串行回放未改 `zz_accesscontrol/role_rule.sql`，`metadata_compared=true`：从 **94/42/0/0** 变为 **136/0/0/0** 严格完整通过，tester/runner exit 均为 **0**。新增成功 **42**，丢失成功、原始及无法配对新增错误行、错误迁移和共同错误块变化均为 **0**；9 个最终产物及 9 个基线产物见[逐文件结果](../compatibility/results/2026-11-20-role-rewrite-rules-official-macos-arm64.json)。

最终 28 个 Rust 目标 **117 通过、0 失败、15 个条件忽略、1 个显式排除**，真实 v73 old-reader 条件测试另 **1/1**，故障/强杀恢复另 **1/1**。集中测试覆盖 Matrixflow 原 DDL/探针、真实行过滤和列投影、角色继承、授权时间优先级、规则合并、PREPARE、撤权、重开、多租户和清理。候选 make build（68 秒）、版本检查、全目标 Clippy（514 秒）、cargo check、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **460 个代码文件、143558 物理行**。聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。详见[机器审计](../compatibility/results/2026-11-20-role-rewrite-rules-final-audit-macos-arm64.json)。

`role_rewrite_rule_storage_and_catalog_subscope_accepted=true`、`grant_time_ordered_remap_and_merge_subscope_accepted=true`、`format_v74_fault_recovery_and_previous_reader_rejection_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=true`、`role_rule_official_file_accepted=true`、`matrixflow_original_shapes_covered_by_focused_tests=true`、`selected_official_files_accepted=true`、`user_development_replacement_line_complete=false`。

改写只覆盖普通 SELECT 表源；DML/DDL 不扩张。第 98 块验收时带 table hints、partitions、table arguments、version、ordinality 或 JSON path 的表源保持原状；第 101 块起，启用 remap 且带 MySQL index hint 的表源显式拒绝，其他形状保持原边界。规则扫描限每租户 4096 条。真实 Matrixflow 启动留到第 101 块；未修改的 account_directory 格式断言继续单列排除且不计通过。未跑 1009 或 make experiments，真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-alter-role-行列规则与-remap-hint)。

Confirmed（REFERENCE、INDEX 与 SHOW TABLES 转授选项，`98b910c0…`，2026-11-20）：表级 REFERENCE、INDEX 和 SHOW TABLES grant option 复用现有位图、角色继承、授撤权与动态 `mo_role_privs`，覆盖 Matrixflow 原组合授权、转授、非级联撤权、重启和多租户清理。INDEX 直接/继承授权可执行 CREATE/DROP INDEX；SHOW TABLES option 可转授真实目录可见性，普通 SHOW TABLES 授权保持旧格式路径。普通角色转授预检已覆盖全部新增位。格式 v73 扩展表权限位及 SHOW TABLES option，旧格式新位、未知位、孤儿 option 和 account 作用域误用均 fail-closed，真实 v72 reader 拒绝 v73。REFERENCE 只交付权限事实，固定 MO 当前没有独立执行分派。详见 [ADR 0166](adr/0166-extended-grant-options.md)。ABI 14、feature bits 31 不变，无新增依赖、wire 或 spill。

最终同一 SHA256 `98b910c013d356a3a090409bb02e25263a0b94ae79c6633aa3927b981a4518ca`（mtime `2026-11-20 12:22:55 +0800`，size 29391458）串行回放两份未改官方文件，`metadata_compared=true`：grant_privs_role 从 **178/48/0/0** 变为 **182/44/0/0**，新增第 **187、189、192、222** 行成功；show6 保持 **5/0/0/0** 严格完整通过且 success/error 逐字一致。丢失成功、原始及无法配对新增错误行、错误迁移和共同错误块变化均为 **0**。18 个最终产物及 18 个基线产物见[逐文件结果](../compatibility/results/2026-11-20-extended-grant-options-official-macos-arm64.json)。

最终 24 个 Rust 目标 **103 通过、0 失败、13 个条件忽略、1 个显式排除**，真实 v72 old-reader 条件测试另 **1/1**。集中测试覆盖 Matrixflow 原授权、直接/继承/转授 INDEX DDL、SHOW TABLES 真实可见性、目录 ID/层级/option、重复授权去 option、非级联撤权、重开、对象/角色/账号清理、多租户和损坏元数据。候选 make build（68 秒）、版本检查、全目标 Clippy（514 秒）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **458 个代码文件、141738 物理行**。聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。详见[机器审计](../compatibility/results/2026-11-20-extended-grant-options-final-audit-macos-arm64.json)。

`extended_table_grant_and_index_ddl_subscope_accepted=true`、`show_tables_delegation_and_visibility_subscope_accepted=true`、`format_v73_and_previous_reader_rejection_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=true`、`show6_official_file_accepted=true`、`matrixflow_original_shapes_covered_by_focused_tests=true`、`selected_official_files_accepted=false`、`user_development_replacement_line_complete=false`。

grant_privs_role 保留 **44** 条失败，runner/tester exit 为 **1**。REFERENCE 没有新增独立执行分派；真实 Matrixflow 启动留到第 101 块。未修改的 account_directory 格式断言继续单列排除且不计通过。未跑 1009 或 make experiments，真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-referenceindex-与-show-tables-转授选项)。

Confirmed（授权目录动态 readback 与物理 creator，`949c4838…`，2026-11-20）：`mo_user_grant/mo_role_grant/mo_role_privs` 从当前事务 `View` 中的身份、membership/options、角色继承和既有授权记录动态投影，覆盖内建及普通多租户身份、角色继承与撤权、account/database/table/view/ownership、真实 `obj_id` 和 `privilege_level`。身份 ID 复用稳定无损映射；table/view 的数据库通配和精确对象分别使用 database ID 与 `Schema.id`，删除对象或角色后 JOIN 不留下 phantom 行。格式 v72 在 ownership marker 保存 creator，DDL、显式授撤权和重开保持物理 owner；无 principal 管理会话的 owner 保持 NULL。Matrixflow 权限协调、IAM 和 owner JOIN 原查询均有直接测试。详见 [ADR 0165](adr/0165-privilege-catalog-readback.md)。ABI 14、feature bits 31 不变，无新增依赖、wire 或 spill。

最终同一 SHA256 `949c483820dc2ed49c441298fb6bd6bd257ee41cdf6cf02f62d3a8fc3ca71371`（mtime `2026-11-20 11:32:10 +0800`，size 29391362）串行回放两份未改官方文件，`metadata_compared=true`：grant_privs_role 从 **162/64/0/0** 变为 **178/48/0/0**，新增成功 **16**；create_user_default_role 保持 **122/5/0/0** 且 success/error 逐字一致。两份丢失成功、原始及无法配对新增错误行、错误迁移均为 **0**，首份共同错误块在第 **66、76、110、189** 行发生变化；tester/runner exit 均为 **1**，无 strict complete scope。18 个最终产物及 18 个基线产物见[逐文件结果](../compatibility/results/2026-11-20-privilege-catalog-readback-official-macos-arm64.json)。

最终 13 个 Rust 目标 **61 通过、0 失败、7 个条件忽略、1 个显式排除**，其中授权目录集中测试 **6/6**，覆盖目录 schema、membership/继承生命周期、真实 ID/层级/creator、多租户、损坏元数据和 Matrixflow 原查询。候选 make build（65 秒）、版本检查、全目标 Clippy（516 秒）、cargo check、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **457 个代码文件、141147 物理行**。聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。详见[机器审计](../compatibility/results/2026-11-20-privilege-catalog-readback-final-audit-macos-arm64.json)。

`transactional_privilege_catalog_subscope_accepted=true`、`real_identity_object_id_and_owner_join_subscope_accepted=true`、`format_v72_physical_creator_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=false`、`official_files_directly_cover_dynamic_privilege_catalogs=true`、`matrixflow_original_shapes_covered_by_focused_tests=true`、`selected_official_files_accepted=false`、`user_development_replacement_line_complete=false`。

两份官方文件分别保留 **48、5** 条失败，四个共同错误块仍与官方预期不同。REFERENCE、INDEX 和 SHOW TABLES grant option 留到第 97 块；真实 Matrixflow 启动留到第 101 块。未修改的 account_directory 格式断言继续单列排除且不计通过。未跑 1009 或 make experiments，真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-授权目录动态-readback-与物理-creator)。

Confirmed（MOI 身份、隐藏列与关系统计，`0d74c320…`，2026-11-20）：实现 `current_account_id()` 和 mo_user/mo_role/mo_account 稳定 ID；sys/root、普通租户初始 admin 及内建角色遵循 MO 保留 ID，普通用户/角色通过共享 helper 将持久 ID 无损加 2，跨重启稳定。`mo_columns.att_is_hidden` 从当前 Schema 和隐藏主字段 owner 派生；`mo_tables.rel_createsql` 与 SHOW CREATE 共用 `create_table_sql`，回读当前事务中的 BASE TABLE 定义。`mo_table_rows/mo_table_size` 在当前租户、同一事务 `View` 上完整扫描，空表返回 0，NULL 参数传播 NULL；字节口径为 redb 行值字节。详见 [ADR 0164](adr/0164-moi-identity-and-relation-statistics.md)。主库最大格式 v71、ABI 14、feature bits 31 不变。

最终同一 SHA256 `0d74c3207eadc15175af0f335f2838e9dbd18cb5f8e41870dae707fe2fba4672`（mtime `2026-11-20 09:44:04 +0800`，size 29121762）串行回放两份未改官方文件，`metadata_compared=true`：information_schema 基线与最终均为 **2/0/0/0**、tester exit **0**，success/error 逐字一致；两者均保留相同语义的 drop database 权限清理诊断，因此 runner exit **1**、状态 blocked。information_schema_statistics 保持 **32/0/0/0** 严格完整通过，runner/tester exit **0**。新增/丢失成功、原始及无法配对新增错误行、共同错误块变化均为 **0**；18 个最终产物及 18 个基线产物见[逐文件结果](../compatibility/results/2026-11-20-moi-identity-relation-statistics-official-macos-arm64.json)。

最终八个 Rust 目标 **37 通过、0 失败、3 个条件忽略、1 个显式排除**，覆盖内建/普通身份、重启稳定、多租户同库表名、MOI metadata discovery JOIN、隐藏列、DDL/ALTER 回读、空表、NULL、未提交与回滚统计。候选 make build（64 秒）、版本检查、全目标 Clippy（411 秒）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **455 个代码文件、138901 物理行**。聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。详见[机器审计](../compatibility/results/2026-11-20-moi-identity-relation-statistics-final-audit-macos-arm64.json)。

`moi_identity_catalog_subscope_accepted=true`、`hidden_column_and_create_sql_readback_subscope_accepted=true`、`same_transaction_relation_statistics_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=true`、`selected_official_files_accepted=false`、`official_files_directly_cover_new_functions_and_fields=false`、`user_development_replacement_line_complete=false`。

选定官方文件不直接覆盖新函数和字段；`mo_table_size` 不声明等同 MO 对象存储估算或磁盘占用。未修改的 account_directory 格式断言单列排除且不计通过。完整授权目录、pub/sub 和真实 Matrixflow 启动留到后续块；未跑 1009 或 make experiments，真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-moi-身份隐藏列与关系统计)。

Confirmed（保存查询结果与 result_scan/meta_scan，`78eb708d…`，2026-11-20）：实现账号级 GLOBAL/SESSION 保存开关、大小和超时变量，SET GLOBAL 仅允许管理角色，真实语句 UUID、11 项 `last_query_id()` 历史、原始 Cell/Schema 的 `result_scan` 以及 13 列 `meta_scan`。独立 `query_results.redb` sidecar 原子保存元数据和行，支持事务回滚、重连、过期、DROP ACCOUNT/orphan 清理和格式/损坏校验。当前角色重新复核保存 SQL 来源表及实际嵌套 UUID 依赖，metadata 额外要求保存角色。主库最大格式 v71、sidecar v1；详见 [ADR 0163](adr/0163-saved-query-results.md)。ABI 14、feature bits 31 不变。

历史保存结果候选：V2 快照来源以执行时的原对象和快照身份保存，读取时重新检查当前角色对原对象的权限；已删除快照不再用于解析物化结果。同名新对象的表级授权不能代替旧对象授权，这与 MO 4.2.8 探针观察到的同名替代表授权可读不同。V1 快照、混合持久视图或临时来源及无法识别的来源形状拒绝保存。旧 sidecar 记录沿原路径读取，新增来源字段损坏时拒绝；验证范围与结果以本轮测试日志为准，不代表官方全量兼容。

最终同一 SHA256 `78eb708d199e57edcf2b4bc306665a7059b2cce49c805b2e211609b7b59cf1d8`（mtime `2026-11-20 09:11:38 +0800`，size 29102322）串行回放三份未改官方文件，`metadata_compared=true`：保存结果主文件从 **28/100/0/0** 变为 **42/86/0/0**，query_result 从 **95/101/0/0** 变为 **158/38/0/0**，cloud 从 **91/94/1/0** 变为 **147/38/1/0**。合计新增成功 **133**、丢失成功 **0**、原始及无法配对新增错误行 **0**，共同错误块变化 **60** 处；未执行、未报告、上游跳过、结果解析和基础设施诊断、文件级超时均为 0。27 个最终产物及 27 个基线产物见[逐文件结果](../compatibility/results/2026-11-20-saved-query-results-official-macos-arm64.json)。

保存结果集中测试 **8/8**、commit 前后故障与子进程强杀恢复 **2/2**；最终十个相邻 Rust 目标 **35 通过、0 失败、3 个既有条件忽略、0 排除**，合计 **43 个集成测试通过**。候选 make build（68 秒）、版本检查、全目标 Clippy（355 秒）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **455 个代码文件、138492 物理行**。聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。详见[机器审计](../compatibility/results/2026-11-20-saved-query-results-final-audit-macos-arm64.json)。

`matrixflow_saved_result_round_trip_subscope_accepted=true`、`sidecar_fault_recovery_subscope_accepted=true`、`current_role_and_nested_dependency_authorization_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=false`、`selected_official_files_accepted=false`、`user_development_replacement_line_complete=false`。

三份官方 runner/tester exit 均为 **1**，分别保留 **86、38、38** 条失败，cloud 另有 **1** 条官方忽略；60 处共同错误块变化完整留档。sidecar 不兼容 MO objectio 文件路径，未标记 SELECT、失败语句、无列 DML 和 internal SQL 不保存。未运行真实 Matrixflow SQL editor/worker 进程；未跑 1009 或 make experiments，真实断电和满盘恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。工作树内新 Rust 测试二进制复制到 /tmp 后串行执行。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-保存查询结果与-result_scanmeta_scan)。

Confirmed（protected_databases 全局变量与写保护，`5250ee47…`，2026-11-20）：按 MatrixOne 4.2.6 独立空实例实测及 Matrixflow 原 SQL 实现账号级 GLOBAL 持久值、SESSION 连接快照、SHOW 两列回读和 `SELECT @@...`。普通角色对保护库只读，DDL/DML/DROP DATABASE 在真实目标解析后、执行前拒绝，覆盖零行 UPDATE/DELETE；普通库、SELECT、临时 CREATE 和管理探针保留既有行为。原始列表保留空格和大小写，匹配 trim 且数据库名大小写不敏感；非空列表不能直接清空。DROP ACCOUNT 清理设置，重开校验租户归属和元数据。首次非空 SET 升至格式 v71，空赋值不升版。详见 [ADR 0162](adr/0162-protected-databases.md)。ABI 14、feature bits 31 不变。

最终同一 SHA256 `5250ee475170b66a3e7088845309be04d66ebf955bdc085967c35f38995cbce3`（mtime `2026-11-20 08:07:30 +0800`，size 28912962）串行回放未改官方 `system_variable/system_variables_new.sql`，`metadata_compared=true`：基线与最终均为 **29/111/0/0**，新增成功、丢失成功、原始新增错误行、无法配对新增错误行、共同错误块变化均为 **0**，success/error 逐字一致。异常、未执行、未报告、上游跳过、结果解析及基础设施诊断、文件级超时均为 0；9 个最终产物及 9 个有效基线产物见[逐文件结果](../compatibility/results/2026-11-20-protected-databases-official-macos-arm64.json)。

protected_databases 集中测试 **4/4**；最终十个相邻 Rust 目标为 **33 通过、0 失败、7 个条件忽略、1 个显式排除**，合计 **37 个集成测试通过**，故障/强杀恢复另 **1/1**。候选 make build（62 秒）、版本检查、全目标 Clippy（386 秒）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **453 个代码文件、136417 物理行**。聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。详见[机器审计](../compatibility/results/2026-11-20-protected-databases-final-audit-macos-arm64.json)。

`matrixflow_read_modify_write_subscope_accepted=true`、`tenant_isolation_restart_and_drop_cleanup_subscope_accepted=true`、`ordinary_role_read_only_and_admin_probe_subscope_accepted=true`、`format_v71_fault_and_child_process_recovery_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=true`、`selected_official_files_accepted=false`、`official_file_directly_covers_protected_databases=false`、`user_development_replacement_line_complete=false`。

固定 MO revision 没有 protected_databases 定义或直接官方案例，参考语义来自独立 4.2.6 实测；官方文件其余 **111** 条失败完整留档。一个未修改的 account_directory 格式断言首次失败后显式排除，未做独立基线二进制因果实验且不计通过。未跑 1009 或 make experiments；未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。工作树内新 Rust 测试二进制复制到 /tmp 后串行执行。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-protected_databases-全局变量与写保护)。

Confirmed（有界 ROW_NUMBER 窗口编号，`f7f182a6…`，2026-11-20）：支持无参数 `ROW_NUMBER() OVER (PARTITION BY ... ORDER BY ...)`，返回非空 INT，在 WHERE/HAVING 后按类型化分区键编号。普通 ORDER BY 与窗口共用排序方向、NULL 和稳定同分规则；窗口 ORDER BY 不隐式决定最终结果顺序。支持多窗口、JOIN、聚合输出、PREPARE、取消、4 MiB 状态预算和 Matrixflow `data_share.go` 的派生表 `command_rank=1` 原形状。详见 [ADR 0161](adr/0161-row-number-window.md)。最大格式 v70、ABI 14、feature bits 31 不变。

最终同一 SHA256 `f7f182a6f7c5f99afbc9cad012232e7c0fecae6622a4ce136f5db25d1c17f351`（mtime `2026-11-20 07:24:49 +0800`，size 28842706）串行回放未改官方 `window/window.sql`，`metadata_compared=true`：基线 **542/524/3/1**，最终 **557/509/3/1**，新增成功 **15**、丢失成功 **0**、原始新增错误行 **0**、无法配对新增错误行 **0**、共同错误块变化 **5**。异常外的未执行、未报告、上游跳过、结果解析及全局基础设施诊断、文件级超时均为 0；基线与最终各有一次相同语义的 drop database 写事务文件级基础设施诊断。9 个最终产物及 9 个有效基线产物见[逐文件结果](../compatibility/results/2026-11-20-row-number-official-macos-arm64.json)。

ROW_NUMBER 集中测试 **5/5**；最终八个 Rust 目标为 **49 通过、0 失败、1 个条件忽略、0 排除**。候选 make build（62 秒）、版本检查、全目标 Clippy（433 秒）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **451 个代码文件、135514 物理行**。聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。详见[机器审计](../compatibility/results/2026-11-20-row-number-final-audit-macos-arm64.json)。

`row_number_partition_order_subscope_accepted=true`、`row_number_post_filter_aggregate_join_subscope_accepted=true`、`matrixflow_latest_command_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=false`、`selected_official_files_accepted=false`、`official_covers_matrixflow_original_shapes=false`、`full_window_file_accepted=false`、`user_development_replacement_line_complete=false`。

命名窗口、frame、RANK/DENSE_RANK/其他窗口函数、WHERE 窗口谓词和 JSON 窗口键未接受；官方文件其余 **509 failed、3 ignored、1 abnormal** 及 **5** 处共同错误块变化完整留档。未跑 1009 或 make experiments；未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。工作树内新 Rust 测试二进制复制到 /tmp 后串行执行。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-row_number-窗口编号)。

Confirmed（UNNEST 派生 JSON 行源，`18538ced…`，2026-11-20）：实现 nullable 七列 `col,seq,key,path,index,value,this`，类型为 `VARCHAR(65535),INT32,VARCHAR(65535),VARCHAR(65535),INT32,JSON,JSON`。支持 JSON/文本、字面量 path/outer、对象/数组直接子成员、具体路径、父 `this`、SQL/JSON NULL、标量/空容器 outer 和 4 MiB 有界展开。存储表/派生左源通过现有 APPLY 连接 UNNEST，支持 CROSS APPLY、PREPARE 和 EXPLAIN；复合 JSON/JSON 以规范化文档比较。Matrixflow `export_task.go` 原形状的父文档匹配和参数化 escaped LIKE 通过。详见 [ADR 0160](adr/0160-unnest-json-row-source.md)。最大格式 v70、ABI 14、feature bits 31 不变。

最终同一 SHA256 `18538cede0b81fbfdd7ce83d82a6c7a92f6a00890ab8fddc6128187d47d8b53d`（mtime `2026-11-20 06:53:00 +0800`，size 28504834）串行回放未改官方 `function/table_func_unnest.test`，`metadata_compared=true`：基线 **13/40/0/0**，最终 **22/31/0/0**，新增成功 **9**、丢失成功 **0**、原始新增错误行 **0**、无法配对新增错误行 **0**、共同错误块变化 **26**。异常、未执行、未报告、上游跳过、结果解析及基础设施诊断、文件级超时均为 0；9 个最终产物及 9 个有效基线产物见[逐文件结果](../compatibility/results/2026-11-20-unnest-official-macos-arm64.json)。

UNNEST 集中测试 **5/5**；最终七个 Rust 目标为 **41 通过、0 失败、1 个条件忽略、0 排除**。候选 make build（58 秒）、版本检查、全目标 Clippy（428 秒）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **448 个代码文件、134731 物理行**。聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。详见[机器审计](../compatibility/results/2026-11-20-unnest-final-audit-macos-arm64.json)。

`unnest_seven_column_and_direct_child_subscope_accepted=true`、`unnest_outer_null_path_subscope_accepted=true`、`stored_derived_cross_apply_subscope_accepted=true`、`matrixflow_export_unnest_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=false`、`selected_official_files_accepted=false`、`official_covers_matrixflow_original_shapes=false`、`select_cte_and_multi_source_view_accepted=false`、`user_development_replacement_line_complete=false`。

通用 SELECT CTE lowering、多来源持久 UNNEST 视图、动态 path、OUTER APPLY、任意 lateral derived 和递归路径未接受；官方文件其余 **31** 条失败及 **26** 处共同错误块变化完整留档。未跑 1009 或 make experiments；未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。工作树内新 Rust 测试二进制复制到 /tmp 后串行执行。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-unnest-派生-json-行源)。


Confirmed（JSON_VALID 与有界 JSON 通配路径，`5f7bfbbf…`，2026-11-20）：JSON_VALID 对内部 JSON 返回 1、文本完整解析返回 0/1、NULL 保持 NULL，绑定结果为 BOOL。JSON_EXTRACT 按段传播匹配集合，支持 `[*]` 和 `.*`；单匹配不包装，多匹配形成 JSON 数组，数组越界空候选与真实 JSON null 分开处理。字面量路径在绑定期校验，PREPARE 不再静默接受非法路径。Matrixflow CASE/IN、嵌套 IF 和 `messages[*].parts` + LIKE ESCAPE 原形状通过。详见 [ADR 0159](adr/0159-json-valid-and-wildcard-paths.md)。最大格式 v70、ABI 14、feature bits 31 不变。

最终同一 SHA256 `5f7bfbbf1a8073145e32df3cebff6aebad7fc600c2a9eff710b5ea02b59da70a`（mtime `2026-11-20 06:24:17 +0800`，size 28487154）串行回放四份未改官方文件，`metadata_compared=true`。`func_json_valid.test` 从 **8/26/0/0** 变为 **34/0/0/0** 严格完整通过；`func_json_extract.test` 从 **94/108/0/0** 变为 **104/98/0/0**；`dtype/json.test` 保持 **32/32/0/0**；`ddl/json_type.sql` 从 **73/41/2/0** 变为 **76/38/2/0**。合计新增成功 **39**、丢失成功 **0**、原始/无法配对新增错误行 **0**；异常、未执行、未报告、上游跳过、结果解析及基础设施诊断、文件级超时均为 0。36 个最终产物及 36 个有效基线产物见[逐文件结果](../compatibility/results/2026-11-20-json-valid-wildcard-official-macos-arm64.json)。

JSON 集中测试 **5/5**；最终十个 Rust 目标为 **60 通过、0 失败、1 个条件忽略、0 排除**。候选 make build（57 秒）、版本检查、全目标 Clippy（1263 秒）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **446 个代码文件、133952 物理行**。首轮 PREPARE 字面量路径校验、Clippy `unused_must_use` 和 inventory `json -> bind` 依赖环失败均已修正并复验；聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。详见[机器审计](../compatibility/results/2026-11-20-json-valid-wildcard-final-audit-macos-arm64.json)。

`json_valid_json_text_null_subscope_accepted=true`、`array_object_wildcard_match_set_subscope_accepted=true`、`matrixflow_case_if_in_and_wildcard_like_subscope_accepted=true` 仅接受上述有界子范围。`json_valid_official_file_accepted=true`、`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=false`、`selected_official_files_accepted=false`、`official_covers_matrixflow_original_shapes=false`、`user_development_replacement_line_complete=false`。

递归 `**`、范围、`last`、多路径参数和其他 JSON_EXTRACT 变体未接受；JSON_VALID 不扩张到任意 SQL 类型隐式转换。未跑 1009 或 make experiments；未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。工作树内新 Rust 测试二进制可能停在 dyld，本块复制同一二进制到 /tmp 后串行执行。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-json_valid-与-json-通配路径)。


Confirmed（LIKE / ILIKE 显式 ESCAPE，`dad2237e…`，2026-11-20）：共享校验要求显式 ESCAPE 恰好为一个 Unicode 标量，默认仍为反斜杠；共享编译处理 `%/_`、escape 自身和末尾 escape，保留 NULL、NOT、类型检查、4096 字节 pattern、16 MiB 工作量和取消预算。每条语句的缓存键为 `(escape, pattern)`。canonical AST Display 重解析禁止二次反斜杠解码，原始 SQL 和旧视图 reader 保持原语义。Matrixflow 参数化 `ESCAPE '!'` + IN 和 `ESCAPE '\\'` + EXISTS 原形状通过。固定 MO 实测只执行默认反斜杠并忽略空/多字符 ESCAPE 校验，该差异有意登记。详见 [ADR 0158](adr/0158-like-explicit-escape.md)。最大格式 v70、ABI 14、feature bits 31 不变。

最终同一 SHA256 `dad2237ef4e936d97ddc4a89ba12b866c14ec03a425ccf30f45eb7bd9afed990`（mtime `2026-11-20 05:14:38 +0800`，size 28486290）串行回放未改官方 `function/func_like.test`，`metadata_compared=true`：基线 **42/6/0/0**，最终 **42/6/0/0**，新增成功 **0**、丢失成功 **0**、原始新增错误行 **0**、无法配对新增错误行 **0**、共同错误块变化 **0**。runner/tester exit 为 **1**，异常、未执行、未报告、上游跳过、结果解析及基础设施诊断、文件级超时均为 0；9 个最终产物及 9 个有效基线产物见[逐文件结果](../compatibility/results/2026-11-20-like-explicit-escape-func-like-macos-arm64.json)。剩余失败行是 **13、46、47、48、49、50**，共同错误块变化行是 **无**。

LIKE 集中测试 **9/9**；最终九个 Rust 目标为 **65 通过、0 失败、1 个条件忽略、3 个既有子查询差异显式排除**，排除项不计为通过。候选 make build（59 秒）、版本检查、全目标 Clippy（1629 秒）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **446 个代码文件、133696 物理行**。聚合 make check、workspace 全量测试和全量 Go race/vet 未运行。固定 MO 差异、三个子查询排除、数值旧断言基线、/tmp 测试执行限制及逐行审计见[机器审计](../compatibility/results/2026-11-20-like-explicit-escape-final-audit-macos-arm64.json)。

`like_and_ilike_explicit_escape_subscope_accepted=true`、`one_unicode_scalar_validation_and_null_subscope_accepted=true`、`escape_aware_cache_and_canonical_round_trip_subscope_accepted=true`、`matrixflow_parameterized_in_and_exists_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=true`、`selected_official_files_accepted=false`、`official_file_directly_covers_explicit_escape=false`、`user_development_replacement_line_complete=false`。

参数化 ESCAPE、非 ASCII ILIKE、完整 collation 和持久视图 LIKE 未接受。未跑 1009 或 make experiments；未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。工作树内新 Rust 测试二进制可能停在 dyld，本块复制同一二进制到 /tmp 后串行执行。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-like--ilike-显式-escape)。


Confirmed（外键动作、统一写入计划与动态目录，`850b31e7…`，2026-11-20）：CREATE/ALTER ADD 共用外键绑定，支持同库持久表、相同 `Kind` 类型族、VARCHAR 宽度差异及 primary/unique key 非空列子集。单表和多表写入先计算 root 与 CASCADE/SET NULL 最终行集，再统一生成物理 diff 并维护索引。RESTRICT/NO ACTION/SET DEFAULT 在失配时拒绝，SET DEFAULT 遵循固定 MO 当前拒绝分支；child 缺父返回 1452，父行受限返回 1451，SET NULL 继续校验 NOT NULL。`mo_foreign_keys`、KEY_COLUMN_USAGE、REFERENTIAL_CONSTRAINTS 从当前事务 Schema 动态投影。详见 [ADR 0157](adr/0157-foreign-key-actions-and-catalogs.md)。最大格式 v70、ABI 14、feature bits 31 不变。

最终同一 SHA256 `850b31e7bb1fdec4b58ab117bafaf8b2b4f1a226468615f892680e0283fb9f9f`（mtime `2026-11-20 04:49:54 +0800`，size 28486034）串行回放三份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 原始新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`foreign_key/fk_base.sql`](../compatibility/results/2026-11-20-foreign-key-actions-fk-base-macos-arm64.json) | 126/99/0/0 | 162/63/0/0 | 36 | 0 | 0 | 5 | 1 / false |
| [`foreign_key/foreign_key.sql`](../compatibility/results/2026-11-20-foreign-key-actions-foreign-key-macos-arm64.json) | 149/168/0/0 | 261/56/0/0 | 112 | 0 | 0 | 35 | 1 / false |
| [`foreign_key/foreign_key_multilayer.sql`](../compatibility/results/2026-11-20-foreign-key-actions-multilayer-macos-arm64.json) | 74/86/0/0 | 122/38/0/0 | 48 | 0 | 0 | 13 | 1 / false |

三份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断、0 文件级超时。每份 9 个最终证据产物，共 **27** 个，并复核 **27** 个有效基线产物。三份无法配对的新增错误行和错误迁移均为 **0**。完整共同错误块和最终失败语句均保存在机器审计，不把错误文本变化算作通过。

最终 17 个 Rust 目标为 **70 通过、0 失败、5 忽略、1 个既有文本除法差异显式排除**，统一使用 `RUST_MIN_STACK=8388608`。外键行为 **6/6**，恢复矩阵 **16/16** 覆盖 UPDATE/DELETE × 自动/显式事务 × 两个写入检查点 × 可恢复故障/子进程强杀。集中测试覆盖五种动作、自引用、多层和多表 UPDATE、动态目录、Matrixflow canonical volume/file、回滚、重开及索引一致性。候选 make build（59 秒）及版本检查通过，回放后候选及 `bin/mors` SHA256 不变。扩大全目标 Clippy exit **0**，用时 **1282 秒**；Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **446 个代码文件、133530 物理行**。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。逐行审计见[机器审计](../compatibility/results/2026-11-20-foreign-key-actions-final-audit-macos-arm64.json)。

`foreign_key_schema_alter_and_drop_subscope_accepted=true`、`bounded_referential_actions_and_multi_table_write_subscope_accepted=true`、`dynamic_catalog_and_matrixflow_volume_file_subscope_accepted=true`、`fault_and_child_process_kill_atomic_recovery_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=false`，三份严格完整验收均为 false，`selected_official_files_accepted=false`、`user_development_replacement_line_complete=false`。

跨库或临时表外键、constraint characteristics、完整 MO 外键语法及无界/分布式级联未接受；最多处理 64 个级联事件，SET DEFAULT 按固定 MO 当前分支拒绝。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。真实断电、满盘及完整物理恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-外键动作统一写入计划与动态目录)。


Confirmed（ALTER TABLE MODIFY COLUMN 的统一行转换与受限外键，`4321f37c…`，2026-11-20）：固定 MO 将 MODIFY 作为 COPY reshape，以新列定义替换省略属性并转换既有行。Rust 复用 CREATE 列绑定和最终 Schema reshape，在同一事务发布目录、行、主键、普通/UNIQUE 索引、外键列号、视图和序号；支持 NULL/DEFAULT/COMMENT/AUTO_INCREMENT、FIRST/AFTER、顺序多操作、标量/JSON 转换及 VECF32/VECF64 同维精度转换。保留 IVFFLAT 时拒绝变维，DROP IVFFLAT 后可修改声明维度。BLOB 等二进制来源复用字符串到数值转换；JSON 只接受文本/BLOB/JSON，INT/VARBINARY 返回 20105。受限外键元数据持久化到格式 v70，并保护相关 DML/DDL。详见 [ADR 0156](adr/0156-alter-modify-column.md)。最大格式 v70、ABI 14、feature bits 31。

最终同一 SHA256 `4321f37c5aa1b0acf42f31339fe8d99d6c24b69a28a018246c63454f0590e95c`（mtime `2026-11-20 02:49:41 +0800`，size 28388978）串行回放两份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 原始新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`ddl/alter_table_modify_column.sql`](../compatibility/results/2026-11-20-alter-modify-column-modify-macos-arm64.json) | 474/290/0/0 | 715/49/0/0 | 241 | 0 | 0 | 15 | 1 / false |
| [`ddl/alter_table.sql`](../compatibility/results/2026-11-20-alter-modify-column-alter-table-macos-arm64.json) | 139/85/4/0 | 142/82/4/0 | 3 | 0 | 0 | 1 | 1 / false |

两份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断、0 文件级超时。每份 9 个最终证据产物，共 **18** 个，并复核 **18** 个有效基线产物。两份无法配对的新增错误行和错误迁移均为 **0**。MODIFY 的共同错误块变化行是 **99、271、358、571、789、790、817、818、831、832、861、862、890、903、990**；ALTER 是 **223**。完整前后块和最终 **49、82** 条失败行均保存在机器审计，不把错误文本变化算作通过。

最终 11 个 Rust 目标为 **46 通过、0 失败、6 忽略、1 个既有文本除法差异显式排除**，统一使用 `RUST_MIN_STACK=8388608`；ALTER 恢复测试另 **1/1**。集中测试覆盖属性重置、转换失败原子性、多操作、主键/索引/视图、序号高水位、BLOB/JSON、自引用和多父表外键、LIKE/CLONE、重启及 v70 降版拒绝。真实 MySQL 探针的 Matrixflow 原形状 stdout 与固定 MO 逐字一致；同一候选的补充探针验证 BLOB→DOUBLE/FLOAT/JSON、INT/VARBINARY→JSON 的 20105，以及失败后 Schema/数据不变。自有 16186 固定 MO 与 16187 候选服务均已关闭。

候选 make build（57 秒）及版本检查通过，回放后候选及 `bin/mors` SHA256 不变。扩大全目标 Clippy 以 exit **0** 完成，用时 **551 秒**，仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有命令行允许，无本块源码级 lint 豁免；Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **444 个代码文件、132141 物理行**，内核模块无环。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**18** 个最终证据产物及逐行审计见[机器审计](../compatibility/results/2026-11-20-alter-modify-column-final-audit-macos-arm64.json)。

`modify_column_attributes_and_existing_value_conversion_subscope_accepted=true`、`ordered_multi_operation_primary_index_view_and_rollback_subscope_accepted=true`、`auto_increment_high_water_and_restart_subscope_accepted=true`、`vector_precision_dimension_and_ivfflat_subscope_accepted=true`、`bounded_foreign_key_schema_dml_and_ddl_protection_subscope_accepted=true`、`format_v70_and_downgrade_rejection_subscope_accepted=true`、`matrixflow_original_modify_shapes_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`、`official_common_error_blocks_byte_identical=false`，两份严格完整验收均为 false，`selected_official_files_accepted=false`、`user_development_replacement_line_complete=false`。

CHANGE COLUMN、任意类型转换、完整 ALTER、ADD/DROP FOREIGN KEY、CASCADE/SET NULL/SET DEFAULT、跨库/临时外键和动态外键目录未接受。固定 MO 的 ON UPDATE 在 DESC Extra 留空，本候选保留既有显示；SHOW CREATE 两边均保留 ON UPDATE。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。真实断电、满盘及 SQL 服务进程在 MODIFY 中强杀未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-20-alter-table-modify-column-的统一行转换与受限外键)。


Confirmed（事务性 Plain table CREATE TABLE CLONE，`809c3e9b…`，2026-11-19）：固定 MO 普通表 CLONE 经 `constructTableClone` 和 `table_clone.go` 复制 Schema、行和索引，并逐列继承自增分配块。Rust 通过同一授权事务 `View` 读取源快照，复用 LIKE 的独立身份分配，保留物理 row identity；普通/UNIQUE 索引重写目标表前缀，IVFFLAT 重写目标 index ID，FULLTEXT 由目标行和 Schema 派生。目录、ownership、行和索引在同一目标事务提交，ROLLBACK、可恢复故障和子进程强杀不会暴露部分目标。每个自增列独立使用 `(next_assignable / 10000) * 10000 + 10001`。跨库、临时源/目标、PREPARE、事务快照、COMMIT/ROLLBACK、同事务 DROP+CREATE 和后续写入隔离已验收。详见 [ADR 0155](adr/0155-create-table-clone.md)。最大格式 v69、ABI 14、feature bits 31 不变。

最终同一 SHA256 `809c3e9b6f16738b92f512ec4668fa44ccac4f5874360d283aba55eb2ff1881c`（mtime `2026-11-19 23:53:16 +0800`，size 28311106）串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 原始新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`pessimistic_transaction/clone/clone.sql`](../compatibility/results/2026-11-19-create-table-clone-pessimistic-macos-arm64.json) | 303/251/1/0 | 303/251/1/0 | 0 | 0 | 0 | 5 | 1 / false |
| [`pessimistic_transaction/clone/clone_in_alter_table.sql`](../compatibility/results/2026-11-19-create-table-clone-clone-in-alter-macos-arm64.json) | 17/42/0/0 | 17/42/0/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`git4data/clone/table_clone.sql`](../compatibility/results/2026-11-19-create-table-clone-table-clone-macos-arm64.json) | 26/46/0/0 | 45/27/0/0 | 19 | 0 | 0 | 1 | 1 / false |
| [`git4data/clone/clone_can_rollback.sql`](../compatibility/results/2026-11-19-create-table-clone-clone-can-rollback-macos-arm64.json) | 19/23/0/0 | 22/20/0/0 | 3 | 0 | 1 | 1 | 1 / false |
| [`git4data/clone/clone_autoincrement_col.sql`](../compatibility/results/2026-11-19-create-table-clone-clone-autoincrement-macos-arm64.json) | 16/16/0/0 | 24/8/0/0 | 8 | 0 | 0 | 0 | 1 / false |

五份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断、0 文件级超时。每份 9 个最终证据产物，共 **45** 个，并复核 **45** 个有效基线产物。table_clone 新增第 **11、19、21、22、23、25、26、28、29、30、32、33、35、36、37、93、94、103、104** 行；rollback 新增第 **39、43、45** 行；autoincrement 新增第 **8、12、16、21、27、31、35、40** 行。五份丢失成功和无法配对的新增错误行均为 **0**。

rollback 的同 SQL `show tables from test` 在第 **41** 行由失败转为成功，在第 **54** 行由成功转为失败；比较器将其记录为 **41→54 错误行迁移**，保留两个完整错误块，原始新增失败行因此为 1、无法配对新增失败行为 0。根本原因是固定 MO 的 fault-injection SQL 函数仍未实现，第 **52** 行 CLONE 成功而官方预期注入错误。table_clone 第 **16** 行同样保留注入错误预期与实际行的差异。clone.sql 第 **290、291、293、299、300** 行仍失败，实际诊断随 CLONE 路径进入变为缺失数据库；clone_in_alter_table 的 success/error 与基线逐字一致。

最终扩大 19 个 Rust 目标为 **207 通过、0 失败、2 忽略**（一个既有数值差分忽略和一个需要 `MORS_OLD_BINARY` 的 v68 reader 条件忽略），统一使用 `RUST_MIN_STACK=8388608`。该组在逐列自增修正后、机械参数归组前运行；最终归组源码再由 CLONE 故障/强杀恢复及 CLONE、LIKE、临时表、explicit DDL、PREPARE 六个 focused 目标 **28/0/0** 覆盖。20 万行原始复制、独立 ID、FULLTEXT/IVFFLAT、多列自增、快照和事务原子性均有直接断言。真实 MySQL 候选探针全部通过且只出现预期的一次 1062；16187 与固定 MO 参考 16186 均已关闭。

候选 make build（115.25 秒）及版本检查通过，回放后候选及 `bin/mors` SHA256 不变。扩大全目标 Clippy 以 exit **0** 完成，用时 **615.67 秒**，仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有命令行允许，无本块源码级 lint 豁免；Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **442 个代码文件、130419 物理行**，内核模块无环。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**45** 个最终证据产物及逐行审计见[机器审计](../compatibility/results/2026-11-19-create-table-clone-final-audit-macos-arm64.json)。

`transactional_plain_table_clone_subscope_accepted=true`、`schema_rows_regular_unique_fulltext_ivfflat_subscope_accepted=true`、`independent_per_column_auto_increment_allocation_subscope_accepted=true`、`snapshot_commit_rollback_drop_create_and_temporary_subscope_accepted=true`、`fault_and_child_process_kill_atomic_recovery_subscope_accepted=true` 仅接受上述有界子范围。`official_no_lost_success_or_unmatched_added_error_rows=true`，五份严格完整验收均为 false，`selected_official_files_accepted=false`、`official_common_error_blocks_byte_identical=false`。`clone_in_alter_file_directly_covers_clone=false`，其余四份直接覆盖 Plain table CLONE。`database_snapshot_account_or_cross_tenant_clone_added=false`、`full_persistent_recovery_verified=false`、`user_development_replacement_line_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰 6001、matrixflow-mo 或既有 MO 数据。真实断电、满盘及 SQL 服务进程在 CLONE 中强杀未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-事务性-create-table-clone-的独立表复制)。


历史验证（单次事务 READ ONLY / READ WRITE，`435214e6…`，2026-11-19）：固定 MO 定义并规划事务访问模式，但独立参考实例实测 READ ONLY 后写语句、DDL 和锁读仍执行。当时 Rust 在持久表写升级及锁读许可前以 **1792/25006** 拒绝 READ ONLY；该历史差异现已按 ADR 0154 修订，普通 SELECT 保持 RC/RR，READ WRITE、隐式事务和事务结束恢复写能力。嵌套 BEGIN 保留先提交旧事务的行为。多个或混合 modes、SQLite modifier 和事务 PREPARE 明确拒绝。详见 [ADR 0154](adr/0154-transaction-access-mode.md)。最大格式 v69、ABI 14、feature bits 31 不变。

最终同一 SHA256 `435214e624beee59ea194b97456a1ddb1268624644868d28392f8883eb8694ac`（mtime `2026-11-19 21:03:15 +0800`，size 28275890）串行回放三份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`set/set_transaction.sql`](../compatibility/results/2026-11-19-transaction-access-mode-set-transaction-macos-arm64.json) | 4/0/0/0 | 4/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`pessimistic_transaction/atomicity.sql`](../compatibility/results/2026-11-19-transaction-access-mode-atomicity-macos-arm64.json) | 197/13/12/0 | 197/13/12/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`pessimistic_transaction/transaction_enhance.sql`](../compatibility/results/2026-11-19-transaction-access-mode-transaction-enhance-macos-arm64.json) | 279/34/0/0 | 279/34/0/0 | 0 | 0 | 0 | 0 | 1 / false |

三份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断、0 文件级超时。每份 9 个最终证据产物，共 **27** 个，并复核 **27** 个有效基线产物。三份 success/error 与基线逐字一致，没有新增或解除语句；set_transaction 严格完整通过，atomicity 保留 **13** 条独立失败和 **12** 条官方忽略，transaction_enhance 保留 **34** 条独立失败。

最终 12 个 Rust 集中目标为 **182 通过、0 失败、2 个条件忽略**，统一使用 `RUST_MIN_STACK=8388608`。覆盖持久 DML/DDL 与锁读拒绝、错误后的读取、嵌套 BEGIN、READ WRITE、COMMIT/ROLLBACK、autocommit=0、RC/RR 及不支持形状。冻结候选上的真实 MySQL 探针得到两次 1792/25006，最终提交行为 `1/11,3/30,4/40,5/50`，独立 16086 服务已关闭。候选 make build（180.42 秒）及版本检查通过，回放后候选及 `bin/mors` SHA256 不变。

扩大全目标 Clippy 以 exit **0** 完成，用时 **926.33 秒**，仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有命令行允许，无本块源码级 lint 豁免；Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **441 个代码文件、129275 物理行**，内核模块无环。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**27** 个最终证据产物及逐行审计见[机器审计](../compatibility/results/2026-11-19-transaction-access-mode-final-audit-macos-arm64.json)。

`single_transaction_read_only_read_write_subscope_accepted=true`、`persistent_write_and_locking_read_rejection_subscope_accepted=true`、`commit_rollback_nested_begin_and_autocommit_reset_subscope_accepted=true`、`read_committed_repeatable_read_preservation_subscope_accepted=true` 仅接受上述有界子范围。`official_set_transaction_strict_complete=true`、`official_no_lost_success_or_added_error_rows=true`、`official_common_error_blocks_byte_identical=true`，但另两份严格验收为 false，`selected_official_files_accepted=false`、`official_files_directly_cover_start_transaction_access_mode=false`。`fixed_mo_read_only_behavior_byte_equivalent=false`、`set_transaction_default_access_mode_or_new_isolation_added=false`、`account_role_transaction_semantics_added=false`、`full_persistent_recovery_verified=false`、`user_development_replacement_line_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰 6001、现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-单次事务的-read-only--read-write-访问模式)。

Partially confirmed（IVFFLAT 有界主键预过滤，2026-11-25）：单列整数主键的最多 256 个常量 IN 项可在同一视图按主键和 IVF 定位表收集完整候选；原谓词、精确排序和 LIMIT/OFFSET 保持在 SQL 执行阶段。NULL 向量、候选不足和不支持的条件回退原精确路径；不扩展近似召回契约。redb、RocksDB 和独立 Rocks 服务的 MySQL TCP 与无索引精确参照已验证；固定 MO 服务对照及完整项目门禁未通过验收。详见 ADR 0153 和本轮 fusion-vector 验证记录。

2026-11-23 IVFFLAT 修复（见 [ADR 0153](adr/0153-transactional-ivfflat.md)）。无 WHERE 的已支持距离排序可按选中簇读取并进行有界候选排名，保留近似 probe 语义。带 WHERE 的距离排序由既有精确 SQL 路径先过滤再截断，遵循普通 SQL 的 OFFSET 与 NULL 顺序。普通谓词可能需要全表扫描，过滤 ANN 及官方向量文件的新结果未验收。旧 IVF 物理布局在同一 Immediate 启动事务重写为 v2，基表、目录和快照对外契约保持不变，旧 reader 拒绝升级后的物理布局。下方 11 月 19 日记录只对应历史产物。

待复验（IVFFLAT 距离和嵌套读取）。平方 L2 在选中簇直接按平方值排名。NULL 参数和显式混合精度参数走普通 SQL 求值。写事务中的嵌套读取先按既有预算收集候选行，再释放行表句柄并计算投影。旧 reader 按源码有逻辑版本及物理布局两种拒绝门槛，两个门槛的真实旧二进制验证分别登记。

Confirmed（事务性 IVFFLAT DDL、目录、搜索与 LIKE 保留，`107ea5bf…`，2026-11-19）：固定 MO 的 IVFFLAT 质心/entry/probe 机制适配到 mo-rust 同事务 redb owner，格式升至 v69，ABI 14、feature bits 31。支持五种 op type 的 DDL 校验、非空快照回填、事务内增量、DROP/TRUNCATE/reshape 和真实三行 `mo_indexes` 目录；information_schema 与 SHOW INDEX 仅投影用户主索引。LIKE 清除源及内部 ID 并生成独立空索引。L2/L2 squared、IP、cosine 的距离 ASC + LIMIT 使用 probe `min(5,lists)` 的有界候选，L1 回退精确扫描；候选恢复 row-key 顺序后交外层过滤和 Top-N。详见 [ADR 0153](adr/0153-transactional-ivfflat.md)。

最终同一 SHA256 `107ea5bf58b63fd3100fa04c9d950a5af4d49accae71c265fdf77e4943ecefa4`（mtime `2026-11-19 19:07:32 +0800`，size 28275890）串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`vector/vector_ivf.sql`](../compatibility/results/2026-11-19-transactional-ivfflat-vector-ivf-macos-arm64.json) | 1/17/1/0 | 6/12/1/0 | 5 | 0 | 0 | 8 | 1 / false |
| [`vector/vector_ivf_f64.sql`](../compatibility/results/2026-11-19-transactional-ivfflat-vector-ivf-f64-macos-arm64.json) | 1/17/1/0 | 6/12/1/0 | 5 | 0 | 0 | 8 | 1 / false |
| [`vector/vector_ivfflat_committed_search.sql`](../compatibility/results/2026-11-19-transactional-ivfflat-ivfflat-committed-search-macos-arm64.json) | 32/1/0/0 | 33/0/0/0 | 1 | 0 | 0 | 0 | 0 / true |
| [`vector/vector_ivfflat_inmem_search.sql`](../compatibility/results/2026-11-19-transactional-ivfflat-ivfflat-inmem-search-macos-arm64.json) | 8/1/0/0 | 9/0/0/0 | 1 | 0 | 0 | 0 | 0 / true |
| [`metadata/information_schema_statistics.sql`](../compatibility/results/2026-11-19-transactional-ivfflat-information-schema-statistics-macos-arm64.json) | 32/0/0/0 | 32/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |

五份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断、0 文件级超时。每份 9 个最终证据产物，共 **45** 个，并复核 **45** 个有效基线产物。committed 新增第 **14** 行，in-memory 新增第 **12** 行，均严格完整通过；information_schema 保持逐字一致。f32 新增第 **13、122、135、140、142** 行，f64 新增第 **13、124、137、142、144** 行，均无丢失成功或新增错误行。

最终 17 个 Rust 集中目标为 **187 通过、0 失败、4 个条件忽略**，统一使用 `RUST_MIN_STACK=8388608`。覆盖非空回填、空索引事务内搜索、重启、DDL/DML 回滚、增量维护、真实目录、LIKE 独立性、reshape、TRUNCATE、f64/IP/cosine/L1、维度与非有限值、官方 12,503/12,000 行 Top-N，以及 v69 缺表、降版、损坏编码和 entries/catalog/commit 故障恢复。候选 make build（150 秒）及版本检查通过，回放后候选及 `bin/mors` SHA256 不变。

扩大全目标 Clippy 以 exit **0** 完成，用时 **940 秒**，仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有命令行允许，无本块源码级 lint 豁免；Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **441 个代码文件、129101 物理行**，内核模块无环。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**45** 个最终证据产物及逐行审计见[机器审计](../compatibility/results/2026-11-19-transactional-ivfflat-final-audit-macos-arm64.json)。

`transactional_ivfflat_ddl_backfill_incremental_and_drop_subscope_accepted=true`、`committed_and_in_memory_bounded_candidate_search_subscope_accepted=true`、`real_catalog_and_like_independent_index_subscope_accepted=true`、`format_v69_fault_and_rollback_subscope_accepted=true` 仅接受上述有界子范围。`official_committed_in_memory_and_statistics_strict_complete=true`，但两份通用 IVF 严格验收均为 false，`selected_official_files_accepted=false`、`official_no_lost_success_or_added_error_rows=true`、`official_common_error_blocks_byte_identical=false`。`large_table_centroid_byte_equivalence=false`、`complete_load_data_support=false`、`runtime_probes_or_complete_vector_optimizer_support=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-事务性-ivfflat-ddl目录搜索与-like-保留)。

Confirmed（参数化 FULLTEXT MATCH 的共同字面量绑定，`ef998572…`，2026-11-19）：固定 MO `mysql_sql.y::search_pattern` 只接受 STRING，`FullTextMatchExpr::Valid` 拒绝空 pattern，`base_binder.go` 将 pattern/mode/columns 绑定为 `fulltext_match`。Rust 在统一 `Bind` 访客中显式处理 sqlparser 直接保存于 MATCH 的 `Value::Placeholder`：执行复用普通参数到字面量的转换，准备期保留计数并以非空字符串推定元数据，未命名标题保留 `?`，SQL PREPARE 的 EXECUTE 继续编译原 SQL。SELECT score 和 WHERE 继续共用原 default/ngram 分词、索引选择、统计缓存及评分。空串返回固定 MO 的 1064 pattern-empty 错误，NULL 和非字符串与对应字面量保持相同错误。详见 [ADR 0152](adr/0152-parameterized-fulltext-match.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `ef99857222ef3a948617287fc9bebd39d016b1c8085faac4adbd821348a14053`（mtime `2026-11-19 13:29:44 +0800`，size 28122786）串行回放三份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`fulltext/fulltext.sql`](../compatibility/results/2026-11-19-parameterized-fulltext-match-fulltext-macos-arm64.json) | 159/52/0/0 | 160/51/0/0 | 1 | 0 | 0 | 1 | 1 / false |
| [`fulltext/fulltext1.sql`](../compatibility/results/2026-11-19-parameterized-fulltext-match-fulltext1-macos-arm64.json) | 47/18/0/0 | 47/18/0/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`fulltext/fulltext2.sql`](../compatibility/results/2026-11-19-parameterized-fulltext-match-fulltext2-macos-arm64.json) | 177/44/3/0 | 177/44/3/0 | 0 | 0 | 0 | 0 | 1 / false |

三份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断、0 文件级超时。每份 9 个最终证据产物，共 27 个，并复核 27 个有效基线产物。fulltext 恰好新增第 **379** 行 384 万行插入成功；第 **381** 行随之从空表计数 0 变为既有 `query interrupted`，其余共同错误块不变。fulltext1 和 fulltext2 的 success/error 与基线逐字一致。首份文件首轮在第 379 行遇到 6 秒客户端超时并留下活动写事务，导致后续成功丢失，该轮比较被拒绝；构建任务结束后的空载复跑使用同一冻结程序，保留首轮证据及完整选择理由。

最终四个 Rust 集中目标为 **17 通过、0 失败、0 忽略**，无排除测试，统一使用 `RUST_MIN_STACK=8388608`；其中 `fulltext` **5/5**、`sql_prepare` **6/6**。新测试直接覆盖 MOI 的 SELECT score + WHERE 双关键词参数、普通参数、SQL PREPARE/EXECUTE、重复用户变量、相邻普通参数、未命名准备期标题以及空串/NULL/数字的字面量等价错误。候选 make build（137.32 秒）及版本检查通过，回放后候选及 `bin/mors` SHA256 不变。

扩大全目标 Clippy 以 exit **0** 完成，用时 **860.66 秒**，仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有允许，没有本块 lint 豁免；Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **439 个代码文件、126766 物理行**，内核模块无环。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。27 个最终证据产物及逐行审计见[机器审计](../compatibility/results/2026-11-19-parameterized-fulltext-match-final-audit-macos-arm64.json)。

`parameterized_fulltext_search_string_subscope_accepted=true`、`direct_and_sql_prepare_projection_filter_subscope_accepted=true`、`literal_empty_null_and_non_string_error_subscope_accepted=true`、`prepare_parameter_heading_subscope_accepted=true` 仅接受上述有界子范围。三份官方文件严格验收均为 false，`selected_official_files_accepted=false`、`official_files_directly_cover_parameterized_match=false`、`official_literal_fulltext_no_regression=true`、`official_common_error_blocks_byte_identical=false`。`query_expansion_or_non_literal_search_expression_support=false`、`full_fulltext_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-参数化-fulltext-match-的共同字面量绑定)。

Confirmed（事务性 CREATE TABLE LIKE 的 Schema 与索引克隆，`516ec1f3…`，2026-11-19）：固定 MO `build_ddl.go` 在当前 snapshot 解析 LIKE 源表，`build_show_util.go::ConstructCreateTableSQL` 重建持久定义后重新进入建表路径。Rust 经同一授权事务 `View` 解析源 BASE TABLE，克隆当前可表示的列、默认值、自动时间属性、主键和普通/UNIQUE/FULLTEXT 索引，清除源对象及稳定序号身份后交给原 CREATE owner 重新分配。目标为空表，源行、高水位和后续 DDL/DML 不复制；跨库、临时源/目标、ROLLBACK、SQL PREPARE 的 EXECUTE 时 Schema 及目标 CREATE 权限复用同一机制。VIEW/system relation 明确拒绝，LIKE 与显式定义/AS query 混用报错。详见 [ADR 0151](adr/0151-create-table-like.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `516ec1f345ada92ff04a88f476ac13f1cd051aa48f0272184d0b7369dd571166`（mtime `2026-11-19 12:50:50 +0800`，size 28122706）串行回放两份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`database/create_table_like.sql`](../compatibility/results/2026-11-19-create-table-like-database-macos-arm64.json) | 17/8/0/0 | 24/1/0/0 | 7 | 0 | 0 | 0 | 1 / false |
| [`ddl/create_table_like.sql`](../compatibility/results/2026-11-19-create-table-like-ddl-macos-arm64.json) | 77/61/0/0 | 113/25/0/0 | 36 | 0 | 0 | 2 | 1 / false |

两份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断、0 超时。每份 9 个最终证据产物，共 18 个，并复核 18 个有效基线产物。database 恰好新增第 **3、4、6、14、15、23、26** 行；DDL 新增 **36** 行，完整行号见[机器审计](../compatibility/results/2026-11-19-create-table-like-final-audit-macos-arm64.json)。DDL 第 **59、112** 行因其分区/外键源表前置 CREATE 仍失败，错误从统一不支持变为真实缺失源表 1146，均继续计为失败；其余共同错误块不变。

最终 11 个 Rust 集中目标为 **56 通过、0 失败、2 个旧 reader 条件忽略**，无排除测试，统一使用 `RUST_MIN_STACK=8388608`；其中 `create_table_like` **4/4**。集中测试直接证明 default/ngram FULLTEXT、独立 relation/index/sequence ID、稳定 sequence slot 重置、目标空表、源/目标隔离、事务/PREPARE/权限和重开。候选 make build（110.54 秒）及 `./bin/mors version` 检查通过，回放后候选及 `bin/mors` SHA256 不变。

扩大全目标 Clippy 以 exit **0** 完成，用时 **594.01 秒**，仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有允许，没有本块 lint 豁免；Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **439 个代码文件、126620 物理行**，内核模块无环。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。

`transactional_create_table_like_subscope_accepted=true`、`currently_representable_schema_default_timestamp_primary_and_secondary_fulltext_clone_subscope_accepted=true`、`independent_relation_index_sequence_identity_and_empty_target_subscope_accepted=true`、`cross_database_temporary_prepare_execute_time_and_rollback_subscope_accepted=true`、`target_create_without_source_select_privilege_subscope_accepted=true` 仅接受上述有界子范围。两份官方文件均保留独立失败，`selected_official_files_accepted=false`、`official_files_directly_cover_create_table_like=true`。`table_comment_charset_collation_persistence_added=false`、`ivfflat_hnsw_create_and_search_support=false`、`foreign_key_partition_clone_and_show_create_view_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-事务性-create-table-like-的-schema-与索引克隆)。

Confirmed（会话用户变量的共同文本读取，`11c94156…`，2026-11-19）：固定 MO `pkg/sql/plan/base_binder.go` 将用户变量表达式绑定为 TEXT，`pkg/sql/util/eval_expr_util.go::GenVectorByVarValue/getVal` 将当前会话值转换为结果字节。Rust 的独立 `user_variable` 模块保存原始 Cell、赋值 Kind 和 TIMESTAMP 赋值时区，统一转换 BOOL、整数、DECIMAL、文本/二进制、JSON、DATE、DATETIME、TIME 和 TIMESTAMP。普通 SELECT、表达式、DML、子查询和 SQL PREPARE 复用同一读取入口；`EXECUTE ... USING` 继续传原始 Cell。FLOAT/FLOAT32 和向量读取继续拒绝，其他独立赋值缺口不在范围内。详见 [ADR 0150](adr/0150-user-variable-text-reads.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `11c9415678704cd247152004aa0f7abcb5769d0fbdc6583102e1bfb98658b73f`（mtime `2026-11-19 09:10:14 +0800`，size 28122594）串行回放四份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`expression/set_variable.sql`](../compatibility/results/2026-11-19-user-variable-text-reads-set-variable-macos-arm64.json) | 12/6/0/0 | 18/0/0/0 | 6 | 0 | 0 | 0 | 0 / true |
| [`sequence/seq_func2.sql`](../compatibility/results/2026-11-19-user-variable-text-reads-sequence-macos-arm64.json) | 20/55/0/0 | 33/42/0/0 | 13 | 0 | 0 | 0 | 1 / false |
| [`prepare/prepare.test`](../compatibility/results/2026-11-19-user-variable-text-reads-prepare-macos-arm64.json) | 486/22/0/0 | 487/21/0/0 | 1 | 0 | 0 | 0 | 1 / false |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-19-user-variable-text-reads-prepare-transaction-macos-arm64.json) | 101/0/0/0 | 101/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |

四份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断、0 超时。每份 9 个最终证据产物，共 36 个，并复核 36 个有效基线产物。SET VARIABLE 恰好解除第 **2、5、14、16、18、24** 行，SEQUENCE 恰好解除第 **9、12、15、18、21、24、27、30、39、42、45、54、57** 行，PREPARE 只解除第 **48** 行；四份丢失成功、新增失败行和共同错误块变化均为 **0**。事务 PREPARE 的 success/error 与基线逐字一致。

最终 20 个 Rust 集中目标为 **126 通过、0 失败、3 个旧 reader 条件忽略、4 个显式排除**，统一使用 `RUST_MIN_STACK=8388608`，用时 **319.61 秒**；其中 `user_variables` **4/4**、`string_crc32` **5/5**。四个排除经第 80、81 块冻结程序的 Go 驱动探针确认是基线已有断言差异，不计为通过；探索组 exit **101** 和逐项对照保留在审计中。候选 make build（55.87 秒）及 `./bin/mors version` 检查通过，回放后候选及 `bin/mors` SHA256 不变。

扩大全目标 Clippy 以 exit **0** 完成，用时 **541.93 秒**，仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有允许，没有本块 lint 豁免；Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **438 个代码文件、126108 物理行**，内核模块无环。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。36 个最终证据产物及逐行审计见[机器审计](../compatibility/results/2026-11-19-user-variable-text-reads-final-audit-macos-arm64.json)。

`user_variable_text_read_subscope_accepted=true`、`bool_integer_decimal_text_binary_json_temporal_read_subscope_accepted=true`、`timestamp_declaration_scale_and_assignment_zone_subscope_accepted=true`、`dynamic_prepare_dml_empty_source_and_session_scope_subscope_accepted=true`、`execute_using_original_cell_behavior_preserved=true`、`float_and_vector_read_guards_preserved=true` 仅接受上述有界子范围。SET VARIABLE 和事务 PREPARE 严格验收为 true，SEQUENCE 和 PREPARE 为 false，`selected_official_files_accepted=false`、`official_files_directly_cover_user_variable_text_reads=true`。`float_and_vector_user_variable_read_support=false`、`full_user_variable_assignment_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-会话用户变量的共同文本读取)。

Confirmed（PREPARE 的参数化 LIMIT/OFFSET 共同求值，`21ec7030…`，2026-11-19）：固定 MO `query_builder.go::bindLimit` 使用 `limit_binder.go::LimitBinder`，参数表达式经 CAST 求值并归一为 `uint64`。Rust 准备期只对直接 LIMIT/OFFSET `?` 使用中性行数零并保留参数计数，EXECUTE 继续编译原 SQL、绑定真实值。共享 `query::row_count` 复用 `numeric_cast::cast(..., Kind::Uint64)` 处理合法文本。CTAS 将建表定义参数与 AS SELECT 参数分开，内部 `Command::Create` 保存查询参数个数。普通查询、TOP-N、JOIN、派生表、UNION、CTAS、INSERT SELECT 和有序 UPDATE 复用同一行数入口。显式 NULL、负数、浮点、非法文本及建表定义参数继续报错。详见 [ADR 0149](adr/0149-prepared-limit-offset.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `21ec7030eaebd04860ad7d13142c5b8e43b66bcbbae02d5c6b9127279e0eecd9`（mtime `2026-11-19 08:24:41 +0800`，size 28104610）串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`prepare/prepare.test`](../compatibility/results/2026-11-19-prepared-limit-offset-prepare-macos-arm64.json) | 477/31/0/0 | 486/22/0/0 | 9 | 0 | 0 | 0 | 1 / false |
| [`optimizer/pushdown.test`](../compatibility/results/2026-11-19-prepared-limit-offset-pushdown-macos-arm64.json) | 31/9/1/0 | 33/7/1/0 | 2 | 0 | 0 | 0 | 1 / false |
| [`dml/select/limit.sql`](../compatibility/results/2026-11-19-prepared-limit-offset-limit-macos-arm64.json) | 27/0/0/0 | 27/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`dml/update/update.test`](../compatibility/results/2026-11-19-prepared-limit-offset-update-macos-arm64.json) | 168/0/17/0 | 168/0/17/0 | 0 | 0 | 0 | 0 | 0 / false（含官方忽略通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-19-prepared-limit-offset-prepare-transaction-macos-arm64.json) | 101/0/0/0 | 101/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |

五份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断、0 超时。每份 9 个最终证据产物，共 45 个，并复核 45 个有效基线产物。PREPARE 恰好解除第 **252、254、255、257、258、259、263、266、268** 行，pushdown 恰好解除第 **38、41** 行；两份丢失成功、新增失败行和共同错误块变化均为 **0**。LIMIT、UPDATE、事务 PREPARE 三份守护 success/error 均与基线逐字一致，pushdown 的 1 条及 UPDATE 的 17 条官方忽略不算通过。

最终 14 个 Rust 集中目标为 **95 通过、0 失败、0 忽略**，统一使用 `RUST_MIN_STACK=8388608`，用时 **1630.74 秒**；其中 `sql_prepare` **6/6**、`limit` **5/5**、`update_order_by` **6/6**、`insert_select` **8/8**、`joins` **11/11**。候选 make build（55.95 秒）及 `./bin/mors version` 检查通过，回放后候选及 `bin/mors` SHA256 不变。

扩大全目标 Clippy 以 exit **0** 完成，用时 **1249.12 秒**，仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有允许，没有本块 lint 豁免；Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **436 个代码文件、125862 物理行**，内核模块无环。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。45 个最终证据产物及逐行审计见[机器审计](../compatibility/results/2026-11-19-prepared-limit-offset-final-audit-macos-arm64.json)。

`prepared_direct_limit_offset_parameter_subscope_accepted=true`、`execute_integer_and_checked_text_parameter_subscope_accepted=true`、`ordinary_topn_join_derived_union_subscope_accepted=true`、`ctas_insert_select_ordered_update_subscope_accepted=true`、`sql_and_binary_prepare_repeated_execute_subscope_accepted=true`、`null_negative_float_invalid_text_and_create_definition_guards_preserved=true` 仅接受上述有界子范围。LIMIT 和事务 PREPARE 严格验收为 true，PREPARE、pushdown 和含官方忽略的 UPDATE 为 false，`selected_official_files_accepted=false`、`official_files_directly_cover_prepared_limit_offset=true`。`arbitrary_row_count_expression_parameter_support=false`、`full_prepared_plan_cache_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-prepare-的参数化-limitoffset-共同求值)。

Confirmed（ORDER BY NULLS FIRST/LAST 的共同排序机制，`22649ade…`，2026-11-19）：固定 MO `query_builder.go::bindOrderBy` 将方向与 `tree.NullsFirst/NullsLast` 分别写入 `OrderBySpec`；`colexec/order/order.go` 和 `colexec/top/top.go` 默认 `nullsLast = DESC`，显式空位覆盖默认值。因此 ASC 默认 NULLS FIRST、DESC 默认 NULLS LAST，空位与非空值方向独立。

Rust 的共享 `SortKey` 保存表达式、方向和空位；`RankedRow::compare_keys` 先比较 NULL/非 NULL 的位置，再仅对非 NULL 值应用 ASC/DESC。全排序、LIMIT/OFFSET TOP-N、派生表、UNION、JOIN、聚合、CTAS 和有序 UPDATE 继续复用 `select_rows_with`，单列主键非空有序扫描保持有效。UPDATE 后置子句 marker 增加空位后缀并在分类层恢复 `OrderByExpr.nulls_first`，canonical SQL 与 SQL PREPARE 往返不丢失。`WITH FILL` 继续拒绝。详见 [ADR 0148](adr/0148-order-by-nulls.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `22649adea2582b894b35bed83a55b3c905c54b8f5fcb089ad5929413564348e1`（mtime `2026-11-19 06:59:01 +0800`，size 28078194）串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/select/order_by_with_nulls.sql`](../compatibility/results/2026-11-19-order-by-nulls-nulls-order-macos-arm64.json) | 117/15/0/0 | 129/3/0/0 | 12 | 0 | 0 | 0 | 1 / false |
| [`ddl/create_table_as_select.sql`](../compatibility/results/2026-11-19-order-by-nulls-ctas-nulls-macos-arm64.json) | 313/393/30/222 | 325/381/30/222 | 12 | 0 | 0 | 0 | 1 / false |
| [`dml/select/limit.sql`](../compatibility/results/2026-11-19-order-by-nulls-limit-macos-arm64.json) | 27/0/0/0 | 27/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`dml/update/update.test`](../compatibility/results/2026-11-19-order-by-nulls-update-macos-arm64.json) | 168/0/17/0 | 168/0/17/0 | 0 | 0 | 0 | 0 | 0 / false（含官方忽略通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-19-order-by-nulls-prepare-macos-arm64.json) | 101/0/0/0 | 101/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |

五份分别记录，不加总；均为 0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断、0 超时。除 CTAS 保留既有 222 条异常外，其余四份为 0 异常。每份 9 个最终证据产物，共 45 个，并复核 45 个有效基线产物。NULLS 目标文件恰好解除第 **230、231、243、244、245、262、263、264、265、280、281、282** 行，保留第 **32、151、185** 行独立失败；CTAS 恰好解除第 **489–491、494–496、499–501、504–506** 行，既有存储停止及级联的共同错误块逐字不变。LIMIT、UPDATE、PREPARE 三份守护 success/error 均与基线逐字一致，UPDATE 的 17 条官方忽略不算通过。

最终 12 个 Rust 集中目标为 **81 通过、0 失败、0 忽略**，统一使用 `RUST_MIN_STACK=8388608`，用时 **696.18 秒**；其中 `order_by_nulls` **3/3**、`update_order_by` **6/6**、`joins` **11/11**、`limit` **5/5**、`sql_prepare` **4/4**。有序 UPDATE 与 SQL PREPARE 的显式空位组合由 Rust 测试直接证明，所选官方 UPDATE/PREPARE 文件只作守护。候选 make build（83.10 秒）及 `./bin/mors version` 检查通过，回放后候选及 `bin/mors` SHA256 不变。

扩大全目标 Clippy 以 exit **0** 完成，用时 **1314.71 秒**，仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有允许，没有本块 lint 豁免；Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **436 个代码文件、125609 物理行**，内核模块无环。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。45 个最终证据产物及逐行审计见[机器审计](../compatibility/results/2026-11-19-order-by-nulls-final-audit-macos-arm64.json)。

`order_by_nulls_first_last_subscope_accepted=true`、`full_sort_topn_offset_primary_scan_subscope_accepted=true`、`derived_union_join_aggregate_ctas_subscope_accepted=true`、`ordered_update_and_sql_prepare_subscope_accepted=true`、`default_null_order_and_with_fill_guards_preserved=true` 仅接受上述有界子范围。LIMIT 和事务 PREPARE 严格验收为 true，NULLS 目标、CTAS 和含官方忽略的 UPDATE 为 false，`selected_official_files_accepted=false`、`official_files_directly_cover_order_by_nulls=true`、`ordered_update_nulls_official_direct_coverage=false`。`with_fill_support=false`、`full_order_by_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-order-by-nulls-firstlast-的共同排序机制)。

Confirmed（ON DUPLICATE KEY IGNORE 的共同冲突忽略，`8ee11cce…`，2026-11-19）：固定 MO `mysql_sql.y::insert_no_with_stmt/on_duplicate_key_update_opt` 将 `ON DUPLICATE KEY IGNORE` 表示为单个 `nil` 更新项；`build_constraint_util.go` 设置 `onDuplicateIsIgnore`，`on_duplicate_key.go::resetInsertBatchForOnduplicateKey` 跳过旧行或批内暂存行冲突并继续后续候选。

Rust 的 MO dialect 只规范化括号深度为零的完整 `ON DUPLICATE KEY IGNORE` 子句，在普通 INSERT 没有其他冲突标记时写入既有 `Insert.ignore`；canonical SQL 使用等价的 `INSERT IGNORE` 完成 AST 往返。VALUES、SET、SELECT、普通执行及 SQL PREPARE 因而复用同一 `DuplicateState`、序号消耗、严格 DML 除零关闭、持久/临时表、事务和重开路径。两种 IGNORE 拼写叠加、`INSERT IGNORE ... ON DUPLICATE KEY UPDATE` 和 `ON CONFLICT` 保持拒绝。详见 [ADR 0147](adr/0147-on-duplicate-key-ignore.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `8ee11ccee14d6d3b24db2002553784243e3928dcaa0eba73a4e37d81ddc529cb`（mtime `2026-11-19 05:17:17 +0800`，size 28078226）串行回放四份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/insert/on_duplicate_ignore.sql`](../compatibility/results/2026-11-19-on-duplicate-key-ignore-duplicate-ignore-macos-arm64.json) | 7/8/0/0 | 15/0/0/0 | 8 | 0 | 0 | 0 | 0 / true |
| [`dml/insert/insert_ignore.sql`](../compatibility/results/2026-11-19-on-duplicate-key-ignore-insert-ignore-macos-arm64.json) | 39/5/14/0 | 39/5/14/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-19-on-duplicate-key-ignore-odku-edge-macos-arm64.json) | 66/0/0/0 | 66/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-19-on-duplicate-key-ignore-prepare-transaction-macos-arm64.json) | 101/0/0/0 | 101/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |

四份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断。每份 9 个最终证据产物，共 36 个，并复核 36 个有效基线产物。目标文件恰好解除第 **4、5、7、8、10、11、33、34** 行，覆盖旧行和批内主键冲突、多唯一键及 NOT NULL 原子性；三份守护 success/error 均与基线逐字一致。INSERT IGNORE 保留分区及级联 3 条、`generate_series` 及结果 2 条失败和 14 条官方忽略。

最终 10 个 Rust 集中目标为 **72 通过、0 失败、0 忽略**，统一使用 `RUST_MIN_STACK=8388608`，用时 **977.66 秒**；其中 `insert_ignore` **6/6**、`on_duplicate_key` **9/9**、`insert_select` **8/8**、`sql_prepare` **4/4**。候选 make build（85.10 秒）及 `./bin/mors version` 检查通过，回放后候选及 `bin/mors` SHA256 不变。

扩大全目标 Clippy 以 exit **0** 完成，用时 **1298.78 秒**，仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有允许，没有本块 lint 豁免；Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过。inventory 为 **435 个代码文件、125304 物理行**，内核模块无环。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。36 个最终证据产物及逐行审计见[机器审计](../compatibility/results/2026-11-19-on-duplicate-key-ignore-final-audit-macos-arm64.json)。

`on_duplicate_key_ignore_subscope_accepted=true`、`shared_insert_ignore_ast_and_duplicate_state_subscope_accepted=true`、`values_set_select_prepare_persistent_temporary_rollback_restart_subscope_accepted=true`、`sequence_division_null_atomicity_and_error_guards_subscope_accepted=true` 仅接受上述有界子范围。目标、ODKU edge 和事务 PREPARE 三份严格验收为 true，INSERT IGNORE 为 false，`selected_official_files_accepted=false`、`official_files_directly_cover_on_duplicate_key_ignore=true`。`insert_ignore_with_odku_support=false`、`postgresql_on_conflict_support=false`、`primary_or_unique_odku_update_target_support=false`、`full_insert_conflict_syntax_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-on-duplicate-key-ignore-的共同冲突忽略)。

Confirmed（JOIN UPDATE 写前 LIMIT 与多目标去重顺序，`43c948b1…`，2026-11-19）：固定 MO `mysql_sql.y::update_no_with_stmt` 在单个 `table_reference` 中接收 `order_by_opt limit_opt`，包括具有一个或多个实际写目标的 JOIN；顶层逗号 `table_references` 和 UPDATE FROM 不接收后置 LIMIT。`build_update.go::selectUpdateTables` 在内部 SELECT 上截断源行，`build_dml_util.go::makePreUpdateDeletePlan` 随后逐目标去重。

Rust 在 MO dialect 中区分顶层逗号目标与单个 JOIN table_reference，分类层不再统一拒绝多来源 UPDATE LIMIT。既有共享查询先执行 ORDER BY/TOP-N，写层再按真实 redb 行键逐目标去重；重复命中占用 LIMIT 源行名额，同一目标行只写一次。JOIN 单目标/多目标、无 ORDER BY、SQL PREPARE、WITH UPDATE、LIMIT 0 和 ROLLBACK 复用同一机制，逗号多表 LIMIT、UPDATE FROM 后子句及负 LIMIT 保持错误。详见 [ADR 0146](adr/0146-join-update-limit.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `43c948b1ef9a4e2c13316a64a44b2ed0ca80a5f59b840a0c9ddd0898a2d47995`（mtime `2026-11-19 04:23:57 +0800`，size 28078146）串行回放四份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/update/update.test`](../compatibility/results/2026-11-19-join-update-limit-update-macos-arm64.json) | 168/0/17/0 | 168/0/17/0 | 0 | 0 | 0 | 0 | 0 / false（含官方忽略通过） |
| [`dml/update/update_pg_style_from.sql`](../compatibility/results/2026-11-19-join-update-limit-update-from-macos-arm64.json) | 80/17/0/0 | 80/17/0/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-19-join-update-limit-odku-edge-macos-arm64.json) | 66/0/0/0 | 66/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-19-join-update-limit-prepare-transaction-macos-arm64.json) | 101/0/0/0 | 101/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |

四份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断。每份 9 个最终证据产物，共 36 个，并复核 36 个同 HEAD 有效基线产物。四份 success/error 均与基线逐字一致，逐成功行、逐错误行和共同错误块变化均为 0。ODKU edge 和事务 PREPARE 严格完整通过；UPDATE 保留 17 条官方忽略，UPDATE FROM 保留生成列及外键 DDL/级联 17 条失败。

固定 MO 官方目录未找到 JOIN UPDATE 后置 LIMIT 的直接组合，因此新路径由 Rust 测试直接证明。最终 18 个 Rust 集中目标为 **116 通过、0 失败、2 个既有旧 reader 条件忽略**，其中 `update_order_by` **5/5**、`multi_table_update` **9/9**、`auto_increment_update` **4/4**，统一使用 `RUST_MIN_STACK=8388608`，用时 **1759.85 秒**。候选 make build（77.57 秒）、版本、扩大全目标 Clippy（1435.47 秒，仅四项既有允许）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **435 个代码文件、125061 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。36 个最终证据产物及逐行审计见[机器审计](../compatibility/results/2026-11-19-join-update-limit-final-audit-macos-arm64.json)。

`join_update_limit_subscope_accepted=true`、`join_multi_target_update_limit_subscope_accepted=true`、`source_limit_precedes_per_target_dedup_subscope_accepted=true`、`sql_prepare_with_update_and_rollback_subscope_accepted=true`、`comma_target_and_update_from_limit_guards_preserved=true` 仅接受上述有界子范围。`selected_official_files_accepted=false`、`official_files_directly_cover_join_update_limit=false`、`comma_table_references_update_limit_support=false`、`update_from_order_by_limit_execution_support=false`、`order_by_nulls_first_last_and_with_fill_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_transaction_isolation_and_lock_support=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-join-update-写前-limit-与多目标去重顺序)。

Confirmed（ODKU 非唯一自增列更新与共同高水位，`7c4992d9…`，2026-11-19）：固定 MO `pkg/sql/plan/build_dml_util.go::buildUpdatePlans` 将 ODKU 更新流接入 `PRE_INSERT(IsNewUpdate=true)`；`preinsert.go::shouldConvertZeroToNull` 保留更新显式零，`incrservice/column_cache.go::insertAutoValues/updateTo` 只推进正数高水位。主键或唯一键作为更新目标仍在绑定期拒绝。

Rust 在既有主键/唯一键 1105 守卫后复用普通 UPDATE 绑定和 `updated_row`，`DuplicateState` 暂存实际赋值自增列的最大正数高水位，并在索引校验和行写入前复用 `Sequences::advance_update` 自治提交。候选 INSERT 的 `Sequences::fill`、显式零/负数、NULL 3819、无符号耗尽、持久/临时表、SQL PREPARE、ROLLBACK 和重开均沿用原 owner；INSERT IGNORE 行为不变。详见 [ADR 0145](adr/0145-odku-auto-increment-update.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `7c4992d94d826f67fae5160d57c9b6861178ff4bd38a06e16062cc1841b788cd`（mtime `2026-11-19 03:12:50 +0800`，size 28078146）串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/insert/insert_duplicate.sql`](../compatibility/results/2026-11-19-odku-auto-increment-update-insert-duplicate-macos-arm64.json) | 426/144/0/0 | 426/144/0/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`auto_increment/auto_increment.sql`](../compatibility/results/2026-11-19-odku-auto-increment-update-auto-macos-arm64.json) | 321/0/0/0 | 321/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`auto_increment/auto_increment_columns.sql`](../compatibility/results/2026-11-19-odku-auto-increment-update-auto-columns-macos-arm64.json) | 276/10/0/0 | 276/10/0/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-19-odku-auto-increment-update-odku-edge-macos-arm64.json) | 66/0/0/0 | 66/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-19-odku-auto-increment-update-prepare-transaction-macos-arm64.json) | 101/0/0/0 | 101/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |

五份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断。每份 9 个最终证据产物，共 45 个，并复核 45 个同 HEAD 基线产物。五份 success/error 均与基线逐字一致；新增/丢失成功、新增失败行和共同错误块变化均为 0。AUTO_INCREMENT 主文件、ODKU edge 和事务 PREPARE 三份严格完整通过；duplicate 保留 144 条已分类失败，columns 保留 10 条已分类失败。

这些官方文件没有非唯一自增列作为 ODKU 更新目标的直接组合，只作相邻行为守护。新路径由 Rust 测试直接覆盖。最终 20 个 Rust 集中目标为 **104 通过、0 失败、4 个既有旧 reader 条件忽略**，其中 `on_duplicate_key` **9/9**、`auto_increment_update` **4/4**，统一使用 `RUST_MIN_STACK=8388608`，用时 **379.70 秒**。候选 make build（97.25 秒）、版本、扩大全目标 Clippy（1406.83 秒，仅四项既有允许）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **435 个代码文件、124908 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。45 个最终证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-19-odku-auto-increment-update-final-audit-macos-arm64.json)。

`odku_non_unique_integer_auto_increment_update_subscope_accepted=true`、`shared_update_binding_projection_and_autonomous_high_water_subscope_accepted=true`、`zero_negative_smaller_and_noop_high_water_subscope_accepted=true`、`multiple_columns_prepare_rollback_restart_temporary_atomicity_subscope_accepted=true`、`unsigned_exhaustion_and_primary_unique_target_guards_preserved=true` 仅接受上述有界子范围。`selected_official_files_accepted=false`、`official_files_directly_cover_new_non_unique_auto_increment_update_path=false`、`full_auto_increment_support=false`、`primary_or_unique_odku_update_target_support=false`、`nonconstant_null_auto_generation_support=false`、`auto_increment_increment_support=false`、`distributed_sequence_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-odku-非唯一自增列更新与共同高水位)。

Confirmed（会话临时表二级索引 DDL 的共同生命周期，`8373a15a…`，2026-11-19）：固定 MO `pkg/sql/plan/build_alter_table.go::allowTempTableAlterForIndex` 将临时表 ALTER 限定为索引 ADD/DROP；`ResolveAlterTableAlgorithm` 将独立 DROP INDEX/KEY 归为 INPLACE，`build_ddl.go` 的普通、UNIQUE、FULLTEXT 建索引及删索引复用索引目录和执行路径。

Rust 的 `temporary::target` 精确放行独立 CREATE/DROP INDEX、单操作 ALTER ADD 普通/UNIQUE/FULLTEXT INDEX，以及仅含 DROP INDEX/KEY 的 ALTER，随后继续进入既有 `write::execute`。Schema、backfill/cleanup、唯一约束、FULLTEXT 目录及 MATCH 查询、权限、SQL PREPARE、事务 savepoint 和同名持久表隔离均复用原 owner；其他临时表 ALTER 保持拒绝，持久表路径不变。详见 [ADR 0144](adr/0144-temporary-secondary-index-ddl.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `8373a15a2a6594e9e33cf162c8284723d9c537cdcd7c60a80db0184368367e91`（mtime `2026-11-19 00:59:56 +0800`，size 28078146）串行回放四份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`table/temporary_table/temp_table_index.sql`](../compatibility/results/2026-11-19-temporary-secondary-index-ddl-temp-index-macos-arm64.json) | 25/17/0/0 | 38/4/0/0 | 13 | 0 | 0 | 0 | 1 / false |
| [`dml/show/IndexMetadata.test`](../compatibility/results/2026-11-19-temporary-secondary-index-ddl-show-index-macos-arm64.json) | 85/0/0/0 | 85/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-19-temporary-secondary-index-ddl-ddl-index-macos-arm64.json) | 89/0/0/0 | 89/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-19-temporary-secondary-index-ddl-prepare-transaction-macos-arm64.json) | 101/0/0/0 | 101/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |

四份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断。每份 9 个最终证据产物，共 36 个，并复核 36 个同 HEAD 基线产物。目标文件新增成功恰好解除第 **23、24、25、35、37、40、46、47、50、51、63、64、65** 行，保留第 **69、78、79、82** 行四条 IVF/向量索引相关失败；旧成功丢失、新增失败及共同错误块变化均为 0。三份守护 success/error 逐字一致。

最终八个 Rust 集中目标为 **43 通过、0 失败、0 忽略**，其中 `temporary_tables` **10/10**、`create_index` **4/4**、`drop_index` **6/6**，统一使用 `RUST_MIN_STACK=8388608`，用时 **1046.11 秒**。候选 make build（55.35 秒）、版本、扩大全目标 Clippy（1707.58 秒，仅四项既有允许）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **435 个代码文件、124719 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。36 个最终证据产物及带官方行号的逐语句差分见[机器审计](../compatibility/results/2026-11-19-temporary-secondary-index-ddl-final-audit-macos-arm64.json)。

`temporary_create_and_drop_secondary_index_subscope_accepted=true`、`temporary_single_alter_add_ordinary_unique_fulltext_index_subscope_accepted=true`、`temporary_drop_only_alter_index_key_subscope_accepted=true`、`shared_backfill_cleanup_unique_fulltext_prepare_rollback_subscope_accepted=true`、`persistent_shadow_and_other_alter_boundaries_preserved=true` 仅接受上述有界子范围。三份守护严格验收为 true，目标文件为 false，`selected_official_files_accepted=false`。`full_temporary_table_alter_support=false`、`multi_operation_add_index_support=false`、`ivf_vector_index_support=false`、`foreign_key_partition_and_optimizer_index_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-19-会话临时表二级索引-ddl-的共同生命周期)。

Confirmed（64 位 AUTO_INCREMENT 建表起点与分配时列范围校验，`a782ce83…`，2026-11-18）：固定 MO `pkg/sql/parsers/tree/create.go::TableOptionAutoIncrement` 以 `uint64` 保存起点，`build_ddl.go` 在建表时设置序号偏移且不按目标列上限预检，`incrservice` 在实际分配后按目标整数类型校验。`LAST_INSERT_ID()` 在 `list_builtIn.go` 和 `func_unary.go` 中返回 `uint64`。

Rust 在 MO dialect token 边界只把超出 sqlparser 0.53 `Option<u32>` 容量的合法 `u64` 表选项暂存到编译命令，AST 留零占位以保持形状往返；小值继续走原 AST。普通执行和 SQL PREPARE 共用该结果，写层把宽值或小值统一交给现有 `Sequences`。建表时不再按列上限提前拒绝，`Sequences::fill` 继续消费序号、提交自治高水位并返回具体 1690/22001。`LAST_INSERT_ID()` 绑定 `Kind::Uint64`、求值 `Cell::UInt`，复用既有文本和二进制编码。持久/临时表、ROLLBACK 和重开保持原 owner。详见 [ADR 0141](adr/0141-auto-increment-create-start.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `a782ce83d19ff74f7493f49caf135b934214ee0a8d7240ab8f357d34c961d68a`（mtime `2026-11-18 21:29:39 +0800`，size 28061314）串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`auto_increment/auto_increment.sql`](../compatibility/results/2026-11-18-auto-increment-create-start-auto-macos-arm64.json) | 300/21/0/0 | 321/0/0/0 | 21 | 0 | 0 | 0 | 0 / true |
| [`auto_increment/auto_increment_columns.sql`](../compatibility/results/2026-11-18-auto-increment-create-start-auto-columns-macos-arm64.json) | 276/10/0/0 | 276/10/0/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-18-auto-increment-create-start-index-metadata-macos-arm64.json) | 89/0/0/0 | 89/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-18-auto-increment-create-start-edge-macos-arm64.json) | 66/0/0/0 | 66/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-18-auto-increment-create-start-prepare-transaction-macos-arm64.json) | 101/0/0/0 | 101/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |

五份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断。每份 9 个最终证据产物，共 45 个，并复核 45 个第 71 块基线产物。主文件新增成功恰好解除第 **108–114、313–319、324–330** 行，其余四份 success/error 逐字一致；旧成功丢失、新增失败及共同错误块变化均为 0。`auto_increment_columns.sql` 保留 **10** 条独立失败：整数字面量越界诊断差 **2**（62、183）、LOAD DATA 及级联 **4**（339、350、362、363）、AUTO_INCREMENT DEFAULT 校验诊断差 **4**（367–370）。

最终 12 个 Rust 集中目标为 **60 通过、0 失败、3 个既有旧 reader 条件忽略**，其中新增 `auto_increment_create_start` 为 **3/3**，统一使用 `RUST_MIN_STACK=8388608`，用时 **727.79 秒**。候选 make build（66.13 秒）、版本、扩大全目标 Clippy（830.08 秒，仅四项既有允许）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **433 个代码文件、123768 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。45 个最终证据产物及带官方行号的逐语句差分见[机器审计](../compatibility/results/2026-11-18-auto-increment-create-start-final-audit-macos-arm64.json)。

`uint64_auto_increment_create_start_subscope_accepted=true`、`create_accepts_out_of_column_range_start_subscope_accepted=true`、`allocation_time_column_range_and_autonomous_high_water_subscope_accepted=true`、`uint64_last_insert_id_readback_subscope_accepted=true`、`persistent_temporary_prepare_rollback_restart_subscope_accepted=true` 仅接受上述有界子范围。主 AUTO_INCREMENT、索引元数据、ODKU edge 和事务 PREPARE 四份严格验收为 true，columns 为 false，`selected_official_files_accepted=false`。`full_auto_increment_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-18-64-位-auto_increment-建表起点与分配时列范围校验)。

Confirmed（INSERT 裸浮点字面量范围检查后向零截断，`a8227d33…`，2026-11-18）：固定 MO `pkg/sql/plan/bind_insert.go` 只对 `VALUES` 行中的裸 `tree.NumVal` 使用常量写入路径；`pkg/sql/util/eval_expr_util.go::SetInsertValueNumber` 对 `P_float64` 先做范围检查，再执行 Go 浮点到整数转换。范围检查经 `overflowForNumericToNumeric` 使用 `math.Round`，所以 `127.5` 不能写入 TINYINT，而 `126.5` 最终写为 126。普通小数和科学计数 token 由 lexer 形成 FLOAT；超大整数字面量的 DECIMAL_VALUE 路径不变。

Rust 在现有 `assignment` 中以无行 Schema、整数目标列和裸 `Value::Number` 三个条件限定直接 INSERT VALUES。含小数点或科学计数标记的 token 先按原路径求值为 FLOAT64，复用 `numeric_cast::cast` 做既有范围检查，再对 `value.trunc()` 复用同一转换生成整数 Cell。INSERT SET 与 SQL PREPARE 复用该入口；UPDATE 传入行 Schema，INSERT SELECT 走投影赋值，括号、一元号、函数和显式 CAST 不符合裸 AST 形状，均保持通用舍入。显式自增值在截断后继续驱动现有高水位、ROLLBACK 和重开机制。详见 [ADR 0140](adr/0140-insert-numeric-literals.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `a8227d33fa23cd8b64ea0c8c696b01f4a708e312bed5e7c3de4ec8156d6c0c99`（mtime `2026-11-18 19:37:32 +0800`，size 28061458）串行回放九份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 基线 成功/失败/忽略/异常 | 最终 成功/失败/忽略/异常 | 新增成功 | 丢失成功 | 新增失败行 | 共同错误块变化 | runner / 严格完整通过 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dtype/bigint.test`](../compatibility/results/2026-11-18-insert-numeric-literals-bigint-macos-arm64.json) | 192/13/0/0 | 192/13/0/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`dtype/int.test`](../compatibility/results/2026-11-18-insert-numeric-literals-int-macos-arm64.json) | 214/5/3/0 | 214/5/3/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`dtype/smallint.test`](../compatibility/results/2026-11-18-insert-numeric-literals-smallint-macos-arm64.json) | 208/2/12/0 | 208/2/12/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`dtype/tinyint.test`](../compatibility/results/2026-11-18-insert-numeric-literals-tinyint-macos-arm64.json) | 238/3/3/0 | 238/3/3/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`auto_increment/auto_increment.sql`](../compatibility/results/2026-11-18-insert-numeric-literals-auto-macos-arm64.json) | 297/24/0/0 | 300/21/0/0 | 3 | 0 | 0 | 0 | 1 / false |
| [`auto_increment/auto_increment_columns.sql`](../compatibility/results/2026-11-18-insert-numeric-literals-auto-columns-macos-arm64.json) | 276/10/0/0 | 276/10/0/0 | 0 | 0 | 0 | 0 | 1 / false |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-18-insert-numeric-literals-index-metadata-macos-arm64.json) | 89/0/0/0 | 89/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-18-insert-numeric-literals-edge-macos-arm64.json) | 66/0/0/0 | 66/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-18-insert-numeric-literals-prepare-transaction-macos-arm64.json) | 101/0/0/0 | 101/0/0/0 | 0 | 0 | 0 | 0 | 0 / true |

九份分别记录，不加总；均为 0 异常、0 未执行、0 未报告、0 上游跳过、0 结果解析及基础设施诊断。每份 9 个证据产物，共 81 个。四份 dtype 使用本块同 HEAD 基线，其余五份复用第 70 块同 HEAD、同输入、同 REPEATABLE-READ 最终证据；基线二进制均为 `ea6f75bf…`。除主 AUTO_INCREMENT 文件外，其余八份 success/error 逐字一致。主文件新增成功恰好为第 **164、366、367** 行，21 个共同错误块逐字不变；旧成功丢失、新增失败及共同错误块变化均为 0。

主 AUTO_INCREMENT 文件保留 **21** 条独立失败：BIGINT 大建表起点及级联 **14**（108–114、313–319），signed TINYINT 起点 254 及级联 **7**（324–330）。`auto_increment_columns.sql` 保留 **10** 条：整数字面量超界诊断差 **2**、LOAD DATA 及级联 **4**、AUTO_INCREMENT DEFAULT 校验诊断差 **4**。四份 dtype 的剩余失败和官方忽略保持基线，忽略不计为通过。

最终 11 个 Rust 集中目标为 **57 通过、0 失败、3 个既有旧 reader 条件忽略**，其中 `insert_numeric_literals` 为 **3/3**，统一使用 `RUST_MIN_STACK=8388608`，用时 **64.30 秒**。候选 make build、版本、扩大全目标 Clippy（442.38 秒，仅四项既有允许）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **432 个代码文件、123501 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。81 个证据产物及带官方行号的逐语句差分见[机器审计](../compatibility/results/2026-11-18-insert-numeric-literals-final-audit-macos-arm64.json)。

`bare_values_float_integer_range_check_then_truncate_subscope_accepted=true`、`signed_and_unsigned_integer_range_before_truncation_subscope_accepted=true`、`insert_set_and_sql_prepare_bare_values_subscope_accepted=true`、`expression_update_insert_select_parentheses_unary_and_explicit_cast_rounding_preserved=true`、`truncated_explicit_auto_increment_high_water_subscope_accepted=true` 仅接受上述有界子范围。索引元数据、ODKU edge 和事务 PREPARE 三份严格验收为 true，其余六份为 false，`selected_official_files_accepted=false`。`ordinary_and_oversized_integer_literal_semantics_changed=false`、`full_numeric_assignment_support=false`、`full_auto_increment_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-18-insert-裸浮点字面量范围检查后向零截断)。

Confirmed（自增耗尽的分配后校验与自治高水位，`ea6f75bf…`，2026-11-18）：固定 MO `pkg/incrservice/column_cache.go::insertAutoValues/applyAutoValues` 先调用 `ranges.next()`，再在回调中校验目标整数范围；失败也消费序号，并以 1690/22001 报告具体 SQL 类型和实际越界值。

Rust 在现有 `Sequences::fill` 保存 `allocated`、推进下一值后校验列上限，耗尽错误暂存到 Immediate sidecar 提交后返回。失败语句及业务 ROLLBACK 不回退高水位，主行、主键和索引仍由原业务事务原子失败，`LAST_INSERT_ID()` 保持最后成功生成值。持久表和临时表共用该机制；`BIGINT UNSIGNED` 失败批次也提交零耗尽哨兵。详见 [ADR 0139](adr/0139-auto-increment-exhaustion.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `ea6f75bf63b2219c0d25612edf9c258dcb653762860cb7f26026d0f47b5ccf28`（mtime `2026-11-18 04:34:32 +0800`，size 28061458）串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`auto_increment/auto_increment.sql`](../compatibility/results/2026-11-18-auto-increment-exhaustion-auto-macos-arm64.json) | 297 | 24 | 0 | 0 | 0 | 0 | 1 / failed |
| [`auto_increment/auto_increment_columns.sql`](../compatibility/results/2026-11-18-auto-increment-exhaustion-auto-columns-macos-arm64.json) | 276 | 10 | 0 | 0 | 0 | 0 | 1 / failed |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-18-auto-increment-exhaustion-index-metadata-macos-arm64.json) | 89 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-18-auto-increment-exhaustion-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-18-auto-increment-exhaustion-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

五份分别记录，不加总；tester exit 为 **1、1、0、0、0**，均无文件级超时、未报告、上游跳过、异常、未执行、结果解析诊断或基础设施错误。每份证据目录各 9 个产物，共 **45** 个。比较复用第 69 块交付代码、同输入、同 REPEATABLE-READ 的最终证据及冻结二进制 `bfa5ea30…`。主文件新增成功 **5**、columns 新增成功 **11**，旧成功丢失、新增失败及共同错误块变化均为 **0**；解除行号分别为 **86、100、122、304、305** 和 **68、92、189、214、378、384、390、396、402、408、414**。其余三份 success/error 逐字一致，不把既有通过归因于本块。

`auto_increment.sql` 保留 **24** 条独立失败：BIGINT 大起始值及级联 **14**、signed TINYINT 起始值 254 及级联 **7**、显式小数值转换 **3**。`auto_increment_columns.sql` 保留 **10** 条失败：整数字面量超界诊断差 **2**、LOAD DATA 及级联 **4**、AUTO_INCREMENT DEFAULT 校验诊断差 **4**；完整行号见逐文件记录。

最终 18 个 Rust 集中目标为 **90 通过、0 失败、4 个既有旧 reader 条件忽略**，`auto_increment_exhaustion` 为 **4/4**；忽略项需要 v45、v46、v55 或 v58 reader，不计为通过。统一使用 `RUST_MIN_STACK=8388608`，集中回归用时 **672.46 秒**。序号提交故障与强杀守卫另为 **2/2**。候选 make build、版本、扩大全目标 Clippy（630.14 秒，仅四项既有允许）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **431 个代码文件、123329 物理行**，回放后 SHA256 不变。首次完整回归发现四处旧 1264 断言，按新共同语义修正并重跑相关目标及完整 18 目标。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**45** 个证据产物及带官方行号的逐语句差分见[机器审计](../compatibility/results/2026-11-18-auto-increment-exhaustion-final-audit-macos-arm64.json)。

`integer_auto_increment_allocate_before_range_check_subscope_accepted=true`、`auto_increment_exhaustion_type_and_value_diagnostic_subscope_accepted=true`、`autonomous_exhaustion_high_water_rollback_restart_subscope_accepted=true`、`persistent_and_temporary_exhaustion_subscope_accepted=true`、`unsigned_bigint_failed_batch_exhausted_sentinel_subscope_accepted=true` 仅接受上述有界子范围；索引元数据、ODKU edge 和事务 PREPARE 三份严格验收为 true，两份 AUTO_INCREMENT 文件为 false，`selected_official_files_accepted=false`。`full_auto_increment_support=false`、`odku_auto_increment_update_support=false`、`no_auto_value_on_zero_support=false`、`distributed_sequence_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-18-自增耗尽的分配后校验与自治高水位)。

Confirmed（会话 auto_increment_offset 与建表起始序号，`bfa5ea30…`，2026-11-18）：固定 MO `variables.go` 将该变量定义为动态整数，默认 1、范围 1–65535；`build_ddl.go::getAutoIncrementOffsetFromVariables` 在建表时读取会话值，非零表级 `AUTO_INCREMENT` 随后覆盖。MO 内部保存 `value - 1`，Rust 的 `Sequences::create` 直接接受首个可分配值，因此写入相同起点而不复制内部表示。

Rust `Session` 保存独立偏移，经 `EvalContext` 接入普通 DDL、SQL PREPARE/EXECUTE 和会话临时表。支持无作用域、SESSION、LOCAL 的直接字面量赋值、DEFAULT、合法值校验及 SESSION readback；非法值保持原会话值并返回 20101/HY000。非零表选项优先，零选项回退到会话值；已有表保留自治 `sequences.redb` 高水位，后续 SET 不重写。GLOBAL 赋值继续拒绝，GLOBAL readback 与 `auto_increment_increment` 保持默认 1。详见 [ADR 0138](adr/0138-auto-increment-offset.md)。无新增依赖、存储字段、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `bfa5ea308394593b14c786e943fe0559548003238e4f53b47cf6311f53b5b81b`（mtime `2026-11-18 03:32:05 +0800`，size 28061378）串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`auto_increment/auto_increment.sql`](../compatibility/results/2026-11-18-auto-increment-offset-auto-macos-arm64.json) | 292 | 29 | 0 | 0 | 0 | 0 | 1 / failed |
| [`auto_increment/auto_increment_columns.sql`](../compatibility/results/2026-11-18-auto-increment-offset-auto-columns-macos-arm64.json) | 265 | 21 | 0 | 0 | 0 | 0 | 1 / failed |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-18-auto-increment-offset-index-metadata-macos-arm64.json) | 89 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-18-auto-increment-offset-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-18-auto-increment-offset-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

五份分别记录，不加总；tester exit 为 **1、1、0、0、0**，均无文件级超时、未报告、上游跳过、异常、未执行、结果解析诊断或基础设施错误。每份证据目录各 9 个产物，共 **45** 个。比较复用第 68 块同 HEAD `4ff77db4…`、同输入、同 REPEATABLE-READ 的最终证据及冻结二进制 `5678368e…`。主文件新增成功 **5**、旧成功丢失 **0**，解除第 **431、434、436、439、442** 行；新增失败行及共同错误块变化均为 **0**。其余四份 success/error 逐字一致，不把既有通过归因于本块。

`auto_increment.sql` 保留 **29** 条独立失败：BIGINT 大起始值及级联 **14**（108–114、313–319），signed TINYINT 起始值 254 及级联 **7**（324–330），自增耗尽诊断差 **5**（86、100、122、304、305），显式小数值舍入与 MO 期望截断不同 **3**（164、366、367）。`auto_increment_columns.sql` 的 **21** 条失败保持为整数字面量超界诊断差 **2**、自增耗尽诊断差 **11**、LOAD DATA 及级联 **4**、AUTO_INCREMENT DEFAULT 校验诊断差 **4**；完整行号见逐文件记录。

最终 17 个 Rust 集中目标为 **86 通过、0 失败、4 个既有旧 reader 条件忽略**，`auto_increment_offset` 为 **3/3**；忽略项需要 v45、v46、v55 或 v58 reader，不计为通过。统一使用 `RUST_MIN_STACK=8388608`，集中回归用时 **727.46 秒**。候选 make build、版本、扩大全目标 Clippy（592.21 秒，仅四项既有允许）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **430 个代码文件、123134 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**45** 个证据产物及带官方行号的逐语句差分见[机器审计](../compatibility/results/2026-11-18-auto-increment-offset-final-audit-macos-arm64.json)。

`session_auto_increment_offset_assignment_readback_subscope_accepted=true`、`create_time_offset_and_nonzero_table_option_precedence_subscope_accepted=true`、`persistent_and_temporary_create_time_offset_subscope_accepted=true`、`offset_sql_prepare_last_insert_id_autonomous_rollback_restart_subscope_accepted=true` 仅接受上述有界子范围；索引元数据、ODKU edge 和事务 PREPARE 三份严格验收为 true，两份 AUTO_INCREMENT 文件为 false，`selected_official_files_accepted=false`。`global_auto_increment_offset_assignment_support=false`、`auto_increment_increment_assignment_support=false`、`full_auto_increment_support=false`、`odku_auto_increment_update_support=false`、`distributed_sequence_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-18-会话-auto_increment_offset-与建表起始序号)。

Confirmed（列内 UNIQUE KEY 与自增列选项共同解析，`5678368e…`，2026-11-18）：固定 MO `mysql_sql.y::column_attribute_list/column_attribute_elem/keys` 将 `UNIQUE KEY` 与 `AUTO_INCREMENT` 作为可重复、可换序的列属性。锁定的 sqlparser 0.53 默认只消费列内 `UNIQUE`，Rust 原 token 规范化又仅覆盖后继逗号或右括号的形式，导致持久及临时 `UNIQUE KEY AUTO_INCREMENT` 建表和后续语句失败。

Rust 在 MO dialect 的 `parse_column_option` 扩展点消费未加引号的 `UNIQUE KEY`，复用约束特性解析并生成与 `UNIQUE` 相同的标准 `ColumnOption::Unique`，删除 CREATE TABLE 的局部 `KEY` 删除规则。Schema、唯一索引、自增元数据、1062、自治序号、SQL PREPARE、事务和恢复沿用原 owner；ALTER unnamed PRIMARY KEY 适配不变。详见 [ADR 0137](adr/0137-column-unique-key.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `5678368e9e9d9a1cb88e02132ea60887973b0278ea231c065b1cc0c642409140`（mtime `2026-11-18 02:46:07 +0800`，size 28061122）串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`auto_increment/auto_increment.sql`](../compatibility/results/2026-11-18-column-unique-key-auto-macos-arm64.json) | 287 | 34 | 0 | 0 | 0 | 0 | 1 / failed |
| [`auto_increment/auto_increment_columns.sql`](../compatibility/results/2026-11-18-column-unique-key-auto-columns-macos-arm64.json) | 265 | 21 | 0 | 0 | 0 | 0 | 1 / failed |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-18-column-unique-key-index-metadata-macos-arm64.json) | 89 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-18-column-unique-key-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-18-column-unique-key-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

五份分别记录，不加总；tester exit 为 **1、1、0、0、0**，均无文件级超时、未报告、上游跳过、异常、未执行、结果解析诊断或基础设施错误。每份证据目录各 9 个产物，共 **45** 个。五份均以第 67 块同 HEAD、同输入、同冻结基线二进制 `cdf23bbe…` 补采对照。主文件新增成功 **20**、旧成功丢失 **0**，解除第 **67–72、74、76–78、271–276、278、280–282** 行；新增失败行及共同错误块变化均为 **0**。其余四份 success/error 逐字一致，不把既有通过归因于本块。

`auto_increment.sql` 保留 **34** 条独立失败：
- BIGINT 表起始值超出现有 parser u32 边界及 `auto_increment08` 级联 **14**：第 **108–114、313–319** 行。
- signed TINYINT 起始值 254 在建表时拒绝及 `auto_increment09` 级联 **7**：第 **324–330** 行。
- 自增耗尽诊断差 **5**：第 **86、100、122、304、305** 行。
- 显式小数值舍入与 MO 期望截断不同 **3**：第 **164、366、367** 行。
- `auto_increment_offset` 赋值及依赖结果 **5**：第 **431、434、436、439、442** 行。

`auto_increment_columns.sql` 的 **21** 条失败保持为整数字面量超界诊断差 **2**（62、183）、自增耗尽诊断差 **11**（68、92、189、214、378、384、390、396、402、408、414）、LOAD DATA 解析及空表 SELECT 级联 **4**（339、350、362、363）、AUTO_INCREMENT DEFAULT 校验诊断差 **4**（367–370）。

最终 15 个 Rust 集中目标为 **72 通过、0 失败、3 个既有旧 reader 条件忽略**，`create_index` 为 **4/4**；忽略项需要 v66 或 v58 reader，不计为通过。统一使用 `RUST_MIN_STACK=8388608`，集中回归用时 **664.91 秒**。候选 make build、版本、扩大全目标 Clippy（515.17 秒，仅四项既有允许）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **429 个代码文件、122907 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**45** 个证据产物及带官方行号的逐语句差分见[机器审计](../compatibility/results/2026-11-18-column-unique-key-final-audit-macos-arm64.json)。

`column_unique_key_common_syntax_subscope_accepted=true`、`column_unique_key_auto_increment_option_order_subscope_accepted=true`、`persistent_and_temporary_unique_auto_increment_subscope_accepted=true`、`existing_unique_index_sequence_prepare_rollback_restart_subscope_accepted=true` 仅接受上述有界子范围；索引元数据、ODKU edge 和事务 PREPARE 三份严格验收为 true，两份 AUTO_INCREMENT 文件为 false，`selected_official_files_accepted=false`。`full_auto_increment_support=false`、`auto_increment_offset_support=false`、`odku_auto_increment_update_support=false`、`full_index_constraint_and_optimizer_support=false`、`distributed_sequence_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。真实断电、满盘及跨进程恢复未验证。逐文件分类见 [MO 回归记录](mo-regression.md#2026-11-18-列内-unique-key-与自增列选项的共同解析)。

Confirmed（ALTER TABLE DROP INDEX/KEY 持久索引生命周期，`cdf23bbe…`，2026-11-18）：固定 MO `mysql_sql.y::alter_table_drop` 将 DROP INDEX/KEY 绑定为索引删除，`build_ddl.go::buildAlterTableInplace` 在真实索引目录解析名称并返回缺失诊断，`ResolveAlterTableAlgorithm` 将独立删索引归为 INPLACE，`compile/ddl.go` 删除索引存储及目录项。

Rust 在 MO dialect 为 sqlparser 0.53 补充通用 ALTER 解析适配，将 DROP INDEX/KEY 统一到 `AlterOperation::DropIndex`，canonical SQL 恢复真实语法并做 AST 往返。纯删索引及其与 RENAME 的组合不扫描行，复用 `indexes::cleanup_index`；组合 DROP COLUMN 或主键变化时由既有 `prepare_reshape/apply` 按最终 Schema 统一处理。FULLTEXT 删除目录定义，权限、PREPARE、事务和重启沿用原 owner。详见 [ADR 0136](adr/0136-alter-drop-index.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `cdf23bbe0581a89d5d0e5c7fd871344b714c393911f1da4f16047cb5978c37d2`（mtime `2026-11-18 01:54:18 +0800`，size 28061106）串行回放三份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/show/IndexMetadata.test`](../compatibility/results/2026-11-18-alter-drop-index-show-index-metadata-macos-arm64.json) | 85 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-18-alter-drop-index-index-metadata-macos-arm64.json) | 89 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`pessimistic_transaction/select_for_update.sql`](../compatibility/results/2026-11-18-alter-drop-index-select-for-update-macos-arm64.json) | 502 | 103 | 38 | 0 | 0 | 0 | 1 / failed |

三份分别记录，不加总；均无文件级超时、未报告、上游跳过、异常、未执行、结果解析诊断或基础设施错误。`IndexMetadata.test` 没有第 66 块同 HEAD 基线，只报告绝对严格通过。`ddl/index_metadata.sql` 的 success/error 与第 54 块严格基线逐字一致。SI 主文件相对第 66 块新增成功 **11**，即第 **60、62、236、237、300、301、378、379、428、429、755** 行对应的 6 条 ALTER 和 5 条 SHOW CREATE；旧成功丢失、新增失败行及共同错误块变化均为 **0**，38 条官方忽略不计为通过。

SI 主文件保留 **103** 条失败：
- 进程级写许可使另一会话写返回 1205 **24**：第 **9、22、106、118、127、149、169、204、271、280、344、357、451、461、503、587、597、687、698、722、906、920、958、994** 行。
- 上述写拒绝或 SI 冲突后的 SELECT 数据差异，并含结果集中的既有类型元数据差 **50**：第 **10、23、119、122、128、139、150、161、170、205、210、213、216、221、224、227、232、242、245、247、272、277、281、286、291、296、306、345、358、366、369、387、390、452、462、465、493、496、500、504、507、688、699、723、728、912、925、955、961、997** 行。
- SI 稳定快照在另一会话已推进写纪元后返回 20619 w-w conflict **2**：第 **138、492** 行。
- PARTITION BY KEY 分区建表尚未实现 **1**：第 **542** 行。
- su_05 分区表未创建后的表不存在级联失败 **23**：第 **543、547、550、552–553、556–557、560、563、565–566、570、573、575–576、580、583、586、588、593、596、598、601** 行。
- WITH/递归 WITH 的最外层 FOR UPDATE 尚未实现 **3**：第 **865、966、984** 行。

最终 14 个 Rust 集中目标为 **64 通过、0 失败、1 个既有 v58 reader 条件忽略**，`drop_index` 为 **6/6**。统一使用 `RUST_MIN_STACK=8388608`。候选 make build、版本、扩大全目标 Clippy（663.87 秒，仅四项既有允许）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **429 个代码文件、122842 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**27** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-18-alter-drop-index-final-audit-macos-arm64.json)。

`alter_table_drop_index_key_persistent_subscope_accepted=true`、`ordered_multi_operation_drop_index_final_schema_subscope_accepted=true`、`secondary_entry_cleanup_and_fulltext_catalog_subscope_accepted=true`、`alter_drop_index_prepare_rollback_restart_and_privilege_subscope_accepted=true` 仅接受上述有界子范围；两份索引文件严格验收为 true，SI 主文件为 false，`selected_official_files_accepted=false`。`full_alter_support=false`、`multi_operation_add_index_support=false`、`temporary_table_alter_drop_index_support=false`、`alter_index_visibility_reindex_support=false`、`foreign_key_vector_and_partition_index_support=false`、`optimizer_index_selection_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。SI 主文件只做 REPEATABLE-READ 回放，RC 全文件未运行。真实断电、满盘和跨进程恢复未验证。未跑 1009 或 make experiments，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

Confirmed（SELECT FOR UPDATE 单写者锁定读，`9c0f08ab…`，2026-11-18）：固定 MO `query_builder.go::bindSelect/collectLockTargets/buildUnion` 收集外层扫描锁目标并拒绝 UNION 锁定读，`base_binder.go::baseBindSubquery` 隔离子查询锁状态，`lock_op.go::Call/performLock` 在事务内获取排他锁。

Rocks RC 候选现支持普通持久表单整数主键的不带符号的单个数字字面量等值锁定读，以及无二级索引、外键和外键依赖且不改主键的点 UPDATE/DELETE。事务行锁在原生写许可之前获取，等待后刷新快照并重验表身份；不同行的点写可以在只持行锁的事务期间提交，同键写等待后读取最新提交。真实 MySQL 网关的指定 Go 裁判通过；其余形状继续使用保守 Exclusive，持原生写许可后的锁升级冲突立即返回 1205。行锁使用进程内 owner，原生写事务仍串行；多持有者升级可能超时，无死锁检测或分布式锁。详见 [ADR 0174](adr/0174-local-row-locks.md)。以下历史全量结果仍描述原单写者候选，不能外推为新版本全量验收。无新增依赖、ABI、wire 或存储格式变化。

SI 保留稳定快照和写纪元 20619；RC 复用 `lock_wait_timeout`、取消和 Condvar 等待，取得许可后刷新到最新已提交快照。自动提交语句在成功或错误后释放，显式事务及 `autocommit=0` 持有到 COMMIT、ROLLBACK、断连或 fatal 清理；PREPARE 不提前取锁。UNION、FOR SHARE、OF、NOWAIT、SKIP LOCKED、嵌套/DML 子查询锁子句及通用 WITH SELECT 保持明确边界。

最终同一 SHA256 `9c0f08ab84881bdb9df1c93de0bbc95a12b55abbe5a654bbd041601d72365369`（mtime `2026-11-18 00:43:16 +0800`，size 28061010）串行回放七份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`pessimistic_transaction/select_for_update.sql`](../compatibility/results/2026-11-18-select-lock-select-for-update-macos-arm64.json) | 491 | 114 | 38 | 0 | 0 | 0 | 1 / failed |
| [`dml/update/update.test`](../compatibility/results/2026-11-18-select-lock-update-macos-arm64.json) | 168 | 0 | 17 | 0 | 0 | 0 | 0 / passed（含官方忽略通过） |
| [`optimistic/flush.test`](../compatibility/results/2026-11-18-select-lock-si-flush-macos-arm64.json) | 35 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`pessimistic_transaction/flush.test`](../compatibility/results/2026-11-18-select-lock-rc-flush-macos-arm64.json) | 35 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-18-select-lock-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`dml/update/update_pg_style_from.sql`](../compatibility/results/2026-11-18-select-lock-from-macos-arm64.json) | 80 | 17 | 0 | 0 | 0 | 0 | 1 / failed |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-18-select-lock-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

七份分别记录，不加总；均无文件级超时、未报告、上游跳过、异常、未执行、结果解析诊断或基础设施错误。UPDATE 相对第 65 块同 HEAD、同隔离基线只在第 **199** 行新增成功 **1**，旧成功丢失及新增失败行均为 **0**，17 条官方忽略不计为通过。FROM、edge 和事务 PREPARE 的 success/error 与第 65 块逐字一致；SI/RC FLUSH 与第 56 块记录逐字一致。锁定读主文件没有第 65 块同 HEAD 基线，只报告绝对结果和完整失败分类，不使用历史全量数字冒充差分。

主文件保留 **114** 条失败：
- 进程级写许可使另一会话写返回 1205；这是与 MO 行/目标锁的已声明语义差 **24**：第 **9、22、106、118、127、149、169、204、271、280、344、357、451、461、503、587、597、687、698、722、906、920、958、994** 行。
- 上述写拒绝或 SI 冲突后的 SELECT 数据差异，并含结果集中的既有类型元数据差 **50**：第 **10、23、119、122、128、139、150、161、170、205、210、213、216、221、224、227、232、242、245、247、272、277、281、286、291、296、306、345、358、366、369、387、390、452、462、465、493、496、500、504、507、688、699、723、728、912、925、955、961、997** 行。
- SI 稳定快照在另一会话已推进写纪元后返回 20619 w-w conflict **2**：第 **138、492** 行。
- ALTER TABLE ... DROP INDEX 尚未实现 **6**：第 **60、236、300、378、428、755** 行。
- DROP INDEX 未执行后的 SHOW CREATE TABLE 索引及元数据级联差异 **5**：第 **62、237、301、379、429** 行。
- PARTITION BY KEY 分区建表尚未实现 **1**：第 **542** 行。
- su_05 分区表未创建后的表不存在级联失败；两条同时遇到写许可占用的 DML 已归入首类 **23**：第 **543、547、550、552–553、556–557、560、563、565–566、570、573、575–576、580、583、586、588、593、596、598、601** 行。
- WITH/递归 WITH 的最外层 FOR UPDATE 尚未实现 **3**：第 **865、966、984** 行。

最终 23 个 Rust 集中目标为 **131 通过、0 失败、3 个旧 reader 条件忽略**，新增 `select_for_update` 为 **6/6**；忽略项需要 v67、v58、v32 reader，不计为通过。统一使用 `RUST_MIN_STACK=8388608`。候选 make build、版本、扩大全目标 Clippy（569.11 秒，仅四项既有允许）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **429 个代码文件、122516 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**63** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-18-select-for-update-final-audit-macos-arm64.json)。

`outer_bare_select_for_update_subscope_accepted=true`、`single_writer_permit_lock_read_subscope_accepted=true`、`lock_read_then_write_permit_reuse_subscope_accepted=true`、`read_committed_wait_timeout_cancel_and_latest_snapshot_subscope_accepted=true`、`deferred_prepare_locking_subscope_accepted=true` 仅接受上述有界子范围；SI/RC FLUSH、edge 和事务 PREPARE 四份文件严格验收为 true，UPDATE 仅含官方忽略通过，主文件和 FROM 为 false，`selected_official_files_accepted=false`。`full_select_for_update_support=false`、`row_or_target_lock_support=false`、`multi_writer_support=false`、`full_transaction_isolation_and_lock_support=false`、`official_read_committed_select_for_update_file_replayed=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。主文件仅以 SI 回放；RC 由集中并发测试及独立 RC FLUSH 守护覆盖。真实断电、满盘和跨进程 owner 恢复未验证。未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

Confirmed（UPDATE 自增列显式赋值与自主高水位，`4c966cc7…`）：固定 MO `bind_update.go::bindUpdate` 为被更新自增列接入 `PRE_INSERT(IsNewUpdate=true)`，`preinsert.go::shouldConvertZeroToNull` 保留 UPDATE 显式零，`column_cache.go::insertAutoValues/updateTo` 只推进正数高水位。

Rust 普通单表、带 ORDER BY/LIMIT 的单表、JOIN、多目标及 UPDATE FROM 复用同一行转换和 `Sequences::advance_update`。扫描时每个赋值自增列只保留正数高水位；显式零保持、负数不推进、NULL 返回 3819，多列及 no-op 行遵循同一规则。自主 `sequences.redb` 在主键/唯一索引校验前以 Immediate 提交，高水位不随冲突或业务 ROLLBACK 回退，行和索引继续在主事务原子写入。支持 SQL PREPARE、多自增列、重启及无符号耗尽；ODKU 自增更新和非常量 NULL 自动生成保持边界。具体差别见 [ADR 0134](adr/0134-auto-increment-update.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `4c966cc7664a292645e22df5095af92e49baeb65168db0947beb5f5363c925eb`（mtime `2026-11-17 22:33:06 +0800`，size 27995906）串行回放六份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/update/update.test`](../compatibility/results/2026-11-17-auto-update-update-macos-arm64.json) | 167 | 1 | 17 | 0 | 0 | 0 | 1 / failed |
| [`auto_increment/auto_increment.sql`](../compatibility/results/2026-11-17-auto-update-auto-macos-arm64.json) | 267 | 54 | 0 | 0 | 0 | 0 | 1 / failed |
| [`auto_increment/auto_increment_columns.sql`](../compatibility/results/2026-11-17-auto-update-auto-columns-macos-arm64.json) | 265 | 21 | 0 | 0 | 0 | 0 | 1 / failed |
| [`dml/update/update_pg_style_from.sql`](../compatibility/results/2026-11-17-auto-update-from-macos-arm64.json) | 80 | 17 | 0 | 0 | 0 | 0 | 1 / failed |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-17-auto-update-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-17-auto-update-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

六份分别记录，不加总；均无文件级超时、未报告、上游跳过或结果解析诊断。UPDATE 相对第 64 块只在第 133、135 行新增成功 **2**，旧成功丢失及新增失败行均为 **0**，仅剩第 199 行 SELECT FOR UPDATE；UPDATE FROM、edge 和事务 PREPARE 的 success/error 逐字一致。两份 AUTO_INCREMENT 没有同 HEAD 基线，只报告绝对结果：前者 54 条失败为列形状/起始值及级联 41、耗尽诊断 5、小数转换 3、offset 及依赖 5；后者 21 条失败为整数超界诊断 2、耗尽诊断 11、LOAD DATA 及级联 4、DEFAULT 校验诊断 4。完整行号见[逐文件回归](mo-regression.md#2026-11-17-update-自增列显式赋值与自主高水位)。

最终 19 个 Rust 集中目标为 **110 通过、0 失败、3 个旧 reader 条件忽略**，新增 `auto_increment_update` 为 **4/4**；忽略项需要 v67、v58、v32 reader，不计为通过。统一使用 `RUST_MIN_STACK=8388608`。候选 make build、版本、扩大全目标 Clippy（573.31 秒，仅四项既有允许）、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **428 个代码文件、122113 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**54** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-17-auto-increment-update-final-audit-macos-arm64.json)。

`ordinary_update_explicit_auto_increment_subscope_accepted=true`、`ordered_join_from_and_multi_target_auto_increment_subscope_accepted=true`、`autonomous_update_high_water_and_rollback_subscope_accepted=true`、`auto_increment_update_null_constraint_subscope_accepted=true`、`unsigned_auto_increment_update_exhaustion_subscope_accepted=true`、`sql_prepare_auto_increment_update_subscope_accepted=true` 仅接受上述有界子范围；edge 和事务 PREPARE 文件严格验收为 true，另四份为 false，`selected_official_files_accepted=false`。`full_auto_increment_support=false`、`odku_auto_increment_update_support=false`、`dynamic_null_auto_increment_update_support=false`、`no_auto_value_on_zero_support=false`、`select_for_update_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_transaction_isolation_and_lock_support=false`、`full_persistent_recovery_verified=false`、`distributed_sequence_support=false`、`user_first_stage_complete=false`。内部 SELECT/JOIN 保持 4 MiB 物化预算，写集保持 16 MiB；真实断电、满盘、两文件同恢复点和跨格式迁移未验证。未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

Confirmed（UPDATE 写前源行排序与限额，`a58e0d34…`）：固定 MO `mysql_sql.y::update_no_with_stmt` 的普通 `table_reference` UPDATE 接收 `order_by_opt limit_opt`，`build_update.go::buildTableUpdate` 与 `bind_update.go::bindUpdate` 在内部 SELECT 中先排序、截断再写入。

Rust `sql.rs` 在分类前暂存并恢复真实 ORDER BY/LIMIT 表达式；有序单表 UPDATE 复用 `engine/multi_update.rs` 的旧行、真实行键和赋值投影，经既有 SELECT/JOIN 绑定、排序与 TOP-N 后进入原写事务。支持普通单表 ORDER BY、可选 LIMIT、多排序键及方向、普通 JOIN 源列排序和 SQL PREPARE。无 ORDER BY 的单表 UPDATE 保持直接扫描路径；UPDATE FROM 后 ORDER BY/LIMIT、JOIN/多目标 UPDATE LIMIT 保持拒绝。具体差别见 [ADR 0133](adr/0133-update-order-by.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `a58e0d34e4fc5918bbeb1a2093af899113417df19b83da00204fd1348dde6f76`（mtime `2026-11-17 21:25:58 +0800`，size 27994594）串行回放四份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/update/update.test`](../compatibility/results/2026-11-17-update-order-update-macos-arm64.json) | 165 | 3 | 17 | 0 | 0 | 0 | 1 / failed |
| [`dml/update/update_pg_style_from.sql`](../compatibility/results/2026-11-17-update-order-from-macos-arm64.json) | 80 | 17 | 0 | 0 | 0 | 0 | 1 / failed |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-17-update-order-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-17-update-order-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

四份分别记录，不加总；均无文件级超时、未报告、上游跳过或结果解析诊断。UPDATE 第 **88–89** 行新增成功 **2**，旧成功丢失及新增失败行均为 **0**；剩余失败为自增列更新 **2**、SELECT FOR UPDATE **1**，共同错误块逐字不变。UPDATE FROM 的 **17** 条失败仍为生成列及外键 DDL/级联，success/error 与第 63 块基线逐字一致。edge 与事务 PREPARE 日志也逐字一致；官方忽略和 FROM 后子句预期错误均不计为对应执行能力通过。

最终 16 个 Rust 集中目标为 **90 通过、0 失败、2 个旧 reader 条件忽略**，新增 `update_order_by` 为 **3/3**；忽略项需要 v67、v32 reader，不计为通过。统一使用 `RUST_MIN_STACK=8388608`。候选 make build、版本、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **427 个代码文件、121772 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**36** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-17-update-order-by-final-audit-macos-arm64.json)。

扩大全目标 Clippy 初次检出本块一处 `obfuscated_if_else`，修正后以 exit **0** 完成，用时 **623.68 秒**；16 个 Rust 目标和四份 final2 回放均在最终源码上重新通过。仅使用四项既有允许，没有本块 lint 豁免。

`single_table_update_order_by_subscope_accepted=true`、`single_table_update_order_by_limit_subscope_accepted=true`、`multi_key_order_direction_subscope_accepted=true`、`ordinary_join_update_source_order_subscope_accepted=true`、`sql_prepare_ordered_update_subscope_accepted=true`、`ordered_update_atomicity_and_rollback_subscope_accepted=true` 仅接受上述有界子范围；edge 和事务 PREPARE 文件严格验收为 true，两份 UPDATE 文件为 false，`selected_official_files_accepted=false`。`full_update_order_by_support=false`、`join_update_limit_support=false`、`multi_target_update_limit_support=false`、`update_from_order_by_limit_execution_support=false`、`order_by_nulls_first_last_and_with_fill_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_transaction_isolation_and_lock_support=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。内部 SELECT/JOIN 保持 4 MiB 物化预算，写集保持 16 MiB；JOIN/多目标 LIMIT、FROM 后子句执行、自增更新、SELECT FOR UPDATE、临时关系写入和通用流式 UPDATE 未接受。未跑聚合 make check、1009、历史长清单或 make experiments，真实断电、满盘和跨格式迁移未验证。未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

Confirmed（确定性算术常量表达式列默认值，`7b98b23e…`）：固定 MO `pkg/sql/plan/build_util.go::buildDefaultExpr` 使用 DefaultBinder、目标类型 cast 和 ConstantFold 在 DDL 时求值，`build_ddl.go::buildTableDefs` 与 `build_alter_add_column.go` 共用该入口。

Rust `schema.rs` 识别字面量、括号、一元 `+/-`、二元 `+ - * / DIV MOD %` 组成的确定性常量及标准 `TypedString`。新增 `default_expr.rs` 复用行式 `expr::eval` 和 `schema::coerce`，在 CREATE/ALTER 绑定期把结果写回既有 `ColumnDefault { value, sql, display, timestamp_scale }`；`sql.rs` 与 `write.rs` 共用该 owner。INSERT、UPDATE、多目标 UPDATE、ODKU、SQL PREPARE、ALTER 回填、目录展示和重启继续读取同一元数据。普通字面量、直接负数字面量和 CURRENT_TIMESTAMP 保持原路径。具体差别见 [ADR 0132](adr/0132-arithmetic-column-defaults.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `7b98b23e22c817560626570b57d911d7e2206fec88d8c4988ddf3f215fcf1f0a`（mtime `2026-11-17 19:24:01 +0800`，size 27992562）串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/update/update.test`](../compatibility/results/2026-11-17-arithmetic-defaults-update-macos-arm64.json) | 163 | 5 | 17 | 0 | 0 | 0 | 1 / failed |
| [`optimistic/insert.test`](../compatibility/results/2026-11-17-arithmetic-defaults-optimistic-macos-arm64.json) | 203 | 41 | 21 | 1 | 0 | 0 | 1 / failed |
| [`pessimistic_transaction/insert.test`](../compatibility/results/2026-11-17-arithmetic-defaults-pessimistic-macos-arm64.json) | 181 | 17 | 77 | 1 | 0 | 0 | 1 / failed |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-17-arithmetic-defaults-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-17-arithmetic-defaults-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

五份分别记录，不加总；均无文件级超时、未报告、上游跳过或结果解析诊断。相对第 62 块，UPDATE 第 117–125 行算术 DEFAULT 及级联新增成功 **9**，两份 INSERT 第 40–42、45–47 行各新增成功 **6**，所有文件旧成功丢失及新增失败行均为 **0**。edge 与事务 PREPARE 的 success/error 逐字一致；optimistic 的其余错误块逐字一致。pessimistic 的第 222、224、228、229 行保留大插入超时、写冲突、中断及失败后计数的时间相关差异，异常超时从第 222 行移至第 224 行，相关路径仍未接受。

UPDATE 剩余 **5** 条失败为 ORDER BY/LIMIT 及级联 **2**、自增列更新 **2**、SELECT FOR UPDATE **1**。optimistic 剩余 **41** 条失败为 NOW() 默认值及级联 3、DATE(...) 默认值及级联 3、重复键诊断 1、扫描预算 1、mo_ctl 4、自插入/事务 9、LOAD DATA 2、CLUSTER BY 及级联 18，另有第 227 行 6000 ms 异常。pessimistic 剩余 **17** 条失败为 NOW() 3、DATE(...) 3、mo_ctl 5、自插入/事务 6，另有第 224 行 6000 ms 异常。官方忽略和异常均不计为通过。

最终 17 个 Rust 集中目标为 **103 通过、0 失败、4 个旧 reader 条件忽略**，其中 `column_defaults` 为 **4 通过、1 忽略**；忽略项需要 v67、v52、v66、v32 reader，不计为通过。统一使用 `RUST_MIN_STACK=8388608`。候选 make build、版本、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **426 个代码文件、121453 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**45** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-17-arithmetic-defaults-final-audit-macos-arm64.json)。

扩大全目标 Clippy 初次以 exit 101 检出本块两处 `redundant_guards`，将运算符直接写入 match 模式后，最终运行以 exit **0** 完成，用时 **457.48 秒**；17 个 Rust 目标也在最终源码上重新通过。仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有允许，没有本块 lint 豁免。

`deterministic_arithmetic_column_default_subscope_accepted=true`、`typed_string_column_default_subscope_accepted=true`、`create_alter_insert_update_multi_update_odku_prepare_default_reuse_subscope_accepted=true`、`column_default_catalog_and_restart_subscope_accepted=true` 仅接受上述有界子范围；edge 和事务 PREPARE 文件严格验收为 true，三份主文件为 false，`selected_official_files_accepted=false`。`full_column_default_expression_support=false`、`general_dynamic_function_default_support=false`、`now_function_default_support=false`、`date_constructor_default_support=false`、`float_expression_to_decimal_default_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_transaction_isolation_and_lock_support=false`、`full_persistent_recovery_verified=false`、`user_first_stage_complete=false`。任意函数、列引用、变量、参数、子查询、生成列及通用表达式默认值未接受；既有 FLOAT 表达式写 DECIMAL 的拒绝保持。未跑聚合 make check、1009、历史长清单或 make experiments，真实断电、满盘和跨格式迁移未验证。未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

2026-11-26 增量：已支持的非递归 WITH SELECT、WITH UPDATE 和持久视图逐声明使用同一事务 View 绑定与鉴权，包括未引用声明；视图读取使用对应 DEFINER/INVOKER 身份并重新检查授权。没有保存原始 DDL 的旧视图无法恢复之前丢失的声明。会因展开丢失、复制或重排占位符的形状明确拒绝，完整参数身份绑定、递归和嵌套 WITH 仍未实现。双后端、真实 MySQL 和完整门禁各以本轮 RESULT 的具体结果为准；MO 参考服务本轮未验证。以下 `unused_cte_catalog_prebinding_support=false` 为原阶段的历史结论，不代表本增量后的已测子范围。

Confirmed（WITH UPDATE 的非递归 CTE 只读来源，`f9b13a1e…`）：固定 MO `pkg/sql/parsers/tree/update.go::Update` 保存 `With`，`pkg/sql/plan/build_update.go::selectUpdateTables` 将其传给内部 SELECT，`pkg/sql/plan/query_builder.go::preprocessCte/bindNoRecursiveCte/buildTable` 统一绑定 CTE 声明与引用。

Rust `sql.rs` 在 MO dialect 中识别 WITH 后的 UPDATE，复用同一 UPDATE/FROM/LIMIT 解析入口，将非递归 SELECT CTE 按声明顺序降为现有派生来源。所有声明先做支持形状校验，声明列别名随来源传播，新鲜展开的查询不在外层更宽作用域中重复展开。目标树与 FROM 中的 CTE 均为只读来源，SET 左列仍只绑定真实目标；执行复用 `engine/multi_update.rs`、`join.rs`、递归派生鉴权和写层，SQL PREPARE 在完整降级 AST 上绑定参数。具体差别见 [ADR 0131](adr/0131-with-update-cte-sources.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `f9b13a1eaa935b3e9b9bc9b830049bf23825e2c8c0afe75f19df3866c5e181d6`（mtime `2026-11-17 17:41:41 +0800`，size 27992194）串行回放四份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/update/update_pg_style_from.sql`](../compatibility/results/2026-11-17-with-update-main-macos-arm64.json) | 80 | 17 | 0 | 0 | 0 | 0 | 1 / failed |
| [`dml/update/update.test`](../compatibility/results/2026-11-17-with-update-update-macos-arm64.json) | 154 | 14 | 17 | 0 | 0 | 0 | 1 / failed |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-17-with-update-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-17-with-update-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

四份分别记录，不加总；均无文件级超时、未报告、上游跳过或结果解析诊断。主文件只在第 63–64 行新增 CTE UPDATE FROM 及后续 SELECT 成功 2，`update.test` 只在第 33–34 行新增目标树 CTE 及后续 SELECT 成功 2，旧成功丢失均为 0，其余错误块逐字保留。edge 与事务 PREPARE 的 success/error 均与第 61 块逐字一致，只严格接受各自文件。

主文件剩余 17 条失败为 `gen_t` 生成列 DDL/级联 6、`fk_child` 生成列及外键 DDL/级联 6、`dup_t` 外键约束 DDL/级联 5。UPDATE 守护剩余 14 条为 ORDER BY/LIMIT 2、算术 DEFAULT 及级联 9、自增更新 2、SELECT FOR UPDATE 1，17 条官方忽略不计为通过。

`multi_table_update.rs` 为 **9/9**，覆盖目标树/FROM CTE、链式声明列别名、SQL PREPARE、递归/重复名称/CTE 写入拒绝及逐来源权限。普通单表 UPDATE 的 CTE 标量子查询仍保持既有 1235 拒绝。统一使用 `RUST_MIN_STACK=8388608`。

最终 14 个 Rust 集中目标为 **84 通过、0 失败、2 个既有 reader 条件忽略**，两个忽略不计为通过。候选 make build、版本、Rust/Go fmt、18 项脚本单测、make inventory 和 diff check 通过；inventory 为 **425 个代码文件、121161 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**36** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-17-with-update-final-audit-macos-arm64.json)。

扩大全目标 Clippy 以 exit **0** 完成，用时 **495.25 秒**，仅使用 `unnecessary_map_or`、`collapsible_if`、`items_after_test_module`、`approx_constant` 四项既有允许，没有本块 lint 豁免。

`with_update_nonrecursive_cte_source_subscope_accepted=true`、`with_update_target_tree_cte_subscope_accepted=true`、`with_update_from_cte_subscope_accepted=true`、`cte_declaration_order_and_column_alias_subscope_accepted=true`、`cte_read_only_per_source_authorization_subscope_accepted=true`、`sql_prepare_with_update_subscope_accepted=true` 仅接受上述有界子范围；edge 和事务 PREPARE 文件严格验收为 true，两份 UPDATE 文件为 false，`selected_official_files_accepted=false`。`full_cte_update_support=false`、`recursive_cte_support=false`、`general_with_select_or_dml_cte_support=false`、`unused_cte_catalog_prebinding_support=false`、`generated_column_support=false`、`foreign_key_constraint_support=false`、`update_order_by_limit_execution_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_transaction_isolation_and_lock_support=false`、`full_persistent_recovery_verified=false`。内部 SELECT/JOIN 保持 4 MiB 物化预算，多目标写集保持 16 MiB；临时关系/视图目标、spill 和分布式能力未接受。未跑聚合 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

Confirmed（PostgreSQL 风格 UPDATE FROM 的只读来源与 JOIN 结合性，`36db66d4…`）：固定 MO `pkg/sql/parsers/tree/update.go` 独立保存目标和 FROM，`pkg/sql/plan/build_update.go::selectUpdateTables` 将它们组成内部 SELECT，`build_constraint_util.go::getUpdateTableInfo` 只从目标树确定可写列并处理重复命中。

Rust `sql.rs` 在 assignments 后读取 FROM，将目标与完整 FROM 树组成 `target CROSS (FROM tree)`；逗号右侧的显式 JOIN 保持 NestedJoin，避免改变 `target CROSS (b LEFT JOIN c)` 的结合性。`engine/multi_update.rs` 分别展开目标与只读来源，SET 左列跳过 FROM 来源，表达式和 WHERE 在全部来源上绑定。自连接允许一个 alias 写入、另一个只读，重复命中由第 60 块的真实 redb 行键首次命中去重处理。内部 UPDATE 的 stored view 经 owned 查询输入复用 `derived_query → view_query` 和 DEFINER/INVOKER 鉴权；普通 SELECT JOIN 视图仍拒绝。每个目标要求 UPDATE 权限，每个 FROM 来源要求 SELECT 权限。具体差别见 [ADR 0130](adr/0130-update-from-read-only-sources.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `36db66d442aad6a78501e6c85e8fe905b982c5fa2a43285bd4a3e04d10f15848`（mtime `2026-11-17 01:56:07 +0800`，size 27926258）串行回放四份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/update/update_pg_style_from.sql`](../compatibility/results/2026-11-17-update-from-main-macos-arm64.json) | 78 | 19 | 0 | 0 | 0 | 0 | 1 / failed |
| [`dml/update/update.test`](../compatibility/results/2026-11-17-update-from-update-macos-arm64.json) | 152 | 16 | 17 | 0 | 0 | 0 | 1 / failed |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-17-update-from-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-17-update-from-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

四份分别记录，不加总；均无文件级超时、未报告、上游跳过或结果解析诊断。主文件没有同 HEAD 前置回放，只报告最终候选计数。其余 78 项覆盖基本 FROM、多来源、LEFT JOIN、视图、自连接和官方 ORDER BY/LIMIT 预期错误；这些预期错误不构成 ORDER BY/LIMIT 执行能力。三份守护相对第 60 块的 success/error 逐字一致，新增、丢失成功均为 0；edge 与事务 PREPARE 只严格接受各自文件。

主文件 19 条失败完整分类为 CTE UPDATE 及后续 SELECT **2**（63–64）、`gen_t` 生成列 DDL 及缺表级联 **6**（108、109、115、118、119、121）、`fk_child` 生成列及外键 DDL 与缺表级联 **6**（137、138、143、147、148、149）、`dup_t` 外键表约束 DDL 及缺表级联 **5**（189、190、193、194、195）。UPDATE 守护仍是 CTE 2、ORDER BY/LIMIT 2、算术 DEFAULT 及级联 9、自增更新 2、SELECT FOR UPDATE 1，17 条官方忽略不计为通过。

最终 14 个 Rust 集中目标为 **83 通过、0 失败、2 个既有 reader 条件忽略**；两个忽略分别需要 v67 和 v32 reader。普通 SELECT JOIN 视图拒绝、FROM 只读绑定、来源权限、自连接、重复命中、逗号结合性和 SQL PREPARE 均有窄测。加入 `relation_binding` 的 15 目标命令在 `single_source_qualifiers_bind_queries_aggregates_and_writes` 的既有排序断言处 exit 101，实际 `[[Int(-20)], [Int(-10)]]`、期望 `[[Int(-10)], [Int(-20)]]`，未纳入通过组。统一使用既有 `RUST_MIN_STACK=8388608`。

make build、版本、允许四项既有诊断的扩大全目标 Clippy、Rust/Go fmt、make inventory 和 diff check 通过；inventory 为 **425 个代码文件、120812 物理行**，回放后 SHA256 不变。聚合 `make check`、workspace 全量测试和全量 Go race/vet 未运行。**36** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-17-update-from-final-audit-macos-arm64.json)。

`update_from_read_only_source_subscope_accepted=true`、`update_from_target_assignment_binding_subscope_accepted=true`、`update_from_join_associativity_subscope_accepted=true`、`update_from_self_join_and_duplicate_match_subscope_accepted=true`、`update_from_stored_view_source_subscope_accepted=true`、`update_from_per_source_authorization_subscope_accepted=true`、`sql_prepare_update_from_subscope_accepted=true` 仅接受上述有界子范围；edge 和事务 PREPARE 文件严格验收为 true，主文件和 UPDATE 守护为 false，`selected_official_files_accepted=false`。`full_update_from_support=false`、`cte_update_support=false`、`generated_column_support=false`、`foreign_key_constraint_support=false`、`update_from_order_by_limit_execution_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_transaction_isolation_and_lock_support=false`、`full_persistent_recovery_verified=false`。内部 SELECT/JOIN 保持 4 MiB 物化预算，多目标写集保持 16 MiB；临时关系/视图目标、spill 和分布式能力未接受。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

Confirmed（多目标 UPDATE 的隐藏行键与 SELECT/JOIN 物化计划，`84afd17b…`）：固定 MO `pkg/sql/plan/build_update.go::buildTableUpdate/selectUpdateTables` 将 UPDATE 来源组成内部 SELECT，`bind_update.go::bindUpdate` 为实际目标投影旧列、更新表达式和行身份，`pkg/sql/colexec/multi_update` 消费各目标投影并维护主表及索引。

Rust `sql.rs` 将逗号目标规范化为左结合 CROSS JOIN，`engine/multi_update.rs` 绑定目标、只读来源和共享投影，`join.rs` 仅在内部 UPDATE 扫描追加真实 redb key。每个目标投影全部旧列、隐藏行键和赋值表达式，表达式读取同一 JOIN 行的原始值；派生来源复用递归执行与鉴权。隐藏键不参与 wildcard、NATURAL/USING、普通列绑定、outer scope 或客户端元数据。`write.rs` 持有装箱物化输入，按行键去重并复用 DEFAULT、类型转换、主键/唯一索引及 ON UPDATE 写层；所有目标预校验完成后统一应用。具体实现差别见 [ADR 0129](adr/0129-multi-target-update-projection.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `84afd17bfac16de54262e76dc215ccf5fc4e5a29b70f00fd6e4b8d063e08b312`（mtime `2026-11-17 00:45:13 +0800`，size 27925154）串行回放四份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/update/update.test`](../compatibility/results/2026-11-17-multi-target-update-update-macos-arm64.json) | 152 | 16 | 17 | 0 | 0 | 0 | 1 / failed |
| [`dml/insert/on_duplicate_key.sql`](../compatibility/results/2026-11-17-multi-target-update-main-macos-arm64.json) | 130 | 9 | 8 | 0 | 0 | 0 | 1 / failed |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-17-multi-target-update-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-17-multi-target-update-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

四份分别记录，不加总；均无文件级超时、未报告、上游跳过或结果解析诊断。UPDATE 第 10–13、22–23、31–32、42–43 行新增成功 10，覆盖逗号目标、派生只读来源、双目标 JOIN 和主键替换，旧成功丢失 0。其余三份 success/error 与第 59 块逐字一致。edge 与事务 PREPARE 严格守护只接受各自文件，官方忽略不计为通过。

UPDATE 剩余 16 条失败完整分类为 CTE UPDATE 及级联 2、ORDER BY/LIMIT 2、算术默认值及级联 9、自增列更新 2、SELECT FOR UPDATE 1；首差为第 33 行 CTE UPDATE。ODKU 主文件仍是分区及级联 8、独立 SLEEP(1) 1。算术默认值建表失败后的多目标 DEFAULT 语句保持级联失败，常量 DEFAULT 由 Rust 窄测独立验收。

最终 11 个 Rust 集中目标为 **67 通过、0 失败、1 个既有条件忽略**；循环依赖修复后的 `multi_table_update` 单独复验 **5/5**，覆盖后一个目标主键冲突或类型转换失败时两表均保持原值，两组不相加。统一使用既有 `RUST_MIN_STACK=8388608`。make build、版本、允许四项既有诊断的扩大全目标 Clippy、Rust/Go fmt、make inventory 和 diff check 通过；inventory 为 **425 个代码文件、120496 物理行**，回放后 SHA256 不变。完整 `make check` 在清单、18 项 Python 单测和 fmt 后以 exit 2 停在既有 `relation_catalog.rs:1062 unnecessary_map_or`、`sql.rs:1208 collapsible_if`、`string_functions.rs:113 items_after_test_module`，后续 workspace/Go 全量步骤未执行。**36** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-17-multi-target-update-final-audit-macos-arm64.json)。

`multi_target_update_projection_subscope_accepted=true`、`hidden_redb_row_identity_subscope_accepted=true`、`duplicate_match_and_no_primary_key_row_subscope_accepted=true`、`cross_target_original_row_expression_subscope_accepted=true`、`multi_target_write_atomicity_subscope_accepted=true`、`per_target_and_read_only_source_authorization_subscope_accepted=true`、`sql_prepare_multi_target_update_subscope_accepted=true` 仅接受上述有界子范围；edge 和事务 PREPARE 文件严格验收为 true，另两份为 false，`selected_official_files_accepted=false`。`cte_update_support=false`、`update_from_support=false`、`multi_target_update_limit_support=false`、`auto_increment_update_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_transaction_isolation_and_lock_support=false`、`full_persistent_recovery_verified=false`。临时关系/视图写入、同表多 alias 写入、通用大规模多表写、spill 和分布式能力未接受。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

Confirmed（DATETIME／TIMESTAMP 动态默认值与 ON UPDATE 共同时间列，`7ec282af…`）：固定 MO `pkg/sql/plan/build_util.go::buildOnUpdate` 绑定并保存列表达式，`build_update.go`、`bind_update.go` 和 `bind_insert.go` 为未显式赋值的列注入 ON UPDATE 表达式；`build_show_util.go` 与 `pkg/catalog/tuplesGen.go` 给出目录投影。

Rust `schema.rs` 通过 sqlparser 0.53 的 `ColumnOption::OnUpdate` 接受 DATETIME/TIMESTAMP 的 `DEFAULT CURRENT_TIMESTAMP` 与 `ON UPDATE CURRENT_TIMESTAMP`，两者支持 0–6 可选精度。`write.rs::updated_row` 统一普通 UPDATE 和 ODKU：显式赋值读取原始行并抑制该列自动更新，其余 ON UPDATE 列复用 `EvalContext::statement_time`。无显式精度时保留微秒后由目标列统一舍入，TIMESTAMP 保持 UTC，DATETIME 经会话时区转换。SHOW CREATE、SHOW COLUMNS 和 information_schema.columns 使用同一持久元数据。ON UPDATE、显式动态默认精度及 DATETIME 动态默认值要求 v68；旧无精度 TIMESTAMP 默认值保持原序列化形状，真实 v67 reader 拒绝 v68。具体实现差别见 [ADR 0128](adr/0128-automatic-timestamp-columns.md)。无新增依赖、ABI、wire 或 spill，最大格式 v68，ABI 14，feature bits 31。

最终同一 SHA256 `7ec282af5e2876e4e11024267bbc10e4c760dae2ac31661945cb531af9e4b841`（mtime `2026-11-16 21:47:41 +0800`，size 27867842）串行回放十份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/update/update.test`](../compatibility/results/2026-11-16-on-update-update-macos-arm64.json) | 142 | 26 | 17 | 0 | 0 | 0 | 1 / failed |
| [`dml/insert/on_duplicate_key.sql`](../compatibility/results/2026-11-16-on-update-main-macos-arm64.json) | 130 | 9 | 8 | 0 | 0 | 0 | 1 / failed |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-16-on-update-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`dml/insert/insert_duplicate.sql`](../compatibility/results/2026-11-16-on-update-duplicate-macos-arm64.json) | 426 | 144 | 0 | 0 | 0 | 0 | 1 / failed |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-16-on-update-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`dml/show/show.test`](../compatibility/results/2026-11-16-on-update-show-macos-arm64.json) | 130 | 59 | 0 | 0 | 0 | 0 | 1 / failed |
| [`dtype/datetime.test`](../compatibility/results/2026-11-16-on-update-datetime-macos-arm64.json) | 123 | 25 | 0 | 0 | 0 | 0 | 1 / failed |
| [`dtype/datetime_precision_comprehensive.sql`](../compatibility/results/2026-11-16-on-update-datetime-precision-macos-arm64.json) | 89 | 1 | 0 | 0 | 0 | 0 | 1 / failed |
| [`dtype/timestamp.test`](../compatibility/results/2026-11-16-on-update-timestamp-macos-arm64.json) | 101 | 25 | 0 | 0 | 0 | 0 | 1 / failed |
| [`dtype/timestamp_precision_comprehensive.sql`](../compatibility/results/2026-11-16-on-update-timestamp-precision-macos-arm64.json) | 61 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

十份分别记录，不加总；均无文件级超时、未报告、上游跳过或结果解析诊断。`update.test` 的两组 DATETIME 动态默认值、自动更新、显式赋值抑制及 `IS NULL/IS NOT NULL` 语句全部成功，整份仍保留多表 UPDATE 等 26 条失败和 17 条官方忽略。ODKU 主文件剩余 9 条失败为分区及级联 8、独立 SLEEP(1) 1；users 的 5 条时间列语句全部新增成功。`insert_duplicate.sql` 新增 15 条成功，覆盖 DATETIME 动态默认值表及 users 时间列。两份相对第 58 块旧成功丢失均为 0。edge、事务 PREPARE 和 TIMESTAMP 精度三份严格守护的 success/error 分别与上一接受候选逐字一致。

SHOW 文件第 120 行包含 ON UPDATE 的建表仍被同句 UUID 类型缺口拒绝，第 121 行 SHOW CREATE 因缺表层联失败；没有把该官方文件记为目录能力通过。Rust 目录测试独立验证 `timestamp NULL DEFAULT NULL ON UPDATE current_timestamp()`、精度、SHOW COLUMNS 和 information_schema。DATETIME 精度文件仅剩 STR_TO_DATE 的结果显示及元数据差；普通 DATETIME/TIMESTAMP 文件首差分别为既有时间算术和数值比较。

最终相关 Rust 六个完整目标为 **20 通过、0 失败、4 个旧 reader 条件忽略**，另有语句时钟精确守护 1 通过；新增自动时间列目标在最终源码复跑为 4 通过、1 个 v67 reader 条件忽略，随后以真实 v67 二进制执行该忽略测试并通过，覆盖四种 v68 目录。ownership 故障/强杀父测试 1 通过、110 过滤。三个真实 Go/MySQL race 测试通过，覆盖新增 COM_STMT_PREPARE、普通 UPDATE、ODKU 及两项既有 ODKU 守护。统一使用既有 `RUST_MIN_STACK=8388608`。

make build、版本、允许四项既有诊断的扩大全目标 Clippy、Rust/Go fmt、make inventory 和 diff check 通过；inventory 为 **423 个代码文件、119300 物理行**，回放后 SHA256 不变。完整 `make check` 在清单、18 项 Python 单测和 fmt 后以 exit 2 停在既有 `relation_catalog.rs:1062 unnecessary_map_or`、`sql.rs:1175 collapsible_if`、`string_functions.rs:113 items_after_test_module`，后续 workspace/Go 全量步骤未执行。**90** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-16-on-update-final-audit-macos-arm64.json)。

`automatic_timestamp_column_subscope_accepted=true`、`ordinary_update_and_odku_on_update_subscope_accepted=true`、`sql_and_binary_prepare_automatic_timestamp_subscope_accepted=true`、`automatic_timestamp_catalog_alter_restart_subscope_accepted=true`、`automatic_timestamp_v68_reader_gate_subscope_accepted=true` 仅接受上述有界子范围；edge、事务 PREPARE 和 TIMESTAMP 精度文件严格验收为 true，其余七份为 false，`selected_official_files_accepted=false`。官方忽略不计为严格通过。`generic_on_update_expression_support=false`、`full_alter_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_transaction_isolation_and_lock_support=false`、`full_persistent_recovery_verified=false`。通用 ON UPDATE 表达式、UUID、分区、SLEEP、多表 UPDATE、STR_TO_DATE 完整元数据及真实断电/满盘恢复保持缺口。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（INSERT 冲突更新的顺序暂存与唯一键共同语义，`a78fcb69…`）：固定 MO `pkg/sql/plan/build_constraint_util.go` 以候选行和旧表唯一列构造冲突计划并拒绝更新主键/唯一键目标列，`pkg/sql/plan/build_insert.go::buildInsertOnDuplicateUpdatePlans` 接入更新计划；`pkg/sql/colexec/onduplicatekey/on_duplicate_key.go::resetInsertBatchForOnduplicateKey` 顺序维护批内冲突，后续候选可命中暂存行，不同旧行唯一冲突返回重复键；`pkg/sql/colexec/multi_update/types.go::addInsertAffectRows` 对每个主表替换行计数。

Rust `write.rs::DuplicateState` 在既有 redb 写事务内按候选顺序处理持久行与暂存行，最终统一序列化并复用 `indexes::prepare/apply_prepared`。普通列读取冲突旧行，`VALUES(column)` 经 `OuterScope` 读取当前候选；UPDATE 与冲突更新共用目标列和表达式绑定。INSERT SET 由 parser 构造真实单行 VALUES AST，INSERT SELECT、SQL/二进制 PREPARE 进入同一状态机。显式主键未冲突而二级唯一键冲突保持 1062；无显式主键时唯一键冲突可更新；含 NULL 的唯一键不冲突，不同旧行冲突失败。新插入、冲突更新和 no-op 冲突更新各计 1。自增在冲突处理前分配，失败可留下序号间隔。具体差别与边界见 [ADR 0127](adr/0127-insert-on-duplicate-key-update.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

最终同一 SHA256 `a78fcb69d7ca4e39b7905b9dd6527f9ef6e0c006903e03243f8463a161277199`（mtime `2026-11-16 19:48:37 +0800`，size 27848146）串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`dml/insert/on_duplicate_key.sql`](../compatibility/results/2026-11-16-on-duplicate-main-macos-arm64.json) | 125 | 14 | 8 | 0 | 0 | 0 | 1 / failed |
| [`dml/insert/on_duplicate_key_edge.sql`](../compatibility/results/2026-11-16-on-duplicate-edge-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`dml/insert/insert_duplicate.sql`](../compatibility/results/2026-11-16-on-duplicate-duplicate-macos-arm64.json) | 411 | 159 | 0 | 0 | 0 | 0 | 1 / failed |
| [`prepare/prepare.test`](../compatibility/results/2026-11-16-on-duplicate-prepare-macos-arm64.json) | 305 | 77 | 0 | 126 | 0 | 0 | 1 / failed |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-16-on-duplicate-prepare-transaction-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

五份分别记录，不加总；均无文件级超时、未报告、上游跳过或结果解析诊断。主文件 14 条失败为分区及级联 8、`ON UPDATE CURRENT_TIMESTAMP` 及 users 级联 5、独立 SLEEP(1) 1；其余 ODKU 语句通过。`insert_duplicate.sql` 的 159 条失败完整分类为动态 SQL 变量来源及 prepared 级联 115、分区 18、默认值 9、外键 8、users/ON UPDATE/SLEEP 7、EXPLAIN DML 1、TINYINT 150 范围诊断 1。`prepare.test` 第 383 行大插入产生 1 条 6000 ms 客户端异常，29 条失败为单写者仍活跃级联，另 125 条异常为无有效 tester 连接；文件仍失败，不以 0 基础设施诊断冒充通过。

三份 INSERT 文件相对 `cj-full-bool-final-r2-20261112-012` 历史证据分别由 30→125、16→66、170→411 成功，新增 **95、50、241**，旧成功丢失均为 **0**；每份 case/result 哈希与历史记录相同。该差分跨多个已交付能力块，不全归因于本块。事务 PREPARE 的 success/error 与第 57 块逐字一致。五份 final2 success/error 均与 lint 参数形状修正前的开发候选逐字一致，但最终验收只绑定上述 final2 二进制，不跨候选加总。

最终五个 Rust 目标 `on_duplicate_key` 5、`secondary_indexes` 9、`sql_prepare` 4、`insert_select` 8、`insert_function` 3，共 **29 通过、0 失败、0 忽略**；两个真实 Go 协议测试覆盖 COM_STMT_PREPARE、参数执行、affected rows、回滚和 prepare 错误。统一使用既有 `RUST_MIN_STACK=8388608`。开发期 `replace_dependencies` 保留既有文本除法断言差异，未重复该失败命令，也未纳入 29 项通过组。

make build、版本、允许四项既有诊断的扩大全目标 Clippy、Rust/Go fmt、make inventory 和 diff check 通过；inventory 为 **421 个代码文件、118699 物理行**，回放后 SHA256 不变。一次续跑 Clippy 因主机磁盘满 exit 101，保留 target 并在交换空间回收后续跑成功；这不是产品满盘恢复验证。完整 `RUST_MIN_STACK=8388608 rtk proxy make check` 在 inventory、18 项 Python 单测和 fmt 后以 exit 2 停在既有 `relation_catalog.rs:1056 unnecessary_map_or`、`sql.rs:1175 collapsible_if`、`string_functions.rs:113 items_after_test_module`，后续 workspace/Go 全量步骤未执行。**45** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-16-on-duplicate-final-audit-macos-arm64.json)。

`insert_on_duplicate_key_update_subscope_accepted=true`、`insert_set_subscope_accepted=true`、`candidate_row_values_expression_subscope_accepted=true`、`sequential_primary_and_unique_conflict_state_subscope_accepted=true`、`sql_and_binary_prepare_conflict_update_subscope_accepted=true`、`statement_atomicity_and_rollback_subscope_accepted=true`、`mo_affected_rows_subscope_accepted=true`；两份守护文件严格验收为 true，其余三份为 false，`selected_official_files_accepted=false`。`full_insert_conflict_syntax_support=false`、`full_secondary_index_maintenance_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_transaction_isolation_and_lock_support=false`、`full_persistent_recovery_verified=false`。分区、外键、完整 EXPLAIN、动态 SQL 变量来源、完整预编译协议、多写者事务锁和真实持久恢复保持缺口。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（RC 自动提交与服务内部写的统一有界等待，`17f032e1…`）：固定 MO `pkg/frontend/mysql_cmd_executor.go::executeStmtWithWorkspace` 为自动提交语句创建同类事务，`pkg/sql/colexec/lockop/lock_op.go::doLock/lockWithRetry` 在悲观写路径等待冲突锁，`pkg/lockservice/waiter_queue.go` 管理等待者，`pkg/frontend/variables.go` 定义 `lock_wait_timeout` 的范围与默认值。

Rust 以 `Engine::write_with_policy` 统一写策略：RC 自动提交 SQL、显式事务首次写升级和服务内部账号/权限目录写复用 ADR 0125 的有界等待；SI 复用拆分出的立即冲突入口。自动提交使用当前会话隔离、取消和 `lock_wait_timeout`，内部写使用服务默认隔离、默认超时及不可由客户端取消的标记，引擎停止仍参与等待退出。现有 `Engine::open` 默认保持 Snapshot，RC 服务继续由 `--transaction-isolation` 选择。实现差别与多写者演进边界见 [ADR 0126](adr/0126-autocommit-and-internal-writer-wait.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

最终同一 SHA256 `17f032e19137fb51fd6617f7907d76af905073e37161dd5a31c08ff719a771e6` 串行回放七份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 隔离配置 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---|---:|---:|---:|---:|---:|---:|---|
| [`pessimistic_transaction/autocommit_isolation.sql`](../compatibility/results/2026-11-16-autocommit-writer-wait-rc-autocommit-isolation-macos-arm64.json) | RC | 201 | 7 | 13 | 0 | 0 | 0 | 1 / failed |
| [`pessimistic_transaction/autocommit_isolation_1.sql`](../compatibility/results/2026-11-16-autocommit-writer-wait-rc-autocommit-isolation-1-macos-arm64.json) | RC | 230 | 11 | 0 | 0 | 0 | 0 | 1 / failed |
| [`pessimistic_transaction/flush.test`](../compatibility/results/2026-11-16-autocommit-writer-wait-rc-flush-macos-arm64.json) | RC | 35 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`pessimistic_transaction/ww_conflict.sql`](../compatibility/results/2026-11-16-autocommit-writer-wait-rc-ww-conflict-macos-arm64.json) | RC | 59 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`optimistic/autocommit.test`](../compatibility/results/2026-11-16-autocommit-writer-wait-si-autocommit-macos-arm64.json) | SI | 50 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`optimistic/flush.test`](../compatibility/results/2026-11-16-autocommit-writer-wait-si-flush-macos-arm64.json) | SI | 35 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-16-autocommit-writer-wait-si-prepare-transaction-macos-arm64.json) | SI | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

七份分别记录，不加总；均无文件级超时、未报告、上游跳过、结果解析诊断或基础设施错误。两份 RC 自动提交文件仍失败：首份第 115 行、第二份第 97/105/134 行的不同主键 INSERT 等待全局写许可后被 6000 ms 客户端取消，后续 SELECT 保留缺行及 `c/d[12,0,0]` 与 `[4,32,0]` 元数据差。四份第 56 块守护的 success/error 日志逐字一致。三份主文件相对 2026-11-12 历史证据分别新增成功 **29、27、2**，旧成功丢失均为 **0**；历史基线跨越此前多个能力块，该差分不全归因于本块。

新增两测覆盖 RC 自动提交等待、会话超时、SI 立即冲突，以及 RC/SI 服务默认隔离对内部账号写的作用。最终 `transaction_isolation`、`transaction_snapshots`、`autocommit` 三目标 **15 通过、0 失败、0 忽略**，统一使用既有 `RUST_MIN_STACK=8388608`。开发期 `account_directory` 为 4 通过、1 个旧 v1 格式断言失败（当前实际 v67）、1 个条件忽略，未修改旧断言，也不纳入上述通过组。

make build、版本、允许四项既有诊断的扩大全目标 Clippy、fmt、make inventory 和 diff check 通过；inventory 为 **419 个代码文件、117871 物理行**，回放后 SHA256 不变。完整 `make check` 在 inventory、18 项 Python 单测和 fmt 后以 exit 2 停在既有 `relation_catalog.rs:1056 unnecessary_map_or`、`sql.rs:1093 collapsible_if`、`string_functions.rs:113 items_after_test_module`，后续 workspace/Go 全量步骤未执行。**63** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-16-autocommit-writer-wait-final-audit-macos-arm64.json)。

`autocommit_writer_wait_subscope_accepted=true`、`internal_directory_writer_wait_subscope_accepted=true`、`snapshot_immediate_writer_conflict_preserved=true`，五份守护文件严格验收均为 true，两份 RC 自动提交文件为 false，`selected_official_files_accepted=false`。`multi_writer_support=false`、`full_read_committed_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_deadlock_detection_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。当前没有行/表/范围锁、锁 owner 图、持久事务 ID、多写者语句合并或分布式事务；真实断电、满盘及完整持久恢复未验证。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（读已提交语句快照与单写者等待，`b146818e…`）：固定 MO `pkg/vm/engine/disttae/types.go::IncrStatementID/handleRCSnapshot` 在每条语句前推进 RC 快照并读取最新已提交 Schema/数据，`pkg/sql/colexec/lockop/lock_op.go::performLock` 在锁等待后推进 RC 快照并重检变化，`pkg/txn/client/client.go` 默认 RC；`pkg/frontend/self_handle.go` 对 `SetTransaction` 只有 TODO，没有语义动作。

Rust 在 ADR 0124 的两态事务上增加显式 `READ-COMMITTED` 与 `REPEATABLE-READ` 会话状态。RC 每条命令替换尚未升级的 redb 快照，目录与行共享语句快照；首次持久写遇活跃写者时通过 `Mutex + Condvar` 等待，响应 1317 取消及会话 `lock_wait_timeout`，取得写事务后按最新 Schema/行重新绑定，不沿用旧写纪元报 20619。SI 保留稳定快照、立即 1205 和升级前写纪元变化 20619。`SET [GLOBAL|SESSION] TRANSACTION` 按 MO 只校验语法且不改变状态；真正生效的是服务 `--transaction-isolation` 配置或事务外 `SET SESSION transaction_isolation/tx_isolation`。自动提交和内部权限写仍走立即冲突路径，详见 [ADR 0125](adr/0125-read-committed-snapshot-and-writer-wait.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

最终同一 SHA256 `b146818e85d6713ceaa4360eb06323353bd15f254c4e7ff084704a267b994ad2` 串行回放五份未改官方原文件，均 `metadata_compared=true`：

| 官方原文件 | 隔离配置 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---|---:|---:|---:|---:|---:|---:|---|
| [`pessimistic_transaction/flush.test`](../compatibility/results/2026-11-16-transaction-isolation-pessimistic-flush-regression-macos-arm64.json) | RC | 35 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`pessimistic_transaction/ww_conflict.sql`](../compatibility/results/2026-11-16-transaction-isolation-ww-conflict-regression-macos-arm64.json) | RC | 59 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`set/set_transaction.sql`](../compatibility/results/2026-11-16-transaction-isolation-set-transaction-regression-macos-arm64.json) | RC | 4 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`optimistic/flush.test`](../compatibility/results/2026-11-16-transaction-isolation-optimistic-flush-regression-macos-arm64.json) | SI | 35 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-16-transaction-isolation-prepare-transaction-regression-macos-arm64.json) | SI | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

五份分别记录，不加总；均无超时、未报告、上游跳过、结果解析诊断或基础设施错误。悲观 FLUSH 已包含另一会话提交的 100，第 55 块的 `a[12,0,0]`/`a[4,32,0]` 元数据差也未再出现；`ww_conflict.sql` 的等待后最新列名、唯一键重检和提交结果均匹配。SI 两份 `success.txt` 与第 55 块逐字一致。五份 case/result 组合哈希与当前固定输入一致，tester 仍只有既有 `RSMetaData.java` 补丁。

新增 `transaction_isolation.rs` 五测覆盖 RC 行/目录逐语句刷新、SI 稳定快照、等待后最新 Schema、1205 超时、1317 取消及 SET TRANSACTION 空操作；最终八个 Rust 目标合计 **43 通过、0 失败、2 个既有条件忽略**，真实 Go/MySQL race 守护 **3 通过**，Go 配置/取消守护 **2 通过**，分组不相加，统一使用既有 `RUST_MIN_STACK=8388608`。

make build、版本、workspace check、18 项 Python 单测、允许四项既有诊断的扩大全目标 Clippy、Rust/Go fmt、inventory 和 diff check 通过；inventory 为 **419 个代码文件、117734 物理行**，最终重建及回放后 SHA256 均不变。完整 `make check` 在既有 `relation_catalog.rs:1056 unnecessary_map_or`、`sql.rs:1093 collapsible_if`、`string_functions.rs:113 items_after_test_module` 处 exit 2，后续 workspace/Go 全量步骤未执行，未记为通过。**45** 个证据产物及逐语句差分见[机器审计](../compatibility/results/2026-11-16-transaction-isolation-final-audit-macos-arm64.json)。

`read_committed_statement_refresh_subscope_accepted=true`、`read_committed_single_writer_wait_subscope_accepted=true`、`set_transaction_frontend_noop_subscope_accepted=true`，五份所选官方文件严格验收均为 true，`selected_official_files_accepted=true`。这只接受上述共同机制和文件范围；`multi_writer_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_deadlock_detection_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。当前没有行/表/范围锁、锁 owner 图、持久事务 ID、多写者语句合并或分布式事务；真实断电、满盘及完整持久恢复未验证。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（只读事务稳定快照与首次持久写升级，`3fa512a1…`）：固定 MO `pkg/txn/client/client.go::doCreateTxn/determineTxnSnapshot` 在事务创建时确定快照，`pkg/txn/client/operator.go` 提供 `SnapshotTS`，`pkg/sql/colexec/lockop/lock_op.go::performLock` 处理写入加锁与冲突，`pkg/common/moerr/error.go` 定义 `20619/HY000/w-w conflict`。原实现从 `BEGIN` 起持有唯一写许可，只读事务因此阻止其他会话写入。

Rust 复用 redb 4.5.0 的本地 COW 快照，将事务分为 `Snapshot { tx, write_epoch }` 与 `Write(Box<WriteTransaction>)`。`BEGIN` 先读进程内写纪元再建立快照，只读事务不占写许可，目录和行读取共享该快照。首次真实持久写才取得现有单写许可；活跃写者返回 1205，取得许可后发现纪元变化返回 20619，原快照仍可读取或回滚。`Permit::drop` 在释放写许可前推进纪元；PREPARE 和会话私有临时表写不升级主库事务。Snapshot 状态下每条命令另用最新提交快照检查 tenant/user/role，旧快照不能延续已删除账号的身份。写纪元只提供进程内冲突检测，完整事务身份、锁表、读水位和分布式提交协议保持后续工作，详见 [ADR 0124](adr/0124-read-snapshot-first-write-upgrade.md)。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

最终同一 SHA256 `3fa512a1ed671314b13aa1fda308cca04ba424c81d60f99609bc4ce49d824e96` 串行回放四份未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`optimistic/flush.test`](../compatibility/results/2026-11-16-transaction-snapshot-optimistic-flush-regression-macos-arm64.json) | 35 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`pessimistic_transaction/flush.test`](../compatibility/results/2026-11-16-transaction-snapshot-pessimistic-flush-regression-macos-arm64.json) | 34 | 1 | 0 | 0 | 0 | 0 | 1 / failed |
| [`prepare/prepare_transaction.sql`](../compatibility/results/2026-11-16-transaction-snapshot-prepare-transaction-regression-macos-arm64.json) | 101 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`set/set_transaction.sql`](../compatibility/results/2026-11-16-transaction-snapshot-set-transaction-regression-macos-arm64.json) | 0 | 4 | 0 | 0 | 0 | 0 | 1 / failed |

四份分别记录，不加总；均无未报告、上游跳过、文件级超时、结果解析诊断或基础设施错误。两份 FLUSH 相对第 50 块最终记录均只新增另一会话 `INSERT ... 100` 成功，既有成功丢失均为 **0**。optimistic 的 error.txt 已为空；pessimistic 第 **33** 行仍缺后来提交的 100，且列元数据期望 `a[12,0,0]`、实际 `a[4,32,0]`，该文件未通过。事务 PREPARE 严格完整通过仅覆盖所选文件。`set_transaction.sql` 第 **2–5** 行均因 `SET [GLOBAL|SESSION] TRANSACTION ISOLATION LEVEL ...` 及多选项语法未接受而失败。

新增 `transaction_snapshots.rs` 四测覆盖稳定快照、1205/20619 时序、冲突后读取与回滚、PREPARE/临时表边界和目录与行的一致快照；`account_drop.rs` 新增只读快照下 DROP ACCOUNT 后 1045 撤销守护。最终七个 Rust 目标合计 **38 通过、0 失败、2 个既有条件忽略**，真实 Go/MySQL race 守护 **3 通过**，分组不相加，统一使用既有 `RUST_MIN_STACK=8388608`。开发期 `tenant_namespaces` 另有两项未改断言差异：SHOW DATABASES 实际含 `mysql`，格式实际为 v67 而旧断言期望 v1；两项均在本块 BEGIN 路径前失败，未做 HEAD 基线复跑，也未纳入上述通过组。

候选 make build、`./bin/mors version`、允许四项既有诊断的扩大全目标 Clippy、fmt、make inventory 和 diff check 通过；inventory 为 **418 个代码文件、117196 物理行**，内核模块无环。完整 `make check` 曾在三处既有诊断及本块 `large_enum_variant` 处以 exit 2 停止；本块诊断已通过装箱修复并由扩大 Clippy 复验，既有 `relation_catalog.rs:1056 unnecessary_map_or`、`sql.rs:1093 collapsible_if`、`string_functions.rs:113 items_after_test_module` 保持未改。聚合命令未通过，后续 workspace test、全量 Go race/vet 等步骤未在其中执行。**36** 个证据产物及逐语句差分见[回归记录](mo-regression.md#2026-11-16-只读事务稳定快照与首次持久写升级)和[机器审计](../compatibility/results/2026-11-16-transaction-snapshot-final-audit-macos-arm64.json)。

`read_only_stable_snapshot_subscope_accepted=true`、`first_persistent_write_upgrade_subscope_accepted=true`、`write_epoch_ww_conflict_subscope_accepted=true`、`latest_identity_revocation_subscope_accepted=true` 仅接受上述有界子范围；optimistic FLUSH 与事务 PREPARE 文件严格验收为 true，另两份为 false，`selected_official_files_accepted=false`。`set_transaction_syntax_support=false`、`read_committed_statement_refresh_support=false`、`multi_writer_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。当前仍是单写者，完整 RC、锁等待、死锁处理和分布式事务保持缺口；真实断电、满盘及完整持久恢复未验证。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（有序多操作 ALTER 的统一 Schema／行键／索引／视图重塑，`23871f24…`）：固定 MO `pkg/sql/plan/build_alter_table.go::buildAlterTableCopy` 在一个 `CopyTableDef` 上顺序应用列与主键操作并生成最终复制映射；混合 COPY 操作由 `ResolveAlterTableAlgorithm` 选择 COPY。ADD/RENAME COLUMN 与 ADD PRIMARY 的独立绑定文件给出位置、索引引用及最终主键语义。

Rust 将 `ADD/DROP/RENAME COLUMN` 和 `ADD/DROP PRIMARY KEY` 绑定为一个有序 `Alter` 命令，在 `write.rs` 先构造最终内存 Schema、必要旧行与写集，再进行首次 redb 修改。ADD 保留默认值、COMMENT、自增槽位及 FIRST/AFTER 顺序；DROP 调整主键和索引数字位置；最终 PRIMARY 只按最终行集重建并校验 NULL/重复。纯 RENAME 不扫描行，纯 ADD/RENAME 不重建索引，DROP/PRIMARY 使用现有两阶段索引重塑。`views.rs` 以同一操作序列逐层更新通配视图，后段语义错误或视图冲突不会留下前序修改。Rust 未引入 MO 向量批次、分布式 COPY 执行器或第二套存储。

最终同一 SHA256 `23871f2455140cf1c3c34a915af2b4e24774c9edcebbdb307c8faa97766c9159` 串行回放四份未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`ddl/alter_table_AddDrop_column.sql`](../compatibility/results/2026-11-16-alter-multi-adddrop-column-regression-macos-arm64.json) | 312 | 154 | 6 | 0 | 0 | 0 | 1 / failed |
| [`ddl/alter_table_add_drop_primary_key.sql`](../compatibility/results/2026-11-16-alter-multi-add-drop-primary-key-regression-macos-arm64.json) | 239 | 26 | 0 | 0 | 0 | 0 | 1 / failed |
| [`ddl/alter_table_rename_column.sql`](../compatibility/results/2026-11-16-alter-multi-rename-column-regression-macos-arm64.json) | 184 | 85 | 0 | 0 | 0 | 0 | 1 / failed |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-16-alter-multi-index-metadata-regression-macos-arm64.json) | 89 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

四份分别记录，不加总；均无未报告、上游跳过、文件级超时或结果解析诊断。Add/Drop Column 新增成功 **4**、丢失成功 **0**，覆盖多列默认值 ADD、DROP+ADD 及对应 SELECT/SHOW CREATE；Primary 与 Rename 的成功日志逐字不变，Index 的成功及空错误日志逐字不变。Primary 第 292、294、296 行与 Rename 第 111 行仍有失败，仅实际诊断随统一入口变化。Add/Drop 首差仍为 NOT NULL 无字面量默认值，Primary 首差仍为 BINARY 长度转换，Rename 首差仍为重复列诊断文本。

最终守护分组记录、不相加：库 `write::tests::alter_` **4 通过、107 过滤**；`alter_multi_operation`、`alter_column_reshape`、`composite_primary_key`、`column_defaults`、`explicit_ddl`、`secondary_indexes`、`sequence_column_positions`、`temporary_tables`、`view_ddl_grants` 九目标 **44 通过、0 失败、4 个条件忽略**；COMMENT 过滤 **3 通过、1 个 v61 reader 条件忽略、2 过滤**；视图重启与撤权精确守护 **1 通过、1 过滤**。忽略项需要旧 reader 二进制。统一使用既有 `RUST_MIN_STACK=8388608`，默认测试线程栈问题未关闭。

候选 make build、`./bin/mors version`、允许四项既有诊断的扩大全目标 Clippy、fmt、make inventory 和 diff check 通过；版本为 ABI 14、feature bits 31，inventory 为 **417 个代码文件、116920 物理行**，内核模块无环。最终完整 `make check` 在 inventory、18 项 Python 单测和 fmt 后以 exit 2 停在既有 `relation_catalog.rs:1056 unnecessary_map_or`、`sql.rs:1093 collapsible_if`、`string_functions.rs:113 items_after_test_module`；后续 workspace test、make build、Go race/vet 和版本步骤未在该聚合命令内执行，未记为通过。release build 与版本检查已单独完成。既有 relation binding 排序、replace dependencies 文本除法、string assignments 默认值三项断言差异保留，未把过滤后的最终守护宣称为完整目标通过。**36** 个证据产物及前后日志差分见[回归记录](mo-regression.md#2026-11-16-有序多操作-alter-的统一-schema行键索引视图重塑)和[机器审计](../compatibility/results/2026-11-16-alter-multi-final-audit-macos-arm64.json)。

`ordered_multi_operation_alter_subscope_accepted=true`、`final_schema_row_key_and_secondary_index_reshape_subscope_accepted=true`、`ordered_wildcard_view_reshape_subscope_accepted=true`、`late_validation_explicit_transaction_atomicity_subscope_accepted=true` 仅接受上述有界子范围；`index_metadata_official_file_strict_accepted=true`，三份 ALTER 文件严格验收均为 false，`selected_official_files_accepted=false`。`multi_operation_alter_support=false`、`modify_change_and_multi_operation_index_support=false`、`large_statement_alter_support=false`、`full_alter_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。MODIFY/CHANGE、RENAME TABLE、多操作索引、外键、分区、自增类型转换、大语句、事务隔离与锁、协议和真实持久恢复保持缺口。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（系统关系统一 Schema、公开目录投影与 SHOW COLUMNS，`e5a7a499…`）：固定 MO `pkg/util/sysview/{predefined.go,sysview.go}`、`pkg/frontend/{predefined.go,authenticate.go,system_initialize.go}` 及 `pkg/catalog/{types.go,tuplesGen.go}` 的系统关系 DDL、目录名称、视图属性与约束已改编到 `system_relations.rs`。注册表现有 41 个 `mo_catalog` 目录名、24 个 `information_schema` 关系及 6 个 mysql 表；24 个信息模式关系包含 5 个动态投影和 19 个静态 Schema，另有 `mo_data_key/mo_foreign_keys/mo_stages/mo_table_partitions` 四个静态 mo_catalog Schema。41 项目录清单不表示 41 个行源均已实现。

静态 DDL 由 sqlparser MySqlDialect 解析并复用现有 Schema binder，字段、主键、二级索引、默认值及显示类型进入共同元数据路径。`engine/relation_catalog.rs` 与 `engine/system_catalog` 继续从调用者事务 View 生成真实用户、角色、数据库、关系、列和索引行；`RowSource::Empty` 表示真实空目录，`RowSource::Unsupported` 对缺本地运行时来源的执行返回 1235。`SELECT *`、TABLES/COLUMNS/STATISTICS、SHOW TABLES/COLUMNS/INDEX 使用同一 Schema owner；mysql 保留 DDL 显示列名大小写，系统视图可进入既有 JOIN，PREPARE 只绑定 Schema 而不执行 Unsupported 行源。普通租户保留原 mo_catalog 可见范围，逐来源授权和 SHOW INDEX 拒绝保持不变。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

最终同一 SHA256 `e5a7a499a5e5824aeb5fc72fc0e3f9c945ede045a56f3965d7606ab4bae7f9fd` 串行回放四份未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | runner / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`metadata/information_schema.sql`](../compatibility/results/2026-11-16-system-relations-information-schema-regression-macos-arm64.json) | 2 | 0 | 0 | 0 | 0 | 1 | 1 / blocked（tester 0，SQL 全匹配） |
| [`database/system_table.sql`](../compatibility/results/2026-11-16-system-relations-system-table-regression-macos-arm64.json) | 40 | 0 | 1 | 0 | 0 | 0 | 0 / passed（含官方忽略） |
| [`zz_accesscontrol/inner_object.sql`](../compatibility/results/2026-11-16-system-relations-inner-object-regression-macos-arm64.json) | 136 | 28 | 16 | 0 | 0 | 0 | 1 / failed |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-16-system-relations-index-metadata-regression-macos-arm64.json) | 89 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

四份分别记录，不加总；均无未报告、上游跳过、文件级超时或结果解析诊断。相对各自上一候选，information schema、system table、inner object、index metadata 分别新增成功 **2、28、5、0**，均丢失成功 **0**；index metadata 的 success/error 哈希与第 51 块完全一致。information schema 的外键空目录 JOIN 和 41 项 mo_catalog TABLES 清单均已匹配，tester 结束时仍以文件名派生临时库并无条件 `DROP DATABASE IF EXISTS information_schema`，内置库保护产生唯一清理诊断，未修改 tester 或权限规避。inner object 首个差异仍是第 **8** 行完整 `mo_user.owner` 缺口，整份不验收。

最终受影响守护分组记录、不相加：库 `system_relations` **1 通过、110 过滤**；`system_relations`、`relation_catalog`、`catalog_queries`、`show_catalog_filter`、`show_index`、`joins`、`sql_prepare`、`system_roles` 八目标 **36 通过、0 失败、2 个既有条件忽略**。忽略项分别需要 `MORS_V66_BINARY` 的 v66 reader 和 `MORS_OLD_BINARY` 的 v11 reader。统一使用既有 `RUST_MIN_STACK=8388608`，默认测试线程栈问题未关闭。

候选 make build、`./bin/mors version`、扩大全目标 Clippy、fmt、make inventory 和 diff check 通过；版本为 ABI 14、feature bits 31，inventory 为 **416 个代码文件、116840 物理行**，内核模块无环。完整门禁发现的本块 `relation_catalog.rs:416 collapsible_if` 已合并；重建后二进制 SHA256 不变，四份 final2 回放 success/error 日志与此前逐字一致，最终守护复跑仍为上述结果。最终完整 `make check` 在 inventory、18 项 Python 单测和 fmt 后，仅以 exit 2 停在既有 `relation_catalog.rs:1056 unnecessary_map_or`、`sql.rs:1089 collapsible_if`、`string_functions.rs:113 items_after_test_module`；后续 workspace test、make build、Go race/vet 和版本步骤未在该聚合命令内执行，未记为通过。release build 与版本检查已在回放前单独完成。**36** 个 final2 证据产物及前后日志差分见[回归记录](mo-regression.md#2026-11-16-系统关系统一-schema公开目录投影与-show-columns)和[机器审计](../compatibility/results/2026-11-16-system-relations-final-audit-macos-arm64.json)。

`system_relation_schema_registry_subscope_accepted=true`、`system_relation_public_projection_and_show_columns_subscope_accepted=true`、`mysql_static_system_table_schema_subscope_accepted=true`、`mo_catalog_41_name_inventory_subscope_accepted=true`、`foreign_key_empty_catalog_schema_and_join_subscope_accepted=true` 仅接受上述子范围；`index_metadata_official_file_strict_accepted=true`，system table 仅含官方忽略通过，information schema 与 inner object 严格验收为 false，`selected_official_files_accepted=false`。`full_information_schema_support=false`、`full_mo_catalog_support=false`、`full_mysql_system_catalog_support=false`、`foreign_key_constraints_and_row_projection_support=false`、`runtime_processlist_and_missing_row_sources_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。外键约束及真实行、mysql 动态行、运行时 processlist、完整系统目录、协议和真实持久恢复保持缺口。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（标量数学共同重载与精确 DECIMAL 取整，`406e06eb…`）：固定 MO `pkg/sql/plan/function/{func_binary.go,func_builtin.go,func_unary.go,function.go,list_builtIn.go,base_binder.go}` 的重载、常量刻度和诊断，`pkg/vectorize/momath/math.go` 及 `pkg/container/types/decimal.go` 的数值算法已改编到 `scalar_math.rs`、`decimal.rs` 和现有 `bind.rs`/`expr.rs` owner。函数族覆盖三角/反三角、COT、ATAN2、SINH/EXP、对数、DEGREES/RADIANS/PI/SIGN/POWER、SQRT 及 ROUND/CEIL/CEILING/FLOOR/TRUNCATE。定义域错误返回 NULL，EXP/SINH 溢出报错，LOG 双参数使用 `ln(x)/ln(base)`，动态或 NULL 刻度保持 `not const` 拒绝。

`sql.rs` 将 CEIL/FLOOR 调用归一为普通 Function AST，使负数、NULL、参数和列刻度都进入同一绑定检查。`decimal.rs` 以 BigDecimal 执行 half-up、ceiling、floor 和向零截断，保留输入 scale、直接 INT64 字面量的结果 scale 缩减及 64/128/256 位范围检查。CEIL/FLOOR 文本采用 Go `strconv.ParseFloat` 的十六进制浮点、数字分隔符和空白规则，十六进制归一同时复用 `numeric_cast.rs`；标量 SQRT 与向量 SQRT 分离，新增标量数学持久视图仍由旧 reader 防护拒绝。UINT→FLOAT/FLOAT32 写入补齐现有受检 CAST。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

最终同一 SHA256 `406e06ebc1c677af7af2081cc1942136d7806b3c7009e4495079578b2b5f6fcd` 串行回放 21 份未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`function/func_math_abs.test`](../compatibility/results/2026-11-16-scalar-math-abs-regression-macos-arm64.json) | 40 | 0 | 2 | 0 | 0 | 0 / passed（含官方忽略） |
| [`function/func_math_asin.test`](../compatibility/results/2026-11-16-scalar-math-asin-regression-macos-arm64.json) | 20 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_atan2.test`](../compatibility/results/2026-11-16-scalar-math-atan2-regression-macos-arm64.json) | 22 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_ceil.test`](../compatibility/results/2026-11-16-scalar-math-ceil-regression-macos-arm64.json) | 86 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_degrees.test`](../compatibility/results/2026-11-16-scalar-math-degrees-regression-macos-arm64.json) | 23 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_exp.test`](../compatibility/results/2026-11-16-scalar-math-exp-regression-macos-arm64.json) | 39 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_floor.test`](../compatibility/results/2026-11-16-scalar-math-floor-regression-macos-arm64.json) | 81 | 14 | 0 | 0 | 0 | 1 / failed |
| [`function/func_math_ln.test`](../compatibility/results/2026-11-16-scalar-math-ln-regression-macos-arm64.json) | 38 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_log.test`](../compatibility/results/2026-11-16-scalar-math-log-regression-macos-arm64.json) | 47 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_log10.test`](../compatibility/results/2026-11-16-scalar-math-log10-regression-macos-arm64.json) | 38 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_log2.test`](../compatibility/results/2026-11-16-scalar-math-log2-regression-macos-arm64.json) | 38 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_pi.test`](../compatibility/results/2026-11-16-scalar-math-pi-regression-macos-arm64.json) | 33 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_power.test`](../compatibility/results/2026-11-16-scalar-math-power-regression-macos-arm64.json) | 51 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_radians.test`](../compatibility/results/2026-11-16-scalar-math-radians-regression-macos-arm64.json) | 25 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_round.test`](../compatibility/results/2026-11-16-scalar-math-round-regression-macos-arm64.json) | 101 | 0 | 64 | 0 | 0 | 0 / passed（含官方忽略） |
| [`function/func_math_sign.test`](../compatibility/results/2026-11-16-scalar-math-sign-regression-macos-arm64.json) | 27 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_sinh.test`](../compatibility/results/2026-11-16-scalar-math-sinh-regression-macos-arm64.json) | 54 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_trig.test`](../compatibility/results/2026-11-16-scalar-math-trig-regression-macos-arm64.json) | 129 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_math_truncate.test`](../compatibility/results/2026-11-16-scalar-math-truncate-regression-macos-arm64.json) | 30 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`dtype/decimal.test`](../compatibility/results/2026-11-16-scalar-math-decimal-regression-macos-arm64.json) | 518 | 64 | 8 | 0 | 0 | 1 / failed |
| [`dtype/decimal_256.test`](../compatibility/results/2026-11-16-scalar-math-decimal-256-regression-macos-arm64.json) | 10 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

21 份分别记录，不加总；均无未报告、上游跳过、文件级超时、结果解析诊断或基础设施诊断。17 份严格完整通过，ABS/ROUND 含官方忽略通过，FLOOR 和 DECIMAL 失败。相对本块首轮候选，CEIL、LOG、SINH、TRIG 和 DECIMAL 共新增成功 **13** 条、丢失成功 **0** 条，其余 16 份 success/error 日志不变。FLOOR 首个差异第 **96** 行是空来源 INSERT 的缺列默认值诊断，随后 12 条同类，另有 1 条 DECIMAL→DATE 转换；DECIMAL 首个差异第 **7** 行是普通裸 DECIMAL 字面量仍走 DOUBLE，其他缺口见[回归记录](mo-regression.md#2026-11-16-标量数学共同重载与精确-decimal-取整)和[机器审计](../compatibility/results/2026-11-16-scalar-math-final-audit-macos-arm64.json)。

最终受影响守护分组记录、不相加：库 `scalar_math` **1 通过**、库 `decimal::` **3 通过**；12 个集成目标 **56 通过、0 失败、3 个旧 reader 条件忽略**。旧 `vector_unary` 对 `sqrt(-1)`/`sqrt(NULL)` 的报错断言已按固定 MO 的 NULL 语义修正，复验通过。统一使用既有 `RUST_MIN_STACK=8388608`，默认测试线程栈问题未关闭。make build、版本、扩大全目标 Clippy（仅允许既有四类告警）、fmt、inventory 和 diff check 通过，inventory 为 **414 个代码文件、115493 物理行**，内核模块无环。回放后二进制哈希不变，**189** 个证据产物全部复核。

首次完整 `make check` 发现本块 `scalar_math.rs:536 manual_is_multiple_of`，修复后重建并重新串行回放全部 21 份；两轮 success/error 日志逐字一致。最终完整 `make check` 在 inventory、18 项 Python 单测和 fmt 后，仅以 exit 2 停在既有 `relation_catalog.rs:867 unnecessary_map_or`、`sql.rs:1089 collapsible_if`、`string_functions.rs:113 items_after_test_module`；后续 workspace test、make build、Go race/vet 和版本步骤未执行，未记为通过。

`scalar_math_common_overload_subscope_accepted=true`、`scalar_math_domain_and_overflow_subscope_accepted=true`、`constant_math_scale_validation_subscope_accepted=true`、`decimal_scaled_exact_rounding_subscope_accepted=true`、`scalar_math_text_parse_float_subscope_accepted=true` 仅接受上述子范围；17 份对应文件的严格验收为 true，ABS/ROUND 仅含官方忽略通过，FLOOR/DECIMAL 严格验收为 false，`selected_official_files_accepted=false`、`full_expression_evaluation_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。普通裸 DECIMAL、完整 CAST/聚合、SQL mode、无符号 DIV、完整子查询、协议和真实持久恢复保持缺口。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

Confirmed（FULLTEXT default/ngram 与当前事务行集 MATCH，`6ddc7bb0…`）：固定 MO `pkg/fulltext/`、`pkg/monlp/tokenizer/simple.go` 和 FULLTEXT DDL/绑定算法已改编到 `fulltext.rs`。default/ngram 共用 MO SimpleTokenizer 的小写 Latin token、23 字节上限、非 Latin 三 rune 重叠及短后缀和 UTF-8 byte position；多列以换行连接，任一匹配列 NULL 跳过整行，空 token 文档不计入 Nrow/AvgDocLen。自然语言短语、少于 3 rune 的 prefix 查询、布尔 `+ - < > ~`、尾部 `*`、短语和括号组共享同一 docvec/aggcnt 与 Score 状态。

TF-IDF 使用 `log10(Nrow/nmatch)` 和 `weight*tf*idf²`；BM25 使用固定 K1/B、非空文档平均长度及 MO 的 float64/float32 转换边界。过滤以“存在评分状态”匹配，零分仍保留；直接投影未匹配行不输出，非聚合查询无显式 ORDER BY 时按过滤及去重投影分数降序。语句缓存绑定当前 View/relation/Schema，显式写事务先物化外层行集以避免 redb 重复打开 `rows_v1`，DML、ROLLBACK 和重开后按当前可见行重算。

FULLTEXT 与普通二级索引 entry/backfill/DML 生命周期隔离；DDL 要求真实 primary key、无序唯一列组合及 char/varchar/text，支持 default/ngram parser、SHOW INDEX/SHOW CREATE 和既有目录/statistics 投影。复用 `unicode-case-mapping`、`unicode-general-category`，无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

最终同一 SHA256 `6ddc7bb01234a2517b32dd8e2902de1ef345c04acfb6cf0c659f526eb5f311b7` 串行回放六份未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | 基础设施诊断 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---:|---|
| [`fulltext/fulltext.sql`](../compatibility/results/2026-11-16-fulltext-main-regression-macos-arm64.json) | 159 | 51 | 0 | 1 | 0 | 0 | 1 / failed |
| [`fulltext/fulltext1.sql`](../compatibility/results/2026-11-16-fulltext-one-regression-macos-arm64.json) | 47 | 18 | 0 | 0 | 0 | 0 | 1 / failed |
| [`fulltext/fulltext2.sql`](../compatibility/results/2026-11-16-fulltext-two-regression-macos-arm64.json) | 172 | 49 | 3 | 0 | 0 | 0 | 1 / failed |
| [`fulltext/fulltext_bm25.sql`](../compatibility/results/2026-11-16-fulltext-bm25-regression-macos-arm64.json) | 121 | 73 | 0 | 1 | 0 | 1 | 1 / failed |
| [`pessimistic_transaction/fulltext.sql`](../compatibility/results/2026-11-16-fulltext-pessimistic-regression-macos-arm64.json) | 7 | 2 | 0 | 0 | 0 | 0 | 1 / failed |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-16-fulltext-index-metadata-regression-macos-arm64.json) | 89 | 0 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

六份不加总，均无未报告、上游跳过、文件级超时或结果解析诊断。index metadata 相对第 41 块同输入基线新增 FULLTEXT 建表、statistics 和 DROP 三条成功，丢失成功 0，最终 error.txt 为空。主文件和 BM25 的 3,840,001 行插入各有 1 条 6000 ms 客户端异常；BM25 的仍活动写者导致后续 20 条写拒绝及 1 条清理基础设施诊断。其余失败分类见[回归记录](mo-regression.md#2026-11-16-fulltext-defaultngram-分词match-评分与事务行集)和[机器审计](../compatibility/results/2026-11-16-fulltext-final-audit-macos-arm64.json)。

最终库窄测 **2/2**、集成与相邻守护 **37 通过/0 失败/1 个 v66 reader 条件忽略**，两组不相加；覆盖精确评分、事务 DML/ROLLBACK/重开、零分匹配、目录校验及普通索引共存。make build、版本、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 **414 个代码文件、114806 物理行**，内核模块无环。`make check` 最终仅在既有 `relation_catalog.rs:867 unnecessary_map_or`、`sql.rs:1060 collapsible_if`、`string_functions.rs:113 items_after_test_module` 处以 exit 2 停止，后续 workspace/Go 全量步骤未执行。

`fulltext_default_ngram_tokenization_subscope_accepted=true`、`fulltext_natural_boolean_projection_filter_aggregate_subscope_accepted=true`、`fulltext_tfidf_bm25_relevancy_subscope_accepted=true`、`fulltext_transaction_visible_row_evaluation_subscope_accepted=true`、`fulltext_catalog_and_secondary_index_isolation_subscope_accepted=true` 仅接受上述子范围；`index_metadata_official_file_strict_accepted=true`，其余五份严格验收均为 false，`selected_official_files_accepted=false`。`full_fulltext_support=false`、`fulltext_json_parser_support=false`、`fulltext_persistent_posting_index_support=false`、`fulltext_join_derived_view_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。语句首次 MATCH 会扫描并分词当前行集，大表性能与资源未验收；真实断电、满盘及跨格式恢复未测。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（单机 mo_ctl 持久化控制屏障，`21abb907…`）：固定 MO `cmd_flush.go::handleFlush`、`cmd_checkpoint.go`、`cmd_gckp.go` 与 TN `HandleFlushTable/HandleForceCheckpoint/HandleForceGlobalCheckpoint` 的目标、参数和控制语义已改编到现有 `sync_commit.rs` owner。FLUSH 支持十进制表 ID、`db.table` 和 `db.table.account`，在调用者当前事务 View 解析关系；随后与 CHECKPOINT/GLOBALCHECKPOINT 一样创建、验证并关闭 fresh committed redb read snapshot。所有写事务本已使用 `Durability::Immediate`，该屏障不隐式提交/回滚、不泄露未提交数据，也不伪造本地不存在的 TN/S3 flush 或 checkpoint manifest。

三者支持 MO 形状 pretty JSON、自动列名及 PREPARE metadata/空 rows；CHECKPOINT 参数保留 Go duration 语法和非法/溢出拒绝，本地没有异步等待。SYNCCOMMIT 保持原行为，参数化 mo_ctl、snapshot、DiskCleaner 和其他命令仍拒绝。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

最终同一 SHA256 `21abb9075c5f283286385b289e52aab9d9a25803c5ada6217399b0ba5fc4be64` 串行回放六份未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`optimistic/flush.test`](../compatibility/results/2026-11-16-control-barrier-optimistic-flush-regression-macos-arm64.json) | 34 | 1 | 0 | 0 | 0 | 1 / failed |
| [`pessimistic_transaction/flush.test`](../compatibility/results/2026-11-16-control-barrier-pessimistic-flush-regression-macos-arm64.json) | 33 | 2 | 0 | 0 | 0 | 1 / failed |
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-16-control-barrier-subquery-in-regression-macos-arm64.json) | 714 | 0 | 21 | 0 | 0 | 0 / passed（含官方忽略通过） |
| [`dml/checkpoint/checkpoint.test`](../compatibility/results/2026-11-16-control-barrier-checkpoint-regression-macos-arm64.json) | 26 | 6 | 2 | 0 | 0 | 1 / failed |
| [`dml/replace/replace.test`](../compatibility/results/2026-11-16-control-barrier-replace-regression-macos-arm64.json) | 104 | 80 | 0 | 0 | 0 | 1 / failed |
| [`array/array.sql`](../compatibility/results/2026-11-16-control-barrier-array-regression-macos-arm64.json) | 182 | 18 | 0 | 0 | 0 | 1 / failed |

六份不加总，均 0 基础设施及解析诊断。IN 文件仅新增第 1186 行 FLUSH 成功，旧成功全部保留；21 条官方忽略使其不属于严格完整通过。专用 FLUSH 文件的剩余失败来自既有单 writer 并发 INSERT 及悲观结果级联；CHECKPOINT 仍有 snapshot/DiskCleaner 缺口；REPLACE 与数组的既有类型、向量和其他能力失败保持。完整分类见[回归记录](mo-regression.md#2026-11-16-单机-mo_ctl-flush--checkpoint--globalcheckpoint-持久化控制屏障)和[机器审计](../compatibility/results/2026-11-16-control-barrier-final-audit-macos-arm64.json)。

最终库窄测 **2/2**、控制集成测试 **2 通过/1 个专用子进程 helper 忽略**，覆盖跨账号目标、事务边界、PREPARE 和 SIGKILL 后重开；真实 Go wire 守护 **1/1**。make build、版本、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 **412 个代码文件、112899 物理行**。`make check` 已运行并在未改代码的既有 `relation_catalog.rs:867 unnecessary_map_or`、`sql.rs:1033 collapsible_if`、`string_functions.rs:113 items_after_test_module` 处以 exit 2 停止，后续 workspace/Go 全量步骤未执行，不能记为通过。

`mo_ctl_flush_committed_barrier_subscope_accepted=true`、`mo_ctl_checkpoint_committed_barrier_subscope_accepted=true`、`mo_ctl_globalcheckpoint_committed_barrier_subscope_accepted=true`、`mo_ctl_relation_id_and_account_target_subscope_accepted=true`、`mo_ctl_prepare_metadata_subscope_accepted=true` 仅接受上述子范围；`selected_official_files_accepted=false`、`full_mo_ctl_support=false`、`full_mo_ctl_flush_support=false`、`full_checkpoint_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。进程强杀恢复已测，真实断电、满盘及跨格式恢复未测。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（TIMESTAMPADD / DATE_ADD / DATE_SUB / TIMESTAMPDIFF 共同时间间隔，`886a8e5c…`）：固定 MO `pkg/container/types/interval.go` 的 19 种单位、`parseInts/NormalizeInterval` 和微秒换算，`types/datetime.go` 的日历加减、月末 clamp、时间减法及 `TimestampDiff`，以及 `func_binary.go` / `list_builtIn.go` 的函数重载已改编到现有 Rust 表达式 owner。

`temporal_interval.rs` 以同一单位与间隔实现支持 TIMESTAMPADD、TIMESTAMPDIFF、DATE_ADD/DATE_SUB、ADDDATE/SUBDATE 和隐式 `± INTERVAL`。文本 amount 按单位提取数字段、处理符号及复合宽度；未加引号的简单时间单位浮点字面量按 MO 规则舍入到微秒。月/年先定位目标年月再 clamp 日；差值以 `second-first` 计算，微秒至周向零截断，月只比较年月和日，季度/年继续整除。DATEDIFF、TIMEDIFF、同类型 DATE/DATETIME 减法、NOW/CURRENT_TIMESTAMP 的 0–6 scale 与每语句时钟、TIMESTAMP→DATETIME CAST 复用相邻时间 owner。TIMESTAMP 在 session zone 做日历运算后回存 UTC canonical 值；DATE 遇时间单位提升 DATETIME，复合微秒文本强制 scale 6。

Rust 使用锁定 sqlparser 0.53 AST、行式 Cell/Kind、chrono 和有界 i128；`sql.rs::parse_mo_interval` 仅为 MO 复合 qualifier 增加前缀适配，未移植 MO 计划树、向量批次或固定位域时间存储。表达式形反引号列名按固定 MO `QUOTE_ID` 文法接入现有 DDL/ALTER，数据库及表目录名白名单保持。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67。

最终同一 SHA256 `886a8e5cd3461b80108ccb58b66c28204ac095a0e8efaa09cd4e702cb6f529b0`（mtime `2026-11-15 23:48:55 +0800`，size 27539970）串行回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`function/func_datetime_date_add.test`](../compatibility/results/2026-11-15-temporal-interval-date-add-regression-macos-arm64.json) | 179 | 0 | 3 | 0 | 0 | 0 / passed（含官方忽略通过） |
| [`function/func_datetime_timestampadd.test`](../compatibility/results/2026-11-15-temporal-interval-timestampadd-regression-macos-arm64.json) | 56 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_datetime_timestampadd_comprehensive.test`](../compatibility/results/2026-11-15-temporal-interval-timestampadd-comprehensive-regression-macos-arm64.json) | 40 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_datetime_timestampadd_edge_cases.test`](../compatibility/results/2026-11-15-temporal-interval-timestampadd-edge-regression-macos-arm64.json) | 177 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_datetime_timestampdiff.test`](../compatibility/results/2026-11-15-temporal-interval-timestampdiff-regression-macos-arm64.json) | 194 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_datetime_timestampdiff_comprehensive.test`](../compatibility/results/2026-11-15-temporal-interval-timestampdiff-comprehensive-regression-macos-arm64.json) | 24 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_datetime_timestampdiff_edge_cases.test`](../compatibility/results/2026-11-15-temporal-interval-timestampdiff-edge-regression-macos-arm64.json) | 117 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_datetime_timestampadd_timestampdiff_integration.test`](../compatibility/results/2026-11-15-temporal-interval-integration-regression-macos-arm64.json) | 66 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`dtype/timestamp_precision_comprehensive.sql`](../compatibility/results/2026-11-15-temporal-interval-timestamp-precision-regression-macos-arm64.json) | 61 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |

九份分别记录，不加总，均无未报告、上游跳过、超时、异常、未执行、解析或基础设施诊断。相对本块开发候选，DATE_ADD 新增成功 10、TIMESTAMPADD edge 新增 1、integration 新增 1、timestamp precision 新增 2，其余五份成功日志逐字一致；所有旧成功均按序保留。该比较只用于修正开发回归，不冒充同 HEAD 交付基线。timestamp precision 已由第 48 块的 **50 成功/11 失败**推进到本块 **61/0** 严格完整通过。完整证据见[回归记录](mo-regression.md#2026-11-15-timestampadd--date_add--date_sub--timestampdiff-共同时间间隔)和[机器审计](../compatibility/results/2026-11-15-temporal-interval-final-audit-macos-arm64.json)。

最终库窄测 **3 通过、102 项过滤**，共同机制 SQL **2 通过、20 项过滤**，日期守护 **2 通过、20 项过滤**；另 `hyphen_identifiers`、`unicode_identifiers`、`aggregate`、`temporal_components`、`datetime_columns`、`timestamp_columns`、`sql_prepare` 七目标 **32 通过、0 失败、4 个既有条件忽略**，各组不相加，使用既有 8 MiB 测试栈。候选 make build、版本检查、定向 Clippy、fmt、inventory 和 diff check 通过；inventory 为 **411 个代码文件、112264 物理行**，内核模块无环。回放后二进制哈希不变，81 个证据产物哈希全部复核一致。

最终 `RUST_MIN_STACK=8388608 make check` 已运行并以 exit 2 停止：脚本单测和 fmt 通过，全工作区全目标 Clippy 命中既有 `relation_catalog.rs:867 unnecessary_map_or`、`sql.rs:1033 collapsible_if`、`string_functions.rs:113 items_after_test_module`。relation_catalog 与 string_functions 文件本块未改，SQL 的同一语句在 base HEAD 第 984 行已存在；为保持已验收候选未做无关修正。其后的 workspace 测试、构建、Go race/vet 和版本步骤未执行，不能记为 make check 通过。

`temporal_interval_common_unit_normalization_subscope_accepted=true`、`timestampadd_date_add_date_sub_common_interval_subscope_accepted=true`、`timestampdiff_calendar_microsecond_difference_subscope_accepted=true`、`datediff_timediff_integration_subscope_accepted=true`、`current_timestamp_statement_clock_subscope_accepted=true`、`timestamp_to_datetime_session_zone_cast_subscope_accepted=true` 仅接受上述子范围；八份无忽略文件严格验收为 true，DATE_ADD 仅含官方忽略通过，`selected_official_files_accepted=true`。`full_temporal_interval_support=false`、`full_now_and_implicit_temporal_conversion_support=false`、`full_expression_evaluation_support=false`、`full_subquery_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。

最终完整 `string_functions` 和既有 REPEAT 断言未复跑，默认测试线程栈问题未关闭。未跑 1009、历史长清单或其他未列官方 SQL 子块；完整隐式时间转换、表达式、子查询、协议及持久恢复未验收。未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（DATE_FORMAT / FROM_UNIXTIME 共同格式化与 epoch 精确转换，`4a4e292c…`）：固定 MO `func_binary.go::datetimeFormat/makeDateFormat/FromUnixTime*Format`、`types/date.go::weekMode/calcWeek` 与 `types/datetime.go::DatetimeFromUnixWithNsec` 的格式 token、week mode 0–3、周年及纳秒到微秒规则已改编到现有 Rust 时间求值 owner。

`temporal_conversion.rs` 以同一 `format_datetime` 支持 DATE_FORMAT 和双参数 FROM_UNIXTIME，覆盖 `%U/%u/%V/%v/%X/%x` 的 year 0 与跨年边界。格式参数接受字面量、PREPARE 参数及当前 volatile denylist 下无列的确定性常量表达式，列格式报 20203；常量表达式继续由现有求值器执行。`decimal.rs` 将 epoch 整数和小数独立向零截断，小数保留至纳秒后舍入微秒，`.9999995` 可进位到下一秒；最大秒带正小数、负值、超范围和超大 DECIMAL 返回 NULL。DATETIME 输入的 UNIX_TIMESTAMP 复用 session zone 完成反向 epoch 转换。Rust 使用锁定 sqlparser 0.53 AST、行式 Cell/Kind、chrono 与 BigDecimal，未移植 MO 计划树、向量包装或独立常量折叠计划。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67。

最终同一 SHA256 `4a4e292cdd2fcca6f64e50e8291bab35cb975c0eb55e1ec1e4ac3a6c6ab086dd`（mtime `2026-11-15 22:19:18 +0800`，size 27487026）串行回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`function/func_date_format.test`](../compatibility/results/2026-11-15-temporal-format-date-format-regression-macos-arm64.json) | 26 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_date_format_1.sql`](../compatibility/results/2026-11-15-temporal-format-date-format-1-regression-macos-arm64.json) | 76 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`function/func_datetime_unixtime.test`](../compatibility/results/2026-11-15-temporal-format-unixtime-regression-macos-arm64.json) | 57 | 1 | 0 | 0 | 0 | 1 / failed |
| [`function/func_if.test`](../compatibility/results/2026-11-15-temporal-format-if-regression-macos-arm64.json) | 88 | 11 | 10 | 0 | 0 | 1 / failed |
| [`dtype/timestamp_precision_comprehensive.sql`](../compatibility/results/2026-11-15-temporal-format-timestamp-precision-regression-macos-arm64.json) | 50 | 11 | 0 | 0 | 0 | 1 / failed |

五份分别记录，不加总，均无异常、未执行、解析或基础设施诊断。IF 相对第 46 块新增成功 **2**、丢失成功 **0**、新增失败 **0**，解除第 **118、119** 行 FROM_UNIXTIME 格式化，共有失败块逐字不变。其他四份没有同 HEAD 基线，只报告最终计数。UNIXTIME 第 **67** 行仍有旧元数据差；其中 `2147483648.1234567` 的官方 result 为 `.123456`，固定 MO 探针与 Rust 均为 `.123457`，相邻 `1447430881.1234567` 官方也为 `.123457`，因此保留源码算法并记录差异，不按行或值特判。完整证据见[回归记录](mo-regression.md#2026-11-15-date_format--from_unixtime-共同格式化与-epoch-精确转换)和[机器审计](../compatibility/results/2026-11-15-temporal-format-final-audit-macos-arm64.json)。

两项日期窄测 **2 通过、0 失败、18 项过滤**；另五个相关目标 **17 通过、0 失败、2 个既有条件忽略**，两组不相加，使用既有 8 MiB 测试栈。make build、版本检查、定向 Clippy、fmt、inventory 和 diff check 通过；inventory 为 **410 个代码文件、110851 物理行**，内核模块无环。回放后二进制哈希不变，45 个证据产物哈希全部复核一致。

`date_format_from_unixtime_common_formatting_subscope_accepted=true`、`mo_week_mode_0_to_3_subscope_accepted=true`、`from_unixtime_epoch_decimal_nanosecond_subscope_accepted=true`、`constant_format_expression_subscope_accepted=true` 仅接受上述子范围；两份 DATE_FORMAT 文件严格验收为 true，其余三份为 false，`selected_official_files_accepted=false`、`full_date_format_support=false`、`full_from_unixtime_support=false`、`full_expression_evaluation_support=false`、`full_subquery_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。

timestamp precision 仍有 TIMESTAMPDIFF、TIMESTAMP→DATETIME CAST、CURRENT_TIMESTAMP 写入与 DATE_ADD/SUB 等缺口。最终完整 `string_functions` 未重跑；最终代码单独复跑 `expansion_converts_decimal_literals_and_typed_counts_without_float_loss` 仍有 1 条 REPEAT 断言失败，HEAD 测试源码含相同断言但未运行 HEAD 基线，未计为通过守护。未跑 make check、1009、历史长清单或其他未列官方 SQL 子块；定向 Clippy 仅允许既有 `collapsible_if`、`unnecessary_map_or`，未跑 `--all-targets`。未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（HAVING / ORDER BY 的 SELECT alias 共同绑定与序号解析，`59cb9c01…`）：固定 MO `bind_context.go::qualifyColumnNames`、`having_binder.go` 和 `order_binder.go::BindExpr` 的名称优先级、当前作用域展开、重复名称诊断和投影序号规则已改编到现有 Rust 绑定 owner。

`bind.rs` 以同一 Visitor 实现 HAVING 源列优先与 ORDER BY alias 优先，嵌套查询不展开外层 alias，替换 AST 内部不二次展开。直接 ORDER BY 名称处理重复 alias 及直接投影冲突；有效整数序号在执行前映射投影，0、负数、越界和非整数保持 1149 诊断。普通、DISTINCT、聚合、JOIN 和 PREPARE 共用入口，继续绑定现有投影或源表达式，不增加 MO `projectTag` 式隐藏执行列。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67。

最终同一 SHA256 `59cb9c0134a7c5548b3fdb2a03bf9de75b6636d746525f474aafe108a2ec1466`（mtime `2026-11-15 21:16:45 +0800`，size 27486210）串行回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`function/func_math_round.test`](../compatibility/results/2026-11-15-select-alias-round-regression-macos-arm64.json) | 101 | 0 | 64 | 0 | 0 | 0 / passed（含官方忽略） |
| [`function/func_aggr_count.test`](../compatibility/results/2026-11-15-select-alias-aggr-count-regression-macos-arm64.json) | 136 | 52 | 0 | 0 | 0 | 1 / failed |
| [`function/func_aggr_avg.test`](../compatibility/results/2026-11-15-select-alias-aggr-avg-regression-macos-arm64.json) | 158 | 17 | 1 | 0 | 0 | 1 / failed |
| [`function/func_aggr_sum.test`](../compatibility/results/2026-11-15-select-alias-aggr-sum-regression-macos-arm64.json) | 83 | 10 | 0 | 0 | 0 | 1 / failed |
| [`join/join.sql`](../compatibility/results/2026-11-15-select-alias-join-regression-macos-arm64.json) | 180 | 0 | 0 | 0 | 0 | 0 / passed（严格完整通过） |
| [`dtype/decimal.test`](../compatibility/results/2026-11-15-select-alias-decimal-regression-macos-arm64.json) | 505 | 77 | 8 | 0 | 0 | 1 / failed |
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-select-alias-subquery-in-regression-macos-arm64.json) | 713 | 1 | 21 | 0 | 0 | 1 / failed |

七份分别记录，不加总，均无异常、未执行、解析或基础设施诊断。ROUND 相对第 45 块新增成功 **3**、丢失成功 **0**、新增失败 **0**，解除第 **115、124、130** 行；JOIN 严格完整通过，ROUND 含官方忽略通过。JOIN、DECIMAL、IN 的 success/error 日志分别与第 38、46、39 块最终候选逐字一致，IN 仍只有 `mo_ctl FLUSH` 失败。三份聚合文件没有同 HEAD 基线，仅报告最终计数；COUNT 的 HAVING alias 用例推进到既有 4 MiB 状态上限后仍记失败。完整证据见[回归记录](mo-regression.md#2026-11-15-having--order-by-的-select-alias-共同绑定与序号解析)和[机器审计](../compatibility/results/2026-11-15-select-alias-final-audit-macos-arm64.json)。

最终受影响 Rust 守护 **34 通过、0 失败、0 忽略**，使用既有 8 MiB 测试栈。make build、版本检查、定向 Clippy、fmt、inventory 和 diff check 通过；inventory 为 **410 个代码文件、110536 物理行**，内核模块无环。回放后二进制哈希不变，63 个证据产物哈希全部复核一致。

`having_select_alias_after_column_subscope_accepted=true`、`order_by_select_alias_before_column_subscope_accepted=true`、`order_by_composite_alias_subscope_accepted=true`、`order_by_ordinal_binding_subscope_accepted=true`、`order_by_duplicate_alias_diagnostic_subscope_accepted=true` 仅接受上述子范围；`join_official_file_strict_accepted=true`，ROUND 仅含官方忽略通过，`selected_official_files_accepted=false`、`full_having_order_by_alias_support=false`、`full_expression_evaluation_support=false`、`full_subquery_support=false`、`mo_ctl_flush_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。

未跑 make check、1009、历史长清单、rightjoin/fullouterjoin 或其他未列官方 SQL 子块；完整聚合/CAST/表达式、完整子查询、协议及持久恢复未验收。定向 Clippy 仅允许既有 `collapsible_if`、`unnecessary_map_or`，未跑 `--all-targets`。未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（MO 精确 DECIMAL 算术与字符串数值共同转换，`1b6ccecb…`）：固定 MO `fixedTypeCastRule1/2`、六种算术重载、Decimal64/128/256 kernel、Parse128/256 与字面量绑定规则已改编到现有 Rust 绑定和标量执行 owner。

`decimal.rs` 以共同计划统一 `+ - * / DIV %/MOD` 的候选转换、结果类型与刻度、精确舍入、除零和溢出。加减/MOD 取最大 scale，乘法与除法使用 MO 刻度公式；DIV 向零截断，MOD 保留左侧后转换声明宽度。DECIMAL64/128 与文本或浮点提升 DOUBLE，DECIMAL256 文本走精确共同 scale。字面量按 38/76 数字字符及首个丢弃位舍入选择 Decimal64/128/256；执行以 BigDecimal 和显式固定位宽边界实现 19 位分段 half-up、中间扩宽、原始乘积检查及 20301/1690 分类。普通 SELECT 除零为 NULL，已求值 DML 为 1365。常量、列、条件外层、字符串展开、PREPARE 和 DML 共用入口，字面量类型与实际值共享解析结果。无新增依赖、ABI、spill 或格式变化，最大格式 v67。

最终同一 SHA256 `1b6ccecb0b07eda3378c6c9b172475bd1d69d42c35b62153a4d630e3ebaa50b7`（mtime `2026-11-15 20:37:44 +0800`，size 27486066）串行回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`dtype/decimal.test`](../compatibility/results/2026-11-15-decimal-arithmetic-decimal-regression-macos-arm64.json) | 505 | 77 | 8 | 0 | 0 | 1 / failed |
| [`dtype/decimal_256.test`](../compatibility/results/2026-11-15-decimal-arithmetic-decimal-256-regression-macos-arm64.json) | 9 | 1 | 0 | 0 | 0 | 1 / failed |
| [`expression/case_when.sql`](../compatibility/results/2026-11-15-decimal-arithmetic-case-when-regression-macos-arm64.json) | 117 | 3 | 0 | 0 | 0 | 1 / failed |
| [`function/func_if.test`](../compatibility/results/2026-11-15-decimal-arithmetic-if-regression-macos-arm64.json) | 86 | 13 | 10 | 0 | 0 | 1 / failed |
| [`function/func_coalesce.test`](../compatibility/results/2026-11-15-decimal-arithmetic-coalesce-regression-macos-arm64.json) | 131 | 12 | 0 | 0 | 0 | 1 / failed |
| [`function/func_div_by_zero.sql`](../compatibility/results/2026-11-15-decimal-arithmetic-div-zero-regression-macos-arm64.json) | 118 | 47 | 0 | 0 | 0 | 1 / failed |
| [`function/func_div_by_zero_strict_mode.sql`](../compatibility/results/2026-11-15-decimal-arithmetic-div-zero-strict-regression-macos-arm64.json) | 20 | 24 | 0 | 0 | 0 | 1 / failed |

七份分别记录，不加总，均无异常、未执行、解析或基础设施诊断，均未整份通过。CASE WHEN 相对第 45 块新增成功 **1**、丢失成功 **0**、新增失败 **0**，解除第 21 行；IF 新增成功 **2**、丢失成功 **0**、新增失败 **0**，解除第 19、51 行，第 20、54 行仍为结果元数据差。COALESCE 日志逐字不变。两份 DECIMAL 与两份除零文件没有同 HEAD 基线，仅报告最终计数。完整证据见[回归记录](mo-regression.md#2026-11-15-mo-精确-decimal-算术与字符串数值共同转换)和[机器审计](../compatibility/results/2026-11-15-decimal-arithmetic-final-audit-macos-arm64.json)。

12 个 Rust 守护目标 **166 通过、0 失败、2 个既有条件忽略**，使用既有 8 MiB 测试栈。make build、定向 Clippy、fmt、inventory 和 diff check 通过；inventory 为 **410 个代码文件、110232 物理行**，内核模块无环。回放后二进制哈希不变。

`decimal_arithmetic_common_plan_subscope_accepted=true`、`decimal_arithmetic_exact_rounding_subscope_accepted=true`、`decimal_string_numeric_common_conversion_subscope_accepted=true`、`decimal_arithmetic_dml_zero_policy_subscope_accepted=true` 仅接受上述子范围；`selected_official_files_accepted=false`、`full_expression_evaluation_support=false`、`full_conditional_view_support=false`、`generic_json_cast_support=false`、`full_subquery_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。普通裸 DECIMAL、完整 CAST/聚合/数学函数、SQL mode、持久条件视图、协议及持久恢复未验收。

未跑 make check、1009、历史长清单、完整 time_columns/真实旧 reader 矩阵、JOIN/IN/rightjoin/fullouterjoin 或其他官方 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（CASE/IF/IFF/IFNULL/NULLIF/COALESCE 比较绑定与共同结果类型，`d4ac2d31…`）：固定 MO `caseCheck/iffCheck/coalesceCheck`、`tryToMatch`、共同 DECIMAL 与字符串/时间元数据规则已改编到现有 Rust 绑定和标量执行 owner。

`conditional.rs` 按三者各自候选顺序计算隐式转换成本；同 OID 成本为 0，preferred cast 为 1，其他转换为 `preferLevel * inputCount`，严格低成本获胜。混合 Int64/Uint64 选择 Int64，执行时超界值保持 1690。DECIMAL 取最大 scale 与整数位并按 18/38/76 容量提升；普通标量数字推断不变，条件表达式局部恢复精确 DECIMAL、BOOL 和字符串字面量类型。简单 CASE/NULLIF 与普通比较共享校验，CASE/IF/IFF/IFNULL/COALESCE 仅求值选中分支，再按来源 Kind 转换。UNION 复用 COALESCE 共同类型。Go 结果层接受 76 位 DECIMAL256 元数据，文本和二进制行仍使用精确字符串。无新增依赖、ABI、spill 或格式变化，最大格式 v67，持久条件视图及旧 reader gate 保持拒绝。

最终同一 SHA256 `d4ac2d313d4640239fd2f1a2c8a10efd4f1caf791ef773ccd8909a80525b2965`（mtime `2026-11-15 17:38:02 +0800`，size 27467090）串行回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`expression/case_when.sql`](../compatibility/results/2026-11-15-conditional-common-case-when-regression-macos-arm64.json) | 116 | 4 | 0 | 0 | 0 | 1 / failed |
| [`function/func_if.test`](../compatibility/results/2026-11-15-conditional-common-if-regression-macos-arm64.json) | 84 | 15 | 10 | 0 | 0 | 1 / failed |
| [`function/func_coalesce.test`](../compatibility/results/2026-11-15-conditional-common-coalesce-regression-macos-arm64.json) | 131 | 12 | 0 | 0 | 0 | 1 / failed |
| [`function/func_coalesce_1.sql`](../compatibility/results/2026-11-15-conditional-common-coalesce-1-regression-macos-arm64.json) | 54 | 16 | 0 | 0 | 0 | 1 / failed |
| [`function/func_math_abs.test`](../compatibility/results/2026-11-15-conditional-common-math-abs-regression-macos-arm64.json) | 40 | 0 | 2 | 0 | 0 | 0 / passed（含官方忽略） |
| [`function/func_math_round.test`](../compatibility/results/2026-11-15-conditional-common-math-round-regression-macos-arm64.json) | 98 | 3 | 64 | 0 | 0 | 1 / failed |

六份结果分别记录，不加总，均无异常、未执行、解析或基础设施诊断。CASE WHEN 相对第 44 块新增成功 **36**、丢失成功 **0**、新增失败 **0**，解除 36 行失败，仅剩第 **21、292、293、294** 行。ABS 与 ROUND 的 success/error 日志均与第 44 块逐字一致。IF 和两份 COALESCE 没有第 44 块同 HEAD 基线，仅报告最终计数及剩余分类，不将开发候选差分冒充交付收益。完整证据见[回归记录](mo-regression.md#2026-11-15-caseififfifnullnullifcoalesce-比较绑定与共同结果类型)和[机器审计](../compatibility/results/2026-11-15-conditional-common-final-audit-macos-arm64.json)。

16 个 Rust 守护目标 **170 通过、0 失败、8 个既有条件忽略**，另 TIME 行为 **1/1**；Go 文本/prepared 条件 wire 测试覆盖 DECIMAL(68,30) 和 DECIMAL(76,38) 的元数据及精确值。make build、定向 Clippy、fmt/gofmt、inventory 和 diff check 通过；inventory 为 **410 个代码文件、109300 物理行**，内核模块无环。Rust 使用既有 8 MiB 测试栈，默认测试线程栈问题未关闭。

`conditional_comparison_binding_subscope_accepted=true`、`conditional_common_result_type_subscope_accepted=true`、`conditional_exact_decimal256_result_subscope_accepted=true`、`conditional_lazy_branch_common_coercion_subscope_accepted=true`、`iff_alias_subscope_accepted=true`、`conditional_json_branch_subscope_accepted=true`、`native_decimal256_text_and_prepared_wire_subscope_accepted=true` 仅接受上述子范围；`selected_official_files_accepted=false`、`full_expression_evaluation_support=false`、`full_conditional_view_support=false`、`generic_json_cast_support=false`、`full_subquery_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。只有 ABS 含官方忽略通过，其余五份未整份通过。固定 MO 与 `func_if.test:125/204` 的官方元数据期望差异、持久视图、通用 JSON CAST 和其他剩余失败仍属于本块未解决范围。

未跑 make check、1009、历史长清单、JOIN/IN/rightjoin/fullouterjoin 官方原文件或其他官方 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（ROUND 数值重载与精确刻度共同求值，`0e6deeb5…`）：固定 MO `list_builtIn.go` 的 ROUND 重载、`func_binary.go::generalMathMulti` 常量刻度检查、整数/浮点/DECIMAL 算法及 `base_binder.go` 的结果 scale 规则已改编到现有 Rust 标量求值 owner。

Rust 在 `scalar_math.rs`、`decimal.rs` 统一有符号/无符号整数、ties-to-even 浮点及 BigDecimal half-up 精确求值，普通 SELECT、DML、JOIN 共用 `expr.rs` 入口。动态第二参数按固定 MO 在绑定阶段拒绝，空关系同样生效；NULL/CAST(NULL) 及实际 NULL 参数在执行前拒绝，PREPARE 的 NULL 推断保持。直接 INT64 字面量刻度与其他常量表达式的 DECIMAL 输出 scale 分别处理。`schema.rs::coerce` 复用现有 numeric CAST 补齐 DECIMAL→FLOAT/FLOAT32 目标列赋值。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67。

最终同一 SHA256 `0e6deeb5b7b91bc43d71a31fa4daca8fe7281da786e067b91f7060ef2791ee62`（mtime `2026-11-15 15:24:56 +0800`）串行回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`function/func_math_round.test`](../compatibility/results/2026-11-15-round-overloads-math-round-regression-macos-arm64.json) | 98 | 3 | 64 | 0 | 0 | 1 / failed |
| [`function/func_math_abs.test`](../compatibility/results/2026-11-15-round-overloads-math-abs-regression-macos-arm64.json) | 40 | 0 | 2 | 0 | 0 | 0 / passed（含官方忽略） |
| [`expression/case_when.sql`](../compatibility/results/2026-11-15-round-overloads-case-when-regression-macos-arm64.json) | 80 | 40 | 0 | 0 | 0 | 1 / failed |

三份结果不加总，均无异常、未执行、解析或基础设施诊断。ROUND 相对第 43 块新增成功 **37**、丢失成功 **0**、新增失败 **0**；剩余第 **115、124、130** 行是既有 HAVING alias 绑定缺口，失败块逐字不变。ABS 与 CASE WHEN 的成功/失败日志均与基线逐字一致。完整证据见[回归记录](mo-regression.md#2026-11-15-round-数值重载与精确刻度共同求值)和[机器审计](../compatibility/results/2026-11-15-round-overloads-final-audit-macos-arm64.json)。

六个 Rust 守护目标 **128 通过、0 失败、2 个既有条件忽略**，使用既有 8 MiB 测试栈。make build、定向 Clippy、fmt check、inventory 和 diff check 通过；inventory 为 **410 个代码文件、108448 物理行**，内核模块无环。定向 Clippy 允许既有 `collapsible_if`、`unnecessary_map_or`，未运行 `--all-targets`。

`round_numeric_overload_common_evaluation_subscope_accepted=true`、`round_decimal_exact_scale_subscope_accepted=true`、`round_constant_scale_validation_subscope_accepted=true`、`round_decimal_float_assignment_subscope_accepted=true` 仅接受上述子范围；`dynamic_round_scale_support=false`、`selected_official_files_accepted=false`、`full_expression_evaluation_support=false`、`full_subquery_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。ROUND 与 CASE WHEN 未整份通过，ABS 仅含官方忽略通过。

未跑 make check、1009、历史长清单、JOIN/IN/rightjoin/fullouterjoin 官方原文件或其他官方 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（MO 未别名 SELECT 表达式自动列名共同格式化，`4f02b735…`）：固定 MO `pkg/sql/plan/query_builder.go::appendSelectList` 在未别名投影上剥离最外层括号并调用 `tree.String`；`pkg/sql/parsers/tree/{format,expr,constant}.go` 定义递归格式、函数名原始大小写、连续一元分隔、参数 `?` 和字符串转义。

Rust 以 `labels.rs` 统一普通投影、聚合、派生关系及 JOIN 的自动标题，覆盖字面量、操作符、谓词、CASE/CAST、函数、COLLATE、CEIL/FLOOR 和子查询等当前可执行 AST。PREPARE 在参数绑定为 NULL 做类型推断前保存原始 `?` 标题；显式别名、直接列、变量标签、表达式求值、结果类型和持久 SQL 保持原规则。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67。

最终同一 SHA256 `4f02b7352b3f643cb82d2ef79e54e9544d58da3be0f250b13993aa76232cd373`（mtime `2026-11-15 14:29:57 +0800`）串行回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`zz_accesscontrol/inner_object.sql`](../compatibility/results/2026-11-15-expression-headings-inner-object-regression-macos-arm64.json) | 131 | 33 | 16 | 0 | 0 | 1 / failed |
| [`expression/case_when.sql`](../compatibility/results/2026-11-15-expression-headings-case-when-regression-macos-arm64.json) | 80 | 40 | 0 | 0 | 0 | 1 / failed |
| [`operator/is_operator.sql`](../compatibility/results/2026-11-15-expression-headings-is-operator-regression-macos-arm64.json) | 183 | 0 | 1 | 0 | 0 | 0 / passed（含官方忽略） |
| [`function/func_math_abs.test`](../compatibility/results/2026-11-15-expression-headings-math-abs-regression-macos-arm64.json) | 40 | 0 | 2 | 0 | 0 | 0 / passed（含官方忽略） |
| [`function/func_math_round.test`](../compatibility/results/2026-11-15-expression-headings-math-round-regression-macos-arm64.json) | 61 | 40 | 64 | 0 | 0 | 1 / failed |

五份结果不加总，均无异常、未执行、解析或基础设施诊断。inner_object 仅第 **319、340** 行新增成功，丢失旧成功 **0**、新增失败 **0**，其余 33 个失败块逐字不变；另外四份的 success/error 日志均与 v67 基线逐字一致。case_when 和 round 的剩余失败属于求值及类型能力，不计为标题收益。完整证据见[回归记录](mo-regression.md#2026-11-15-mo-未别名-select-表达式自动列名共同格式化)和[机器审计](../compatibility/results/2026-11-15-expression-headings-final-audit-macos-arm64.json)。

七个库/共享目标 **133 通过、1 个既有条件忽略**；另以既有 8 MiB 测试栈完成六个字符串/向量/标签目标 **31 通过**，两组不相加。默认测试线程栈在既有 20 层 LENGTH 校验处中止，绕过标签后仍复现，历史 HEAD 对照已有相同记录；未删除或放宽测试。make build、定向 Clippy、fmt check、inventory 和 diff check 通过；inventory 为 **410 个代码文件、107964 物理行**。定向 Clippy 允许既有 `collapsible_if`、`unnecessary_map_or`，未运行 `--all-targets`。

`mo_unaliased_expression_heading_common_format_subscope_accepted=true`、`aggregate_derived_join_heading_owner_subscope_accepted=true`、`prepare_parameter_heading_preservation_subscope_accepted=true` 仅接受上述子范围；`selected_official_files_accepted=false`、`full_expression_evaluation_support=false`、`full_subquery_support=false`、`full_prepared_execute_wire_metadata_verified=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。完整表达式求值、执行期预处理元数据、子查询、协议和持久恢复保持缺口。

未跑 make check、1009、历史长清单、JOIN/IN/rightjoin/fullouterjoin 官方原文件或其他官方 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

Confirmed（`information_schema.SCHEMATA/TABLES/VIEWS` 完整列投影，`2310f4d3…`）：固定 MO `pkg/util/sysview/predefined.go` 定义三张视图的 6/21/10 列、当前账号过滤、关系类型、下一自增值、创建时间及 creator→definer 语义。

Rust 在 `storage.rs` 注册完整系统视图，在 `engine/relation_catalog.rs` 从同一事务 View 的真实数据库、`Schema`、视图定义和用户目录生成行，复用公开 SELECT、统一预算和取消。新关系持久 `created_time`，新视图持久原始 DDL、creator 和 definer；旧对象缺省字段投影 NULL，新元数据使用 v67 reader gate 和 fail-closed 校验。`AUTO_INCREMENT` 只读 sequences 的下一可分配值。SHOW TABLES 只列出已实现的系统关系。无新增依赖、ABI、wire 或 spill。

最终同一 SHA256 `2310f4d342f961656abb22b33d0cf632d05b1f7cbd63120cbf15f742a298e1d4`（mtime `2026-11-15 13:37:43 +0800`）串行回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`zz_accesscontrol/inner_object.sql`](../compatibility/results/2026-11-15-information-relations-inner-object-regression-macos-arm64.json) | 129 | 35 | 16 | 0 | 0 | 1 / failed |
| [`metadata/information_schema.sql`](../compatibility/results/2026-11-15-information-relations-information-schema-regression-macos-arm64.json) | 0 | 2 | 0 | 0 | 0 | 1 / failed |
| [`database/system_table.sql`](../compatibility/results/2026-11-15-information-relations-system-table-regression-macos-arm64.json) | 12 | 28 | 1 | 0 | 0 | 1 / failed |

三份结果分别记录，不加总，均未整份通过。inner_object 新增成功 **36**、丢失成功 **0**、新增失败 **0**，其余失败逐字不变；system_table 第 **1、6** 行新增成功，旧成功全部保持。metadata 仍缺外键目录和完整 `mo_catalog` 清单，并保留固定 tester 以文件名清理 `information_schema` 临时库所产生的 **1 条权限诊断**；v66 基线有同一诊断。完整证据见[回归记录](mo-regression.md#2026-11-15-information_schema-三张关系目录完整投影)和[机器审计](../compatibility/results/2026-11-15-information-relations-final-audit-macos-arm64.json)。

`relation_catalog` **11 通过/0 失败/1 个条件忽略**，真实 v66 reader **1/1**；公共 `write::tests::` 故障/强杀矩阵 **13/13**，`view_ownership` **5/5**、`view_grant_options` **4/4**、`replace_dependencies` **5 通过/1 个条件忽略**。make build、定向 Clippy、fmt check、inventory 和 diff check 通过；inventory 为 **408 个代码文件、107942 物理行**。定向 Clippy 允许既有 `collapsible_if`、`unnecessary_map_or`，未运行 `--all-targets`。

`information_schema_schemata_6_column_subscope_accepted=true`、`information_schema_tables_21_column_subscope_accepted=true`、`information_schema_views_10_column_subscope_accepted=true`、`information_schema_relation_current_account_visibility_accepted=true`、`relation_creation_metadata_v67_subscope_accepted=true` 仅接受上述子范围；`selected_official_files_accepted=false`、`full_information_schema_support=false`、`full_mo_catalog_support=false`、`system_table_show_columns_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。其他系统关系、完整目录、表达式标签、PARTITION、账号/权限、事务隔离与锁、协议和完整持久恢复保持缺口。

未跑 make check、1009、历史长清单或其他官方 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（独立 `DROP PRIMARY KEY` 主键状态转换，`21d9ac06…`）：固定 MO `pkg/sql/plan/build_alter_add_primarykey.go::DropPrimaryKey` 区分单列、复合及 fake primary，保留原列 `NotNull`；`build_alter_table.go` 在目标表定义副本上变更并重建受影响索引。

Rust 在 `sql.rs` 增加独立删除命令，在 `write.rs` 提取共用 `alter_primary`，复用原主键替换的行预检、二级索引 reshape、对象 ID 和 redb 事务。DROP 将行键切换到隐藏 fake identity，清除 `Schema.primary/primary_id`，原列空性和用户字段保持不变；SHOW 与 `information_schema.columns` 从同一 Schema 投影。覆盖单列/复合、PREPARE/EXECUTE、回滚、重启和提交前后故障恢复。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一 SHA256 `21d9ac06981e93b7c8a6aa365ab8a4d2171b0c295c1bc46524f2801918d2da9d`（mtime `2026-11-15 11:45:20 +0800`）串行回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`ddl/alter_table_add_drop_primary_key.sql`](../compatibility/results/2026-11-15-drop-primary-alter-primary-regression-macos-arm64.json) | 239 | 26 | 0 | 0 | 0 | 1 / failed |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-15-drop-primary-index-metadata-regression-macos-arm64.json) | 86 | 3 | 0 | 0 | 0 | 1 / failed |
| [`zz_accesscontrol/inner_object.sql`](../compatibility/results/2026-11-15-drop-primary-inner-object-regression-macos-arm64.json) | 93 | 71 | 16 | 0 | 0 | 1 / failed |

三份结果分别记录，不加总，均未整份通过。相对上一交付，ALTER PRIMARY 新增成功 **31**、丢失成功 **0**、新增失败 **0**，覆盖单列/复合删除、目录、prepare、权限会话、显式事务和后续 ADD；剩余失败属于 BINARY、临时/外部表、权限 SHOW、多操作 ALTER 和大语句。两份守护的成功及失败日志与上一交付逐字一致。完整证据见[回归记录](mo-regression.md#2026-11-15-独立-drop-primary-key-主键状态转换)和[机器审计](../compatibility/results/2026-11-15-drop-primary-final-audit-macos-arm64.json)。

`composite_primary_key` **6/6**、ALTER 故障/强杀矩阵 **1/1**、`relation_catalog` **8/8** 通过。make build、定向 Clippy、fmt check、inventory 和 diff check 通过；inventory 为 **408 个代码文件、106777 物理行**。定向 Clippy 允许未改的 `collapsible_if` 及上一块 `relation_catalog.rs:594 unnecessary_map_or` 后通过，未运行 `--all-targets`。

`independent_drop_single_primary_subscope_accepted=true`、`independent_drop_composite_primary_subscope_accepted=true`、`drop_primary_fake_identity_and_catalog_subscope_accepted=true` 仅接受上述有界子范围；`drop_primary_large_statement_accepted=false`、`selected_official_files_accepted=false`、`multi_operation_alter_support=false`、`full_alter_support=false`、`full_persistent_recovery_verified=false`、`full_wire_metadata_verified=false`。多操作 ALTER、大语句 DDL、事务隔离与锁、协议和完整持久恢复保持缺口。

未跑 make check、1009、历史长清单、JOIN/IN/rightjoin/fullouterjoin 或其他官方 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（`information_schema.columns` 用户关系完整 22 列目录投影，`fb204e89…`）：固定 MO `pkg/util/sysview/predefined.go::InformationSchemaColumnsDDL` 从 `mo_columns/mo_tables` 投影 22 列并按 `current_account_id()` 过滤；`pkg/sql/plan/function/func_builtin.go` 分别实现默认值、基础类型、带宽度类型、字符宽度、DECIMAL 精度、DATETIME scale 和字符集。`build_ddl.go` / `make.go` 还定义无主键及复合主键表的逻辑隐藏列。

Rust 在现有 `storage.rs` 注册系统视图及完整 Schema，在 `engine/relation_catalog.rs` 复用同一事务 `View`、目录扫描、预算和取消，实时投影 `Schema.fields/indexes`，不增加第二份持久目录。投影包含 `__mo_fake_pk_col` / `__mo_cpkey_col`，视图不伪造主键，临时表不进入持久目录。`COLUMN_DEFAULT` 使用原始 SQL，`DATA_TYPE` 使用基础类型名，`COLUMN_TYPE` 复用 SHOW 的带宽度形式，VARCHAR 八位长度遵循 MO `VarlenaSize=24` 算法。普通用户公开 SELECT 与 statistics 共用入口；其他不完整系统表通配拒绝保持不变。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一 SHA256 `fb204e894c172752ff854aeff6c059965365d97d2fd480e197486708b5f55d05`（mtime `2026-11-15 11:23:28 +0800`）串行回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`ddl/alter_table_add_drop_primary_key.sql`](../compatibility/results/2026-11-15-information-columns-alter-primary-regression-macos-arm64.json) | 208 | 57 | 0 | 0 | 0 | 1 / failed |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-15-information-columns-index-metadata-regression-macos-arm64.json) | 86 | 3 | 0 | 0 | 0 | 1 / failed |
| [`zz_accesscontrol/inner_object.sql`](../compatibility/results/2026-11-15-information-columns-inner-object-regression-macos-arm64.json) | 93 | 71 | 16 | 0 | 0 | 1 / failed |

三份结果分别记录，不加总，均未整份通过。ALTER PRIMARY 中 `table "columns" does not exist` 已消失；第 **203、217** 行仍因上游独立 DROP PRIMARY 未实现而显示当前主键状态，其余失败属于 BINARY、临时/外部表、权限、多操作 ALTER 和大语句。index_metadata 的成功及失败日志与上一交付候选逐字一致，第 **594、601、602** 行仍为 FULLTEXT 及级联。inner_object 第 **319、340** 行的全部数据行逐行等于官方结果，剩余差异仅为表达式自动列名的引号；第 **171** 行是 PARTITION BY 建表失败后的空目录级联。三份均无未报告、超时、解析诊断或基础设施错误。完整证据见[回归记录](mo-regression.md#2026-11-15-information_schemacolumns-用户关系完整-22-列目录投影)和[机器审计](../compatibility/results/2026-11-15-information-columns-final-audit-macos-arm64.json)。

`relation_catalog` **8/8** 通过，覆盖完整 22 列、隐藏主键、默认值、类型宽度、当前租户、事务回滚、重启和公开读。make build、定向 Clippy、fmt check、inventory 和 diff check 通过；inventory 为 **408 个代码文件、106572 物理行**。首次严格 Clippy 仅命中未改的 `sql.rs:983 collapsible_if`，随后仅单独允许该 lint 后通过，未运行 `--all-targets`。

`information_schema_columns_user_relation_22_field_subscope_accepted=true`、`information_schema_columns_current_account_visibility_accepted=true`、`information_schema_columns_logical_hidden_primary_projection_accepted=true` 仅接受上述用户关系子范围；`information_schema_columns_full_support=false`、`information_schema_system_relation_projection_accepted=false`、`selected_official_files_accepted=false`、`full_mo_catalog_support=false`、`system_table_wildcard_support=false`、`full_wire_metadata_verified=false`。系统关系自身目录、schemata/tables/views、完整表达式标签、FULLTEXT、独立 DROP PRIMARY、多操作 ALTER、事务隔离与锁、协议和持久恢复保持缺口。

未跑 make check、1009、历史长清单或其他官方 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

Confirmed（IN 子查询括号集合形状与共同绑定诊断，`31d40397…`）：固定 MO `mysql_sql.y::select_with_parens/simple_select` 允许括号 SELECT 作为 UNION 操作数，`base_binder.go` 对标量 IN 的多列子查询返回 `invalid input: subquery returns more than 1 column`，`query_builder.go::buildSelect/appendSelectList` 对无表通配展开后的空投影返回 `SQL parser error: No tables used`。

Rust 复用 `sqlparser 0.53` 和既有 UNION 执行器，在 `sql.rs` 仅标记 IN 内的括号 SELECT/UNION 形状并由 `MoDialect` 调回 `parse_query`。既有多层括号 IN 归一前移到解析出口，实际绑定和 sanitized-shape 回读不再产生 `InSubquery`/`InList` 时机差。`bind.rs` 统一两类诊断，`query.rs`、`views.rs` 和防御性执行分支复用；行值 IN 的 1241、UNION 类型对齐、MARK/NULL、OuterScope 与预算不变。无新增依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一 SHA256 `31d4039704755b0fae6e64f1685e6591a3468f7c57f435de9e52f6ffd1a95778`（mtime `2026-11-15 10:59:52 +0800`）回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | 异常 | 未执行 | tester / 文件状态 |
|---|---:|---:|---:|---:|---:|---|
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-in-set-subquery-with-in-final-regression-macos-arm64.json) | 713 | 1 | 21 | 0 | 0 | 1 / failed |

相对 `6b2c7a94…`，成功日志只插入第 **10、11、33、34、553** 行，删除为 0；新增成功 **5**、丢失成功 **0**、新增失败 **0**。前四条分别对齐标量 IN 多列及无表通配诊断，第 553 行括号 UNION 返回官方结果。唯一剩余失败是第 **1186** 行真实 `mo_ctl FLUSH` 缺口。无未报告、上游跳过、超时、解析诊断或基础设施错误。完整证据见[回归记录](mo-regression.md#2026-11-15-in-子查询括号集合形状与共同绑定诊断)和[机器审计](../compatibility/results/2026-11-15-in-set-final-audit-macos-arm64.json)。

`predicate_subqueries` 为 **21 通过、3 个既有失败、0 忽略**，两个新增测试通过，三个失败仍是 EXISTS UNION 列数错误及两处 `rows_v1` 嵌套打开；`relation_catalog` **7/7**、lib `sql::` **2/2** 通过。make build、定向 Clippy、fmt check、inventory 和 diff check 通过；inventory 为 **408 个代码文件、106094 物理行**。定向 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。

`parenthesized_union_in_subquery_shape_subscope_accepted=true`、`scalar_in_subquery_width_diagnostic_subscope_accepted=true`、`no_table_wildcard_diagnostic_subscope_accepted=true` 仅指上述子范围；`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_subquery_support=false`、`full_wire_metadata_verified=false`、`mo_ctl_flush_support=false`。完整 IN/UNION 语法、通用诊断、FLUSH、事务隔离与锁、协议和持久恢复保持缺口，既有索引/JOIN/CTAS/IN/UNION 子范围未改。

JOIN/rightjoin/fullouterjoin 未重跑；未跑 make check、1009、历史长清单或其他官方 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（非唯一二级索引两阶段校验与分批维护，`886007ce…`）：固定 MO `pkg/sql/colexec/preinsertsecondaryindex/preinsertsecondaryindex.go::Call` 逐输入批投影索引键、主键和 UPDATE rowid；`multi_update/multi_update.go::updateOneBatch` 对每个输入批先删除再插入主表、唯一索引和普通二级索引，`s3writer_delegate.go` 以 64 MiB 阈值刷新写缓冲，`objectio/const.go::BlockMaxRows=8192`。Rust 没有同构向量批、隐藏索引表或 S3 writer，因此在 `indexes.rs` / `write.rs` 改编为完整语句两阶段校验及按索引分块应用。

小语句及含唯一索引的语句继续使用原 `Changes` 和预算。非唯一索引增量超过 16 MiB 或 100000 项时，丢弃已累计的索引增量集并重新校验完整语句：旧索引项必须存在，新键已存在时只允许等于同一行即将删除的旧键。应用按索引和 4096 个行变更分块，每块最多 8192 条增删项，先删后插；批路径先维护索引再写行，小路径顺序不变，所有阶段同一事务提交。DDL reshape/backfill、唯一索引大语句预算、事务 View、行写预算及存储格式不变，无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一 SHA256 `886007ceb22652bb597ca3097d1984aa94371cf5e7993633218e389509c1ceec`（mtime `2026-11-15 10:16:05 +0800`）串行回放两份未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-index-batch-subquery-with-in-final-regression-macos-arm64.json) | 708 | 6 | 21 | 1 / failed |
| [`join/join.sql`](../compatibility/results/2026-11-15-index-batch-join-final-regression-macos-arm64.json) | 180 | 0 | 0 | 0 / passed |

相对 `0d20a6c2…`，subquery 成功日志只插入第 **1123、1124** 行，旧失败日志只移除这两条；新增成功 **2**、丢失成功 **0**、新增失败 **0**。第 1123 行十万行非唯一索引 UPDATE 不再触发 `secondary index write exceeds local-alpha budget`，第 1124 行的官方期望值由 tester 接受。剩余失败为第 **10、11、33、34、553、1186** 行。JOIN 的 success.txt 与 error.txt 均逐字一致，第 **176–178、187–188、192、199–201、203** 行保持成功。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。完整证据见[回归记录](mo-regression.md#2026-11-15-非唯一二级索引两阶段校验与分批维护)和[机器审计](../compatibility/results/2026-11-15-index-batch-final-audit-macos-arm64.json)。

核心 Rust 守护 **39 通过/0 失败/0 忽略**：`secondary_indexes` 9/9、`insert_select` 8/8、`joins` 11/11、`limit` 4/4、`relation_catalog` 7/7；lib 二级索引故障/强杀矩阵 1/1，包含批路径索引写后与行写后的四种新增注入/强杀组合。`predicate_subqueries` 为 **19 通过、3 个既有失败、0 忽略**，仍是 EXISTS UNION 列数错误及两处 `rows_v1` 嵌套打开，本块未扩围修复。make build、定向 Clippy、fmt check、inventory 和 diff check 通过；inventory 为 **408 个代码文件、105905 物理行**。定向 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。

`bounded_nonunique_secondary_index_batch_maintenance_subscope_accepted=true` 仅指上述非唯一索引大语句子范围；`full_secondary_index_maintenance_support=false`、`secondary_index_spill_accepted=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_join_support=false`、`full_subquery_support=false`、`full_wire_metadata_verified=false`。既有 INNER JOIN 侧选择、Top-N、混合批次 CTAS、mo_indexes 15 列通配、JOIN 流式、数值赋值和 IN/UNION/REAL 子范围保持。完整二级索引维护、唯一索引大语句、通用批量 DML、spill、完整目录、事务隔离与锁、协议和完整持久恢复未验收。旧式 result 的期望列由 tester 补 VARCHAR 且只比较标签，第 1124 行类型标记文本差消失不构成完整 wire 证据。

rightjoin/fullouterjoin 未重跑；未跑 make check、1009、历史长清单或其他官方 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（INNER JOIN 有界 Build/Probe 侧选择与配对发射次序，`4caaddeb…`）：固定 MO `pkg/sql/plan/stats.go::QueryBuilder.determineBuildAndProbeSide` 在 `left.Stats.Outcnt*factor1 < right.Stats.Outcnt*factor2` 时交换 INNER/OUTER children，直接表扫描因子来自 `SizeMap` 总和的 `pow(size,0.1)`；`query_builder.go` 与 `associative_law.go` 在计划阶段调用。`pkg/sql/colexec/hashjoin/join.go` 按 Probe 输入行及 Build `GroupSels` 顺序发射配对。

Rust 没有可搬移的 MO 计划统计优化器或向量 batch。本块在 `storage.rs::View::scan_stats` 从同一事务 View 的实际 redb 范围累计行数和编码行值字节，在 `join.rs` 只对双方均为直接 `Input::Stored` 叶子的等值 INNER HASH JOIN 复用 `rows*pow(bytes,0.1)` 的决策形状。每侧最多读取 1025 项，以 1024 为完整扫描阈值；左侧完整且右侧精确权重或真实下界更大时改为左建右探，左侧未完整时保持原方向。编码字节与 MO `SizeMap` 单位不同，不伪造默认 `Outcnt`。派生表、生成器、APPLY、系统表、非等值 INNER 及 LEFT/RIGHT/FULL 保持既有方向。Build 有界物化、Probe 流式、桶内顺序、残差复验、Top-N 堆和语句投影顺序均未改，无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一 SHA256 `4caaddebd5b83ae8ab4887c9b9b5dfcbf271a81d1d7a56823e7dbf1b61b79725`（mtime `2026-11-15 09:20:06 +0800`）串行回放两份未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`join/join.sql`](../compatibility/results/2026-11-15-join-side-join-final-regression-macos-arm64.json) | 180 | 0 | 0 | 0 / passed |
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-join-side-subquery-with-in-final-regression-macos-arm64.json) | 706 | 8 | 21 | 1 / failed |

相对 `5a869ebf…`，JOIN 新增成功 **1**、丢失成功 **0**、新增失败 **0**：成功日志仅插入第 201 行，error.txt 为空，整份原文件严格完整通过。旧固定右建左探使 `x1` 的 20005 行成为 Build、`x2` 的 10 行成为 Probe；新方向改为 `x2` Build、`x1` Probe，五个 42 的 `(x2.b,x1.b)` 为 `(2,1),(1,1),(5,1),(4,1),(3,1)`，`SELECT *` 仍按 `x2.a,x2.b,x1.a,x1.b` 投影。第 176–178、187–188、192、199、200、203 行保持成功。subquery 成功和失败日志均逐字一致，第 10、11、33、34、553、1123、1124、1186 行不变。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。完整证据见[回归记录](mo-regression.md#2026-11-15-inner-join-有界-buildprobe-侧选择与配对发射次序)和[机器审计](../compatibility/results/2026-11-15-join-side-final-audit-macos-arm64.json)。

定向 Rust **30 通过/0 失败/0 忽略**：`insert_select` 8/8、`joins` 11/11、`limit` 4/4、`relation_catalog` 7/7。JOIN 守护以官方同形小左表/大右表验证配对进入既有 Top-N 的次序，其余聚合、OFFSET、RIGHT/FULL、重复桶、派生/嵌套流式断言保持。make build、fmt check、inventory、diff check 和定向 Clippy 通过；inventory 为 **408 个代码文件、105625 物理行**。定向 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。新链接测试二进制出现首次加载延迟，最终均完成。

`bounded_inner_hash_join_build_probe_side_selection_subscope_accepted=true`、`inner_join_pair_emission_order_subscope_accepted=true`、`join_official_file_strict_accepted=true`；`ctas_follow_on_join_accepted=true` 仅接受未改 `join/join.sql` 第 199–203 行的既有 CTAS 行集及后续 COUNT/ORDER BY+LIMIT 配对结果。`full_join_support=false`、`full_mo_statistics_optimizer_support=false`、`full_ctas_support=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`、`full_mo_catalog_support=false`、`system_table_wildcard_support=false`。既有有界 Top-N 并列键堆、混合批次 CTAS、mo_indexes 15 列通配、JOIN 流式、数值赋值、SOME/ANY、WHERE/HAVING、IN/UNION/REAL 子范围未改。

MO overlay 因缺 `usearch.h`/`xxhash.h` 及纯 Go 模式的既有 CGO 依赖而未运行，固定 MO 的运行时 `Outcnt/SizeMap` 与该小表实际计划交换为 `Unverified`；Rust 根因由旧/新配对方向及未改官方结果确认。旧式 result 的期望列由 tester 补 VARCHAR 且只比较标签，打印的类型标记差不作为完整 wire 证据。完整统计优化器、通用 JOIN/CTAS/子查询、spill、事务隔离与锁、协议和完整持久恢复未验收。rightjoin/fullouterjoin 未重跑；未跑 make check、1009、历史长清单或其他官方 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（有界 Top-N 并列键堆语义，`5742fda6…`）：固定 MO `pkg/sql/colexec/top/top.go::processBatch/evalInMemory` 只在候选严格小于堆顶时替换，并以 `heap.Init/Fix/Pop` 决定截断和输出；`types.go::compare/Less` 只比较 ORDER BY 键。Rust `query.rs::select_rows_with` 的有限路径以 `Vec<RankedRow>` 复刻这些堆操作，并列键不追加 sequence 决胜；无界全排序保持原 BinaryHeap 和 sequence 次序。既有流式输入、聚合、预算和提前停止不变，无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一 SHA256 `5742fda6b950024a48491ea039cc8e56a59cc958c89eb1f83ad28e0ba52acdd5` 串行回放两份未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`join/join.sql`](../compatibility/results/2026-11-15-top-n-ties-join-final-regression-macos-arm64.json) | 179 | 1 | 0 | 1 / failed |
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-top-n-ties-subquery-with-in-final-regression-macos-arm64.json) | 706 | 8 | 21 | 1 / failed |

相对 `a9500010…`，两份成功日志逐字一致，新增成功 **0**、丢失成功 **0**、新增失败 **0**。JOIN 第 201 行仍是同一失败，五个 42 的实际配对次序已按新堆实现改变，但 Top-N 上游 JOIN build/probe 输入次序仍未与 MO 统计选择对齐；第 176–178、187–188、192、199、200、203 行保持成功。subquery 成功和失败日志均逐字一致，第 10、11、33、34、553、1123、1124、1186 行不变。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。旧式 result 的期望列由 tester 补 VARCHAR 且只比较标签，打印的类型标记差不作为完整 wire 证据。完整证据见[回归记录](mo-regression.md#2026-11-15-有界-top-n-并列键堆语义)和[机器审计](../compatibility/results/2026-11-15-top-n-ties-final-audit-macos-arm64.json)。

定向 Rust **30 通过/0 失败/0 忽略**：`insert_select` 8/8、`joins` 11/11、`limit` 4/4、`relation_catalog` 7/7。新增守护覆盖并列键升降序、多键、OFFSET、堆弹出顺序及无界排序，JOIN 流式守护增加真实输入流上的 LIMIT 10。make build、fmt check、inventory、diff check 和定向 Clippy 通过；inventory 为 **408 个代码文件、105487 物理行**。定向 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。

`bounded_top_n_equal_key_heap_semantics_subscope_accepted=true` 仅接受有内存边界的 Top-N 并列键比较、堆替换和截断次序；`join_official_file_strict_accepted=false`、`ctas_follow_on_join_accepted=false`、`full_ctas_support=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`。既有混合批次 CTAS、mo_indexes 15 列通配、JOIN 有界 Build/流式 Probe、最终聚合、数值赋值、SOME/ANY、WHERE/HAVING、IN/UNION/REAL 子范围未改。完整 JOIN/CTAS/子查询、build/probe 统计选择、spill、事务隔离与锁、协议和完整持久恢复未验收。rightjoin/fullouterjoin 未重跑；未跑 make check、1009、历史长清单或其他官方 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（混合 INSERT 批次物理行集与无序 CTAS LIMIT，`581a072f…`）：固定 MO `objectio/const.go` 定义 8192 行 block，`disttae/txn.go::mergeTxnWorkspaceLocked` 对至少 4096 行的 batch 跳过小批次合并，小 batch 可在 block 上限内 Append。Rust 没有 Go block/batch workspace，现有存储是行式 redb 保序键、事务 View 和 staged write；因此在 `storage.rs`/`write.rs` 以实际 INSERT 输入行数的 4096 边界改编隐藏行 ID 段，小于 4096 行使用低段追加，至少 4096 行使用 `1 << 62` 起始的高段。既有行键、二级索引、扫描、LIMIT 和 CTAS 路径复用，主键表不变，无新依赖、执行器、ABI、wire、spill、目录字段或格式变化，最大格式 v66。

最终同一 SHA256 `581a072fad324600644e2dc611196bffaaeaf63091e72646407e275a30f4e026` 串行回放两份未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`join/join.sql`](../compatibility/results/2026-11-15-ctas-batch-order-join-final-regression-macos-arm64.json) | 179 | 1 | 0 | 1 / failed |
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-ctas-batch-order-subquery-with-in-final-regression-macos-arm64.json) | 706 | 8 | 21 | 1 / failed |

相对 `b1aba11e…`，JOIN 新增成功 **1**、丢失成功 **0**、新增失败 **0**：第 200 行 COUNT 进入成功日志，第 176–178、187–188、192、199、203 行保持成功。第 201 行实际行集已包含 10、20，仍保留既有并列键 Top-N 顺序和结果元数据差，未改 tie 或官方期望。subquery 第 10、11、33、34、553、1123、1124、1186 行及整个成功/失败日志与基线逐字一致。两份均 0 异常、0 未执行、0 解析诊断和 0 基础设施错误，结果不加总。完整证据见[回归记录](mo-regression.md#2026-11-15-混合-insert-批次物理行集与无序-ctas-limit)和[机器审计](../compatibility/results/2026-11-15-ctas-batch-order-final-audit-macos-arm64.json)。

定向 Rust **27 通过/0 失败/0 忽略**：`insert_select` 8/8、`joins` 11/11、`relation_catalog` 7/7、隐藏行段故障恢复 1/1。新增集成守护覆盖精确 4096 行阈值、重启、CTAS 行集和小 SELECT 追加顺序；故障矩阵覆盖追加/大批次、行/索引/提交前后检查点的注入错误与进程强杀，共 16 组合，行和二级索引原子恢复且夹具格式保持 v58。make build、fmt、inventory、diff check 和定向 Clippy 通过，最终重建 hash 与回放候选一致；inventory 为 **408 个代码文件、105347 物理行**。定向 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。

`mixed_insert_batch_physical_row_set_subscope_accepted=true`、`ctas_unordered_limit_mixed_batch_row_set_subscope_accepted=true` 仅接受上述无主键表隐藏行段和既有扫描/LIMIT/CTAS 行集子范围；`full_ctas_support=false`、`ctas_follow_on_join_accepted=false`、`join_official_file_strict_accepted=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`。既有 mo_indexes 15 列通配、JOIN 有界 Build/流式 Probe、最终聚合/Top-N、数值赋值、SOME/ANY、WHERE/HAVING、IN/UNION/REAL 子范围保持。完整 CTAS/JOIN/子查询、通用无序物理行序、tie、spill、事务隔离与锁、协议和完整持久恢复未验收。rightjoin/fullouterjoin 未重跑；未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

Confirmed（mo_indexes 完整 15 列通配投影，`0496fcf5…`）：固定 MO `pkg/sql/compile/util.go::genInsertMOIndexesSql` 和 `pkg/sql/colexec/index_metadata.go` 使用同一 15 列索引目录布局。Rust 已有对应的 `storage.rs` Schema 与 `engine/relation_catalog.rs` 目录行，本块仅在 `query.rs::select_with_options` 允许完整的 `SystemTable::Indexes` 通过通配完备性检查。持久 ID、索引列顺序、租户可见性、同事务 View、逐来源授权和扫描预算保持，其他部分系统表通配及目录写入继续拒绝。无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一冻结二进制 `0496fcf57bb13e36790c567214cc988cf7ce3c276f53749540f788731100208b` 串行回放未改官方原文件，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`join/join.sql`](../compatibility/results/2026-11-15-mo-indexes-wildcard-join-final-regression-macos-arm64.json) | 178 | 2 | 0 | 1 / failed |

相对 `a75338d…`，新增成功 **1**、丢失成功 **0**、新增失败 **0**。第 192 行完整 15 列通配进入成功日志；第 176–178、187–188、199、203 行保持成功。失败日志只移除第 192 行，第 200/201 行的 SQL、expected、actual 逐字不变，仍由 CTAS 无序 LIMIT 的既有物理行集及元数据差导致。0 异常、0 未执行、0 解析诊断和 0 基础设施错误。完整证据见[回归记录](mo-regression.md#2026-11-15-mo_indexes-完整-15-列通配投影)和[机器审计](../compatibility/results/2026-11-15-mo-indexes-wildcard-final-audit-macos-arm64.json)。

定向 Rust **18 通过/0 失败/0 忽略**：`joins` 11/11、`relation_catalog` 7/7。目录测试逐列验证 15 个名称、顺序、结果类型和行值，并覆盖动态持久 ID、租户隔离、事务与重开；既有 `mo_tables` 通配拒绝和 `mo_indexes` 写入拒绝保持。make build、fmt、inventory、diff check 和定向 Clippy 通过；inventory 为 **408 个代码文件、105094 物理行**。定向 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。

`mo_indexes_wildcard_projection_subscope_accepted=true`、`mo_indexes_complete_15_column_projection_accepted=true` 仅接受单来源通配及既有过滤/标量子查询路径的 15 列投影；`full_mo_indexes_catalog_accepted=false`、`full_mo_catalog_support=false`、`system_table_wildcard_support=false`、`join_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`ctas_follow_on_join_accepted=false`、`full_wire_metadata_verified=false`。既有 JOIN 有界 Build/流式 Probe、最终聚合/Top-N、数值赋值、CTAS、SOME/ANY、WHERE/HAVING、IN/UNION/REAL 子范围未改。CTAS 无序物理行集、完整目录元数据、subquery 原 8 条、spill、事务隔离与锁、协议和持久恢复保持缺口。subquery、rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（子 JOIN 与派生表探测侧流式，`8541b50f…`）：固定 MO `hashbuild/build.go::build` 保存构建侧批次并生成 JoinMap，`hashjoin/join.go::Call` 与 `loopjoin/join.go::Call` 按 Build→Probe→Finalize 拉取探测批次。Rust 在现有行式 `join.rs::execute_node` 仅物化每个节点的 build 侧，probe 侧子 JOIN 以 `RowVisitor` 逐行接入父哈希桶或嵌套循环，保留 RIGHT 建左探右、FULL matched 补行、残差复验和父子共享候选预算。

`scan_with` 直接转发叶来源并传播停止，派生执行器自身有界结果不变，但去掉 JOIN 的第二次 4 MiB 收集；APPLY 保留原收集包装。build 侧及其子 JOIN 输出、哈希构建、聚合状态、DISTINCT 和客户端结果仍走原预算。无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一冻结二进制 `8541b50f088498fb894679ba80ad405fd8c428428befffddfade035ef8983652` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`join/join.sql`](../compatibility/results/2026-11-15-nested-join-stream-join-final-regression-macos-arm64.json) | 177 | 3 | 0 | 1 / failed |
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-nested-join-stream-subquery-with-in-final-regression-macos-arm64.json) | 706 | 8 | 21 | 1 / failed |

相对 `dd72825…`，两份成功及失败日志均逐字一致，新增成功 **0**、丢失成功 **0**、新增失败 **0**。join 第 176–178、187–188、199、203 行保持成功；第 192 行及第 200/201 行失败字段逐字不变，后两行仍是 CTAS 无序 LIMIT 物理行集及元数据差。subquery 原 8 条逐字不变。完整证据见[回归记录](mo-regression.md#2026-11-15-子-join-与派生表探测侧流式)和[机器审计](../compatibility/results/2026-11-15-nested-join-stream-final-audit-macos-arm64.json)。

定向 Rust **37 通过/0 失败/0 忽略**：`joins` 11/11、`insert_select` 7/7、`scalar_division` 4/4、`aggregate` 10/10、`scalar_float` 3/3、`numeric_cast` 2/2。新增守护以 30005 行内层匹配覆盖嵌套父 COUNT=30001、父 LIMIT 1 提前停止和派生 probe 的确定性 Top-N，不依赖 CTAS 物理行序。make build、fmt、inventory、diff check 和定向 Clippy 通过；inventory 为 **408 个代码文件、105033 物理行**。定向 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。

`bounded_nested_join_probe_streaming_subscope_accepted=true`、`bounded_derived_join_probe_streaming_subscope_accepted=true` 仅接受有界 build、流式 probe 及其父聚合/Top-N/LIMIT 子范围；既有最终 JOIN 流式聚合与 Top-N 接受标志保持。`nested_join_fully_streaming_accepted=false`、`join_streaming_spill_accepted=false`、`ctas_follow_on_join_accepted=false`、`join_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_join_support=false`、`full_derived_table_support=false`、`full_wire_metadata_verified=false`。完整 mo_indexes、subquery 原 8 条、spill、事务隔离与锁、协议和持久恢复保持缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（JOIN 最终产出流式聚合与有界 Top-N，`b4acd343…`）：固定 MO `pkg/sql/colexec/hashbuild/build.go::Call` 构建 JoinMap，`hashjoin/join.go::Call` 以 Build→Probe→Finalize 按批产出，`loopjoin/join.go::Call` 暂停并恢复 Probe；`top/top.go::{Call,processBatch}` 持续消费输入并维护定容堆，`limit/limit.go::Call` 达到数量后停止上游。

`join.rs::execute_node` 保留现有行式 HashMap/嵌套循环、候选对和字节预算、完整 ON 残差复验及外连接 matched 补行，以 `RowVisitor` 逐行产出。最终节点接入 `aggregate.rs::execute_with` 和 `query.rs::select_rows_with`，复用已有聚合状态、定容 BinaryHeap Top-N 和 LIMIT 提前停止。子 JOIN 仍是父节点的有界物化输入，叶子扫描、哈希构建、聚合状态及客户端结果预算不变。Rust 行式回调对应 MO 批次产出边界，没有移植计划树或向量算子；无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一冻结二进制 `b4acd343fedfb397cb673c0d90c548c4e93b669ab4708d72a73da1b644915ef0` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`join/join.sql`](../compatibility/results/2026-11-15-join-stream-join-final-regression-macos-arm64.json) | 177 | 3 | 0 | 1 / failed |
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-join-stream-subquery-with-in-final-regression-macos-arm64.json) | 706 | 8 | 21 | 1 / failed |

join **0 条新增成功、0 条丢失成功、0 条新增失败**，成功日志逐字一致。第 192 行完整 `mo_indexes` 通配不变；第 200/201 行已从 `join intermediate exceeds 4 MiB` 改为实际 COUNT/Top-N 结果，但 CTAS LIMIT 无 ORDER BY 的既有物理行序使结果与官方期望不同，分别保留结果和结果/元数据失败。subquery 的成功和失败日志均逐字一致。完整证据见[回归记录](mo-regression.md#2026-11-15-join-最终产出流式聚合与有界-top-n)和[机器审计](../compatibility/results/2026-11-15-join-stream-final-audit-macos-arm64.json)。

定向 Rust **36 通过/0 失败/0 忽略**：`joins` 10/10、`insert_select` 7/7、`scalar_division` 4/4、`aggregate` 10/10、`scalar_float` 3/3、`numeric_cast` 2/2。新增守护覆盖 100005 行匹配到 COUNT/分组聚合、ORDER BY+LIMIT/OFFSET，以及一百万候选对路径上 LIMIT 1 提前停止；既有外连接、USING/NATURAL、权限、预算、CTAS 和数值赋值守护保持。make build、fmt、inventory、diff check 和定向 Clippy 通过；inventory 为 **408 个代码文件、104905 物理行**。定向 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。

`bounded_join_output_streaming_subscope_accepted=true`、`bounded_join_streaming_aggregation_subscope_accepted=true`、`bounded_join_top_n_streaming_subscope_accepted=true`、`join_limit_early_stop_subscope_accepted=true` 仅接受最终 JOIN 到 COUNT/分组聚合、ORDER BY+LIMIT/OFFSET 和无排序 LIMIT 的有界子范围。`nested_join_fully_streaming_accepted=false`、`join_streaming_spill_accepted=false`、`ctas_follow_on_join_accepted=false`、`join_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_join_support=false`、`full_wire_metadata_verified=false`。既有数值赋值、CTAS、SOME/ANY、WHERE/HAVING、量化 IN、epoch 比较、括号 IN、REAL、DML IN、UNION 和独立/相关 IN 子范围保持接受。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（数值除法/取余结果的整数目标列共同转换，`fa16b07f…`）：固定 MO `pkg/sql/plan/bind_insert.go::initInsertReplaceStmt` 对 INSERT SELECT 的来源投影调用 `build_constraint_util.go::forceCastExpr`，生成目标列 CAST；`pkg/sql/plan/function/func_cast.go::{floatToInteger,overflowForNumericToNumeric}` 对浮点到整数执行有符号舍入及目标范围检查。

`schema.rs::coerce` 是 VALUES、INSERT SELECT 和 UPDATE 的共同目标转换边界，现将有限 `Cell::Float` 接入现有 `numeric_cast::cast`，复用有符号 `f64::round`、整数宽度检查、负值无符号拒绝和原错误路径。MO 整数 `/` 的计划类型走 DECIMAL；Rust 保留当前已验证的 Float 除法执行与结果元数据，只在写入边界改编目标 CAST，没有移植 MO 计划树或向量算子。无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一冻结二进制 `fa16b07ffb27677718d78156de5c1f2ce18883ba0383dc496b3d00018290ee5c` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`join/join.sql`](../compatibility/results/2026-11-15-numeric-division-join-final-regression-macos-arm64.json) | 177 | 3 | 0 | 1 / failed |
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-numeric-division-subquery-with-in-final-regression-macos-arm64.json) | 706 | 8 | 21 | 1 / failed |

相对紧邻候选，join **3 条新增成功、0 条丢失成功、0 条新增失败**：第 176 行一万行 `result/100,result%100` INSERT SELECT 成功，第 177/178 行后续 JOIN 查询恢复。第 192、200、201 行的 SQL、expected、actual 逐字不变，分别保留完整 `mo_indexes` 通配和 JOIN 4 MiB 中间物化边界。subquery 的成功和失败日志均逐字一致。完整证据见[回归记录](mo-regression.md#2026-11-15-数值除法取余结果的整数目标列共同转换)和[机器审计](../compatibility/results/2026-11-15-numeric-division-final-audit-macos-arm64.json)。

定向 Rust **21 通过/0 失败/2 个既有条件忽略**：`scalar_division` 4/4、`insert_select` 7/7、`narrow_integers` 3 通过/1 忽略、`integer_32` 2 通过/1 忽略、`scalar_float` 3/3、`numeric_cast` 2/2。新增守护覆盖表列、常量、prepare、浮点取余、UPDATE、严格 TINYINT 上界、负值无符号、失败原子性及官方同形一万行复合整数键。make build、fmt、inventory、diff check 和定向 Clippy 通过；inventory 为 **408 个代码文件、104832 物理行**。定向 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。

`bounded_numeric_division_insert_assignment_subscope_accepted=true`、`division_remainder_integer_target_assignment_accepted=true` 仅接受现有有限浮点 `/` 与浮点 `%` 结果到整数目标列的 CAST 子范围，覆盖表列、常量、prepare、VALUES、INSERT SELECT 和 UPDATE。通用 DECIMAL 除法、完整 MO 算术类型提升、完整隐式转换、非有限值及完整数值 wire 未验收。既有 CTAS、SOME/ANY、WHERE/HAVING、量化 IN、epoch 比较、括号 IN、REAL、DML IN、UNION 和独立/相关 IN 子范围保持接受；`full_numeric_division_type_support=false`、`full_insert_type_coercion_accepted=false`、`selected_official_files_accepted=false`、`full_join_support=false`、`full_subquery_support=false`、`full_wire_metadata_verified=false`。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（CTAS SELECT 子句与 Schema 推导，`11e77ad7…`）：固定 MO `pkg/sql/parsers/tree/create.go::CreateTable` 以 `AsSource/IsAsSelect` 保存完整 SELECT；`pkg/sql/plan/build_ddl.go::genAsSelectCols` 从查询 `ProjectList` 推导列，`buildTableDefs` 生成保留完整来源的 INSERT SELECT；`pkg/sql/compile/ddl.go::Scope.CreateTable` 建表后执行该插入。

`sql.rs` 保留 AS 查询并复用 SELECT 形状校验；`insert_select.rs` 在同一事务 View 绑定、推导 Schema 并物化完整来源，`schema.rs` 校验 1..64 列及重名，`Command::Create` 携带执行期 Schema。`write.rs` 建表后构造内部 INSERT，复用现有写入、类型转换、索引、约束和原子提交。`query.rs` 为通配及未限定直接列传播 nullable/default/float display。Rust 行式路径直接传递 AST 和 Schema，没有移植 MO 计划树或向量算子；无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一冻结二进制 `11e77ad703de71cd345cca91b49111a240a4d29e94289cb92d719274a2dfd3eb` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`join/join.sql`](../compatibility/results/2026-11-15-ctas-join-final-regression-macos-arm64.json) | 174 | 6 | 0 | 1 / failed |
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-ctas-subquery-with-in-final-regression-macos-arm64.json) | 706 | 8 | 21 | 1 / failed |

相对紧邻候选，join **2 条新增成功、0 条丢失成功、0 条新增失败**：第 199 行 `CREATE TABLE x2 AS SELECT * FROM x1 LIMIT 10` 成功，第 203 行 DROP 因表已存在而成功。第 176–178、192 行的 SQL、expected、actual 逐字不变；第 200/201 行仍失败，actual 从缺表改为 `join intermediate exceeds 4 MiB`，不计新增成功。subquery 的成功和失败日志均逐字一致。完整证据见[回归记录](mo-regression.md#2026-11-15-ctas-select-子句含-limitoffset与-schema-推导)和[机器审计](../compatibility/results/2026-11-15-ctas-final-audit-macos-arm64.json)。

`insert_select` **6 通过/0 失败/0 忽略**，其中两项新增 CTAS 守护覆盖 WHERE/ORDER BY/LIMIT/OFFSET、prepare、空结果、临时表、默认值/NOT NULL、非法来源原子失败和事务回滚。make build、fmt、inventory、diff check 和定向 Clippy 通过；inventory 为 **408 个代码文件、104709 物理行**。lib+insert_select 的 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。

`bounded_ctas_query_clause_subscope_accepted=true`、`ctas_limit_offset_query_clause_accepted=true`、`ctas_schema_inference_subscope_accepted=true`、`ctas_direct_column_default_inheritance_subscope_accepted=true` 仅接受无显式列定义/约束的 CREATE [TEMPORARY] TABLE AS 直接 SELECT 子范围，来源能力沿用现有限制。显式列定义、集合操作来源、限定直接列默认值继承、完整 CTAS 类型/约束和无序扫描物理行序一致保持边界。一次性 MySQL 探针确认 LIMIT 写入 10 行；源查询无 ORDER BY，第 200/201 行后续 JOIN 仍受既有 4 MiB 中间物化预算限制，本块未扩做流式 JOIN 或 Top-N。`full_ctas_support=false`、`ctas_follow_on_join_accepted=false`、`selected_official_files_accepted=false`、`full_join_support=false`、`full_subquery_support=false`、`full_wire_metadata_verified=false`。既有 SOME/ANY、WHERE/HAVING、量化 IN、epoch 比较、括号 IN、REAL、DML IN、UNION 和独立/相关 IN 子范围保持接受。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（SOME/ANY 量化比较与 WHERE/HAVING 聚合语义前置校验，`03b99395…`）：固定 MO `plan/flatten_subquery.go::{flattenSubquery,generateRowComparison}` 以原操作数生成 ANY/MARK 比较，`plan/where_binder.go::BindAggFunc` 在参数绑定前拒绝 WHERE 聚合，`plan/having_binder.go::BindColRef` 执行 HAVING 分组列约束。

`bind.rs`/`expr.rs` 绑定并执行标量 SOME/ANY 的六种比较，`context.rs` 沿用现有 Subqueries 边界。`engine/subquery.rs` 的等值 ANY 直接复用 IN 哈希/MARK，其余比较复用物化 rows、OuterScope、事务 View、鉴权、取消和原比较预算。`aggregate.rs` 在当前查询 WHERE 上前置拒绝聚合并跳过嵌套查询，使最内层违规 WHERE 独立报错；HAVING 继续使用既有 GROUP BY 列检查。无新执行器、依赖、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一冻结二进制 `03b993959bf69d16b9c7739075df2ea8e0fb8f151aa6872a65d8c484a03d22dc` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-any-some-subquery-with-in-final-regression-macos-arm64.json) | 706 | 8 | 21 | 1 / failed |
| [`join/join.sql`](../compatibility/results/2026-11-15-any-some-join-final-regression-macos-arm64.json) | 172 | 8 | 0 | 1 / failed |

相对紧邻候选，subquery **10 条新增成功、0 条丢失成功、0 条新增失败**：第 746–753 行由 WHERE 聚合前置校验直接恢复，其中 749、751 同时需要 SOME/ANY 绑定；第 944、952 行由 SOME/ANY 接通既有 HAVING 分组列检查直接恢复，无级联收益。其余 8 条 SQL、expected、actual 逐字一致，分类为列数或通配符诊断 4、结果/元数据 1、二级索引写预算 1、`mo_ctl FLUSH` 1、UNION 解析 1。join 第 187–188 行共享 IN/NOT IN 保持成功，8 条失败及整个成功日志逐字一致。完整证据见[回归记录](mo-regression.md#2026-11-15-someany-量化比较与-wherehaving-聚合语义前置校验)和[机器审计](../compatibility/results/2026-11-15-any-some-final-audit-macos-arm64.json)。

两项新增及八项既有 IN 相关守护、REAL 各 **1 项**通过，`aggregate` **10/10**。覆盖 SOME/ANY 三态、空集、NOT、相关引用、prepare/execute、WHERE 聚合顺序及 HAVING 分组列。make build、fmt、inventory、diff check 和定向 Clippy 通过；inventory 为 **408 个代码文件、104476 物理行**。lib+predicate_subqueries+scalar_float+aggregate 的 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。完整 `predicate_subqueries` 未重跑，上一候选 **14 通过/3 失败**仅作历史边界保留。

`bounded_any_some_scalar_quantified_comparison_accepted=true`、`any_some_quantified_comparison_accepted=true` 仅指有界标量子范围，`where_aggregate_semantic_validation_accepted=true`、`having_group_column_semantics_subscope_accepted=true`；既有量化 IN 左操作数、epoch 时间数值比较、括号 IN、REAL 声明、DML IN、UNION 对齐、独立单列/行值 IN 和相关外层引用子范围保持接受。`row_valued_any_all_quantified_comparison_accepted=false`、`full_in_comparison_type_support=false`、`selected_official_files_accepted=false`、`full_dml_support=false`、`full_subquery_support=false`、`full_join_support=false`、`full_derived_table_support=false`、`full_real_type_semantics_accepted=false`、`full_wire_metadata_verified=false`。ALL、行值 ANY、完整量化类型系统、完整 HAVING/诊断、括号 UNION、CTAS 和其他 JOIN 类别保持缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（IN 量化左操作数形状与 epoch 时间数值比较对齐，`e085fa80…`）：固定 MO `plan/flatten_subquery.go::flattenSubquery` 拒绝左操作数中的任意 SubqueryRef，`generateRowComparison` 再逐列绑定等值比较；`plan/function/type_check.go::fixedTypeCastRule1` 将整数/DECIMAL 与 DATETIME/TIMESTAMP 对齐到 DECIMAL，`container/types/{datetime,timestamp}.go` 使用 Unix epoch 微秒。

`bind.rs` 在 IN 左右 schema 和列数绑定后，以 sqlparser 只读 visitor 检查左操作数的 Subquery/Exists/InSubquery，并按上述类型组合放行。`expr.rs::compare_epoch_temporal` 复用 `datetime::primary`、`timestamp::primary` 和 `decimal::{coerce,compare}`，整数按 DECIMAL64 范围转换，反向比较反转 Ordering。`engine/subquery.rs` 未改，哈希键不一致继续回退原 MARK 扫描；物化、OuterScope、事务 View、鉴权、取消和预算保持。无新依赖、执行器、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一冻结二进制 `e085fa8039fefc2dca85e3fe1883683380e1482e63fc448555ac2812085f94cc` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-in-comparison-subquery-with-in-final-regression-macos-arm64.json) | 696 | 18 | 21 | 1 / failed |
| [`join/join.sql`](../compatibility/results/2026-11-15-in-comparison-join-final-regression-macos-arm64.json) | 172 | 8 | 0 | 1 / failed |

相对紧邻候选，subquery **3 条新增成功、0 条丢失成功、0 条新增失败**：第 339 行由 epoch 时间数值行比较直接恢复，第 624、634 行由量化左操作数共同拒绝及 MO 诊断对齐直接恢复，无级联收益；其余 18 条 SQL、expected、actual 逐字一致，分类为其他表达式/子查询类型边界 4、诊断 10、结果/元数据 1、二级索引写预算 1、`mo_ctl FLUSH` 1、UNION 解析 1。join 第 187–188 行共享 IN/NOT IN 保持成功，8 条失败及整个成功日志逐字一致。完整证据见[回归记录](mo-regression.md#2026-11-15-in-量化左操作数形状与-epoch-时间数值比较对齐)和[机器审计](../compatibility/results/2026-11-15-in-comparison-final-audit-macos-arm64.json)。

两项新增及六项既有 IN 相关守护、REAL 各 **1 项**通过，覆盖形状拒绝、标量/行值、双向时间数值比较、NULL、哈希回退、括号 IN、相关 IN、UNION IN 和 DML IN。make build、fmt、inventory、diff check 和定向 Clippy 通过；inventory 为 **408 个代码文件、104162 物理行**。lib+predicate_subqueries+scalar_float 的 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。完整 `predicate_subqueries` 未重跑，上一候选 **14 通过/3 失败**仅作历史边界保留。

`quantified_in_left_operand_shape_accepted=true`、`in_epoch_temporal_numeric_comparison_accepted=true`、`nested_parenthesized_scalar_in_shape_accepted=true`，既有 REAL 声明、DML IN、UNION 对齐、独立单列/行值 IN 和相关外层引用子范围保持接受；`any_some_quantified_comparison_accepted=false`、`full_in_comparison_type_support=false`、`selected_official_files_accepted=false`、`full_dml_support=false`、`full_subquery_support=false`、`full_join_support=false`、`full_derived_table_support=false`、`full_real_type_semantics_accepted=false`、`full_wire_metadata_verified=false`。DATE/TIME/浮点组合、ANY/SOME/ALL、HAVING 与诊断、括号 UNION、CTAS 和其他 JOIN 类别保持缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（多层括号标量 IN/NOT IN 子查询形状归一，`bf843880…`）：固定 MO `mysql_sql.y::select_with_parens` 递归构造 `ParenSelect`，`col_tuple` 允许 IN 右侧使用 subquery，`base_binder.go::baseBindSubquery` 对 `ParenSelect` 与 `Select` 都进入子查询绑定。括号层数不改变 IN/NOT IN 成员语义。

sqlparser 0.53 `parser/mod.rs::parse_in` 只在 IN 左括号后直接看到 SELECT/WITH 时生成 `InSubquery`，额外括号会回退为单元素 `InList`。`sql.rs::normalize_parenthesized_in_subquery` 在现有 `Bind` visitor 中展开 Nested 链，仅在列表恰有一个 Subquery 时改写为 `InSubquery`，保留左表达式和 `negated`；普通括号值及多元素列表保持原形状。执行复用 `engine/subquery.rs` 的物化缓存、MARK 三态、独立单列/行值哈希、OuterScope、事务 View 与预算，未新增执行器、依赖、ABI、wire、spill 或格式变化，最大格式 v66。

最终同一冻结二进制 `bf8438801fac114d529a9a0ee4a8771ec59c77546206c2e645db3c2b0dd0f3e3` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-parenthesized-in-subquery-with-in-final-regression-macos-arm64.json) | 693 | 21 | 21 | 1 / failed |
| [`join/join.sql`](../compatibility/results/2026-11-15-parenthesized-in-join-final-regression-macos-arm64.json) | 172 | 8 | 0 | 1 / failed |

相对紧邻候选，subquery **6 条新增成功、0 条丢失成功、0 条新增失败**：第 1071、1072、1082、1083、1085、1086 行全部直接恢复，无级联收益；其余 21 条 SQL、expected、actual 逐字一致，分类为其他表达式/子查询类型边界 7、诊断 10、结果/元数据 1、二级索引写预算 1、`mo_ctl FLUSH` 1、UNION 解析 1。join 第 187–188 行共享 IN/NOT IN 保持成功，8 条失败及整个成功日志逐字一致。完整证据见[回归记录](mo-regression.md#2026-11-15-多层括号标量-innot-in-子查询形状归一)和[机器审计](../compatibility/results/2026-11-15-parenthesized-in-final-audit-macos-arm64.json)。

新增形状、相关 IN、UNION IN、独立单列哈希、独立行值 MARK、DML IN 和 REAL 各 **1 项**定向守护通过，覆盖独立/相关、IN/NOT IN、NULL、空集、多行右集、prepare/execute 及普通 IN 列表边界。make build、fmt、inventory、diff check 和定向 Clippy 通过；inventory 为 **408 个代码文件、104030 物理行**。lib+predicate_subqueries+scalar_float 的 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets`。完整 `predicate_subqueries` 未重跑，上一候选 **14 通过/3 失败**仅作历史边界保留。

`nested_parenthesized_scalar_in_shape_accepted=true`、`real_double_alias_subscope_accepted=true`、`real_column_declaration_accepted=true`、`real_float_display_declaration_accepted=true`，既有 DML IN、UNION 对齐、独立单列/行值 IN 和相关外层引用子范围保持接受；`nested_parenthesized_union_parser_accepted=false`、`selected_official_files_accepted=false`、`full_real_type_semantics_accepted=false`、`full_dml_support=false`、`full_subquery_support=false`、`full_join_support=false`、`full_derived_table_support=false`、`full_wire_metadata_verified=false`。第 553 行括号 UNION 解析、IN 比较类型扩展、ANY/SOME、HAVING 与诊断、1123/1124 和其他 JOIN 类别保持缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（REAL → DOUBLE 容器类型声明共同机制，`9fbf8c5d…`）：固定 MO `mysql_sql.y::column_type(REAL float_length_opt)` 生成 `FloatFamily`、`Width=64`、`MYSQL_TYPE_DOUBLE` 并保留显示参数；`type_check.go::fixedTypeCastRule1` 的 FLOAT64 规则是现有转换边界，本块没有扩展 IN 比较类型。

`schema.rs::float_declaration` 将原生 REAL 及带参数 real 声明接入现有 `Kind::Float` 和 `FloatDisplay`；`sql.rs` 将 real 加入 CREATE/ALTER 的浮点声明参数 sidecar，形状校验前恢复 AST。`numeric_cast.rs` 已有 `DataType::Real -> Kind::Float`，DOUBLE 写入、行值 IN 直接数值比较、哈希、UNION、视图及重开路径均保持原实现。无新 Cell/Kind、依赖、ABI、wire、spill 或存储格式变化，最大格式 v66。

最终同一冻结二进制 `9fbf8c5dd6fb834b0eec7c03db98815c1f795f1b26f515527cf41f6e83c34787` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-real-subquery-with-in-final-regression-macos-arm64.json) | 687 | 27 | 21 | 1 / failed |
| [`join/join.sql`](../compatibility/results/2026-11-15-real-join-final-regression-macos-arm64.json) | 172 | 8 | 0 | 1 / failed |

相对紧邻候选，subquery **12 条新增成功、0 条丢失成功、0 条新增失败**：第 290 行 REAL 建表直接成功，第 291–300、302 行共 11 条缺表级联恢复；其余 27 条 SQL、expected、actual 逐字一致，分类为其他表达式/子查询类型边界 13、诊断 10、结果/元数据 1、二级索引写预算 1、`mo_ctl FLUSH` 1、UNION 解析 1。join 第 187–188 行共享 IN/NOT IN 保持成功，8 条失败及整个成功日志逐字一致。完整证据见[回归记录](mo-regression.md#2026-11-15-real--double-容器类型声明共同机制)和[机器审计](../compatibility/results/2026-11-15-real-final-audit-macos-arm64.json)。

`scalar_float` **3 通过/0 失败/0 忽略**，覆盖普通 REAL、DOUBLE 元数据、MO 原行值 IN、REAL(M,D)、CAST、非法精度及持久重开；固定浮点守护 **1/1** 通过。release build、fmt、inventory、diff check 和定向 Clippy 通过；inventory 为 **408 个代码文件、103948 物理行**。lib+scalar_float 的 `-D warnings` 仅允许未改的 `sql.rs collapsible_if`；insert_function 目标另允许其既有 `unused_imports` 与 `approx_constant`，未运行 `--all-targets`。完整 `predicate_subqueries` 未重跑，上一候选 **14 通过/3 失败**仅作历史边界保留。

`real_double_alias_subscope_accepted=true`、`real_column_declaration_accepted=true`、`real_float_display_declaration_accepted=true`，既有 DML IN、UNION 对齐、独立单列/行值 IN 和相关外层引用子范围保持接受；`full_real_type_semantics_accepted=false`、`selected_official_files_accepted=false`、`full_dml_support=false`、`full_subquery_support=false`、`full_join_support=false`、`full_derived_table_support=false`、`full_wire_metadata_verified=false`。IN 比较类型扩展、ANY/SOME、双重括号、诊断和其他 JOIN 类别保持缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（UPDATE/DELETE IN/NOT IN 子查询共同机制，`e22f2639…`）：固定 MO `bind_update.go::bindUpdate` 与 `bind_delete.go::bindDelete` 将目标列和原 WHERE 组成 SELECT 后绑定，使写入谓词复用普通查询的子查询绑定与执行语义；`compile.go::compileMultiUpdate/compileDelete` 消费已绑定计划。Rust 保留行式 staged write，不移植计划树或向量算子。

`relation_bind.rs` 的 DML 专用 visitor 仅在外层 WHERE 放行 IN/NOT IN 子查询，目标表名/别名及 schema 复用现有 `OuterColumn` 映射。`write.rs` 在 prepare/execute 共用 selection 校验；`engine.rs` 在持久 prepare、临时目标、显式事务和自动提交路径注入同一 `engine/subquery.rs` 执行器。目标行先物化并释放 redb 扫描句柄，子查询自读与 staged write 使用调用方 View。独立条目保留单列/行值哈希缓存，相关条目按目标行重绑定，MARK 三态、事务 View、逐来源鉴权、取消及预算不变。SET、外层 EXISTS/标量子查询和其他写入形状保持原边界，最大格式 v66。

最终同一冻结二进制 `e22f2639407fb8cf327b5ec400bae9a13f49a4b8c304630e90026d46748b77c3` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-dml-in-subquery-with-in-final-regression-macos-arm64.json) | 675 | 39 | 21 | 1 / failed |
| [`join/join.sql`](../compatibility/results/2026-11-15-dml-in-join-final-regression-macos-arm64.json) | 172 | 8 | 0 | 1 / failed |

相对紧邻候选，subquery **4 条新增成功、0 条新增失败**：第 651、653 行 UPDATE/DELETE 直接成功，第 652、654 行结果级联恢复；其余 39 条 SQL、expected、actual 逐字一致，分类为 REAL 及缺表级联 12、其他表达式/子查询类型边界 13、诊断 10、结果/元数据 1、二级索引写预算 1、`mo_ctl FLUSH` 1、UNION 解析 1。join 第 187–188 行共享 IN/NOT IN 保持成功，8 条失败及整个成功日志逐字一致。完整证据见[回归记录](mo-regression.md#2026-11-15-updatedelete-innot-in-子查询共同机制)和[机器审计](../compatibility/results/2026-11-15-dml-in-final-audit-macos-arm64.json)。

新增 DML IN **2 项**、JOIN **9 项**和 relation binding **2 项**守护通过；完整 `predicate_subqueries` 为 **14 通过、3 失败**，实际失败为 `EXISTS(SELECT id FROM b UNION SELECT id FROM a)` 的 UNION 列数错误、INSERT SELECT 标量子查询及显式事务 SELECT EXISTS 的 `rows_v1` 嵌套打开。本块未扩围修复这些失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过；inventory 为 **408 个代码文件、103880 物理行**。定向检查使用 `-D warnings` 并仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets` 严格门禁。

`bounded_update_delete_in_subquery_subscope_accepted=true`，既有 UNION 对齐、独立单列/行值 IN 和相关外层引用子范围保持接受；`selected_official_files_accepted=false`、`full_dml_support=false`、`full_subquery_support=false`、`full_join_support=false`、`full_derived_table_support=false`、`full_wire_metadata_verified=false`。IN 比较类型扩展、ANY/SOME、REAL、诊断、双重括号标量 IN 和其他写入子查询形状保持缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。


Confirmed（UNION 分支共同类型对齐，`444a0177…`）：固定 MO `query_builder.go::buildUnion` 逐分支绑定并检查投影列数，以 `coalesce` 隐式转换规则逐列推导目标类型并插入 CAST，输出名取首分支；`utils.go::getUnionSelects` 展开括号分支。实际执行目录为 `pkg/sql/colexec/unionall`，`UnionAll.Call` 转发子批次，共同类型不在该算子中推导。

Rust 保留 `engine/derived_query.rs` 的递归行式 UNION，在分支 schema 和行已取得的现有边界上检查列数、推导共同 `Kind`、转换两分支值，再进入原 DISTINCT、ORDER/LIMIT 和子查询路径。相同类型与 NULL 直接对齐，文本/数值、整数/浮点和 DECIMAL 子范围复用既有 `string_cast`、`numeric_cast`、`decimal`；`sql.rs::bare_query` 展开括号 SELECT 并保留内部 ORDER/LIMIT。该改编对应当前 Rust 没有 MO 投影计划节点的行式物化边界，没有另起集合运算引擎，也未改 `engine/subquery.rs`、OuterScope、MARK 或单列/行值哈希。取消、事务 View、逐来源鉴权和资源预算保持，最大格式 v66。

最终同一冻结二进制 `444a0177ff74bf55433627cd18905e251246cb68b5599dc7098551045a2e23ac` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-union-subquery-with-in-final-regression-macos-arm64.json) | 671 | 43 | 21 | 1 / failed |
| [`join/join.sql`](../compatibility/results/2026-11-15-union-join-final-regression-macos-arm64.json) | 172 | 8 | 0 | 1 / failed |

相对紧邻候选，subquery **10 条新增成功、0 条新增失败**：原 11 条 UNION 类别中 9 条 TEXT 形状拒绝和 1 条括号 SELECT 分支拒绝转为成功，第 553 行双重括号解析边界保持。其余 43 条的 SQL、expected、actual 不变，分类为 REAL 及缺表级联 12、其他表达式/子查询类型边界 15、诊断 10、结果/元数据 3、二级索引写预算 1、`mo_ctl FLUSH` 1、UNION 解析 1。join 第 187–188 行共享单列 IN/NOT IN 保持成功，8 条失败及整个成功日志逐字一致。完整逐行证据见[回归记录](mo-regression.md#2026-11-15-union-分支共同类型对齐)和[机器审计](../compatibility/results/2026-11-15-union-final-audit-macos-arm64.json)。

新增 **2 项** UNION 窄测、相关 **2 项**、独立行值 **2 项**、单列 IN **3 项**、JOIN **9 项**及文本/权限守护通过；完整 `predicate_subqueries` 为 **12 通过、3 失败**，失败仍是未改的 EXISTS LIMIT/OFFSET 断言及两处写事务 redb 嵌套表句柄冲突。release build、fmt、inventory、定向库/测试 Clippy 和 diff check 通过；inventory 为 **408 个代码文件、103615 物理行**。定向检查使用 `-D warnings` 并仅允许未改的 `sql.rs collapsible_if`，未运行 `--all-targets` 严格门禁。

`bounded_union_branch_type_alignment_subscope_accepted=true`、`union_branch_column_count_check_accepted=true`、`parenthesized_select_union_branch_accepted=true`；既有独立单列/行值及相关子查询子范围保持接受。`full_union_support=false`、`correlated_union_general_accepted=false`、`nested_parenthesized_scalar_in_shape_accepted=false`、`selected_official_files_accepted=false`、`full_subquery_support=false`、`full_join_support=false`、`full_derived_table_support=false`、`full_wire_metadata_verified=false`。DECIMAL+浮点、混合有符号/无符号整数及其他未支持组合继续拒绝。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（相关子查询外层引用共同机制，`b1cc3765…`）：固定 MO `base_binder.go` 在本地绑定失败后沿 `BindContext.parent` 生成带 depth 的 `CorrColRef`，`flatten_subquery.go` 上提相关谓词并改写 SINGLE/MARK JOIN；`apply` 仅是 table-function 状态机。Rust 保留行式执行，在现有子查询缓存上增加 `OuterScope` 链，本地列优先，相关条目按当前外层行重绑定并执行，独立条目保留原缓存和 MARK/哈希路径，没有移植 MO 计划树或向量算子。

`context.rs` 保存外层列描述和当前行，`relation_bind.rs`、`join.rs`、`query.rs` 建立当前 SELECT 作用域，`bind.rs`/`expr.rs` 解析外层类型和值。嵌套引用标记经过的每个 frame，避免父级/祖级相关查询错误复用结果。派生表外层谓词可引用其输出，派生表内部屏蔽 ancestor scope，保持非 LATERAL；`having_binder.go` 对应的分组规则对外层列同样生效。原 4 MiB 物化/哈希、8 层、32 个子查询、一百万次比较、取消、事务 View 和逐来源鉴权保持，最大格式 v66。

最终同一冻结二进制 `b1cc37657205a4f7b414c88576d20b403c17260cce12672ecb380d8fdee301db` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-correlated-subquery-with-in-final-regression-macos-arm64.json) | 661 | 53 | 21 | 1 / failed |
| [`join/join.sql`](../compatibility/results/2026-11-15-correlated-join-final-regression-macos-arm64.json) | 172 | 8 | 0 | 1 / failed |

相对紧邻候选，subquery **59 条新增成功、0 条新增失败**：原 58 条相关拒绝有 **50 条转为成功、8 条进入既有 UNION 或双重括号标量 IN 类别**，另有 **9 条**原未限定外层名称错误通过；原相关剩余 8 条及原名称类别改归诊断的 6 条均不计收益。join 第 187–188 行共享单列 IN/NOT IN 保持成功，8 条失败及整个成功/失败日志与上一候选逐字一致。subquery 剩余 53 条为 REAL 及缺表级联 12、UNION 11、其他表达式/子查询类型边界 15、诊断 10、结果/元数据 3、二级索引写预算 1、`mo_ctl FLUSH` 1。完整逐行证据见[回归记录](mo-regression.md#2026-11-15-相关子查询外层引用共同机制)和[机器审计](../compatibility/results/2026-11-15-correlated-final-audit-macos-arm64.json)。

新增 **2 项**相关窄测、独立行值 **2 项**、单列 IN **3 项**及 JOIN **9 项**守护通过；完整 `predicate_subqueries` 为 **10 通过、3 失败**，失败仍是未改的 EXISTS LIMIT/OFFSET 断言及两处写事务 redb 嵌套表句柄冲突。release build、fmt、inventory、定向库/测试 Clippy 和 diff check 通过；inventory 为 **408 个代码文件、103268 物理行**。定向检查使用 `-D warnings` 并仅允许未改的 `sql.rs:900 collapsible_if`，未运行 `--all-targets` 严格门禁。

`bounded_correlated_outer_reference_subscope_accepted=true`、`correlated_outer_reference_accepted=true`；既有独立单列/行值子范围保持接受。`selected_official_files_accepted=false`、`full_subquery_support=false`、`full_join_support=false`、`full_derived_table_support=false`、`full_wire_metadata_verified=false`。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（独立行值 IN/NOT IN 共同机制，`72955c7c…`）：固定 MO `generateRowComparison("=")` 将行值等值展开为逐列 `=` 的 `AND`，IN/NOT IN 共用 MARK 谓词，NOT IN 对 MARK 结果取反；loopjoin 以 `hasTrue/hasNull` 保留三态。Rust 复用 `engine/subquery.rs` 的物化缓存和单列 MARK 路径，增加逐列求值、arity/类型绑定和复合键 `HashMap<Vec<aggregate::Key>, Vec<usize>>`，没有移植 MO 计划树、向量算子或 table-function APPLY。

行值比较中任一列确定不等即为 FALSE，即使其他列为 NULL；没有确定不等且至少一个比较 UNKNOWN 时整行为 UNKNOWN。非空可哈希行进入复合键 bucket，含 NULL 右行保留位置作残差复验，桶内和残差仍调用原 `expr::compare`。左行含 NULL、左键不兼容或任一非空右值不具备一致键表示时回退原扫描与比较预算。单列 typed-key、null-only 和 `has_null` 快路径保持；4 MiB 物化/哈希累计限制、取消、事务 View 和逐来源鉴权不变，最大格式 v66。

最终同一冻结二进制 `72955c7ca218a62cacd8cfa7fdbc6478159a3833becac3395e6763a815b4628a` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-row-in-subquery-with-in-final-regression-macos-arm64.json) | 602 | 112 | 21 | 1 / failed |
| [`join/join.sql`](../compatibility/results/2026-11-15-row-in-join-final-regression-macos-arm64.json) | 172 | 8 | 0 | 1 / failed |

相对紧邻候选，subquery 原 63 条行值拒绝有 **36 条转为成功、27 条进入其他既有失败类别、0 条新增失败**；27 条未通过案例不计收益。join 第 187–188 行共享单列 IN/NOT IN 保持成功，8 条失败的行号、SQL、expected、actual 以及成功日志均与上一候选一致。subquery 剩余 112 条为相关外层引用 58、名称绑定 15、REAL 及缺表级联 12、UNION 9、其他表达式/类型边界 9、诊断 4、结果/元数据 3、二级索引写预算 1、`mo_ctl FLUSH` 1。完整逐行证据见[回归记录](mo-regression.md#2026-11-15-独立行值-innot-in-共同机制)和[机器审计](../compatibility/results/2026-11-15-row-in-final-audit-macos-arm64.json)。

新增 **2 项**行值窄测、单列 IN **3 项**及 JOIN **9 项**守护通过；完整 `predicate_subqueries` 为 **8 通过、3 失败**，失败仍是未改的 EXISTS LIMIT/OFFSET 断言及两处写事务 redb 嵌套表句柄冲突。release build、fmt、inventory、定向库/测试 Clippy 和 diff check 通过；inventory 为 **408 个代码文件、102756 物理行**。严格 `-D warnings` 未重跑，定向 Clippy 仅允许未改的 `sql.rs:900 collapsible_if`。

`bounded_independent_row_valued_in_mark_hash_subscope_accepted=true`；`correlated_outer_reference_accepted=false`、`selected_official_files_accepted=false`、`full_subquery_support=false`、`full_join_support=false`、`full_derived_table_support=false`、`full_wire_metadata_verified=false`。两份结果不加总，rightjoin/fullouterjoin 未重跑。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（独立单列 IN/NOT IN 子查询有界哈希 MARK Probe，`52fa6603…`）：固定 MO `flatten_subquery.go` 将子查询 IN/NOT IN 改写为 MARK JOIN；hashjoin/loopjoin 的 Build/Probe、SEMI/ANTI 短路和空 build 仅作执行参照，`join_order.go::pushdownSemiAntiJoins` 是节点放置优化。Rust 保留行式执行，在 `engine/subquery.rs` 的既有每查询物化缓存上建立一次标准库 `HashMap<aggregate::Key, Vec<usize>>`，`expr.rs` 只接左值和否定标志，没有移植 MO 向量 MARK JOIN、消息板或 spill。

非空键进入 bucket，`has_null` 单独记录；空集返回确定结果，匹配优先于 NULL，未命中且右集含 NULL 返回 UNKNOWN，null-only 右集直接返回 UNKNOWN。桶内仍调用原 `expr::compare` 复验。整数统一有符号/非负无符号键，有限浮点复用正负零归一，文本、二进制和同表示时间类型使用 typed key；DECIMAL、JSON、向量、非有限浮点、混合运行时键及不兼容左值保留原逐行路径和比较预算。哈希构建另有 4 MiB 累计估算上限并逐行检查取消，原物化、深度、数量、事务 View 和逐来源鉴权不变。

最终同一冻结二进制 `52fa6603a5373f3d9a153f54900bd97e80fafa68d2249bf8cbd467f69063f369` 串行回放两份未改官方原文件，均为 0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | 官方忽略 | tester / 文件状态 |
|---|---:|---:|---:|---|
| [`join/join.sql`](../compatibility/results/2026-11-15-in-mark-join-final-regression-macos-arm64.json) | 172 | 8 | 0 | 1 / failed |
| [`subquery/subquery-with-in.sql`](../compatibility/results/2026-11-15-in-mark-subquery-with-in-final-regression-macos-arm64.json) | 566 | 148 | 21 | 1 / failed |

两份均无未报告、上游跳过、超时、结果解析诊断或基础设施错误。join 原第 187–188 行 IN/NOT IN 已进入成功日志第 155–156 行；其余 8 条仍是数值除法 INSERT 及级联、完整 `mo_indexes` 通配、CTAS LIMIT 及缺表级联，SQL、expected、actual 与上一候选一致。subquery 剩余失败逐行分为行值、相关引用、名称绑定、UNION、表达式/类型、诊断和结果差异等类别，当前没有子查询比较预算失败。与 11 月 13 日历史日志相比成功 SQL 多重集新增 13、丢失 0；该对照跨多个交付块，不归因于本块。详见[回归记录](mo-regression.md#2026-11-15-独立单列-innot-in-子查询有界哈希-mark-probe)和[机器审计](../compatibility/results/2026-11-15-in-mark-final-audit-macos-arm64.json)。

新增 **3 项** IN 窄测及既有 **9 项** JOIN 守护通过；完整 `predicate_subqueries` 为 **6 通过、3 失败**，失败是未改的 EXISTS LIMIT/OFFSET 断言及两处写事务 redb 嵌套表句柄冲突，本块未扩围修复。release build、fmt、inventory、定向库/测试 Clippy 和 diff check 通过；inventory 为 **408 个代码文件、102466 物理行**。严格 `-D warnings` 未重跑，定向 Clippy 仅允许未改的 `sql.rs:900 collapsible_if`。

`bounded_independent_single_column_in_mark_hash_subscope_accepted=true`；`selected_official_files_accepted=false`、`full_subquery_support=false`、`full_join_support=false`、`full_derived_table_support=false`、`full_wire_metadata_verified=false`。两份结果不加总，级联失败不算独立收益；JOIN 哈希与绑定未改，rightjoin/fullouterjoin 未在本候选重跑。相关/行值/多列子查询、通用 UNION、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复保持缺口。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（JOIN 等值哈希候选工作路径，`85e5a953…`）：固定 MO `operator.go::extraJoinConditions/constructHashJoin`、`hashbuild` 与 `hashjoin` 的等值键、残差复验、外连接顺序和 FULL 匹配位图已核对。Rust 在现有 `join.rs` Node 树以标准库 `HashMap` 和既有 typed `aggregate::Key` 实现有界 Build/Probe，保留行式执行，没有移植 MO 向量算子、消息板或 spill 协议。

仅 AND 下可证明同键表示的跨侧直接列等值进入哈希路径。RIGHT 建左探右，其余建右探左，bucket 保持原始行序；NULL 键跳过，完整 ON 对每个候选复验。混合数值、DECIMAL、BOOL、JSON、向量、不同精度时间及其他不安全共键表达式保留嵌套循环。哈希构建有 4 MiB 估算预算，实际 bucket 候选继续受一百万对和 128 MiB 候选处理字节限制，中间结果与取消边界不变。

最终同一冻结二进制 `85e5a9534891e7d49dfb0cbdd98713748ae9cd8be1ea0677bfae81b7162a15aa` 串行回放三份未改官方原文件，均为 0 官方忽略、0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | tester / 文件状态 |
|---|---:|---:|---|
| [`join/fullouterjoin.sql`](../compatibility/results/2026-11-15-join-hash-fullouterjoin-final-regression-macos-arm64.json) | 90 | 0 | 0 / passed |
| [`join/join.sql`](../compatibility/results/2026-11-15-join-hash-join-final-regression-macos-arm64.json) | 170 | 10 | 1 / failed |
| [`join/rightjoin.sql`](../compatibility/results/2026-11-15-join-hash-rightjoin-final-regression-macos-arm64.json) | 16 | 0 | 0 / passed |

fullouterjoin 原第 109 行及 join 原第 185–186 行已进入成功日志；fullouterjoin 与 rightjoin 整文件零忽略严格完整通过。join 剩余 10 条为数值除法 INSERT 及级联、子查询比较预算、完整 `mo_indexes` 通配、CTAS LIMIT 及缺表级联，SQL、期望和实际结果均与上一候选相同。逐行证据见[回归记录](mo-regression.md#2026-11-15-join-等值哈希候选工作路径)和[机器审计](../compatibility/results/2026-11-15-join-hash-final-audit-macos-arm64.json)。

最终 **9 项 Rust 守护通过、0 失败、0 忽略**，release build、fmt、inventory、定向 Clippy 和 diff check 通过；inventory 为 **408 个代码文件、102206 物理行**。严格库 Clippy 仍只在未改的 `sql.rs:900 collapsible_if` 失败。

`bounded_equi_hash_join_subscope_accepted=true`、`fullouterjoin_official_file_strict_accepted=true`、`rightjoin_official_file_strict_accepted=true`；`selected_official_files_accepted=false`、`full_join_support=false`、`full_derived_table_support=false`、`full_wire_metadata_verified=false`。三份结果不加总，leftjoin 和 from-subquery 未在本候选重跑。一般大结果、spill、NestedJoin alias、LATERAL/相关派生表、多来源持久视图、通用 EXPLAIN、子查询预算、CTAS、完整 mo_indexes 通配列及其他表达式类别保留。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/resources/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（DROP/ADD PRIMARY 原子主键替换，`96ed07b1…`）：固定 MO `pkg/sql/plan/build_alter_add_primarykey.go` 的 `DropPrimaryKey/AddPrimaryKey` 顺序改写目标表定义，`pkg/sql/compile/alter.go` 在 copy 前检查 NULL 和重复键；`pkg/sql/plan/build_alter_add_column.go::handleDropColumnWithPrimaryKey` 只移除被删主键成员，并在剩一列时保留单列主键。Rust 复用 sqlparser、现有 redb 单写事务、类型化行键和 `indexes::prepare_reshape`，以同事务预检和提交替代 MO copy pipeline，没有新增依赖或 ALTER 框架。

当前仅接受有序操作对 `ALTER TABLE ... DROP PRIMARY KEY, ADD PRIMARY KEY (...)`。单独 ADD 的 1068 多主键诊断保持不变，无主键表的替换返回 1091；旧行 NULL/重复新键在写入前拒绝。目录、行键和二级索引原子切换，SHOW 与 mo_indexes 从同一 `Schema.primary` 投影。DROP COLUMN 删除复合主键成员时保留并重映射剩余主键，剩余键重复则整条失败；全部主键成员删除后沿用原伪行键。最大存储格式保持 v66，复用既有 v65 主键编码和伪行键，reader gate 未改。

最终同一冻结二进制 `96ed07b14ebf65c4ce62526e61a84defa88fd0e7bb7bef20a00b0f9a47a56af5` 串行回放四份未改官方原文件，均为 0 官方忽略、0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | tester / 文件状态 |
|---|---:|---:|---|
| [`ddl/secondary_index_alter.sql`](../compatibility/results/2026-11-14-primary-replacement-secondary-alter-final-regression-macos-arm64.json) | 58 | 0 | 0 / passed |
| [`ddl/primary_key_transfer.sql`](../compatibility/results/2026-11-14-primary-replacement-primary-transfer-final-regression-macos-arm64.json) | 33 | 0 | 0 / passed |
| [`ddl/secondary_index_create.sql`](../compatibility/results/2026-11-14-primary-replacement-secondary-create-final-regression-macos-arm64.json) | 66 | 0 | 0 / passed |
| [`ddl/index_metadata.sql`](../compatibility/results/2026-11-14-primary-replacement-index-metadata-final-regression-macos-arm64.json) | 86 | 3 | 1 / failed |

前三份整文件零忽略严格完整通过；index_metadata 的三条剩余失败仍是 FULLTEXT 及其 statistics/DROP 级联。最终 **17 项 Rust 集成守护和 1 项故障恢复矩阵通过**，另有 1 个 v58 reader 条件测试未运行。release build、fmt、inventory 和 diff check 通过，inventory 为 **408 个代码文件、101079 物理行**。严格 Clippy 在本块未改的 `sql.rs:900` 与 `string_functions.rs` 测试模块布局上报错，未为通过检查夹带无关清理。

`atomic_primary_replacement_subscope_accepted=true`、`composite_primary_member_drop_subscope_accepted=true`、`secondary_index_alter_official_file_strict_accepted=true`；`selected_official_files_accepted=false`，完整 ALTER、主键/索引 DDL 和系统目录未验收。create_index 与 join 本块未重跑，不更新其上一候选计数；四份结果不加总，SHOW/目录级联不算独立收益。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。[逐行证据与审计](../compatibility/results/2026-11-14-primary-replacement-final-audit-macos-arm64.json)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（索引选项共同绑定：COMMENT / USING BTREE，`3785ef0b…`）：固定 MO `pkg/sql/parsers/tree/create.go` 的 `Index/IndexOption/KeyType`、`pkg/sql/plan/build_ddl.go::buildRegularSecondaryIndexDef`、`pkg/sql/compile/util.go::genInsertMOIndexesSql` 和 `pkg/sql/plan/build_show_util.go::ConstructCreateTableSQL` 已核对。Rust 针对 sqlparser 0.53 未保存 trailing COMMENT/USING 及普通表内 INDEX 选项的 AST 缺口，用词法 sidecar 保留真实值，经 Command 和 `schema::index_definitions` 写入现有 `Schema.indexes`，没有另建目录或类型系统。

CREATE INDEX、表内 INDEX/UNIQUE 和单操作 ALTER ADD 共用该绑定。`mo_indexes.algo/comment`、statistics 的 `INDEX_TYPE/INDEX_COMMENT`、SHOW INDEX 的 `Index_type/Index_comment` 及 SHOW CREATE 复用同一元数据；statistics 的普通 `COMMENT` 仍为空，隐藏 alias 不进入 statistics。索引 COMMENT 与 `Field.comment` 的列 COMMENT 分离，最多 2048 个 Unicode 字符并支持安全转义及 DDL 重放；USING BTREE 统一为小写 `btree`，未声明算法为空，HASH/其他算法、PRIMARY KEY COMMENT 和未知选项明确拒绝。

最终同一冻结二进制 `3785ef0b4a2dbc0968fef4daf6453e772fa54cacaab5fd68741083c1518ad227` 串行回放六份未改官方原文件，均为 0 官方忽略、0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | tester / 文件状态 |
|---|---:|---:|---|
| `ddl/index_metadata.sql` | 86 | 3 | 1 / failed |
| `ddl/create_index.sql` | 98 | 5 | 1 / failed |
| `ddl/secondary_index_create.sql` | 66 | 0 | 0 / passed |
| `ddl/secondary_index_alter.sql` | 54 | 4 | 1 / failed |
| `ddl/primary_key_transfer.sql` | 33 | 0 | 0 / passed |
| `join/join.sql` | 166 | 14 | 1 / failed |

只有 `secondary_index_create.sql` 和 `primary_key_transfer.sql` 在本范围整文件零忽略严格完整通过。最终 **41 项 Rust 通过、3 项旧 reader 条件测试未运行**，release build、严格 Clippy、fmt、inventory 和 diff check 通过；inventory **408 个代码文件、100781 物理行**。Index JSON 的 `algorithm/comment` 可缺省，旧目录按空值读取，最大格式保持 **v66**，行键、对象 ID 和 v65/v66 reader gate 不变；全部旧 reader、真实断电及在线迁移验证未执行。

`index_options_common_binding_subscope_accepted=true`、`index_comment_binding_subscope_accepted=true`、`using_btree_index_option_subscope_accepted=true`、`index_option_catalog_show_projection_subscope_accepted=true`；`selected_official_files_accepted=false`，完整索引选项和完整 mo_catalog/mo_columns/mo_indexes/information_schema/statistics 未验收。剩余失败为 FULLTEXT 及级联、会话变量/PREPARE、多操作 ALTER 和既有 JOIN/CTAS/预算类别，逐行见[回归记录](mo-regression.md#2026-11-14-索引选项共同绑定comment--using-btree)与[最终审计](../compatibility/results/2026-11-14-index-options-final-audit-macos-arm64.json)。六份结果不加总，级联失败不推算独立收益或完成率。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（持久数字关系 ID + mo_catalog 系统表 JOIN，`e5bf08f4…`）：固定 MO `pkg/catalog/types.go`、`tuplesGen.go` 使用 `uint64` 对象 ID 和保留 ID，`pkg/sql/compile/util.go::genInsertMOIndexesSql`、`ddl.go::Scope.doCreateIndex` 填充索引目录。Rust 在事务内为数据库、关系、主键和二级索引分配持久 ID，打开引擎时校验并回填旧目录；ID 与现有 Schema/Index 同属一个持久来源，没有另建目录副本。首个新 ID 为 101，删表重建取得新关系 ID，DDL 回滚沿用同事务原子性。

`mo_indexes` 现有固定 15 列，`mo_tables` 和 `mo_columns` 分别提供有界 6/8 个真实字段；三者可按数字关系 ID JOIN，逐来源授权并复用同一事务 View。固定 MO `pkg/util/sysview/predefined.go::InformationSchemaStatisticsDDL` 的 18 列有界 statistics 复用相同索引投影，跳过隐藏 alias，保留真实组成列顺序和非空属性。statistics 只看调用方 account，已有物理同名表保持优先级和原授权。单表完整 `SELECT *`、目录写入及持久视图 JOIN 的拒绝边界不变。

最终同一冻结二进制 `e5bf08f40fa775df7f6a37cb30e371f22d99cd48a638d85dd3194407e236a85d` 串行回放六份未改官方原文件，均为 0 官方忽略、0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | tester / 文件状态 |
|---|---:|---:|---|
| `ddl/index_metadata.sql` | 71 | 18 | 1 / failed |
| `ddl/secondary_index_create.sql` | 62 | 4 | 1 / failed |
| `ddl/secondary_index_alter.sql` | 54 | 4 | 1 / failed |
| `ddl/create_index.sql` | 82 | 21 | 1 / failed |
| `ddl/primary_key_transfer.sql` | 33 | 0 | 0 / passed |
| `join/join.sql` | 166 | 14 | 1 / failed |

只有 `primary_key_transfer.sql` 整文件零忽略严格完整通过。最终 **36 项 Rust 通过、3 项旧 reader 条件测试未运行**，release build、严格 Clippy、fmt、inventory 和 diff check 通过；inventory **407 个代码文件、100168 物理行**。最大格式保持 **v66**，新增 `database_ids_v1`、高水位键和可缺省 ID，不改变行键或 v65/v66 reader gate；全部旧 reader、真实断电及在线迁移验证未执行。

`persistent_numeric_object_ids_subscope_accepted=true`、`system_catalog_join_subscope_accepted=true`、`information_schema_statistics_subscope_accepted=true`；`selected_official_files_accepted=false`，完整 mo_catalog/mo_columns/mo_indexes/information_schema/statistics 未验收。剩余失败涉及 COMMENT、USING BTREE、FULLTEXT、多操作 ALTER、会话变量/PREPARE、重复索引诊断及既有 JOIN/预算类别，逐行见[回归记录](mo-regression.md#2026-11-14-持久数字关系-id--mo_catalog-系统表-join)与[最终审计](../compatibility/results/2026-11-14-object-ids-final-audit-macos-arm64.json)。六份结果不加总，级联失败不推算独立收益或完成率。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（`mo_indexes` 单来源只读虚拟目录，`2ffe59aa…`）：固定 MO `pkg/frontend/predefined.go` 定义 15 列目录，`pkg/sql/compile/util.go::genInsertMOIndexesSql` 按索引组成列生成目录行，`pkg/sql/plan/build_ddl.go` 与 `pkg/catalog/secondary_index_utils.go` 定义普通二级索引的隐藏主键 alias。Rust 复用同一 redb 事务 View 中现有的 `Schema.primary/indexes` 实时投影 `mo_catalog.mo_indexes`，没有第二份可漂移的持久目录。

当前 schema 暴露 `name,type,algo,algo_table_type,algo_params,is_visible,hidden,comment,column_name,ordinal_position,options,index_table_name` 12 个真实可表示字段，覆盖 PRIMARY、UNIQUE、MULTIPLE 及声明列序。普通索引未包含主键时追加 `__mo_alias_<pk>`，复合主键和无主键分别使用 `__mo_alias___mo_cpkey_col`、`__mo_alias___mo_fake_pk_col`；唯一索引不追加。目录遵循活动租户、扫描预算、取消和事务 View，DDL 读己之写、回滚及重启沿用同一来源。

最终同一冻结二进制 `2ffe59aa593554d284404c9d7c806f920ba449484d02a0b605e79fba7e38be90` 串行回放六份未改官方原文件，均为 0 官方忽略、0 异常、0 未执行，`metadata_compared=true`：

| 官方原文件 | 成功 | 失败 | tester / 文件状态 |
|---|---:|---:|---|
| `ddl/secondary_index_create.sql` | 62 | 4 | 1 / failed |
| `ddl/secondary_index_alter.sql` | 54 | 4 | 1 / failed |
| `ddl/create_index.sql` | 82 | 21 | 1 / failed |
| `ddl/index_metadata.sql` | 46 | 43 | 1 / failed |
| `ddl/primary_key_transfer.sql` | 33 | 0 | 0 / passed |
| `join/join.sql` | 166 | 14 | 1 / failed |

只有 `primary_key_transfer.sql` 整文件零忽略严格完整通过。最终 **10 项 Rust、0 失败、0 忽略**，覆盖目录行、隐藏主键 alias、复合主键、租户隔离、事务读己之写/回滚、重启、授权与 DDL/DML 回归。release build、严格库及本块测试 Clippy、fmt、inventory、diff check 通过；inventory **406 个代码文件、99241 物理行**。

普通目录 SELECT 不升级存储格式。首次对 `mo_indexes` 持久化表级授权时，系统在同一事务初始化既有 v58 二级索引元数据并升至 **v66**，使旧 reader 的版本校验覆盖新授权目标；v65 主键行键及最低格式不变。开发期授权后重启曾暴露缺少 v58 元数据表，已在写 v66 前复用 `indexes::initialize` 修正并由最终 10 项守护覆盖。

`mo_indexes_single_source_subscope_accepted=true`、`selected_official_files_accepted=false`、`full_mo_indexes_catalog_accepted=false`。数字 `id/table_id/database_id` 未加入 schema，系统表 JOIN、通配 `SELECT *` 和写入继续拒绝；`index_table_name` 因 Rust 没有可查询的 MO 隐藏二级索引表而返回 NULL。剩余失败涉及 USING BTREE、多操作 ALTER、索引 COMMENT、会话变量/PREPARE、`information_schema.statistics`、FULLTEXT 及既有 JOIN/预算类别，逐行见[回归记录](mo-regression.md#2026-11-14-mo_indexes-单来源只读虚拟目录)与[最终审计](../compatibility/results/2026-11-14-mo-indexes-final-audit-macos-arm64.json)。六份结果不加总，级联失败不推算独立收益或完成率。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方 case/result/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（VARCHAR/复合主键与索引 DDL 有界共同机制，`38787818…`）：固定 MO `build_ddl.go` 的 `PrimaryKeyIndex/KeyParts` 语义已核对。Rust 的 CREATE/ALTER 复用同一主键列绑定、写入、二级索引和目录路径，支持 VARCHAR、浮点、DECIMAL、BINARY 及复合主键，保留列声明顺序、非空、唯一性、UPDATE 和 SHOW 语义。旧单列数值主键保持旧行键；扩展主键使用无哈希、无歧义的类型化行键，最低格式升至 v65。另支持 `ADD CONSTRAINT PRIMARY KEY`、列级 `UNIQUE KEY` 和固定 MO 的 1068/42000 多主键诊断。

最终同一冻结二进制 `38787818428710b4515e1611e0bc779f3ec7324ab60b76a79e00e11f20ef9e59` 串行回放八份主键/索引 DDL 和 `subquery/from-subquery.sql`、`join/join.sql`、`join/leftjoin.sql`，全部 0 官方忽略、0 异常、0 未执行，`metadata_compared=true`。仅 `ddl/primary_key_transfer.sql` 以 **33 成功/0 失败** 整文件严格完整通过；其余十份仍有失败，逐文件计数和 226 条剩余失败分类见[回归记录](mo-regression.md#2026-11-14-varchar复合主键与索引-ddl-共同机制)及[最终审计](../compatibility/results/2026-11-14-primary-ddl-final-audit-macos-arm64.json)。缺表级联未计作独立修复收益。

最终 **10 项 Rust、0 失败、0 忽略**，覆盖主键 DDL/DML、目录、重启、v65 reader、二级索引及 ALTER 故障/崩溃恢复。release build、严格库及本块测试 Clippy、fmt、inventory、diff check 通过；inventory **406 个代码文件、98922 物理行**。无新依赖或 ABI 变化，官方 case/result/tester/comparator 未改。

`varchar_and_composite_primary_key_subscope_accepted=true`、`selected_official_files_accepted=false`、`full_primary_key_index_ddl_accepted=false`。`mo_indexes` 虚拟目录、索引 COMMENT、DROP PRIMARY、多操作 ALTER、外部表和 UUID 仍未实现，视图 nullability 未随 ALTER ADD PRIMARY 同步。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，完整 wire 未核，未清理 target，未触碰现有 MO 容器或数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（非 LATERAL 派生来源 JOIN 共同机制，`adbc4015…`）：对照固定 MO `pkg/sql/plan/query_builder.go` 的 `buildTable`、`addBinding` 和 `buildJoinTable`，普通表与派生查询现在共用有界 JOIN/逗号来源绑定、准备和物化。各派生输入独立生成输出 schema 并应用列别名，合并当前可见来源后绑定 ON；无别名输入使用空限定名，只参与非限定列绑定和通配展开。实现复用 sqlparser 0.53、同一事务 View、逐对象权限、取消和连接预算，以派生执行回调保持 `engine` 与 `join` 无环。

最终同一冻结二进制 `adbc4015ef58b7495726f65ea70764f3b123b1cee9ae5ec33a92885de25a28de` 串行回放五份未改官方原文件：`subquery/from-subquery.sql` **57 成功/18 失败**，`join/join.sql` **161/19**，`join/leftjoin.sql` **47/21**，`join/rightjoin.sql` **16/0**，`join/fullouterjoin.sql` **74/16**；五份均为 0 官方忽略、0 异常、0 未执行，`metadata_compared=true`。只有 rightjoin 整文件严格完整通过，五文件合范围 **355 成功/74 失败**，未整体验收。成功日志直接确认无别名派生逗号连接、LEFT JOIN 的 DISTINCT 派生右来源，以及含 FULL JOIN 的派生聚合来源。

最终 **24 项 Rust、0 失败、0 忽略**，覆盖四种 ON 连接、逗号来源、列别名、无别名绑定、表函数混合、INSERT SELECT、双参数准备/执行、权限撤权、视图、事务读己之写/回滚、深度和预算。release build、严格库 Clippy、fmt、inventory 和 diff check 通过；inventory **405 个代码文件、98197 物理行**。官方 case/result、既有 tester 补丁及比较器未由本块修改，无新依赖、ABI、持久格式或部署变化。

`derived_join_subscope_accepted=true`、`selected_official_files_accepted=false`。74 条剩余失败逐行归类为主键及其缺表级联、CTAS/EXPLAIN、USING/NATURAL、括号连接来源、mo_ctl、表达式及既有候选对预算；这些类别不表示预计修复收益。LATERAL/相关派生表、混用逗号与 JOIN、多来源持久视图和通用 spill 仍未实现，完整 wire 未核。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未清理 target，未触碰现有 MO 容器或数据。[最终审计](../compatibility/results/2026-11-14-derived-join-final-audit-macos-arm64.json)；[逐文件记录](mo-regression.md#2026-11-14-非-lateral-派生来源-join-共同机制)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（UTF8MB4 声明与 charset errors 原文件，`3a63a2db…`）：旧二进制 `af3e9590…` 的未改 `charset_collation/charset_collation_errors.sql` 基线为 **31 成功/127 失败/0 官方忽略/0 异常**。中间候选 `b17d0d85…` 达到 158/0/0/0 后，补重新持久视图的 `COLLATE` 拒绝门闩；最终只在同一冻结二进制 `3a63a2db7a71334a9cbad67b4e8789d7074fb96a5d39a5d0a90c389442c0e3c5` 上验收，结果为 **158 成功/0 失败/0 官方忽略/0 异常/0 未执行**，tester exit 0。未报告、上游跳过、超时、解析诊断和基础设施错误均为 0，`metadata_compared=true`。这是原 34 新增的**零忽略严格完整 1 份**。

用户可见变化：表级 `CHARACTER SET utf8mb4`、`COLLATE utf8mb4_bin` 和 `COLLATE utf8mb4_general_ci` 经 token 规范化进入真实 AST，并由 schema 白名单验证；文本表达式可使用上述两种 `COLLATE`。现有 UTF-8 存储与字节比较符合固定 MO 本文件的结果，无需新增持久排序规则状态。直接 SELECT 缺表时返回 `SQL parser error: table "…" does not exist`，DROP/INSERT 的既有缺表诊断保持。其他字符集/排序规则、非文本 COLLATE、列级字符集或排序规则声明，以及含新 COLLATE 的持久视图均明确拒绝。

最终 **1 项 Rust、0 失败、0 忽略**，覆盖普通及字符集 CREATE TABLE、声明白名单、Unicode 长度、查询 COLLATE、BINARY 语法错误、缺表诊断和持久视图门闩；release build、严格库 Clippy、fmt、inventory 和 diff check 通过，inventory **405 个代码文件、97929 物理行**。官方 case/result 联合摘要为 `deaf9f70…`，独立 SHA256 分别为 `d044e896…`、`630ee47a…`；tester diff/classes/JAR 哈希与基线一致，未修改官方输入、tester 或比较器。

`accepted_charset_collation_errors_file=true`、`selected_scope_accepted=true`、`strict_complete=true` 仅指该文件；原 34 本次执行 1 份、新增严格完整 1 份、另 33 份未执行，其余 **1008** 份 case 未执行且包含这 33 份，不相加。`string_expansion_stage_accepted=false`、`full_collation_support=false`、`full_wire_metadata_verified=false`。旧 `local_sql` 守护的 LIMIT/OFFSET 拒绝断言失败已留档，未修改该已交付能力。未跑 make check、1009、历史长清单或其他已交付 SQL 子块。无新依赖、ABI、持久格式或部署变化，未清理 target，未触碰现有 MO 容器或数据。[基线](../compatibility/results/2026-11-14-charset-collation-errors-baseline-regression-macos-arm64.json)；[中间候选](../compatibility/results/2026-11-14-charset-collation-errors-candidate-regression-macos-arm64.json)；[最终回归](../compatibility/results/2026-11-14-charset-collation-errors-final-regression-macos-arm64.json)；[机器审计](../compatibility/results/2026-11-14-charset-collation-errors-final-audit-macos-arm64.json)；[逐文件记录](mo-regression.md#2026-11-14-utf8mb4-声明与-charset-errors-原文件)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（SPACE 原文件 tester 块，`af3e9590…`）：当前已交付 FIND_IN_SET 候选的未改 `function/func_string_space.test` 基线为 **55 成功/0 失败/2 官方忽略/0 异常**。产品与测试源码无需改动；最终在同一冻结二进制 `af3e95903bdcd839904cfae212010082ce11e789cd2f34b78db07e6ef8a7bb9e` 完整回放该原文件，结果仍为 **55 成功/0 失败/2 官方忽略/0 异常/0 未执行**，tester exit 0。未报告、上游跳过、超时、解析诊断和基础设施错误均为 0。这是原 34 新增的**含 2 条上游忽略的官方 tester 通过**，零忽略严格完整为 false。

现有 SPACE 复用精确数值计数、结果预算、字符串拼接、列转换和表达式执行，覆盖原 case 的非忽略标量、NULL、极值、INSERT SELECT、HAVING、WHERE、JOIN ON、DISTINCT、中文和 TO_DATE 组合。没有新增用户可见执行语义、依赖、ABI、持久格式或部署变化；本块只新增该官方文件的分类验收。

最终 **7 项 Rust、0 失败、0 忽略**，覆盖数值计数、边界、列写入、预处理、谓词及组合表达式；release build、严格库 Clippy、fmt、inventory 和 diff check 通过，inventory **404 个代码文件、97682 物理行**。官方 case/result 联合摘要为 `2a6e7e46…`，独立 SHA256 分别为 `29631cfe…`、`9efba86e…`；tester diff/classes/JAR 哈希与基线一致，未修改官方输入、tester 或比较器。

`accepted_space_file=true`、`selected_scope_tester_passed=true` 仅指该文件 tester 结果；`selected_scope_accepted=false`、`strict_complete=false`。两条忽略是 `-- @bvt:issue#3743` 块中的 `SPACE(18446744073709551616)` 和 `SPACE(18446744073709551617)`。原 34 本次执行 1 份、新增含忽略 tester 通过 1 份、新增严格完整 0 份、另 33 份未执行；其余 **1008** 份 case 未执行且包含这 33 份，不相加。`string_expansion_stage_accepted=false`、`full_wire_metadata_verified=false`。未跑 make check、1009、历史长清单、已交付其他 SQL 子块或全仓 Go race/vet，未清理 target，未触碰现有 MO 容器或数据。[基线](../compatibility/results/2026-11-14-string-space-baseline-regression-macos-arm64.json)；[最终回归](../compatibility/results/2026-11-14-string-space-final-regression-macos-arm64.json)；[逐文件与审计](mo-regression.md#2026-11-14-space-原文件-tester-块)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（FIND_IN_SET 原文件块，`af3e9590…`）：旧二进制 `12ded7fd…` 的未改 `function/func_string_findinset.test` 基线为 **29 成功/7 失败/0 官方忽略/0 异常**，两处命名主键建表拒绝引起五处后续级联。最终同一冻结二进制 `af3e95903bdcd839904cfae212010082ce11e789cd2f34b78db07e6ef8a7bb9e` 完整回放该原文件，结果 **36 完整/0 忽略/0 失败/0 异常/0 未执行**，tester exit 0；未报告、上游跳过、解析诊断和基础设施错误均为 0。这是零忽略严格完整通过。该文件在原 34 外；原 34 本次执行 0 份，其余 1008 份未执行，不跨候选加总。

用户可见变化：表级单列主键接受可选 `CONSTRAINT` 约束名及 `PRIMARY KEY idx (col)` 索引名，名称不改变既有主键列绑定、NULL/默认值、支持类型、唯一性和持久主键表示。多列主键、显式索引类型、索引选项和约束 characteristics 仍明确拒绝。FIND_IN_SET 的既有标量、中文、NULL、WHERE、INNER/LEFT JOIN、INSERT SELECT、DISTINCT、HAVING、预处理及算术路径无需改动，复用同一最终候选验收。

最终 **9 项 Rust、0 失败、0 忽略**：`primary_key_update` 3 项、`string_search` 6 项；release build、严格库 Clippy、fmt、inventory 和 diff check 通过，inventory **404 个代码文件、97682 物理行**。官方 case/result 摘要为 `20d12ea2…`，独立 SHA256 分别为 `f43da3de…`、`8b8d3f43…`；tester diff/classes/JAR 哈希与基线一致，本轮未修改官方输入、tester 或比较器。

`accepted_find_in_set_file=true`、`selected_scope_accepted=true`、`strict_complete=true` 仅指这一份原文件；`original_34_newly_strict_complete=0`、`string_expansion_stage_accepted=false`、`full_wire_metadata_verified=false`。未跑 make check、1009、历史长清单、其他已交付 SQL 子块或全仓 Go race/vet。无新增依赖、ABI、持久格式或部署变化，未清理 target，未触碰现有 MO 容器或数据。[基线](../compatibility/results/2026-11-14-find-in-set-baseline-regression-macos-arm64.json)；[最终回归](../compatibility/results/2026-11-14-find-in-set-final-regression-macos-arm64.json)；[逐文件与审计](mo-regression.md#2026-11-14-find_in_set-原文件与命名单列主键)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（ABS 原文件 tester 块，`12ded7fd…`）：旧二进制 `111d5f11…` 的未改 `function/func_math_abs.test` 基线为 **29 成功/11 失败/2 官方忽略/0 异常**；中间候选 `0a763ae8…` 为 **38/2/2/0**，两处只剩 scale=0 DECIMAL wire 精度。最终同一冻结二进制 `12ded7fdacf107d399ba9d546cbef86fcf0426fd2db5a02fa327956b49a884a3` 完整回放该原文件，结果 **40 成功/0 失败/2 官方忽略/0 异常/0 未执行**，tester exit 0；未报告、解析诊断和基础设施错误均为 0。这是**含 2 条上游忽略的官方 tester 通过**，零忽略严格完整仍为 false。该文件在原 34 外；原 34 本次执行 0 份，其余 1008 份未执行，不跨候选加总。

用户可见变化：ABS 支持精确小数字面量、超宽整数字面量和 DECIMAL 列/表达式，复用现有 BigDecimal、MIN/MAX 与受检整数写入；BOOL 入参按固定 MO 拒绝。直接比较等谓词投影暴露 BOOL，`<>` 标签使用 `!=`，持久视图旧 INT schema 保持。DISTINCT 在当前查询层展开 ORDER BY 别名后再检查投影成员。网关对所有 scale=0/非零 DECIMAL 按固定 MO 保留符号和小数点两个位置，超宽 ABS 的 precision 39 与 DECIMAL(10,0) 的 11 已覆盖普通/预处理客户端；JSON 既有 wire 宽度 33 保持不变。

最终 **38 项 Rust、5 项 Go** 通过，均为 0 失败、0 忽略；release build、严格库 Clippy、fmt、gofmt、inventory 和 diff check 通过，inventory **404 个代码文件、97627 物理行**。`string_functions` 使用 `RUST_MIN_STACK=8388608` 完成 19 项；早期默认栈 14-target 命令在 depth 21 栈溢出，HEAD 对照同样复现，中止前后的部分结果不计入最终 38 项。首次启动 blocked、38/2/2 中间结果及修复前 precision 38!=39 的客户端失败均留档。

`accepted_abs_file=true`、`selected_scope_tester_passed=true` 仅指该文件的 tester 结果；`selected_scope_accepted=false`、`strict_complete=false`，两条忽略位于官方 `-- @bvt:issue#3265` 块。`string_expansion_stage_accepted=false`，`full_wire_metadata_verified=false`。未跑 make check、1009、历史长清单、其他已交付 SQL 子块或全仓 Go race/vet。无新增依赖、ABI、持久格式或部署变化，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。[基线](../compatibility/results/2026-11-14-abs-baseline-regression-macos-arm64.json)；[最终回归](../compatibility/results/2026-11-14-abs-final-regression-macos-arm64.json)；[逐文件与审计](mo-regression.md#2026-11-14-abs-精确数值与共同依赖)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（TEXT 两文件块，`111d5f11…`）：旧二进制 `c2eea141…` 的 `dtype/text.test`、`dtype/text_1.sql` 基线成功/失败/忽略/异常为 **98/5/0/0**、**231/37/0/0**。最终同一冻结二进制 `111d5f11c9650d3bf82553d7cd00e78374a28abf7b929865c24f04cb7827e253` 只串行回放这两份未改官方原文件，分别为 **103 完整/0 忽略/0 失败/0 异常/0 未执行**、**268 完整/0 忽略/0 失败/0 异常/0 未执行**，严格完整新增原 34 的 **2** 份。无超时、未报告、解析诊断或基础设施错误；其余 **1007** 份未执行，其中原 34 剩余 **32** 份，不与历史候选加总。

用户可见变化：TEXT wire 宽度为 0；直接非空字符串常量为 VARCHAR(字符数)，空串为 CHAR(0)，NULL 保持旧回退；TEXT/CHAR/VARCHAR 与数值 `+/-/*` 返回 DOUBLE，两侧均为字符类型时拼接保持。直接高精度数字写入 TEXT 保留拼写，三参数 SUBSTRING 的 TEXT 来源返回 TEXT。CHAR/VARCHAR CAST 的无宽度归一、255 边界及 20101 窄目标诊断、TIMESTAMP CAST scale 舍入、TEXT 主键和缺表诊断已对齐本文件。UPDATE LIMIT 复用参数求值与 staged apply；GROUP BY 保持首次出现组序，RIGHT JOIN 保持右侧主序；同列数 TEXT UNION/UNION ALL 支持去重/保留及全局 ORDER BY/LIMIT/OFFSET。未扩展其他 UNION 类型提升、INSERT SELECT UNION、持久 UNION 视图或分布式协议。

最终 **44 项 Rust 通过、0 失败、1 个既有 v53 旧读取器条件忽略**，Go **7 项（含子测试）通过、0 失败、0 忽略**。release build、严格库 Clippy、fmt、inventory 和 diff check 通过；inventory **404 个代码文件、97344 物理行**。首次 Clippy 枚举大小错误及两次 Cargo 过滤器编排问题均留档，0 项目标和旧候选不计入最终结果。

`accepted_text_block=true`、`selected_scope_accepted=true` 仅指这两份原文件；`string_expansion_stage_accepted=false`，`full_wire_metadata_verified=false`。未跑 make check、1009、历史通过清单、已交付其他 SQL 子块或全仓 Go 检查。无新增依赖、ABI、持久格式或部署变化，未修改官方输入/tester/comparator，未清理 target，未触碰现有 MO 容器或数据。[逐文件与审计](mo-regression.md#2026-11-14-text-完整两文件块)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（generate_series 原文件块，`c2eea141…`）：旧已交付二进制 `9b7c953d…` 的未改官方 `function/table_func_generate_series.test` 基线为 **29/27/0/0**；中间候选 `f5075161…` 为 **55/1/0/0**。最终同一冻结候选只回放这一份原文件，结果 **56/0/0/0**，严格完整新增原 34 的 **1** 份。含忽略通过、异常、未执行、未报告、解析诊断及基础设施错误均为 **0**，tester exit 0。其余 **1008** 份未在本候选执行，其中原 34 剩余 **31** 份；不与历史候选加总。

用户可见变化：日期时间 `generate_series` 支持原 case 的年/季度/月日历推进、月末裁剪及周到微秒固定间隔和正负方向。文本参数的计划输出为 VARCHAR，scale 取起止文本小数位最大值并封顶 6；显式 DATE/DATETIME 参数保持 DATETIME。`generate_random_int64/float64` 复现 Go `math/rand` 固定种子流及方法/参数错误；单存储表相关整数 `CROSS APPLY` 支持逐左行执行和对应 EXPLAIN，真实准备、权限及系统表检查保持生效。

随机算法为保留 BSD 许可的 Go 源码移植，无新增 crates 依赖。通用 `LATERAL`、`OUTER APPLY`、多左表 APPLY、其他相关表函数、系列列别名及持久表函数视图仍拒绝。JOIN 对数/字节预算、取消和最终结果预算保持，未引入通用 spill。

最终 **20 项 Rust、0 失败、0 忽略**，覆盖随机算法、日期/整数系列、APPLY 行结果和计划、权限、JOIN、派生及 INSERT SELECT。release build、严格库 Clippy、fmt、inventory 和 diff check 通过；inventory **402 个代码文件、96655 物理行**。`accepted_generate_series_file=true`、`selected_scope_accepted=true` 仅指这一份原文件，`string_expansion_stage_accepted=false`，`full_wire_metadata_verified=false`。

官方 case/result SHA256 均为 `b36f4890…`，tester diff/classes/JAR 哈希与基线一致，本轮未修改官方输入、tester、比较器或 wire。首个 runner 的空日志启动超时和中间 55/1 失败均保留证据，未计入最终通过；修正后同一新候选重跑全部最终守护和原文件。未跑 make check、1009、历史长清单、已交付 INSERT/JSON/LIMIT 子块或全仓 Go 检查。无新增依赖、配置、部署或 ABI 变化，持久格式保持 v64，未清理 target，未触碰现有 MO 容器或数据。[基线](../compatibility/results/2026-11-14-series-baseline-regression-macos-arm64.json)；[最终回归](../compatibility/results/2026-11-14-series-final-regression-macos-arm64.json)；[逐文件与审计](mo-regression.md#2026-11-14-generate_series-完整原文件块)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（LIMIT/OFFSET 子块，`9b7c953d…`）：旧已交付二进制 `ae592551…` 的未改官方 `dml/select/limit.sql` 基线为 **7/20/0/0**；最终同一冻结候选只回放这一份原文件，结果 **27/0/0/0**，严格完整新增原 34 的 **1** 份。含忽略通过、异常、未执行、未报告、解析诊断及基础设施错误均为 **0**，tester exit 0。其余 **1008** 份未在本候选执行，其中原 34 剩余 **32** 份；不与历史候选加总。

用户可见变化：逗号 `LIMIT offset,count` 与独立 OFFSET 共用完整 UINT64 绑定和执行，负 OFFSET/LIMIT 使用固定 MO 诊断。普通存储表、单派生来源、聚合和整数 generate_series 逐行消费输入；直接主键 ORDER BY 复用存储键正反向顺序，大偏移只保留返回行，其他排序使用稳定 Top-K。普通客户端最终结果预算、GROUP/DISTINCT/JOIN 和未改造 DML/DDL 预算保持。

INSERT SELECT 来源不再误用客户端 4 MiB 结果预算，也允许超过旧 16 MiB 来源/写集上限；仍在写入前保存转换行和序列化变更以保持语句原子性，未实现通用流式写集或 spill。单值、普通 VALUES/UPDATE 和二级索引等未扩范围预算保持。设计见 [ADR 0120](adr/0120-streaming-limit.md)。

最终 **28 项 Rust、0 失败、0 忽略**，覆盖 UINT64/负参数、派生大结果计数、主键正反向大偏移、非主键 Top-K、大系列及大文本写入、失败原子性和旧预算边界。release build、库 Clippy、fmt、inventory 和 diff check 通过；inventory **401 个代码文件、93937 物理行**。`accepted_limit_file=true`、`selected_scope_accepted=true` 仅指这一份原文件，`string_expansion_stage_accepted=false`，`full_wire_metadata_verified=false`。

官方 case/result SHA256 均为 `c2994768…`，tester diff/classes/JAR 哈希与基线一致，本轮未修改官方输入、tester、比较器或 wire。未跑 make check、1009、历史长清单、已交付 INSERT/JSON 子块或全仓 Go 检查。无新增依赖、配置、部署或 ABI 变化，持久格式保持 v64，未清理 target，未触碰现有 MO 容器或数据。[基线](../compatibility/results/2026-11-14-limit-baseline-regression-macos-arm64.json)；[最终回归](../compatibility/results/2026-11-14-limit-final-regression-macos-arm64.json)；[逐文件与审计](mo-regression.md#2026-11-14-limitoffset-与行流执行)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（JSON 箭头子块，`ae592551…`）：旧已交付二进制 `2da7f4d5…` 的基线为 **115/91/0/0**；中间候选 `20c84d59…` 为 **121/85/0/0**，85 处均仅结果元数据不同，保留为失败证据。最终同一冻结二进制只回放未改 `function/func_json_arrow.sql`，结果 **206/0/0/0**，严格完整新增 **1** 份，属于原 34。其余原 34 的 **33** 份和全部其他 **1008** 份未在最终候选执行，不与历史候选加总。

用户可见变化：`->` 返回 JSON，`->>`/JSON_UNQUOTE 返回文本；JSON_OBJECT/ARRAY/EXTRACT 支持本文件使用的标量、NULL、嵌套对象、数组及 `$`/对象键/转义引号键/数组索引路径。箭头可用于过滤、标量子查询、连接、分组和已接入排序；SQL NULL/缺失路径返回 NULL，文档内 JSON null 在 `->` 下保留。构造结果复用 4 MiB 预算。普通 JSON 列比较、分组和排序的既有拒绝边界保持。

必要共同依赖包括无参数 TIMESTAMP `DEFAULT CURRENT_TIMESTAMP`（INSERT、UPDATE DEFAULT、ALTER 新列回填共用 statement time 与会话时区）和多表 DROP。多表 DROP 在删除前完成逐表授权及存在性预检，后续清理不再响应取消；混合临时/持久表明确拒绝。DATETIME、ON UPDATE 和任意 JSON 路径语法未扩展。

结果元数据是限定兼容边界：官方 JSON 箭头结果要求伴随 INT 11、COUNT 21、默认 DECIMAL SUM 精度 32，而已交付 INSERT 结果要求普通 INT 32。实现仅在 AST 含本轮 JSON 箭头/函数的查询中附加对应显示元数据；`->` 使用 JSON/UTF-8，`->>` 使用文本 BLOB/UTF-8，直接 VARCHAR(n) 保留声明宽度。普通查询和直接 JSON 列保持原默认值。该规则不宣称固定 MO 的通用 32/64/38 元数据口径已统一，`full_wire_metadata_verified=false`。

`JSON_ARRAY` 和 `JSON_OBJECT` 的直接结果字段使用 MySQL JSON 类型、二进制字符集编号 63 和最大字段宽度。直接 JSON 列、提取函数和箭头的映射保持原样。见 [ADR 0090](adr/0090-json-columns.md#mysql-json-构造字段字符集)。

最终 **17 项 Rust 通过、2 项既有忽略，4 项 Go 通过**，覆盖普通/预处理真实客户端、行值、元数据、动态默认值、失败多表 DROP 和既有 JSON 拒绝边界；build、库 Clippy、fmt、inventory、diff check 通过。inventory 为 **400 个代码文件、93214 物理行**，构建输入 **409** 份。官方 case/result 未改，继承 tester 防空补丁及 classes/JAR 哈希在基线/最终一致，本轮未修改 tester 或比较器。

`accepted_json_arrow_file=true`、`selected_scope_accepted=true` 仅指这一份原文件；`original_34_executed=1`、`original_34_newly_strict_complete=1`、`original_34_unexecuted=33`，`string_expansion_stage_accepted=false`。未跑 make check、1009、历史长清单、上一 INSERT 子块、全仓 Go race/vet 或 make experiments。无新增依赖、配置、部署或 ABI 变化，持久格式保持 v64，未触碰现有 MO 容器或数据。

[基线](../compatibility/results/2026-11-14-json-arrow-baseline-regression-macos-arm64.json)；[最终回归](../compatibility/results/2026-11-14-json-arrow-final-regression-macos-arm64.json)；[逐文件与审计](mo-regression.md#2026-11-14-json-箭头构造与共同依赖)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（INSERT function 子块，`2da7f4d5…`）：旧已交付二进制基线中 `dml/insert/insert_with_function.sql` 为 **40/9/0/0**；最终同一冻结候选只回放这一份未改官方原文件，结果 **49/0/0/0**，严格完整新增 **1** 份，属于原 34。其余原 34 的 **33** 份和全部其他 **1008** 份未在最终候选执行，历史结果不累计。

用户可见变化：VALUES 常量表达式转换诊断、UNIX_TIMESTAMP 的无参数/TIMESTAMP/文本/小数文本重载、DATE_ADD/DATE_SUB 第二参数 NULL 语法诊断，以及 FLOAT/DOUBLE(M,D) 的声明、舍入、范围检查和结果元数据已接入。浮点显示元数据覆盖直接列、视图、ALTER、INSERT SELECT、SHOW CREATE、DESCRIBE 和普通/预处理客户端；持久格式升至 v64，旧 reader gate 拒绝带新元数据的低版本数据。C ABI 和协议包结构未变。

固定 MO parser/types 探针实际运行 8 组类型声明与 6 组时间戳输入，确认 FLOAT(24) 提升、仅 M 的 Scale=-1、微秒舍入和无效日期行为。最终 **12 项 Rust、4 项 Go**（2 项编码、2 项普通/预处理真实客户端）、build、库 Clippy、fmt、inventory 和 diff check 通过；inventory 为 399 个代码文件、92263 行，构建输入 408 份。开发中的编译错误、UPDATE 诊断回归和测试假设修正均保留在审计。

`accepted_insert_with_function_file=true`、`selected_scope_accepted=true` 只接受这一份官方文件；`original_34_executed=1`、`original_34_newly_strict_complete=1`、`original_34_unexecuted=33`，`string_expansion_stage_accepted=false`。固定 MO 的 epoch 前 Decimal128 wrapping 未纳入，当前实现对 epoch 前小数文本返回 NULL；仅 M 的完整 wire、全部宽松日期和浮点转换也未宣称完成。`metadata_compared=true`、`full_wire_metadata_verified=false`。

官方 case/result 未改；tester 的继承防空 patch 在基线与最终哈希一致，本轮未改 tester/比较器。未跑 make check、1009、历史长清单、全仓 Go race/vet 或 make experiments。无新增依赖、配置、部署或 ABI 变化；持久格式 v63→v64，未触碰现有 MO 容器或数据。

[逐文件、源码实验与审计](mo-regression.md#2026-11-14-insert-函数与固定精度浮点)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（BASE64/SERIAL 与无别名单来源派生表，`46e2ad26…`）：在当前头先复现 `function/func_encode_decode.sql` **46/61/0/0**，实现后该原文件 **107/0/0/0**，新增严格完整 **1** 份，在原 34 外。与已通过的另一份 `func_decode_encode.sql` 不同。最终同一冻结二进制串行回放 **47** 份未改官方原文件，其中 **46** 份严格完整，旧 45 份在本候选直接重跑保持、不计新增；OCT **45/0/1/0** 仍含一条官方忽略、不算严格完整。原 34 在最终范围仍执行 **12** 份、新增 **0** 份，另 **22** 份未在最终范围执行；其余 **962** 份未在最终 47 范围执行，包含那 22 份，不相加。

用户可见变化：TO_BASE64/FROM_BASE64 支持既有有界文本转换、NULL 与无效编码；TO_BASE64 也接受向量原始小端字节。保留固定 MO 的标准有 padding 编码、解码忽略 CR/LF、允许非零尾部未用位、无效编码返回 NULL，以及 FROM_BASE64 按原输入 DecodedLen 返回整个缓冲区（padding/换行可能留下尾 NUL）的行为。内核返回类型为 TEXT/BLOB，沿用现有网关映射，不改 wire。SERIAL 任一值 NULL 则返回 NULL，SERIAL_FULL 编码 NULL；来源整数宽度/符号、BOOL、FLOAT32/64、DECIMAL64/128、文本/二进制及 VECF32/64 按固定 MO 元组格式编码，输出 VARCHAR 并保留任意字节。MIN/MAX 复用既有字节比较。SERIAL_EXTRACT(data, index AS type) 用真实 AST 保存目标类型；NULL 传播、负/越界索引诊断、固定类型不匹配诊断，以及 Varlena 按目标字节解释均有验证。小端向量使用安全字节读取，不按声明维度补字节。

单个非 LATERAL 派生来源现在允许省略别名，复用现有事务视图、权限/租户检查、八层深度与 4 MiB 物化预算；无别名来源只能使用非限定列名，重复列名仍拒绝。未新增派生表连接或 LATERAL 能力。SERIAL_EXTRACT 公开语法要求 AS 类型，直接公开内部三个参数的写法仍拒绝。

407 项构建输入冻结。固定 MO 编码方法仅替换分配器为 Go append，431 组编码与 Rust 原型及原型解码往返一致；其中两组 DECIMAL64 原始系数超出 SQL DECIMAL(18) 精度，未冒充可接受 SQL。429 组合法 SERIAL 样本及 274 组 Go 标准 BASE64/MO 缓冲区样本，共 703 组在最终生产 SQL 路径核对一致；未运行完整 MO 引擎。32 项不同 Rust 窄测（含未信任字节前缀、取消、预算、失败写入原子性、聚合、绑定、派生表和预处理），1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory、diff 检查通过；重复回放/测试次数不加总。inventory 为 398 个代码文件、91360 物理行，每个文件行数见 code-size-report.md。

`accepted_encode_decode_file=true` 仅指新原文件；`accepted_oct_file=false`、`selected_scope_accepted=false`（47 合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。SERIAL/提取限已验收的数值、文本/二进制和向量；日期/时间、JSON、DECIMAL256 等仍拒绝，不宣称完整 MO 隐式类型推断、批次错误顺序或完整元组类型。负索引、截断/未知格式和非有限/非整元素向量安全拒绝；目标 DECIMAL 采用声明 scale 解读编码系数。每值输入/输出限 4 MiB，循环分块检查取消，无新的持久化函数视图或存储格式。

本轮另行探索的 `function/func_like.test` **40/8/0/0** 未纳入最终范围、不提升：原行 13 值正确，但正确标签/BOOL 与旧期望标签/VARCHAR 冲突；原行 46–52 的七处 JSON_EXTRACT/JSON_UNQUOTE 仍未实现，不将 JSON 扩成共同前置。其余历史 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE、RTRIM/LTRIM/REPEAT/SPACE/SUBSTRING/LIKE operator/FIELD/TEXT 等未在本轮最终回放，不提升状态。OCT 的官方 issue#3156 忽略保持。

官方 case/result/resources、固定 tester、比较器和 wire 均未改；每份原文件串行独立引擎/JVM，不是跨领域端到端。metadata_compared=true、full_wire_metadata_verified=false。遵从用户要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments。新增 base64 0.22.1（MIT OR Apache-2.0，无新增传递依赖；纯内存转换，不新增 I/O/网络或凭证），复用既有预算与取消；NOTICE 保留 MO/FoundationDB 编码许可。无 ABI、持久格式、配置或部署变更，未触碰现有 MO 容器。编译接入失误、测试假设与更正均留在审计，不改官方 tester 迎合。

[逐文件、来源与审计](mo-regression.md#2026-11-14-base64serial-与无别名单来源派生表)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（SPLIT_PART 计数列转换与四文件验收，`5ebc737c…`）：当前头十份原文件基线中，另一个 SPLIT_PART 文件 **21/1/0/0**，HEX/INSTR/SUBSTRINGINDEX 三份已完整；后者只补验收、未重做实现。修复后同一冻结二进制串行回放 **46** 份未改官方原文件，其中 **45** 份严格完整，OCT **45/0/1/0** 仍含一条官方忽略、不算严格完整。仅新增四份完整验收，旧 41 份在本候选直接重跑保持，不计新增。原 34 在最终范围仍执行 **12** 份、新增严格完整 **0** 份，另 **22** 份未在最终范围执行；其余 **963** 份未在最终 46 范围执行，包含那 22 份，不相加。

用户可见变化：直接 SPLIT_PART 投影在拆分前先验证整数计数列的 UINT32 范围；后行负数会先于前行零值的拆分错误报出。signed INT8/16/24/32 负数按固定 MO 列转换诊断为 uint，INT64/UINT64 窄化沿用 uint32；NULL 计数跳过。仅限无 WHERE/LIMIT、一个直接 SPLIT_PART 加普通列/常量投影，前两参数为文本列或文本/NULL 常量、第三参数为直接整数列，带括号/别名可用。其他函数/多个 SPLIT_PART、计数表达式、过滤与 LIMIT 保持既有路径；不提前执行跳过分支或 EXISTS 投影。复用既有 scalar 拆分与 numeric_cast，不改变标量/参数负数诊断、输出元数据、预算、取消、失败写入原子性及持久视图 gate。未宣称通用向量执行、MO 批次划分或任意表达式错误顺序完成。

404 项构建输入冻结。840 组十种整数列宽、边界、NULL/零/负数/越界、行顺序与 NULL 文本在固定 MO 摘取 cast/SplitSingle、Rust 原型及生产 SQL 路径逐项一致；源码实验仅以等义 map 替代 NULL bitmap 类型，不改转换和拆分函数体，未运行完整 MO 引擎/优化器。13 项不同 Rust 窄测、1 项普通/预处理真实客户端及 build、库 Clippy、fmt、inventory 通过；重复测试次数不加总。原始 Go 摘取实验两次依赖编译失败与只读路径错误均保留在审计中。

`accepted_split_count_file=true`、`accepted_hex_file=true`、`accepted_string_instr_file=true`、`accepted_string_substringindex_file=true` 仅指四份新原文件；`accepted_oct_file=false`、`selected_scope_accepted=false`（46 合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。十份基线合范围仍未接受。RTRIM/LTRIM **152/2/0/0**、REPEAT **107/1/0/0**、SPACE **55/0/2/0**、SUBSTRING **255/4/0/0**、LIKE operator **156/4/0/0**、encode_decode **46/61/0/0** 均只在实现前已交付二进制复现，未在最终新二进制重跑、不提升。前五份仍是已登记元数据/测试器或跨能力缺口；BASE64/SERIAL 未实施。此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败及其他历史缺口不提升。

官方 case/result/resources、固定 tester、比较器和 wire 均未改；每份文件串行独立引擎/JVM，不是跨领域端到端。metadata_compared=true、full_wire_metadata_verified=false。遵从用户要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments。无新依赖、ABI、持久格式、配置或部署，未触碰现有 MO 容器。

[逐文件、来源与审计](mo-regression.md#2026-11-14-split_part-计数列转换与四文件验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（有界 OCT/IS UNKNOWN 与 LOCATE 验收，`e8c0e2dd…`）：当前头先复现 OCT **39/6/1/0**、LOCATE **95/0/0/0** 与 encode_decode **46/61/0/0**。修复后在同一冻结二进制串行回放 **42** 份未改官方原文件，严格完整 **41** 份；OCT 为 **45/0/1/0**，六处真实失败已消除，但保留一条上游忽略，**不算严格完整**。仅新增 LOCATE 一份严格完整验收（基线已通过，未重做实现）；此前 40 份在本候选重跑保持，不计新增、不跨候选加总。原 34 本次仍执行 **12** 份、新增严格完整 **0** 份，另 **22** 份未在最终范围执行；全部其余 **967** 份未在最终 42 范围执行，包含那 22 份，不相加。

用户可见变化：OCT 文本按 DATETIME(6)、DATE、signed i64 顺序解析；日期取年份，TIMESTAMP 按执行会话时区取年份。浮点采用与固定 MO printf 后 ParseInt/ParseUint 相同的取整与范围诊断，包含负零拒绝；输出保持 DECIMAL(38,0)。文本输入上限 64 字节，超预算明确拒绝；日期时间词法只扩展现有 parser 与固定 HH:MM:SS[.digits] 回退，未宣称覆盖 MO 全部宽松日期语法。IS UNKNOWN/IS NOT UNKNOWN 分别检查 NULL/非 NULL，返回 BOOL，保留子表达式错误，不做 truth 转换；普通/预处理、条件、聚合及 DML 共用 owner。新持久 OCT 与 UNKNOWN 视图仍拒绝，未改持久格式。

402 项构建输入冻结。336 组输入在固定 MO 摘取的 oct/octFloat/OctString、原日期 parser/decimal formatter 与 Rust 原型一致；生产 SQL 中 328 组相同，另 8 组由既有非有限参数或 FLOAT32 越界入口提前拒绝，**不是 336 组全路径一致**。源码实验未运行完整 MO 引擎/优化器。54 项不同 Rust 窄测、1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过；1 项要求 v60 reader 的既有条件测试未运行。

`accepted_locate_file=true` 仅指 LOCATE；`accepted_oct_file=false`、`selected_scope_accepted=false`（42 文件合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。本轮 encode_decode 基线仍 **46/61/0/0**（BASE64/SERIAL 缺口），未在新二进制重跑，不提升；此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四份失败和更早登记缺口未重跑、不提升。原 34、历史失败合范围和字符串整块继续未验收。

[逐文件、来源与审计](mo-regression.md#2026-11-14-有界-octunknown-与-locate-验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（DATE LIKE 与四份原文件，`64826fd3…`）：当前头先复现五份原文件，其中 LPAD/RPAD **110/0/0/0**、CONCAT_WS **53/0/0/0**、UPPER/LOWER **28/0/0/0** 已严格完整，本次只补验收、不重做实现；LEFT 为 **99/1/0/0**，行 98 的 DATE 列 LIKE 被类型检查拒绝。修复后同一冻结二进制串行回放 **40** 份未改官方原文件，全部严格完整，失败/忽略/异常/infra 为 0。新增验收四份（LEFT **100/0/0/0**），其余 36 份在本候选重跑保持，不计新增、不跨候选加总。原 34 本次执行 **12** 份、新增验收 **2** 份（LPAD/RPAD、CONCAT_WS）、另 **22** 份未在最终范围执行；全部其余 **969** 份未在最终 40 范围执行，包含那 22 份，不相加。

用户可见变化：普通 LIKE/NOT LIKE 的任一参数支持 DATE，复用现有 DATE 规范 YYYY-MM-DD 值和类型化字符串转换；NULL 传播。固定 MO 的 LIKE 使用 fixedTypeMatch，DATE 可隐式转字符串；ILIKE 的 checkFn 不同，DATE ILIKE 仍明确拒绝，DATETIME/TIMESTAMP/TIME 也不扩展。本次只改 Rust 绑定和 LIKE 参数转换，不重做 LEFT、padding、CONCAT_WS、大小写转换；保留匹配器、标签、预算/取消及新增持久 LIKE 视图 gate。

400 项构建输入冻结。404 组日期/模式/两侧方向/NULL 在固定 MO 原 Date parser/formatter 与摘取的 regularMatchForLikeOp、Rust 原型和生产 SQL 参数路径逐项一致；这是源码对照实验，未运行完整 MO 引擎/优化器或全部常量优化路径。18 项不同 Rust 窄测通过，另 1 项要求 v50 reader 的既有条件测试未运行；1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过。首次 Rust 命令误写 date 测试目标、冻结后的编排脚本误读不存在的报告路径均已修正留证，后者在官方 SQL 开始前退出；没有重复编译或替换冻结候选来混算。

探索失败保留：`function/func_string_oct.test` 在本轮实现前已交付二进制上为 **39/6/1/0**，含 1 条上游忽略；六失败涉及越界诊断、文本/CHAR 来源和 IS UNKNOWN。未在最终候选重跑，不算严格完整，不提升状态；五份探索合范围仍未接受。encode_decode（BASE64/SERIAL）与此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败本轮未重跑、不提升；更早已登记缺口保持。

官方 case/result/resources、固定 tester、比较器和 wire 均未改。每份文件串行独立引擎/JVM，不是跨领域端到端；metadata_compared=true 不能证明完整 wire 元数据一致，full_wire_metadata_verified=false。按用户本轮要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments；target 内独立源码实验不启用产品实验 feature。无新依赖、ABI、持久格式、配置或部署变化，未触碰现有 MO 容器。

`selected_scope_accepted=true` 仅指 DATE LIKE 与四份新验收、36 份直接回归的 **40 文件子范围**，`accepted_date_like_subscope=true`；`round_exploratory_scope_accepted=false`、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。旧失败合范围与字符串整块仍未通过，不将新四份与旧二进制结果相加。

[逐文件、来源与审计](mo-regression.md#2026-11-14-date-like-与-padding-拼接大小写四文件验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（POSITION 与有界标量 EXPLAIN，`b7fc8fc2…`）：当前已交付头上先复现 POSITION 原文件 **6/13/0/0**；实现后同一冻结二进制串行回放 **36** 份未改官方原文件，全部严格完整，失败/忽略/异常/infra 为 0。仅新增 `function/func_string_position.test` **19/0/0/0** 一份（原 34 外），此前 35 份在本候选重新回放保持，不计新增、不跨候选加总。原 34 本次执行 **10** 份、新增 **0**、另 **24** 份未在最终范围执行；全部其余 **973** 份未在最终 36 范围执行，包含那 24 份，不相加。

用户可见变化：`POSITION(needle IN haystack)` 通过 Rust 方言归一到既有 LOCATE 两参数 owner，复用类型化转换、Unicode 15 简单大写、字符位置、NULL、4 MiB 输入预算及取消边界；保留函数名大小写和普通逗号式结果标签。公共逗号调用拒绝，AST Display 的逗号式仅用于内部 sanitized shape 复验；不通过文本重写/参数拼接执行 SQL。新增持久视图/default/check 沿用原 gate。

EXPLAIN 仅接受无 FROM、无额外查询子句、无子查询/聚合的标量 SELECT。经完整形状校验、真实 SELECT 准备绑定与普通 SELECT 鉴权后，报告实际单行空来源的 Project / Values Scan；不执行投影，不展示未采用的优化。计划标题为 `TP QUERY PLAN`，第二行保留固定 MO formatter 的箭头缩进与尾空格。FROM（含 DUAL）、WHERE/ORDER/LIMIT/DISTINCT/UNION、ANALYZE/VERBOSE/FORMAT 及其他语句明确拒绝；不宣称一般查询优化器或 EXPLAIN 已完成。

399 项构建输入冻结；403 组字符串/NULL 输入在固定 MO 摘取行逻辑、Rust 原型与生产 SQL 路径逐项一致。固定 MO 原 parser 确认 IN 语法、逗号调用拒绝及大小写表头；explain 格式核对仅为源码摘取 formatter 与源码检查，未运行完整 MO 优化器/引擎。21 项不同 Rust 窄测、1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过；重复运行不加总。首次谓词转字符串测试假设已移除；crate 名误写、继承 Git 环境导致基线版本校验失败、完整 explain 包因缺 usearch.h/xxhash.h 编译失败及 parser 负例的 panic 均保留审计。

官方 case/result/resources、固定 tester、比较器和 wire 均未改。每份文件串行独立引擎/JVM，不是跨领域端到端；完整 wire 元数据未核。按用户本轮要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments；target 内独立实验不启用产品实验 feature。无新依赖、ABI、持久格式、配置或部署变化，未触碰现有 MO 容器。

`selected_scope_accepted=true` 仅指本次 POSITION 与直接回归的 36 文件子范围，`accepted_position_subscope=true`。encode_decode（BASE64/SERIAL）及此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败未在本候选重跑、不提升；更早 FIELD/HEX/REPEAT/RTRIM/LTRIM/SUBSTRING/SPACE/LIKE/insert_with_function/TEXT 状态保持。旧 29 文件、其他历史失败合范围与字符串整块仍未验收（`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`）。

[逐文件、来源与审计](mo-regression.md#2026-11-14-position-与有界标量-explain-子范围验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（字符串搜索与切片原文件验收，`627e64cd…`）：本轮沿用已交付 CRC32 二进制，产品源码、构建输入和运行语义未改；七份所选原文件在当前头初次回放均已严格完整，无需重做实现。随后在同一冻结二进制上重新串行执行 **35** 份未改官方原文件，全部严格完整通过，失败/忽略/异常/infra 为 0。仅新增 REVERSE、OCTET_LENGTH、INSTR、MID、SPLIT_PART、SUBSTRING_INDEX、SUBSTR **七份原文件验收，均在原 34 内**，其余 28 份保持，不计新增。原 34 本次执行 **10** 份、新增验收 **7**、另 **24** 份未在最终范围执行；全部其余 **974** 份未在最终 35 范围执行，包含那 24 份，也包含本轮另行探索的两个失败文件，不相加。[逐文件与审计](mo-regression.md#2026-11-14-字符串搜索与切片七份原文件验收)。

本轮探索另行保留失败：`function/func_encode_decode.sql` **46/61/0/0**（17 处 BASE64 调用未实现、18 处 serial/serial_full 调用未实现、26 处 serial_extract 语法拒绝）；`function/func_string_position.test` **6/13/0/0**（12 处 POSITION 表达式拒绝、1 处 EXPLAIN SELECT 拒绝）。两份不在最终 35 文件子范围内，未修复、不算通过；不把 serial、向量序列化、派生表或 EXPLAIN 扩成共同前置。此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败及更早登记缺口未重跑、不提升；旧 29 文件、其他历史失败合范围和字符串整块仍未通过。

397 项构建输入与 HEAD/已交付 manifest 逐项一致，官方 case/result/resources、固定 tester、比较器与 wire 均未改。每个原文件串行独立引擎/JVM，不是跨领域端到端；完整 wire 元数据未核。`make inventory` 通过且逐文件物理行数报告无变化；本轮只新增验收证据与文档，未重编译、未新增实现实验、未跑 Rust/Go 单测、Clippy、make check、1009、历史守护或旧读取器。无依赖、配置、ABI、权限、存储或部署变化，未触碰现有 MO 容器。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（CRC32 原文件子范围，`627e64cd…`）：同一冻结二进制仅串行执行 **28** 份未改官方原文件，全部严格完整通过，失败/忽略/异常/infra 为 0。`function/func_crc32.sql` 从本轮已交付候选 `79f42b71…` 重新复现的 **39/29/0/0** 转为 **68/0/0/0**；仅新增严格完整 **1 份，在原 34 外**，既有 27 份保持，不计新增。原 34 仍只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 **981** 份未在最终候选执行，包含那 31 份，不相加。[逐文件、固定源码与审计](mo-regression.md#2026-11-14-crc32-子范围验收)。

用户可见变化：CRC32 按 IEEE 对文本/BLOB 原字节及有界非数字 JSON 的 MO ByteJSON 计算，返回 UINT32；SQL NULL 传播，数字 JSON 与未接入类型转换明确拒绝。`@a` 复用原会话变量表，接入大小写不敏感的 TEXT/NULL 读取、执行时动态取值、同批 SET staged 读取及失败原子性；原 SET/EXECUTE USING 的非文本变量能力保留。新持久变量表达式和 CRC32 视图拒绝，不改变持久格式。新增锁定 crc32fast 1.5.3（MIT OR Apache-2.0），输入/ByteJSON 输出各限 4 MiB，节点与 64 KiB 哈希块检查取消。无 ABI、权限策略或部署变化，未触碰现有 MO 容器。

147 组固定 MO Go/Rust 原型 ByteJSON 字节及 checksum 相同，最终生产 SQL checksum 再次全同；22 项不同 Rust、1 项普通/预处理真实客户端、库 Clippy/build/fmt/inventory 通过。初次新测试断言和预算输入长度假设修正留证；首轮真实客户端发现 CRC32 使用了仅供 UINT64 的 Cell::UInt，已在 Rust 改为现有 UINT32 所需 Cell::Int，不改 wire。397 份构建输入与官方输入/resources/tester 不变，完整 wire 元数据未核。

只有当前 28 文件子范围通过。CONV 大文件、BIN、FIND_IN_SET、REGEXP_REPLACE 及更早登记失败未在本候选重跑、不提升；旧 29 文件及其他历史失败合范围、字符串整块仍未通过。按要求未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（DUAL 与 RIGHT/前后缀原文件子范围，`79f42b71…`）：同一候选仅串行回放 **27** 份未改官方原文件，全部严格完整通过，失败/忽略/异常/infra 为 0。`function/func_string_startsWith_endsWith.test` 从已交付基线 `66237924…` 的 **26/5/0/0** 转为 **31/0/0/0**；`function/func_string_right.test` 基线与最终均为 **28/0/0/0**，仅新增原文件验收、未重做 RIGHT。新增严格完整验收 **2 份，均在原 34 外**；此前 25 份回归保持，不计新增。原 34 仍只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 **982** 份未在最终候选执行，包含那 31 份，不相加。[逐文件、固定源码及审计](mo-regression.md#2026-11-14-dual-与-right-前后缀子范围验收)。

用户可见变化：Rust SQL 编译入口按固定 MO 将未限定库名的 DUAL（包括反引号/大小写及简单别名）归为单行无列来源；`db.dual` 保留真实表查找与准备/执行鉴权，撤权立即生效。先验证完整 SQL 形状再归一，不丢弃未实现修饰；已有过滤/聚合、参数、派生/标量子查询与 INSERT SELECT 复用原 owner。DUAL JOIN、表修饰/列别名列表和新增持久 DUAL 视图明确拒绝；旧持久 SQL 继续原关系解释，不升级格式。54 组固定 MO parser 加 VALUE_SCAN 判定/Rust 原型/生产 SQL 一致，20 项 Rust 与 1 项普通/预处理真实客户端、库 Clippy/build/fmt/inventory 通过。无新依赖、ABI、权限策略或格式变化，未部署/触碰现有 MO 容器。

只有本次 27 文件子范围通过。上轮 CONV 大文件、BIN、FIND_IN_SET、REGEXP_REPLACE 四份失败未在本候选重跑，旧 29 文件合范围和其他历史失败阶段仍未通过；不改 case/result/tester/wire 或忽略分类。CRC32 仅在旧 `66237924…` 新增基线 **39/29/0/0**：25 处缺函数、行 60 JSON 转换、行 84 `@a` 被当作列、行 81/87 是 UPDATE 行 78 失败后的级联；本轮未实现、未在最终候选重跑，不计入当前通过数。字符串整块仍未通过。按要求未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；完整 wire 元数据未核。

Confirmed（有界 CONV 与 EMPTY 原文件子范围，`66237924…`）：同一候选串行回放 **29** 份未改官方原文件，严格完整 **25**、失败 **4**；文件内共 **27** 条上游忽略，异常/infra 为 0。`function/func_other_conv.test` 从本轮已交付基线 `d7698037…` 的 **6/21/0/0** 转为 **27/0/0/0**；`function/func_string_empty.test` 基线与最终均为 **11/0/0/0**，仅新增原文件验收、未重做 EMPTY。新增严格完整验收 **2 份，均在原 34 外**；既有 23 份保持，不计新增。原 34 仍仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 980 份未执行，重叠不加总。[逐文件、固定源码与审计](mo-regression.md#2026-11-14-conv-与-empty-子范围验收)。

用户可见变化：新增 CONV 的 2–36 进制常量 INT64 子集；文本完整解析，负整数 UINT64 补码、小写输出，数值输入忽略来源进制，有限且在 INT64 内的 FLOAT/DOUBLE 向零截断。1,805 组 Go/标准库原型/最终生产 SQL 对照一致，60 条固定匹配器、40 处固定 tester 反射、19 项不同 Rust、11 项普通/预处理客户端及库 Clippy/build/fmt/inventory 通过。4 MiB 输入、64 字节结果缓冲；无新依赖、权限、ABI、格式或部署变化。DECIMAL（包括非科学计数小数字面量）/BOOL/日期/JSON 等来源、越界浮点、函数/变量/列进制、未类型化进制参数与新持久视图明确拒绝；完整 wire 未核。

保留失败：`func_conv.sql` **7/39/27/0**（39 处值正确但旧完整表头 precision 65 与默认 VARCHAR 显示 -1 冲突，行 193 另含 id/hex_value 旧列宽）；BIN **33/1/0/0**（行 44 旧期望标签尾空格及 VARCHAR，对实际正确标签与 INT32）；FIND_IN_SET **29/7/0/0**（两处命名主键拒绝、五处级联）；REGEXP_REPLACE **46/2/0/0**（既有两处期望标签尾空格）。不改 case/result/tester/wire，不变更忽略分类，不扩主键/分组类型为共同前置。仅 CONV other-file 与 EMPTY 子范围通过，29 文件合范围、历史失败整组和字符串整块均未验收。按要求未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；首轮新测试误将 VARCHAR 直接 SUM 的失败及两次诊断断言修正已入审计。

Confirmed（有界 AES 子范围，`d7698037…`）：同一候选串行回放 **24** 份未改官方原文件，严格完整 **23**、失败 **1**，忽略/异常/infra 为 0。`function/func_string_aes.test` 从本次已交付基线 `d16b168a…` 的 **6/26/0/0** 转为 **32/0/0/0**，新增严格完整通过 **1 份，在原 34 外**；既有 22 份直接回归保持，不计新增。REGEXP_REPLACE **46/2/0/0** 原行 1/4 的正确标签与旧 result 尾空格冲突保持失败。仅 AES 子范围通过，24 文件合范围、此前 INSTR/REPLACE 的 23 文件合范围及字符串整块仍未通过。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 985 份未执行，重叠不加总。[逐文件、源码与实验](mo-regression.md#2026-11-14-aes_encrypt--aes_decrypt-子范围验收)。

用户可见变化：新增 AES_ENCRYPT/AES_DECRYPT，均返回 BLOB；默认 AES-128-ECB、另支持 AES-256-CBC 及会话级模式设置/读取，保留 XOR folding、PKCS7、NULL/IV 和固定 MO 全消息 unpadding 规则。1,410 组固定 Go/RustCrypto 原型/生产 SQL 字节对照一致，210 条匹配器记录、19 项不同 Rust 窄测、10 项普通/预处理客户端及库 Clippy/build/fmt/inventory 通过。新增锁定 cbc/ecb 两项纯内存模式依赖，不加 block-padding 传递包；各输入/密钥/IV/输出限 4 MiB，每 64 KiB 检查取消。GLOBAL 模式访问、复杂/参数化 SET、JSON/未接入转换及新增持久视图明确拒绝；其他模式返回 NULL，空模式用默认。无认证、ABI、格式或部署变化；完整 wire 未核。

官方输入、tester、比较器和 wire 未改。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器。首次原型 fetch 缺 main target、Go driver 未使用 import 和产品调用方 Option 类型误读均已修正；编译日志保留，Go 首次错误日志被成功运行覆盖，仅保留审计中的已观察错误说明。FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 未重跑、不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（REGEXP_INSTR 子范围，`d16b168a…`）：同一候选串行回放 **23** 份未改官方原文件，严格完整 **22**、失败 **1**，忽略/异常/infra 为 0。REGEXP_INSTR 从本次实跑基线 `2c108c49…` 的 66/35/0/0 转为 **101/0/0/0**，新增严格完整通过 **1 份，在原 34 外**；其余 21 份直接回归保持，不计新增。REGEXP_REPLACE 为 **46/2/0/0**，仍失败，23 文件整组与字符串整块未通过。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 986 份未执行，重叠不加总。[逐文件、源码和实验](mo-regression.md#2026-11-14-regexp_instr--regexp_replace-子范围验收)。

用户可见变化：新增有界 REGEXP_INSTR 和 REGEXP_REPLACE，复用现有正则/类型转换 owner、预算及取消，无新依赖、ABI、格式或部署。INSTR 保留字节位置、INT64 结果和 INT8 返回选项；REPLACE 保留字面 replacement 和固定 MO 的区间重匹配。440 组输入中 863 次支持内操作与固定 Go/原型/生产 SQL 一致，16 次显式边界及 1 次源码负选项 panic 在本地明确拒绝；546 条匹配器记录、18 项 Rust、9 项普通/预处理客户端窄测及库 Clippy/build/fmt/inventory 通过。INSTR 负选项、切开 UTF-8 的位置、已有不支持正则语法/转换及新增持久视图仍拒绝；完整 wire 未核。

REGEXP_REPLACE 原行 1/4 的值正确，固定 tester 读取的原 result 表头为 `Result `（尾空格），SQL 别名和实际表头为 `Result`。固定 parser、alias 到协议路径及 tester 反射实验已确认；fullMetaInfo=false，只改精度仍被拒绝，仅消除标签差异便匹配，所以首次将失败归因于精度 0/-1 的解释已被 Refuted。保留两处失败，不改 official/tester/wire，不改记 upstream-ignore。初次新增 Rust 断言两处有误（类型名、词边界手算值），修正断言后通过，未改产品输出；初版实验比较器错误地比较错误返回的零值，修正后对照无差异。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器。既有 FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 未重跑、不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（REGEXP_LIKE / REGEXP_SUBSTR 子范围，`2c108c49…`）：同一候选仅串行回放 **21** 份未改官方原文件，全部严格完整通过，无失败、忽略、异常或 infra。两份新原文件由已交付基线 `1183ddc4…` 的 45/15/0/0、35/17/0/0 转为 **60/0/0/0、52/0/0/0**，新增严格完整通过 **2 份，均在原 34 外**；其余 19 份回归保持，不计新增。仅本次子范围通过，字符串整块及历史失败阶段仍未通过。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 988 份未执行，重叠不加总。[逐文件、源码和实验](mo-regression.md#2026-11-14-regexp_like--regexp_substr-子范围验收)。

用户可见变化：新增有界正则谓词和提取，固定 MO 的 i/c/m/n、NULL、左优先/空匹配及字节位置规则；返回 BOOL / VARCHAR。复用已锁定 regex，引入现有传递包 regex-syntax 的直接依赖以检查 AST，不增加包版本。1,170 组代码实验中 932 组支持范围内原型/生产 SQL 与固定 MO 一致，238 组超范围明确拒绝（部分先返回已核准位置错误）；294 条固定匹配器记录、40 项不同 Rust 窄测（其中 4 项在最终源码再次通过）、8 项真实客户端普通/预处理窄测及库 Clippy/build/fmt/inventory 通过。Unicode property、非 ASCII 折叠、非 UTF-8 字节/字节中间位置、部分差异语法/转换及新持久视图仍拒绝；不是完整 RE2 或完整转换兼容。缓存、编译/输入/累计工作预算及取消有界。无 ABI、格式、认证或部署变化；官方输入/tester/wire 未改。

首次官方回放在候选启动、SQL 尚未执行时中止，summary 为 blocked；同二进制独立启动探针通过后以新 label 重跑，最终 21 份均通过。首次启动原因 Unverified（空日志、旧 runner 未记录子进程 exit code），保留证据、不把重试前中止记为通过。初次编译类型别名冲突、元数据测试断言及两条 Clippy 告警均已修正，日志保留。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核。既有 FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 本次未重跑，状态保留。

以下为各自历史候选，不覆盖本次验收。

Confirmed（UUID 校验与字节转换子范围，`1183ddc4…`）：同一候选仅串行回放 **19** 份未改官方原文件，全部严格完整通过，无失败、忽略、异常或 infra。`function/func_string_uuid2.test` 从本次已交付基线 `a0215a94…` 的 `4/57/0/0` 转为 `61/0/0/0`，新增完整通过 **1 份，在原 34 外**；其余 18 份回归保持，不计新增。仅本次子范围通过，历史失败阶段和字符串整块仍未通过。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 990 份未执行，重叠不加总。[逐文件、固定源码和代码实验](mo-regression.md#2026-11-14-uuid-校验与字节转换子范围验收)。

用户可见变化：新增 IS_UUID、UUID_TO_BIN、BIN_TO_UUID；严格格式校验、固定时间段交换/逆变换、非零小数/精确 DECIMAL 标志及 NULL 优先级按固定 MO。返回 BOOL/默认 VARBINARY/默认 VARCHAR，保留既有 wire 映射和原字节，源码诊断核准后实施。730 组解析/交换对照、18 组标志实验（15 匹配、3 明确未实现）及 105 条匹配器记录完成；最终 36 项 Rust、7 项普通/预处理客户端窄测及库 Clippy/build/fmt/inventory 通过，385 份构建输入及官方输入/tester 不变。十六进制/分隔符浮点标志文本、JSON/未接入转换和新增持久函数视图仍拒绝，4 MiB 解析输入上限；无新依赖、认证、ABI、格式或部署。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；完整 wire 未核，既有失败范围本次不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（ENCODE / DECODE 子范围）：同一 `a0215a94…` 严格串行回放 18 份未改官方原文件，全部严格完整通过，无失败、忽略、异常或 infra。`function/func_decode_encode.sql` 由本次已交付基线 `b320b9a9…` 的 `0/13/0/0` 转为 `13/0/0/0`，新增完整通过 **1 份，在原 34 外**；其余 17 份回归保持，不计新增。仅本次 18 文件子范围通过，历史五/六/11/14 文件阶段和字符串整块仍未通过。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 991 份未在最终候选执行，重叠不加总。[逐文件与代码实验](mo-regression.md#2026-11-14-encode--decode-子范围验收)。

用户可见变化：按固定 MO 的 SHA256 密钥/长度派生 IV 实现 AES-256-CTR ENCODE/DECODE，返回 BLOB/默认 VARCHAR，保留 NULL、空密钥和非法 UTF-8 原字节；错误密钥保留固定无认证标签语义。新增锁定 aes/ctr 及 cipher/inout 传递依赖，不升级既有包，无认证、ABI、格式或部署变化。输入与密钥各限 4 MiB，JSON、未接入转换、新增持久函数视图仍拒绝。93 组算法及 84 条匹配器实验、最终 44 项 Rust、6 项普通/预处理真实客户端窄测、库 Clippy/build/fmt/inventory 通过；首次新增测试误触总结果预算后修正断言并保留日志。383 份构建输入及官方输入/tester 不变。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核，既有失败范围本次不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（SOUNDEX 子范围）：同一 `b320b9a9…` 严格串行回放 17 份未改官方原文件，全部严格完整通过，无失败、忽略、异常或 infra。SOUNDEX 由已交付 `302c8fb1…` 的本次实跑基线 `6/15/0/0` 转为 `21/0/0/0`，新增完整通过 **1 份，在原 34 外**；其余 16 份为当前候选回归保持，不计新增。仅本次 17 文件子范围通过，历史五/六/11/14 文件整组及字符串整块仍未通过。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 992 份未在最终候选执行，重叠不加总。[逐文件与源码实验](mo-regression.md#2026-11-14-soundex-子范围验收)。

用户可见变化：新增固定 MO 四字符 SOUNDEX，复用已有 Unicode 简单大写、类型化字符串及原字节转换；保留首字母/去重规则、NULL 和默认 VARCHAR，4 MiB 输入上限。JSON、未接入转换及新增持久函数视图仍拒绝；无新依赖、ABI、格式或部署变化。301 组非 NULL Go/Rust 对照及 21 来源匹配器实验完成；40 项 Rust、5 项普通/预处理真实客户端窄测、库 Clippy/build/fmt/inventory 通过，381 份构建输入及官方输入/tester 不变。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核，既有失败范围本次不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（字符串摘要子范围）：同一 `302c8fb1…` 严格串行回放 16 份未改官方原文件，全部严格完整通过，无失败、忽略、异常或 infra。新增 MD5 `19/0/0/0`、SHA/SHA1 `28/0/0/0`、SHA2 `12/0/0/0` 三份，**均在原 34 外**；十三份既有文件回归保持，不计新增。仅本次子范围通过，历史五/六/11/14 文件整组及字符串整块仍未通过。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份及全部其余 993 份未在最终候选执行，重叠不加总。[逐文件与源码实验](mo-regression.md#2026-11-14-字符串摘要子范围验收)。

用户可见变化：类型化值与原始二进制字节可计算 MD5、SHA/SHA1、SHA2，返回小写十六进制 VARCHAR；保留 DECIMAL scale、NULL、SHA2 家族/非法位数规则。新增锁定 RustCrypto md-5/sha2 依赖，复用现有 sha1/digest，MIT OR Apache-2.0，NOTICE 已更新；无认证、ABI、格式或部署变化。4 MiB 单次输入上限，未接入的位数类型转换及新增持久函数视图仍拒绝。81 组摘要实验、80 条匹配器记录完成；最终 32 项 Rust、4 项普通/预处理客户端窄测、库 Clippy/build/fmt/inventory 通过，379 份构建输入与官方输入/tester 不变。首次新增测试类型名断言修正后通过，日志保留；未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核，既有失败范围本次不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（字符串选择与位集合子范围）：同一 `6d71bb82…` 串行回放 14 份未改官方原文件，严格完整 **13**、失败 **1**，无忽略、异常或 infra。新增 ELT `52/0/0/0`、MAKE_SET `33/0/0/0`、EXPORT_SET `37/0/0/0` 三份严格完整通过，**均在原 34 外**；已交付的十份直接回归保持，不计新增。FIELD `61/15/0/0` 仍失败，三函数子范围已验收，14 文件整组、此前五/六/11 文件阶段与字符串整块仍未通过。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 995 份未在最终候选执行，重叠不加总。[逐文件及代码实验](mo-regression.md#2026-11-14-字符串选择与位集合子范围验收)。

用户可见变化：新增类型化 ELT/FIELD 与字符串位集合生成，保留 NULL、UINT64、简单 Unicode 折叠及 BLOB 返回类型，沿用转换/4 MiB 预算和失败写入原子性；INT32 CAST 按固定 parser 在解析期拒绝。FIELD 的 CHAR/DOUBLE 主键建表 4 处及其 9 处级联不扩修，表头 CR 被 tester 读成 LF 的 2 处已反射确认，保留 failed，不改忽略状态。DECIMAL 位掩码、非有限/越界浮点及未接入二进制数值转换、新函数持久视图仍拒绝，无新依赖、ABI、格式或部署。377 份构建输入与官方输入/tester 不变；最终输入 28 项 Rust、客户端窄测、库 Clippy/build/fmt/inventory 通过，未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核。

以下为各自历史候选，不覆盖本次验收。

Confirmed（字节转换子范围）：同一 `3b52375a…` 串行回放 11 份未改官方原文件。ASCII `41/0/0/0`、ORD `16/0/0/0`、CHAR `21/0/0/0`、UNHEX `7/0/0/0` 新增严格完整通过，**4 份均在原 34 之外**；上一轮 QUOTE/STRCMP/INSERT/FORMAT/LENGTH/REPLACE 六份保持严格通过，不计新增。HEX/UNHEX `138/1/0/0` 仍失败；当前候选严格完整 10、失败 1，无忽略、异常或 infra。四函数子范围通过，11 文件整组、先前五/六文件阶段和字符串整块仍未通过。原 34 只执行 FORMAT/LENGTH/REPLACE，新完整通过 0、另 31 份未执行；全部其余 998 份未在最终候选执行，不与 31 份加总。[逐文件及代码实验](mo-regression.md#2026-11-14-字符串字节转换子范围验收)。

用户可见变化：ASCII 返回 UINT8 首字节，ORD 复用固定 MO 的 UTF-8 字节小端次序，CHAR 保留低字节/NULL 与数值转换规则，UNHEX 保持 BLOB 原字节、奇数补零和非法输入 NULL。CHAR 的 BOOL/日期等拒绝，二进制到数值等未接入转换及新增持久函数视图仍拒绝；无新依赖、ABI、格式或部署。375 份构建输入和官方输入/tester 前后一致；27 项 Rust、客户端窄测、库 Clippy/build/fmt/inventory 通过。HEX 表头拆列保留 failed，不登记为 upstream-ignore。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核。

以下为各自历史候选，不覆盖本次验收。

Confirmed（字符串编辑子范围）：同一 `4e23b53f…` 严格串行执行六份未改官方原文件，QUOTE `18/0/0/0`、STRCMP `50/0/0/0`、INSERT `22/0/0/0`、FORMAT `219/0/0/0`、LENGTH `55/0/0/0`、REPLACE `119/0/0/0` 均严格完整通过，无忽略、异常或 infra。新增完整通过 **3 份，均在原 34 之外**；后三份为回归保持，不重复计数，原 34 新增 0、另 31 份未在最终候选执行。三函数子范围已验收，先前五/六文件阶段和字符串整块仍未通过。官方输入/tester 不改，373 份构建输入一致，不与历史候选加总。[逐文件、源码实验和验证](mo-regression.md#2026-11-14-字符串编辑函数子范围验收)。

用户可见变化：新增控制字符/单引号转义、INT8 字节比较、按 Unicode 字符位置替换，以及 BINARY 字面量的既有 255 字节转换入口；受 4 MiB 预算，NULL 传播，新增持久视图仍拒绝。无依赖、ABI、格式或部署变化。起点 `7986f924…` 的 TEXT 两文件为 96/7/0/0、231/37/0/0，仅保留失败基线，未在最终候选重跑。最终库 Clippy、构建、客户端窄测及 inventory 通过；未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核。

以下为各自历史候选，不覆盖本次验收。

Confirmed（数值 LIKE/OCT NULL/CHAR 写入边界）：当前同一 `7986f924…` 上 FORMAT `219/0/0/0`、LENGTH `55/0/0/0`、REPLACE `119/0/0/0` 严格完整通过；LIKE operator `156/4/0/0`、INSERT with function `40/9/0/0` 仍失败。当前核实严格通过 **3** 份，均为已有通过范围，新增完整通过 **0**；原 34 另 29 份、全部其余 1004 份未在当前候选执行，不与旧候选相加。数值 LIKE、OCT(NULL) 和超长尾空格静默截断已修；五文件阶段/字符串整块仍未通过。34 项相关窄测通过、1 旧读取器条件忽略，库 Clippy/build/fmt/inventory 通过；未跑 make check、1009 或历史守护，完整 wire 未核。原六文件中 REPEAT/RTRIM/LTRIM/SUBSTRING 失败、SPACE 含忽略的历史状态保留，本次未重跑，不提升六文件阶段。[逐文件、实验及剩余缺口](mo-regression.md#2026-11-14-数值-likeoct-null-及-char-写入边界定向核查)。

用户可见变化：CHAR 超长尾空格现在拒绝，合法尾空格及 CHAR(0) 原文保留，旧已截断数据不恢复。数值 LIKE 沿用原匹配器/预算及类型化展示，BOOL/日期/JSON 和未实现复合十进制仍拒绝；OCT 仅补 NULL 绑定。无新依赖、ABI、格式或部署。固定源码 TEXT 来源到大宽度 CHAR/VARCHAR 的特殊放行路径未对齐，本地保留长度检查；不能将此补丁视为完整转换兼容。

以下六文件及更早结果均为各自历史候选，不覆盖本次验收。

Confirmed（指定六文件当前候选）：同一 `c97b8827…` 上 FORMAT `219/0/0/0`、LENGTH `55/0/0/0` 严格完整通过；REPEAT `107/1/0/0`、RTRIM/LTRIM `152/2/0/0`、SUBSTRING `255/4/0/0` 仍失败，SPACE `55/0/2/0` 含忽略。IN 两处投影类型/标签已修，SUBSTRING 不算通过。严格完整通过 **2 份**，相对本轮起点 3fa 新增 FORMAT **1 份**；原 34 另 28 份未跑，不加总历史。三处 tester 拆列与四处 BLOB/旧 VARCHAR 预期冲突已用固定源码、反射实验和实际回放核准，保留 failed，不改为 ignored。六文件阶段与字符串整块未通过。19 项字符串窄测、库 Clippy、构建、fmt、inventory 通过，未跑 make check/1009；完整 wire 元数据未核。直接 IN 投影 BOOL，持久视图/嵌套表达式保留原有类型契约；无新依赖、ABI、格式或部署。[当前逐文件、实验和边界](mo-regression.md#2026-11-14-in-投影修正及指定六文件定向核查)。

以下为历史候选记录，不覆盖本次验收。

Confirmed（FORMAT 有界子范围）：同一 `be039156…` 上 FORMAT `219/0/0/0`、LENGTH `55/0/0/0` 均严格完整通过，无忽略、异常或 infra；相对已提交上一候选 `3fa16f8b…`，新增 FORMAT **1 份**。原 34 另 32 份及历史守护未跑，不与 f9 十文件加总；字符串整块仍未验收。9 项窄测、库 Clippy、构建、fmt、inventory 通过，未跑 make check 或 1009。七组固定 MO/std 数学实验、文本转换和三处诊断均有源码及实际结果。默认 scale 之外的舍入、DECIMAL 舍入、BOOL/二进制数学、非有限结果和新增持久视图仍拒绝，无依赖/ABI/格式或部署变动；完整 wire 元数据未核。REPEAT、RTRIM/LTRIM、SPACE、SUBSTRING 待当前候选复现。[本次逐文件及实验](mo-regression.md#2026-11-14-format-数学组合子范围验收)。

Confirmed（本次有界接续）：最终 `3fa16f8b…` 仅串行回放 LENGTH `55/0/0/0`（新增严格完整通过 **1**）及 FORMAT `207/12/0/0`（仍失败），原 34 另 32 份未执行，无忽略、异常或 infra。前一 `7b9d2722…` 上 SUBSTRING `253/6/0/0`，最终未重跑，不视为当前验收；不继承已推送 `f9e8c78` 的 bbd 十文件通过数。LENGTH 子范围通过，FORMAT 和字符串整块仍未通过。[逐文件及关键缺口](mo-regression.md#2026-11-14-length-子范围及-formatsubstring-定向接续)。

补入无条件 INNER JOIN、单表 HAVING 来源诊断、省略 INTO 的 INSERT、MID/SUBSTR 的 FROM/FOR、嵌套 CAST 标签和文本到 BIGINT 的受检转换；FORMAT 复用固定 MO `pkg/vectorize/format/format.go` 的 locale、数字前缀和 scale/舍入规则，受 4 MiB 预算，非 ASCII 数字和持久函数视图仍拒绝。35 项窄测在前一候选通过，BIGINT 改动后 20 项受影响窄测、最终库 Clippy 和构建通过；8 组源码探针与真实 MySQL 预处理客户端一致，不等于整文件通过。FORMAT 余 8 处数学依赖、1 处文本 MOD 转换、3 处拒绝诊断差异；SUBSTRING 的 IN BOOL 元数据涉及存量视图类型，BLOB 四处旧 VARCHAR 预期与固定源码冲突。未重跑全仓门禁、旧读取器、历史守护或全量，无依赖/ABI/格式/部署变动，未改官方文件或 tester。

Confirmed（十文件子范围）：本轮在同一 `bbd67008…` 二进制上严格串行重跑 SPLIT_PART、CONCAT_WS、LPAD/RPAD、OCTET_LENGTH、REPLACE、REVERSE、SUBSTR、INSTR、MID、SUBSTRING_INDEX 十份未改官方原文件，**10 份严格完整通过**，无忽略、异常或基础设施错误；均属于原 34 目标，另 24 份本轮未执行。这是统一候选上的验收，不是历史冻结结果相加，也不代表字符串整块或 MO 替代完成。368 份构建输入与此前通过 `make check` 的源码一致，本轮仅运行指定原文件，不重跑全仓门禁、历史守护或 1009。按当前明确授权提交推送这部分实现及证据，保留其余限制；完整 wire 元数据仍未核验，ABI 14/v63 不是部署授权。[逐文件与子范围边界](mo-regression.md#2026-11-14-字符串十文件子范围统一验收)。下文未提交冻结描述均为历史时点记录。

Confirmed：最新未提交冻结 `bbd67008…` 只串行回放两份官方原文件：SPLIT_PART 102/0/0/0、预处理事务 101/0/0/0，均严格完整通过，无忽略、异常或基础设施错误。实际 d5f 基线亦均通过，因此原 34 目标本轮新增严格完整通过 **0**；原范围只执行 SPLIT_PART、另 33 份未执行，预处理事务在范围外。其余全部 1007 份及历史守护未跑，不加总旧结果。两文件子阶段通过，字符串整块仍未验收，未提交推送、未跑全量。一次集中 `make check` 返回 0（Rust 433 通过、0 失败、46 条件忽略；Go race/vet、真实客户端及恢复通过），368 份构建输入与回放一致；旧读取器条件项单独执行 0 项，完整 wire 元数据未核验。[逐文件、基线与冻结证据](mo-regression.md#2026-11-14-字符串-dml-准备期绑定共同依赖定向验收)。

本轮补齐支持范围内 DML 的准备期共同绑定：SQL/协议 PREPARE 与普通执行共用目标/schema、WHERE、UPDATE 赋值/默认值和字符串转换类型检查，INSERT VALUES 同样预先绑定目标字符串转换。准备期不扫描、写入或求值执行专用字面量转换，不消耗序号；EXECUTE 重新绑定实际参数、当前 schema 与权限。临时表遮蔽、撤权、DDL 后执行和回滚由内核与真实客户端窄测覆盖；上述两份官方文件仅作功能/事务回归，不能证明完整非法 PREPARE、转换或参数推导兼容。参数仍以 NULL 替换检查形状，完整非字符串赋值转换、TEXT 类型区别、字符集和完整 wire 元数据等缺口保留。无新依赖、ABI 或格式（沿用候选 ABI 14/v63），未部署，未改官方 case/result 或 tester。以下 d5f 与更早段落均为历史候选记录，不覆盖当前二进制。

Confirmed（历史）：未提交冻结 `d5f0c1a7…` 仅串行回放 CONCAT_WS 原文件，53/0/0/0 严格完整通过，无忽略、异常或基础设施错误。实际执行的 e202 基线为 46/7/0/0，原 34 目标新增严格完整通过 1 份，另 33 份、全部其余 1008 份及历史守护未执行，不加总历史结果。单文件子阶段通过，字符串整块仍未验收，未提交推送、未跑全量。`make check` 返回 0（Rust 428 通过、0 失败、46 条件忽略；Go race/vet、真实客户端及恢复检查通过），366 份构建输入与回放一致。旧读取器条件项单独执行 0 项，完整 wire 元数据未核验。[逐文件、失败日志及冻结证据](mo-regression.md#2026-11-13-字符串组合共同依赖定向验收)。

本次接续 ANY_VALUE 的来源类型及首个非 NULL、分组校验与通用列名诊断、DECIMAL64/128 精确加减乘及语句内稳定的 UTC_TIMESTAMP(0–6)，复用已有聚合、数值和时间 owner，无新依赖、ABI 或持久格式（仍 ABI 14/v63）。DECIMAL256、除法/取余、完整浮点/文本/BOOL 混合转换和普通直接字面量类型推导仍受限；动态 UTC 精度与新增表达式持久视图拒绝。TEXT 类型、完整转换/预绑定、字符集、完整协议元数据及其余共同依赖仍有缺口。旧 tester 的标签/零行比较盲区保留，RTRIM/LTRIM、REPEAT 的历史表头拆列失败本轮未重跑、未改忽略状态。设计见 [ADR 0119](adr/0119-string-expansion.md#字符串组合的聚合及精确中间计算接续中)，以下 e202 与更早记录均为历史候选证据。

Confirmed（历史）：未提交冻结候选 `e202c722…` 的两份直接原文件均严格完整通过：SUBSTR 89/0/0/0、MID 91/0/0/0，无忽略、异常或基础设施错误。相对实际执行过的 `eda52db9…`（SUBSTR 85/4、MID 91/0），新增严格完整通过 SUBSTR 1 份，MID 保持；两份均在原 34 目标内，另 32 份、全部其余 1007 份及历史守护未执行，不加总旧候选或重叠范围。两文件子阶段通过，字符串整块仍未验收、未提交推送、未启动 1009 全量。集中 `make check` 通过（Rust 424 通过、0 失败、46 条件忽略；Go race/vet、普通/预处理真实客户端及恢复检查通过），364 份构建输入与官方回放一致。本轮未单独补跑旧读取器条件项，完整协议元数据仍未核验。[逐文件与冻结证据](mo-regression.md#2026-11-13-字符串切片及绑定共同依赖定向验收)。

本组补入切片 CHAR/BLOB 重载、精确位置转换，以及表达式缺列诊断和单表/聚合/JOIN/派生表未命名投影的通用外层括号规则，复用现有 bind、numeric_cast 和字符串 owner，无新依赖、ABI 或持久格式（仍 ABI 14/v63）。TEXT 三参数结果类型仍与未类型化字面量混用，UPDATE PREPARE 仍延后绑定表达式；完整转换/隐式重载、字符集、完整协议元数据、DECIMAL 中间计算/类型化参数、外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE 和完整主键等缺口保留。新增持久切片视图仍拒绝。RTRIM/LTRIM、REPEAT 的 tester 表头拆列历史失败未在新候选重跑，保留原失败记录，未改原 case/result、比较器或 upstream-ignore 状态。

Confirmed（历史）：未提交冻结候选 `8ae8fcf6…` 已补入精确 DECIMAL CAST、整数/等长二进制 AND/OR/XOR 及 DATE 诊断去空白，无新依赖、ABI 或持久格式（沿用 ABI 14/v63）。`make check` 通过（Rust 420 通过、46 条件忽略；Go race/vet、普通/预处理真实客户端及恢复通过），本轮未单独执行旧读取器条件项。只串行回放两份未改官方原文件：REVERSE 79/0/0/0 保持严格完整通过，RTRIM/LTRIM 152/2/0/0 仍失败；无忽略、异常或基础设施错误。原 34 本轮新增严格完整通过 **0**，另 32 份、全部其余 1007 份及历史守护未执行，不加总旧结果。剩余第 173、174 行为固定 tester 表头拆列，仍记失败；旧特殊字符标签跳过及旧错误文本被解析为零行表的比较盲区也已独立复现，匹配数不能证明完整元数据或旧拒绝行为一致。两文件阶段和字符串整块仍未通过验收，未提交推送、未启动全量。FLOAT/DOUBLE 到 DECIMAL、完整转换/隐式重载、字符集、完整协议元数据、位聚合、通用 DECIMAL 中间计算/类型化参数，以及外键及级联、CTE、持久 JOIN 视图、LOAD_FILE、完整主键等缺口保留。[当前逐文件、比较盲区与冻结证据](mo-regression.md#2026-11-13-字符串数值转换及位运算共同依赖定向验收)。以下 `0ea7413d…` 等均为各自历史冻结结果，不覆盖当前候选；历史 45 份 passed 守护中严格 42、含忽略 3 本轮均未重跑。

Confirmed（历史）：未提交冻结 `0ea7413d…` 接续 Unicode 库/表/列/索引/视图名及 v63 门禁，集中工程检查通过（Rust 417 通过、46 条件忽略；Go race/vet、真实客户端及恢复通过），真实 v62 拒读四场景单独通过。只跑两份未改官方原文件：REVERSE 79/0/0/0，新增严格完整通过 1 份；RTRIM/LTRIM 147/7/0/0，仍失败；无上游忽略、异常或基础设施错误。两份均在原 34 内，另 32 份、全部其余 1007 份及历史守护未执行；不与旧候选加总。两文件阶段及字符串整块仍未验收通过，未提交推送、未跑全量。失败涉及 DECIMAL CAST、位运算/旧诊断、日期错误空白及独立复现的固定 tester 表头拆列，全部保留失败。完整协议元数据未核验。[当前逐文件证据与边界](mo-regression.md#2026-11-13-unicode-名称共同依赖定向验收)。下列 e62c97ac 等均为历史冻结记录，不覆盖当前候选。

Confirmed：未提交冻结候选 `e62c97ac…` 的四份直接官方原文件均严格完整通过：REPLACE 119/0/0/0、INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0、LOCATE 95/0/0/0，无忽略、异常或基础设施错误。原 34 目标实际执行三份、新增严格完整通过 REPLACE 1 份，另 31 份未执行；LOCATE 在范围外。其余全部 1005 份及历史守护未重跑，不与旧候选或重叠范围加总。四文件子阶段通过，字符串整块仍未验收、未提交推送、未启动 1009 全量。工程门禁通过（Rust 409 通过、45 条件忽略；Go race/vet、真实客户端及恢复通过），真实 v61 读取器拒读 v62 已单独通过；其余旧读取器条件项未逐一补跑，完整协议元数据仍未核验。[逐文件与冻结证据](mo-regression.md#2026-11-13-replace-目录与时间提取共同依赖定向验收)。 本组实现持久列注释及 v62 读取门禁、分来源 EXTRACT、文本除法/DIV，以及列依赖 UPDATE/显式投影 INSERT SELECT 的文本超长诊断。现有检查、常量与直接 VALUES 路径及失败原子性保持，无新增依赖或 ABI。完整转换、字符集、完整协议元数据、外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE、完整主键、DECIMAL 中间计算与类型化参数等关键缺口继续保留。

前一冻结 `8379a7e3…` 工程门禁通过（Rust 408 通过、45 条件忽略），同组四文件中 REPLACE 118/1/0/0，其余三份严格通过；该阶段失败证据保留，不与本候选加总。唯一 REPLACE 差异是 UPDATE 超长 CHAR 的列来源转换诊断，原非法写入已被拒绝；对照固定 MO `strToStr/formatCastError` 与原 result 后修正。常量表达式、显式 CAST、数字来源、二进制目标及 wildcard 投影的完整转换诊断仍有缺口，未扩大成功写入范围。

上一冻结候选 `61d323a6…` 的会话临时表与解析共同依赖已通过工程门禁（Rust 401 通过、44 条件忽略；Go race/vet、真实客户端及恢复通过）及三份直接官方原文件：INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0、LOCATE 95/0/0/0，均严格完整通过，无忽略、异常或基础设施错误。新增 LOCATE 在原 34 目标之外，原范围只执行两份、新增严格完整通过 0、另 32 份未执行；其余 1006 份及历史守护未重跑，不加总。三文件子阶段通过，字符串整块仍未验收，未提交推送、未启动全量。有限临时表复用 redb 和原执行/权限路径，覆盖遮蔽、事务保存点、数据库删建代际、持久视图隔离及关闭会话；临时 ALTER/TRUNCATE/后建索引/DROP TEMPORARY TABLE、CTAS、外键等仍拒绝。语法适配保留本地预算错误，不宣称全部 MO parser 文案对齐。本接续无新 ABI/格式，旧读取器未补跑，完整转换、字符集及完整协议元数据仍未闭环。[当前候选证据](mo-regression.md#2026-11-13-会话临时表及解析共同依赖定向验收)；下列冻结结果不覆盖新源码。

上一冻结候选 `9963233b…` 已补入类型化文本赋值、默认值归一及直接字面量/列数检查，复用已有转换，无新 ABI 或持久格式。工程门禁通过（Rust 393 通过、44 条件忽略；Go race/vet、真实客户端及恢复通过），旧读取器未单独补跑。仅运行三份官方原文件：INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0、LOCATE 82/13/0/0，严格完整通过 2、失败 1；无忽略、异常或基础设施错误。原 34 只执行两份，新增严格完整通过 SUBSTRING_INDEX 1 份，另 32 份未执行；LOCATE 在原范围外。其余 1006 份及历史守护未重跑，不加总旧候选或重叠范围；三文件阶段及整块仍未通过，未提交推送、未启动全量。LOCATE 剩余解析文案、临时表建表拒绝及 11 处级联；完整转换、字符集和协议元数据仍未对齐。`make inventory` 为 343 个代码文件、77057 行。[本候选逐文件证据](mo-regression.md#2026-11-13-类型化字符串赋值共同依赖定向验收)。下文均为各自冻结历史，不能作为本候选验收。

此前冻结候选 `0d5922df…` 三份直接官方原文件为 INSTR 91/0/0/0、SUBSTRING_INDEX 95/2/0/0、LOCATE 80/15/0/0（匹配/失败/忽略/异常）；严格完整通过 1 份、失败 2 份，无忽略、异常或基础设施错误。原 34 只执行两份，新增严格完整通过 INSTR 1 份，另 32 份未执行；LOCATE 在原范围之外。其余 1006 份及历史守护未重跑，不与前一搜索候选或重叠范围加总。三文件阶段及整块未通过，未提交推送、未启动全量。独立单列标量子查询和 ISNULL 复用原事务/鉴权/预算路径，空查询返回 NULL，多行显式报错，类型和原始字节保留；相关、行值、LIMIT、新持久视图及 UPDATE/DELETE/VALUES 子查询仍拒绝。最终 `make check` 返回 0，Rust 389 通过、44 条件忽略，Go race/vet、真实客户端和恢复检查通过；旧读取器条件测试未单独重跑。`make inventory` 为 342 个代码文件、76657 行，逐文件行数、边界与无环检查通过。[逐文件与工程证据](mo-regression.md#2026-11-13-字符串标量表达式共同依赖定向验收)。


搜索冻结候选：同一字符串扩展块已接入 REPLACE、INSTR/LOCATE、SUBSTRING_INDEX 及共用 FIND_IN_SET/FINDINSET、EMPTY、STARTSWITH/ENDSWITH、BIN；原始字节、Unicode 字符位置及各重载计数转换按固定 MO 源码区分。同组 DATE_FORMAT 常用 token、标量 ABS 子集及 UINT64 MOD 已接入；与 BIGINT 组合的 MOD 以 i128 精确计算并返回 DECIMAL(38,0)，通用 DECIMAL 运算、周格式等仍拒绝。`memchr 2.8.3` 提升为直接依赖，无 ABI/持久格式变动，新函数持久视图和未实现数值转换仍拒绝。该搜索候选的工程门禁与六文件结果见上段；后续标量接续须独立验收，下文 SHA `35d38860…` 的更早冻结结果也不能覆盖新源码。未启动全量，整块未交付。见 [ADR 0119](adr/0119-string-expansion.md#搜索替换及切分共同能力接续实施中)。

字面量冻结候选 `35d38860…` 补齐字符串扩展的位字面量及 DATE/TIME/TIMESTAMP 单参数转换入口；B'...' 与 0b... 保留原始字节宽度，数值上下文有限接入受检转换，新表达式持久视图仍拒绝。下文 SHA `473b4333…` 的工程及官方 6 文件结果是冻结历史，不能覆盖此后源码；新入口的定向验收见下段，整块未通过验收，未启动全量。设计与范围见 [ADR 0119](adr/0119-string-expansion.md#字面量共同入口接续实施中)。

此前冻结候选 SHA `35d38860…` 仅串行运行 4 份直接相关官方原文件：严格完整通过 2 份、失败 2 份。其余 1005 份未执行，原 34 目标中另 32 份未执行；历史守护未重跑，不与旧候选或重叠范围加总。整块尚未验收通过，未提交推送、未启动 1009 全量。最终 `make check` 返回 0：Rust 381 通过、44 条件忽略，Python 18 项、格式、Clippy、发布构建、Go race/vet、真实客户端及 native/SQL 强杀恢复检查通过。真实 v60 读取器拒读 v61 的建表/ALTER/视图条件测试已单独通过；其余旧读取器条件项未逐一补跑。`make inventory` 为 341 个代码文件、75486 行，逐文件物理行数、跨语言边界及模块无环检查通过。 固定 tester 旧格式不比较全部 wire 属性，完整协议元数据仍未对齐。[逐文件和限制](mo-regression.md#2026-11-13-字符串扩展字面量共同入口定向验收)。

最终目标是 MO 的对外能力对齐；以下分期顺序不构成永久删减。
当前有真实 MySQL 客户端可连接的本地 SQL/事务/精确向量子集，**不能替代 MO**。
领域缺口、原始 case、依赖与竞品取舍见[全功能缺口账本](full-capability-gaps.md)。
尚无通过完整业务验收的可切换应用；源码/用例复用与数据库切换分别评估，见 [历史 MO 复用与拓扑评估](archive/2026-12-17/mo-reuse-and-topology-assessment.md)。
最终争取已验收应用只调整连接配置，但已有数据/权限/历史仍需迁移。旧 CN/TN/LogService 混跑、磁盘格式和原集群滚动升级不属于内部兼容目标。

## 基线与证据口径

参考版本固定于 [`upstream/matrixone.toml`](../upstream/matrixone.toml)：
`matrixorigin/matrixone@f964de9bf3494da9afed7e001f0b44ba23b6f8eb`。
基线是当前检查的源码，不等于本机运行镜像，也不保证涵盖所有 MO 商业服务。
2026-11-10 只读观察：本地 matrixflow-mo 为 matrixorigin/matrixone:4.2.8，linux/arm64，镜像 digest `sha256:eec6cee1ab0d1ddaa5c81cbc9d79ef6a59ecf13f2b5835631ef3b03ee6822fc6`；未读取其凭证或业务数据。使用同镜像独立实例完成部分目录、重复键、Unicode 和会话事务差分，见 [目录证据](../compatibility/results/2026-11-10-catalog-wire-macos-arm64.json)和[事务证据](../compatibility/results/2026-11-10-autocommit-macos-arm64.json)。镜像无 OCI revision 标签，与参考源码是否同版仍为 Unverified。

**Confirmed：** 已查看的源码存在 parser/plan/compile/vm/TAE、向量和全文实现；
[`test/distributed/cases`](https://github.com/matrixorigin/matrixone/tree/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases)
含 775 个 `.sql`、234 个 `.test`，共 1009 个文件及下表领域目录。已接入固定官方测试器，实际结果见 [MO 回归记录](mo-regression.md)；文件进入执行不等于其中的语句都执行或通过。

**Unverified：** 全部测试在参考版本的运行结果、具体并发隔离语义、真实业务 SQL 覆盖率、生产迁移与性能收益。
README 的产品能力描述只用于列出范围，不代替行为证据。
MO 与 MySQL 并非所有行为一致，见
[`mysql-compatibility-exceptions.md`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/docs/cn/mysql-compatibility-exceptions.md)。
因此“客户端使用 MySQL 协议”不能作为 SQL 完全兼容的证明。

## 状态定义

| 状态 | 含义 |
|---|---|
| Planned | 已规划，无对应实现 |
| Implemented | 已有实现，尚未完成该能力的验收 |
| Verified | 指定版本、配置与范围内的验收通过；须关联证据 |
| Gap | 已发现可复现的对外差异，必须登记用例与处理阶段 |
| Unverified | 目标语义或环境缺少证据，需调查，不能直接推定兼容 |

状态必须细化到具体行为/用例，不能用一条 SELECT 通过把整行能力改为 Verified。
源码证据状态与新实现状态分开维护；尚未实现不等同于发现具体实现 bug。

此前未提交字符串扩展候选（SHA `6a29e56a…`）仅定向运行三份直接官方原文件：LPAD/RPAD 新增严格完整通过 1 份，SPACE passed 含 2 条上游忽略，REPEAT 仍有 1 处固定 tester 的旧格式表头解析失败。三文件阶段未全部通过，不提交宣称交付；其他 1006 份（含原目标另 31 份）未运行，历史 42 份严格通过及 3 份含忽略守护未在该候选重跑，不与本轮加总。未启动 1009 全量；[证据与限制](mo-regression.md#2026-11-13-字符串扩展共同依赖定向验收)。

该旧候选最终 `make check` 通过，Rust 366 通过、43 条件忽略；旧读取器条件测试未单独运行。源码、二进制、Rust 归档及官方输入摘要与该次定向验收证据一致。

最终候选（SHA `473b4333…`）集中执行 6 份直接原文件：严格完整通过 2、失败 4，无忽略、异常或基础设施错误；其余 1003 份（含原 34 目标另 31 份）未执行，历史守护未重跑。整块未通过验收，未提交推送、未启动全量。 BINARY/VARBINARY/BLOB 持久列、类型化转换和原始字节组合、HEX、有效 UTF-8 LIKE 及 UINT64 结果赋值已有有限实现，首次持久化二进制 schema 同事务升至 v61，旧读取器拒读；删除后不降级。最终 `make check` 返回 0，Rust 377 通过、44 条件忽略，Go race/vet、真实客户端及恢复检查通过；真实 v60 读取器拒读 v61 单独通过，其余条件项未逐一补跑。 非 UTF-8 文本列赋值与 LIKE、完整转换、字符集和协议元数据仍受限；见 [ADR 0119](adr/0119-string-expansion.md) 和[最终定向记录](mo-regression.md#2026-11-13-字符串扩展二进制列与表达式定向验收)。

密码历史次数与时间间隔已有[租户级子集](adr/0069-password-history.md)，敏感历史摘要不向 SQL 投影；MO 对应目录查询、现代抗离线猜测哈希和完整密码管理仍是缺口。首次设置历史变量或保存非默认 host 升级至 v39，旧版拒读，升级前需要一致备份。

数值 `CAST` 支持整数、浮点和字符串到数值类型的有限转换及 SIGNED/UNSIGNED 别名；浮点文本中的十六进制前缀或下划线暂明确拒绝，精度、二进制、DECIMAL、日期时间、部分特殊值、持久视图和完整错误/元数据仍有缺口。转换与列赋值规则独立，官方用例和隔离参考中的差异见 [ADR 0116](adr/0116-numeric-cast.md)。

标量 `/`、`DIV`、`%` 与 `MOD` 支持有限整数和浮点子集；普通查询除零返回 NULL。会话 `sql_mode` 支持 `ERROR_FOR_DIVISION_BY_ZERO`、`NO_AUTO_VALUE_ON_ZERO`、`STRICT_TRANS_TABLES` 三成员的字符串、DEFAULT、TEXT 用户变量及已支持标量表达式赋值和 readback，按 MO SET 顺序规范化并原子拒绝未知成员；DML 仅在严格模式与除零错误模式同时开启时返回 1365。NO_AUTO 模式下 INSERT 显式零保留且不消耗序号，NULL/省略仍生成，UPDATE 保持独立规则。INSERT IGNORE 复用共同冲突状态机跳过持久或批内主键/唯一键冲突，被忽略行仍消耗自增序号，严格模式下除零写为 NULL；NOT NULL、列数及其他非冲突错误保持失败。GLOBAL 写入、其它模式、LOAD DATA、含未显式转换小数字面量的嵌套表达式、DECIMAL 列、部分混合数值和持久视图仍明确拒绝；完整 SQL 模式、元数据及类型规则未对齐。参考及边界见 [ADR 0117](adr/0117-scalar-division.md)、[ADR 0142](adr/0142-session-sql-mode.md) 和 [ADR 0143](adr/0143-insert-ignore.md)。

`YEAR`、`MONTH`、`DAY`、`DAYOFMONTH`、`DAYOFWEEK`、`DAYOFYEAR`、`WEEKDAY`、`QUARTER`、`HOUR`、`MINUTE`、`SECOND` 和 `MICROSECOND` 有有限日期时间字段提取子集，TIMESTAMP 按会话时区处理；部分类型转换、持久视图、完整错误和元数据仍有差异。TIME 超过 24 小时的 `HOUR` 以固定 MO 源码的取模行为为基线，与隔离 4.2.8 镜像探针不同；镜像和源码是否同版未核实。参考、边界与原用例见 [ADR 0118](adr/0118-temporal-components.md)。

数据库和表目录查询支持 `LIKE`、有限 `WHERE`，以及 `SHOW TABLES FROM/IN` 指定库；复用租户事务视图和指定库的权限检查。`SHOW FULL TABLES`、参数化过滤、快照和发布订阅等仍未实现，结果元数据与隔离 MO 参考仍不同；范围、参考及原始回归见 [ADR 0105](adr/0105-show-catalog-filters.md)。

SELECT 中独立及相关的 `EXISTS` / `NOT EXISTS`、单列和行值 `IN` / `NOT IN` 有有限实现，相关标量子查询也可按外层行求值。本地列优先后沿外层作用域链绑定，相关条目逐行执行，独立条目复用缓存；行值 IN 使用逐列三态比较和有界复合键探测，含 NULL 右行残差复验，不兼容类型回退原扫描预算。普通 `EXISTS` 跳过未使用的投影；含聚合和 HAVING 的表达式消除、数字序号排序等仍有已知求值差异。通用 UNION、双重括号标量 IN、LATERAL/相关派生表、标量子查询完整能力、UPDATE/DELETE 谓词及持久视图、完整类型转换及资源溢写仍未完成；预算、参考和差异见 [ADR 0106](adr/0106-independent-predicate-subqueries.md)。

`INSERT ... SELECT` 有有限实现：复用既有查询能力，在写入前于同一事务视图物化来源，预处理和执行时检查目标与来源权限。自读、失败原子性、空结果列数和事务回滚有定向覆盖；大于 4 MiB 的来源结果拒绝，CTE、UNION、完整表函数、冲突更新和完整类型转换仍未实现。INSERT IGNORE 的来源复用同一物化路径，并在写入时跳过主键/唯一键冲突，规则与限制见 [ADR 0143](adr/0143-insert-ignore.md)。非相关整数 `generate_series` 来源支持已有过滤、聚合、JOIN、预处理及写入路径；日期时间系列、相关 APPLY、其他表函数、流式大结果和部分参数类型仍是缺口，详见 [ADR 0115](adr/0115-integer-series.md)。多次插入可使表超过既有查询扫描预算；删表和删库已改为事务内范围清理，限制见 [ADR 0114](adr/0114-range-cleanup.md)。单写者事务与 MO 并发重试不同。NULL 与列数错误码、元数据同隔离 MO 参考有差异；范围和参考见 [ADR 0113](adr/0113-insert-select.md)。

## 能力与替代门禁

下表源码路径均相对 MO 参考提交；测试目录相对 `test/distributed/cases/`。
下表中的 P0–P7 沿用[历史计划](archive/2026-12-17/roadmap.md)。当前顺序及阶段门槛见[开发路线](roadmap.md)。未列出的新能力应在跟进上游时补入，不视为默认不支持。

| 对外能力 | 已核对的基线位置 / 测试目录 | 本项目状态 | 验收重点 / 阶段 |
|---|---|---|---|
| Go/Rust 原生版本协商 | 本仓库 `native_test.go`、bridge 单测、[ABI 13/14 双向交叉链接](adr/0119-string-expansion.md)、[历史版本实验](adr/0038-system-bootstrap-credentials.md) | [主线 ABI 15.3](native-api.md)。以下是历史 ABI 14.0 候选记录。13.x Go/14.x Rust 及 14.x Go/13.x Rust 均启动拒绝，同版本控制组通过；历史版本混用范围见相应 ADR | Go 检查主版本；能力位只覆盖本地 SQL/精确 f32/f64 向量/signed 自增/VARCHAR 子集；P0/P1 |
| MySQL 协议、驱动与 ORM | `pkg/frontend/`；`prepare`、`system_variable` | Connector/J 8.0.15 默认会话状态选项下的基础事务子集 Verified；服务端预处理复用类型时逐次解码参数，[ADR 0082](adr/0082-decimal-columns.md)；完整能力 Planned | 握手/认证、包边界、字符编码、预处理、metadata、错误；单 wire 命令和 SQL 文本各固定 4 MiB、native JSON 请求固定 8 MiB、每语句长参数固定 4 MiB、单次 native 帧固定 8 MiB；语句结果按帧续传，不再以 8 MiB 作为排序工作集或结果总量，见 [ADR 0183](adr/0183-sort-workspace-and-result-frames.md)。超限行为及静态 `max_allowed_packet=4194304` 与 MO 动态语义不一致；连接数默认 32、启动可设 1–64，超限断连且无 SQL 动态设置；P1/P2，[ADR 0017](adr/0017-mysql-packet-budget.md)、[ADR 0029](adr/0029-public-and-role-membership.md) |
| SQL 方言、类型、NULL、转换 | `pkg/sql/parsers/`、`pkg/sql/plan/`；`dtype`、`expression`、`charset_collation`、`pg_cast` | 子集 Verified；完整类型 Gap | 不止语法，含精度、排序、时区和错误；P1/P2 |
| DDL、目录、系统表 | `ddl`、`database`、`table`、`metadata`、`view`、`temporary` | 建库/删库/建表与目录查询子集 Verified；普通自动提交重名建库准入单独取证；系统表/DDL 提交 Gap | 冻结普通件 `aafc5cfb…` 在鉴权后按当前租户目录快速拒绝重名，`atomicity.sql:130` 恢复严格比较。新库、显式事务与 `IF NOT EXISTS` 均沿用原写路径。[证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#普通重名建库的写者准入)。大小写、metadata、建库影响行数、显式 DROP 后重建及完整目录语义仍有差异；P1/P2 |
| DML、主键、约束和索引 | `dml`、`replace_statement`、`foreign_key`、`auto_increment`、`sequence`、`fake_pk` | BOOL、整数、DATE、DATETIME、TIMESTAMP 或 TIME 单列主键、无主键重复行 CRUD、有限整数自增及二级索引子集；非自增单列主键更新支持有限子集；完整自增/其他约束/索引 Gap | 二级索引条目事务性维护并检查唯一性，可展示、创建和删除已支持索引；部分主键与二级索引已接入查询访问路径，外键已有目录和写入检查子集。完整索引选择、ALTER INDEX、独立 INDEX 权限和其余外键语义仍有缺口。删除与回滚、范围清理和参考差异见 [ADR 0094](adr/0094-drop-index.md)、[ADR 0114](adr/0114-range-cleanup.md)，其余见 [ADR 0091](adr/0091-secondary-indexes.md)、[ADR 0092](adr/0092-show-index.md)、[ADR 0093](adr/0093-create-index.md)；P1/P2 |
| 事务与隔离、锁、取消 | `pkg/vm/engine/tae/`；`optimistic`、`pessimistic_transaction`、`disttae` | 自动提交、隐式及显式事务、RC 语句快照、受限并发点写和部分事务 DDL 已实现；完整 MO 事务语义仍有缺口 | 显式事务 DDL 限制见 [ADR 0095](adr/0095-explicit-transaction-ddl.md)。Rocks 同步提交，受限整数主键范围锁及主键点写支持并发；部分整数索引点写在符合准入条件时使用唯一值锁，其他形状仍走排他路径，见 [ADR 0174](adr/0174-local-row-locks.md)。适用空表文本 LOAD 可分段封存并统一发布；仅物理代封存受累计预算限制，普通原生写批、历史暂存、总内存和磁盘无事务整体上限，孤儿仅在重开时保守回收。通用工作区及未决资源契约见 [ADR 0175](adr/0175-rocks-load-workspace.md)。P1/P2/P6 |
| 连接、聚合、子查询、CTE、窗口 | `join`、`subquery`、`cte`、`recursive_cte`、`window`、`union`、`time_window` | 普通表及非 LATERAL 派生来源有界连接、COUNT/MIN/MAX/SUM/AVG/GROUP_CONCAT/ANY_VALUE、有界分组、派生表及独立/相关谓词子查询有子集；完整连接、聚合和其他查询形态仍未完成 | [ADR 0099](adr/0099-bounded-table-joins.md)：普通表及非 LATERAL 派生来源以递归 Node 树支持括号、逗号/CROSS 与 ON 内外连接，逐层绑定 ON、逐表鉴权并限定来源数和工作量；普通连接和部分分组已有外部溢写路径。复杂连接、LATERAL、部分多来源视图和完整子查询去关联仍需补齐，虚拟系统目录按既有投影接入。[ADR 0103](adr/0103-derived-table-sources.md)：单个非 LATERAL 派生来源复用同一事务视图和逐表鉴权，支持嵌套、部分列别名及既有分组；LATERAL、完整相关子查询和持久视图的派生来源待补，内层结果累计超 4 MiB 拒绝。[ADR 0106](adr/0106-independent-predicate-subqueries.md)记录独立及相关谓词子查询的作用域、权限、逻辑预算和剩余查询形状缺口。[ADR 0078](adr/0078-bounded-grouped-aggregation.md)、[ADR 0098](adr/0098-numeric-aggregates.md)：过滤、NULL、单表达式 DISTINCT、组键/别名/位置、HAVING、排序、prepare/参数和授权撤销已有有限路径；早期分组预算及限制见相应 ADR，现有部分分组路径支持溢写。数值聚合以固定源码的整数返回类型为基线，与所测 4.2.8 镜像不同；持久分组和聚合的受限范围见[持久绑定视图](adr/persisted-bound-views.md)。完整类型/转换、collation、标签及错误待对齐。官方结果见[回归记录](mo-regression.md)；P3 |
| 优化器、统计、EXPLAIN、计划缓存 | `optimizer`、`analyze`、`hint`、`plan_cache` | 现有绑定计划具备部分统计估算、谓词下推及访问路径选择。RocksDB 有投影读取、DATE 块裁剪和安全的内连接运行时过滤，单有符号整数等值键有批探测子集 | 统一块统计与代价选择、通用子查询去关联、复合键和更多类型的批探测、计划可观测性和缓存失效；P3，[ADR 0173](adr/0173-rocksdb-sql.md) |
| 多租户、账号、角色、权限 | `tenant`、`security`、`zz_accesscontrol`、`sql_inject` | 账号、初始管理员、系统及非系统普通用户默认角色、库/表所有权和有限删除有子集；部分[原始文件通过](mo-regression.md#单机提交可见性屏障阶段复测)，完整账号与连接能力 Gap | public 与批量用户直接角色成员仅有子集（[ADR 0032](adr/0032-batch-role-membership.md)），多级继承仅支持部分建库和对象权限（[ADR 0033](adr/0033-role-inheritance.md)），普通用户会话支持有限主副角色切换（[ADR 0034](adr/0034-set-role.md)、[ADR 0036](adr/0036-secondary-roles.md)），库级建表授权/撤销有子集（[ADR 0035](adr/0035-database-create-table-grants.md)）；管理员及事务角色切换、完整副角色、其他通用对象授权、账号状态、主动断连、所有对象与旁路隔离、完整撤权及重绑定待实现；P2，[ADR 0029](adr/0029-public-and-role-membership.md) |
| 数组、向量类型/函数及检索 | `pkg/vectorindex/`；`array`、`vector` | VECF32/VECF64、CAST、算术/比较、向量 abs/sqrt、切片、距离、范数、余弦、负内积与归一化子集已实现。持久 IVFFlat 已接入 SQL DDL 与近邻计划，见 [ADR 0153](adr/0153-transactional-ivfflat.md)。其他 ANN 和完整融合仍有缺口 | array 795/1272、vector 352/974 语句匹配，整体失败；标量重载、余弦批处理及部分输入/错误仍有差异；P4 完整 SQL/融合验收 |
| 全文与融合查询 | `pkg/fulltext/`；`fulltext` | default/ngram、自然语言/布尔 MATCH、TF-IDF/BM25 与当前事务行集子集 Verified；完整全文/融合 Gap | [本块六份官方回放](mo-regression.md#2026-11-16-fulltext-defaultngram-分词match-评分与事务行集)仅 index metadata 严格完整通过。已补 [default 持久 posting](adr/0152-parameterized-fulltext-match.md) 的受限子集。JSON/gojieba、索引的完整分词与统计、JOIN/派生/视图、LOAD DATA/EXPLAIN、关联与资源治理待对齐；P4 |
| JSON、地理与扩展函数 | `function`、`geo`、`dtype` | JSON 列子集 Verified；函数和地理 Planned | 函数、返回类型和异常；函数清单需逐项提取；P2/P5 |
| LOAD/导入导出、Stage、外部数据 | `load_data`、`stage`、`save_query_result`、`query_result` | 本地文本、Parquet 和部分 S3 Parquet 已接入 SQL。历史分批 SF1 已运行。[Rocks 空表分段导入](adr/0175-rocks-load-workspace.md)已进入符合准入条件的文本 LOAD；其余目标使用现有原生写集，单语句限制不构成事务总预算 | 随同一提交生成列块、不可达代回收及剩余格式、Stage 和导出。P5，[ADR 0168](adr/0168-parquet-load-data.md) |
| UDF、过程及插件能力 | `udf`、`procedure`、`plugin` | Planned | 语言/协议覆盖、资源限制、安全与错误；P5 |
| 备份/恢复、增量与灾难恢复 | `pkg/sql/parsers/tree/backup.go`；`snapshot`、`pitr` | Planned | 一致性点、格式、故障中断与恢复后校验；P5 |
| 快照、时间旅行、分支/合并 | `snapshot`、`pitr`、`git4data` | [持久命名快照及恢复](adr/0172-durable-account-cluster-snapshots.md)、[直接父子分支合并](adr/data-branch-create-table.md)和 [Rocks PITR](adr/0176-table-pitr.md)各有受限子集；PITR 账户/库/表策略对受支持表继承行历史，可按策略恢复单表，并支持持久目录和按创建账户的 SHOW；新行历史记录物理及逻辑提交时点。数据库策略覆盖的已删普通表有受限生命周期恢复，详见任务 RESULT。 | 集群策略、复杂表、通用历史目录、库/账户整体及跨账户恢复仍未实现；共享 RC 写入下的提交顺序、通用分支图、历史保留与 GC、复杂依赖与租户权限；P5 |
| 发布订阅及变更交换 | `publication_subscription` | [单实例发布订阅](adr/0169-publication-subscription.md)已有跨账户只读访问子集。CDC 和跨实例契约 Unverified | 位点、顺序、重放、租户与保留关系；P5 |
| 分布式存储、事务及扩缩容 | `disttae`、`pkg/vm/engine/tae/`；节点协议专项调查 | Planned；故障语义 Unverified | fencing、副本、跨片提交、分区与恢复；P6 |
| 运维、配置、指标和系统任务 | `system`、`system_variable`、`task`、`feature_limit` | Planned | 可服务状态、参数、关闭、资源限制与外部管理契约；贯穿各阶段 |
| 应用替换、数据迁移与回退 | 需引入实际应用查询/驱动清单 | Planned；业务覆盖 Unverified | 迁移前后数据、并发行为、性能及故障演练；P7 |

以上为领域清单，不是完整 SQL/函数枚举。P1/P2 必须从上游测试和真实调用中生成更细的机器可执行清单。

已结束的 P1 组件实验（批量求和、协作取消、存储对照和向量检索样例）不再保留独立入口或结果目录。那些结果不是 MO SQL 差分通过，不能将领域状态整体提升为 Verified。
云平台私有控制面不从开源仓库推定存在；如应用依赖对应接口，将其登记为额外待验证外部契约。
内部节点端口与拓扑不要求照搬，但客户端实际依赖的管理/监控接口不能静默取消。

## 差分测试规则

每条能力记录应含：目标 MO SHA/镜像摘要、查询/协议输入、前置数据/配置、预期类型及结果、错误码/SQLSTATE、事务状态、本项目版本、原始证据和结论。
参考服务以独立临时实例运行，避免污染本机正在使用的 MO；不以版本不一致的本机实例自动生成权威结果。
运行器必须理解上游 case 的账号切换、等待、并发和结果规则，不能只按分号切 SQL。
现由固定版本 mo-tester 处理这些规则；唯一比较器补丁为列数不等时返回 false，避免越界终止。原始 SQL/result 不改写，默认 metadata 比较保留并服从上游用例指令；已有 issue/skip 单列。认证失败后的未执行、解析异常、超时、工具预备/清理失败均不能算通过。按领域隔离用于发现缺口，不能替代跨领域、完整服务与隔离 MO 参考实例验收。

结果比较需区分有序结果与无序多重集；后者保留重复项。
精确比较类型、NULL、decimal 和错误，不默认把所有数值转 float；近似向量召回使用明确阈值和精确基线。
不得把偶发超时、权限错误或损坏错误归一化成“环境差异”后忽略。
一致性用历史与故障测试验证，不只比较最终表内容。

## 差异与升级记录

列存与可暂存 DML 的普通/唯一二级索引维护共用语句私有增量。`22866ded…` 在本机 macOS ARM64 的独立实例验证 100,000 行单索引写入、60,000 行混合索引写入、尾部唯一冲突、双连接可见性及回滚。同件验证提交前和收到提交确认后强杀重开的基表与索引一致性，配套 `make check`、16 路 RESTORE 和普通制品重建同字节核对通过；`optimizer/index.test` 第 7、8、12 行和 `disttae` 范围过滤原件第 6、7 行恢复正式匹配。完整索引 DML 仍为 Gap：复合键批量写入与大整表删除触发索引增量预算，十万行索引 UPDATE 仍有客户端超时。DML 定向原件与正式全套保持失败。[ADR 0091](adr/0091-secondary-indexes.md#列存和可暂存-dml-的大语句索引写集)；[普通制品、真实客户端和回放证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#列存大语句的二级索引写集)。

密码强度已实现租户级 `validate_password` 创建/改密子集：策略变量原始文件已通过，密码错误不会回显候选密码，与 MO 文案不同。登录重试及临时锁已有[单机子集](adr/0067-login-retry.md)，原始重试文件仍有失败；历史及有效期等仍为 Gap。持久化格式、旧程序拒读和官方回归分别见 [ADR 0066](adr/0066-password-validation.md)、[ADR 0067](adr/0067-login-retry.md)及[回归记录](mo-regression.md#认证重试阶段复测)。

当前可执行子集（Verified 仅指标明范围；部分样例的 MO 差分另行列出，不代表整领域通过）：

`BETWEEN` / `NOT BETWEEN` 已接入现有标量比较、过滤、连接条件、写入谓词与参数子集；元组、完整混合类型转换和持久视图定义仍未支持，范围与参考见 [ADR 0100](adr/0100-bounded-between.md)。

`LIKE` / `NOT LIKE` 支持有限文本模式、有效 UTF-8 的二进制输入（含零字节）、NULL、过滤、连接和写入谓词、预处理参数；普通 SQL 字符串保留 `\_`、`\%`。单次模式及匹配资源有上限，旧视图按旧语义读取；非 UTF-8 输入明确拒绝；显式 ESCAPE、非 ASCII ILIKE、MO 常量模式的部分字节优化、完整类型转换和排序规则仍未对齐，范围与参考见 [ADR 0101](adr/0101-like-and-string-escapes.md)。

`CASE`、`IF`、`IFNULL`、`COALESCE` 和 `NULLIF` 支持有限整数、文本、布尔及 NULL 表达式；先绑定所有分支，再求值选中分支。混合有符号/无符号结果、布尔与整数的简单 CASE/NULLIF 比较、完整类型转换和持久视图定义等尚未支持；`CASE WHEN ?` 预处理形状也有缺口。具体边界与参考见 [ADR 0102](adr/0102-conditional-expressions.md)，官方结果见[回归记录](mo-regression.md)。

`LENGTH`/`OCTET_LENGTH`、`CHAR_LENGTH`/`LENGTHUTF8` 和 `CONCAT`/`CONCAT_WS` 的字符串位置支持有界文本、二进制、既有数值与时间类型及 NULL；浮点和时间展示复用类型化转换，直接 DECIMAL 字面量及列保持精确，DECIMAL64/128 精确加减乘已接入；DECIMAL256、除法/取余及完整混合转换仍受限。LENGTH 按字节计数，CHAR_LENGTH 对每个无效 UTF-8 字节计一个字符。持久视图、完整字段标签、类型转换与字符集仍有缺口。为防止解析线程栈溢出，所有 SQL 的解析递归上限从 64 降至 24；字符串扩展接续中另在 infix 克隆和绑定前限制实际表达式 AST 深度为 24，防止左结合长链绕过 parser 上限导致栈溢出，过深 SQL（含旧持久定义）会返回解析错误；参考及 NULL 差异见 [ADR 0097](adr/0097-string-functions.md)。

`LTRIM`、`RTRIM`、`REVERSE`、`UPPER`/`LOWER` 及大小写别名支持同一类型子集与表达式预算；空格裁剪、Unicode 码点反转和简单大小写映射已验证。字符串扩展接续中补入类型化数值、时间及二进制来源；按码点操作时每个无效字节转为 U+FFFD。完整 DECIMAL 运算及混合转换、持久视图、完整字符集及部分字段元数据仍有差异；范围、参考与测试见 [ADR 0109](adr/0109-string-transformations.md)。

`SUBSTRING`/`SUBSTR`/`MID`、`LEFT` 和 `RIGHT` 支持 Unicode 码点、正负位置、NULL 及部分类型转换；字符串来源共用类型化数值、时间和二进制转换，位置与长度仍按原受检整数转换。完整 DECIMAL 运算及混合转换、持久视图和部分字段标签仍有缺口。参数错误、参考与回归见 [ADR 0110](adr/0110-string-slices.md)。

`HEX` 支持原始文本/二进制字节和有限数值来源的大写十六进制展示；整数以 64 位补码展示，浮点按 MO math.Round，直接 DECIMAL 及已支持的精确中间值走 DOUBLE 转换。分配前验证两倍字节长度及 4 MiB 上限；未实现的 DECIMAL 运算、向量及持久函数视图仍拒绝。UINT64 字符长度结果写入整数列复用现有范围检查，越界不会截断或留下部分写入；完整无符号算术仍未实现。

`LPAD`、`RPAD`、`REPEAT` 和 `SPACE` 支持既有数值、字符及 NULL 参数，填充/重复的字符串位置还支持日期时间展示。直接 DECIMAL 字面量及列保持精确：有符号计数四舍五入，`SPACE` 的 DECIMAL 计数向零截断后检查无符号范围；浮点计数四舍五入。字符串两侧的 `+` 按 CONCAT 执行并受 4 MiB 预算约束。DECIMAL64/128 中间加减乘按物理系数宽度与结果 scale 精确计算；FLOAT/DOUBLE 与直接小数字面量按浮点提升，已绑定 DECIMAL 中间值与实际浮点混合仍拒绝，显式 CAST 可以选择转换边界。其他含隐式 DECIMAL 的复合函数转换仍受限；BINARY/VARBINARY/BLOB 候选持久列可进入字符串位置，REPEAT 保留原始字节，LPAD/RPAD 按码点处理并将每个无效 UTF-8 字节转为 U+FFFD。非 UTF-8 文本列赋值、持久函数视图和完整隐式转换仍未实现。现有预处理入口把 DECIMAL 参数绑定为字符串；显式 DECIMAL CAST 已接入文本、整数、BOOL、DECIMAL 和直接十进制字面量，但不能据此声明保留了参数的 DECIMAL 类型；预处理查询中的 DECIMAL 列已有验证。各函数的长度上限和参考差异见 [ADR 0119](adr/0119-string-expansion.md)。

字符串扩展共同依赖接续补入精确 DECIMAL/NUMERIC/DEC CAST：默认 (38,0)，precision 1–65，scale 不超过 precision；文本跳过 ASCII 空格，直接十进制字面量和 DECIMAL 来源保留精度。DECIMAL 到整数采用有符号 HalfUp/无符号截断后受检范围，转浮点走既有有限值校验。FLOAT/DOUBLE 到 DECIMAL、完整文本语法与诊断、DECIMAL256、除法/取余、完整混合运算和类型化参数仍不支持。`&`/`|`/`^` 支持 INT64 及等长 BINARY/VARBINARY 子集，二进制结果保留原字节；对应默认字段宽度为 255/65535。非等长操作仍报错，位聚合及完整隐式重载未实现。新增持久 CAST/位运算视图拒绝，无新 ABI/存储格式；DATE 非法输入诊断先去前后空白。验证与当前官方口径见 [ADR 0119](adr/0119-string-expansion.md#字符串数值转换及位运算共同依赖接续中) 和[回归记录](mo-regression.md)，不能据此声明完整字符串或协议兼容。

| 范围 | 证据 | 已知 Gap / 后续阶段 |
|---|---|---|
| MySQL 握手、密码拒绝、切库、文本/二进制参数结果 | internal/gateway/server_test.go、auth_native_test.go、account_login_test.go、autocommit_test.go；独立 mysql CLI；[隔离参考差分](../compatibility/results/2026-11-10-autocommit-macos-arm64.json) | 错误口令不会通过握手初始库错误码探测库是否存在，正确口令仍验证库；已接入启动身份及账号初始管理员的摘要认证和安全随机挑战。Connector/J 默认会话状态选项下基础事务通过，原始测试器使用 `useLocalSessionState=true`。无 TLS、完整 RBAC；未知用户错误码与 MO 的关系未验证；服务端预处理返回当前已支持列的初始 metadata，包装的 MySQL 错误保留错误码；结果列数或 signedness 改变时返回 1615 要求重新准备，其他 metadata 变化仍未完整处理；部分状态及结果字段仍不同；P2；见 [ADR 0015](adr/0015-authenticated-initial-database.md)、[ADR 0020](adr/0020-account-login-slice.md) |
| 账号创建、删除和初始管理员登录子集 | internal/gateway/account_login_test.go、internal/kernel/account_test.go、account_drop.rs；[MO 原始回归](mo-regression.md#默认角色连接子集阶段复测)；[ADR 0020](adr/0020-account-login-slice.md)、[ADR 0021](adr/0021-account-deletion.md)、[ADR 0022](adr/0022-explicit-account-admin-role.md)、[ADR 0023](adr/0023-account-prepared-creation.md) | 有限 `CREATE/DROP ACCOUNT`、`IF [NOT] EXISTS`、初始管理员认证及显式 `accountadmin`、两租户隔离；有限创建支持参数化预处理，删除预处理、事务和未知选项拒绝。访问账号 71/150、配置 12/53 均整体失败；完整身份、状态、主动断连和完整改密待实现；P2 |
| 普通用户角色及对象所有权子集 | `role_login.rs`、`ownership.rs`、`system_roles.rs`、`batch_roles.rs`、`role_membership.rs`、[MO 原始回归](mo-regression.md#会话副角色阶段复测)、[ADR 0026](adr/0026-object-ownership.md) 至 [ADR 0030](adr/0030-batch-user-ddl.md) | 系统及非系统普通用户可用默认角色或受权直接角色登录、创建和使用自有库表；支持无显式角色的 public 用户、有限角色授撤及批量用户创建/删除，读写重查成员。部分建库与库表权限支持角色多级继承和副角色；完整用户选项、管理员及事务角色切换、完整副角色/继承、除库表 ownership 外的 public 对象授权和完整用户管理仍缺失；默认角色撤销后 JDBC 登录仍不同于 MO；P2 |
| 用户、角色和授权语句的普通尾随注释 | `user_ddl_boundaries.rs`；[ADR 0068](adr/0068-account-role-catalog.md#已支持的用户角色和授权语句的普通尾随注释) | 已支持的单条语句接受末尾普通注释，内部注释、尾随可执行版本注释及多语句仍受原边界约束。 |
| 带引号角色名子集 | `quoted_roles.rs`；[原始回归](mo-regression.md#带引号角色阶段复测)、[ADR 0072](adr/0072-quoted-roles.md) | 创建、改名、删除、角色及权限授撤和会话切换接受字符串形式的现有 ASCII 角色名；用户接收方保留其引号大小写语义。`inner_object.sql` 的 52 条连接异常已解除，文件仍失败；`$`、点、Unicode 角色名、完整错误及管理员会话切换等仍缺失；P2 |
| 无前缀系统用户登录子集 | `password_login_test.go`；[原始回归](mo-regression.md#无前缀系统用户连接阶段复测)、[ADR 0063](adr/0063-unqualified-system-user.md) | 无前缀普通用户仅解析到 `sys`，沿用密码、锁定和角色权限；用户名编码、代理标签、其他登录格式及删除用户后错误码等尚未完全对齐；P2 |
| 库表 OWNERSHIP 授撤子集 | `ownership_grants.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#ownership-授撤阶段复测)、[ADR 0056](adr/0056-ownership-grants.md) | 按具体对象和通配范围向普通角色或 public 授撤库表所有权，支持继承、副角色、有限转授和删除清理；库所有权不包含 CONNECT 或其他角色持有表的数据访问。账户/函数按参考拒绝，视图子集另见 ADR 0076，其他对象未实现；`role.test`、`role3.sql` 仍失败；P2 |
| 视图数据库级 DDL 权限授撤 | `view_ddl_grants.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#视图数据库权限阶段复测)、[ADR 0062](adr/0062-view-privileges.md) | CREATE/DROP/ALTER VIEW 的库级权限、范围、继承、副角色、有限转授及撤权持久化已实现；两份角色原 case 仍失败；P2 |
| ALTER TABLE 有序列／主键操作及数据库级授权子集 | `alter_multi_operation.rs`、`alter_column_reshape.rs`、`write_tests.rs`、`sequence_column_positions.rs`、`view_ddl_grants.rs`；[最新回归](mo-regression.md#2026-11-16-有序多操作-alter-的统一-schema行键索引视图重塑)、[ADR 0070](adr/0070-alter-table-add-column.md)、[ADR 0107](adr/0107-stable-sequence-columns.md)、[ADR 0108](adr/0108-alter-column-reshape.md) | `ADD/DROP/RENAME COLUMN` 与 `ADD/DROP PRIMARY KEY` 可按序组合，在首次 redb 写入前形成最终 Schema、行键、二级索引和嵌套通配视图写集；后段语义失败不保留前序修改，移动自增列保持计数器身份。动态默认值、添加自增/索引约束、MODIFY/CHANGE、RENAME TABLE、多操作索引、外键和大表在线变更仍缺失，受扫描预算限制；首次保存稳定槽位会升级到 v59。三份 ALTER 官方原文件仍有失败；P2 |
| 视图对象、SELECT 和所有权子集 | `view_query.rs`、`views.rs`、`view_grant_options.rs`、`view_ownership.rs`；[原始回归](mo-regression.md#视图所有权阶段复测)、[ADR 0064](adr/0064-definer-view-slice.md)、[ADR 0065](adr/0065-invoker-views.md)、[ADR 0075](adr/0075-view-select-grant-option.md)、[ADR 0076](adr/0076-view-ownership.md)、[持久绑定视图](adr/persisted-bound-views.md) | 支持有限持久聚合、时间表达式、普通表 JOIN、WHERE 与 HAVING 的有界子查询、非递归 WITH 和自动投影列名，以及 SELECT/OWNERSHIP 的精确与通配授撤、角色继承、副角色和范围内转授。执行时检查定义者或调用者角色。视图 ALL、非管理员撤权、ALTER VIEW、完整子查询、递归 WITH、多来源的视图及通配投影、完整依赖重绑定及结果元数据仍有缺口；视图原 case 仍有失败；P2 |
| 视图目录 v34 | `ownership/tests.rs`、`view_query.rs`；[ADR 0064](adr/0064-definer-view-slice.md) | 首次有效创建视图或视图 SELECT 授权升级至 v34；真实 v33 数据升级、重启和旧版拒读已验证，需升级前一致备份；实际断电、磁盘满及通用迁移回退未测；P1/P7 |
| 调用者视图目录 v35 | `views.rs`、`ownership/tests.rs`；[ADR 0065](adr/0065-invoker-views.md) | 首次有效创建调用者视图升级至 v35；真实 v34 数据回滚、升级、重启及旧版拒读已验证，需升级前一致备份；实际断电、磁盘满及通用迁移回退未测；P1/P7 |
| 用户改密子集 | `password_login_test.go`、`role_lifecycle_tests.rs`、`user_ddl_boundaries.rs`；[MO 原始回归](mo-regression.md#用户-ddl-拒绝边界阶段复测)；[ADR 0031](adr/0031-alter-user-password.md)、[ADR 0038](adr/0038-system-bootstrap-credentials.md)、[ADR 0055](adr/0055-user-ddl-boundaries.md) | 管理员可修改系统启动用户、租户初始管理员和普通用户凭据；具有 ALTER USER 的普通角色可修改普通用户凭据。旧密码拒绝新连接，既有连接继续，新凭据重启后保留。已支持的多用户改密语法按 MO 整体拒绝，管理员默认角色不能分配普通用户。启动用户显式 public 登录、临时锁/策略/预处理及完整错误契约未实现；握手与改密并发边界未验证。两个相关原始回归仍有失败或阻塞；P2 |
| 用户永久锁定子集 | `user_locks.rs`、`password_login_test.go`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#用户锁定阶段复测)、[ADR 0057](adr/0057-user-lock.md) | 支持系统启动用户、租户管理员与普通用户的 LOCK/UNLOCK；锁定拒绝新连接、既有连接继续，状态重启保留并随身份删除。改密与非空密码 LOCK 组合拒绝，UNLOCK 组合只解锁；临时锁和重试已有单机子集；完整用户目录、选项及分布式认证仍未完成；P2 |
| 租户用户、角色及系统账号目录只读子集 | `system_catalog.rs`、`system_catalog_test.go`、`role_login_test.go`；[原始回归](mo-regression.md#账号与角色目录阶段复测)、[ADR 0061](adr/0061-user-catalog-slice.md)、[ADR 0068](adr/0068-account-role-catalog.md) | 非冲突租户可经授权查询 `mo_user` 的 `user_name`、`status`、`login_attempts`、`user_host` 及 `mo_role.role_name`；系统租户可查询 `mo_account` 的 `account_id/account_name/status/created_time/comments`，新账号时间在重开后保持稳定。状态来自同一快照，撤权立即生效，直接写入拒绝。未实现字段、完整元数据、其他系统表及冲突旧库迁移仍缺失；P2 |
| 库表目录只读子集 | `object_ids.rs`、`system_relations.rs`、`relation_catalog.rs` 及集成测试；[最新回归](mo-regression.md#2026-11-16-系统关系统一-schema公开目录投影与-show-columns)、[ADR 0071](adr/0071-relation-catalog.md) | 数据库、表和索引有持久数字 ID；统一注册表向 `SELECT *`、information_schema、STATISTICS 与 SHOW 提供系统 Schema，动态目录行继续来自同一事务 View。当前注册 41 个 mo_catalog 目录名、24 个 information_schema 关系和 6 个 mysql 静态表；真实空目录与 Unsupported 行源分开，普通租户 mo_catalog 可见范围及逐来源授权保持。41 项名称不代表完整行源；完整 mo_user 等系统字段、外键约束行、运行时 processlist、完整目录元数据和冲突旧库迁移仍缺失；目录扫描有预算并先枚举再过滤；P2 |
| 客户端会话初始数据库 | `default_database_test.go`、`DefaultDatabaseProbe.java`；[原始回归](mo-regression.md#客户端会话缺省库阶段复测)、[ADR 0059](adr/0059-session-default-database.md) | 未指定库的新连接无当前库，管理员握手选库及失败 USE 按已测范围工作；无当前库的 SHOW TABLES 先检查权限再返回 1046。普通用户无 CONNECT 时握手带库仍与 MO 不同；MO 的 DATABASE() 返回空字符串，完整会话行为仍有缺口；P2 |
| 用户名标识符子集 | `user_identifiers.rs`、`UserNameProbe.java`；[原始回归](mo-regression.md#用户名标识符阶段复测)、[ADR 0058](adr/0058-user-identifiers.md) | 支持已验证的特殊字符、大小写折叠及单引号保留大小写，用户生命周期和登录精确匹配；原始大小写用例 17/0/0/0 完整通过。不存在用户的登录错误码、空反引号、控制字符等仍有差异或未覆盖；P2 |
| 库级建表授权子集 | `database_grants.rs`、`create_table_grant_option.rs`、`role_lifecycle_tests.rs`、`ownership/tests.rs`；[原始回归](mo-regression.md#库级建表转授阶段复测)、[ADR 0035](adr/0035-database-create-table-grants.md)、[ADR 0042](adr/0042-create-table-grant-option.md) | 普通角色的具体库或通配库级 `CREATE TABLE` 授撤、继承、所有权、删库清理及有限转授；官方相关用例仍失败。public 授权、其他权限和内置角色转授、完整错误及大规模压力未对齐；P2 |
| 普通用户副角色子集 | `session_roles.rs`、[原始回归](mo-regression.md#会话副角色阶段复测)、[ADR 0036](adr/0036-secondary-roles.md) | 非事务会话 ALL/NONE、直接成员及部分继承权限和对象所有权；主角色按单调 ID 近似 MO 创建时间选择，相同时间/时钟回拨未对齐，管理员、预处理和完整授权仍缺失；P2 |
| 连接与目录展示授权子集 | `display_grants.rs`、`role_lifecycle_tests.rs`、[原始回归](mo-regression.md#连接与目录展示授权阶段复测)、[ADR 0037](adr/0037-connect-and-show-grants.md) | 账号级 CONNECT/SHOW DATABASES、库级 SHOW TABLES 的管理员授撤、角色继承、副角色和 public 内建 CONNECT 有子集；带初始数据库的连接及无当前库的会话仅有[有限对齐](adr/0059-session-default-database.md)；完整目录结果、public 自定义授权、完整多权限列表和转授仍缺失；P2 |
| 表数据权限子集 | `table_grants.rs`、`role_lifecycle_tests.rs`、`ownership/tests.rs`；[原始回归](mo-regression.md#表数据权限阶段复测)、[ADR 0039](adr/0039-table-data-grants.md)、[ADR 0073](adr/0073-truncate-privilege.md)、[ADR 0074](adr/0074-individual-table-grant-option.md) | SELECT/INSERT/UPDATE/DELETE/TRUNCATE 的表、当前库/指定库和全局授撤，继承、副角色和对象删除清理有有限实现；普通角色可凭单项选项、表 ALL 选项或表所有权在相同或更窄范围转授；非管理员撤权未实现。public 自定义授权、列/关联查询权限、视图完整权限、其他权限和完整错误仍缺失；相关原始回归仍有失败；P2 |
| 普通角色转授子集 | `role_grant_option.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#单机提交可见性屏障阶段复测)、[ADR 0043](adr/0043-role-grant-option.md) | 支持普通角色对角色/用户的有限转授、启用角色和转授链检查、撤权与删除清理；`role5_inherit.sql` 连同预备/清理完整通过。内置角色、其他权限转授及完整角色管理未对齐；P2 |
| 删库、删表授权子集 | `drop_privileges.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#删除权限与转授阶段复测)、[ADR 0044](adr/0044-drop-privileges.md) | 账号级 `DROP DATABASE`、库级 `DROP TABLE` 的实际操作鉴权、授撤及有限转授；账号级转授要求角色继承路径逐边带选项，库级无需此条件。完整角色、其他对象及权限的转授尚未完成，相关原始用例仍失败；P2 |
| 权限缓存开关子集 | `privilege_cache.rs`、[原始回归](mo-regression.md#权限缓存阶段复测)、[ADR 0045](adr/0045-privilege-cache.md) | 租户全局值持久化、新会话继承、会话开关与有限单表 SELECT 授权缓存；写事务使缓存失效，身份在快照内复核。事务内 `SET GLOBAL`、`clear_privilege_cache` 和完整授权缓存未实现，相关原始回归仍有失败或阻塞；P2 |
| 条件撤权子集 | `revoke_if_exists.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#revoke-if-exists-阶段复测)、[ADR 0040](adr/0040-revoke-if-exists.md) | 对已支持的数据、库、账号权限和角色成员，`REVOKE IF EXISTS` 可跳过不存在目标并原子撤权；缺失对象、管理员目标和缺失来源角色仍拒绝。其他权限、公有角色自定义授权、完整错误与警告仍缺失；`role3.sql` 仍失败；P2 |
| 通用权限拒绝错误 | [原始回归](mo-regression.md#单机提交可见性屏障阶段复测)、[ADR 0054](adr/0054-privilege-denial.md) | 账号、库表和转授路径的通用拒绝保持 20101/HY000，消息对齐 MO。相关四个原始文件连同预备/清理完整通过；SET ROLE 等专用错误和完整权限仍未对齐；P2 |
| 单机提交可见性屏障子集 | `sync_commit.rs`、`sync_commit_test.go`、`SyncCommitProbe.java`；[原始回归](mo-regression.md#单机提交可见性屏障阶段复测)、[ADR 0060](adr/0060-single-node-synccommit.md) | 系统启动用户的独立常量 `mo_ctl(...,'synccommit',...)` 创建 redb 已提交快照，不提交或刷新当前事务。返回的单机屏障状态与 MO 的 CN 提交时间戳不同；其他角色、调用形式、命令及分布式同步未完全对齐；P2/P6 |
| 账号管理授权子集 | `account_management_grants.rs`、`alter_role.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#角色改名与授权阶段复测)、[ADR 0041](adr/0041-account-management-grants.md)、[ADR 0046](adr/0046-alter-role.md) | 普通角色支持账号级 CREATE/DROP/ALTER USER 和 CREATE/DROP/ALTER ROLE 的授撤、继承、副角色及操作同事务鉴权；ALTER ROLE 仅支持改名子集，保留角色 ID、默认角色和已连接会话。普通角色的六项账号管理权限支持有限转授、继承和副角色，见 [ADR 0053](adr/0053-account-management-grant-option.md)；public、内置角色、角色规则和其他通用权限未完成；原始权限用例仍失败；P2 |
| 账号混合权限子集 | `mixed_account_grants.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#账号混合权限阶段复测)、[ADR 0052](adr/0052-mixed-account-privileges.md) | 已支持 CONNECT、SHOW DATABASES 与 CREATE/DROP/ALTER USER/ROLE 的账号级混合授撤及条件撤权，在单事务内校验多角色并持久化；账号用户/角色管理权限的混合转授选项已支持；含 CONNECT/SHOW DATABASES 的混合转授、其他混合权限及完整错误未完成；相关原始回归仍有失败或阻塞；P2 |
| 角色管理权限子集 | `manage_grants.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#角色管理权限阶段复测)、[ADR 0047](adr/0047-manage-grants.md) | `MANAGE GRANTS` 可授撤普通角色成员，支持继承、副角色、条件撤权和有限转授；授撤具体权限仍需对应授权，不能凭该权限绕过。public 授权、其他权限转授和完整角色管理未完成；相关原始回归仍有失败或阻塞；P2 |
| 账号级 ALL 子集 | `account_all.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#账号级-all-阶段复测)、[ADR 0048](adr/0048-account-all.md) | 账号级 ALL 的普通角色授撤、角色继承、副角色和有限转授；不授予库表权限，与单项权限分别撤销。public 授权及大部分单项权限的转授选项仍缺失；原始权限回归仍有失败或阻塞；P2 |
| 数据库级 ALL 子集 | `database_all.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#数据库级-all-阶段复测)、[ADR 0049](adr/0049-database-all.md) | 按具体库或通配库授撤、继承、副角色及有限转授；覆盖已实现的建表、删表和查看表，不授予 CONNECT、删库和表数据权限。视图、其他单项转授及完整库权限未实现；相关原始回归仍有失败或阻塞；P2 |
| 表级 ALL 子集 | `table_all.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#表级-all-阶段复测)、[ADR 0050](adr/0050-table-all.md) | 按表和通配范围授撤、继承、副角色及所有者/持选项者有限转授，覆盖已实现的表数据读写、截表和有限创建索引；单项权限独立撤销。public 自定义授权、单项 INDEX 授权/关联查询及完整权限仍缺失；原始权限回归仍有失败或阻塞；P2 |
| 事务截表子集 | `truncate.rs`、`write_tests.rs`、`table_grants.rs`；[原始回归](mo-regression.md#事务截表阶段复测)、[ADR 0051](adr/0051-truncate-table.md)、[ADR 0073](adr/0073-truncate-privilege.md)、[ADR 0114](adr/0114-range-cleanup.md) | 支持单个普通表截表、所有者/表 ALL/单项截表权限授撤、事务回滚、自增重置及已支持二级索引条目范围清理；redb 事务仍有资源成本。视图/外键及完整 DDL 仍缺失；相关原始回归仍失败；P1/P2 |
| 会话当前角色函数子集 | `session_roles.rs`、`expr.rs`；[原始回归](mo-regression.md#会话当前角色阶段复测)、[ADR 0077](adr/0077-current-role.md) | 普通查询和有限视图支持 `current_role()`/`current_role_name()`；视图保留调用会话角色。`current_role()` 的服务端预处理拒绝，驱动可能自动回退并产生与 MO 不同的角色冻结语义；`current_role_id()` 和副角色后主角色选择仍有差异；P2 |
| 会话 SQL PREPARE/EXECUTE/DEALLOCATE 与用户变量子集 | `crates/kernel/tests/sql_prepare.rs`；[原始用例](mo-regression.md#默认角色连接子集阶段复测)；[ADR 0018](adr/0018-session-sql-prepare.md) | 字符串/直接 SQL 源、部分 `SET @var` 和 `EXECUTE ... USING`；最新原始 prepare 323/508 匹配、185 不一致、0 异常，整体失败。用户变量作为 SQL 源/查询表达式、完整类型/字段/权限及重绑定均未对齐；存在固定会话预算，不能代表完整 SQL PREPARE；P2 |
| 标量及行值 `IN/NOT IN` 列表子集 | [MO 原始回归](mo-regression.md#in-列表阶段复测)、[ADR 0024](adr/0024-in-list.md) | 原始行值 IN 的 10 条匹配，整文件 22/167 匹配；NULL 三值、部分数值/文本及参数已支持。数字和字符串混合转换、完整类型/collation、子查询及索引优化未对齐；P2/P3 |
| 普通 `SELECT DISTINCT` 子集 | `select_distinct.rs`、[官方原始回归](mo-regression.md#2026-11-12-select-distinct-阶段回归)、[ADR 0104](adr/0104-select-distinct.md) | 单表、普通表连接、聚合结果及单派生来源的标量投影去重，支持 NULL、有限排序和 LIMIT，使用列批哈希聚合的预算与溢写。非数字 JSON 见 [E-14.8](#e14-json-distinct)。仍缺向量键、完整 collation 和复杂排序。持久视图定义、`DISTINCT ON` 和裸排序参数明确拒绝。2026-11-12 原始 DISTINCT 文件 **88 匹配、38 不一致**，P3 |
| 单来源关系别名与列限定子集 | `relation_binding.rs`；[官方原始回归](mo-regression.md#2026-11-12-单来源关系绑定阶段回归)、[ADR 0096](adr/0096-single-relation-binding.md)、[ADR 0103](adr/0103-derived-table-sources.md) | 单表 SELECT、过滤、分组、排序、UPDATE/DELETE 与有限视图支持来源别名和列限定，授权仍检查真实对象；单个派生来源的嵌套绑定、权限和事务已有子集路径。多来源支持 [ADR 0099](adr/0099-bounded-table-joins.md) 的普通表及非 LATERAL 派生来源子集；表达式/相关子查询和完整元数据/错误仍未对齐；P2/P3 |
| 非自增单列主键更新及单表赋值 | `primary_key_update.rs`、`primary_key_update_test.go`、`write_tests.rs`；[ADR 0111](adr/0111-primary-key-update.md)、[官方原始回归](mo-regression.md#2026-11-12-非自增单列主键更新阶段回归) | BOOL、整数、DATE、DATETIME、TIMESTAMP 主键的有限更新、批量交换、主键和二级唯一索引冲突、事务回滚、预处理和重启已有所测路径；赋值从原始行求值，影响行数包含匹配但不变的行。自增列更新、复合主键、外键、UPDATE JOIN、完整转换和错误仍缺失；P2 |
| 建库/删库/切库/SHOW、整数主键或无主键表、CRUD、过滤投影排序 LIMIT | crates/kernel/tests/local_sql.rs | DECIMAL 只有子集，日期/完整排序规则、系统目录与复杂查询仍有缺口；P2/P3 |
| Unicode 库、表、列、索引与视图名子集 | `unicode_identifiers.rs`、`unicode_name_storage_tests.rs`、`unicode_identifiers_test.go`；[ADR 0119](adr/0119-string-expansion.md#unicode-名称共同依赖)、[原始回归](mo-regression.md#2026-11-13-unicode-名称共同依赖定向验收) | 字母/数字/组合标记、64 码点，固定 Unicode 15 简单小写，不做 NFC/NFKC；读写、JOIN/分组/子查询、普通/预处理、租户授权及恢复通过，首次有效持久化使用 v63，旧 v62 拒读。符号/点/空白、完整名称设置、字符集和元数据仍缺失；仅 REVERSE 原文件严格通过，RTRIM/LTRIM 仍失败；P2 |
| 带连字符的库、表、列及视图标识符 | `hyphen_identifiers.rs`、[ADR 0083](adr/0083-hyphen-identifiers.md)、[原始回归](mo-regression.md#2026-11-12-连字符标识符阶段回归) | 反引号名称、普通及预处理查询、权限和重启已有子集；首次持久化升级至 v50。带点、空格及完整标识符仍缺失，Unicode 子集接续见上行，重复建库错误文本与参考不同；P2 |
| TINYINT/SMALLINT 有符号与无符号子集 | `narrow_integers.rs`、`narrow_integers_test.go`；[官方原始回归](mo-regression.md#2026-11-12-窄整数阶段回归)、[ADR 0079](adr/0079-narrow-integer-types.md) | 四种整数范围、主键/自增、过滤、聚合、普通和预处理的所测路径已实现；两份 dtype 原文件分别 136/105/3/0、117/93/12/0，均失败。完整隐式转换、CAST、默认值表达式、约束及 metadata 仍缺失；格式升级至 v46，升级前需一致备份；P2 |
| INT/INTEGER UNSIGNED、MEDIUMINT 及整数声明宽度子集 | `integer_32.rs`、`integer_32_test.go`；[官方原始回归](mo-regression.md#2026-11-12-32-位整数阶段回归)、[ADR 0080](adr/0080-integer-32-types.md) | 有符号及无符号 32 位范围、主键/自增、过滤、聚合、文本/预处理及重启所测路径已实现；MEDIUMINT 按 MO 映射到 32 位值、目录保留 24。`dtype/int.test` 为 113/106/3/0，仍失败；完整转换和默认值表达式仍缺失。新类型升级至 v47，旧读取器拒读；P2 |
| 已支持表的 DESC/DESCRIBE、SHOW [FULL] COLUMNS、SHOW CREATE 和 SHOW INDEX | crates/kernel/tests/catalog_queries.rs、show_index.rs；internal/gateway/catalog_test.go、show_index_test.go；[隔离参考差分](mo-regression.md#目录字段与重复键差分) | 指定样例的普通/二进制执行字段及 show.test:236 已匹配；DESC 等服务端 prepare 错误码/状态匹配但文本不同。已支持索引可通过有限 SHOW INDEX 文本或预处理展示，官方 `dml/show/show6.sql` 5/5，权限、过滤与系统表限制见 [ADR 0092](adr/0092-show-index.md)。当前目录丢失原始标识符大小写；其他过滤/EXTENDED、指定列 DESC、SHOW CREATE 视图等未实现。SHOW CREATE 不含表级自增水位，不能代替备份/迁移；P2 |
| BIGINT 精度、INT 范围、NULL、参数文本不当 SQL 执行 | Rust SQL 测试及真实驱动测试 | 不支持完整类型转换、操作符/函数；P2 |
| BIGINT UNSIGNED 列子集 | `unsigned_bigint.rs`、`unsigned_bigint_test.go`；[ADR 0089](adr/0089-unsigned-bigint.md)、[隔离差分](../compatibility/results/2026-11-12-unsigned-bigint-probe-macos-arm64.json) | 全 u64 范围的有限赋值、默认值、比较、单列主键、分组/最值、自增、文本与预处理结果；完整转换、CAST、无符号算术、自增列更新及超过 i64 最大值的 `LAST_INSERT_ID()` 仍缺失。首次有效表/加列/相关视图升级至 v56，v55 读取器拒读；P2 |
| FLOAT 列、有限值舍入、比较、加减乘、文本/预处理与向量标量运算子集 | Rust/Go 测试、SQL 强杀恢复；[隔离 MO 差分](../compatibility/results/2026-11-10-scalar-float-macos-arm64.json) | 43 步中 37 步完全一致，余下为建库影响行数和 INT 字段 metadata；`FLOAT(n)`/`REAL`、非有限值、全部隐式转换、算术边界及完整错误契约仍缺失或未验证。有限标量除法另见 [ADR 0117](adr/0117-scalar-division.md)。参考镜像与固定源码是否同版 Unverified；P2 |
| CHAR(0..255)、省略长度默认 1、Unicode 标量计数及长度外 ASCII 空格截断 | `char_columns.rs`、`char_test.go`；[原始回归](mo-regression.md#2026-11-12-char-列子集阶段回归)、[ADR 0081](adr/0081-char-columns.md) | `dtype/char.test` 为 34/70/8/0，仍失败；数值隐式转换、字符串主键、完整 CAST、完整 LIKE、函数、排序规则和约束仍缺失。首次有效建表/加列升级至 v48；P2 |
| DECIMAL/NUMERIC 精确列值及有限比较、分组、聚合 | `decimal_columns.rs`、`decimal_test.go`；[ADR 0082](adr/0082-decimal-columns.md)、[ADR 0098](adr/0098-numeric-aggregates.md) | 声明默认 (38,0)，精度至 65，所测赋值采用 HalfUp；SUM/AVG 有有限精确路径，显式 DECIMAL 与文本/整数/DECIMAL 间 CAST 接入既有精确转换；DECIMAL 到浮点复用解析，FLOAT/DOUBLE 到 DECIMAL 仍拒绝，完整算术、主键、隐式转换和错误仍有缺口，超 38 位数值字面量或科学记数法数值字面量的列比较明确拒绝。首次有效建表/加列升级至 v49；P2 |
| DATE 列、单列主键、有限比较及 MIN/MAX | `date_columns.rs`、`date_test.go`；[ADR 0084](adr/0084-date-columns.md)、[原始回归](mo-regression.md#2026-11-12-date-列子集阶段回归) | 有效日期赋值、NULL、过滤/分组、文本和服务端预处理结果已有子集；日期函数、运算、完整转换及完整 TIMESTAMP 仍缺失。整数日期比较/删除与固定官方 result 不同，但与隔离 MO 4.2.8 所测行为相同，影响数据；固定源码实际行为 Unverified。首次有效 DATE 表/列/视图持久化升级至 v51；P2 |
| DATETIME 列、精度和有限比较 | `datetime_columns.rs`、`datetime_test.go`；[ADR 0085](adr/0085-datetime-columns.md)、[原始回归](mo-regression.md#2026-11-12-datetime-列子集阶段回归) | 支持 0–6 位精度、有限赋值、比较、单列主键、分组及文本/预处理结果；完整输入、整数比较、日期时间函数和运算及完整 TIMESTAMP 仍缺失。首次有效表/加列/视图升级至 v52，旧读取器拒绝；P2 |
| TIME 列、有限比较及协议 | `time_columns.rs`、`time_test.go`、`write_tests.rs`、`ownership/tests.rs`；[ADR 0112](adr/0112-time-columns.md)、[原始回归](mo-regression.md#2026-11-12-time-列阶段回归) | 有符号持续时间、0–6 位精度、有限赋值/默认值、比较、单列主键、二级索引、分组、MIN/MAX 及文本/预处理子集；完整转换、时间函数和算术仍缺失。空字符串保存零与原 result 的 NULL 不同，固定源码对应服务行为 Unverified；首次有效持久化升级至 v60，v59 程序拒读；P2 |
| TIMESTAMP 列与会话时区子集 | `timestamp_columns.rs`、`timestamp_test.go`；[ADR 0087](adr/0087-timestamp-session-time-zone.md)、[隔离差分](../compatibility/results/2026-11-12-timestamp-probe-macos-arm64.json) | 0–6 位精度、UTC 存储、会话固定偏移及有限 IANA 时区、赋值/默认值、比较、单列主键、分组、MIN/MAX 与文本/预处理结果。夏令时歧义或缺失的本地时间明确拒绝；完整时区设置、CAST、日期时间函数及运算仍缺失。建表、加列或相关视图首次有效持久化升级至 v54，v53 读取器拒绝；P2 |
| BOOL/BOOLEAN 列子集 | `boolean_columns.rs`、`boolean_test.go`；[ADR 0088](adr/0088-boolean-columns.md)、[隔离差分](../compatibility/results/2026-11-12-boolean-probe-macos-arm64.json) | 建表、加列、NULL、字面量默认值、有限赋值和比较、主键、分组/MIN/MAX、文本与预处理结果；非 0/1 整数赋值因字面量和参数转换语义不同而明确拒绝。完整转换、算术和错误仍缺失；首次有效表/加列/相关视图升级至 v55，v54 读取器拒读；P2 |
| JSON 列子集 | `json.rs`、`json_test.go`；[ADR 0090](adr/0090-json-columns.md)、[隔离差分](../compatibility/results/2026-11-12-json-probe-macos-arm64.json) | 建表、加列、文本及预处理读写、SQL NULL、COUNT 和有限视图；比较、排序、分组、JSON 函数与非文本转换仍缺失。首次有效表/加列/相关视图升级至 v57，v56 读取器拒读；P2 |
| 列字面量默认值子集 | `column_defaults.rs`、[ADR 0086](adr/0086-literal-column-defaults.md)、[原始回归](mo-regression.md#2026-11-12-字面量默认值阶段回归) | 支持有限标量字面量、省略列和显式 DEFAULT、加列回填及目录展示；动态表达式、向量默认值、完整转换及其他 ALTER 仍缺失。带有效非 NULL 默认值的建表/加列升级至 v53，真实 v52 程序拒读；P2 |
| VARCHAR(1..65535)、省略长度默认 65535、Unicode 标量计数、NULL/空串/尾空格、严格超长拒绝 | crates/kernel/tests/varchar.rs；internal/gateway/varchar_test.go；三个 SQL 强杀边界；[原始回归](mo-regression.md#varchar-增量复测) | 原始 varchar 35/113，整体失败；VARCHAR(0)/长度单位/显式字符集排序规则/字符串主键、隐式数字转换、完整 CAST、完整 LIKE、字符串函数及默认值表达式仍缺失；MO cast 错误与本地 1406/22001 不同，不能声明完整错误兼容；P2 |
| 提交/回滚、读己之写、其他读者看已提交、重复键语句原子性 | Rust SQL、驱动、会话关闭测试；[自动提交差分](mo-regression.md#自动提交与事务-ddl-差分)、[显式事务 DDL](adr/0095-explicit-transaction-ddl.md) | 隐式事务亦占单写者、冲突即 1205；已支持部分 DDL 随显式事务提交或回滚；无死锁/savepoint，完整 MO 事务语义仍待验证；P2 |
| redb v1–v60 读取门禁、重启与 SQL/native 进程强杀边界 | local_sql.rs、varchar.rs、vector_slice.rs、scalar_float.rs、tenant_namespaces.rs、account_directory.rs、account_drop.rs、role_login.rs、ownership.rs、system_roles.rs、database_grants.rs、display_grants.rs、bootstrap.rs、table_grants.rs、account_management_grants.rs、drop_privileges.rs、privilege_cache.rs、alter_role.rs、manage_grants.rs、account_all.rs、database_all.rs、table_all.rs、user_identifiers.rs、view_ddl_grants.rs；internal/kernel/recovery_test.go；真实旧/新二进制 CLI 实验 | 首个 f64/自增/VARCHAR 表分别至少提升到 v2/v3/v4，类型化向量写入提升到 v5，FLOAT 表提升到 v6；首次创建非系统空间、账号、删除账号、角色、对象所有权及系统角色或删除角色分别提升到 v7/v8/v9/v10/v11/v12，首次需要 public 用户或写入角色成员时升级至 v13，首次角色对角色授撤升级至 v14，首次库级建表授权授撤升级至 v15，首次 CONNECT/SHOW 权限授撤升级至 v16；首次服务启动登记启动身份升级至 v17，首次表数据授权授撤升级至 v18，首次账号管理授撤升级至 v19，首次写入建表转授选项升级至 v20，首次写入角色转授选项升级至 v21，首次删除权限授撤升级至 v22，首次全局设置权限缓存升级至 v23，首次 ALTER ROLE 权限授撤升级至 v24，首次 MANAGE GRANTS 权限授撤升级至 v25，首次账号级 ALL 权限授撤升级至 v26，首次库级 ALL 权限授撤升级至 v27，首次表级 ALL 授撤升级至 v28，首次账号管理权限转授选项升级至 v29，首次库表所有权授撤升级至 v30，首次永久锁定用户升级至 v31，首次写入扩展用户名升级至 v32，首次有效视图库级权限授撤升级至 v33。后续视图对象、调用者视图、密码强度及认证重试分别升级至 v34、v35、v36、v37；首次有效虚拟系统库/表授权授撤升级至 v38，并修复旧版虚拟用户授权重启校验；首次设置密码历史变量或创建带非默认 host 的用户升级至 v39；对已有角色执行 ALTER TABLE 权限授撤升级至 v40；对系统租户已有普通角色的库表目录精确授权授撤升级至 v41；首次对已有角色执行单项 TRUNCATE 授撤升级至 v42；首次对已有角色写入单项表权限转授选项升级至 v43；首次对已有角色写入视图 SELECT 转授选项升级至 v44；首次对有效角色执行视图所有权或精确视图 TABLE 别名授撤升级至 v45，v44 对创建者的同名旧别名存在歧义时需重新授权；首次有效建表或加列使用 TINYINT/SMALLINT 升级至 v46；首次使用 INT UNSIGNED 或 MEDIUMINT 升级至 v47；首次有效建表或加列使用 CHAR 升级至 v48；首次有效建表或加列使用 DECIMAL 升级至 v49；首次有效持久化带连字符的库表列或视图名升级至 v50；首次有效持久化 DATE 表、加列或 DATE 字段视图升级至 v51；首次有效持久化 DATETIME 表、加列或 DATETIME 字段视图升级至 v52；首次有效持久化非 NULL 字面量默认值的建表或加列升级至 v53；首次有效持久化 TIMESTAMP 表、加列或 TIMESTAMP 字段视图升级至 v54；首次有效持久化 BOOL 表、加列或 BOOL 字段视图升级至 v55；首次有效持久化 BIGINT UNSIGNED 表、加列或相关视图升级至 v56；首次有效持久化 JSON 表、加列或相关视图升级至 v57；首次提交含二级索引的表或创建二级索引升级至 v58；加列移动自增列而首次写入稳定计数器槽位时升级至 v59，v58 旧读取器拒读。首次有效持久化 TIME 表、加列或 TIME 字段视图升级至 v60，v59 读取器拒读；v60 同事务初始化 v58 起必需的索引目录。已被旧程序错误重排列位置的既存 schema 无法无歧义推断原槽位，不自动修复；格式不降级，针对各次升级实测旧二进制拒读。无自增 v4–v33 无需 sidecar，自增身份缺失/部分缺失及 sidecar 缺失/错配/未知格式/损坏头拒绝。启用自增后两个文件需整体保留，删除后的序号对象不回收，无在线备份，不能识别同身份旧快照回退；短写/满盘/fsync/断电及 MO/通用迁移未验证；P1/P7 |
| 内部租户对象隔离 | tenant_namespaces.rs、engine.rs 强杀及故障注入、internal/kernel/tenant_test.go；[ADR 0014](adr/0014-tenant-storage-isolation.md) | 数字空间在库表、行、事务、自增与重启上覆盖测试；受信任的 Go 调用经 ABI 3.1 打开已有空间；账号初始管理员登录后进入对应空间，SQL 客户端不能指定原始空间 ID。不是完整权限或 CPU/内存隔离，不能作为多租户兼容验收；P2 |
| 内部账号目录 | account_directory.rs、account_drop.rs、engine/accounts.rs 故障与强杀；[ADR 0016](adr/0016-internal-account-directory.md) | 账号名、管理员摘要和空间初始化同事务；SQL 创建、删除与初始管理员认证子集见 ADR 0020/0021，摘要不暴露给 SQL。启动唯一性检查使用事务内临时表以减少额外堆内存，增加启动写入和耗时；完整名称语义、状态、主动断连和授权未实现；P2 |
| VECF32/VECF64(1..4096)、CAST、L2/L2²、vector_dims、过滤排序、向量随行事务/恢复 | Rust SQL、真实驱动、SQL 恢复测试；[原始回归增量](mo-regression.md#vecf64-增量复测) | MO 上限为 65535；完整类型推导/浮点舍入、其他函数/ANN DDL/全文融合未对齐；P4 |
| 向量求和、L1/L2 范数、负内积、余弦相似度/距离和 L2 归一化 | Rust/Go 测试；[隔离 MO 差分](../compatibility/results/2026-11-10-vector-metrics-macos-arm64.json)；[最新对照](../compatibility/results/2026-11-10-vector-literal-macos-arm64.json) | 34 个探针步骤现有 8 处与参考不同；批处理余弦值及零向量行为、整数字段 metadata 未对齐；非有限结果显式报错；P4 |
| 向量四则运算、数字标量运算、六种比较与排序子集 | Rust/Go 测试；[隔离 MO 差分](../compatibility/results/2026-11-10-vector-operators-macos-arm64.json)；[最新对照](../compatibility/results/2026-11-10-vector-literal-macos-arm64.json) | 83 个探针步骤中 82 个与参考完全一致；建库影响行数、其他类型组合及非有限结果仍有差异或未验证；向量列字段改为 VARCHAR（始于 ABI 1.8）；P4 |
| 类型化向量 abs/sqrt | Rust/Go 测试；[隔离 MO 差分](../compatibility/results/2026-11-10-vector-unary-macos-arm64.json)；[原始回归](mo-regression.md#向量-abs-与-sqrt-增量复测) | 58 步中 45 步与参考完全一致；标量 abs/sqrt 重载、建库影响行数仍不同；P4 |
| 向量切片和类型化可变长度写入 | Rust/Go/进程恢复测试；[隔离 MO 差分](../compatibility/results/2026-11-10-vector-slice-macos-arm64.json)；[最新对照](../compatibility/results/2026-11-10-scalar-float-macos-arm64.json) | 83 步中 78 步完全一致，剩余有 INT 字段和 affected rows 差异；支持已验证起点、长度、NULL、空值、嵌套及事务写入，其他类型转换和 MO 的 65535 元素上限未对齐；P4 |
| 向量文本和错误子集 | Rust/Go 测试；[十六进制隔离 MO 差分及原始回归](../compatibility/results/2026-11-10-vector-hex-macos-arm64.json)；[ADR 0012](adr/0012-vector-literal-errors.md) | 十六进制探针 67 步中 65 步一致，原有文本探针 77 步中 71 步一致；有限十六进制值及错误已覆盖所测样例；NaN/Inf、预处理错误码和建库影响行数仍未对齐；P4 |
| INT/BIGINT 及窄整数自增子集、多个独立列、起始值、零/NULL/省略生成、NO_AUTO_VALUE_ON_ZERO、LAST_INSERT_ID()、客户端生成键 | Rust SQL、真实驱动/强杀恢复；[自增原始回归](mo-regression.md#2026-11-18-会话-sql_modedml-除零与显式零自增)；ADR 0004、0141、0142 | 两个原始自增文件分别 321/321、276/286 匹配；LOAD DATA、AUTO_INCREMENT DEFAULT 诊断、ODKU 自增更新、预分配边界下的混合批次、完整错误/metadata 未对齐；P2 |
| 有界请求/结果/扫描、并发关闭/取消 | database_test.go、bridge 单测、组件取消实验 | 无全局内存计费、Arrow 流/背压/spill，原生 I/O 不能立即取消；P1/P3 |

这些是子集与明确差异，不将整领域提升为 Verified，也不把未实现能力永久删除。
开始实现后每条 Gap 包含复现、影响面、目标阶段、修复或显式不兼容决策与回归测试。
用户要求的对齐能力不能由开发者自行标记为“无需实现”；更改最终范围需用户决定。

跟进 MO 新版本：固定新 SHA → 检查上游能力/行为变化 → 更新清单 → 在两侧运行相关回归 → 记录差异 → 更新 `upstream/matrixone.toml` 和 `CHANGELOG.md`。
构建不自动下载或执行 upstream latest；版本推进与日常构建解耦，既可持续跟进又保持可复现。

字符串组合共同依赖接续 ANY_VALUE、分组校验与 UTC_TIMESTAMP：ANY_VALUE 保留已支持标量来源类型和首个非 NULL 值，空输入/全 NULL 返回 NULL，状态受 4 MiB 预算限制；分组别名/序号不允许含当前层聚合。UTC_TIMESTAMP 默认精度 0，仅支持 0–6 整数精度字面量，同一语句共享 UTC 时刻，不受 session 时区影响。动态精度、新表达式持久视图和完整 wire 元数据仍有缺口；该接续的工程及官方证据以本页顶部最新冻结记录为准。

## 最终替代判定

只有在目标能力逐项验收、实际业务轨迹通过、迁移与回退演练完成、崩溃/隔离验证通过且资源预算达标后，才能声明指定版本/场景可替代 MO。
任何未验证领域都必须保留在能力报告中；阶段完成不等于所有场景通过。


字符串扩展共同依赖：文本类型别名复用 TEXT，整数到 TEXT、有界整数的字符串赋值、TRIM/SPLIT_PART/OCT 与 GROUP_CONCAT 接入现有 owner；此前 SHA `6a29e56a…` 的三文件定向验收仅 LPAD/RPAD 严格完整通过，后续候选结果见本文件前部，整块未完成。GROUP_CONCAT 的内部排序及其他未实现修饰明确拒绝，仍受现有聚合预算限制。历史 45 份 passed 守护中严格完整通过为 42，含忽略为 3；当前候选未重跑这些守护。


2026-11-13 共同依赖接续：新增 FROM_UNIXTIME 单数值参数、TO_DATE/STR_TO_DATE 字符串解析，复用 chrono 日历校验、bigdecimal 精确拆秒及会话时区；支持数字年月日、月份名、时分秒、小数秒、12 小时制、复合时间及跳过字符 token，未实现的格式化版 FROM_UNIXTIME 明确拒绝。动态格式按 MO binder 返回 DATE。解析失败返回 NULL；零年不在现有日期类型范围。新增 BINARY 标量及十六进制字节字面量，普通/预处理结果可携带零字节和非 UTF-8；该阶段填充转换只接受有效 UTF-8，二进制列与二进制 GROUP_CONCAT 未实现；后续候选的扩展及验证见本文件前部。IS TRUE/FALSE 族、二进制整数字面量、signed XOR 及整数/文本比较复用检查转换。新增定义继续拒绝持久视图，不变更现有存储格式。Go/Rust JSON ABI 因 binary 值变体升至 14，双向混链门禁已验证；工程门禁结果另行登记，三文件阶段仍未通过。


### 字符串 DML 准备期绑定（未提交、有限子集）

SQL PREPARE 与协议 PREPARE 共用 Session/write 的目标表、schema、谓词和 UPDATE 赋值绑定；INSERT VALUES 绑定目标字符串转换，INSERT SELECT 继续使用现有源查询/目标绑定。准备期不执行值转换、行扫描或写入；执行重新绑定当前表结构、权限与实际参数。空表仍拒绝缺列、非法函数参数、重复/未实现赋值及不能写入的视图/系统表。参数仍用 NULL 替换以检查支持的形状，不能据此宣称完整参数类型推导；非字符串完整转换、TEXT 类型区别和完整协议元数据仍有缺口。窄测、一次集中工程门禁及两份回归原文件通过，原 34 新增完整通过 0；证据以本页顶部记录为准。无新依赖、ABI 或持久格式。
# Data Branch CREATE TABLE: bounded implementation under validation

The existing v81/v83 branch-edge type and table definition now have one internal `branch_metadata` owner; the on-disk encoding and version validation are unchanged. The integrated PITR DROP guard uses the same v83-aware edge decoder.

Candidate no-primary-key `DATA BRANCH DIFF` accepts unrelated equivalent tables with integer and VARCHAR fields, including named snapshots with reliable source identity; it pairs equal visible rows as a multiset and returns each unmatched occurrence. No-primary-key branch creation, merge, related-table diff and other field types remain rejected; per-side history and tombstones are not inferred from physical row keys. This read-only candidate introduces no storage format change.

`DATA BRANCH CREATE TABLE dst FROM src` supports ordinary persistent primary-key tables within the current database for administrators in autocommit mode. It records an ID-based edge and an internal physical protection copy; new snapshots and branch edges additionally persist source identities and fork ordering in format v83. The same transaction initializes v80 FULLTEXT posting metadata when upgrading an older database. Explicit transactions, disabled autocommit, prepared statements, cross-database/account forms, absolute historical timestamps, foreign keys and non-primary-key sources are rejected. MO's configurable branch quota and its branch metadata catalog projection are not implemented. `DATA BRANCH MERGE source INTO target` supports direct parent/child tables and, as an unaccepted candidate, multi-level and sibling tables with independently validated fork protection copies. The two LCA fork states use explicit v83 fork order; v81 direct-clone edges are migrated transactionally using their single-writer child ID before upgrading, while missing v83 ordering is rejected; the earlier protection copy is the single final-state common prefix; the two historical tombstone probes are not preserved. It uses the existing write transaction and default conflict failure. As an unaccepted candidate, unrelated tables merge against an empty base: source-only rows are inserted, target-only rows remain, and differing rows sharing a key fail atomically. The unaccepted candidate supports equivalent ordinary schemas with composite primary keys and ordinary scalar fields, excluding auto-increment, JSON and vectors; foreign keys (including incoming references), special indexes, explicit transactions and prepared statements are rejected; candidate conflict FAIL/SKIP/ACCEPT use the bounded final-state comparison. Default `DATA BRANCH DIFF source AGAINST target` compares the same supported tables through one read view, including unrelated tables; candidate COLUMNS, OUTPUT COUNT, SUMMARY and LIMIT use the same row differences; LIMIT sorts before truncating, unlike MO's streamed truncation before sorting (including its zero limit behavior). Named snapshot qualifiers are supported for CREATE and DIFF within the same tenant for snapshots with v83 source identities and ordering metadata. Older snapshot records without provenance are rejected as branch inputs while ordinary snapshot reads remain available. File output and prepared execution are rejected. MERGE and historical DIFF retain the existing administrator requirement. Ordinary current-table DIFF accepts qualified table names across databases in the current tenant and checks SELECT on both tables in the same read view. For column storage it rejects an already-open transaction; with `autocommit=0`, the first DIFF can open a transaction and subsequent DIFF statements require a transaction end. Ordinary column inputs share a bounded materialization budget. Column-storage CREATE and MERGE and historical column inputs remain outside this scope. Both commands compare final states; MO also uses history events. Full event-based LCA merge, protection reclamation and the rest of Data Branch are not implemented; PITR remains a separately limited Rocks table candidate. Restart and failure validation is tracked in the task evidence, not implied by this entry.

# 2026-11-26：无主键 PITR 候选（未验收）

Rocks 普通无主键表候选按表内物理行键重建历史，旧层级策略迁移时以真实迁移提交建立基线；候选通过定向测试、模拟 v5 故障注入及强杀迁移、真实 MySQL 临时服务重启窄测。重复名称及同一目标的 PITR 策略错误文本依据固定 MO `pkg/frontend/pitr.go` 对齐。完整验收尚未完成，不能据此声明完整兼容。

格式采用独立 `+pitr-v6` 行布局后缀。起点 `c8da2bdb` 的 `rocks/table.rs::Source::table` 在打开 rows 时要求精确布局或其已知列布局/历史后缀，而旧 `history.rs::base_layout` 只识别至 `+pitr-v5`；结合旧 `columns.rs::column_layout` 的精确比较，源码表明旧 reader 会在打开新布局 rows 时拒绝，非实机旧二进制验证。它不是跨克隆行身份格式。事务取消回滚及与 branches 联合格式仍需合流验证。

续工 `+pitr-v7` 对 Rocks 数据库策略记录目录前像及覆盖基线，仅历史与当前目录和 schema 完全相同、对象身份一致、各表均支持行历史时恢复全库；出现额外或缺失对象、复杂形状、没有覆盖基线或历史早于基线时拒绝。受保护 schema 变更、变更后的库对象/权限重建及历史 GC 尚未实现；固定 MO `pkg/frontend/pitr.go:1351-1400,1462-1505,1516-1545` 能依据历史目录及历史建表 SQL 重建，完整语义不同。

基线 c8da2bdb 的 Rocks 构件实际创建旧库，再由 v7 构件升级；旧时点被拒绝，新时点的无主键重复行整库恢复及重启通过。模拟 v5→v7 的迁移与后续目录写入也经历注入失败和 SIGKILL。c8da2bdb 及 v6 实际 reader 均拒绝打开 v7 合成库。事务取消回滚和 branches v84 仍须合流验证；以上均为有界候选，不代表完整持久化验收。官方 `pitr_basic.sql` 在 v6 候选上的 pristine 增量回放为 172/228，首错为集群策略未实现；SHOW 元数据及其余差异仍待核验和实现。

# 2026-11-26：Rocks 表级 PITR 生命周期候选

表级策略另支持 MO 的等价语法 `FOR DATABASE db TABLE t`；它复用同一持久规则，并不代表数据库级策略已实现。

现有受限表级 PITR 增加普通 SQL 的 DROP/ALTER（含 IF EXISTS）与 h、d、mo、y 范围；策略按创建租户隔离，DROP 撤销表注册但暂不回收历史。旧小时策略按原格式读取，非小时策略令旧 reader 拒绝而非误解释。日历窗口按 UTC 计算；时间字符串仍按 UTC 解析，与 MO 服务本地时区存在差异。仅限单整数主键且无索引、外键、自增等既有限制；账户、库、集群、继承、SHOW、DDL 历史、已删除对象恢复和 GC 均未对齐。定向验证与官方原文件结果见任务 RESULT，不能将此子集视为完整 PITR 或生产持久性验收。

# 2026-11-26 FULLTEXT json_value 与评分候选（未验收）

JSON 或文本 JSON 列支持 `WITH PARSER json_value` 候选；叶值作为完整词而非 `json` parser 的二次分词，独立 CREATE INDEX 可回填现有事务性 posting，持久表内联索引也初始化完成标记。完成标记存在且归并在 16 MiB 预算内时，评分的文档数、长度与查询项频率从该事务快照的 posting 重建，否则回退扫描。固定 MO 同样在查询期从索引聚合统计，源码入口见 ADR 0152；Rust 查询仍对候选行重新分词复验，并扫描完整 posting，不能宣称执行计划或性能等价。CLONE、临时表、旧索引和部分形状仍无完成标记；多列只接受不依赖位置的布尔查询，多列自然语言和短语明确拒绝，MO 支持多列。截断拆开 UTF-8 字符时明确拒绝，与 MO 的字节截断不同；排名数值与 MO 的完整差异尚未核验。redb 定向测试、索引路径反证及回填/更新的注入失败和进程强杀恢复通过；真实 MySQL CLI 与 MySQL 协议窄探针覆盖 json_value 查询、评分和重开。Rocks、原版官方 SQL、旧 reader、普通写取消原子性、物理断电和完整门禁均未验收。相关格式和共享写入口须与并行模块协调，详见 ADR 0152 与本任务收据。

统计口径源码证据（固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`）：`pkg/sql/colexec/table_function/fulltext_tokenize.go:270-271` 写每个有词文档的 `__DocLen` 索引项；`fulltext.go:42-43,724-731` 查询时对该索引项求文档数及平均长度；`fulltext.go:611-615,690-712` 对匹配流按文档计词频并累计查询项文档频率；`pkg/fulltext/fulltext.go:206-223` 消费这些统计计算 TF-IDF/BM25。Rust 的 `fulltext/postings.rs:256-333` 从持久 posting 聚合文档，`fulltext.rs:308-337` 统计文档数、长度和查询项频率，`:431-443` 求分；与 MO 同为查询期聚合索引，不新增 v85 写时计数。两者索引布局、查询计划和边界行为仍不等价。


续接验证：macOS 本树 `rocks-sql` 的 FULLTEXT 集中测试 20/20 通过（包含损坏未命中基础行、移除完成标记后扫描失败的双 parser 路径反证）（部分 redb 专项按 feature 排除）；真实 mysql CLI 经单个临时 loopback 服务验证默认 parser 和 json_value 的 TF-IDF/BM25、事务回滚、提交后进程强杀与重开。固定 MO 的未修改官方文件使用 pristine tester `309a0ca` 和本树 redb debug 构件逐文件回放：`jsonvalue.sql` 37 通过、1 失败（第 78 行多列短语仍拒绝）；`fulltext_membership.sql` 22/22、`fulltext_pushdown.sql` 14/14；`fulltext.sql` 132 通过 / 78 失败 / 1 abnormal，`fulltext_bm25.sql` 132 / 62 / 1 abnormal，`fulltext1.sql` 49 / 16，`fulltext2.sql` 199 / 22 / 3 忽略。主文件及 BM25 大表写入发生 6 秒客户端超时且清理报写事务活跃，之后存在级联错误，不能把这些结果归结为评分通过或完整失败。其余差异包括错误文本、旧 json parser、EXPLAIN 和其他 SQL 能力；未对性能作比较。`json_value` 的多列短语和自然语言仍拒绝：MO `fulltext_tokenize.go:238-263` 跨列位置使用输入的原始二进制 JSON 字节长度，Rust `fulltext/json.rs:26-44` 使用文本长度，不能直接放宽。排名精确一致性、普通写取消后继续提交的全文索引原子性、跨模块合流和完整 `make check` 未验收；详见本轮 fulltext RESULT 与原始回执。

**第十轮内部候选（2026-11-27）：** 新列库使用格式 85、MLAY v2 热行及 MOBJ v2 尾目录；格式 84 继续读写 v1 热行及对象，新 reader 可读既有 v1 对象。旧 reader 启动时拒绝 85。物理对象 GC 在没有活动快照和持久根时执行，封存候选由进程内租约保护；有任一活动快照或持久根时保守拒绝回收。目录定位的文件读取次数恒定，目录校验与查找的工作量仍随目录大小增长。真实断电、满盘与完整产品兼容未据此声明通过。

第十轮 MOBJ v2 最终布局：位置引用携带目录槽号，单列按槽号读取并校验单个带 CRC 的目录项和 footer，读取量与目录项数无关；完整对象逐列检查仍随列数增长。此前同节关于单列目录线性读取的说明已被本段取代。

**部分验证候选（2026-11-27，第十一轮 SQL 私有片段）：** 列式事务支持分片溢写、保存点回滚和流式发布；主键点查、扫描、聚合与约束检查合并私有写入。测试阈值下真实 RocksDB 覆盖多片段、跨会话隔离、回滚、提交和提交前强杀；片段数上限、重复扫描成本与未自动回收孤儿见 ADR 0178。不声明完整 SQL 兼容或真实断电恢复。

**列式 SQL 第十二轮候选：** 自增整数主键沿用行表自治序列，回滚允许空号；单列和复合主键更新通过私有写集和 Publisher 发布。列式 ALTER TABLE、CREATE INDEX 和 DROP INDEX 明确拒绝，TRUNCATE 重建序列。具体验证范围和门禁结果见本轮交付记录；二级索引、外键、多表列式变更和完整故障恢复尚不属于该候选能力。

**第十三轮列式二级索引候选（2026-11-27）：** 列式表支持普通及唯一二级索引的建表、回填、删除和 DML 维护；唯一 NULL、复合键和前缀沿用既有索引语义。完整整数键与整数字面量的单表等值查询及写操作可选择索引，其他形状包括 JOIN 仍使用列扫描；非整型或复合主键的候选回表当前扫描列视图。真实 RocksDB 定向测试覆盖冷热数据、溢写、回滚、RC/RR、前缀、LOAD、TRUNCATE、重开和进程强杀；真实断电、满盘和完整产品兼容仍未验证。

**第十四轮列式裁剪候选：** 普通扫描、聚合和 JOIN 批探测可按已证明等序的常量比较及 NULL 判断筛选冷块，复合主键前缀可按排序键范围排除冷块；热增量仍扫描，私有更新或删除时保守读取所有块，纯私有插入仍独立遍历。SQL 比较与错误行为仍以完整谓词为准，无法精确编码或含可能报错合取项时不下推；没有新增 SQL 对外语义或持久格式。

**第十五轮合流（2026-11-28）：** 真实 RocksDB 测试验证列式源表 `CREATE VIEW`、服务端文本 `LOAD DATA INFILE`、25,000 行复合主键私有写集（有界索引 + $O(F \log F)$ 堆归并 + 二进制 `Row v1`）、只读对象缓存与 GC 同步驱逐、冷块投影定点单槽解码以及列存目标禁用逐外行主键嵌套循环 Join；完整项目门禁通过。私有版本索引超过 256 MiB 时拒绝操作，列存目标 `INSERT SELECT`/`CTAS` 仍受原有护栏限制（留待第十六轮）；旧表历史位置上限、热行与单块预算、真实断电、满盘和分布式 HA 限制继续适用。

**第十六轮合流（2026-11-28）：** 列存目标普通 `INSERT SELECT` 走既有物化与列写集路径（`IGNORE`/`REPLACE`/`ON DUPLICATE KEY`/`CTAS` 保留既有拒绝）；`DataBatch` 文本列升级 16B `StringView` + 连续 arena + 按需空值位图，`MCOL` 整数/浮点/`TIME`/最高 38 位 `Decimal` 与文本直接解入紧凑扫描中间列，有符号整型常量比较/`BETWEEN`/`IN`/`AND`/`OR` 走紧凑列过滤，双键分组借用列值查组并支持纯 `COUNT(*)` 批量计数。不新增持久格式或对外兼容声明；纯块级元数据冷块直写 `MOBJ v2`、非文本定宽列与 `SelectionVector`/通用向量聚合留待第十六轮续跑（round-16b）。

**第十六轮续跑候选：** 行存批次空值位图为内存实现，既有 JSON 与 packed 格式不变；旧布尔切片接口按需生成兼容视图。定向测试及完整门禁以本轮结果为准，尚不能据此声明新增 SQL、持久化或完整向量执行能力。

**第十七轮合流（2026-11-28）：** 内存定宽 `DATE`（`i32` 天数）与 1–38 位 `DECIMAL`（`i64`/`i128` 系数）、安全向量列过滤、全局/双键分组数值聚合及 `read.rs` `DateDays` 内存预算计费合入主线，沿用既有 SQL 与持久格式，`FLOAT`（32 位）比较与部分表达式仍回退标量路径。自动提交普通文本 `LOAD DATA [LOCAL] INFILE` 面向非临时、无外键/依赖表、无二级索引、具支持标量单列或复合主键的列存表时，流式分块（单块上限 `8192` 行 / `16 MiB`，单次上限 `16,384` 块）直写不可变 `MOBJ v2` 并在首次发布 `block_indexed` 冷块时原子升级数据库格式至 86（旧 reader fail-closed 拒绝 86；格式 84/85 兼容读写；`IGNORE`/`REPLACE`/`ON DUPLICATE KEY`/显式事务/二级索引继续走既有路径）；块级点查、首次覆盖、改主键、删除、旧快照 MVCC、压实、GC、重开、进程强杀恢复、`AUTO_INCREMENT` 与故障注入已通过真实 RocksDB 测试与完整 `RUST_TEST_THREADS=1 make check`。当前 256 MiB 元数据上限仅覆盖已追踪暂存元数据，尚未完整覆盖读取、解码及发布副本峰值；不声明真实硬件断电、满盘或分布式 HA 验证完成。


**第十八轮（2026-11-28，无显式主键列存）：** 列存为无主键列存业务行分配隐藏 RowId，保留重复值；无主键二级索引明确拒绝，文本导入走普通写集，热行按快照分页。冷块覆盖记录仍有 100000 项和 16 MiB 的整体预算；真实 RocksDB/SQL 生命周期、105000 行热表计数/条件聚合/JOIN、重开及进程强杀恢复测试通过，串行 `make check` 通过；不声明 MO 完整兼容、真实断电或分布式 HA 验证完成。
# IN_RANGE 候选（2026-11-29）

普通 SQL 表达式支持 `IN_RANGE` 的四种开闭边界、首参 NULL、逆序或非零标志的相等边界折叠。绑定先以原始类型计算两组比较目标并检查是否一致，然后在两个边界均可窄化时采用首参类型；语句上下文缓存目标、转换后边界和标志。UINT8 常量标志溢出在此入口映射为 `1690/HY000`，真实 MySQL 客户端已验证当前候选的 wire 错误号与状态，固定 MO 源码支持该状态，MO 动态 wire 对照未运行。

TEXT 列与空字符串和非空字符串分别形成 CHAR、VARCHAR 比较目标，目标不一致时绑定期返回 `20203/HY000`，包括空表；同目标的字符比较复用现有字符转换。

当前仅实现经对照的数值、字符及同域时间类型组合，其他配对可能返回 `1235/0A000`；特别是跨日期类型、日期与数值的转换尚未实现，不能按通用日期比较推断。DECIMAL 宽度、舍入以及复杂常量表达式仍有未验证边界。非空区间、非 NULL 首参且 flag 为 4–255 时当前候选返回 false；MO 有序向量源码使用低两位，而标量行为尚缺动态对照，不能声明一致。完整 `make check` 和真实 MySQL 合成探针通过；固定官方文件独立回放 368 项中 338 通过、29 失败、1 异常，百万行装载先触发 6000 ms socket 超时，整文件未通过，后续结果包含写事务占用及缺表，不代表全类型兼容。
## VARCHAR 整数系列列块写入候选

在已有自动提交、空持久单主键表、完整映射等条件下，全部目标列为 VARCHAR 且各列宽度容纳实际首尾整数十进制表示时可进入现有列块发布。负号计入宽度，空系列允许；不能证明时继续普通路径。字符串按现有字节键逐块排序并保留跨块查重，整数顺序不等于键序。固定 tester 和 6000 ms JDBC 的原 `operator/in_range_operator.sql` 单文件回放 368/368 通过，无失败、忽略或异常；不据此宣称其他文件或完整 MO 兼容。版本、真实客户端及性能对照见本阶段证据。
# Round 21 临时列帧候选

根 INNER JOIN 的受限整数列帧仍待定向和完整验证；不据此增加 MO SQL 兼容声明。复合键、混合 payload 和多层列式 spill 尚未覆盖，其他形状沿用原有执行路径。

# Rocks 双槽准入内部阶段（2026-11-30）

内部写准入原语已在测试构造下接入 Engine。生产仍使用既有写入路径，组提交及恢复验收尚未完成。

**W2 RESTORE 集成复审修复（待验收）：** V1 和 V2 集群恢复均要求 sys 的既有管理员角色；V2 表恢复遇到当前会话同名临时表时拒绝，移除遮蔽后才可恢复。账号删除在原子事务中解除本租户持久列绑定，继续保留历史保护和订阅隔离。定向验证及尚缺的服务强杀和服务级索引路径证据以本轮报告为准，不据此提升 MO 兼容或持久性声明。

# W3A 切片 2 施工状态

**Unverified：** 工作区与逻辑锁已接入共享实例预算、启动期 `(0,0,0)` SQL 私有片段分页回收与双门 `Visibility` 并发修复；行存键值及列存增量回放前已统一预留工作区预算并保持至原生 `WriteTransaction` 结束。唯一键候选在 `row_lock_sql.rs` 解码/克隆/锁键构造阶段早于 `acquire_many()` 预留，以及列存 spill 片段编码阶段的细粒度预留仍待后续补齐；当前变更尚未完成全部指定验收与 2C4G 混合负载验证，不提升事务兼容或持久性声明。

# S1.1 列存 Stage103 DDL/DML 与 `s95` 统计口径（2026-12-06）

- **`s95_identity_relation_stats`（`mo_table_rows`）**：Rust 内核保持返回真实实时活行数（在 `s95_catalog.items` 插入两行后返回 `2`）；固定对照 MO 4.2.9 返回异步近似统计 `0`。`internal/compare/report.go` 保留原始 `status: "row_mismatch"` 与 `rows_match: false`，仅通过 `known_approximation: "mo_async_approximate_table_rows"` 标记该已知统计口径差异。
- **列存 `CREATE TABLE ... LIKE` / `CLONE`、`ALTER TABLE` 与 Upsert/Replace**：autocommit 列存表支持 `LIKE` / `CLONE`（含冷热行、自增高水位及常规二级索引；不含外键与显式事务）、`ALTER TABLE`（含 `MODIFY COLUMN` / `ADD` / `DROP` / `RENAME` / `PRIMARY` / `DROP INDEX`，通过 `column_catalog::detach` 与新表身份重建列布局，不含外键与历史保护表）以及 `INSERT IGNORE` / `ON DUPLICATE KEY UPDATE` / `REPLACE INTO`（覆盖冷块、热行、唯一索引与 savepoint 回滚；不含无主键 `REPLACE INTO` 与 `CREATE TABLE ... AS SELECT`）。

## 2026-12-12 显式事务创建列存表

**Implemented**。直接列定义、整数及 VARCHAR 组成的主键、非唯一普通索引在现有私有目录和列发布路径执行。原始首表的双连接提交/回滚、同事务写读、提交后重开与已有 moi_version 重复建表有差分记录。缺表错误码、重复键 SQLSTATE 与隔离变量读回仍为 Gap。正式业务就绪、多节点及其余 schema 条件待验。[逐项条件和实测](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

**Implemented**。第二批在同一路径接受普通 UNIQUE、默认起点的整数 AUTO_INCREMENT 和隐式行标识。真实客户端对照验证复合唯一冲突时整条多值 INSERT 失败、原行保留，无显式主键表可保留重复值，首次生成的整数键为 1。SQLSTATE 仍有差异。显式事务内 ALTER 的准入属于独立 Gap。[两端与改前记录](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

**Implemented**。第三候选在新表事务中支持默认分词的内联 FULLTEXT，命中行随事务内更新而变化。正式 seed 和实际空库启动均越过 workflow_agent_search_index。第四候选继续验证 CHAR 复合键与默认动作的同库父子约束。乐观模式的并发同名建表和跨连接删库仍为 Gap。[固定 MO 的两种事务模式与 MOI 表定义清单](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

**Implemented**。第四批在新表显式事务内对 CHAR 复合主键和无显式动作的同库表级外键通过双端读写验证。父行删除和孤儿行插入都被拒绝，两端错误号和 SQLSTATE 有差异。固定 MO 和候选的正规 MOI 初始化器均通过，现役 MOI 随后的已存在库核对因重复列诊断未通过。11 项 Linux 内核专项通过。第五批针对单列 ADD COLUMN 的已存在列诊断验证事务状态及授权；实际增加列另行验收。[行为账本和原件差异](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

### 显式事务中的租户全文表

| 前置条件与观察 | 状态 | 验证 |
|---|---|---|
| 私有新表内联 WITH PARSER ngram，中文/英文 MATCH、修改后查询、回滚和提交 | Implemented | 固定 MO 和第六候选同一套真实 SQL，输出逐行相同。[逐句结果](../compatibility/results/2026-12-12-moi-bootstrap/sixth-ngram.log) |
| 空库按 MOI 租户表依赖顺序建表，使用租户身份重连并列出目录 | Implemented | 第六候选真实 AccountProvider 读到 200 表。固定 MO 在产品数据库保护入口结束。[产品差分](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md) |
| 系统管理员切换 moadmin 后使用产品行列权限 | Gap | 产品探测在固定 MO 可用，第六候选返回 1235。授权和实际过滤仍需成对验证。[产品探测](../compatibility/results/2026-12-12-moi-bootstrap/sixth-iam.txt) |

**业务入口 Implemented，角色查询待核实。** 独立 UC 和 Keycloak 通过正规 PKCE 登录合成用户，现役 MOI 连接第六候选，从空列表创建工作区并按同一 ID 读回。权限接口返回 503，租户目录与工作区资源的授权投影分别取证。UC 使用独立的 4.2.8 元数据库。[登录](../compatibility/results/2026-12-12-moi-bootstrap/local-dev-sixth-private-login.log) · [工作区](../compatibility/results/2026-12-12-moi-bootstrap/local-dev-sixth-workspace.log)

**正则谓词与 MOI 业务替换。** 第七候选的 `REGEXP`、`RLIKE`、否定形式和命名函数复用有界正则执行器。固定 MO 的正向运算符原件 89/89，否定原件 85/86，负向第 32 行值一致、结果字段不同。非法模式的诊断仍有差异。MOI 的业务与性能以实测第六候选单列。[原例逐项变化](../compatibility/results/2026-12-12-moi-bootstrap/seventh-regexp-delta.tsv) · [业务与性能对照](../compatibility/results/2026-12-12-moi-bootstrap/moi-business-status.md)

**VARCHAR 主键写入与故障校验。** 列存单列 VARCHAR 主键的字符串等值 UPDATE、DELETE 使用已有主键读取和剩余条件过滤。实测版本、读写事务延迟及并发可见性见[同驱动对照](../compatibility/results/2026-12-12-moi-bootstrap/point-dml-comparison.md)。列存对象的缓存命中补充现场头尾与所用目录项检查，数据完整性门禁单列。

非系统租户的初始管理员显式选择 public 或已授予的自定义角色时，Rust 按现有保留成员 ID 读取权限，Go 使用受限用户会话。现场 MO 4.2.8 与固定源码构建的已连接会话在成员资格撤销后读表的结果不同，验收按参考版本分别记录。[驱动与业务对照](../compatibility/results/2026-12-12-moi-vector-transaction/README.md)
