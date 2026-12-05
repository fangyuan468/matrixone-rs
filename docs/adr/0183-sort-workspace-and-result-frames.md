# ADR 0183：排序工作集与结果单帧

- 日期：2026-12-06
- 状态：已实现。进程内 `Reply` 仍是整句结果；原生调用按帧读取。按批从归并拉行仍见 [ADR 0182](0182-vectorized-execution-engine.md)。

## 问题

`MAX_RESPONSE`（8 MiB）同时限制了无界 `ORDER BY` 的排序行、排序键、native JSON 和 MySQL 编码结果。超过就返回 1037 `result/sort exceeds 8 MiB`。MatrixOne 对同一条无界 `ORDER BY` 返回完整且顺序相同的结果。DuckDB 把排序工作集和客户端结果分开：内存不够就写已排序 run，再归并成批输出。

## 决策

三笔账，各算各的：

1. 单帧仍是 8 MiB。`execute` / `local_execute` 放不下时，`Reply.cursor = 1`，其余行留在该连接上；`fetch` 取下一帧。同一行放不进一帧仍是 1037 `serialized result exceeds 8 MiB`。进程内 `Session::execute` 继续返回完整 `Reply`。Go 在同一次 `callMu` 内收完帧再交给 MySQL 编码。编码结果不再按 8 MiB 合计拒绝。
2. 无界 SQL `ORDER BY` 使用语句级 `SpillBudget`。内存 run 128 MiB，spill 与聚合共用 256 MiB 上限，文件权限 `0o600`，析构删除并退账。比较用现有 `compare_sort_values`，同分按输入序号。记录编码复用聚合 run 的二进制格式，键放在 values 槽，不改成等值键比较。超限文案是 `external sort exceeds 256 MiB spill budget`，不置 `aggregate_spill_limit`。`LIMIT` 的 top-k 仍用原来的有界堆。主键顺序扫描不排序。
3. `SELECT DISTINCT` 仍用 4 MiB。单次 native 请求仍是 8 MiB。

主版本升到 15。14.x 网关会忽略 `cursor`，把第一帧当成完整结果。

语句结果在分帧前仍会组装在内存里。结果本身不能驻留内存时，再做 ADR 0182 的拉模式流式 ABI，不另做一套游标。

## 不做

不提高 8 MiB 当成结果上限。不把 MatrixOne 的 Scope、mpool、FileService 搬进来。不删 ProfitShape，也不把 22 条 TPC-H 记成向量执行已覆盖。
