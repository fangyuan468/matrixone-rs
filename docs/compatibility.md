# MO 替代能力矩阵

最终目标是 MO 的对外能力对齐；以下分期顺序不构成永久删减。
当前有真实 MySQL 客户端可连接的本地 SQL/事务/精确向量子集，**不能替代 MO**。
领域缺口、原始 case、依赖与竞品取舍见[全功能缺口账本](full-capability-gaps.md)。
尚无通过完整业务验收的可切换应用；源码/用例复用与数据库切换分别评估，见 [MO 复用与拓扑评估](mo-reuse-and-topology-assessment.md)。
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

密码历史次数与时间间隔已有[租户级子集](adr/0069-password-history.md)，敏感历史摘要不向 SQL 投影；MO 对应目录查询、现代抗离线猜测哈希和完整密码管理仍是缺口。首次设置历史变量或保存非默认 host 升级至 v39，旧版拒读，升级前需要一致备份。

数值 `CAST` 支持整数、浮点和字符串到数值类型的有限转换及 SIGNED/UNSIGNED 别名；浮点文本中的十六进制前缀或下划线暂明确拒绝，精度、二进制、DECIMAL、日期时间、部分特殊值、持久视图和完整错误/元数据仍有缺口。转换与列赋值规则独立，官方用例和隔离参考中的差异见 [ADR 0116](adr/0116-numeric-cast.md)。

标量 `/`、`DIV`、`%` 与 `MOD` 支持有限整数和浮点子集；默认普通查询除零返回 NULL，DML 已求值除零返回错误，`@@sql_mode` 只读报告 `ERROR_FOR_DIVISION_BY_ZERO,STRICT_TRANS_TABLES`。含未显式转换小数字面量的嵌套表达式、DECIMAL 列、部分混合数值和持久视图仍明确拒绝；完整 SQL 模式、元数据及类型规则未对齐。参考及边界见 [ADR 0117](adr/0117-scalar-division.md)。

`YEAR`、`MONTH`、`DAY`、`DAYOFMONTH`、`DAYOFWEEK`、`DAYOFYEAR`、`WEEKDAY`、`QUARTER`、`HOUR`、`MINUTE`、`SECOND` 和 `MICROSECOND` 有有限日期时间字段提取子集，TIMESTAMP 按会话时区处理；部分类型转换、持久视图、完整错误和元数据仍有差异。TIME 超过 24 小时的 `HOUR` 以固定 MO 源码的取模行为为基线，与隔离 4.2.8 镜像探针不同；镜像和源码是否同版未核实。参考、边界与原用例见 [ADR 0118](adr/0118-temporal-components.md)。

数据库和表目录查询支持 `LIKE`、有限 `WHERE`，以及 `SHOW TABLES FROM/IN` 指定库；复用租户事务视图和指定库的权限检查。`SHOW FULL TABLES`、参数化过滤、快照和发布订阅等仍未实现，结果元数据与隔离 MO 参考仍不同；范围、参考及原始回归见 [ADR 0105](adr/0105-show-catalog-filters.md)。

SELECT 中不引用外层列的 `EXISTS` / `NOT EXISTS` 和单列 `IN` / `NOT IN` 有有限实现，复用事务视图并在预处理及执行时检查底层对象权限。普通 `EXISTS` 跳过未使用的投影；含聚合和 HAVING 的表达式消除、数字序号排序等仍有已知求值差异。相关、行值和标量子查询、UPDATE/DELETE 谓词及持久视图、完整类型转换及资源溢写仍未完成；预算、参考和差异见 [ADR 0106](adr/0106-independent-predicate-subqueries.md)。

`INSERT ... SELECT` 有有限实现：复用既有查询能力，在写入前于同一事务视图物化来源，预处理和执行时检查目标与来源权限。自读、失败原子性、空结果列数和事务回滚有定向覆盖；大于 4 MiB 的来源结果拒绝，CTE、UNION、完整表函数、IGNORE、冲突更新和完整类型转换仍未实现。非相关整数 `generate_series` 来源支持已有过滤、聚合、JOIN、预处理及写入路径；日期时间系列、相关 APPLY、其他表函数、流式大结果和部分参数类型仍是缺口，详见 [ADR 0115](adr/0115-integer-series.md)。多次插入可使表超过既有查询扫描预算；删表和删库已改为事务内范围清理，限制见 [ADR 0114](adr/0114-range-cleanup.md)。单写者事务与 MO 并发重试不同。NULL 与列数错误码、元数据同隔离 MO 参考有差异；范围和参考见 [ADR 0113](adr/0113-insert-select.md)。

