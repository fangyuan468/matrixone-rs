# 0070: ALTER TABLE 授权与单列追加

状态：单机有限子集已实施，完整 ALTER TABLE 仍需逐项实现。

## 依据

- 固定 MO [authenticate.go 的 ALTER TABLE 授权](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6198-L6205)将 ALTER TABLE 归为数据库级权限，亦接受 DATABASE ALL 和数据库所有权；`test/distributed/cases/tenant/privilege/role.test` 与 `role3.sql` 覆盖授撤。`test/distributed/cases/ddl/alter_table_AddDrop_column.sql` 是 DDL 主验收，但其开头复合主键尚不支持，后续失败可能连锁。
- 使用隔离的 `matrixorigin/matrixone:4.2.8` 和合成数据进行 21 步 JDBC 实验：授权前后、撤销及转授后的真实执行权限、已有行的 NULL、重复列和对视图 ALTER 的拒绝。镜像与上述源码版本完全对应尚未验证；见 `target/alter-probe/alter-reference.json`，发布时保留摘要。
- [SQLite `src/alter.c`](https://github.com/sqlite/sqlite/blob/master/src/alter.c) 对追加列使用受约束的元数据变更；[PostgreSQL `tablecmds.c`](https://github.com/postgres/postgres/blob/master/src/backend/commands/tablecmds.c) 分阶段检查并修改表结构。前者依赖 SQLite 独有记录解码，后者的表重写和并发协议依赖 PostgreSQL 存储；均不直接搬入 redb。当前行编码要求每行列数与 schema 一致，因此本阶段在同一 redb 写事务内更新 schema 与旧行，错误或取消在首次修改前返回。大表限制沿用现有扫描预算，后续改进须另做迁移与资源实验。
- 复用现有 `sqlparser` 解析、角色继承、授权和 redb 事务，不新增 SQL 解析器或授权服务。格式 v40 为新增权限位设最低读版本；旧格式不得出现该位，对已有角色执行相关授权或撤权时原子升级并初始化旧格式依赖。v39 及以下读者拒绝 v40，禁止静默忽略授权。

## 范围及限制

只允许单个已有类型、可空且无非 NULL 默认值或其他约束的 ADD；FIRST/AFTER 保留列序和主键索引。非支持选项显式拒绝。授权范围、角色继承和 grant option 与现有数据库级授权一致；实际 DDL 与授权在同一身份/租户和数据库快照检查。

MO 隔离实验表明底表加列后通配视图及嵌套通配视图会显示新列。当前实现先扫描本租户视图定义并检查列冲突，把受影响的底表、旧行和各级视图目录更新放在同一 redb 写事务；冲突或视图目录已失配时明确拒绝，避免成功后破坏视图。扫描定义和暂存变更各受 16 MiB/10 万条上限约束，这不是在线大表 DDL 或完整视图依赖系统。未实现多列、DROP/MODIFY、非空及非 NULL 默认值、全部视图冲突语义和大表在线变更。

21 步隔离授权及真实加列差分无差异；19 步位置/视图实验仍有 1 处差异：MO 接受非空列，本实现拒绝。实验只覆盖小数据集；镜像与固定源码是否同版 Unverified。真实 v39 数据升级 v40、授权重启及旧版拒读，以及提交边界注入错误/进程强杀均已验证；升级前须一致备份，在线降级、真实断电及满盘未验证。原始用例和全部失败见[回归记录](../mo-regression.md#alter-table-阶段复测)。
