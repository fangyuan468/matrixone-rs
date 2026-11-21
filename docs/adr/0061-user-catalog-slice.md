# ADR 0061：租户用户目录读取子集

后续账号/角色目录、虚拟授权的重启修复及 v38 版本门禁见 [ADR 0068](0068-account-role-catalog.md)。

日期：2026-11-11。状态：已实施有限子集。

固定 MO 的 [`mo_user` 定义](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/predefined.go#L27-L43)包含用户名、锁定状态、认证摘要及其他字段；[外部直接写系统库的权限检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate2.go#L49-L81)阻止普通目录写入。[PostgreSQL `pg_authid`/`pg_roles`](https://www.postgresql.org/docs/current/catalog-pg-authid.html)分别限制认证凭据表并提供屏蔽密码的公开视图；[MySQL 的账号表](https://dev.mysql.com/doc/refman/8.0/en/grant-tables.html)也将锁定状态与认证信息存入账号目录。采用现有授权检查与受保护的只读派生视图，不复制身份数据、不公开尚未实现的凭据字段；不能把 PostgreSQL 的权限模型当成 MO 的对外契约。

MO 4.2.8 隔离 JDBC 实验确认：系统库可切入，创建同名库报已存在，禁止直接创建表、修改/删除 `mo_user` 及删除系统库；普通用户既需要 CONNECT 切库，又需要 SELECT 才能读取用户目录，撤权后立即拒绝。不同租户的同名用户返回各自锁定状态（`unlock`/`forbid`），系统租户不能读取其他租户的用户。39 步实验的差异从 19 降为 0，没有未执行；比较执行状态、错误码、SQLSTATE 及最多两列数据，并非完整结果元数据。镜像与固定源码是否同版 Unverified。

独立 redb 代码实验在同一已提交快照中按租户范围读取用户和锁定数据，验证同名用户隔离及已有同名物理库的识别。实现只投影 `user_name`、`status`，复用原始身份与锁定表、现有 SQL 绑定和角色授权；未知列、通配列及完整元数据明确拒绝，不能伪造其他字段或令 `SELECT *` 静默返回不完整列。`SHOW TABLES` 只报告已实现的表，不冒充 MO 其他系统表已存在。

目录读取目前先枚举租户用户再执行 SQL 过滤，最多允许 100,000 个用户和 16 MiB 用户名数据；超出时报资源错误。它不是谓词下推或流式目录，未验证大租户的 CPU、内存和延迟，也不是完整系统目录性能承诺。

早期 mo-rust 允许用户创建物理 `mo_catalog`。为避免升级后隐藏已有数据，对此租户保留已有物理库的原有行为，不同时覆盖为系统目录；新租户及没有冲突的旧租户使用受保护的虚拟系统库。该冲突租户尚不兼容 MO 的系统目录，须在未来提供明确的数据迁移；不能自动覆盖或清除。无新增依赖或存储格式，身份和锁定状态仍在单个 redb 快照中读取。真实旧版创建的物理库经新版本读取和写入后，旧版本重新打开仍能读写；另一个无冲突租户可使用系统目录。此实验不证明其他存储升级、迁移和回退路径均兼容。

主验收是未修改的 `create_user_default_role.sql`、`alter_user_password.sql` 及直接相关的原始权限用例，前两者仍失败；隔离实验和本地客户端只作补充。具体数据与剩余差异见[原始回归](../mo-regression.md#租户用户目录阶段复测)和[机器记录](../../experiments/results/2026-11-11-user-catalog-macos-arm64.json)。

2026-11-20 第 101 块补充：Matrixflow `CreateSystemRoleUser` 在 `CREATE USER ... DEFAULT ROLE ...` 后通过 `mo_user.default_role = mo_role.role_id` 强制回读，因此只读目录增加该列。普通用户直接投影 `roles::User.role_id` 的稳定外部 ID；root、租户初始管理员和 public 分别复用内建 `moadmin/accountadmin/public` 目录 ID。身份、默认角色和角色目录继续来自同一事务快照，角色重命名只更新现有持久用户事实，不增加存储副本或格式。该列不代表 `mo_user` 其他认证、审计字段已经实现。
