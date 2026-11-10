# ADR 0030：批量用户创建与删除子集

日期：2026-11-11。状态：子集已实现，完整用户生命周期未完成。

固定 MO 的 [MySQL 语法](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/mysql_sql.y)中，用户列表后的 `DEFAULT ROLE` 作用于整条 `CREATE USER`；[InitUser 和 doDropUser](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go)在单个事务内处理全部用户，先核验默认角色，再依次检查冲突。MySQL 8.0 的[原子 DDL](https://dev.mysql.com/doc/refman/8.0/en/atomic-ddl.html)也要求多用户管理操作整批提交或回滚；其 warning、账户模型及其他语义不能直接视作 MO 契约。

原始 `tenant/privilege/role.test` 第 3 行和 `role6_createuser.sql` 使用批量用户；此前立即拒绝，阻断后续角色授权。隔离 MO 4.2.8/JDBC 先后比较 22 步，包括角色缺失、用户和自定义角色同名、重复用户、`IF [NOT] EXISTS` 与批量删除的整批回滚；实验数据为合成数据。实施后 22 步状态和错误码匹配，实验不能替代原始用例；镜像与固定源码是否同版 **Unverified**，见[机器记录](../../experiments/results/2026-11-11-batch-user-macos-arm64.json)。

复用现有 SQL tokenizer、身份目录和 redb 写事务，不新引入用户管理框架。每个用户的密码只计算既有认证摘要，默认角色按语句校验一次；全部用户、ID 分配及必要的 v13 升级同事务提交。`IF NOT EXISTS` 跳过已有用户和自定义同名角色；没有新增用户时不提交格式升级。批量删除复用现有逐用户清理成员关系的同一事务；遇到缺失或重复且无 `IF EXISTS` 时回滚整批，旧身份不因同名重建复活。

针对插入第一条、删除第一条及提交前后共 6 个边界，注入错误与进程强杀，并在重启后核验全部用户及删除时的授权记录；真实断电、满盘和大目录性能未验证。本阶段无新依赖、ABI、能力位或存储格式。`IF NOT EXISTS` 的内建角色同名处理、启动管理员名称冲突、锁定/改密、系统角色特权和完整用户语法仍不兼容或未验证；批量授权多个用户、角色继承与切换及普通用户管理授权仍未实现。
