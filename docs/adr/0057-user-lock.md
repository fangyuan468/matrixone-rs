# ADR 0057：用户锁定与认证

日期：2026-11-11。状态：已实施永久锁定子集。

固定 MO 的 [ALTER USER 实现](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L3004) 在事务中更新用户状态，并由[握手](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/session.go#L1537)拒绝永久锁定用户。隔离 MO 4.2.8/JDBC 实验确认：锁定拒绝新连接但保留已有连接，租户初始管理员和系统启动用户也可锁定；改密与 LOCK 同时指定会被拒绝，改密与 UNLOCK 同时指定时只解锁、原密码仍有效。具 ALTER USER 权限的普通角色可锁定普通用户，但不能锁定管理员。参考镜像与固定源码是否同版 Unverified。

[MySQL 8.4 account locking](https://dev.mysql.com/doc/refman/8.4/en/account-locking.html) 和 [PostgreSQL 18 LOGIN 属性](https://www.postgresql.org/docs/18/role-attributes.html)均把是否允许登录与密码本身分离。采用同样边界并保持 MO 的 SQL 和组合语义，而不引入新的认证服务或密码库。不能仅修改普通用户记录：当前启动用户、账号初始管理员、普通用户的凭据分别保存在三个目录，须让三条握手路径都检查同一事务性状态。

现有 redb 主事务按租户和身份隔离记录永久锁定，旧格式未记录即未锁定；锁定/解锁、用户与租户删除同步维护，启动时验证引用及格式。首次写入锁定升级到 v31，真实 v30 程序拒读，升级前需要一致备份，不支持在线降级。认证在读取凭据的同一快照检查状态；已经开始并在该快照通过检查的握手与并发锁定的先后，以该快照为准。失败登录计数、临时锁和主动断连不属于本阶段，不能伪装为已支持。

60 步隔离 JDBC 对照的差异从 28 降至 2，剩余是系统用户目录尚未实现；只比较首值、状态和错误码，不代替官方原始用例。非空密码加 LOCK 返回 MO 错误，空密码加 LOCK 则执行锁定。`alter_user_password.sql` 从 52/18/0/0 改为 57/13/0/0，仍失败；更多原始用例和 `mo_ctl` 阻塞见[回归记录](../mo-regression.md#用户锁定阶段复测)。

三种身份的锁定与解锁均覆盖提交前后故障注入与进程强杀；用户/租户删除重建、跨租户、重启、损坏与孤儿记录拒读、真实 v30 数据升级和旧程序拒读 v31 已验证。实际断电、满盘、跨进程并发认证与锁定的精确时序未测。
