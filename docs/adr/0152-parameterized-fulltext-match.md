# ADR 0152：参数化 FULLTEXT MATCH 的共同字面量绑定

- 日期：2026-11-19
- 状态：Confirmed（有界参数绑定机制；集中验收见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/dialect/mysql/mysql_sql.y:11051-11068` 将 MATCH search pattern 限定为 STRING，`pkg/sql/parsers/tree/expr.go:1901-1917` 拒绝空 pattern。`pkg/sql/plan/base_binder.go:1156-1171` 将已经形成的 pattern、mode 和 columns 绑定为 `fulltext_match`，执行继续由既有 FULLTEXT owner 负责。Matrixflow 的 GORM 参数插值在 SELECT 投影和 WHERE 中各提供一个关键词参数。

Rust 的统一 `Bind` 访客在执行前把普通 `Expr::Value(Value::Placeholder)` 替换为真实参数，但 sqlparser 0.53 的 `Expr::MatchAgainst` 把 search string 直接保存为 `Value`。该位置不会经过普通表达式占位符分支：准备期原先把它推定为 NULL 后被 FULLTEXT 校验拒绝，执行期则漏计并漏绑定该参数。

## 决策

在现有 `Bind::pre_visit_expr` 中显式识别 MATCH 的 `Value::Placeholder`。真实执行复用普通占位符绑定，再把得到的字面量写回 MATCH；准备期保留参数计数并使用非空字符串进行元数据推定，SQL PREPARE 的 EXECUTE 仍重新编译原 SQL。自动列名保留访客同样识别这个 Value 位置，使未命名投影的准备期标题继续显示 `?`。SELECT 投影、WHERE、布尔/自然语言修饰符、语句级统计缓存和 default/ngram 分词继续复用原 FULLTEXT 路径。

共用 `fulltext::search_string` 继续只接受单双引号字符串；NULL、数字及其他非字符串参数与对应字面量一样明确报错。空串按固定 MO 的 `FullTextMatchExpr::Valid` 返回 1064 `SQL syntax error: AGAINST('pattern') pattern is empty.`。非空但分词后没有有效 pattern 的输入仍走原有 empty-pattern 错误，不改变评分或三值行过滤。

本块没有第二套 FULLTEXT 执行器、按语句特例、依赖、存储字段、格式、ABI、wire 或 spill 变化；最大格式 v68，ABI 14，feature bits 31。预编译计划缓存、query expansion 和其他表达式位置的 search string 不在范围内。

## 聚焦验证

`fulltext.rs` 的集中测试使用 `semantic_model_source_document.go` 的 SELECT score + WHERE 双参数原形状，比较普通参数执行、SQL PREPARE/EXECUTE 与纯字面量语句的完整结果，并覆盖重复用户变量绑定、LIMIT 等相邻普通参数、空串、NULL 和非字符串错误。修复前测试在准备期得到 `MATCH AGAINST requires a string literal`；补充真实执行后继续暴露 `parameter count mismatch`，最终同一测试覆盖两处根因并通过。相邻 FULLTEXT、SQL PREPARE、表达式标签及 CREATE TABLE LIKE 测试保持串行回归。

最终四个集中目标共 **17 通过、0 失败、0 忽略**。同一冻结程序 SHA256 `ef99857222ef3a948617287fc9bebd39d016b1c8085faac4adbd821348a14053` 串行回放三份未改官方文件，丢失成功和新增错误行均为 **0**。`fulltext.sql` 新增第 **379** 行大插入成功，其依赖的第 **381** 行从空表计数变为既有 `query interrupted`；`fulltext1.sql` 与 `fulltext2.sql` 的成功和错误产物均与基线逐字一致。首份文件首轮因 6 秒客户端超时产生写事务级联，该轮未用于验收；空载复跑仍使用同一冻结程序，失败证据和选择理由均保留在[机器审计](../../compatibility/results/2026-11-19-parameterized-fulltext-match-final-audit-macos-arm64.json)。完整结果、构建和静态检查见 [MO 回归记录](../mo-regression.md#2026-11-19-参数化-fulltext-match-的共同字面量绑定)。
