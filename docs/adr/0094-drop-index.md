# ADR 0094：事务性删除有限二级索引

本文关于显式事务 DDL 的拒绝及索引清理预算是本 ADR 初始实现时的历史限制，后续调整分别见 [ADR 0095](0095-explicit-transaction-ddl.md) 和 [ADR 0114](0114-range-cleanup.md)。

## 决定

支持 `DROP INDEX [IF EXISTS] name ON [database.]table` 删除现有普通或唯一二级索引。复用已存在的 redb 索引键编码、有限扫描和事务：先读取并有界准备目标索引键及新 schema，再在同一个写事务内删除条目和目录定义。取消、超限和缺失索引错误发生在首次修改之前；存储错误使事务作废。其他索引、行与主键不受影响，删除唯一索引后不再检查该索引。已有 v58 格式不降级，无新增持久格式。

沿用建索引的系统管理员、表 ALL 和表 OWNERSHIP 授权；单项 INDEX 权限仍未实现。`autocommit=0` 事务可回滚；autocommit 开启时显式事务中的 DDL 仍按已有规则拒绝。PRIMARY 不是此接口可删除的二级索引。索引键清理沿用 16 MiB/10 万条上限，超限时拒绝而不留下部分修改。不支持多语句、可执行注释或额外子句。DROP/ALTER 其他索引语法和完整权限、并发及事务语义仍属缺口。

故障注入及进程强杀覆盖条目、目录、提交前后和关闭自动提交时的中断；重启后核对原行、约束及索引重建。真实断电、满盘和完整迁移回退未验证。

## 参考与取舍

- 固定 MO 源码 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/dialect/mysql/mysql_sql.y::drop_index_stmt` 定义 `IF EXISTS`、索引名和目标表；`pkg/sql/plan/build_ddl.go::buildDropIndex` 查目标及索引；`pkg/frontend/authenticate.go` 列出 INDEX、表 ALL、OWNERSHIP。继续使用 sqlparser 0.53 的分词器和解析器严格识别缺失的 MySQL 语法，并复用现有 redb owner；不照搬 MO 的物理索引表，也不扩大尚不支持的单项 INDEX 授权。
- 独立无挂载 MO 4.2.8 / Connector-J 的 40 步中 32 步完全一致：缺失及 PRIMARY 返回 20101、`IF EXISTS` 成功、删除唯一索引后重复值可插入、表 ALL 可删除；MO 的 BEGIN 和 `autocommit=0` 中删除均可回滚。差异包括本项目不支持 BEGIN 中 DDL、多语句、部分错误文本和 SHOW INDEX 行顺序。镜像与固定源码是否同版 **Unverified**；完整输入、输出及二进制/镜像摘要见[机器证据](../../compatibility/results/2026-11-12-drop-index-probe-macos-arm64.json)，探针不代替官方原 case。
