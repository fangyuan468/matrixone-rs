# 实施阶段与质量门禁

已交付 P0 基线与 [P1 组件实验](../experiments/README.md)。P1 数据库纵向子集已实现并通过本地验收；P1 全部门禁及以后尚未完成。
最终目标保持 MO 对外能力对齐；阶段可按独立能力并行推进，但不能跳过事务、恢复和权限等前置门禁。
没有证据支持具体完成日期或性能倍数，本计划不预先承诺。

## RocksDB 列式引擎并行开发

[ADR 0178](adr/0178-rocksdb-column-engine.md) 定义格式、写入、读取、事务、目录与恢复的完整设计。集成分支已有热行、排序封存、投影、快照和目录的组合验证。第四轮从同一个集成基线分出三个 CJ 工作树，每棵树由一名写入者负责。

| 工作树 | 本轮交付与验收 |
|---|---|
| SQL 读写与事务 | 同一张表从 MySQL 客户端完成建表、写入、导入、点查、扫描、更新删除和重开。验证读己之写、回滚、冲突与原子可见。 |
| 持久块统计 | ZoneMap 与 Bloom 按稳定列 ID 绑定并随块发布。验证缺失或未知统计时保守读取，以及更新后点查和扫描结果一致。 |
| 构建与产品门禁 | 恢复严格 Clippy，通过真实 MySQL 客户端和 SQL 服务进程崩溃恢复检查。 |

GG 汇报提交、测试证据及契约冲突。总负责人合流后对照固定 MO 源码，核对排序封存、列访问、版本可见性及回收边界，并在主分支记录实际验收版本。后台列块合并、逻辑历史回收、资源隔离、故障结果判定和旧表迁移仍需实现或验证。

新布局通过真实 SQL、恢复和格式门禁后，再按相同容器资源、持久性、数据和并发对比本地 MO。验收覆盖 OLAP 扫描与聚合、OLTP 点查与短事务、HTAP 混合负载、批量导入、Catalog 操作及尾延迟。保留吞吐、p95/p99、读块和读列字节、后台积压及峰值资源。既有行布局的对比数据作为基线。

## 下一阶段：以本地容器替换为目标

从[MO 全能力对齐执行文档](plan/mo-capability-alignment.md)开始下一批：核对候选与原始用例、选首个可复现差异，再按下方 P0–P7 门禁验收。

以下顺序服务于完整 MO 对外能力及最终本地容器替换；不将实现范围缩减为现有应用子集。
具体缺口、原始 case、依赖和参考方案见[全功能缺口账本](full-capability-gaps.md)；某个阶段完成不代表可以切换。
每个增量都用固定版本的原始用例及真实客户端验证，保留失败项、未执行项和错误明细，不以成功语句数代表覆盖率。

1. **固定目标和业务范围。** 本机 MO 镜像为 `matrixorigin/matrixone:4.2.8`、linux/arm64，digest `sha256:eec6cee1ab0d1ddaa5c81cbc9d79ef6a59ecf13f2b5835631ef3b03ee6822fc6`，已用同镜像隔离实例与合成数据验证部分目录和错误行为。继续确认应用驱动、启动参数及所需库表、SQL 和权限类别，不复制业务数据或凭证。镜像无 OCI revision 标签，源码 `f964de9b…` 与 4.2.8 是否对应仍为 Unverified。
2. **先解除连接和租户阻塞。** 基于原始账号与多会话用例，连通持久身份、认证、租户对象隔离和所需权限；覆盖错误密码、跨身份访问、撤销、事务及重启，不能用成功占位解除阻塞。账号失败导致的未执行项单列，修复后再重新分类。

   租户密码强度变量及创建/改密校验已有[有限子集](adr/0066-password-validation.md)，失败次数和临时锁已有[单机子集](adr/0067-login-retry.md)；历史次数与重用间隔已有[租户级子集](adr/0069-password-history.md)；敏感历史目录、有效期、完整认证和余下原始密码用例仍需实施和验收。
