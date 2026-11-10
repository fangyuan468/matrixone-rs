# ADR 0037：CONNECT 与目录展示权限子集

日期：2026-11-11。状态：有限授权路径已实现。

固定 MO 的[语句权限映射](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6125)将 `SHOW DATABASES` 映射为账号级权限，将 `USE` 映射为账号级 `CONNECT`，将 `SHOW TABLES` 映射为库级权限或库所有权；[建用户时](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L9854)分配 public 成员，[撤权](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5084)禁止撤销 public 的 CONNECT。[MySQL 的 SHOW DATABASES 权限](https://dev.mysql.com/doc/refman/8.0/en/privileges-provided.html#priv_show-databases)同样是独立权限，但其数据库可见性规则不同；[PostgreSQL 的 CONNECT](https://www.postgresql.org/docs/current/ddl-priv.html)则针对数据库连接，不能直接替代 MO 的 `USE` 行为。复用现有 redb 授权目录及继承图，不引入第二个权限框架。

隔离 MO 4.2.8/JDBC 实验确认：有无 CONNECT 不决定已建立的连接能否登录，但影响 `USE`；账号级 SHOW DATABASES、库级 SHOW TABLES 分别授撤并通过继承生效。public 主角色可 `USE`，全部副角色启用时也包含 public；副角色关闭后不再借用。命名库和通配库授权可分别撤销。实验逐步执行且只比较查询首行，不覆盖完整结果集或元数据；镜像与固定源码是否同版 **Unverified**。[原始 case/result](../mo-regression.md#连接与目录展示授权阶段复测)是主验收。

当前支持管理员对多个普通角色原子授撤 `CONNECT`、`SHOW DATABASES`（`ON ACCOUNT *`）和 `SHOW TABLES`（`ON DATABASE db|*|*.*`）；授权在执行快照按当前角色、继承和已启用直接副角色判断。public 的内建 CONNECT 可用于当前或启用的副角色；对 public 另授其他权限、转授、多权限列表及管理类权限仍不支持。`SHOW TABLES` 的列名为 `Tables_in_<db>`。库删除清除具体库授权，角色与租户删除清理其授权；角色 ID 不复用。

首次新增这三类授撤会将 redb 格式提升至 v16。复用 v15 权限表：保留原 CREATE TABLE 标记，新增按权限区分的标记和不会与合法库名冲突的账号作用域；通配授撤按单项权限保留第一次授权写法。升级和整批写入在同一事务，启动时验证作用域、位、目标库与角色关联；实际 v15 二进制已验证拒绝打开 v16。升级前应保留完整一致备份；本阶段未提供降级。错误注入和进程强杀已覆盖批量 CONNECT 授撤的写入及提交边界，真实断电、满盘和大规模压力尚未验证。

MO 镜像在用户无 CONNECT 时接受携带初始数据库的握手，而当前服务复用 `USE` 检查并拒绝，该连接差异保留未解决；`mo_catalog` 及完整 SHOW 输出、admin/事务内的权限变更与全部错误语义亦未对齐。不得将本子集当成完整权限实现或替换验收。
