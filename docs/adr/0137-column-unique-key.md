# ADR 0137：列内 UNIQUE KEY 与自增列选项的共同解析

- 日期：2026-11-18
- 状态：Confirmed（有界共同语法；同一最终候选的集中验收见 `docs/mo-regression.md` 的 2026-11-18 记录及[机器审计](../../compatibility/results/2026-11-18-column-unique-key-final-audit-macos-arm64.json)）。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/dialect/mysql/mysql_sql.y::column_attribute_list` 可重复接受 `column_attribute_elem`，其中 `keys` 包含 `PRIMARY KEY`、`UNIQUE KEY`、`UNIQUE` 和 `KEY`，`AUTO_INCREMENT` 是独立列属性。因此 `UNIQUE KEY AUTO_INCREMENT` 与 `AUTO_INCREMENT UNIQUE KEY` 都进入同一列定义及索引语义，属性顺序不构成另一种存储机制。

锁定的 sqlparser 0.53 在默认列选项分支中消费 `PRIMARY KEY` 两个关键字，却只消费 `UNIQUE`。Rust 原有 token 规范化仅在 `UNIQUE KEY` 后紧跟逗号或右括号时删除 `KEY`，普通列内形式因此可用，而官方持久及临时自增表使用的 `UNIQUE KEY AUTO_INCREMENT` 仍以 1064 失败，后续插入、查询、重复键检查和 DROP 随之级联失败。

## 决策

`sql.rs` 的 `MoDialect` 覆写 sqlparser 的 `Dialect::parse_column_option` 扩展点。仅当前两个未加引号的关键字为 `UNIQUE KEY` 时消费二者，复用 parser 的 `parse_constraint_characteristics`，生成与 `UNIQUE` 完全相同的 `ColumnOption::Unique { is_primary: false, .. }`。其他列选项继续进入 sqlparser 默认分支，普通 `UNIQUE`、表级 `UNIQUE KEY` 和 ALTER 的既有 unnamed PRIMARY KEY token 适配保持原 owner。

删除 CREATE TABLE 中按后继逗号或右括号删除 `KEY` 的局部规范化，避免 dialect 与 token 修补分别接受不同属性顺序。canonical AST、SQL PREPARE、持久表和会话临时表均通过同一 dialect；不做 SQL 文本替换、官方案例名特判或新 AST 类型。

既有 Schema binder 已把该标准列选项转换成唯一索引定义，并独立保存 `AUTO_INCREMENT` 元数据。索引命名、SHOW INDEX/CREATE、INSERT/UPDATE 唯一性检查、1062 重复键、自治 `sequences.redb` 高水位、业务事务回滚和重开恢复全部复用原路径，本块不增加第二套索引或序号实现。

## 边界

接受普通及自增列的列内 `UNIQUE KEY`，包括两种自增属性顺序、持久及临时表、SQL PREPARE 写入和现有事务/恢复语义。表级约束、独立 CREATE/DROP INDEX、外键、FULLTEXT、分区、优化器索引选择及完整 AUTO_INCREMENT 不因此扩展；`auto_increment_offset`、ODKU 自增列更新和其他独立缺口保持原边界。

没有新增依赖、存储字段、存储格式、ABI、wire 或 spill；最大格式 v68，ABI 14，feature bits 31。现有 4 MiB 内部读/重塑预算和 16 MiB 写集边界不变。真实断电、满盘及跨进程恢复不由本块声明验证。

## 最终验收

同一冻结二进制 SHA256 `5678368e9e9d9a1cb88e02132ea60887973b0278ea231c065b1cc0c642409140` 串行回放五份未改官方原文件。`auto_increment/auto_increment.sql` 从同 HEAD 基线的 **267 成功/54 失败** 变为 **287/34**，恰好新增持久及临时 `auto_increment05` 的 **20** 条成功，旧成功丢失、新增失败及共同错误块变化均为 **0**。`auto_increment/auto_increment_columns.sql` 保持 **265/21**，索引元数据 **89/0**、ODKU edge **66/0**、事务 PREPARE **101/0** 严格完整通过，后四份 success/error 与基线逐字一致。五份均 0 官方忽略、0 异常、0 未执行、0 基础设施诊断。

最终 15 个 Rust 集中目标 **72 通过/0 失败/3 个既有旧 reader 条件忽略**，其中 `create_index` **4/4**。release build、扩大全目标 Clippy、格式、18 项脚本单测、inventory 和 diff check 通过。两份 AUTO_INCREMENT 文件仍保留 **34** 和 **21** 条独立失败，`selected_official_files_accepted=false`；聚合 make check、1009、workspace 全量测试、全量 Go race/vet 和 make experiments 未运行。逐行证据见 [MO 回归记录](../mo-regression.md#2026-11-18-列内-unique-key-与自增列选项的共同解析)。