3. **补齐 SQL、事务与客户端。** 以固定 MO 源码的实际调用链为依据，对齐建表、类型、SQL PREPARE、过滤、连接/聚合、索引、约束、并发冲突和隔离；覆盖客户端初始化、结果/NULL/metadata、错误、事务可见性和失败原子性。SQL PREPARE 和用户变量已有[会话子集](adr/0018-session-sql-prepare.md)，标量与行值 IN 列表已有[有限子集](adr/0024-in-list.md)，完整能力与权限仍缺失。现在目录未保存标识符原始大小写，需单独解决。
4. **向量与融合查询并行推进。** 按 MO 对外能力补向量类型精度/维度、函数、标量过滤和事务读写，实现 ANN/全文及组合查询。向量 abs/sqrt 不包含同名标量重载；`subvector` 和空向量的已验证子集已支持，其他转换与错误仍需对齐。验收区分精确结果和 ANN 召回，覆盖过滤、更新/删除、回滚、重启及索引恢复；已有精确扫描、持久 IVFFlat，以及单词自然语言全文索引和整数主键 IN 预过滤的有限计划。继续扩展全文语法、任意关系谓词的融合计划及 ANN 查询，按固定召回与 MO 对照。
5. **本地替换门禁。** 对目标镜像运行隔离差分和真实应用的合成/脱敏回放；交付容器启动、健康检查、数据迁移与回退方案，验证故障恢复和数据一致性。用相同语义、持久性、数据量及负载比较冷启动、空闲/峰值 RSS、CPU、延迟与吞吐；没有这些证据不声明更省资源或可替换。

阶段 3 与 4 可和阶段 2 并行，租户隔离是相关权限与索引能力的前置条件；第 5 阶段依赖所需能力、迁移/回退及同负载资源门禁全部满足。后续上游升级按固定 SHA/镜像 → 回归差分 → 更新差异与 CHANGELOG 推进，不自动追 latest。

## P0 — 设计与工程基线

交付：职责/依赖、目录与文件 owner、原生接口设计、能力矩阵、阶段门禁、ADR、参考 SHA、CHANGELOG、许可证。
代码保持两个 Rust crate；实验通过 feature/build tag 隔离，没有 SQL 服务或成功占位实现。

门禁：

- 文档内部链接有效，当前与规划文件可区分，职责不重复，依赖无循环。
- `make check` 验证 Rust 格式/Clippy/测试、Go 构建/race/vet、跨语言静态链接与版本输出。
- CI 配置 Linux/macOS 两个平台；运行结果单独报告，配置文件存在不代表远端已通过。
- `stage=architecture`、`feature_bits=0`，README 不声称可替代或有性能收益。

## P1 — 可持久化的本地纵向路径

先完成选型实验：候选 parser 的 MO 语法覆盖、Arrow 类型/生命周期、执行框架与写事务/内存预算的组合、存储组件的持久化与格式能力。
按实验结果更新 ADR，再进入内核实现；不先把所有候选依赖装进主分支。

