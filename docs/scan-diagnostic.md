# 扫描诊断

内核里的 W4 扫描、CTE、JOIN 和执行路由诊断已经删除。

不再读取 `MORS_SCAN_DIAGNOSTIC`、`MORS_CTE_TELEMETRY`、`MORS_JOIN_EVENTS`、`MORS_JOIN_DIAG`、`MORS_BATCH_TELEMETRY`、`MORS_BATCH_OPERATOR_TRACE`、`MORS_JOIN_BUILD_BYTES`、`MORS_EXEC_ROUTE_TRACE`。这些开关不再产生 `mors_scan`、`mors_cte`、`mors_join` 或 `mors_exec` 事件。SQL 结果不因删除这些诊断而改变。

`MORS_EXEC_ENGINE=legacy|auto|vector` 仍是执行路由配置。Hash Join 构建上限仍是代码里的 128 MiB；测试用进程内 `TEST_JOIN_BUILD_LIMIT` 收紧，不再解析 `MORS_JOIN_BUILD_BYTES`。

历史变更记录里的诊断描述保留原样，不能当作现行合同。
