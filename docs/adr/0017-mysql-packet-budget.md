# ADR 0017：在协议库分配之前校验包长度

日期：2026-11-11。状态：已实施于 local-alpha；完整 MO 包大小语义仍未对齐。

现有每命令 128 KiB 输入预算只限制实际读取字节。锁定的 [go-mysql v1.16.0 `ReadPacketTo`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/packet/conn.go#L245) 在取得四字节头后先按声明长度扩容，再读取包体；只限制 socket 读取次数无法限制该分配。独立测试在真实网关上发送声明 8 MiB 但不发送包体，修改前无论认证前后均等待包体；修改后立即拒绝。Vitess v0.22.4 的 [`readEphemeralPacket`](https://github.com/vitessio/vitess/blob/v0.22.4/go/mysql/conn.go#L422) 也有先分配的路径，隔离实验在只发送包头后观测到堆增长超过 4 MiB；因此仅替换协议库不能解决这个边界。

保留现有 go-mysql 处理握手、命令与结果，在 Go 接入边界读取并核验未经压缩的 MySQL 包头，声明的包头加包体不得超过该命令剩余预算，之后才交给库。每连接多一个 4 KiB 缓冲，避免将每个包拆成两次 socket 读取；缓冲可预读后续帧，但每次只向协议库交付当前帧。连接关闭即释放；现有 socket 截止时间和连接上限不变。分片、空帧、流水线和真实客户端通过测试。TLS 与压缩当前均未协商，启用前必须重新处理相应分帧并验证预算，不能直接复用这个假设。

这不增加协议或存储依赖，不改变 ABI 和存储格式，也不将上限视为 MO 兼容。固定 MO 源码 [`variables.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/variables.go#L1070) 的动态 `max_allowed_packet` 默认 64 MiB，认证后由 [`mysql_protocol.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_protocol.go#L1616) 应用到连接；本地 128 KiB 固定限制、过大包断连和其错误行为仍是兼容缺口。目标是未来按 MO 语义实现可配置预算及资源隔离，而非永久限制功能。

**尚未解决：** go-mysql 的 [`handleStmtSendLongData`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/stmt.go#L316) 在多个单独命令间累计参数；每帧预算不能限制累计值。隔离 Vitess 实验也验证了同类现象，不能将本次修复表述为完整内存上限。失败执行、重置、关闭和并发会话的资源生命周期必须在接入多租户前继续处理。真实进程峰值 RSS、负载 CPU 与 Linux 行为尚未测量。
