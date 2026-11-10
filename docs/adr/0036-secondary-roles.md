# ADR 0036：普通用户会话副角色子集

日期：2026-11-11。状态：有限副角色路径已实现。

固定 MO 的 [`doSetSecondaryRoleAll`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L3501) 选择直接授予用户的非 public 角色中创建时间最早者作为主角色，没有则选 public；[查询](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L1499)按 `created_time` 升序，未声明相同时间的次序。[角色切换](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L3559)设置 ALL 后启用副角色、NONE 仅关闭副角色，成功的 `SET ROLE` 关闭副角色。[权限检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L7294)装载直接角色并遍历继承，[所有权检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L7835)也考虑直接副角色。未修改的 [`owner1.sql`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/tenant/privilege/owner1.sql)及其 result 要求副角色 ALL 后创建的表归切换后的主角色所有。

[MySQL 8.0 `SET ROLE`](https://dev.mysql.com/doc/refman/8.0/en/set-role.html)同样在会话内激活已授角色；其语法、默认启用策略及所有权语义并非 MO 的替代标准。复用已有 redb 执行快照、角色成员和继承图，无需再引入权限引擎。查询角色限制在当前租户的目录范围；单用户直接角色遍历上限 4096。副角色是会话状态，不修改存储格式或 ABI。

隔离 MO 4.2.8/JDBC 实验先创建 early、等待约一秒再创建 late，并分别以正序和逆序授予；镜像在主角色 late 时执行 ALL 后仍保持 late，因而产生的表归 late。固定源码及原始 `owner1.sql` 的预期与此不同；镜像和固定源码是否同版 **Unverified**，本实现以固定源码及原始 result 为准，保留该差异而非将镜像称为零差异。另在主角色 early、late 为直接副角色时，镜像允许 `USE` 和删除 late 拥有的数据库，当前实现与之相同。67 步实验无未执行，14 项差异包括未实现的 `current_role()`/目录查询，以及上述主角色与派生所有权差异；完整数据见[机器记录](../../experiments/results/2026-11-11-secondary-roles-macos-arm64.json)。

当前角色目录不保存创建时间，使用单调递增、不可复用的角色 ID 近似创建次序，并以 ID 稳定处理同时间角色；固定 MO 在同一时间戳的选择、系统时钟回拨时的结果及该近似能否覆盖完整 MO 行为仍 **Unverified**。授权从所用事务快照重新读取，新的快照可观察成员授撤；不同会话互不影响。仅支持普通用户、非事务内的 `SET SECONDARY ROLE ALL/NONE`，管理员、预处理、完整 public 授权和 MO 全部权限语义仍未完成，不能据此宣称会话权限完全兼容。[原始回归](../mo-regression.md#会话副角色阶段复测)列出失败与异常。
