# ADR 0017：在协议库分配之前校验包长度

日期：2026-11-11。状态：已实施于 local-alpha；完整 MO 包大小语义仍未对齐。

现有每命令 128 KiB 输入预算只限制实际读取字节。锁定的 [go-mysql v1.16.0 `ReadPacketTo`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/packet/conn.go#L245) 在取得四字节头后先按声明长度扩容，再读取包体；只限制 socket 读取次数无法限制该分配。独立测试在真实网关上发送声明 8 MiB 但不发送包体，修改前无论认证前后均等待包体；修改后立即拒绝。Vitess v0.22.4 的 [`readEphemeralPacket`](https://github.com/vitessio/vitess/blob/v0.22.4/go/mysql/conn.go#L422) 也有先分配的路径，隔离实验在只发送包头后观测到堆增长超过 4 MiB；因此仅替换协议库不能解决这个边界。

保留现有 go-mysql 处理握手、命令与结果，在 Go 接入边界读取并核验未经压缩的 MySQL 包头，声明的包头加包体不得超过该命令剩余预算，之后才交给库。每连接多一个 4 KiB 缓冲，避免将每个包拆成两次 socket 读取；缓冲可预读后续帧，但每次只向协议库交付当前帧。连接关闭即释放；现有 socket 截止时间和连接上限不变。分片、空帧、流水线和真实客户端通过测试。TLS 与压缩当前均未协商，启用前必须重新处理相应分帧并验证预算，不能直接复用这个假设。

这不增加协议或存储依赖，不改变 ABI 和存储格式，也不将上限视为 MO 兼容。固定 MO 源码 [`variables.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/variables.go#L1070) 的动态 `max_allowed_packet` 默认 64 MiB，认证后由 [`mysql_protocol.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_protocol.go#L1616) 应用到连接；本地固定限制、过大包断连和其错误行为仍是兼容缺口。目标是未来按 MO 语义实现可配置预算及资源隔离，而非永久限制功能。

go-mysql 的 [`handleStmtSendLongData`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/stmt.go#L316) 在多个单独命令间累计参数，隔离 Vitess 实验也验证了同类现象。后续在同一帧边界读取命令及语句 ID，在交给协议库前按语句累计原始长参数字节；单条原始参数上限独立为 4 MiB，记录最多 32 个语句，与已有 prepared 语句个数限制一致。因协议库不公开语句表，未知语句或参数 ID 保守计费，异常客户端可能提前断连。成功执行、RESET、CLOSE 各自释放对应记录；执行失败保留计费，因为 go-mysql 此时仍持有参数。断连释放连接资源。真实客户端验证分片写入及读取、失败执行、多个语句、重置与关闭。

这是原始长参数的**逻辑预算**，最多 32 × 4 MiB；Go 切片容量、包缓冲池、参数绑定、其他命令及底层内存不包含在此数内。2026-11-20 真实 MOI fresh 在单个 prepared statement 中分 11 个 long data 命令发布约 100 KiB 的 Skill 文件，并在执行时断连；相同参数形状的真实驱动最小复现命中原 64 KiB native JSON 预算并返回 Error 1037，无法完成系统资源初始化。因此普通 SQL 文本与单 wire 命令分别调整为 4 MiB，native JSON 请求信封独立为 8 MiB，逐语句原始 long data 保持 4 MiB，prepared statement 总状态和用户变量继续保持 64 KiB。真实 go-worker 生产 repository 的 100 项批次经 MySQL 代理测得 COM_QUERY 为 4,029,358 字节；同一 121 项目录的完整读取超过原 4 MiB 结果预算，因此查询排序结果、native 序列化响应和 MySQL 编码响应共用独立 8 MiB 上限，未释放 native 响应合计仍限 16 MiB。64 列、16 MiB 扫描/写集、4 MiB 单表达式结果和 DISTINCT 状态预算不变。二进制参数及 JSON/HTML 转义可能占用比原始 SQL 或参数更多的信封空间，原始长参数未超限不保证执行请求必然未超限。超过输入预算在接收阶段断连；MO 同等包大小、错误码和更大值仍未对齐。此机制依赖当前未压缩帧和已锁定 go-mysql 的参数清理时机，启用 TLS、压缩或升级协议库时需重新验证。真实进程峰值 RSS、负载 CPU、Linux 行为和全局内存预算尚未测量。

## 第 101 块补充：非流式结果响应的有界合写（2026-11-21）

真实 MOI fresh 的生产 DSN 使用 go-sql-driver v1.9.3，并经保留上游读取批次的透明 MySQL 代理连接。该驱动的 `getSystemVar` 在读取最后一行后先返回借用切片，再读取 EOF；如果 EOF 触发新的 socket 读取，驱动缓冲会覆盖行值。受控只转发代理稳定复现 `invalid max_allowed_packet value ("\x00\x00\x02\x00304")`，同一代理下 v1.10.1 正常，直接连接两种驱动均正常。

固定 MO 的 `mysql_buffer.go::Conn.Write` 会把 EOF 追加到当前响应缓冲并统一 `Flush`，mo-rust 对非流式结果集采用同类有界响应写入：在协议 owner 内为每次响应使用 16 KiB `bufio.Writer`，结束时刷新并恢复底层连接。MySQL 包头、序号、字段、行、EOF 及原始 Cell 编码均不变，小结果行和尾部 EOF 在同一次底层写入交付；流式结果继续使用原有逐行 owner。缓冲只改变 socket 批次，不改变 4 MiB 命令、8 MiB 响应或 16 MiB native 聚合预算，也不承诺任意 TCP 分包对存在借用切片缺陷的旧客户端都透明。协议测试逐包核对最后行与 EOF 合写；真实 Matrixflow v1.9.3/v1.10.1 对照、focused fresh MOI、完整 `make check` 和 47 份官方文件串行回放均已在 SHA256 `91a46b46f37a50323cece0d3f01ceeffaa9af1d0a9313615a984d15023765f7d` 的同一冻结候选完成。focused MOI 进程 exit 0；官方整组保留 2221 条失败、30 条官方忽略和 1 条异常，`selected_official_files_accepted=false`，不扩张为完整 MOI 或 MO 兼容验收。详见[最终机器审计](../../compatibility/results/2026-11-21-fresh-moi-final-audit-macos-arm64.json)。

## 会话 max_allowed_packet 的读写边界

固定 MO 的 `pkg/frontend/variables.go:332–390,1070–1077` 对该变量做整数转换和范围校验。握手完成时 `mysql_protocol.go:1616–1620` 将当时的值复制给连接，`mysql_buffer.go:303` 检查的是这个副本。后续会话 SET 不改已握手的包读取上限。

沿用本地启动值和硬上限 4 MiB。支持在 1024 字节至该上限内设置会话值、读取和恢复 DEFAULT，超过 MO 范围报转换错误，仍在 MO 范围但超过本地上限明确拒绝。GLOBAL 写入、MO 默认 64 MiB 和更大输入继续登记为缺口。变量只驻留在当前会话，事务回滚不重置，断开后丢弃。协议分配前的校验、SQL 上限、持久化及 ABI 均不变，回退可直接使用原程序。