已运行：FFI 批量/取消、早期 redb COW 与 SQLite WAL 事务/强杀恢复、USearch 向量召回/过滤/快照组合。
向量实验提前纳入本地内核选型，不等到 P4 才发现过滤和事务可见性的问题。
真实 MySQL 驱动/CLI → Rust SQL → RocksDB → 查询已接通，见 [ADR 0173](adr/0173-rocksdb-sql.md)。
提交前后 SQL/native 进程强杀、损坏头与未知格式拒绝已覆盖。
仅部分目录与重复键行为已做 MO 差分；仍缺广泛 MO 差分、mid-fsync/短写/满盘注入、native sanitizer、全局计费与完整兼容，不能将 P1 整体标记完成。
当前版本/能力为 ABI 13.0、stage=local-alpha、feature_bits=31（本地 SQL、精确 f32/f64 向量、signed 自增及 VARCHAR 子集）；TIME、JSON、BIGINT UNSIGNED、TIMESTAMP、DATETIME、DATE、DECIMAL、CHAR、FLOAT 和账号均只有子集，未增加能力位。网关已接入[账号创建与初始管理员登录子集](adr/0020-account-login-slice.md)、[有限删除路径](adr/0021-account-deletion.md)、[初始管理员显式角色](adr/0022-explicit-account-admin-role.md)、[参数化账号创建](adr/0023-account-prepared-creation.md)、[普通用户默认角色和建库权限子集](adr/0025-default-role-login.md)、[对象所有权子集](adr/0026-object-ownership.md)、[系统默认角色与有限删除](adr/0027-system-roles-lifecycle.md)、[public 和直接角色成员子集](adr/0029-public-and-role-membership.md)、[批量用户 DDL](adr/0030-batch-user-ddl.md)、[用户改密子集](adr/0031-alter-user-password.md)、[批量用户角色授撤](adr/0032-batch-role-membership.md)、[角色继承子集](adr/0033-role-inheritance.md)及[普通用户主角色切换](adr/0034-set-role.md)、[库级建表授权](adr/0035-database-create-table-grants.md)和[副角色子集](adr/0036-secondary-roles.md)；系统启动用户显式 public 登录、完整用户选项、管理员及事务角色切换、完整副角色与继承、除库表 OWNERSHIP 外的 public 授权以及账号生命周期仍是连接与替换的前置缺口。P0 零能力位只描述历史里程碑。

交付一条完整路径：MySQL 客户端 → 受限认证会话 → Rust SQL → 绑定/执行 → 事务/组件存储 → 批次结果。
范围明确为初始子集：建库建表、基本类型、主键、INSERT/SELECT/UPDATE/DELETE、过滤投影、autocommit 与显式事务。
仅支持的子集在能力矩阵列明，其他请求显式拒绝；这不是 MO 替代完成。

门禁：

- 真实客户端验证结果类型、NULL、参数、空结果、affected rows、错误码、断连和重复连接。
- 读己之写、回滚、并发写冲突、目录/数据/主键索引原子性测试；支持的隔离级别精确声明。
- 提交前后、日志写入/fsync、manifest/checkpoint 各临界点 crash，恢复无已确认提交丢失、无未提交可见。
- 短写、磁盘满、校验错误、尾部截断、数据目录重复打开、格式不支持均走定义好的失败路径。
- FFI 句柄失效、错误释放、取消、关闭与慢消费无泄漏；Go/native 两侧工具分别验证。
- 查询预算、最大在途结果、取消时延与后台开销可观测；测试失败不以提高无限预算解决。
- 开发验收使用隔离端口与临时数据目录，不占用本机已有 MO 的 `6001` 或改其业务数据。

先做最小正确单实例事务，不提前引入 Raft、集群发现和多服务部署。

## P2 — OLTP、系统语义与隔离

整数及浮点目标的显式 `CAST` 已有[有限子集](adr/0116-numeric-cast.md)；完整来源、精度、浮点文本语法、持久视图以及错误和元数据仍须对齐，原 CAST 文件尚未通过。

建表时声明的普通和唯一二级索引已有[有限基础](adr/0091-secondary-indexes.md)，事务性维护条目和唯一性；[SHOW INDEX](adr/0092-show-index.md)、[对已有行建索引](adr/0093-create-index.md)和[删除索引](adr/0094-drop-index.md)已有有限子集。ALTER INDEX、单项 INDEX 授权、优化器扫描及完整类型/约束仍是缺口。首次提交相关索引提升存储格式至 v58，不能据此认为迁移或回退已完成。

已支持的库、表、视图及索引 DDL 可在显式事务中随其他写入提交或回滚，见 [ADR 0095](adr/0095-explicit-transaction-ddl.md)；单写者、多连接并发冲突、授权 DDL、savepoint 和完整 MO 事务语义仍是缺口。

