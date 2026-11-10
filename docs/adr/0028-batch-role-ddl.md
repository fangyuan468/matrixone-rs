# ADR 0028：批量角色 DDL 的原子性

日期：2026-11-11。状态：已实现子集；角色成员关系和通用授权仍未实现。

固定 MO [authenticate.go 的 InitRole 和 doDropRole](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 在单个事务中逐个检查并创建或删除角色，创建时检查角色、用户和保留名称冲突，删除时同事务清理关联授权。原始 [`role.test`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/tenant/privilege/role.test) 在第 2 行批量创建角色，末尾批量删除；[`create_user_default_role.sql`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/tenant/privilege/create_user_default_role.sql) 还使用 `CREATE ROLE IF NOT EXISTS`。

隔离 MO 4.2.8/JDBC 实验确认：批量创建遇到重名或保留角色、批量删除遇到缺失或重复角色时，整条语句回滚；有 `IF NOT EXISTS` 时跳过已有角色、用户同名及保留名称，有 `IF EXISTS` 时跳过缺失角色。镜像与固定源码是否同版 **Unverified**，逐项结果见[实验记录](../../experiments/results/2026-11-11-batch-role-macos-arm64.json)。

复用已选用的 [redb 4.5.0 写事务](https://github.com/cberner/redb/blob/v4.5.0/src/db.rs)和现有角色、用户、所有权及退役 ID 目录：所有输入在同一事务内逐项处理，出错丢弃事务，成功仅提交一次；无需引入新的事务库或模拟 MO 分布式事务。删除角色仍清理所有权、记录退役 ID；角色同名检查包含已持久化的用户及初始管理员，同名用户创建也应拒绝已有角色。系统启动管理员的名字当前不存储在 Rust 目录，和它的同名检查尚不可用。

语法只涵盖角色名称列表、`CREATE ROLE [IF NOT EXISTS]`、`DROP ROLE [IF EXISTS]`；不把用户批量创建、用户缺省 public、多角色授权或角色继承伪装为已支持。失败错误与参考的完整消息、并发资源上限和大批量耗时仍须验证。无新增持久格式、ABI 或生产依赖；现有 v12 读取门禁仍生效。批量删除对每个角色扫描所有权，成本随角色和对象数增长，尚未压测。系统角色创建语句即使全部被 `IF NOT EXISTS` 跳过也会初始化目录并升级到 v12。
