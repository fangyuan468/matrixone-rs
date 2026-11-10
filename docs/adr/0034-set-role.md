# ADR 0034：会话主角色切换子集

日期：2026-11-11。状态：普通用户主角色切换子集已实现。

固定 MO 的 [`doSwitchRole`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L3560) 检查目标角色存在、直接授予当前用户后切换当前会话角色并关闭 secondary roles。[PostgreSQL SET ROLE](https://www.postgresql.org/docs/current/sql-set-role.html) 也切换会话有效权限，但它允许符合 SET 选项的间接成员，不能照搬为 MO 的直接授权规则。无需引入外部会话或权限框架：复用现有用户/角色 ID 和 redb 快照验证，变更仅位于本会话。

隔离 MO 4.2.8/JDBC 实验证实直接成员及 public 可切换，仅通过角色继承获得的角色不能切换；切换失败不改变权限，已撤销的当前角色允许切到另一个仍被授予的角色。镜像是否对应固定 MO 源码 **Unverified**，主验收是未改的 `owner.sql`、`owner1.sql`。

当前阶段只支持普通用户非事务的单个 `SET ROLE <name>`，每次切换重新核验租户、用户 ID 和目标的直接成员，后续 SQL 按实际快照重新鉴权；系统/租户初始管理员切换、事务中切换、预处理及 `SET SECONDARY ROLE ALL/NONE` 暂未实现。不能把未实现的 secondary role 标记为成功，也不能让管理员切换后仍以管理员权限执行。

隔离 JDBC 对照 31 步无未执行、4 处差异均涉及尚未实现的副角色或其后续操作；镜像/源码等价关系 Unverified。原始用例及详细验证见[回归记录](../mo-regression.md#会话主角色切换阶段复测)。