JSON 列读写、SQL NULL 区分和有限客户端路径已有[子集](adr/0090-json-columns.md)；比较、排序、JSON 函数及完整转换仍缺失，原始 JSON 文件仍失败。首次有效持久化相关 schema 提升存储格式至 v57，旧程序拒读，不代表迁移回退已完成。

DATE 列和单列主键已有[有限基础](adr/0084-date-columns.md)；整数比较及删除在官方 result 与隔离 MO 镜像之间有影响数据的差异，DATETIME 列和精度有[有限基础](adr/0085-datetime-columns.md)，TIMESTAMP 和会话时区有[有限基础](adr/0087-timestamp-session-time-zone.md)，TIME 持续时间列及协议有[有限基础](adr/0112-time-columns.md)。完整日期运算、函数、转换及夏令时语义仍待对齐。

日期和时间字段提取已有[有限子集](adr/0118-temporal-components.md)，仍需完整类型转换、持久视图、元数据与跨版本差异验证。

非自增的 BOOL、整数和日期时间单列主键已有[更新子集](adr/0111-primary-key-update.md)，包括整句唯一性校验、键交换和事务回滚；自增列更新、复合主键、外键与完整错误仍待对齐。

列字面量默认值已有[有限基础](adr/0086-literal-column-defaults.md)，包括插入、加列回填和目录展示；默认表达式、完整隐式转换和其他 ALTER 仍待对齐。持久化非空默认值会提升存储格式，不能据此认为迁移或回退已完成。

精确 DECIMAL/NUMERIC 列已有[有限基础](adr/0082-decimal-columns.md)；完整算术、CAST、隐式转换、主键和其他类型语义仍待实现，不能把类型建表成功当作原始文件通过。

标量除法和取模已有[有限整数与浮点子集](adr/0117-scalar-division.md)，包含默认 DML 除零错误；精确十进制表达式、完整数值重载、动态 SQL 模式和持久视图仍需补齐。

