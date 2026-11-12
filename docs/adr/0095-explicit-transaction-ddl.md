# ADR 0095：显式事务内的有限 DDL

## 决定

撤销 ADR 0003 对自动提交开启时显式事务 DDL 的统一拒绝，让现已实现的库、表、视图及二级索引 DDL 与其他写入一样使用会话已有的 redb 写事务。DDL 和之前或之后的行修改共同提交或回滚；同会话可见未提交目录，其他会话保持既有已提交快照。已有自动提交关闭的事务使用同一 owner 和预算，不引入新的事务实现、磁盘格式或依赖。自动提交模式和 wire 的事务状态仍分别报告，普通语句错误不得提交或中止已有事务；存储类致命错误继续丢弃事务并停用引擎。

权限检查、对象保护、取消和各 DDL 本身的行为仍沿用现有路径。自增序列使用既有独立提交规则；失败或回滚的建表可能留下不可达序列对象，其 ID 不重用。删除当前库后清空会话当前库的既有行为不随回滚恢复。该决定不扩展独立账号/角色/授权 DDL、完整隔离级别、多写者、锁等待或尚未实现的其他 DDL；这些差异仍需单独验收。

## 参考与取舍

- 固定 MO 原始 [`test/distributed/cases/pessimistic_transaction/ddl_atomicity.sql`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/pessimistic_transaction/ddl_atomicity.sql) 直接在 BEGIN 中测试建表、删表、加列、建删索引及删库，并有跨会话交错；[`pkg/sql/plan/build_ddl.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_ddl.go) 分别规划目录变更。实际并发和锁冲突不能由该单文件简单推定为本地单写者兼容。
- [redb 4.5.0 `WriteTransaction`](https://docs.rs/redb/4.5.0/redb/struct.WriteTransaction.html) 提供显式 `commit` 与 `abort`；本项目已有的写事务同时持有行和目录变更，故无需引入另一套事务管理器。该组件不提供 MO 的多写者、锁等待或授权语义，这些仍须在本项目边界实现和验证。
- 独立无挂载 MO 4.2.8 / Connector-J 的合成探针覆盖显式 BEGIN 内建表及自增、删表、加列、建删索引、建视图、建库的回滚与提交；其他连接看不到未提交建表但仍能看到未提交删除前的表，重复建表错误后事务仍可继续。对应内核的 `autocommit=0` DDL 已使用同一 redb 写事务，因此复用现有 owner，而非照搬 MO 的分布式事务或 MySQL 隐式提交。镜像与固定源码是否同版 **Unverified**；探针及官方原 case 结果另附机器证据。
- [辅助探针](../../compatibility/results/2026-11-12-explicit-ddl-probe-macos-arm64.json) 47 步中 40 步完全一致，7 步存在错误码、SQLSTATE 或文案差异。[官方相关回归](../mo-regression.md#2026-11-12-显式事务-ddl-阶段回归)中三份原文件转为通过，其他事务原文件仍失败；单写者冲突造成一条此前匹配的删库语句变为不一致。
