# ADR 0029：public 用户和直接角色成员子集

日期：2026-11-11。状态：子集已实现并验证；不覆盖角色继承、通用权限或完整用户管理。

固定 MO [authenticate.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 的 `InitUser` 为无指定角色的用户设置 `public`，为显式默认角色用户同时授予 `public`；`doGrantRole`/`doRevokeRole` 修改用户与角色关系。原始 [`create_user_default_role.sql`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/tenant/privilege/create_user_default_role.sql) 末尾因缺省用户与后续角色授权失败而无法连接。参考 [PostgreSQL 角色成员](https://www.postgresql.org/docs/18/role-membership.html)区分登录身份与可选择角色，不直接套用其继承默认值。

隔离 MO 4.2.8/JDBC 实验确认，缺省及显式角色用户均可选择 `public`；可选自定义角色必须先授予；撤销后当前连接的建库失败，再授权后该连接可继续；角色同名重建不会继承旧授权。镜像与固定源码是否同版 **Unverified**，实验与未执行路径见[记录](../../experiments/results/2026-11-11-role-membership-macos-arm64.json)。

复用现有 [redb 4.5.0 事务表](https://github.com/cberner/redb/blob/v4.5.0/src/table.rs)和每次命令校验身份路径。新用户缺省 `public`；所有普通用户可选择 `public`，其当前没有可配置权限，因此不能借它进入管理员路径。内部使用保留的最大角色 ID 表示该不可删除的内建角色，普通 ID 分配不再使用该值；这不是 SQL 或客户端可提交的身份。

直接用户授权记录使用租户、稳定用户 ID 和稳定角色 ID。旧数据原有默认角色隐含已授予，额外记录表示其他角色授予或默认角色撤销，避免升级时重写所有旧用户；读写权限检查在实际读写事务中核对用户、角色与授权。删除用户、角色及账号时同事务清理授权，角色或用户同名重建不继承授权。首次需要新用户缺省 `public` 或写入成员授权时提升到 v13，旧读取器拒绝；已存在用户显式选择 `public` 不需要持久写入。无新依赖或能力位。

本阶段仅管理员对单个用户直接 `GRANT/REVOKE role`（可以同时指定多个角色），不支持角色继承、`SET ROLE`、授权选项、对 `public` 的通用对象授权、批量用户 DDL、已删除角色后的全部 MO 登录错误或系统启动管理员选择低权限角色。针对用户、角色和账号删除的基本范围清理已测，大目录延迟未测。

隔离参考实验共 41 步：默认角色撤销后，MO 省略角色名登录成功并保留角色名，但建库被拒绝；当前内核虽允许创建身份，JDBC 初始化语句会因成员已撤销而失败。该登录有 1 处实际差异，依赖它的 2 步未执行；其余已执行步骤匹配所测结果，不能据此声称完整角色语义对齐。

持久化覆盖创建 public 用户、授权/撤权以及用户/角色删除的故障注入与强杀，实测旧 v12 可执行文件拒绝 v13；启动校验会拒绝失效引用。初轮故障测试发现系统租户角色删除后的授权清理键范围错误，产生启动错误 `invalid role membership metadata`，修复范围后全部故障边界复测通过。真实断电、满盘和大目录性能未验证。

`owner.sql` 继续执行后，官方测试器保留多个连接，第九个连接因网关硬编码上限 8 被关闭；独立 Go/MySQL 客户端复现了前八个可用、第九个报 invalid connection。固定 MO 源码 `pkg/frontend/variables.go` 中 `max_connections` 默认 151、范围 1–100000；[MySQL 的同名设置](https://dev.mysql.com/doc/refman/8.4/en/server-system-variables.html#sysvar_max_connections)默认也为 151。为维持明确的本机资源边界，本阶段增加进程启动参数 `--max-connections`，默认 32、范围 1–64；64 是 `crates/bridge/src/database.rs` 当前全进程原生会话的硬上限，并非 MO 兼容上限。它不实现动态 SQL 变量，达到上限仍直接关闭连接，未实现 MySQL 的 1040 错误包；每个实际连接的内存开销与高并发负载尚未测量。