## 能力与替代门禁

下表源码路径均相对 MO 参考提交；测试目录相对 `test/distributed/cases/`。
P0–P7 见 [路线图](roadmap.md)。未列出的新能力应在跟进上游时补入，不视为默认不支持。

| 对外能力 | 已核对的基线位置 / 测试目录 | 本项目状态 | 验收重点 / 阶段 |
|---|---|---|---|
| Go/Rust 原生版本协商 | 本仓库 `native_test.go`、bridge 单测、[ABI 12/13 双向交叉链接](adr/0112-time-columns.md)、[历史版本实验](adr/0038-system-bootstrap-credentials.md) | 当前 ABI 13.0；12.x Go/13.x Rust 及 13.x Go/12.x Rust 均启动拒绝；历史次版本混用范围见相应 ADR | Go 检查主版本；能力位只覆盖本地 SQL/精确 f32/f64 向量/signed 自增/VARCHAR 子集；P0/P1 |
| MySQL 协议、驱动与 ORM | `pkg/frontend/`；`prepare`、`system_variable` | Connector/J 8.0.15 默认会话状态选项下的基础事务子集 Verified；服务端预处理复用类型时逐次解码参数，[ADR 0082](adr/0082-decimal-columns.md)；完整能力 Planned | 握手/认证、包边界、字符编码、预处理、metadata、错误；固定 128 KiB 输入、每语句 64 KiB 长参数及超限断连与 MO 动态 `max_allowed_packet` 不一致；连接数默认 32、启动可设 1–64，超限断连且无 SQL 动态设置；P1/P2，[ADR 0017](adr/0017-mysql-packet-budget.md)、[ADR 0029](adr/0029-public-and-role-membership.md) |
| SQL 方言、类型、NULL、转换 | `pkg/sql/parsers/`、`pkg/sql/plan/`；`dtype`、`expression`、`charset_collation`、`pg_cast` | 子集 Verified；完整类型 Gap | 不止语法，含精度、排序、时区和错误；P1/P2 |
| DDL、目录、系统表 | `ddl`、`database`、`table`、`metadata`、`view`、`temporary` | 建库/删库/建表与目录查询子集 Verified；系统表/DDL 提交 Gap | 已核对样例的目录结果及执行字段，大小写、其余 metadata 和建库 affected rows 仍有差异；内建 default 不可删；依赖、原子变更、隐式提交、information_schema；P1/P2 |
| DML、主键、约束和索引 | `dml`、`replace_statement`、`foreign_key`、`auto_increment`、`sequence`、`fake_pk` | BOOL、整数、DATE、DATETIME、TIMESTAMP 或 TIME 单列主键、无主键重复行 CRUD、有限整数自增及二级索引子集；非自增单列主键更新支持有限子集；完整自增/其他约束/索引 Gap | 二级索引条目事务性维护并检查唯一性，可展示、创建和删除已支持索引；优化器不使用索引，ALTER INDEX、独立 INDEX 权限和外键缺失。删除与回滚、范围清理和参考差异见 [ADR 0094](adr/0094-drop-index.md)、[ADR 0114](adr/0114-range-cleanup.md)，其余见 [ADR 0091](adr/0091-secondary-indexes.md)、[ADR 0092](adr/0092-show-index.md)、[ADR 0093](adr/0093-create-index.md)；P1/P2 |
| 事务与隔离、锁、取消 | `pkg/vm/engine/tae/`；`optimistic`、`pessimistic_transaction`、`disttae` | 本地单写者自动提交、隐式及显式事务与部分事务 DDL 子集 Verified；MO 隔离/锁 Gap | 已支持库、表、视图及索引 DDL 复用显式事务，可随行修改提交或回滚，限制见 [ADR 0095](adr/0095-explicit-transaction-ddl.md)。自动提交关闭时 SELECT 也占用唯一写者；事务内删库/删表/截表/删索引的范围清理见 [ADR 0114](adr/0114-range-cleanup.md)，修改开始后不响应取消。并发历史、死锁和未知提交结果仍待验证；P1/P2/P6 |
| 连接、聚合、子查询、CTE、窗口 | `join`、`subquery`、`cte`、`recursive_cte`、`window`、`union`、`time_window` | 普通表有界连接、COUNT/MIN/MAX/SUM/AVG、有界分组、单来源派生表及独立谓词子查询有子集；完整连接、聚合和其他查询形态仍未完成 | [ADR 0099](adr/0099-bounded-table-joins.md)：普通表逗号、CROSS 及 ON 内外连接逐表鉴权，限定来源数和工作量；视图/系统表连接、USING/NATURAL、混合来源与 spill 尚未实现。[ADR 0103](adr/0103-derived-table-sources.md)：单个非 LATERAL 派生来源复用同一事务视图和逐表鉴权，支持嵌套、部分列别名及既有分组；派生来源参与外层 JOIN、完整相关子查询和持久视图未实现，内层结果累计超 4 MiB 拒绝。[ADR 0106](adr/0106-independent-predicate-subqueries.md)记录独立谓词子查询的作用域、权限、逻辑预算及相关/行值缺口。[ADR 0078](adr/0078-bounded-grouped-aggregation.md)、[ADR 0098](adr/0098-numeric-aggregates.md)：过滤、NULL、单表达式 DISTINCT、组键/别名/位置、HAVING、排序、prepare/参数和授权撤销已有有限路径；分组状态超 4 MiB 拒绝，未 spill。数值聚合以固定源码的整数返回类型为基线，与所测 4.2.8 镜像不同；完整类型/转换、聚合持久视图、collation、标签及错误未对齐。官方结果见[回归记录](mo-regression.md)；P3 |
| 优化器、统计、EXPLAIN、计划缓存 | `optimizer`、`analyze`、`hint`、`plan_cache` | Planned | 语义等价、失效、真实计划、关键业务性能；P3 |
| 多租户、账号、角色、权限 | `tenant`、`security`、`zz_accesscontrol`、`sql_inject` | 账号、初始管理员、系统及非系统普通用户默认角色、库/表所有权和有限删除有子集；部分[原始文件通过](mo-regression.md#单机提交可见性屏障阶段复测)，完整账号与连接能力 Gap | public 与批量用户直接角色成员仅有子集（[ADR 0032](adr/0032-batch-role-membership.md)），多级继承仅支持部分建库和对象权限（[ADR 0033](adr/0033-role-inheritance.md)），普通用户会话支持有限主副角色切换（[ADR 0034](adr/0034-set-role.md)、[ADR 0036](adr/0036-secondary-roles.md)），库级建表授权/撤销有子集（[ADR 0035](adr/0035-database-create-table-grants.md)）；管理员及事务角色切换、完整副角色、其他通用对象授权、账号状态、主动断连、所有对象与旁路隔离、完整撤权及重绑定待实现；P2，[ADR 0029](adr/0029-public-and-role-membership.md) |
| 数组、向量类型/函数及检索 | `pkg/vectorindex/`；`array`、`vector` | VECF32/VECF64、CAST、算术/比较、向量 abs/sqrt、切片、距离、范数、余弦、负内积与归一化子集已实现；完整向量/ANN Gap | array 795/1272、vector 352/974 语句匹配，整体失败；标量重载、余弦批处理及部分输入/错误仍有差异；P4 完整 SQL/融合验收 |
| 全文与融合查询 | `pkg/fulltext/`；`fulltext` | Planned | 分词/评分/DDL、事务新写入、标量过滤与关联；P4 |
| JSON、地理与扩展函数 | `function`、`geo`、`dtype` | JSON 列子集 Verified；函数和地理 Planned | 函数、返回类型和异常；函数清单需逐项提取；P2/P5 |
| LOAD/导入导出、Stage、外部数据 | `load_data`、`stage`、`save_query_result`、`query_result` | Planned | 格式、权限、部分失败、原子性与大数据内存；P5 |
| UDF、过程及插件能力 | `udf`、`procedure`、`plugin` | Planned | 语言/协议覆盖、资源限制、安全与错误；P5 |
| 备份/恢复、增量与灾难恢复 | `pkg/sql/parsers/tree/backup.go`；`snapshot`、`pitr` | Planned | 一致性点、格式、故障中断与恢复后校验；P5 |
| 快照、时间旅行、分支/合并 | `snapshot`、`pitr`、`git4data` | Planned | 目录与数据历史、冲突、权限、保留水位；P5 |
| 发布订阅及变更交换 | `publication_subscription`；CDC 具体协议待调查 | Planned；CDC 契约 Unverified | 位点、顺序、重放、租户与保留关系；P5 |
| 分布式存储、事务及扩缩容 | `disttae`、`pkg/vm/engine/tae/`；节点协议专项调查 | Planned；故障语义 Unverified | fencing、副本、跨片提交、分区与恢复；P6 |
| 运维、配置、指标和系统任务 | `system`、`system_variable`、`task`、`feature_limit` | Planned | 可服务状态、参数、关闭、资源限制与外部管理契约；贯穿各阶段 |
| 应用替换、数据迁移与回退 | 需引入实际应用查询/驱动清单 | Planned；业务覆盖 Unverified | 迁移前后数据、并发行为、性能及故障演练；P7 |

以上为领域清单，不是完整 SQL/函数枚举。P1/P2 必须从上游测试和真实调用中生成更细的机器可执行清单。

已验证的实验子集见 [实验说明与原始结果](../experiments/README.md)：Go/Rust 批量求和与协作取消；
redb/SQLite 回滚、稳定读快照和 30 次进程强杀恢复；USearch 128 维 L2 检索、精确基线、租户过滤、保存重载和删除重插；
redb 快照下向量版本/删除/未提交条目过滤。均不是 MO SQL 差分通过，不能将领域状态整体提升为 Verified。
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

密码强度已实现租户级 `validate_password` 创建/改密子集：策略变量原始文件已通过，密码错误不会回显候选密码，与 MO 文案不同。登录重试及临时锁已有[单机子集](adr/0067-login-retry.md)，原始重试文件仍有失败；历史及有效期等仍为 Gap。持久化格式、旧程序拒读和官方回归分别见 [ADR 0066](adr/0066-password-validation.md)、[ADR 0067](adr/0067-login-retry.md)及[回归记录](mo-regression.md#认证重试阶段复测)。

当前可执行子集（Verified 仅指标明范围；部分样例的 MO 差分另行列出，不代表整领域通过）：

`BETWEEN` / `NOT BETWEEN` 已接入现有标量比较、过滤、连接条件、写入谓词与参数子集；元组、完整混合类型转换和持久视图定义仍未支持，范围与参考见 [ADR 0100](adr/0100-bounded-between.md)。

`LIKE` / `NOT LIKE` 支持有限文本模式、NULL、过滤、连接和写入谓词、预处理参数；普通 SQL 字符串保留 `\_`、`\%`。单次模式及匹配资源有上限，旧视图按旧语义读取；显式 ESCAPE、非 ASCII ILIKE、完整类型转换和排序规则仍未对齐，范围与参考见 [ADR 0101](adr/0101-like-and-string-escapes.md)。

`CASE`、`IF`、`IFNULL`、`COALESCE` 和 `NULLIF` 支持有限整数、文本、布尔及 NULL 表达式；先绑定所有分支，再求值选中分支。混合有符号/无符号结果、布尔与整数的简单 CASE/NULLIF 比较、完整类型转换和持久视图定义等尚未支持；`CASE WHEN ?` 预处理形状也有缺口。具体边界与参考见 [ADR 0102](adr/0102-conditional-expressions.md)，官方结果见[回归记录](mo-regression.md)。

`LENGTH`/`OCTET_LENGTH`、`CHAR_LENGTH`/`LENGTHUTF8` 和 `CONCAT`/`CONCAT_WS` 已实现有界字符串、整数、BOOL、DATE 与 NULL 子集；浮点和其他转换、持久视图、完整字段标签与字符集仍有缺口。为防止解析线程栈溢出，所有 SQL 的解析递归上限从 64 降至 24，过深 SQL 会返回解析错误；参考及 NULL 差异见 [ADR 0097](adr/0097-string-functions.md)。

`LTRIM`、`RTRIM`、`REVERSE`、`UPPER`/`LOWER` 及大小写别名支持同一类型子集与表达式预算；空格裁剪、Unicode 码点反转和简单大小写映射已验证。DECIMAL 等隐式转换、持久视图、完整字符集及部分字段元数据仍有差异；范围、参考与测试见 [ADR 0109](adr/0109-string-transformations.md)。

`SUBSTRING`/`SUBSTR`/`MID`、`LEFT` 和 `RIGHT` 支持 Unicode 码点、正负位置、NULL 及部分类型转换；DECIMAL、二进制字符串、持久视图和部分字段标签仍有缺口。参数错误、参考与回归见 [ADR 0110](adr/0110-string-slices.md)。

| 范围 | 证据 | 已知 Gap / 后续阶段 |
|---|---|---|
| MySQL 握手、密码拒绝、切库、文本/二进制参数结果 | internal/gateway/server_test.go、auth_native_test.go、account_login_test.go、autocommit_test.go；独立 mysql CLI；[隔离参考差分](../compatibility/results/2026-11-10-autocommit-macos-arm64.json) | 错误口令不会通过握手初始库错误码探测库是否存在，正确口令仍验证库；已接入启动身份及账号初始管理员的摘要认证和安全随机挑战。Connector/J 默认会话状态选项下基础事务通过，原始测试器使用 `useLocalSessionState=true`。无 TLS、完整 RBAC；未知用户错误码与 MO 的关系未验证；服务端预处理返回当前已支持列的初始 metadata，包装的 MySQL 错误保留错误码；结果列数或 signedness 改变时返回 1615 要求重新准备，其他 metadata 变化仍未完整处理；部分状态及结果字段仍不同；P2；见 [ADR 0015](adr/0015-authenticated-initial-database.md)、[ADR 0020](adr/0020-account-login-slice.md) |
| 账号创建、删除和初始管理员登录子集 | internal/gateway/account_login_test.go、internal/kernel/account_test.go、account_drop.rs；[MO 原始回归](mo-regression.md#默认角色连接子集阶段复测)；[ADR 0020](adr/0020-account-login-slice.md)、[ADR 0021](adr/0021-account-deletion.md)、[ADR 0022](adr/0022-explicit-account-admin-role.md)、[ADR 0023](adr/0023-account-prepared-creation.md) | 有限 `CREATE/DROP ACCOUNT`、`IF [NOT] EXISTS`、初始管理员认证及显式 `accountadmin`、两租户隔离；有限创建支持参数化预处理，删除预处理、事务和未知选项拒绝。访问账号 71/150、配置 12/53 均整体失败；完整身份、状态、主动断连和完整改密待实现；P2 |
| 普通用户角色及对象所有权子集 | `role_login.rs`、`ownership.rs`、`system_roles.rs`、`batch_roles.rs`、`role_membership.rs`、[MO 原始回归](mo-regression.md#会话副角色阶段复测)、[ADR 0026](adr/0026-object-ownership.md) 至 [ADR 0030](adr/0030-batch-user-ddl.md) | 系统及非系统普通用户可用默认角色或受权直接角色登录、创建和使用自有库表；支持无显式角色的 public 用户、有限角色授撤及批量用户创建/删除，读写重查成员。部分建库与库表权限支持角色多级继承和副角色；完整用户选项、管理员及事务角色切换、完整副角色/继承、除库表 ownership 外的 public 对象授权和完整用户管理仍缺失；默认角色撤销后 JDBC 登录仍不同于 MO；P2 |
| 带引号角色名子集 | `quoted_roles.rs`；[原始回归](mo-regression.md#带引号角色阶段复测)、[ADR 0072](adr/0072-quoted-roles.md) | 创建、改名、删除、角色及权限授撤和会话切换接受字符串形式的现有 ASCII 角色名；用户接收方保留其引号大小写语义。`inner_object.sql` 的 52 条连接异常已解除，文件仍失败；`$`、点、Unicode 角色名、完整错误及管理员会话切换等仍缺失；P2 |
| 无前缀系统用户登录子集 | `password_login_test.go`；[原始回归](mo-regression.md#无前缀系统用户连接阶段复测)、[ADR 0063](adr/0063-unqualified-system-user.md) | 无前缀普通用户仅解析到 `sys`，沿用密码、锁定和角色权限；用户名编码、代理标签、其他登录格式及删除用户后错误码等尚未完全对齐；P2 |
| 库表 OWNERSHIP 授撤子集 | `ownership_grants.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#ownership-授撤阶段复测)、[ADR 0056](adr/0056-ownership-grants.md) | 按具体对象和通配范围向普通角色或 public 授撤库表所有权，支持继承、副角色、有限转授和删除清理；库所有权不包含 CONNECT 或其他角色持有表的数据访问。账户/函数按参考拒绝，视图子集另见 ADR 0076，其他对象未实现；`role.test`、`role3.sql` 仍失败；P2 |
| 视图数据库级 DDL 权限授撤 | `view_ddl_grants.rs`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#视图数据库权限阶段复测)、[ADR 0062](adr/0062-view-privileges.md) | CREATE/DROP/ALTER VIEW 的库级权限、范围、继承、副角色、有限转授及撤权持久化已实现；两份角色原 case 仍失败；P2 |
| ALTER TABLE 单列及数据库级授权子集 | `alter_column_reshape.rs`、`write_tests.rs`、`sequence_column_positions.rs`、`view_ddl_grants.rs`；[ADR 0070](adr/0070-alter-table-add-column.md)、[ADR 0107](adr/0107-stable-sequence-columns.md)、[ADR 0108](adr/0108-alter-column-reshape.md) | 支持单列 ADD、DROP COLUMN 和 RENAME COLUMN 的有限子集及数据库级授撤/转授；原子更新行、索引和嵌套通配视图，移动自增列保持计数器身份。删复合唯一索引列时检查剩余键，删主键列重建内部行身份；显式引用旧列的视图可能失效。动态默认值、添加自增/索引约束、多列、MODIFY/CHANGE、外键和大表在线变更仍缺失，受扫描预算限制；首次保存稳定槽位会升级到 v59。完整 DDL 原 case 仍有缺口；P2 |
| 视图对象、SELECT 和所有权子集 | `view_query.rs`、`views.rs`、`view_grant_options.rs`、`view_ownership.rs`；[原始回归](mo-regression.md#视图所有权阶段复测)、[ADR 0064](adr/0064-definer-view-slice.md)、[ADR 0065](adr/0065-invoker-views.md)、[ADR 0075](adr/0075-view-select-grant-option.md)、[ADR 0076](adr/0076-view-ownership.md) | 支持有限视图及 SELECT/OWNERSHIP 的精确与通配授撤、角色继承、副角色和范围内转授；单来源视图按实测检查底表 OWNERSHIP/ALL、定义者或调用者角色。视图 ALL、非管理员撤权、ALTER VIEW、JOIN、完整依赖重绑定及结果元数据未完成；视图原 case 仍有失败；P2 |
| 视图目录 v34 | `ownership/tests.rs`、`view_query.rs`；[ADR 0064](adr/0064-definer-view-slice.md) | 首次有效创建视图或视图 SELECT 授权升级至 v34；真实 v33 数据升级、重启和旧版拒读已验证，需升级前一致备份；实际断电、磁盘满及通用迁移回退未测；P1/P7 |
| 调用者视图目录 v35 | `views.rs`、`ownership/tests.rs`；[ADR 0065](adr/0065-invoker-views.md) | 首次有效创建调用者视图升级至 v35；真实 v34 数据回滚、升级、重启及旧版拒读已验证，需升级前一致备份；实际断电、磁盘满及通用迁移回退未测；P1/P7 |
| 用户改密子集 | `password_login_test.go`、`role_lifecycle_tests.rs`、`user_ddl_boundaries.rs`；[MO 原始回归](mo-regression.md#用户-ddl-拒绝边界阶段复测)；[ADR 0031](adr/0031-alter-user-password.md)、[ADR 0038](adr/0038-system-bootstrap-credentials.md)、[ADR 0055](adr/0055-user-ddl-boundaries.md) | 管理员可修改系统启动用户、租户初始管理员和普通用户凭据；具有 ALTER USER 的普通角色可修改普通用户凭据。旧密码拒绝新连接，既有连接继续，新凭据重启后保留。已支持的多用户改密语法按 MO 整体拒绝，管理员默认角色不能分配普通用户。启动用户显式 public 登录、临时锁/策略/预处理及完整错误契约未实现；握手与改密并发边界未验证。两个相关原始回归仍有失败或阻塞；P2 |
| 用户永久锁定子集 | `user_locks.rs`、`password_login_test.go`、`role_lifecycle_tests.rs`；[原始回归](mo-regression.md#用户锁定阶段复测)、[ADR 0057](adr/0057-user-lock.md) | 支持系统启动用户、租户管理员与普通用户的 LOCK/UNLOCK；锁定拒绝新连接、既有连接继续，状态重启保留并随身份删除。改密与非空密码 LOCK 组合拒绝，UNLOCK 组合只解锁；临时锁和重试已有单机子集；完整用户目录、选项及分布式认证仍未完成；P2 |
| 租户用户、角色及系统账号目录只读子集 | `system_catalog.rs`、`system_catalog_test.go`、`role_login_test.go`；[原始回归](mo-regression.md#账号与角色目录阶段复测)、[ADR 0061](adr/0061-user-catalog-slice.md)、[ADR 0068](adr/0068-account-role-catalog.md) | 非冲突租户可经授权查询 `mo_user` 的 `user_name`、`status`、`login_attempts`、`user_host` 及 `mo_role.role_name`；系统租户可查询 `mo_account.account_name`。状态来自同一快照，撤权立即生效，直接写入拒绝。未实现字段、完整元数据、其他系统表及冲突旧库迁移仍缺失；只报告已实现表，`SELECT *` 明确拒绝；P2 |
| 库表目录只读子集 | `relation_catalog.rs`、`relation_catalog.rs` 集成测试；[原始回归](mo-regression.md#库表目录阶段复测)、[ADR 0071](adr/0071-relation-catalog.md) | `mo_database` 提供账号 ID、库名；`mo_tables` 提供账号 ID、库名、表名及表/视图类型。系统租户经授权可见各租户，普通租户限自身及共享目录；直接、通配授权边界及重启已测。其他字段、`mo_columns`、完整元数据和冲突旧库迁移仍缺失，通配列明确拒绝；当前目录扫描有预算并先枚举再过滤；P2 |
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
| 普通 `SELECT DISTINCT` 子集 | `select_distinct.rs`；[官方原始回归](mo-regression.md#2026-11-12-select-distinct-阶段回归)、[ADR 0104](adr/0104-select-distinct.md) | 单表、普通表连接、聚合结果及单派生来源的标量投影去重，支持 NULL、有限排序和 LIMIT；状态估算超过 4 MiB 拒绝。JSON、向量、完整 collation 和复杂排序仍缺失；持久视图定义、`DISTINCT ON` 和裸排序参数明确拒绝。原始 DISTINCT 文件 **88 匹配、38 不一致**，未通过；P3 |
| 单来源关系别名与列限定子集 | `relation_binding.rs`；[官方原始回归](mo-regression.md#2026-11-12-单来源关系绑定阶段回归)、[ADR 0096](adr/0096-single-relation-binding.md)、[ADR 0103](adr/0103-derived-table-sources.md) | 单表 SELECT、过滤、分组、排序、UPDATE/DELETE 与有限视图支持来源别名和列限定，授权仍检查真实对象；单个派生来源的嵌套绑定、权限和事务已有子集路径。多来源仅支持 [ADR 0099](adr/0099-bounded-table-joins.md) 的普通表子集；表达式/相关子查询和完整元数据/错误仍未对齐；P2/P3 |
| 非自增单列主键更新及单表赋值 | `primary_key_update.rs`、`primary_key_update_test.go`、`write_tests.rs`；[ADR 0111](adr/0111-primary-key-update.md)、[官方原始回归](mo-regression.md#2026-11-12-非自增单列主键更新阶段回归) | BOOL、整数、DATE、DATETIME、TIMESTAMP 主键的有限更新、批量交换、主键和二级唯一索引冲突、事务回滚、预处理和重启已有所测路径；赋值从原始行求值，影响行数包含匹配但不变的行。自增列更新、复合主键、外键、UPDATE JOIN、完整转换和错误仍缺失；P2 |
| 建库/删库/切库/SHOW、整数主键或无主键表、CRUD、过滤投影排序 LIMIT | crates/kernel/tests/local_sql.rs | DECIMAL 只有子集，日期/完整排序规则、系统目录与复杂查询仍有缺口；P2/P3 |
| 带连字符的库、表、列及视图标识符 | `hyphen_identifiers.rs`、[ADR 0083](adr/0083-hyphen-identifiers.md)、[原始回归](mo-regression.md#2026-11-12-连字符标识符阶段回归) | 反引号名称、普通及预处理查询、权限和重启已有子集；首次持久化升级至 v50。带点、空格、Unicode 等完整标识符仍缺失，重复建库错误文本与参考不同；P2 |
| TINYINT/SMALLINT 有符号与无符号子集 | `narrow_integers.rs`、`narrow_integers_test.go`；[官方原始回归](mo-regression.md#2026-11-12-窄整数阶段回归)、[ADR 0079](adr/0079-narrow-integer-types.md) | 四种整数范围、主键/自增、过滤、聚合、普通和预处理的所测路径已实现；两份 dtype 原文件分别 136/105/3/0、117/93/12/0，均失败。完整隐式转换、CAST、默认值表达式、约束及 metadata 仍缺失；格式升级至 v46，升级前需一致备份；P2 |
| INT/INTEGER UNSIGNED、MEDIUMINT 及整数声明宽度子集 | `integer_32.rs`、`integer_32_test.go`；[官方原始回归](mo-regression.md#2026-11-12-32-位整数阶段回归)、[ADR 0080](adr/0080-integer-32-types.md) | 有符号及无符号 32 位范围、主键/自增、过滤、聚合、文本/预处理及重启所测路径已实现；MEDIUMINT 按 MO 映射到 32 位值、目录保留 24。`dtype/int.test` 为 113/106/3/0，仍失败；完整转换和默认值表达式仍缺失。新类型升级至 v47，旧读取器拒读；P2 |
| 已支持表的 DESC/DESCRIBE、SHOW [FULL] COLUMNS、SHOW CREATE 和 SHOW INDEX | crates/kernel/tests/catalog_queries.rs、show_index.rs；internal/gateway/catalog_test.go、show_index_test.go；[隔离参考差分](mo-regression.md#目录字段与重复键差分) | 指定样例的普通/二进制执行字段及 show.test:236 已匹配；DESC 等服务端 prepare 错误码/状态匹配但文本不同。已支持索引可通过有限 SHOW INDEX 文本或预处理展示，官方 `dml/show/show6.sql` 5/5，权限、过滤与系统表限制见 [ADR 0092](adr/0092-show-index.md)。当前目录丢失原始标识符大小写；其他过滤/EXTENDED、指定列 DESC、SHOW CREATE 视图等未实现。SHOW CREATE 不含表级自增水位，不能代替备份/迁移；P2 |
| BIGINT 精度、INT 范围、NULL、参数文本不当 SQL 执行 | Rust SQL 测试及真实驱动测试 | 不支持完整类型转换、操作符/函数；P2 |
| BIGINT UNSIGNED 列子集 | `unsigned_bigint.rs`、`unsigned_bigint_test.go`；[ADR 0089](adr/0089-unsigned-bigint.md)、[隔离差分](../compatibility/results/2026-11-12-unsigned-bigint-probe-macos-arm64.json) | 全 u64 范围的有限赋值、默认值、比较、单列主键、分组/最值、自增、文本与预处理结果；完整转换、CAST、无符号算术、自增列更新及超过 i64 最大值的 `LAST_INSERT_ID()` 仍缺失。首次有效表/加列/相关视图升级至 v56，v55 读取器拒读；P2 |
| FLOAT 列、有限值舍入、比较、加减乘、文本/预处理与向量标量运算子集 | Rust/Go 测试、SQL 强杀恢复；[隔离 MO 差分](../compatibility/results/2026-11-10-scalar-float-macos-arm64.json) | 43 步中 37 步完全一致，余下为建库影响行数和 INT 字段 metadata；`FLOAT(n)`/`REAL`、非有限值、全部隐式转换、算术边界及完整错误契约仍缺失或未验证。有限标量除法另见 [ADR 0117](adr/0117-scalar-division.md)。参考镜像与固定源码是否同版 Unverified；P2 |
| CHAR(0..255)、省略长度默认 1、Unicode 标量计数及长度外 ASCII 空格截断 | `char_columns.rs`、`char_test.go`；[原始回归](mo-regression.md#2026-11-12-char-列子集阶段回归)、[ADR 0081](adr/0081-char-columns.md) | `dtype/char.test` 为 34/70/8/0，仍失败；数值隐式转换、字符串主键、完整 CAST、完整 LIKE、函数、排序规则和约束仍缺失。首次有效建表/加列升级至 v48；P2 |
| DECIMAL/NUMERIC 精确列值及有限比较、分组、聚合 | `decimal_columns.rs`、`decimal_test.go`；[ADR 0082](adr/0082-decimal-columns.md)、[ADR 0098](adr/0098-numeric-aggregates.md) | 声明默认 (38,0)，精度至 65，所测赋值采用 HalfUp；SUM/AVG 有有限精确路径，完整算术、CAST、主键、隐式转换和错误仍有缺口，超 38 位数值字面量或科学记数法数值字面量的列比较明确拒绝。首次有效建表/加列升级至 v49；P2 |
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
| INT/BIGINT 及窄整数自增子集、多个独立列、起始值、零/NULL/省略生成、LAST_INSERT_ID()、客户端生成键 | Rust SQL、真实驱动/强杀恢复；[自增原始回归](mo-regression.md#事务截表阶段复测)；ADR 0004 | 两个原始自增文件合计 340/607 匹配，均失败；其他未支持整数类型、更新自增列、NO_AUTO_VALUE_ON_ZERO、表起始值超过 parser u32、预分配边界下的混合批次、完整错误/metadata 未对齐；P2 |
| 有界请求/结果/扫描、并发关闭/取消 | database_test.go、bridge 单测、组件取消实验 | 无全局内存计费、Arrow 流/背压/spill，原生 I/O 不能立即取消；P1/P3 |

这些是子集与明确差异，不将整领域提升为 Verified，也不把未实现能力永久删除。
开始实现后每条 Gap 包含复现、影响面、目标阶段、修复或显式不兼容决策与回归测试。
用户要求的对齐能力不能由开发者自行标记为“无需实现”；更改最终范围需用户决定。

跟进 MO 新版本：固定新 SHA → 检查上游能力/行为变化 → 更新清单 → 在两侧运行相关回归 → 记录差异 → 更新 `upstream/matrixone.toml` 和 `CHANGELOG.md`。
构建不自动下载或执行 upstream latest；版本推进与日常构建解耦，既可持续跟进又保持可复现。

## 最终替代判定

只有在目标能力逐项验收、实际业务轨迹通过、迁移与回退演练完成、崩溃/隔离验证通过且资源预算达标后，才能声明指定版本/场景可替代 MO。
任何未验证领域都必须保留在能力报告中；阶段完成不等于所有场景通过。
