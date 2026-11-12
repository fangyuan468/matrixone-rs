# ADR 0093：对已有行事务性创建有限索引

本文关于显式事务 DDL 的拒绝是本 ADR 初始实现时的历史限制，后续调整见 [ADR 0095](0095-explicit-transaction-ddl.md)。

## 决定

复用建表索引的 schema 定义、类型限制和条目编码，实现 `CREATE [UNIQUE] INDEX name ON table (columns)`。在已有 redb 写事务中，先有界扫描并完整检查待建索引；重复值、取消或资源超限时不修改目录、格式和条目。校验成功后，在同一事务内初始化索引格式、写回填条目和 schema；同事务后续 DML 维护新索引，回滚不留下条目。采用现有 v58 格式；首次有效索引升级后旧读取器拒读，失败及回滚不升级。

系统管理员、表 ALL 或表 OWNERSHIP 可以创建；不把数据库 ALTER TABLE、表 SELECT 等权限当作 INDEX。独立 INDEX 授撤和其授权语义留作后续缺口，不通过扩大权限代替。依照现有事务约束，autocommit 关闭的事务支持回滚；autocommit 开启的显式事务 DDL 仍拒绝。只支持建表索引已支持的列类型与最多 16 个索引/16 列；前缀、表达式、索引类型和选项、ALTER/DROP INDEX、优化器使用以及完整错误契约均未实现。

首次在旧格式上成功提交索引升级到现有 v58，已有 v58 数据不再升级；升级不可逆，旧读取器拒读。故障注入与进程强杀覆盖格式/条目/目录写入及提交前后，恢复后校验原行、格式和唯一约束；失败、回滚及提交前强杀不留下索引或格式升级。真实断电、满盘及完整迁移回退未验证。

## 参考与取舍

- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/build_ddl.go::buildCreateIndex` 检查目标、重名和列并复用建表索引定义；`pkg/frontend/authenticate.go` 的语句授权列出 INDEX、表 ALL 和 OWNERSHIP，计划提取另有 `PrivilegeTypeDropTable` 路径。继续复用 sqlparser 0.53 的 AST、现有 redb 索引 owner 和语句级预算；不引入依赖或照搬 MO 的物理索引表。
- 独立无挂载 MO 4.2.8 / Connector-J 的 47 步合成探针中 32 步输出一致：重复数据建唯一索引失败且无残留、NULL 可重复、成功后约束新写入；MO 的 BEGIN 中建索引可回滚，本实现仍拒绝该事务形态。测试角色的表 ALL 可建索引，但授予表、库通配符及全局 INDEX 后新旧连接仍被拒绝；本实现尚不支持单项 INDEX 授撤。其余差异包含 SHOW INDEX 行顺序和目标表不存在的错误文案。镜像与固定源码是否同版 **Unverified**，原因待进一步核实，不能据源码的单处判断声称授权差分已对齐。完整输入及输出、二进制/镜像摘要和 v57 旧读取器门禁见[机器证据](../../compatibility/results/2026-11-12-create-index-probe-macos-arm64.json)；隔离探针不代替官方原 case。
