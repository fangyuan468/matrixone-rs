# ADR 0060：单机提交可见性屏障子集

日期：2026-11-11。状态：单机子集已实施并验证。

固定 MO 的 [`handleSyncCommit`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/ctl/cmd_label.go#L193-L237) 收集所有 CN 的最新提交时间戳并通知各 CN 跟进；[CN 接收端](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/cnservice/server_query.go#L255-L258) 更新自身事务客户端时钟。MO 4.2.8 隔离实验确认系统启动用户可以调用，系统普通用户与租户管理员被拒绝；调用不提交其他连接的未提交写入。其他系统管理员角色是否可以调用 Unverified。MO 的返回 JSON 包含真实 CN 数和提交时间戳，不能凭空伪造。

当前内核是单进程、单 redb 实例而非分布式 CN；写事务使用 `Durability::Immediate`，各会话的非事务读取创建新快照。[redb 的 `begin_read`](https://docs.rs/redb/latest/redb/trait.ReadableDatabase.html#tymethod.begin_read) 获取调用前已提交数据的快照，源码锁定在本仓库 `redb = 4.5.0`。独立代码实验验证：此前快照仍读到旧值，新快照看到已提交的 42，并排除并发未提交的 99；实际客户端实验也验证提交后的跨连接可见性以及未提交写入不可见。这不证明多进程或将来的分布式复制。

因此仅为系统启动用户、独立 SELECT 和常量参数实现 `mo_ctl(..., 'synccommit', ...)` 的单机子集：实际创建并读取一个独立 redb 已提交快照作为屏障，不提交或刷新调用方已有事务；其他调用不静默成功。结果明确标识单机快照屏障，**不冒充 MO 的混合逻辑时钟或 CN 时间戳**，所以返回值尚未完全兼容；参数化/复杂表达式、单节点之外、故障中的跨节点同步和其他 `mo_ctl` 命令均未实现。无需新增存储格式、外部依赖、ABI 或 CN 服务。

主验收使用未修改 MO 原始 case/result；`owner.sql`、`owner1.sql`、`role5_inherit.sql`、`role6_createuser.sql` 连同预备/清理完整通过。28 步隔离客户端实验的差异从 12 降为 7，均为返回值中的真实时间戳差异；实验及多会话事务验证只作补充，详见[原始回归和机器记录](../mo-regression.md#单机提交可见性屏障阶段复测)。实验镜像与固定源码是否同版 Unverified。
