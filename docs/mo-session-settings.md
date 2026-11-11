# 会话系统设置子集与原 case 验证

本功能在 `cj/full-case-attribution` 开发，尚未被主线集成。它实现八项会话设置的有限赋值和读取；全文、向量索引、外键及其完整行为仍未实现。[ADR 0081](adr/0081-session-setting-values.md)记录设计和源码参考；[机器证据](../compatibility/results/2026-11-12-session-settings-macos-arm64.json)保留逐文件输入、运行结果、首差和报告哈希。

## 路径选择

**Confirmed：** 对[去重总账](mo-case-ledger.md)中 167 份 `parser_error_observed` 失败文件，逐条读取选中首差并核对 SQL、期望、实际值及来源文件的 SHA-256。按实际首条语句拆分，`DATA BRANCH` 有 20 份，`CREATE/DROP SNAPSHOT` 有 27 份，`CREATE TABLE` 有 34 份但并非同一语法：列级 `UNIQUE KEY` 7、`PARTITION` 7、外键名 4、`CLUSTER BY` 4、向量索引 3、带精度浮点 2、有符号类型 2、其他 5。另有 `CREATE PUBLICATION` 11、`CREATE EXTERNAL TABLE` 10、`CREATE INDEX` 7；其余分散。数字是互斥首差语句形状，不是可修复或可通过文件数。

对照固定 MO 的 `pkg/sql/parsers/dialect/mysql/mysql_sql_test.go`、`pkg/frontend/data_branch.go` 与 `pkg/frontend/snapshot.go`，数据分支和命名快照需要真实历史、权限和事务语义；本项目 [schema](../crates/kernel/src/schema.rs) 对非主键约束明确拒绝。最大的真实能力块不能只增加语法，且需要主线拥有的内核文件，因此本轮转向系统变量；没有碰标量函数、窄整数或列类型存储。43 份系统变量赋值首差中，24 份涉及本次登记的设置；其余涉及时区、SQL mode、保存查询结果或提示等其他能力，未按一个补丁归因。

## 实施范围

| 设置 | 会话默认值 | 允许的值子集 |
| --- | --- | --- |
| `foreign_key_checks` | 1 | 布尔值 |
| `experimental_fulltext_index`、`experimental_hnsw_index`、`experimental_ivf_index`、`ivf_preload_entries`、`fulltext_bloom_filter_pushdown` | 0 | 布尔值 |
| `probe_limit` | 5 | 1–80000 的整数 |
| `ft_relevancy_algorithm` | `TF-IDF` | 最多 4096 字节的字符串 |

支持单项 `SET [SESSION/LOCAL]` 或 `SET @@[session./local.]` 的简单字面值及 `DEFAULT`，区分连接、允许事务回滚后保持设置；SELECT 的有限变量表达式通过现有位置参数和查询路径读取。按固定 MO 的源码路径，未加引号的 `TRUE` 按 `DEFAULT` 处理，字符串 `'TRUE'` 则转换为真；实际固定版本 MO 的运行时差分尚未单独执行。全局作用域、预处理设置、带注释的设置查询、多项赋值和复杂 SET 表达式明确拒绝；受限查询的列标签和元数据尚未做完整 MO 差分。当前相关外键约束和全文/HNSW/IVF 索引操作仍拒绝，不能由赋值成功推断这些功能可用。`enable_remap_hint` 会影响已有 SELECT 的提示语义，最终版本仍拒绝它，而不是只保存开关。

实施前在本机私有临时目录用相同版本 `sqlparser` 做了代码实验：赋值 token、两会话独立值、参数次序和包含引号、反斜线的输入均通过；直接把 AST 还原成 SQL 时反斜线可能改变，因此采用绑定并对 AST 往返相等性设防。实验源位于 `/private/tmp/cj-full-case-attribution-lab/src/main.rs`，SHA-256 为 `16b0ae3cb7a851505358d50b9d43580c41c7008ab2cf8dc055b9c28524b42f73`；临时文件可能清理，仓库内定向测试覆盖同一边界。

## 官方原文件与守护

