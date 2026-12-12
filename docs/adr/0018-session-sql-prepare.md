# ADR 0018：会话级 SQL 预处理子集

日期：2026-11-11。状态：local-alpha 中实施子集；完整 MO 预处理、权限和客户端兼容仍未完成。

## 参考与实验

[MySQL 8.0 PREPARE](https://dev.mysql.com/doc/refman/8.0/en/prepare.html) 和 [EXECUTE](https://dev.mysql.com/doc/refman/8.0/en/execute.html) 定义了会话内名称、参数与用户变量；连接结束释放，参数值与 SQL 源分开。固定 MO 的 [`doPrepareStmt`/`doPrepareString`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go#L1274) 和 [`SetPrepareStmt`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/session.go#L1142) 表明 MO 同时支持直接 SQL 与字符串形式，在构造成功后登记会话语句。原始 [`prepare.test`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/prepare/prepare.test#L430) 及其 result 覆盖准备后切换数据库的情况，预期语句仍访问准备时的库。

最小解析器实验显示：现有锁定的 [sqlparser 0.53.0](https://github.com/apache/datafusion-sqlparser-rs/blob/v0.53.0/src/parser/mod.rs) 可以解析 `EXECUTE ... USING`、`DEALLOCATE` 和本次使用的 `SET`，但不能解析 MySQL `PREPARE ... FROM`（其 PREPARE 路径要求另一方言的 `AS`）。复用现有 [tokenizer](https://github.com/apache/datafusion-sqlparser-rs/blob/v0.53.0/src/tokenizer.rs) 识别外壳和字符串，直接 SQL 按 token 源位置截取原始文本，避免重新格式化改变转义；内层 SQL 和参数继续使用现有内核解析、绑定与执行器。无需新依赖，也不把 SQL 解析复制到 Go 网关。固定上游原始用例的实测结果和未通过项见[回归记录](../mo-regression.md#sql-预处理子集阶段复测)。

## 现有决定与边界

- Go 仍拥有客户端协议与连接生命周期；每条 Go 连接对应的 Rust Session 存放其 SQL 预处理语句和用户变量。名称不区分 ASCII 大小写，支持字符串、单个文本用户变量或 MO 的直接 SQL 源、`EXECUTE ... USING @var`、`DEALLOCATE PREPARE` 及部分 `SET @var=...`；断连释放，会话间不共享。变量源在准备时取值一次，保存原文；参数传入现有 `Cell` 绑定路径，不拼接进 SQL。变量不随事务提交或回滚而清除。
- 语句保存原文、参数数目和准备时所选库，执行时用保存的库并在成功或返回错误后恢复当前库。当前编译器在每次执行时重新解析/绑定，不声称实现 MO 的计划缓存和完整目录变更重绑定；不支持对 `USE`、`DROP DATABASE` 进行 SQL 预处理，以免上述临时选库改变会话语义。MO 的其他预处理语句和完整授权检查尚未完成。
- 源构造和现有准备路径成功后才替换同名语句；构造失败时保留旧语句。这遵循上述 MO 代码路径中 `SetPrepareStmt` 的调用顺序，但认证失败后移除新语句等权限路径尚未接入；与 MySQL 文档中先删除旧语句的失败语义不同，不应声称完整 MySQL 行为相同。
- 暂定每会话至多 32 个 SQL 预处理语句，名称、源文本、准备时库合计至多 64 KiB；用户变量最多 128 个，名称和值合计至多 64 KiB。二进制协议预处理使用现有独立预算。这些只是逻辑内容限制，不含容器、临时解析或底层分配，也不是进程内存上限；固定限制和 MO 配置语义尚不兼容。没有修改 ABI、磁盘格式或新增生产依赖。
- 固定 MO 语法允许单个用户变量，`handlePrepareVar` 从会话取得值后断言为 Go string 并交给字符串准备路径；未设置变量的读取返回错误，但 NULL 和非文本的稳定错误契约未经实证。Rust 保守拒绝未设置、NULL、非文本、系统变量及混合尾部，不将数值转换为 SQL；不声称这些错误码与 MO 或 MySQL 相同。MySQL 对失败替换有不同语义，见上文。
- 复杂用户变量表达式及带引号的变量名、前置注释后的会话命令、全部类型/精度和 SQL 语句、语句级完整错误/字段契约仍受限。现阶段的浮点计算不提供精确 DECIMAL 语义。无法处理的表达式或语句应报错，不能视为已实现。

后续补齐原始用例时，应覆盖语句的失败/替换、目录变更、跨角色与权限撤销后的执行、断连资源释放，并解决 SQL 与二进制预处理在绑定、元数据与资源预算上的一致性。任何缓存优化须同时验证权限、租户、对象版本和事务快照，不能只按语句文本复用计划。

## SET 标量子查询的求值边界（2026-12-10）

固定 MO `pkg/frontend/mysql_cmd_executor.go:872–878` 经 `pkg/frontend/util.go:195–245` 在原会话执行赋值表达式，行为由[真实客户端和 DML 原件](../../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#暂存写集合版本索引)对照。会话内用户赋值和现有 `wait_timeout`、`interactive_timeout`、`sql_mode` 赋值共用表达式读取。复用普通查询的 AST 关系重写、虚拟 `DUAL` 源、非锁定读校验和标量子查询执行器。变量值在求值上下文传递；保持赋值顺序、失败时变量原值以及各系统变量的转换限制。多项用户赋值共享原会话读视图，各表达式独立绑定，避免在变量值变化后复用旧的子查询结果。读取继续校验租户、逐表授权、取消和预算。

固定 MO 可对多列取首值、执行嵌套锁定读，以及在 `BEGIN; UPDATE; SET @v=(SELECT …)` 中隐式提交既有写入；角色规则探针也观察到固定 MO `SELECT` 应用行过滤、同源 `SET` 返回被过滤的行。本批保留候选已有的单列规则、嵌套锁限制、角色过滤和显式事务回滚；各差异独立留账。既有嵌套 CTE 和历史读取限制仍适用。该决定保持 Go 网关、原生接口、持久格式和事务发布边界。

2026-12-12 实测固定 MO 的 SQL PREPARE 和 COM_STMT_EXECUTE 建库均在 dat_createsql 中记录空字符串。网关向内核标明二进制预处理执行，ABI 15.3 的 execute 请求新增可选 prepared_execution，缺省沿用文本执行。库目录的持久化规则见 [ADR 0071](0071-relation-catalog.md)。
