# ADR 0027：系统租户默认角色与删除生命周期子集

日期：2026-11-11。状态：已实现子集；不代表完整 MO RBAC。

## 依据与实验

固定 MO [authenticate.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 的 `doDropUser`、`doDropRole` 在事务内分别删除用户、角色及其授权；`doDropRole` 允许删除仍被使用的非内建角色。[原始默认角色用例](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/tenant/privilege/create_user_default_role.sql) 的第 2–5 行先清理再创建系统角色和用户，之后多次以 `sys:u1:r1` 建立真实连接。

借鉴 [PostgreSQL 角色成员](https://www.postgresql.org/docs/18/role-membership.html)中身份与角色分离，以及 [redb 4.5.0 事务表](https://github.com/cberner/redb/blob/v4.5.0/src/table.rs)的原子修改；不复制 PostgreSQL 的角色删除限制，也不复制 MO 分布式会话管理。重用现有身份目录、稳定 ID、摘要认证和单机写事务，不引入生产依赖。

隔离 MO `matrixorigin/matrixone:4.2.8`、Connector/J 和当前 mors 实验显示：MO 系统用户可按 `sys:user:role` 登录；普通用户不能创建账号和角色；删除拥有对象的角色成功，旧角色名重建后不能使旧用户重新获得该身份。MO 删除用户后既有连接仍可执行常量查询；与固定源码是否同版 **Unverified**，具体差异和未执行项见[实验记录](../../experiments/results/2026-11-11-system-roles-macos-arm64.json)。

## 决定与限制

- 在系统租户复用相同的用户、角色和对象所有权机制；受限系统用户和启动管理员使用不同会话标识，管理入口与普通 SQL 均需检查该标识。账号名 `sys` 不走非系统账号目录；认证成功后重新验证稳定用户及角色 ID。
- 首次写系统角色提升为 v12，原子初始化缺失的空目录和格式标记；v11 及以前读取器拒绝。系统与非系统标识及角色引用必须在重启时验证；普通用户无权使用管理员旁路。现有 v11 对象不推测新的 owner。
- 跨语言 ABI 升至 3.4，系统账号的受限用户身份可以使用租户 ID 0；Go 分别验证 `sys` 与 ID 0 的对应关系，3.3 的其他账号调用不受影响。3.3/3.4 实际交叉链接尚未验证，旧 Go 会拒绝系统用户身份，不能据此推定其他组合已验证。
- `DROP USER/ROLE [IF EXISTS]` 的有限单名字形式同事务删除；删除角色同时清理该角色的对象权限，旧用户保留失效的默认角色 ID，不能因同名角色重建而恢复。内建角色和初始管理员不得被普通角色管理路径删除。删除用户或角色后旧会话的后续命令拒绝：与实验中 MO 仍允许删除用户后的常量查询不同，先选择不让已删除身份继续访问；协议 PING 不重新鉴权。
- 删除角色时记录已退役角色 ID 与所属租户，启动校验只接受真实退役 ID，避免悬空引用被同名角色或伪造的其他租户复活。删除角色会扫描所有所有权记录；当前没有声明大目录下的延迟或取消上限，需后续随权限索引设计和真实负载评估。
- 本阶段只支持显式默认角色、有限建库授权及已有所有权能力；`public`、多用户批量 DDL、角色继承/切换、`CONNECT`、通用权限、改密、主动关闭连接与多节点身份变更仍未完成。后续批量角色 DDL 见 [ADR 0028](0028-batch-role-ddl.md)。会话和管理操作是否并发后完全对齐 MO 仍需原始 case 验证。
