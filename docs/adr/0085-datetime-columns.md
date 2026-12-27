# ADR 0085：DATETIME 列和客户端编码子集

日期：2026-11-12。状态：有限子集已实现；完整日期时间语义未完成。

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`pkg/container/types/datetime.go::ParseDatetime`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/types/datetime.go)、[`pkg/frontend/mysql_protocol.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_protocol.go) 和 `test/distributed/cases/dtype/datetime.test`、`datetime_precision_comprehensive.sql` 是输入、舍入、协议与对外行为参考。此前 DATE 二进制的全量混合报告中，不同精度 DATETIME 建表或加列未实现涉及 143 份文件，与其他缺口重叠，不代表可修复文件数。

复用现有 sqlparser 0.53 的 DATETIME 类型声明、chrono 0.4.45 的无时区日历校验、redb 事务及有符号单列主键编码；不引入依赖或复制 MO 的时间内部表示。内部存储规范 `YYYY-MM-DD HH:MM:SS.ffffff`，主键使用可逆的日历微秒数值并保留时间顺序；这不使 DATETIME 具有时区语义。限定精度 0–6，默认 0，赋值按目标精度舍入并处理进位；字符串比较按列精度转换，已类型化 DATETIME 跨精度比较保留实际值。文本和服务端预处理结果使用 DATETIME 字段及相应行编码；日历二进制参数在绑定时转为文本，不宣称独立参数投影类型兼容。

本阶段不实现完整字符串格式和隐式转换、整数比较、日期时间函数或运算、TIMESTAMP、默认值、主键更新及所有时间边界。准备后重建表使结果列进入或离开 DATETIME、或改变 DATETIME 精度时返回 1615 要求重新准备；这项保护及其与 MO 的差异需要更多客户端行为验证。

首次有效创建 DATETIME 表、添加 DATETIME 列或创建有 DATETIME 字段的视图，在同一 redb 事务中将最低读取格式升级至 v52；失败或空操作不升级。真实 v51 二进制分别拒读上述三种 v52 数据；建表、加列和视图的故障注入及进程强杀恢复通过。升级前须保留一致备份，格式不降级；真实断电、满盘和完整迁移回退未验证。JSON ABI 新增 `datetime` 列与 `date_time` 值，主版本升至 9；实际 ABI 8 Go/9 Rust 和 ABI 9 Go/8 Rust 均在版本检查时拒绝，C 布局与能力位不变。

原始 `dtype/datetime.test` 同夹具从 17/131/0/0 到 74/74/0/0，`dtype/datetime_precision_comprehensive.sql` 从 15/75/0/0 到 74/16/0/0（匹配/不一致/上游忽略/异常），均仍失败。隔离 MO 4.2.8/Connector-J 所测精度边界、跨精度比较和日期时间参数值一致，精度超限错误文本不同，错误码和 SQLSTATE 相同；逐文件证据见[回归](../mo-regression.md#2026-11-12-datetime-列子集阶段回归)。参考镜像与固定源码是否同版 Unverified。

## 全零文本的日期时间转换

固定 MO 4.2.9 的 E-14.9 对照中，DATE、DATETIME 和 TIMESTAMP 与全零日期或日期时间文本比较，转换结果为 SQL NULL。三值逻辑据此处理比较、列表成员关系、范围及条件分支。去除首尾空白后，日期须为四位年、两位月和两位日，使用连字符或紧凑写法。可附完整的两位时、分、秒，分隔写法用一个空格或大写 T 连接日期与时间。日期或日期时间末尾的小数点必须跟至少一位数字，所有日期、时间和小数位都须为零。沿用 mors 日期时间文本的 64 字节上限。识别先于舍入和时区变换，其他输入沿原目标类型转换。显式 CAST 返回类型化 NULL，严格赋值仍以 `1366/HY000` 拒绝已识别的全零文本。分区裁剪和等值访问不得把该 NULL 当作日期键。

固定 MO [类型解析](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/types/datetime.go)、[日期时间 CAST](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_cast.go)和[隐式转换规则](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/type_check.go)分别处理日历合法性、转换失败和操作数类型。DuckDB [列向量转换](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/common/vector_operations/vector_cast.cpp)也让转换调用方选择错误处理。mors 保留解析和严格写入，通过比较和显式转换入口处理已验证的零文本，不引入通用 TRY_CAST。
