# ADR 0051：事务内截表和自增重置

日期：2026-11-11。状态：有限切片已实施。

本文关于截表扫描预算的描述是初始实现的历史限制，范围清理的后续调整见 [ADR 0114](0114-range-cleanup.md)。

固定 MO [截表权限](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6411)允许单独 TRUNCATE、表 ALL 或表所有权，[规划器](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_ddl.go#L3789)还有视图、外键和索引等检查。行业参考：[MySQL TRUNCATE](https://dev.mysql.com/doc/refman/8.4/en/truncate-table.html)隐式提交并重置自增，而 [PostgreSQL TRUNCATE](https://www.postgresql.org/docs/current/sql-truncate.htm)可回滚并提供可选的序列重启。两者不能直接代替 MO 实际语义，不引入新的存储或事务组件。

隔离 MO 4.2.8 JDBC 实验表明：DELETE 不能执行 TRUNCATE；表 ALL 和表所有者可以；其他角色已获 SELECT 不受截表影响；事务内截表可以回滚；表创建时自增起点为 7，截表后首次生成值为 1。镜像和源码是否同版 Unverified；对照只取查询首行首列、执行状态与错误码/SQLSTATE，不代替原 case。第一次实验批量建用户语法被 MO 拒绝，导致连接未执行；改成两条建用户语句后重跑，不将首次失败算作通过。

本阶段仅支持普通已实现表的单表 `TRUNCATE [TABLE]`，通过现有 SQL parser、表所有权和表 ALL 判权；单独 `GRANT TRUNCATE` 以及视图、外键、索引和完整关联语义仍缺失。表定义、所有权及授权保留，删除的行和目录元数据更新属于同一 redb 写事务。自增表先通过现有自主序列分配创建从 1 起步的新序列对象，再在同一主事务更新目录指针和删除行；回滚、崩溃前的未提交主事务仍指向旧序列，可能留下不可达序列对象，复用原有不重用 ID 规则。无新增格式或 ABI；序列 sidecar 与主库必须一起备份。截表沿用现有受限扫描预算与取消规则：所有行和错误检查须在首次主库变更前完成，开始变更后须完成主事务动作；实际断电、满盘及大表仍未验证。

最终二进制的 45 步隔离对照无差异、无未执行；查询只比较首行首列，且不比较完整结果集。主事务提交前、提交后及序列/行更新检查点的故障注入和进程强杀通过，包含显式事务内故障；真实 v27 进程写入旧数据后，由新版截表并重置自增，再由旧版读写，最后新版读回通过。该实验不代表新 v28 授权数据可降级，真实 v27 仍拒读 v28。原始 case 全部仍失败，细节见[回归记录](../mo-regression.md#事务截表阶段复测)。

后续的单项截表权限授撤见 [ADR 0073](0073-truncate-privilege.md)；单项转授及其他完整截表语义仍待实现。
