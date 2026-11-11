# ADR 0087：TIMESTAMP 和会话时区的有限纵向路径

日期：2026-11-12。状态：已实施有限子集。

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`pkg/container/types/timestamp.go::ParseTimestamp`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/types/timestamp.go)、`pkg/frontend/variables.go::updateTimeZone` 和 `pkg/frontend/mysql_protocol.go` 分别是输入、时区和结果的参考。`test/distributed/cases/dtype/timestamp.test` 与 `function/func_datetime_timezone.test` 是原始回归依据。DATETIME 不带时区；TIMESTAMP 字面量输入在执行会话中解析、保存为 UTC，并在输出时按读取会话转换。字面量默认值必须在执行 DDL 时绑定，不能在没有会话的 SQL 分类阶段提前绑定。

复用 sqlparser、chrono、现有 redb 事务及有界执行路径；IANA 时区采用 [chrono-tz 0.10.4](https://docs.rs/chrono-tz/0.10.4/chrono_tz/) 的静态时区数据（IANA 2025b，MIT OR Apache-2.0），不读取主机配置或伪造固定偏移。选择其显式区分唯一、重复和不存在的本地时间的接口，暂不模仿 Go `time.Date` 对夏令时跳变的选择；重复或不存在的时间明确拒绝。静态数据版本可能与 MO 的时区库不同，升级依赖可能改变历史及未来时区换算。SQL 默认 SYSTEM 使用本服务此前公布的 UTC；全局设置及与系统时区不同的部署行为暂不声明支持。

时区对象只保存于各自会话，不跨租户或连接共享可变状态；静态数据不调用外部服务、不创建线程，SQL 请求及结果继续受现有大小和行数预算约束，扫描与写入继续使用既有取消点。未知时区及不支持的歧义时间返回错误，失败的设置不改变会话。未单独测量新增依赖的峰值内存或完整时区数据库版本差分。

新列种类及 UTC 值进入持久化格式：有效建表、加列或持久化含 TIMESTAMP 字段的视图时，在同一 redb 事务内将最低读取版本升至 v54；真实 v53 程序拒读该格式。建表和加列的故障注入及进程强杀恢复通过，失败和空操作不升级；视图读取器检查以已有 TIMESTAMP 表为前置，并非独立证明视图使版本从 v53 升级。格式不降级，升级前须一致备份；满盘、真实断电及完整迁移回退未验证。

Rust/Go JSON ABI 增加 `timestamp` 列及值并提升主版本至 10；实际 ABI 9 Go/10 Rust 与 10 Go/9 Rust 双向交叉链接均在版本检查时拒绝，C 布局、释放规则和能力位不变。语句求值上下文从共享值类型中独立，使时区实现可以使用内核错误类型而不形成模块依赖环。双会话、字面量默认值、预处理、过滤、聚合和正常重启由 Rust 测试与真实客户端验证。

固定原始用例及隔离参考结果见[回归记录](../mo-regression.md#2026-11-12-timestamp-与会话时区阶段回归)。隔离 MO 4.2.8/Connector-J 的 54 步中 50 步输出一致，差异为 SHOW CREATE 的显式 NULL、夏令时缺失和重复时间处理，以及 epoch 之前的错误文本；对照范围有限，镜像与固定源码是否同版 **Unverified**。不支持完整日期时间函数、CAST、全局时区、所有输入格式及主键更新。
