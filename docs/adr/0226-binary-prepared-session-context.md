# 0226 二进制预处理的会话绑定上下文

2026-12-31 · 基线 `9c06078c`

## 问题

同一连接可在两个库准备相同 SQL。若只把 SQL 传给执行时的会话，切库后原语句可能读写另一个库的同名表。

## 决定

Go 的 `PrepareWithID` 为每个会话分配非零 ID，网关把 ID 与协议句柄关联，保留参数编码和列定义。准备成功后 Rust `Session` 按 ID 保存源 SQL 和准备时的默认库。每个会话最多登记 32 个二进制语句。关闭语句通过 `release_prepared` 释放登记，断开时由会话回收。

执行时 Rust 核对 ID 和源 SQL，在准备时的默认库下进入[共用语句阶段](0224-session-statement-stages.md)，重新绑定、检查对象和权限，并使用当前事务的快照与锁。正常返回或报错后都恢复连接选中的库。显式库名仍由 SQL 指定。准备时的执行计划、权限和快照不跨次复用。

2027-01-01 补充：SQL PREPARE 与二进制 COM_STMT_PREPARE 共用 `prepare=true` 的命令准入。`USE` 和 `DROP DATABASE` 在准备期统一返回 `1235/0A000`，不会登记句柄、切换会话库或产生目录副作用。普通执行仍沿原命令路径完成选库和删库，执行期权限、对象重查、事务快照和失败后的连接复用保持在共用阶段内。

## 依据与边界

固定 MO 的 [doPrepareStmt](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go#L1274) 将预处理语句登记到会话。mors 按命名 SQL 预处理的选库规则处理二进制句柄，保留原生调用方省略 ID 的旧入口。JSON 请求扩展见[原生接口](../native-api.md)，C ABI 仍为 15.3。句柄不跨连接共享，也不持久化。

## 执行时借用模板

命名和二进制句柄都持有会话内的不可变模板，把源 SQL 与准备库作为一个对象保存。参数个数或二进制源文本检查通过后，执行只增加这个对象的引用计数。登记继续采用各自的配额，释放句柄或会话即释放其所有权。准备库作用域共用进入和恢复逻辑。命名执行在语句内部进入该作用域，二进制执行在进入语句外层之前选库，保持既有结果记录时点。

DuckDB 的 [ClientData](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/include/duckdb/main/client_data.hpp#L37) 把预处理数据按共享所有权保存在会话内。mors 仅共享模板文本和准备库，每次执行继续从当前事务视图绑定并检查权限。
