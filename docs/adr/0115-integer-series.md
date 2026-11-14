# ADR 0115：有界整数 generate_series 来源

日期：2026-11-13。状态：整数子集已实施；十万行/16 MiB 预检和整批物化由 ADR 0120 接续替代，日期时间、随机表函数及原 case 的相关整数 CROSS APPLY 由 ADR 0121 接续。

## 决定

将非相关的整数 `generate_series` 接入既有查询来源：支持一至三个整数表达式、来源别名、限定列、过滤、聚合、嵌套查询、独立谓词子查询、普通表和其他整数系列的既有 JOIN，以及 `INSERT ... SELECT`。单参数起点为 1；省略步长时按起止方向选择 1 或 -1；方向不符返回空集，步长为 0 报错。结果列名为 `result`、类型为有符号 64 位整数。系列参数不接受相关列或子查询；其余查询表达式中的独立子查询仍走既有权限检查。

SQL 解析复用当前锁定的 sqlparser 0.53.0。系列作为无真实表对象的来源时，检查会话身份；JOIN 中的每个真实表仍独立鉴权，INSERT 的目标权限及原子写入沿用既有路径。准备时检查参数形态及可确定的类型，但不求占位符的值；实际执行时重新绑定并检查。持久视图中的表函数在创建时拒绝，避免写入当前存储读取器不能理解的视图定义。

为适配现有物化执行器，生成前使用 i128 计算长度并限制最多 100000 行，同时根据行对象的估算大小执行 16 MiB 扫描预算检查；生成过程中检查取消。JOIN 中间结果、查询结果和写入另有既有预算。该估算不是进程 RSS 的硬上限，查询即使只需较少行，也可能因完整系列超限而失败；没有流式扫描、spill 或大结果支持。日期时间系列、相关 APPLY、其他表函数、系列列别名及完整参数转换暂不支持。未改变存储格式、ABI 或依赖。

## 参考与取舍

- 固定 MO [`pkg/sql/plan/generate_series.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/generate_series.go) 的整数输出为 `result`/int64；[`pkg/sql/colexec/table_function/generate_series.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/table_function/generate_series.go) 的 `initStartAndEndNumNoTypeCheck` 和 `buildNextNumBatch` 确定起点、方向、NULL、步长与边界。这里使用长度预检和 checked_add 处理极值，未复制 MO 分布式执行器。
- 检查了本机 Cargo 源码中的 [DataFusion 46.0.1 `generate_series`](https://github.com/apache/datafusion/blob/46.0.1/datafusion/functions-table/src/generate_series.rs)：它的 `LazyBatchGenerator` 按批产出，适合作为未来流式执行的参考；但该版本的单参数起点是 0、NULL 生成空集、反向步长报错，与上述 MO 行为不同。当前查询器尚无 Arrow 批处理边界，因此未引入 DataFusion 或照搬其行为。
- 本仓库已有 `derived_query`、`join`、`query::select_rows` 和 `insert_select` 共同负责来源绑定、查询及事务；适配这些 owner，避免另建表函数执行框架。官方原始回归中 `generate_series` 文本与表函数拒绝共现于 101 份文件，但文本、错误和连锁失败可能重叠，不能将其作为预期通过数。

## 验证与差异

定向 Rust 测试覆盖升降序、相反步长、整数极值、10 万行、预算拒绝、空值、参数、聚合、独立 JOIN、嵌套查询、INSERT 原子性及权限撤销；真实 MySQL 客户端还验证预处理返回列类型、参数与写入。官方原 `function/table_func_generate_series.test` 在该整数子集阶段的同一测试器和夹具下从 5 匹配/51 不一致变为 26/30，新增 21 次匹配、丢失 0 次，当时文件仍未通过。该阶段剩余差异包括通用 `CAST(... AS BIGINT)`、12 条日期时间系列、相关 APPLY、随机表函数以及使用 `REPEAT` 的 20 万行数据准备。行流与写入共同依赖由 ADR 0120 接续，本文件表函数块由 ADR 0121 接续；其他参数类型和错误文案仍未全面对齐。当前最终结果及执行口径见[官方回归记录](../mo-regression.md)。
