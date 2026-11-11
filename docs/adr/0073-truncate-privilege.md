# 0073：单项 TRUNCATE 权限

状态：普通角色的有限单项授撤已实施；完整权限和转授仍未完成。

固定 MO 的[权限提取](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6411-L6413)将 TRUNCATE、表 ALL 和表所有权作为替代权限。[PostgreSQL GRANT](https://www.postgresql.org/docs/16/sql-grant.html)也将 TRUNCATE 列为表权限；[MySQL TRUNCATE](https://dev.mysql.com/doc/refman/8.4/en/truncate-table.html)则要求 DROP，不能直接套用其规则。继续复用现有 redb、作用域、角色继承与事务内判权，不新增依赖或复制 MO 目录设计。

隔离 MO 4.2.8/JDBC 的 31 步实验确认具体表、库通配和全局通配的单项授权与撤权实际改变继承角色的截表权限，SELECT 与 TRUNCATE 混合授撤互不误删；MO 还支持单项转授。现有程序有 18 处差异，实验只比较执行状态、首值、错误码与 SQLSTATE，未比较完整结果集、字段元数据或错误文案；镜像与固定源码是否同版 Unverified。

现有四项表数据权限将 `u8` 的低四位与高四位分别用于权限和首次授权作用域，不能在原记录上安全增位。单项 TRUNCATE 使用独立 redb 表，沿用同一键、同一事务、同一对象及角色清理；重启校验记录、作用域、角色和租户。对存在的角色首次执行支持的单项授撤会升级至 v42，即使撤权原先无匹配记录也可能升级；没有目标角色的 `REVOKE IF EXISTS` 不触发升级。旧读者必须拒读。混合权限与多个角色在同一事务提交；单项 WITH GRANT OPTION 及由其转授暂不实现，明确拒绝，已有表 ALL 转授不受影响。视图上的单项截表授权、完整对象语义及错误仍不完整。

最终 31 步差分剩 1 处单项转授差异，无未执行；首版因单项语法入口遗漏仍有 15 处差异，修复后为 2 处，再修复错误对象类型为 1 处。比较范围及镜像/源码的不确定性如上。原始 `role3.sql` 从 107/93/0/0 变为 112/88/0/0，仍失败；相关截表和授权原始文件也仍失败，详情见[原始回归](../mo-regression.md#单项截表授权阶段复测)和[机器证据](../../experiments/results/2026-11-11-truncate-privilege-macos-arm64.json)。

隔离真实 v41 程序创建数据、授予既有 SELECT 和系统目录权限后，由新版读取并授予截表，重启后权限和数据保留，真实 v41 旧程序拒读；v40 也拒读升级前的 v41 夹具。混合授撤、批量角色和格式升级的提交前后注入错误及进程强杀通过；覆盖跨租户、删表/库/角色、损坏或缺失授权记录拒读。升级前需一致备份，尚无在线降级；没有新增依赖或 ABI。真实断电、满盘、通用迁移回退及大规模权限压力未验证。

后续的单项截表转授及其他表数据权限转授见 [ADR 0074](0074-individual-table-grant-option.md)。
