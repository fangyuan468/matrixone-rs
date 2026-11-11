# ADR 0044：删除权限与转授

日期：2026-11-11。状态：已实施有限切片。

固定 MO 的 [`PrivilegeScope`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L840) 和[语句鉴权](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6118)分别将 `DROP DATABASE` 归为账号权限、`DROP TABLE` 归为数据库权限。[MySQL 的 GRANT 设计](https://dev.mysql.com/doc/refman/8.0/en/grant.html)也采用按作用域持久化授权并在请求时检查，但其 DROP 权限与 MO 不同，不能照搬粒度及撤权语义。复用现有按租户、角色 ID 和对象作用域存储的 redb 授权记录、角色继承和操作所属事务，不引入新的授权服务或复制 MO 系统表。

隔离 MO 4.2.8/JDBC 实验确认：可通过继承角色获得上述删除权限；数据库级 DROP TABLE 的具体库权限不能用于转授通配符，具转授选项的权限允许向其他角色转授。账号级 DROP DATABASE 的继承角色可用于实际删除；转授时权限须来自当前主角色、已启用的直接副角色，或由每条边都带转授选项的角色链到达。数据库级 DROP TABLE 实验中的普通继承边也可转授。上游撤销不会收回已转出的权限。实验只使用一次性合成租户与独立实例；镜像与固定源码是否同版 Unverified。

首次相关授撤将存储格式升级至 v22：复用现有授权表，在互斥的账号和数据库作用域内分别记录删除权限及对应转授选项，并检查选项不能脱离权限。使用新标志前准备所有旧格式要求的表，旧读取器拒绝新版本，格式不降级；授权检查与受影响删除操作仍在同一快照或写事务中进行。初版 55 步隔离对照无差异，但 `role5` 原始用例暴露带选项角色链的遗漏；扩展对照确认单边和多边链均有差异，据此修正。最终原始用例仍失败，详见[回归记录](../mo-regression.md#删除权限与转授阶段复测)。已验证授撤、重启、坏记录、进程强杀及真实 v21 读取器拒读；真实断电和满盘未测。