2026-11-12 macOS arm64，MO 固定 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`，mo-tester `309a0ca650e0c55e90292767fd61e4976818d66d`，仅含既有 metadata 宽度修复补丁。原始 case/result 未修改，每份输入均与总账哈希一致。每文件单独的新引擎、官方测试器与合成夹具，`--jobs 1`、`127.0.0.1:55220`，元数据比较保持启用并服从上游忽略标记；这不是共享上下文的全量运行。

| 互斥文件类别 | 文件数 |
| --- | ---: |
| 完整通过 | 16 |
| 已比较部分匹配、含上游忽略 | 3 |
| 不一致 | 19 |
| 整文件上游忽略 | 0 |
| 异常 | 1 |
| 文件级未执行 | 0 |
| 预备/清理或其他基础设施错误 | 0 |

这 39 份包含总账的 19 份守护文件：16 份仍完整通过，另 3 份只守护已比较的范围，忽略数没有增加。其余 20 份均未完整通过：19 份不一致，`pessimistic_transaction/vector/vector_hnsw.sql` 有 13 匹配、74 不一致、21 上游忽略、45 异常。该文件错误日志中 45 条为测试器取不到有效连接，不当成 45 个独立缺陷或通过。

20 份相关文件均以基线二进制和最终二进制分别运行，逐文件比较 `success.txt` 的 SQL 多重集：新增 65 次匹配、减少 0 次；新增项全部是 `SET` 语句，不能据此推断完整功能通过。例子：`foreign_key/fk_foreign_key_checks.sql` 由 31/66/0/0 变为 41/56/0/0，`vector/vector_ivf_pre_bloomfilter.sql` 由 7/26/0/0 变为 17/16/0/0（顺序为匹配/不一致/忽略/异常），两份仍失败。39 份合计 893/1365/45/45 为测试器语句记录，包含上游忽略和连接异常，只用于该次局部运行，不作为全量覆盖率。

24 份相关首差中选跑 18 份，另包含一个 hint 文件和一个异常的 HNSW 文件；6 份克隆或异步文件没有在此轮选择，名单见机器证据，不是已通过。该回归命令因 19 份不一致及 1 份异常返回 1，是预期的非通过状态。回归脚本对任何未完整通过的文件或守护退化均返回 1；含上游忽略的文件即使守护范围未退化，也不算完整通过。原始结果位于本树 `target/mo-regression/cj-settings-{before,before-extra,verified}-20261112*`，机器证据包含各报告、错误、成功和日志的哈希；前后结果按同一文件配对，不与 1009 份总账相加。

最终二进制 SHA-256 为 `fc3bc4884c9789bbe0b620c8ddc25b212b9f0ed2a4dfcb1d61d0519df36598c0`。定向 Rust 测试及原有 SQL PREPARE 测试共 6 项、Rust fmt、内核 Clippy、回归分类与退出状态脚本 4 项测试通过。补充 Connector/J 实测两个独立连接的默认值、赋值、回滚、字符串保真和全局/服务器预处理拒绝通过；该探针不替代官方原 case。按并行协作资源限制未运行完整 `make check`、`make experiments` 或全量 1009 份。

## 主线集成边界

已验证代码提交：`1a55992a574e862d62459a3108999510c4378f5c`，基于总账提交 `3d11fac2110fae21882c262a1ebc2e590334177b`。上述官方回归使用该提交的内核代码构建的二进制；回归后只收紧了脚本对含忽略结果的退出码并补充单测，既有 39 份的分类和退出码不变。

代码边界是 `crates/kernel/src/engine/session_vars.rs`、`session_prepare.rs` 与新测试 `crates/kernel/tests/session_setting_values.rs`；回归与探针为新建的 `scripts/cj_session_setting_regression.py`、`scripts/test_cj_session_setting_regression.py`、`scripts/CjSessionSettingProbe.java`。另有本说明、ADR、机器证据、兼容矩阵、代码清单和变更记录。没有改动用户列出的主线/A 禁止文件，也没有集成到主线。

等主线当前轮结束后，由主线根据实际代码合并会话字段和设置分发，人工合并 `CHANGELOG.md`、兼容矩阵及代码清单；保留用户变量和设置各自资源预算、跨连接隔离、注释/AST/参数安全拒绝。然后串行复跑 19 份守护、相关原 case 及主线要求的完整守护回归；外键、全文、向量索引、hint 和全局设置必须各自实现真实消费者后才扩大声明。本证据只针对上述二进制及基线，不证明主线新提交或集成后的结果。
