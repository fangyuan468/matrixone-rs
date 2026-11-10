# ADR 0035：库级建表授权子集

日期：2026-11-11。状态：有限授权路径已实现。

固定 MO 的 [`doGrantPrivilege`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5482) 先验证角色、权限与作用域，再以角色、对象和权限标识处理授权；[`doRevokePrivilege`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5012) 还按授权级别撤销。[建表检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6130)接受建表权限或数据库所有权。[PostgreSQL 权限文档](https://www.postgresql.org/docs/current/ddl-priv.html)同样区分对象所有权和创建权限，撤销创建权限不会删除已创建的对象；其 schema 和默认授权模型不同，不直接照搬。无需引入另一套权限框架：复用现有 redb 事务、角色 ID、继承图和执行快照，以实际 SQL 行为验证。

隔离 MO 4.2.8/JDBC 实验表明：具体数据库必须存在；获建表权限不意味着可 `USE`；撤权后仍可读写或删除此前创建的自有表，库所有者也可删除其他角色创建的表；删库重建不会恢复旧的具体库授权。`DATABASE *` 和 `DATABASE *.*` 可用于所有库；交叉授权实测发现它们占同一对象，保留首次授权的写法，按首次写法撤销后权限消失，撤销另一写法不影响。镜像和固定源码是否同版 **Unverified**。这些实验是补充，主验收为未修改的 MO 原始 case/result。

当前仅实现管理员执行的 `GRANT/REVOKE CREATE TABLE ON DATABASE <db|*|*.*> TO/FROM <roles>`：目标角色预先核验，最多 4096 个目标，一条语句在同一事务中原子提交；普通角色及其继承角色按执行时快照检查。租户、具体库和不可复用的角色 ID 限定授权；删库、删角色、删账号分别在已有写事务中清理。对象所有权记录由表创建时的当前角色持有。恢复时拒绝缺表、错误标记、孤儿角色或库、租户错配和相同角色重复通配记录。

首次授撤会创建权限表并将存储格式提升到 v15；旧版必须拒绝打开，升级前须保留完整一致备份。当前不实现 `public` 角色授权、其他通用权限、授权转授、角色切换中管理员降权及完整错误语义；单次目标上限属于实现限制。取消、写入失败及进程强杀边界通过测试，但真实断电、满盘、规模化压力和 MO 数据迁移尚未验证。[原始回归记录](../mo-regression.md#库级建表授权阶段复测)列出失败与局限。
