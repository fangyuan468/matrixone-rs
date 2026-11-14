# 0071：数据库、表与索引目录的只读投影

状态：单机有限子集；完整系统目录未实现。

本文对显式事务 DDL 的拒绝是初始实现时的历史限制，后续调整见 [ADR 0095](0095-explicit-transaction-ddl.md)。

固定 MO 的 [`pkg/catalog/types.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/types.go#L226-L255)和[`tuplesGen.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/tuplesGen.go#L379-L437)定义 `mo_database`、`mo_tables` 与实际元数据；`tenant/tenant.test` 和 `zz_accesscontrol/inner_object.sql` 是原始验收。PostgreSQL [`pg_class`](https://www.postgresql.org/docs/16/catalog-pg-class.html)使用同一关系目录记录表及视图的种类；MySQL [`INFORMATION_SCHEMA`](https://dev.mysql.com/doc/refman/8.0/en/information-schema-introduction.html)提供数据库对象元数据。借鉴基于真实目录提供关系投影的思路，复用现有 redb 事务、权限与 SQL 执行器，不新增依赖或另维护一份可漂移的目录。不同产品的可见性规则并不相同；本实现以 MO 的源码、原始用例及隔离实例为依据。

隔离 MO 4.2.8 和 Connector/J 实验确认：系统租户查询可见各租户对象，非系统租户只见自身对象和共享系统目录；表与视图 `relkind` 为 `r` / `v`。系统租户可对这两张共享目录直接授予 SELECT；非系统租户直接授予被拒，但对 `mo_catalog.*` 的通配授权可生效。镜像与固定源码是否同版 **Unverified**。42 步实验以状态、错误码、SQLSTATE、列标签及小数据集全部行比较，差异从 18 变成 2，均因 `mo_columns` 尚未实现；没有比较全部字段元数据。原始 case/result 才是主验收，见[回归记录](../mo-regression.md#库表目录阶段复测)。

`mo_database` 当前只提供 `account_id`、`datname`，`mo_tables` 只提供 `account_id`、`reldatabase`、`relname`、`relkind`。行来自同一事务快照内真实存在的库表视图和当前可访问的虚拟目录表；系统账号和普通租户使用不同范围。缺失列、`SELECT *` 和完整系统表描述显式拒绝；`SHOW TABLES` 只列出实际实现的目录，不构造 `mo_columns`、其他系统表或历史数据。当前协议元数据尚不完全等价 MO，MO 的 `account_id` 是无符号 32 位，而当前支持的整数元数据为有符号；无法表示的内部租户 ID 显式拒绝。扫描目前先枚举再过滤，受 16 MiB 扫描数据及 10 万行/租户限制，不是精确的堆内存上限，尚无谓词下推、大目录性能或分布式目录承诺。

首次对系统租户已有角色有效授撤这两张表的精确授权时，同一 redb 事务初始化先前版本必需表并升级至 v41；v40 读者不能识别新虚拟授权目标，故必须在读取前拒绝新格式。对普通租户通配授权延续原有格式规则。隔离真实 v40 数据经新版读取、授权、重启及旧版拒读；授权和撤权的写入、提交前后均经过注入错误及进程强杀。升级前须一致备份；没有在线降级、真实断电、满盘或完整迁移回退验证。无 ABI 变更。

历史物理 `mo_catalog` 保留原有优先级，不自动覆盖或合并；该租户无法通过同名虚拟库访问系统目录，显式迁移方案未实现。其他租户仍能使用其虚拟目录。上述初次实验时显式事务内 DDL 仍不支持，因此改为验证拒绝后目录不变；后续支持范围见 [ADR 0095](0095-explicit-transaction-ddl.md)。本段只保留原实验记录。

## 列目录后续实验

固定 MO 的 [`types.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/types.go#L266-L294)和 [`tuplesGen.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/tuplesGen.go#L496-L635)定义列目录及其生成路径。25 步隔离 MO 4.2.8 / 当前程序差分显示 11 处差异、无未执行：MO 的有主键表与视图包含隐藏 `__mo_rowid`，无主键表还包含 `__mo_fake_pk_col`；加列后列序改变，系统表真实序号也不是当前部分投影中的序号。系统租户可直接授撤此表的 SELECT，普通租户只能经系统库通配授权。实验比较状态、错误码、SQLSTATE、列标签和小结果集全部行，不比较完整字段元数据或错误文案；镜像与固定源码是否同版 **Unverified**。[机器记录](../../experiments/results/2026-11-11-column-catalog-probe-macos-arm64.json)保留语句与逐步结果，未修改的 MO 原始 case/result 仍是主验收。

当前 `Schema` 的无主键行标识仅用于存储，不能作为 SQL 列投影；其他关系也没有经验证的 MO 隐藏列契约。由此不能将实际不存在的列登记为已实现，也不能只返回可见列而静默遗漏隐藏列，暂不注册 `mo_columns`。后续须实现并验证真实行身份的对外语义、准确的关系列及序号，并覆盖授权、租户隔离、DDL、重启与失败路径；不要求内部机械复制 MO 存储结构。该实验没有改变数据库实现，也没有改变原始回归结果。

## 2026-11-14 后续扩展：mo_indexes 单来源索引目录

固定 MO [`pkg/frontend/predefined.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/predefined.go) 定义 15 列 `mo_indexes`；[`pkg/sql/compile/util.go::genInsertMOIndexesSql`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/compile/util.go#L212) 按 `IndexDef.Parts` 和主键组成列生成目录行。[`pkg/sql/plan/build_ddl.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_ddl.go#L2408) 在普通二级索引未包含主键或 alias 时追加隐藏主键，[`pkg/catalog/secondary_index_utils.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/catalog/secondary_index_utils.go#L515) 定义 `__mo_alias_` 转换。

Rust 的 `Schema.primary/indexes` 已是主键和二级索引定义 owner。`engine/relation_catalog.rs` 在同一 redb 事务 View 内将这些定义实时投影为 `mo_catalog.mo_indexes`，复用活动租户、鉴权、扫描预算和取消；目录没有独立持久副本，DDL 读己之写、回滚和重启自然沿用同一来源。`storage.rs` 只暴露 `name,type,algo,algo_table_type,algo_params,is_visible,hidden,comment,column_name,ordinal_position,options,index_table_name` 12 个可真实表示字段。普通索引追加 `__mo_alias_<pk>`、`__mo_alias___mo_cpkey_col` 或 `__mo_alias___mo_fake_pk_col`，唯一索引不追加。

当前没有 MO 的持久关系/索引数字 ID，`id/table_id/database_id` 不加入 schema，相关查询保持缺列诊断；系统表 JOIN、通配 `SELECT *` 和目录写入继续拒绝。Rust 的索引条目没有可查询的 MO 隐藏二级索引表，`index_table_name` 返回 NULL，不伪造物理表名。由此接受的是单来源目录子范围，完整 `mo_indexes` 及依赖这些字段的系统目录查询未验收。

普通目录 SELECT 不升级格式。首次持久化 `mo_indexes` 表级授权时，授权事务先复用 `indexes::initialize` 初始化 v58 二级索引元数据，再升至 v66；既有 table privilege reader 校验只从 v66 接受该目标。开发期曾因漏初始化而在授权后重启失败，最终守护已覆盖修正后的授权、撤权和重启。v65 主键行键及最低格式不变，无新依赖或 ABI 变化。[逐文件结果、失败分类与验证边界](../mo-regression.md#2026-11-14-mo_indexes-单来源只读虚拟目录)。
