# 0224 Session 的语句阶段和预处理入口

Session 保有单个事务状态及其权限、快照、写许可、行锁和语句检查点。语句外层统一完成结果记录、检查点、失败回滚、截止时间和致命错误清理。命令阶段先复查会话身份，再解析命令和收集 CTE 信息，按实际写目标或读取锁模式准入。读取派发借用会话当前读点。写入派发借用准入许可并交回需要在成功后应用的副作用。隐式锁读取的事务收尾先于命令成功状态更新。

SQL PREPARE 和 EXECUTE 从解析阶段交回命名操作。执行已保存 SQL 时进入共享命令阶段，并在返回后恢复当前库。保留已存在的 SQL PREPARE 选库语义、原生预处理调用约定和外层语句历史记录。SQL 模板的准备和运行各有自己的权限和快照检查。

对照固定 MO 的 [PREPARE/EXECUTE 派发](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go)。本机保留当前预处理信息和执行时重新核查权限的规则，使用内部阶段边界表达所有权。

## 原生写事务的回滚与写许可

服务端 RR 事务更新无主键表时可能需要从暂存写路径提升到原生事务。基线 `238ca9c6` 上，持有原生事务的另一连接断开后，即使未发布任何 SQL 写入，许可析构也会推进写世代。已有快照的连接因此在提升时误收 `1235/0A000`。显式回滚成功后的同一操作可继续。

Session 的事务模块同时负责显式回滚和断连时的原生回滚。先回收待发布的恢复对象，再中止原生事务。确认中止后标记写许可未发布，再由调用方释放许可及逻辑锁。中止失败保留许可的保守标记。显式回滚继续走事务收尾并处理会话临时表，连接销毁由临时工作区的所有者回收。真实提交及结果未知时的封锁仍遵循原规则。[服务 RR 原生提升](0203-service-repeatable-read.md) [写许可与写世代](0173-rocksdb-sql.md#锁许可释放与-si-冲突纪元候选)

固定 MO 在连接清理时向事务处理器发起完整回滚。DuckDB 的 ClientContext 析构复用活动事务的回滚入口。这两处支持把断连与显式命令的回滚交给同一事务所有者。mors 的原生提升仍使用本地写世代校验。两处上游源码只用来对照事务清理的所有权。[固定 MO 清理](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/routine.go#L431-L463) [DuckDB 析构](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/main/client_context.cpp#L155-L182)

## 用户变量赋值的语句暂存

Session 持有已发布的用户变量。普通 `SET @变量` 只暂存本条语句写入的名称和值。赋值按原顺序求值，表达式、直接复制和子查询都先读取本语句暂存的同名值，再查 Session。全部赋值完成后，以覆盖后的名称和值计算连接预算，通过才写回 Session。语句出错直接丢弃暂存。变量仍能读取当前事务视图，成功赋值的生命周期独立于事务回滚。其他语句继续读取已发布变量。

[固定 MO 的 SET 派发](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go#L828-L969)在连接上逐项设置变量。[DuckDB 的 SET VARIABLE 算子](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/execution/operator/helper/physical_set_variable.cpp#L31-L39)在单值求值成功后写连接配置。mors 保留多项赋值的整条语句原子性，因此先暂存变更并保留原预算检查时点。
