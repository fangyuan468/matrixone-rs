# ADR 0005：VARCHAR 长度与读取门禁

- 日期：2026-11-10
- 状态：已实施并验证本地子集；完整 MO 类型兼容仍有 Gap

本文保留当时的 ABI 1.4 记录；后续参考实例实测把 VARCHAR 字段 charset 由 46 修正为 33，见 [ADR 0006](0006-catalog-metadata-and-duplicate-keys.md)；当前 ABI 见[原生接口](../native-api.md)。

MO build_util.go 为未指定长度的 VARCHAR 使用 65535；build_ddl.go 检查上限；
func_cast.go 的字符串转换按 utf8.RuneCountInString 检查长度。只读检查原始
dtype/varchar.test 与自增/向量 case，常用 VARCHAR 列是当前建表阻塞。

在现有 schema 增加 Varchar(n) 类型，值继续使用 Cell::Text；不新增 crate 或存储组件。
先实现 VARCHAR(1..65535) 及无长度默认 65535、Unicode 标量计数、保留空串/尾空格、
NULL、严格超长拒绝和事务原子性。VARCHAR(0)、字符集/排序规则、字符串主键、
隐式数字转换、字符串 CAST/函数和完整错误格式仍是明确 Gap，不静默接受。

新增 schema 类型将最低读取格式提升至 4，与建表同事务，旧 alpha 显式拒绝。
既有 v1/v2/v3 仍可读取，无行重写；删表/创建向量或自增表不降级。
主库版本 4 不一定存在自增：序号文件是否必需由持久身份和实际 schema 决定；
旧 v3 继续要求身份。身份缺一项或自增 schema 缺少身份必须拒绝；已有身份在删表后
仍必须匹配序号文件。不因为创建 VARCHAR 就产生额外文件或误报缺少序号存储。

ABI 1.4 的 Column 增加 varchar kind，值仍为 text；Go 按参考路径编码 wire metadata，
不解析 SQL 或承担约束。能力 bit 4 表示本地 VARCHAR 子集，合计 31；C 布局/值标签不变。
已核对 MO colDef2MysqlColumn → convertEngineTypeToMysqlType 将 VARCHAR 映射为 VAR_STRING，
setColLength → MysqlType.GetLength 对 VAR_STRING 返回 u32::MAX，而非 n×字符字节上限；
本地沿用此行为，不把内部长度当作 MO 返回的 precision。空结果和预处理执行同样有类型元数据，协议库的初始 prepare metadata 缺口仍保留。

验证使用 Rust SQL、真实 MySQL 文本/二进制客户端、中文/emoji/组合字符/尾空格、
超长 INSERT/UPDATE 批次失败、回滚/重启/强杀、无自增 v4/后续启用自增、
旧版拒绝与格式不降级，以及原样 dtype/varchar、自增、向量回归。
沿用现有损坏头/未知版本拒绝；不据此声明 I/O 故障、断电、备份或完整 MO 类型兼容。

实际结果：`make check` 通过；三个 SQL/native 强杀边界同时检查 VARCHAR 值和恢复后的长度约束。
真实旧/新服务与 mysql CLI 验证 v3 → v4、向量/序号保留、旧版拒绝、重启/删表不降级，
以及无自增 v4 不创建序号文件仍可重开。故障 fixture 验证自增 schema 的部分/全部身份丢失拒绝。
原始 VARCHAR、自增、array、vector 成功数分别增加 23、97、74、0，旧成功 SQL 多重集无丢失；四组仍失败。
原始 case/result 不改写，未启动参考 MO 实时差分；源码确认 MO 部分 cast 错误为 1105，
本地严格超长错误为 1406/22001，保留差异而不宣称错误契约对齐。
可移植结果见 [VARCHAR 证据](../../compatibility/results/2026-11-10-varchar-macos-arm64.json)，
方法与全部计数见 [原始回归记录](../mo-regression.md#varchar-增量复测)。
