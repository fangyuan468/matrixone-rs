# ADR 0164：MOI 身份目录与同一事务关系统计

- 日期：2026-11-20
- 状态：Confirmed（设计固定；最终实现与验证范围见 `docs/mo-regression.md` 和机器审计）

## 参考语义与目标

固定 MO revision `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `current_account_id()` 返回当前账号的 `uint32` ID。`mo_table_rows(database, table)` 和 `mo_table_size(database, table)` 接收两个 varchar 参数，返回 `int64`，NULL 参数传播 NULL，并按当前账号和事务解析关系。sys、root、普通账号初始管理员的用户 ID 分别为 0、0、2；`moadmin/public/accountadmin` 角色 ID 固定为 0/1/2。

Matrixflow 在 `matrixone_table_read.go` 中通过 `current_account_id()` JOIN `mo_columns`，用 `COALESCE(att_is_hidden,0)=0` 排除隐藏列，并批量读取 `mo_table_rows`、`mo_table_size` 和非空 `rel_createsql`。`catalog_metadata_discovery.go` 通过 `mo_account.account_id=mo_database.account_id` 读取账号和数据库身份。目录结果必须来自同一事务快照，多租户同库表名不能串用统计或 DDL。

## 决策

身份目录继续读取 `accounts.rs`、`roles.rs` 和 bootstrap 的既有持久记录。`mo_account.account_id` 使用账号 tenant ID；root 和普通账号初始管理员分别投影 0 和 2。普通用户及角色的持久分配器从 1 开始，外部目录通过同一个 `roles::catalog_id` helper 加 2 后转为 signed int，避开 MO 保留的 0/1/2；该映射确定、无损、跨重启稳定，后续授权目录必须复用，不能把内部 `PUBLIC_ROLE_ID=u64::MAX` 截断后暴露。

`mo_columns` 复用 `hidden_primary_field`：普通用户列投影 `att_is_hidden=0`，无主键表的 `__mo_fake_pk_col` 和复合主键表的 `__mo_cpkey_col` 投影为 1。隐藏列仍由当前 `Schema` 派生，不新增存储字段或主库格式。

`catalog_query::create_table_sql` 是 SHOW CREATE 与 `mo_tables.rel_createsql` 的共同 DDL 渲染入口。持久 BASE TABLE 根据当前事务中的 Schema 回读 DDL，ALTER 后立即反映新定义；VIEW 和虚拟系统关系保留既有边界。DDL 输出长度计入目录扫描预算。

主 SELECT 的 `subquery::Execution` 已持有当前 `View`。`RelationStatistics` 通过该执行对象提供关系统计，`mo_table_rows/mo_table_size` 在同一快照上完整流式扫描，不能套用 JOIN 规划的 1024 行采样上限。空表返回 `(0,0)`，临时表沿用 `View` 的现有解析，未提交写入和 ROLLBACK 由事务边界决定。行数统计物理行；字节数统计 mo-rust redb 行值字节，不声称等同 MO 对象存储估算或磁盘占用。

无新增依赖、持久字段、wire、ABI 或 spill；主库最大格式 v71、ABI 14、feature bits 31 不变。`current_role()` 不在本块重做。

## 保留边界

本块只补齐 MOI 当前读取的身份字段，未接受完整 `mo_user/mo_role/mo_account` 元数据；这些窄表的完整 `SELECT *` 拒绝边界保持不变。Publication/Subscription 及其动态目录留到第 100 块，真实 Matrixflow 进程留到第 101 块。统计函数提供精确 redb 扫描口径，不提供 MO 分布式对象存储字节语义或跨进程统计缓存。

## 验证要求

集中测试覆盖内建及普通身份 ID、重启稳定性、账号发现 JOIN、多租户同库表名、空表、NULL、缺表、未提交与回滚统计、隐藏列过滤、DDL 与 SHOW CREATE 一致以及 ALTER 回读。相邻回归覆盖身份目录、SHOW CREATE、角色登录和 PREPARE。

最终运行全目标 Clippy、release build、inventory 和静态检查；以第 94 块冻结二进制为基线，用同一冻结候选串行回放未修改的 `metadata/information_schema.sql` 与 `metadata/information_schema_statistics.sql`，逐语句比较成功行和完整错误块，保留所有独立失败。
