# ADR 0031：用户改密与现有连接

日期：2026-11-11。状态：子集已实现，仅覆盖初始租户管理员及普通用户密码。

固定 MO 的 [`doAlterUser`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 在同一事务中检查用户和权限后更新凭据；一次仅允许一个用户，`IF EXISTS` 跳过不存在用户，空密码及改密附带锁定被拒绝。[MySQL 8.0 ALTER USER](https://dev.mysql.com/doc/refman/8.0/en/alter-user.html) 和 [PostgreSQL ALTER ROLE](https://www.postgresql.org/docs/current/sql-alterrole.html) 都把用户凭据作为持久账户元数据，但它们的权限、锁定和密码策略不能直接代替 MO 契约。

先用隔离 MO 4.2.8、现有 JDBC 驱动及合成数据运行 `scripts/PasswordProbe.java`：管理员可改自己及普通用户，新连接仅接受新密码，既有连接继续有效；不带额外管理权限的普通用户改自己或他人均失败；其他租户不受影响。系统普通用户亦可被系统管理员改密。参考镜像与固定源码是否同版 **Unverified**；实验不代替未改 MO 原始 case/result。

复用现有 tokenizer、mysql_native_password 摘要和 redb 写事务：租户初始管理员与普通用户分别更新既有 `account_admins_v1` 和 `users_v1`，只替换摘要且不修改用户 ID、角色或其他租户；不引入新依赖或格式版本。单独校验管理员权限，完整解析后才开始写事务，失败回滚，提交后新握手读取新摘要，已有会话不因改密中断。当前仅管理员可执行；授予 `ALTER USER` 权限的普通角色、锁定、密码策略、注释、批量和预处理明确不在本子集。

系统启动用户由 Go 启动配置管理，并不属于上述持久目录；对该用户的直接改密不支持。系统租户对目录里不存在的用户名使用 `IF EXISTS` 时也明确报未支持，因为此处无法判断名称是否属于启动用户；这与 MO 的缺失用户 no-op 有差异，但避免虚报改密成功。更改握手期间的并发竞态、磁盘满和真实断电仍需分别验证；不能以本阶段推断完整身份或存储安全能力。

实现后 34 个隔离 JDBC 步骤中，除改密附带锁定的错误码不同外状态相同；既有连接、旧密码拒绝、新密码登录和另一租户均有实际执行。实际客户端、两种目录各 3 个故障点的注入与强杀后恢复通过；实验及 MO 原始 case/result 的失败和异常见[记录](../mo-regression.md#用户改密子集阶段复测)。
