# ADR 0026：对象所有权的首个可执行子集

日期：2026-11-11。状态：有限实现；不是完整 MO 权限系统。

## 参考与实验

固定 MO [authenticate.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 中 `CreateTable`/`DropTable` 检查数据库所有权，`Select`/`Insert` 等检查表所有权；`grantOwnershipOnDatabaseFormat`、`grantOwnershipOnTableFormat` 和 `doGrantOwnership` 路径表明所有权是角色上的对象权限，不是简单的用户字段。[原始 owner.sql](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/tenant/privilege/owner.sql) 包括不同角色创建的表和跨角色授权。

参考 [PostgreSQL 18 对象权限](https://www.postgresql.org/docs/18/ddl-priv.html)将对象所有者与普通授权分开，和 [PostgreSQL aclchk.c](https://github.com/postgres/postgres/blob/REL_18_STABLE/src/backend/catalog/aclchk.c) 中按对象检查权限的做法；不照搬 PostgreSQL 所有者/继承规则，因为 MO 可以给其他角色授予 ownership。参考 [CockroachDB descriptor.go](https://github.com/cockroachdb/cockroach/blob/master/pkg/sql/descriptor.go) 的创建数据库时初始化 owner；不引入其分布式描述符及组件。继续复用现有 redb 原子事务和 SQL 编译器，不新增生产依赖。

隔离 MO `matrixorigin/matrixone:4.2.8` 与 mors 的 JDBC 实验表明：同角色共享创建者权限；库 owner 可建表和删表但不能读其他角色的表；撤销建库权限后已创建对象仍可访问。MO 还允许库 owner 对已有表执行 `CREATE TABLE IF NOT EXISTS` 后读取该表；不能将这个安全敏感现象当作普通的幂等语句来忽略。实验镜像与固定源码是否同版 **Unverified**；具体结果见[实验记录](../../experiments/results/2026-11-11-ownership-macos-arm64.json)。

## 决定与限制

- 按租户、对象及稳定角色 ID 持久记录权限。建库、建表及权限记录必须同事务提交；删表、删库和删除账号同事务清除记录，避免同名重建继承旧权限。管理员创建的对象不隐式授予普通角色；旧版缺少所有权的对象保持管理员所有，不猜测身份。
- 读取和写入分别在执行所用的 redb 快照/事务内检查活跃身份与目标对象；准备及执行各自重新检查。授权与访问不能分离到不同快照，也不能只依赖编译缓存。首次写入所有权时升级格式到 v11，老读取器拒绝；启动校验对象、租户和角色引用。
- 按用户要求，自有数据库允许 `USE`；实验镜像此操作返回 20101，而连接时指定别人的数据库却成功。两者均是有证据的对外差异，尚未实现 MO 的 `CONNECT` 授权语义。
- `CREATE TABLE IF NOT EXISTS` 不应借一次无操作拿到别人的既有数据权限；暂不复制实验观察到的额外授权行为，明确标记为兼容缺口。`GRANT/REVOKE OWNERSHIP`、多角色成员、默认 public、角色切换及系统租户身份仍需按原 case 实现，本阶段不能宣称完整权限兼容。
- v10 及以前已经创建的对象没有可验证 owner：不会静默授予现有角色；若用户需要保留现有普通用户创建库的访问权，须等有证据的迁移方案，不能推断或修改用户数据。本阶段仅验证隔离数据，不切换现有 MO。

## 验证

原始 `owner.sql` 与相邻 `owner1.sql` 均未通过，匹配、不一致和连接阻塞分开记录于[原始回归](../mo-regression.md#对象所有权子集阶段复测)。隔离 JDBC 共 34 步，其中 3 步与镜像不同：自有库 `USE`、已有表 `IF NOT EXISTS` 后读取、连接初始库。`scripts/ownership_probe.py` 使用已存在镜像、独立临时服务和合成数据；不操作现有容器。数据库及表所有权创建覆盖写入前后、提交前后故障及进程强杀、重启和已损坏角色引用；真实 v10 二进制拒绝 v11。没有证明断电、磁盘满或全套多角色/授权语义。
