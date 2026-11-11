# 0074：表数据单项权限转授

状态：普通角色的 SELECT/INSERT/UPDATE/DELETE/TRUNCATE 有限转授已实施；视图、其他权限及完整授权仍未完成。

后续视图 SELECT 的有限转授已由 [ADR 0075](0075-view-select-grant-option.md)实施；本记录其余内容保留当时的实验结果。

固定 MO 的[转授权限映射](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L8136-L8148)对每种表权限分别判断转授选项、表 ALL 或所有权。[PostgreSQL GRANT](https://www.postgresql.org/docs/18/sql-grant.html)将转授选项附属于每项权限；[MySQL GRANT](https://dev.mysql.com/doc/refman/8.4/en/grant.html)则在作用域上共享选项，不能直接照搬。复用现有 redb、角色继承与表授权事务，不引入额外权限引擎。

隔离 MO 4.2.8/JDBC 40 步实验确认权限、转授选项和目标作用域必须同时覆盖；普通继承角色可传递转授，混合权限缺少其中一项时整句失败，上游撤权不级联撤销已转授的权限。额外 26 步覆盖跨继承角色组合、直接副角色开关、重新授予去掉选项，以及等价作用域写法的撤权差异。最终两组分别从 17 处差异降至 0、26 步无差异，均无未执行。只比较执行状态、首值、错误码与 SQLSTATE；未比较完整结果集、字段元数据和错误文本。镜像与固定源码是否同版 Unverified，不能替代原始 case。

普通表单项选项使用独立 redb 记录，与现有权限记录、批量授撤和角色/对象清理处于同一事务；启动检查选项必须有对应实际授权，损坏或孤儿记录拒绝。先前角色可取得不同权限的选项并组合转授，但不能扩大范围。对存在的角色首次写入支持的单项转授选项升级至 v43；真实 v42 数据读取、升级、重启、现有权限和授权保留，以及旧 v42 reader 拒读已验证。升级前须保留一致备份，不支持在线降级；无新增依赖或 ABI。

未修改的 `grant_privs_role.sql` 从 156/70/0/0 改善为 160/66/0/0；`role_inherited_table_view_wgo.sql` 从 21/5/0/0 改善为 24/2/0/0，均仍失败。视图独立的转授选项、普通角色撤权、public 自定义授权、INDEX/REFERENCE 和完整权限未完成。29 文件统计和第一差异见[原始回归](../mo-regression.md#单项表权限转授阶段复测)及[机器证据](../../experiments/results/2026-11-11-individual-grant-options-macos-arm64.json)。

混合权限、多个角色、存储升级提交前后注入错误及进程强杀通过；覆盖作用域、非级联撤权、跨租户、删表/库/角色/账号、重启、副角色和损坏/丢失/孤儿记录拒读。真实断电、满盘、大规模权限图、完整迁移回退和同负载资源对比未执行。
