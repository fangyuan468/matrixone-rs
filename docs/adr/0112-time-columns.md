# ADR 0112：TIME 列和客户端协议子集

日期：2026-11-12。状态：实施有限子集。

固定 MO [`pkg/container/types/time.go::ParseTime`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/types/time.go) 的有符号微秒、允许超过 24 小时及 0–6 位精度输入和舍入，是类型语义参考；[`pkg/frontend/mysql_protocol.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_protocol.go) 的 TIME 参数和结果编码及官方 `test/distributed/cases/dtype/time.test` 是协议与行为参考。上一版全量混合结果中 TIME 各精度声明的直接拒绝涉及 41 份文件；文件可能同时受其他缺口和连锁失败影响。

复用锁定的 sqlparser 类型解析、redb 原子事务、现有行键/唯一索引和 MySQL 报文边界；不增加依赖。存储使用有符号 i64 微秒，支持负值和大于一天的持续时间，建列、加列、字面量默认值、有限 CAST、比较、单列主键、二级索引、分组及 MIN/MAX 沿用现有执行路径。输入限制为 64 字节并检查精度和溢出，舍入按目标列精度进行，已类型化 TIME 的跨精度比较保留数值。现有 [chrono 0.4.45 `NaiveTime`](https://docs.rs/chrono/0.4.45/chrono/naive/struct.NaiveTime.html) 表示一天内的时刻，不适合作为可为负且超过 24 小时的 MO TIME；复用它的日历解析处理已支持的 DATETIME 文本，持续时间转换留在内核。普通扫描、写集和结果仍使用既有预算与取消点，不把该有限输入限制扩展为全局内存保证。

首次有效建 TIME 表、添加 TIME 列或持久化含 TIME 字段的视图时，在同一 redb 事务内将最低读取版本提升至 v60；失败和无操作不升级。真实 v59 程序对三种 v60 数据均拒读；创建、加列和视图的故障注入与进程强杀恢复覆盖状态和格式门禁。格式不自动降级，升级前需一致备份；真实断电、满盘和完整迁移回退未验证。

Go/Rust JSON ABI 新增 `time` 列和有符号微秒值，主版本提升至 13；实际 ABI 12 Go/13 Rust 与 13 Go/12 Rust 双向交叉链接均在版本检查时拒绝，C 布局、释放规则及能力位不变。[混链证据](../../compatibility/results/2026-11-12-time-abi-gate-macos-arm64.json)。MySQL 的 TIME 字段和文本/二进制结果、预处理 TIME 参数及非法长度受相应协议测试约束；字段 decimal 保持隔离参考所测的 0。

固定官方 `dtype/time.test` 的一部分历史结果将 TIME 列元数据记为 `[12,0,0]`，隔离 MO 4.2.8 / Connector-J 所测为 `[92,64,0]`，本实现使用后者；原 case 空字符串插入的预期为 NULL，本实现按固定源码 `ParseTime` 的空串分支保存零，属于影响数据的差异，固定源码对应服务行为 **Unverified**。[26 步隔离探针](../../compatibility/results/2026-11-12-time-column-probe-macos-arm64.json)中旧版/本版分别有 25/8 步完整输出不同，差异包括现有建库影响行数、整数标志、CAST 列标签和精度错误文本；Connector/J 对极大值和预处理行的解码有特殊表现，不应从解码一致推断所有客户端一致。镜像与固定源码是否同版 **Unverified**。

完整输入及隐式转换、日期时间函数和算术、`INSERT ... SELECT`、完整元数据和错误仍未完成；官方原 case 和所测范围见[阶段回归](../mo-regression.md#2026-11-12-time-列阶段回归)。
