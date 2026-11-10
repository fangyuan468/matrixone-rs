# ADR 0032：批量用户角色授撤

日期：2026-11-11。状态：批量用户成员子集已实现。

固定 MO 的 [`doGrantRole` 和 `doRevokeRole`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 在单事务中分别核实来源角色和目标用户/角色，再处理角色与目标的笛卡尔积。[MySQL 8.0 角色](https://dev.mysql.com/doc/refman/8.0/en/roles.html)和 [PostgreSQL 角色成员](https://www.postgresql.org/docs/current/role-membership.html)均提供成组授权；MO 在用户和角色的区分、默认角色及特殊内建角色上有自己的契约，不直接搬迁两者的内部模型。

隔离 MO 4.2.8/JDBC 实验中，多个角色授予多个用户、重复目标、撤销及重连均可执行；来源角色或目标用户不存在时整批回滚。参考镜像与固定源码是否同版 **Unverified**，实验仅为补充；主验收是未改的 `tenant/privilege/role.test`。

复用现有 tokenizer、v13 用户角色关系和 redb 单写事务；先检查所有用户与角色，再写笛卡尔积，重复项幂等，任一错误或取消整批回滚。单次笛卡尔积限制 4096 项（重复项也计数），防止在 64 KiB 请求内形成超大写事务；超限明确报资源错误，这是当前限制，不代表完整 MO 对齐。角色对角色的继承、权限传播、环检测与混合用户/角色目标不属于此阶段，不能只保存图关系就宣布继承已实现；随后单独设计并验证。特殊内建角色及普通角色管理授权仍待完整实现。

最终隔离 JDBC 对照 39 步无未执行项；批量授撤和失败回滚结果一致，继承相关有 8 项差异。真实客户端只作补充，参考镜像与固定源码版本关系 Unverified。原始用例及测试器摘要见[回归记录](../mo-regression.md#批量用户角色授撤阶段复测)。注入三处写入/提交边界的错误和进程强杀均验证整批授权与撤权恢复一致；真实断电、磁盘满及大目录尚未验证。