ALTER TABLE 的数据库级授撤、单列加列、删除和重命名已有[有限子集](adr/0070-alter-table-add-column.md)、[删列与重命名](adr/0108-alter-column-reshape.md)，旧行、索引与嵌套通配视图同事务更新；有序 DROP/ADD PRIMARY 替换、独立 DROP PRIMARY 及复合主键删成员后的剩余主键已有[有界实现](adr/0111-primary-key-update.md#2026-11-15-后续扩展独立-drop-primary)。其他多操作、外键、其他加列选项、修改列和在线大表变更仍是缺口，完整原始 DDL 及角色能力仍未对齐。

CREATE/DROP/ALTER VIEW 的[数据库权限授撤子集](adr/0062-view-privileges.md)已有持久化、继承和有限转授；[视图对象子集](adr/0064-definer-view-slice.md)支持定义者角色的动态查询及 SELECT 授撤，[调用者视图](adr/0065-invoker-views.md)检查同一角色的完整权限链。[视图 SELECT 转授](adr/0075-view-select-grant-option.md)及[显式视图 OWNERSHIP](adr/0076-view-ownership.md)支持已验证的作用域与角色路径；视图 ALL、非管理员撤权、完整 SQL 和依赖变更后的完整重绑定仍缺失，视图原 case 仍失败。

库表 OWNERSHIP 已支持向普通角色及 public 按具体对象和通配范围授撤、继承与有限转授；账户和函数对象按已验证边界拒绝，视图所有权子集见 [ADR 0076](adr/0076-view-ownership.md)。权限和角色状态由原生事务原子持久化，视图所有权使用 v45 门禁；[ADR 0056](adr/0056-ownership-grants.md)和[原始回归](mo-regression.md#ownership-授撤阶段复测)列出库表边界及仍失败的用例。

用户永久锁定已覆盖普通用户、租户管理员和系统启动用户的认证及事务状态；密码强度和临时锁有有限子集，完整系统用户目录和完整认证仍是缺口。首次写入永久锁定升级到 v31，参考、旧版拒读及原始回归见 [ADR 0057](adr/0057-user-lock.md)和[ADR 0067](adr/0067-login-retry.md)。

用户名大小写及特殊字符已有[有限实现](adr/0058-user-identifiers.md)，原始大小写用例完整通过；首次写入扩展用户名升级到 v32。未知用户错误码、未覆盖标识符和完整账号能力仍是缺口。客户端会话初始库已有[有限对齐](adr/0059-session-default-database.md)；完整会话及系统目录能力仍缺失。

会话角色名称函数有[有限子集](adr/0077-current-role.md)，普通查询和视图沿用调用会话身份。仍需实现 `current_role()` 预处理时冻结、客户端回退差异、`current_role_id()` 和副角色后主角色选择；对应原始视图用例仍失败。

补齐类型/函数、DDL、系统目录、预处理、变量、索引、约束、角色/权限和多租户。库级建表授权、普通用户副角色和 CONNECT/SHOW 授权已实现有限子集，见 [ADR 0035](adr/0035-database-create-table-grants.md)、[ADR 0036](adr/0036-secondary-roles.md) 和 [ADR 0037](adr/0037-connect-and-show-grants.md)；系统启动用户改密见 [ADR 0038](adr/0038-system-bootstrap-credentials.md)，表数据授权和有限条件撤权见 [ADR 0039](adr/0039-table-data-grants.md)、[ADR 0040](adr/0040-revoke-if-exists.md)；完整副角色、管理及其他通用授权、转授及启动用户显式 public 登录仍待完成。
根据 MO 差分确定隔离、锁、DDL 提交、savepoint、错误后的事务状态和权限撤销语义。

账号级用户增删改、角色增删改的普通角色授权及撤销已有有限实现，见 [ADR 0041](adr/0041-account-management-grants.md)、[ADR 0046](adr/0046-alter-role.md)；角色修改目前只有改名。库级 CREATE TABLE 和普通角色转授见 [ADR 0042](adr/0042-create-table-grant-option.md)、[ADR 0043](adr/0043-role-grant-option.md)；账号级 DROP DATABASE 与库级 DROP TABLE 授撤和有限转授见 [ADR 0044](adr/0044-drop-privileges.md)。权限缓存变量和单表 SELECT 缓存切片见 [ADR 0045](adr/0045-privilege-cache.md)；角色成员管理权限及其转授见 [ADR 0047](adr/0047-manage-grants.md)，账号、数据库和表级 `ALL` 的有限授撤及转授见 [ADR 0048](adr/0048-account-all.md)、[ADR 0049](adr/0049-database-all.md)、[ADR 0050](adr/0050-table-all.md)。单项表数据权限与视图 SELECT 的转授已有有限子集，见 [ADR 0074](adr/0074-individual-table-grant-option.md) 和 [ADR 0075](adr/0075-view-select-grant-option.md)；视图其他权限及内置角色转授、默认角色转授和完整缓存仍待按原始用例完成。

普通表事务截表及自增重置已有[有限切片](adr/0051-truncate-table.md)，单项截表权限授撤见 [ADR 0073](adr/0073-truncate-privilege.md)；完整 DDL 与相关原始 case 仍未完成。

账号级 CONNECT/SHOW DATABASES 与用户、角色管理权限已有[混合授撤子集](adr/0052-mixed-account-privileges.md)；用户、角色管理权限的单项和混合转授选项已有[有限实现](adr/0053-account-management-grant-option.md)。含 CONNECT/SHOW DATABASES 的混合转授及其他混合权限仍需补齐；四个原始权限文件连同预备/清理完整通过，但 [mo_ctl 单机屏障子集](adr/0060-single-node-synccommit.md)的返回值仍与 MO 时间戳不同。`mo_catalog.mo_user`、`mo_role` 和系统租户 `mo_account` 有[有限只读投影](adr/0068-account-role-catalog.md)；完整系统目录、字段元数据及冲突旧库迁移仍缺失，`mo_user.user_host` 也有真实只读投影；其余状态见[最新回归](mo-regression.md#密码历史与-host-阶段复测)。

数据库及关系目录也有[真实只读子集](adr/0071-relation-catalog.md)，数据库、表和索引使用持久数字 ID，`mo_indexes/mo_tables/mo_columns` 可按真实关系 ID JOIN，有界 statistics 复用同一目录投影；索引 COMMENT 与 USING BTREE 已沿同一 `Schema.indexes` 接入目录和 SHOW，列 COMMENT 保持独立。可见范围和逐来源授权按系统/普通租户限制。大部分系统表、完整索引选项、完整元数据和冲突旧物理库迁移仍待实现，`create_user_default_role.sql` 的完整系统表清单仍失败，不将新增目录项等同于完整对齐，见[最新目录回归](mo-regression.md#2026-11-14-索引选项共同绑定comment--using-btree)。

`mo_columns` 的[隔离实验](adr/0071-relation-catalog.md#列目录后续实验)确认 MO 包含隐藏行身份列和真实列序；当前只开放 JOIN/statistics 所需的 8 个真实字段，存储行标识尚不是 SQL 列。完整列目录仍需先建立可验证的行身份及列序语义，不能伪造或静默漏列后宣称完整实现。

带引号 ASCII 角色名已有[有限实现](adr/0072-quoted-roles.md)，使 `inner_object.sql` 的 52 条连接异常进入实际比较；原文件、完整角色标识符、系统目录及权限能力仍有差异，见[回归记录](mo-regression.md#带引号角色阶段复测)。

门禁：细粒度 MO 回归清单、并发事务历史、跨租户负向测试、视图/过程依赖授权、目录变更导致重绑定、恢复后数据与权限一致。
所有客户端实际使用的变量和协议能力必须识别，不支持时明确拒绝。
账号元数据持久化与 Go 策略保持唯一来源；禁止出现绕过租户过滤的管理捷径。

RocksDB 已接入 SQL 同步提交与 RC 语句级快照。按 MO 本地源码对齐行与范围冲突、锁等待与快照刷新，以及大批写有界暂存、统一提交变为可见和失败回收。现有单写者路径需保留可验证的冲突与恢复语义。

后续统一事务目标：同一 MO 体系内，跨数据库及跨显式授权租户的一个事务共享一致快照并整体提交或回滚；授权执行上下文与数据租户身份分离，多连接各自提交或事后补偿不满足目标。当前会话绑定不可变单租户且只有单写许可，没有该实现；单机阶段仅遵守 [ADR 0122](adr/0122-single-node-transaction-evolution.md) 的身份、快照和提交边界，稳定后再按事务历史、授权和故障矩阵专项实现。跨实例 Data Branch 不扩展为跨独立实例分布式事务。

## P3 — OLAP 与资源控制

对齐 MO 的列块元数据与裁剪、统计与子查询去关联、哈希构建侧运行时过滤、批量探测和受预算控制的溢写。Rust 已有部分 DataBatch 执行、连接与聚合溢写，以及 RocksDB 投影读取和裁剪候选。用真实 SQL 确认共享执行路径、NULL 与重复值语义、扫描量和内存边界，机制交付后再运行同配置容器对比。

普通 SELECT DISTINCT 已有[有界子集](adr/0104-select-distinct.md)，复用分组相等键，支持有限排序、聚合结果和派生来源；完整排序规则、向量/JSON 去重、持久视图和 spill 仍待实现。阶段原文件结果不能代替全量验收。

2026-11-12：已实现统一 COUNT/MIN/MAX 和有限 GROUP BY/HAVING，随后加入有界 SUM/AVG 子集，见 [ADR 0078](adr/0078-bounded-grouped-aggregation.md)和 [ADR 0098](adr/0098-numeric-aggregates.md)。普通表及非 LATERAL 派生来源的有界连接子集见 [ADR 0099](adr/0099-bounded-table-joins.md)。整数结果字段精度已按 [ADR 0080](adr/0080-integer-32-types.md) 修正；完整聚合、连接、spill 与元数据门禁均未完成。各版本官方原文件执行及未执行范围见[全量回归](mo-regression.md)，不能把旧版全量结果当作新版全量验收。

实现连接、聚合、排序、子查询、CTE、窗口、统计、规则/代价优化、计划缓存，以及列式扫描、并行和 spill。
若采用现有执行框架，扩展本项目缺失的语义与计费，不重写其已有功能。

门禁：复杂 SQL 差分、优化前后等价、低预算 spill、大值与倾斜数据、慢客户端/取消、计划缓存失效和长时压力。
优化器不能用更快但语义不同的结果通过验收；资源限制不得通过静默截断结果满足。

## P4 — 向量、全文与融合查询

已有[事务性 IVFFlat](adr/0153-transactional-ivfflat.md)的整数主键预过滤和能为单词 MATCH 提供候选的[持久全文倒排](adr/0152-parameterized-fulltext-match.md)。沿 MO 全文索引与向量优化器扩展分词、统计和关系计划组合，统一查询预算、可见性和索引恢复。
实现索引构建、增量、删除、恢复和追赶水位，统一租户、快照及内存预算。

门禁：精确结果与近似召回分开验证；覆盖提交前后、回滚、更新/删除、索引构建中写入、崩溃恢复和跨租户隔离。
向量/全文性能比较固定算法参数、召回目标及数据分布，不能用降低召回冒充提速。

## P5 — 历史与生态能力

补齐导入导出、外部 Stage、备份/增量恢复、快照、PITR、Data Branch、publication/subscription、所需 CDC、UDF/过程与其余扩展函数；分支保留与合并分别验收，并共享历史保留和权限边界。
当前同库普通表支持 [Data Branch 创建与直接父子合并](adr/data-branch-create-table.md)。保护表按表 ID 绑定。各项共享提交事实、权限与保留水位。Rocks 已接入[受限表级 PITR 和整表恢复](adr/0176-table-pitr.md)，以及[空表分段文本导入](adr/0175-rocks-load-workspace.md)。符合列块条件时，块头、列负载和行引用随同一次导入发布。待对齐兄弟与多层分支、历史与物理对象回收、复杂依赖恢复及更广的列式执行形状。

固定 MO `f964de9b…` 已有[表/库/账号/集群 snapshot](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/tree/snapshot.go) 与[同层级 clone、跨账号 `TO ACCOUNT`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/tree/clone.go)，Data Branch 也以[保护 snapshot 钉住分支时间点、防止 GC 回收所需 MVCC 历史](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/docs/design/data_branch_protect_snapshot.md)；后续应对齐并复用这些一致点和保留机制，不能将 MO 描述为只有表级分支。

单机稳定后的增强重点是易用的租户级、实例级整体可写分支，尤其跨实例分支：统一一致时间点，覆盖元数据、数据、序号及依赖闭包，保证源写与分支写隔离且源回收不损分支；同时验收源版本保留/GC、权限/凭据/外部任务安全处理、格式兼容、传输加密和恢复验证，不盲目复制生产凭据或定时任务。分支与备份、恢复、复制、合并分别定义，逐表复制不代表整体分支，不对生产数据执行分支操作。
已有[持久命名快照和恢复](adr/0172-durable-account-cluster-snapshots.md)、[本地发布订阅](adr/0169-publication-subscription.md)和部分导入路径。以 [ADR 0122](adr/0122-single-node-transaction-evolution.md) 的提交与隔离边界为基础，依次对齐历史保留和回收、一致点、分支依赖闭包、合并冲突和故障恢复。主数据与序号必须纳入同一分支或恢复点。

门禁：导入失败恢复、备份一致点、恢复后索引与目录校验、时间线/分支冲突、GC 不越保留水位、位点重放及外部代码权限/资源测试。
不能用文件复制成功证明备份可用；不能用 MVCC 版本存在证明 PITR、整体分支或分支合并正确。

## P6 — 分布式能力

单机契约稳定后，专项设计副本、分片、日志、跨片事务、路由、扩缩容及故障模型。
拓扑优先按 [ADR 0002](adr/0002-local-and-cluster-topology.md)评估存储分片与复制日志共同部署；计算可独立扩展，独立共享日志需另有场景和测量证据。
选择成熟共识/网络组件前验证许可证、资源预算、可测试性与持久化边界，不自建泛化分布式平台。

门禁：网络分区、旧 leader、节点重启、重复消息、日志损坏/回放、跨片部分失败、扩缩容和租户隔离。
必须证明 fencing 与提交承诺，不仅检查集群最终能重新启动。
副本日志提交、状态机应用、查询可服务水位及跨分片决策分别验证；共享对象存储不能替代这些契约。
本地模式继续无需这些组件，且共享内核语义，避免形成两个数据库产品。

## P7 — 业务替换与发布

交付指定 MO 基线与场景的能力报告、业务驱动/SQL 回放、数据迁移工具、演练报告、运行手册和资源基准。
只有相关能力的门禁满足后，才可对该范围声明替代；完整能力对齐仍要求矩阵全部覆盖。

迁移按以下顺序实施：

1. 固定 MO 版本、配置、应用/驱动与能力范围，建立可验证备份和回退点。
2. 在独立实例导入一致性快照，校验 schema、类型、数据多重集、约束、索引及账号权限。
3. 如需在线迁移，先证明 CDC 位点、顺序与重放；未满足前使用明确维护窗口，不能未经验证双写。
4. 只读影子回放比较结果与资源；写事务在隔离环境重放，避免对真实系统重复执行副作用。
5. 明确停写/追平/切换边界和唯一写 owner，验证切换后业务与持久性。
6. 演练回退：新库写入后如何回传或恢复必须事先验证；不能把“切回连接串”当成数据回退方案。

生产切换、真实凭证与公开仓库均不包含在本轮设计交付中，按用户后续明确授权执行。

## 工程与验证要求

| 变更类型 | 最小相关验证 |
|---|---|
| 文档/目录职责 | 内部链接、当前文件存在、owner/依赖/状态一致 |
| SQL/优化/执行 | 领域单测、真实入口、MO 差分、相关失败与边界 |
| FFI/生命周期 | 真实链接、无效输入、关闭/取消交错、泄漏与 native 内存工具 |
| 事务/存储/格式 | 并发历史、故障注入、进程 crash、格式 fixture、恢复校验 |
| 权限/租户 | 正反向路径、对象重绑定、缓存/索引/历史/管理旁路 |
| 资源/性能 | 固定环境与语义、预算压力、慢消费、长时负载及原始测量 |
| 分布式 | 明确故障模型下的一致性、fencing、恢复与扩缩容 |

测试从最窄充分范围开始；新能力加入 CI 的对应门禁，不能让 `make check` 永远只跑版本探测。
当前工具链固定，依赖入库前检查可维护性、安全公告与许可证；新增三方代码同步来源记录。
发行版本、ABI、磁盘格式和 MO 参考版本分别记录；格式升级需可检测、失败安全及回退/备份策略。
每次实现更新 `CHANGELOG.md`、能力状态与验证范围，禁止把路线图任务记成已完成。

## 性能与本地成本验收方法

先收集相同业务下的 MO 基线：版本/镜像摘要、CPU/内存限制、配置、数据、查询、并发、持久性、索引参数与硬件。
新实现使用相同语义和持久性；冷启动、恢复、空闲、预热后查询、写入、融合查询、混合压力分别测量。
报告进程 RSS/PSS（按平台可用项）、两侧分配、缓存/工作区/结果、CPU、吞吐、p50/p95/p99、写/读放大及恢复时长。
每个结论保留原始数据、重复运行与波动范围，低资源场景同时检查正确性与拒绝行为。

数值目标在基线测量后确定并进入验收配置，当前为 **TBD**。
不能从语言、空二进制大小或默认关闭后台任务推出数据库已经更省资源。
