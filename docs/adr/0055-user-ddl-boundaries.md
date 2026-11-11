# ADR 0055：用户 DDL 的拒绝边界

日期：2026-11-11。状态：隔离实验后实施，范围有限。

固定 MO 的 [`doAlterUser`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L3004) 只允许一次修改一个用户，检查用户是否存在；[`InitUser`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L9618) 在事务内检查默认角色，使用 [`verifySpecialRolesInGrant`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5739) 保护管理员角色。[MySQL 8.4 ALTER USER](https://dev.mysql.com/doc/refman/8.4/en/alter-user.html) 支持一次列出多个用户，[PostgreSQL ALTER ROLE](https://www.postgresql.org/docs/current/sql-alterrole.html) 单次操作一个角色。竞品说明用户 DDL 的粒度和授权是对外契约；本阶段选择 MO 的拒绝语义，不采用 MySQL 批量变更，也不复制 MO 内部目录。沿用 sqlparser tokenizer、现有 redb 事务及权限检查，不增加依赖。

先在隔离 MO 4.2.8 与 mors 上运行 JDBC 对照，21 步无未执行，有 8 处不同：带或不带 `IF EXISTS` 的批量改密、无 ALTER USER 权限者的拒绝顺序、不存在用户的错误，以及本租户和跨租户的两个管理员默认角色。两边都确认批量失败后旧密码可重连、新密码不能重连，密码中的逗号不是用户分隔符，批量创建失败后两个用户都不存在。镜像与固定源码是否同版 Unverified；该补充实验比较执行状态、错误码、SQLSTATE、错误文案和重连结果，不替代原始用例。

本阶段仅识别由已支持的 `user IDENTIFIED BY 'password'` 组成的多用户列表；先用现有 ALTER USER 鉴权，再拒绝整个列表，不写入凭证。包含逗号的字符串仍是单个 token。系统租户拒绝把 `moadmin` 作为普通用户的默认角色，普通租户同样保护 `accountadmin`，另一租户的管理员角色报告不存在；所有校验在创建用户之前完成。不存在用户的单用户改密错误对齐 MO。没有新增存储格式或 ABI；更复杂的多用户选项、锁定与解锁、密码策略、完整错误顺序和大小写语义仍未实现。

实施后相同 21 步无差异。未修改官方原始 case/result 的状态、忽略、异常和 `mo_ctl` 阻塞见[回归记录](../mo-regression.md#用户-ddl-拒绝边界阶段复测)；[机器记录](../../experiments/results/2026-11-11-user-ddl-boundaries-macos-arm64.json)保存前后对照。
