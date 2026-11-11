# ADR 0056：对象所有权授予与撤销

日期：2026-11-11。状态：已实施库表子集。

固定 MO [`authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5364) 的对象类型/级别校验、[`doGrantPrivilege`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5483) 和 [`doRevokePrivilege`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5012) 表明 ownership 按角色、类型和对象 ID 授撤，创建者的隐式权限也是可撤销的记录；不是唯一的用户 owner 字段。`database *`/`*.*`、`table *`/`db.*` 与 `table t`/`db.t` 使用的级别影响撤销。账号不支持 ownership，缺失目标角色在对象类型前报错。

[PostgreSQL 18 特权](https://www.postgresql.org/docs/18/ddl-priv.html) 的 owner 是对象固有身份，通过 `ALTER` 转移；[Snowflake GRANT OWNERSHIP](https://docs.snowflake.com/en/sql-reference/sql/grant-ownership) 转移单一对象的控制权。这些方法不能直接表示 MO 可并存的角色级 ownership，因此不照搬它们的转移模型。沿用现有 redb 原子事务、角色继承和目录验证，不引入另一个权限引擎。

先用 `scripts/system_role_probe.py --probe ownership-grant` 对隔离 MO 4.2.8 与 mors 的真实 JDBC 连接执行 113 步：MO 的库 ownership 授权允许在库里建表、删除现有表和授予 `CREATE TABLE`，不自动授予现有表数据访问权；表 ownership 允许表数据访问及授予 `SELECT`。两种 ownership 自身必须带 `WITH GRANT OPTION` 才能继续授予；撤销不同级别不移除原有授权。`public` 可获得库 ownership，管理员角色受保护。创建者的隐式表 ownership 可以撤销，撤销后对应角色不能再访问。参考镜像与固定源码是否同版 Unverified；视图创建在 mors 尚未实现，视图所有权无法仅凭语法宣称对齐。

沿用 redb 的角色所有权表，在同一写事务内校验发起者和所有目标后授撤；具体库表和通配范围按类型分别持久化。保留授权时的范围形式，避免不同范围的撤权误删；删除库、角色、租户时清理相应记录。`public` 按会话是否启用副角色参与检查，继承和有限转授复用现有角色路径。库 ownership 不等于 CONNECT，不能仅凭它切库。账户和函数对象按参考拒绝；视图创建与视图 ownership 仍明确拒绝，未声称支持。首次有效授撤升级存储到 v30；v29 程序拒绝读取，升级前须保留一致备份，不支持在线降级。无新增依赖或 ABI。

相同 113 步 JDBC 实验，旧程序有 63 处状态/错误差异，新程序 4 处，均来自视图创建、授权、查询或撤权；两边均无未执行。该实验是补充而非官方原 case 的替代，且不比较完整结果集。[原始回归](../mo-regression.md#ownership-授撤阶段复测)中 role.test 为 134/44、role3.sql 为 95/105，均仍失败，其他权限文件及 mo_ctl 预备/清理阻塞单列。批量授撤故障注入和提交前后进程强杀、跨租户 public、删库重建、损坏标记拒读、真实 v29 数据升级及旧程序拒读 v30 均已验证；实际断电、满盘和在线降级未测。实现中首次强杀测试暴露启动时元数据表重复打开，修复后复测通过。
