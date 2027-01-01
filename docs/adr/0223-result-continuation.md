# 0223 原生行结果的内存所有权与续批

原生桥接的列批与物化行共用 128 MiB 待取内存配额。内核的原生查询生产者在复制列批中的值时保留行结果预留。恢复 typed 前缀时，源帧在解码完成前保持预留，目标行在分配及复制时预留。内核只跟踪结果内存，桥接仍决定协议、帧和发布时点。保留严格 typed 的尾帧溢写条件和全局溢写限制。

JSON 帧在第一次响应前按原生信封和完整行预检大小。游标只前移，待取行仍由同一份预留保护。Fetch 只处理下一帧。类型允许但走过物化行的 typed 结果沿用首帧前的验证。执行、取消、续取和关闭沿用已有句柄与错误码。

保留 Go 物化接口。MySQL 网关的多帧 JSON 执行分帧解码、单次编码，并将已验证的 MySQL 行包暂存在连接所持的临时文件。发首帧前完成所有行编码，避免晚到的类型、宽度和编码错误发布部分结果。回放期间只持有当前行，连接关闭和取消按请求生命周期清理文件。网关暂存使用独立的 256 MiB 进程配额，写入前预留，文件关闭后退还。该配额覆盖脱离原生游标后仍在向慢连接发送的结果，超额在首帧前返回 1037/HY001。Rust 执行与严格 typed 尾帧仍使用原有执行溢写配置和配额。

固定 MO 的 [MySQL 命令执行](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go) 与[结果集编码](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/resultset.go)区分执行与协议输出。本机保留现有首帧保护，所以协议暂存只发生在已执行完毕的结果上。

## JSON 文本行编码

Go 网关验证文本与列类型并解码 JSON 字符串后，复用列批行包使用的长度编码，将文本直接追加到所属 MySQL 行包。多帧 JSON 仍需在发送字段之前编码和暂存全部行包。原生续批、网关暂存和对客户端发送的生命周期各自沿用上文的所有权与配额。

固定 MO 的文本和二进制行编码也把长度和值直接追加到当前包。它的行编码可以从同一进程的列向量取值。DuckDB 的结果格式要求在流水线复用列缓冲前复制需要保留的数据。mors 在已经解码的 Go 值上复用长度编码，并将独立行包交给现有暂存层。[MO 长度编码](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_protocol.go#L1315-L1344) · [DuckDB ResultFormat](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/include/duckdb/main/result_format.hpp#L48-L55)

## Go 会话清理

Go 会话在执行锁内负责严格列批、自适应列批和 JSON 结果的消费。退出时先停止并等待本次请求的取消观察器，消费未成功完成时由同一位置调用 `reset_cancel` 丢弃 Rust 待取帧，再释放执行锁。回调发生 panic 时也执行清理，原 panic 继续传播。严格列批保留返回前的上下文取消检查，JSON 和自适应入口仍以原生结果确定成功，保留已成功提交语句的返回状态。

固定 MO 在同进程转换结果时用 defer 关闭批次列视图。DuckDB 在持有上下文锁时清理异常退出的活动结果。mors 的执行结果已经跨越 C ABI，Go 会话因此在结束消费时通知 Rust 释放待取资源，事务由 Rust 内核管理。[MO 批次列视图](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_protocol.go#L402-L428) · [DuckDB 异常清理](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/main/query_result.cpp#L428-L463)
