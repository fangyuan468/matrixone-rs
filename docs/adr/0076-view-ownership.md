# ADR 0076：视图所有权和底表权限边界

日期：2026-11-11。状态：有限单机子集已实施；完整视图、授权和目录仍未完成。

参考固定 MO 的[视图权限检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L7040-L7086)、[转授权限及表/视图对象类型处理](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L8136-L8263)和[创建对象时的隐式权限](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L10713-L10780)，以及原始 `zz_accesscontrol/grant_view_complex.sql`。参考 [PostgreSQL GRANT](https://www.postgresql.org/docs/current/sql-grant.html) 中按权限与对象记录转授选项，以及 [MySQL GRANT](https://dev.mysql.com/doc/refman/8.4/en/grant.html) 的作用域；MO 的视图所有权与 PostgreSQL 所有者转移、MySQL 对象授权并不等价，不能直接照搬。沿用 redb 事务、现有角色图和对象授权，无新增授权框架、第三方库或 ABI。

隔离 MO 4.2.8/JDBC 实验显示，普通角色创建视图且只有底表 SELECT 时，不因此获得视图读取或转授；显式视图 OWNERSHIP 可读取并授予视图 SELECT，转授 OWNERSHIP 仍要求选项。精确的 `OWNERSHIP ON TABLE db.view` 是不同对象类型：它可转授该视图 SELECT，却不单独允许读取该视图。实验还区分了底表所在库和视图所在库：底表 OWNERSHIP 或 ALL 可支持读取引用该底表的视图，底表普通 SELECT 不够；该事实不授予视图 SELECT 转授权。21 步删除实验中，视图所有权或底表所有权均不直接授予 DROP VIEW，数据库所有权或 DROP VIEW 授权可执行。继承、副角色和撤权沿用已有角色判权；作用域扩大被拒，已经转授的独立记录不随上游撤权级联。

23 步转授边界实验区分了授出时的对象类型：持有视图 OWNERSHIP 的角色可按 VIEW 语法授出 SELECT，却不能改用 TABLE 语法；即使持有转授选项，也不能把 VIEW OWNERSHIP 转成 TABLE OWNERSHIP。精确 TABLE 别名所有权可按两种对象类型授出视图 SELECT；在具备转授选项时，也可按两种类型授出 OWNERSHIP。实现按目标语法分别检查，避免扩大权限。

本实现对视图、表别名分别保存显式记录，避免把创建者记录误解释成视图授权。底表路径仅支持目前已实现、能够确认唯一来源的单来源视图链，限定链长并检查取消；多来源/连接不得只凭一个底表授权。视图定义者或调用者的后续判权仍在同一读取快照执行。当前不支持视图 ALL、非管理员撤权、ALTER VIEW 和完整视图 SQL；跨底表的复杂查询不得据本子集推定已受支持。

首次对有效角色执行视图所有权授撤或对实际视图执行精确 TABLE 别名授撤，在同一事务升级存储格式至 v45；删除视图、数据库、角色或租户会清理相应授权，启动时校验目标、角色和标记。v44 对创建者的隐式记录和对该创建者的显式 TABLE 别名授权使用同一记录，无法区分；升级后为避免新增权限，只有这一存在歧义的旧别名需要管理员重新显式授权。其他可区分的旧别名和既有视图 SELECT 授权保留。真实 v44 数据升级、重启及旧 reader 拒读通过；升级前需一致备份，不支持在线降级，实际断电、满盘和完整迁移回退未测。

参考 MO 中首个系统普通角色获得 ID 2 的实验，关闭权限缓存后该角色对未授权视图的读取仍成功；固定源码的视图检查也将 ID 2 视为账号管理员。二者版本对应关系 Unverified，尚不能断定运行实例成因。后续探针先创建占位角色，避免将该现象当成普通角色授权规则；本实现不按数字 2 放行。补充对照比较执行状态、首值、错误码和 SQLSTATE，不比较完整结果、字段元数据或错误文案，也不替代官方原始 case。前后探针、原 case、升级及故障测试见[回归记录](../mo-regression.md#视图所有权阶段复测)和[机器证据](../../experiments/results/2026-11-11-view-ownership-macos-arm64.json)。
