# ADR 0038：系统启动用户的持久凭据

日期：2026-11-11。状态：有限子集已实施。

固定 MO 的 [`doAlterUser`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L3003) 在事务内查询 `mo_user`、检查权限并更新凭据。[MySQL ALTER USER](https://dev.mysql.com/doc/refman/8.0/en/alter-user.html) 与 [PostgreSQL ALTER ROLE](https://www.postgresql.org/docs/current/sql-alterrole.html) 也持久保存账号凭据；它们的认证插件和授权语义不能替代 MO 契约。独立 MO 4.2.8/JDBC 合成实验确认启动用户改密后原连接可用、新连接只接受新密码，且 `sys:root` 和 `sys:root:moadmin` 可登录；镜像和固定源码是否同版 Unverified。明确选择复用现有 redb 单事务与 mysql_native_password verifier，不引入平行凭据文件或新的认证库；SHA-1 验证器及当前无 TLS 的网关不是完整生产认证方案。

网关首次启动时在已有数据目录原子登记其配置的启动用户名和摘要，后续读取持久摘要，每次握手重新读取；`ALTER USER` 修改同一事务记录。启动参数仅提供首次初始密码；已有记录时不能通过更改环境变量覆盖 SQL 修改，配置的用户名必须和记录一致。系统普通用户及角色不得占用启动用户名；旧目录已有同名身份时拒绝升级，不能猜测合并。只能作为 `sys:用户名`、`sys:用户名:moadmin` 或原有无前缀用户名使用管理员身份，不将 `public` 等其他角色映射为管理员；这些角色登录仍未实现。现有连接不因改密断开。已开始握手与并发改密的精确线性化边界另行验证。

首次启动将格式升级到 v17；旧格式读取器必须拒绝，升级前应保存一致备份。因 ABI 3 网关会继续使用启动配置验证摘要而绕过持久改密，新接口提升主版本至 4 并要求双方主版本一致。已用实际 3.4 和 4.0 组件双向交叉链接验证拒绝；初始化与改密的提交边界已执行故障注入、进程强杀和重启，实际 v16 读取器拒绝 v17。不能将这些等同于已验证真实断电、满盘或在线回退。
