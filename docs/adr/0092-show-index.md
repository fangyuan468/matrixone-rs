# ADR 0092：从真实目录展示有限索引

## 决定

为已支持的普通表和视图增加 `SHOW INDEX|INDEXES|KEYS FROM|IN table`，允许 `db.table`、尾随 `FROM|IN db` 和反引号标识符。结果从当前租户、当前事务的真实 schema 投影：已存普通/唯一二级索引按列展开，单列主键最后展示；无索引表和视图返回空结果。普通和服务端预处理均返回 16 列；已支持索引的 `Sub_part`、`Packed` 是字符串 `NULL`，不是 SQL NULL。普通角色不要求表 SELECT，仍检查会话角色有效性和租户边界。

该子集不改变存储格式、索引条目或 ABI。`WHERE` 等过滤、完整索引类型/注释、虚拟系统表的索引目录和全部错误文本仍未实现；不支持的语法必须报错。目录仍把标识符标准化为小写，排序和大小写与所有 MO 版本是否一致尚未验证。独立索引 DDL、INDEX 权限和索引优化器仍是单独缺口。

## 参考与取舍

- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/build_show.go::buildShowIndex` 从 `mo_indexes` 和 `mo_columns` 生成 16 列及常量；`pkg/frontend/authenticate.go` 将 `tree.ShowIndex` 列为无需对象权限的语句。已有 redb schema 是本项目实际索引定义的 owner，因此直接投影现有事务视图，不伪造尚未完整实现的系统索引表，也不照搬 MO 物理表。
- 继续复用 sqlparser 0.53 的 MySQL 词法器和标识符解析；其 `parser/mod.rs::parse_identifiers` 对 `ShowVariable` 丢弃非单词 token，不能据此判断索引语句的完整性。本实现对该语句严格检查剩余 token，拒绝未实现的过滤、其他尾随子句、多语句及可执行注释。关键字策略根据固定 MO `pkg/sql/parsers/dialect/mysql/keywords.go` 和 `mysql_sql.y` 的 `non_reserved_keyword`/`not_keyword` 产生式适配；参考源码版权所有 Matrix Origin，Apache-2.0 许可。该固定词表与未来上游版本可能不同。
- 独立无挂载 MO 4.2.8 容器与 Connector/J 8.0.15 的 37 步合成探针覆盖复合索引、主键、空表、视图、反引号、两种库名写法、预处理、非法尾随子句、过滤和无 SELECT 权限的角色，24 步完全一致；不同步骤包含过滤、独立索引 DDL、系统表索引及部分错误文本。`Non_unique`、`Cardinality` 为有符号 BIGINT，`Seq_in_index` 为无符号 INT，普通执行、预处理和行值另有真实 wire 测试。参考语句的完整输入、结果、二进制和镜像摘要见[差分证据](../../compatibility/results/2026-11-12-show-index-probe-macos-arm64.json)。镜像与固定源码是否同版 **Unverified**。补充探针不能代替官方原 case。
