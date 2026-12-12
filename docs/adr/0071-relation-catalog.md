# 0071：数据库、表与索引目录的只读投影

状态：单机有限子集；完整系统目录未实现。

本文对显式事务 DDL 的拒绝是初始实现时的历史限制，后续调整见 [ADR 0095](0095-explicit-transaction-ddl.md)。

固定 MO 的 [`pkg/catalog/types.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/types.go#L226-L255)和[`tuplesGen.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/tuplesGen.go#L379-L437)定义 `mo_database`、`mo_tables` 与实际元数据；`tenant/tenant.test` 和 `zz_accesscontrol/inner_object.sql` 是原始验收。PostgreSQL [`pg_class`](https://www.postgresql.org/docs/16/catalog-pg-class.html)使用同一关系目录记录表及视图的种类；MySQL [`INFORMATION_SCHEMA`](https://dev.mysql.com/doc/refman/8.0/en/information-schema-introduction.html)提供数据库对象元数据。借鉴基于真实目录提供关系投影的思路，复用现有 redb 事务、权限与 SQL 执行器，不新增依赖或另维护一份可漂移的目录。不同产品的可见性规则并不相同；本实现以 MO 的源码、原始用例及隔离实例为依据。

隔离 MO 4.2.8 和 Connector/J 实验确认：系统租户查询可见各租户对象，非系统租户只见自身对象和共享系统目录；表与视图 `relkind` 为 `r` / `v`。系统租户可对这两张共享目录直接授予 SELECT；非系统租户直接授予被拒，但对 `mo_catalog.*` 的通配授权可生效。镜像与固定源码是否同版 **Unverified**。42 步实验以状态、错误码、SQLSTATE、列标签及小数据集全部行比较，差异从 18 变成 2，均因 `mo_columns` 尚未实现；没有比较全部字段元数据。原始 case/result 才是主验收，见[回归记录](../mo-regression.md#库表目录阶段复测)。

该阶段 `mo_database` 只提供 `account_id`、`datname`，`mo_tables` 只提供 `account_id`、`reldatabase`、`relname`、`relkind`。行来自同一事务快照内真实存在的库表视图和当前可访问的虚拟目录表；系统账号和普通租户使用不同范围。缺失列、`SELECT *` 和完整系统表描述显式拒绝；`SHOW TABLES` 只列出当时实际实现的目录，不构造 `mo_columns`、其他系统表或历史数据。当前协议元数据尚不完全等价 MO，MO 的 `account_id` 是无符号 32 位，而当前支持的整数元数据为有符号；无法表示的内部租户 ID 显式拒绝。扫描目前先枚举再过滤，受 16 MiB 扫描数据及 10 万行/租户限制，不是精确的堆内存上限，尚无谓词下推、大目录性能或分布式目录承诺。

首次对系统租户已有角色有效授撤这两张表的精确授权时，同一 redb 事务初始化先前版本必需表并升级至 v41；v40 读者不能识别新虚拟授权目标，故必须在读取前拒绝新格式。对普通租户通配授权延续原有格式规则。隔离真实 v40 数据经新版读取、授权、重启及旧版拒读；授权和撤权的写入、提交前后均经过注入错误及进程强杀。升级前须一致备份；没有在线降级、真实断电、满盘或完整迁移回退验证。无 ABI 变更。

历史物理 `mo_catalog` 保留原有优先级，不自动覆盖或合并；该租户无法通过同名虚拟库访问系统目录，显式迁移方案未实现。其他租户仍能使用其虚拟目录。上述初次实验时显式事务内 DDL 仍不支持，因此改为验证拒绝后目录不变；后续支持范围见 [ADR 0095](0095-explicit-transaction-ddl.md)。本段只保留原实验记录。

## 列目录后续实验

固定 MO 的 [`types.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/types.go#L266-L294)和 [`tuplesGen.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/tuplesGen.go#L496-L635)定义列目录及其生成路径。25 步隔离 MO 4.2.8 / 当前程序差分显示 11 处差异、无未执行：MO 的有主键表与视图包含隐藏 `__mo_rowid`，无主键表还包含 `__mo_fake_pk_col`；加列后列序改变，系统表真实序号也不是当前部分投影中的序号。系统租户可直接授撤此表的 SELECT，普通租户只能经系统库通配授权。实验比较状态、错误码、SQLSTATE、列标签和小结果集全部行，不比较完整字段元数据或错误文案；镜像与固定源码是否同版 **Unverified**。[机器记录](../../experiments/results/2026-11-11-column-catalog-probe-macos-arm64.json)保留语句与逐步结果，未修改的 MO 原始 case/result 仍是主验收。

当时 `Schema` 的无主键行标识仅用于存储，不能作为 SQL 列投影；其他关系也没有经验证的 MO 隐藏列契约。因此该阶段没有注册 `mo_columns`，避免把实际不存在的列登记为已实现。后续只读扩展仅开放有真实来源的 JOIN 字段，隐藏行身份与完整列目录仍未实现，见本文末节。该实验本身没有改变数据库实现，也没有改变原始回归结果。

## 2026-11-14 后续扩展：mo_indexes 单来源索引目录

固定 MO [`pkg/frontend/predefined.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/predefined.go) 定义 15 列 `mo_indexes`；[`pkg/sql/compile/util.go::genInsertMOIndexesSql`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/compile/util.go#L212) 按 `IndexDef.Parts` 和主键组成列生成目录行。[`pkg/sql/plan/build_ddl.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_ddl.go#L2408) 在普通二级索引未包含主键或 alias 时追加隐藏主键，[`pkg/catalog/secondary_index_utils.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/secondary_index_utils.go#L515) 定义 `__mo_alias_` 转换。

Rust 的 `Schema.primary/indexes` 已是主键和二级索引定义 owner。`engine/relation_catalog.rs` 在同一 redb 事务 View 内将这些定义实时投影为 `mo_catalog.mo_indexes`，复用活动租户、鉴权、扫描预算和取消；目录没有独立持久副本，DDL 读己之写、回滚和重启自然沿用同一来源。`storage.rs` 只暴露 `name,type,algo,algo_table_type,algo_params,is_visible,hidden,comment,column_name,ordinal_position,options,index_table_name` 12 个可真实表示字段。普通索引追加 `__mo_alias_<pk>`、`__mo_alias___mo_cpkey_col` 或 `__mo_alias___mo_fake_pk_col`，唯一索引不追加。

该子块交付时没有 MO 的持久关系/索引数字 ID，`id/table_id/database_id` 不加入 schema，系统表 JOIN 继续拒绝；后续扩展见下节。通配 `SELECT *` 和目录写入仍拒绝。Rust 的索引条目没有可查询的 MO 隐藏二级索引表，`index_table_name` 返回 NULL，不伪造物理表名。该阶段接受的是单来源目录子范围，完整 `mo_indexes` 未验收。

普通目录 SELECT 不升级格式。首次持久化 `mo_indexes` 表级授权时，授权事务先复用 `indexes::initialize` 初始化 v58 二级索引元数据，再升至 v66；既有 table privilege reader 校验只从 v66 接受该目标。开发期曾因漏初始化而在授权后重启失败，最终守护已覆盖修正后的授权、撤权和重启。v65 主键行键及最低格式不变，无新依赖或 ABI 变化。[逐文件结果、失败分类与验证边界](../mo-regression.md#2026-11-14-mo_indexes-单来源只读虚拟目录)。

## 2026-11-14 后续扩展：持久数字对象 ID、系统表 JOIN 与 statistics

固定 MO [`pkg/catalog/types.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/types.go) 将 `TableId` 等对象标识定义为 `uint64`，保留 `mo_database=1`、`mo_tables=2`、`mo_columns=3` 并令 `MO_RESERVED_MAX=100`；[`tuplesGen.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/tuplesGen.go) 用这些 ID 生成系统表行。[`pkg/frontend/predefined.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/predefined.go) 定义目录字段，[`pkg/sql/compile/util.go::genInsertMOIndexesSql`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/compile/util.go#L212) 通过 `AllocateIDByKey` 分配索引 ID，[`pkg/sql/compile/ddl.go::Scope.doCreateIndex`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/compile/ddl.go#L2191) 使用真实数据库和表 ID 填充索引元数据。Rust 沿用这些对外语义，不复制 MO 的存储或分配器实现。

新增 `object_ids.rs` 作为单机事务内的 ID owner。数据库与关系共用 `last_relation_id`，主键和二级索引共用 `last_index_id`，首个新分配 ID 为 101；数据库身份保存在 `database_ids_v1`，关系、主键及二级索引身份作为可缺省字段直接保存在现有 `Schema/Index` JSON。`Engine::open` 在同一个 redb 写事务中校验已有 ID、数据库归属、重复值和高水位，再补齐旧目录；CREATE/DROP DATABASE、CREATE TABLE/INDEX/VIEW、ALTER ADD PRIMARY/DROP COLUMN、账户及临时数据库生命周期均接入同一事务。删表重建取得新关系 ID，回滚不持久化分配。没有第二份目录行副本，不改变行键、主键编码、v65/v66 reader gate 或最大格式 v66，也不宣称已完成全部旧 reader、真实断电和在线迁移验证。

`engine/relation_catalog.rs` 继续从同一事务 View 的 `Schema` 实时投影：`mo_database` 增加 `dat_id`，`mo_tables` 提供有界 6 字段，`mo_indexes` 补齐固定 15 列中的三个数字 ID，`mo_columns` 只开放 JOIN 和 statistics 所需的 8 个真实字段。单表与多来源 JOIN 共用 `virtual_system_rows`；JOIN 仍逐来源鉴权，并通过执行器注入保持 `engine` 与 `join` 模块无环。持久视图 JOIN 和单表完整 `SELECT *` 继续拒绝。系统租户可按既有范围读取 mo_catalog，普通租户只看自身及共享目录；没有真实持久 ID 的虚拟系统关系 `rel_id=NULL`。

固定 MO [`pkg/util/sysview/predefined.go::InformationSchemaStatisticsDDL`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/util/sysview/predefined.go#L380) 通过 `mo_indexes/mo_tables/mo_columns` 三表 JOIN 定义 18 列 statistics。Rust 复用 `visit_index_columns` 直接生成同一有界投影，过滤没有真实 `mo_columns` 列可连接的隐藏 alias，保留 PRIMARY/UNIQUE 的 `NON_UNIQUE=0`、组成列顺序、`CARDINALITY=0`、真实 `attnotnull` 对应的 NULLABLE、空算法/注释及可见性。statistics 是虚拟公共 SELECT，仅覆盖调用方 account，sys 也只看 account 0；已有物理 `information_schema.statistics` 同名表保持优先级和原授权。`CARDINALITY=0` 是固定目录投影值，不代表统计估算实现。

最终同一 `e5bf08f4…` 候选完成 36 项 Rust 守护及六份未改官方原文件验收。持久 ID、三表 JOIN 和有界 statistics 子范围接受；六文件合范围、完整 mo_catalog/mo_columns/mo_indexes/information_schema 未接受。COMMENT、USING BTREE、FULLTEXT、多操作 ALTER、会话变量/PREPARE 和重复索引诊断仍缺失，级联失败不算独立收益。[逐文件结果与验证限制](../mo-regression.md#2026-11-14-持久数字关系-id--mo_catalog-系统表-join)；[机器审计](../../compatibility/results/2026-11-14-object-ids-final-audit-macos-arm64.json)。

## 2026-11-14 后续扩展：索引 COMMENT 与 USING BTREE 同源绑定

固定 MO [`pkg/sql/parsers/tree/create.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/tree/create.go) 的 `Index`、`IndexOption.Comment` 和 `KeyType/USING` 保存索引选项；[`pkg/sql/plan/build_ddl.go::buildRegularSecondaryIndexDef`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_ddl.go#L2363) 将其绑定到 `IndexDef.Comment/IndexAlgo`。[`pkg/sql/compile/util.go::genInsertMOIndexesSql`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/compile/util.go#L213) 写入 `mo_indexes` 第 11 列注释，[`pkg/sql/plan/build_show_util.go::ConstructCreateTableSQL`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_show_util.go) 输出 USING 和 COMMENT。

Rust 继续以 `Schema.indexes` 为唯一索引定义来源。`sql.rs` 的词法 sidecar 只补足 sqlparser 0.53 未保存的明确选项位置，`schema.rs` 统一绑定 CREATE INDEX、表内 INDEX/UNIQUE 和单操作 ALTER ADD；`Index` JSON 新增可缺省 `algorithm/comment`，旧目录读取为空字符串，最大格式保持 v66。`relation_catalog.rs` 的 `visit_index_columns` 同时提供 mo_indexes 和有界 statistics，`catalog_query.rs` 提供 SHOW CREATE/SHOW INDEX；索引 COMMENT 与 `Field.comment` 的列 COMMENT 分离。BTREE 统一为小写 `btree`，未声明算法为空，注释限制为 2048 个 Unicode 字符并支持 SHOW CREATE 转义重放。

最终同一 `3785ef0b…` 候选完成 41 项 Rust 守护及六份未改官方原文件回放；`secondary_index_create.sql` 与 `primary_key_transfer.sql` 整文件严格完整通过，其余失败保留。接受的是 COMMENT/USING BTREE 及其目录、statistics、SHOW 投影子范围，完整索引选项和系统目录未接受。FULLTEXT、其他算法、PRIMARY KEY COMMENT、INVISIBLE、多操作 ALTER、会话变量/PREPARE 及既有 JOIN/CTAS/预算缺口不变。[逐文件结果与验证限制](../mo-regression.md#2026-11-14-索引选项共同绑定comment--using-btree)；[机器审计](../../compatibility/results/2026-11-14-index-options-final-audit-macos-arm64.json)。

## 2026-11-14 后续扩展：主键替换的目录投影

有序 DROP/ADD PRIMARY 和 DROP COLUMN 删除复合主键成员继续只改 `Schema.primary`；`visit_index_columns` 因同一来源自动把普通二级索引的隐藏 alias 在 `__mo_alias_<pk>`、`__mo_alias___mo_cpkey_col` 与伪主键形式间切换，无需目录迁移或第二份状态。最终 `96ed07b1…` 候选的 `secondary_index_alter.sql` 以 58/0 零忽略通过，直接覆盖替换及后续删列的 mo_indexes 行；完整系统目录和完整 ALTER 仍未验收。[逐行证据与审计](../mo-regression.md#2026-11-14-dropadd-primary-原子主键替换)。

## 2026-12-11 后续扩展：TABLE_CONSTRAINTS

固定 MO [`pkg/util/sysview/predefined.go:525–533`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/util/sysview/predefined.go#L525-L533) 按关系 ID 连接 `mo_indexes` 和 `mo_tables`。虚拟 `information_schema.table_constraints` 在当前事务视图复用索引列枚举：复合索引按列出行，普通索引包含目录中的主键别名，外键记录仍来自原有外键目录。该公共只读视图只扫描调用账号的关系，包括账号 0；保留底层目录和基表各自的授权。沿用扫描预算和取消检查，无持久格式或 ABI 变化。系统对象的覆盖度取决于底层目录；协议字段元数据及全系统目录纳入后续兼容验证。

## 2026-11-15 后续扩展：SCHEMATA、TABLES 与 VIEWS

固定 MO [`pkg/util/sysview/predefined.go:240-247,281-305,366-376`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/util/sysview/predefined.go#L240) 分别定义 6、21、10 列视图，按 `current_account_id()` 隔离；TABLES 按 `relkind` 投影表类型、固定存储字段、下一自增值和创建时间，VIEWS 用 creator 用户 ID LEFT JOIN `mo_user` 得到 definer。Rust 继续从同一事务 View 中的真实数据库、`Schema`、视图定义和用户目录生成行，复用既有 16 MiB/100000 行扫描预算及取消，不维护第二份目录。

新持久表、CTAS 和视图在 `Schema.created_time` 保存规范 UTC TIMESTAMP 文本，新视图定义另存用户原始 CREATE VIEW 文本、creator 用户 ID 及系统/账号管理员 definer。上述字段均可缺省，旧对象投影 NULL；新字段和对应 reader gate 为 v67。创建路径在同一事务补齐旧格式前置表、索引元数据和视图定义后升级，版本不回退；打开时校验创建时间的规范格式。普通 creator 按用户 ID 回查，删除用户后 definer 为 NULL。原始定义继续与执行用规范化 SQL 分开保存，避免格式化 AST 改变对外文本。

`AUTO_INCREMENT` 只读独立 sequences 存储中的下一可分配值，不推进计数；无用户 auto 列或视图返回 NULL。该计数器沿用自主提交机制，不伪装成主 redb 事务内的快照列。三张信息模式视图及 SHOW TABLES 仅列出已实现的系统关系，其他 information_schema/mo_catalog 对象、完整系统目录、完整 wire 元数据和大目录下推仍未验收。逐文件结果与验证边界见[回归记录](../mo-regression.md#2026-11-15-information_schema-三张关系目录完整投影)和[机器审计](../../compatibility/results/2026-11-15-information-relations-final-audit-macos-arm64.json)。

## 2026-12-12 用户库的创建语句

固定 MO 的 frontend 将 HandleSqlForRecord 的语句文本交给 CreateDatabase，plan 和 compile 将该文本写入目录。普通建库保留内部业务注释和标识符拼写，移除来源注释及语句分隔符。SQL PREPARE 和二进制预处理的真实入口均写入空字符串。

Rust 把可选建库文本按持久数据库 ID 存放在同一 RocksDB 事务中。第一次写入同时升级数据库 ID 表的类型标记，旧读取器在打开该表时拒绝访问。现有库没有原始语句，保留 NULL。DROP 和账号删除清除对应记录，逻辑快照携带可选原文，恢复时跟随新分配的身份。行存和列存沿用各自的数据布局版本。回退使用升级前的副本。
