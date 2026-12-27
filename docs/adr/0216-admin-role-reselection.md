# ADR 0216：单机初始管理员重选主角色

状态为已采用，`a9e2dd8b` 通过[限定范围的独立验收](../compatibility.md#e14-admin-role)。

原版 MOI 0ca93b2a 的 `ProbeReleasedIAMDataPrivilegeCapabilities` 在同一连接读取 `current_role()` 并重选该角色。基线 df5f0404 的系统与租户探针均在这一步收到 1235/0A000，角色页因此未启用行列权限。固定 MO 4.2.9 对这两个普通命令均成功。固定源码 [`doSwitchRole`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L3560) 先解析并核验目标角色及直接授权，成功后更新会话主角色并关闭副角色。

沿用 [初始管理员的认证入口](0022-explicit-account-admin-role.md)、[普通用户主角色](0034-set-role.md)、[副角色](0036-secondary-roles.md)、[角色显示](0077-current-role.md) 和 [查询规则](0167-role-rewrite-rules.md) 的会话边界。可信桥接接口创建的管理会话没有普通用户 principal，租户管理会话还持有管理员登记。SET ROLE 在同一已提交快照检查租户有效性和租户初始管理员记录，允许重选该管理会话的内建主角色并关闭副角色。角色名称只用于比较目标，不授予管理员身份。使用初始管理员凭据登录受限角色时已有用户 principal，继续按实际直接授权选择角色。普通用户仍可在当前角色被撤销后切换到有效角色。

退出管理角色需要真实切换整个会话的授权状态。普通 SET ROLE 对管理会话的 public 和已直接授予租户初始管理员的自定义角色仍报 1235/0A000。未授权、跨租户及不存在的角色报 20101/HY000，失败时保留主副角色及权限。管理员 SET SECONDARY ROLE、事务内 SET ROLE、两个准备入口和其他不支持的形态仍被拒绝。会话重选不写目录、不改变登录规则或 ABI。固定 MO 在事务及预处理边界存在错误码差异，另行登记。

[PostgreSQL 17 SET ROLE](https://www.postgresql.org/docs/17/sql-set-role.html) 说明角色选择必须改变会话生效的访问权限。这里借鉴这条边界，沿用 MO 的直接授权规则。固定 [DuckDB c3bea7d6](https://github.com/duckdb/duckdb/tree/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a) 的 SQL 语法和设置目录没有对应的租户与会话角色机制，不能作为本项授权依据。
