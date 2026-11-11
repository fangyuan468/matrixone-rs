# ADR 0053：账号管理权限的转授选项

日期：2026-11-11。状态：前置实验后实施，范围有限。

固定 MO [`doGrantPrivilege`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5483)逐项保存授权和转授选项，[`determineUserCanGrantPrivilegesToOthers`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L8686)检查发起者的权限来源。[MySQL GRANT](https://dev.mysql.com/doc/refman/8.4/en/grant.html)要求发起者具备可转授权并使多目标授权原子化；[PostgreSQL GRANT](https://www.postgresql.org/docs/current/sql-grant.html)区分权限选项与角色成员选项。沿用 redb、现有角色继承遍历和权限记录，不引入新的授权引擎，也不照搬 MO 内部表结构。

隔离 MO 4.2.8/JDBC 的 40 步前置实验、无未执行：带选项的账号用户权限可以转授；权限经普通角色继承可执行操作，但要转授需继承链每条边带选项；再次不带选项授予会移除被授角色的转授权，来源撤销不回收已转出的独立授权；启用副角色才可使用该角色的转授权。当前实现前有 19 处差异。只比较执行状态与错误码/SQLSTATE，不比较完整文案；镜像与固定源码是否同版 Unverified。原始 case/result 仍是主验收。

本阶段只处理已有的普通角色账号级 `CREATE/DROP/ALTER USER/ROLE` 单项及其混合授权；不改变其他权限的转授边界，普通角色不能借此撤销其他角色的权限。选项与已有权限位分开持久化：首次授予这些选项将存储目录升级至 v29，在同一 redb 写事务中校验发起者、角色、基础权限和选项，维护与删除一致性；无对应基础权限的选项、未知位、孤立角色、错租户或不符合格式版本的记录在启动时拒绝。已有授权保留，撤销或再次普通授予会清除对应选项；删除角色/租户时清理。无新增 ABI 和外部依赖。旧程序不能读取 v29，须先保留一致备份；不能在线降级。真实断电、磁盘满、完整权限及数据迁移不在该实验覆盖范围。

完成后同一 40 步实验无差异、无未执行；上阶段混合账号实验剩余的 6 处差异亦消除。未改官方原始用例仍全部失败，见[原始回归](../mo-regression.md#账号管理权限转授阶段复测)和[机器记录](../../experiments/results/2026-11-11-account-option-macos-arm64.json)。
