# ADR 0068：账号与角色系统目录只读投影

日期：2026-11-11。状态：单机有限投影已实施；完整系统目录未实现。

固定 MO 的 [`mo_account`、`mo_role` 表定义](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/predefined.go#L45-L68)和[内置角色名称](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L523-L533)定义外部对象，隔离实例实验验证实际租户可见性。PostgreSQL 的 [`pg_roles`](https://www.postgresql.org/docs/current/view-pg-roles.html)将身份表投影成不公开凭据的只读视图，其 [`pg_database`](https://www.postgresql.org/docs/current/catalog-pg-database.html)提供共享数据库目录。借鉴按需投影和单一身份来源，而不引入第二套目录或照搬 PostgreSQL 的角色及可见性语义；这里的外部行为以 MO 实验和原始用例为准。未新增依赖。

复用 redb 身份、角色和授权表，以同一查询快照生成行：`mo_user` 提供 `user_name`、`status`、`login_attempts`，`mo_role` 提供 `role_name`，系统租户可读取 `mo_account.account_name`；其他租户的 `mo_account` 查询以 1064/42000 拒绝，消息与参考不同。内置角色和 `sys` 账号来自已有实际身份模型，其他行来自真实持久化记录。查询沿用库/表 SELECT、角色继承、撤权和结果预算；未实现列返回错误，`SELECT *`、完整描述明确拒绝，`SHOW TABLES` 只列当前租户可用的三张或两张表。完整字段、元数据、排序与全部系统表尚未对齐。

隔离 MO 4.2.8 与 Connector/J 的 28 步身份、租户隔离、角色授撤和删除实验，差异从 18 降至 0；只比较执行状态、错误码、SQLSTATE 和首个值，不验证完整元数据。镜像与固定源码是否同版 Unverified，实验不替代未改 MO 原始 case/result。

修复已有缺陷：旧版允许授权虚拟 `mo_user`，但重启校验只接受物理表，使持久授权导致启动失败。新版识别旧有 v37 虚拟用户授权；新生效的虚拟系统库/表授权或撤权同事务升级至 v38，旧读取器拒读，避免误解释新对象。真实 v37 产生的故障数据经新版恢复，授权升级后重启保留，旧版拒读；授权、撤权提交前后注入失败和进程强杀通过。首次实现曾因 redb 同一写事务重复打开校验表失败，现复用已有句柄并重测。升级前须一致备份；无在线降级、完整迁移回退、真实断电或满盘验证。

旧物理 `mo_catalog` 优先：不会覆盖或自动合并。旧程序创建的冲突库经新版读写、再由旧程序读写的隔离实验通过；这条无版本升级的路径不证明 v38 可降级。该租户需要显式迁移后才能访问虚拟目录，迁移方案未实施。

未改原始用例的 22 份回归、失败和两条上游标记忽略分别见[回归记录](../mo-regression.md#账号与角色目录阶段复测)与[机器证据](../../experiments/results/2026-11-11-account-role-catalog-macos-arm64.json)；完整 MO 用例未运行。

## 已支持的用户、角色和授权语句的普通尾随注释

现有专用解析入口接受单条语句末尾的普通行注释和块注释，包括结束分号前后的注释。保留内部注释、尾随可执行版本注释及后接第二条语句的拒绝边界。既有鉴权、目录写入和存储格式保持原样。见[独立回放记录](../../compatibility/results/2026-12-11-json-role-compat-macos-arm64.md)。
