# ADR 0042：库级建表权限的有限转授

日期：2026-11-11。状态：已实施有限切片。

固定 MO 的 [授予权限](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5490) 对已有权限更新 `with_grant_option`，[授权范围判断](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L8280) 区分库通配和具体库。其 [撤销权限](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5012) 直接删除目标授权；这和 [PostgreSQL REVOKE](https://www.postgresql.org/docs/current/sql-revoke.html) 的依赖授权 CASCADE/RESTRICT 机制不同。外部语义以 MO 实测和原始用例为准，不引入通用授权图或复制 MO 系统表。

隔离 MO 4.2.8/JDBC 实验：用户从继承角色获得 CREATE TABLE 转授权后，可以向其他角色授权，既可带选项也可不带；不带选项的目标不能继续授予。上游撤权不撤销已经转出的权限或转授权；再次对同一目标不带选项授权会取消其转授权。角色成员转授的检查与权限转授不同，本 ADR 不将二者混为一谈。实验只比较首行及错误码，镜像与固定源码是否同版 Unverified。

实施最小可用切片：只对已实现的库级 CREATE TABLE 增加转授选项，使用现有数据库权限记录的独立位；普通用户授予时在实际写事务中重新检查身份、已启用角色及作用范围。拒绝超出范围的转授；非建表权限和角色转授仍明确报未实现，不改变其他授权策略。首次写入选项升级存储版本，旧读取器须拒绝打开，删库/角色/租户沿用现有事务清理。

范围、继承、副角色、撤权、重启、损坏记录、进程强杀/故障注入，以及实际 v19 读取器拒绝 v20 均已验证；首次写入转授选项升级到 v20，之后的 v18/v19 操作不会降低版本。隔离对照共 38 步，无未执行，34 步一致；余下 4 步是尚未实现的角色转授。未改的官方 `role5_inherit.sql` 仍失败，详见[回归记录](../mo-regression.md#库级建表转授阶段复测)。真实断电、满盘和完整授权语义未验证。
