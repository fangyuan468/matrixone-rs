# ADR 0113：事务内有界 INSERT ... SELECT

日期：2026-11-12。状态：已实施有界子集，完整兼容待继续；来源/写集字节边界由 ADR 0120 接续，仍保留转换行和序列化写集，未实现流式写集或 spill。

## 决定

让 INSERT 复用现有 SELECT 绑定及执行路径，并在目标写事务的同一租户视图中完整读取来源，再调用现有行转换、主键及二级索引写入路径。执行前分别检查目标 INSERT 和所有来源 SELECT 权限，预处理及实际执行均重新检查。先物化来源，确保从目标表自身读取时只看到本语句开始写入之前的行；列数即使在空结果时也要校验。保留现有查询结果 4 MiB 与写集 16 MiB 的逻辑预算和取消边界，不声称支持无限量数据或 spill。

只接受既有 SELECT 实现能验证的查询形态；CTE、UNION、表函数、INSERT IGNORE、ON DUPLICATE KEY UPDATE 等尚未实现的形态继续明确拒绝。时间、数值和其他赋值转换沿用现有目标列规则；完整类型隐式转换、并发隔离与大数据量行为仍待对齐。此阶段不修改存储格式、ABI 或外部依赖。

## 依据

- 固定 MO [`pkg/sql/plan/bind_insert.go::initInsertReplaceStmt`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/bind_insert.go#L1214) 将 VALUES 或 SELECT 绑定为来源，校验输出列数并按目标类型转换。适配本项目已有执行器和 redb 事务，避免复制其计划树。
- SQLite 的 [`lang_insert.html`](https://www.sqlite.org/lang_insert.html) 定义 INSERT SELECT 的列对应规则；本机 SQLite 内存库实验确认目标表自身来源只复制原有行、主键冲突保留原数据，空结果时错误列数仍被拒绝。MO 版本行为以官方原 case 和隔离参考为准。
- 上一版官方全量混合报告中，实际拒绝 `only INSERT VALUES is implemented` 有 1071 次、205 份文件；331 次提及 `generate_series`，234 次为目标表自身来源。文本类别可能重叠且可能受前置失败影响，不能按文件数预测新增通过数。

## 实测差异与限制

隔离 MO 4.2.8 / Connector-J 的 30 步探针中，旧版和本版分别有 21、9 步完整输出不同，涉及元数据、错误码、既有建库影响行数和未实现的 IGNORE；镜像与固定源码是否同版 **Unverified**。另一个 11 步探针覆盖显式事务内唯一索引冲突，失败语句没有留下部分写入；完整事务隔离及故障场景不由此证明。原始输入和逐步结果见[探针](../../compatibility/results/2026-11-13-insert-select-probe-macos-arm64.json)与[事务探针](../../compatibility/results/2026-11-13-insert-select-transaction-macos-arm64.json)。

该阶段的官方原 case 显示自读插入使表超过扫描预算后，`window/window.sql` 随后的 `DROP TABLE` 和 `DROP DATABASE` 均失败；删除路径的后续调整见 [ADR 0114](0114-range-cleanup.md)。单写者事务不能模拟 `optimistic/isolation_2.sql` 的并发重试，新成功的插入会改变后续读取。该阶段不能表述为无回退；完整证据和统计见[全量回归](../mo-regression.md#2026-11-13-insert-select-二进制全量与隔离复跑)。
