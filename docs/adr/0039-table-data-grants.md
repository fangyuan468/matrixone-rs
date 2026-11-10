# ADR 0039：表数据访问授权

日期：2026-11-11。状态：有限子集已实施。

固定 MO 的 [`checkPrivilegeObjectTypeAndPrivilegeLevel`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5365) 区分当前库 `*`、全库 `*.*`、`db.*`、具体 `db.t` 和当前库的 `t`；[执行权限检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L7904)从执行计划提取需要访问的对象。[TiDB 权限管理](https://docs.pingcap.com/tidb/stable/privilege-management/)与 [PostgreSQL 对象权限](https://www.postgresql.org/docs/current/ddl-priv.html)也按对象和操作区分读写，但作用域、撤权及读取列的规则不同，以 MO 外部行为为准，不复制其目录架构。

独立 MO 4.2.8/JDBC 实验证实当前库与全库通配范围不同，具体表删后重建不继承授权；同一对象同一权限的等价写法只保留第一次授权的级别，按另一写法撤销不能移除；只授 UPDATE 可以执行带谓词的 UPDATE。最终 64 步无差异、无未执行，实验只比较第一行和错误码，不覆盖完整结果集及元数据；镜像是否与固定源码同版 Unverified。[MO 原始用例](../mo-regression.md#表数据权限阶段复测)是主验收且仍失败。

复用 redb、角色 ID、继承图与执行事务快照：管理员可将 SELECT/INSERT/UPDATE/DELETE 组合原子授予或撤销至多 4096 个普通角色，当前主角色、继承和已启用的副角色生效；超范围语法明确拒绝。具体表和库的授权随对象删除在同一事务清理，角色或租户删除清理各自授权；取消在 DDL 删除开始前检查，开始修改后须完成权限清理。单表 SELECT 和 VALUES INSERT 是现有执行能力的边界，连接、子查询和 INSERT SELECT 没有因此获得支持；public 自定义授权、WITH GRANT OPTION、列权限及其他权限尚未实现。后续增加的有限 `REVOKE IF EXISTS` 见 [ADR 0040](0040-revoke-if-exists.md)。

新增持久授权表并提升至 v18，实际 v17 二进制已验证拒绝打开；升级前须保留一致备份，尚无在线降级。独立 Rust 内核可以先于服务启动使用：若授权使尚无启动身份的目录升级到 v18，事务内写入未初始化标记；服务首次登记身份时原子清除标记并登记凭据，名称冲突仍拒绝，不自动生成凭据。重启检查授权对象、角色、租户、标记及启动身份；损坏/孤儿记录拒绝。批量授撤、删表、删库、删角色及删租户的关键边界执行故障注入与进程强杀，真实断电、满盘和大目录压力仍未验证。
