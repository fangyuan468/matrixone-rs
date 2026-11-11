# ADR 0041：账号管理权限与同事务检查

日期：2026-11-11。状态：有限子集已实施。

固定 MO 源码的 [权限目录](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L2410) 将 CREATE/DROP/ALTER USER 和 CREATE/DROP ROLE 定义为相互独立的账号级权限；[GRANT](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5508) 禁止授予 CREATE/DROP/ALTER ACCOUNT，[REVOKE](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5012) 仍校验角色和范围并删除相应记录。对象类型不匹配的检查见 [matchPrivilegeTypeWithObjectType](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5458)。

对照 [TiDB 的角色授权](https://docs.pingcap.com/tidb/stable/role-based-access-control/) 和 [PostgreSQL 角色管理](https://www.postgresql.org/docs/current/sql-alterrole.html)，二者都有管理其他用户/角色的权限与高权限对象保护，但权限粒度和传播规则不同；不能直接借用 PostgreSQL 的 CREATEROLE 语义代替 MO。沿用现有 redb 和角色图，不引入独立权限系统。

隔离 MO 4.2.8、JDBC 和合成账号的初始实验显示：独立授权后可创建、改密和删除普通用户；角色继承有效；撤权影响已有会话；持 ALTER USER 的普通用户不能改租户管理员密码。账号创建、删除和修改权限的 GRANT 均拒绝；对应 REVOKE IF EXISTS 可成功。实验只比较响应首行及错误码，镜像与固定源码是否同版 Unverified。

实现采用租户和角色 ID 为键的独立权限位图，所有实际管理操作在同一个 redb 写事务内重新检查会话身份、主副角色、继承关系和权限，禁止撤权与写入之间出现检查窗口。普通用户修改内置管理员、指定未获转授的默认角色和普通用户执行授权语句暂不开放。角色或租户删除时同事务清理权限；新目录格式要让旧 reader 拒绝打开，读取时校验权限键、角色归属和未知位。现有系统管理员路径和旧数据保持可用。

授撤的多个角色在写入和提交前后分别注入错误、强杀进程后重启验证；v18 二进制在新授权后再写入 v18 表授权时仍拒绝打开 v19。跨租户、权限撤销、继承及副角色、删角色/租户、损坏元数据拒绝在合成临时目录验证；真实断电和满盘未验证。隔离 MO/JDBC 最终 41 步无差异、无未执行。原始用例依然失败，详见[回归记录](../mo-regression.md#账号管理授权阶段复测)。

本阶段不支持 public 自定义授权、ALTER ROLE 权限及对应管理操作、非管理员指定普通默认角色、转授、多权限列表和完整错误语义；其他对象类型与账号级通用权限仍未实现。后续 [ADR 0046](0046-alter-role.md) 增加 ALTER ROLE 授撤和改名子集。首次账号管理授权或撤权将目录提升至 v19，不提供在线降级；无新依赖或 ABI。
