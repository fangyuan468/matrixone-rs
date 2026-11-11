# ADR 0052：账号权限的混合授撤

日期：2026-11-11。状态：实验后实施，范围有限。

固定 MO 的 [`doGrantPrivilege`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5483)先校验所有角色、权限与对象类型，再遍历授予；[`doRevokePrivilege`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5013)先校验角色与权限，`IF EXISTS` 跳过缺失角色。原始 `tenant/privilege/alter_user_password.sql` 第 57、75 行使用 `CONNECT, CREATE USER, ...`，之后由普通用户实际建用户、删用户和改密。单项处理后分别提交不能满足失败时不留部分授权的要求。[MySQL GRANT](https://dev.mysql.com/doc/refman/8.4/en/grant.html)明确要求多目标授权整体成功或回滚；[PostgreSQL GRANT](https://www.postgresql.org/docs/current/sql-grant.html)也区分对象权限与角色成员关系。采用已有 redb 写事务和已有权限目录，不引入新的授权库或照搬 MO 内部目录。

隔离 MO 4.2.8/JDBC 前置实验共 34 步、无未执行：混合授权生效，非法角色或禁止授权的权限不产生部分授权；普通撤权遇到不存在角色不改变已授权角色，`REVOKE IF EXISTS` 跳过缺失角色并撤除其他角色的权限。MO 支持用户管理权限的 `WITH GRANT OPTION` 和转授，转授后的接收者在来源权限被撤销后仍持有权限。当前实现前有 22 处差异，实验只比较执行状态及错误码/SQLSTATE，不比较完整结果或文案，镜像和固定源码是否同版 Unverified。具体输入和机器结果见回归记录。

本阶段仅组合已有的 `CONNECT`、`SHOW DATABASES` 以及 `CREATE/DROP/ALTER USER/ROLE`；禁止授出的账号管理权限仍在写入前拒绝，`REVOKE IF EXISTS` 的缺失角色跳过，撤销 public 的 CONNECT 拒绝。所有角色及权限在同一 redb 事务中检查、更新和提交，错误或取消不留部分更新，沿用已有租户、角色继承和授权检查。单项权限和其他对象保持原路径；其他组合、`WITH GRANT OPTION`、完全的权限语义仍未实现，不能降级成不带转授的成功。无新增存储编码；实际使用时按既有版本门槛升级。既有 v28 数据仍不能由 v27 读取，升级前须一致备份，详见 ADR 0050。真实断电和磁盘满未覆盖。

最终隔离实验 34 步有 6 处转授相关差异；三处事务检查点的故障注入和进程强杀通过，真实 v27 进程创建旧格式数据、新进程混合授撤后由 v27 检查权限通过。九个原始权限文件仍全部失败，详见[回归](../mo-regression.md#账号混合权限阶段复测)。
