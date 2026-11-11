# ADR 0081：会话系统设置的有界值子集

日期：2026-11-12。状态：本分支实施中，尚未主线集成。

固定 MO 源码的 `pkg/frontend/variables.go` 定义变量作用域、类型、默认值与转换；`pkg/frontend/types.go` 的 `SetSessionSysVar` 维护每会话副本，`pkg/frontend/mysql_cmd_executor.go` 的 `doSetVar` 对 `DEFAULT` 使用定义默认值。`pkg/fulltext/fulltext.go:GetScoreAlgo` 和 `pkg/sql/plan/apply_indices_ivfflat.go` 分别消费全文算法和探针数。MySQL 对照见 <https://dev.mysql.com/doc/refman/8.4/en/using-system-variables.html>。当前引擎的全文、向量索引、外键和 hint 重写未实现，设置本身不会实现这些能力，相关操作继续拒绝；不能据设置成功宣称这些功能可用。

固定版本 `mysql_sql.y` 把未加引号的 `TRUE` 解析为布尔常量，`pkg/sql/plan/base_binder.go` 保持布尔类型，`pkg/frontend/util.go:getValueFromVector` 返回布尔值，`doSetVar` 将该 `true` 值按 `DEFAULT` 处理；带引号的 `'TRUE'` 是字符串，交给变量类型转换。这里遵循该源码路径，实际固定版本 MO 的运行时差分尚未单独执行。

允许的子集使用现有每会话 `user_variables` 容器，以不以 `@` 开头的私有前缀与 SQL 用户变量区分；字符串最多 4096 字节，与现有用户变量预算分别计算。每连接隔离；会话变量不由事务回滚。会话执行入口将支持的 SELECT 变量读取转换成现有位置参数，保持原有参数顺序，变量内容不进入 SQL 文本；只有原 AST 重新解析完全相等才执行，带注释或不能安全往返的查询明确拒绝。隔离实验使用 `sqlparser` 0.53.0：直接输出含反斜线的字符串改变数据；参数绑定与顺序检查通过，故不使用字符串插值。查询仍经过已有编译、快照和授权路径。准备语句、全局变量和持久化、SET 表达式/多赋值等暂不支持，不通过默认值伪装成全局状态。只覆盖明确登记的系统设置，时区、SQL mode、保存查询结果以及涉及已支持行为的其他变量需各自实现真实消费者后再扩展。`enable_remap_hint` 会改变现有 SELECT 的语义，而当前引擎会忽略提示，因此候选实验后撤回该设置的支持；需先实现提示语义或可靠拒绝提示，不能只存储开关。

该命名空间是为不竞争 `engine.rs` 和 `types.rs` 的临时协作边界，不是长期数据模型。主线串行集成时应与其会话字段改动统一，并保留当前隔离、资源预算和绑定边界；不更改 ABI、磁盘格式、现有容器或认证配置。
