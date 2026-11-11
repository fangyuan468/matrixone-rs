# ADR 0079：有符号和无符号窄整数

日期：2026-11-12。状态：已实施以下子集；不是完整整数类型兼容声明。

## 依据与选择

固定 MO 全量回归中，TINYINT 和 SMALLINT 建表失败会使同一文件后续插入、查询和聚合连锁失败；原始 `dtype/tinyint.test`、`dtype/smallint.test`、`function/func_aggr_min.test`、`optimizer/associative.sql` 等均实际出现该前置缺口。其他列类型、默认值、连接和表达式也会阻塞同一建表或查询，不能把这些失败都归因于整数，也不能用首次差异数量推算修复收益。

- 固定 MO 源码 `pkg/container/types/types.go` 区分 int8/uint8/int16/uint16；`pkg/frontend/mysql_cmd_executor.go::convertEngineTypeToMysqlType` 分别映射 MySQL TINY/SHORT 和 unsigned 标记。采用其类型和值范围，不复制 Go 的向量存储或执行器。
- 官方 `dtype/tinyint.test`、`dtype/smallint.test` 和相邻 result 是对外行为依据，原文件不修改。固定源码的 `pkg/sql/parsers/tree/types.go` 注释描述整型显示宽度上限 255，宽度不改变取值范围；后续实测发现 MO 接受更大宽度，已按 [ADR 0080](0080-integer-32-types.md) 修正实现。
- 临时、无数据挂载的 MO 4.2.8 镜像以 JDBC 8.0.15 验证了四种类型边界、描述、普通和服务端预处理元数据、溢出及宽度 3/6；该镜像与固定源码是否同版为 Unverified。探针与原始输出在 `target/narrow-int-probe/`，是官方 case 的补充。
- 复用已锁定 `sqlparser 0.53.0` 的 TinyInt/SmallInt AST 和 Rust 标准库的整数范围检查；复用当前 `Cell::Int`、查询、聚合、写事务和结果编码，不引入第二套数值内核。SQLite 的动态类型不能保证 MO 的窄整数范围，故不采用其存储语义。

## 存储和边界

四种类型分别持久化为新的 `Kind`，值仍为有符号 i64 的子集。创建或增加这些列时，在同一 redb 写事务内准备旧格式需要的目录并将最低读取格式提高到 46；旧 reader 必须拒绝打开，删除列后不降级。既有数据不重写。表约束、授权、视图投影及自增继续走现有 owner。格式升级、失败、重启和旧 reader 必须单独验证，不能仅据编译声明持久性。

支持普通 TINYINT/SMALLINT、UNSIGNED、已测显示宽度、整数值和现有单列主键/自增、过滤、分组和 MIN/MAX。文本、浮点及其他类型到整数的完整 MO 强制转换，整数 CAST、BIGINT UNSIGNED、ZEROFILL、默认表达式、组合索引和完整元数据仍待实现；尚不声称完整类型兼容。服务端和 JDBC 的类型、范围与错误应以原 case 及补充对照分别记录。

## 验证

冻结二进制 `469dbeecce08b12c98f7444dffb61f3a83d14117845fe3d09411818ef764269d` 的 48 份官方原文件为 19 通过、29 失败；此前全量混合口径的 19 份通过项继续通过，逐文件数量和输入摘要见[回归记录](../mo-regression.md#2026-11-12-窄整数阶段回归)及[机器证据](../../compatibility/results/2026-11-12-narrow-integer-macos-arm64.json)。这不是新版本的全量结果。

Rust 与真实 MySQL 客户端测试覆盖边界、主键、自增、预处理及重启；建表和加列的格式、目录与数据更新在提交前后经历故障注入及进程强杀；实际 v45 旧 reader 拒读 v46。升级前需要一致备份，格式不降级；真实断电、磁盘满及完整迁移回退未验证。

服务端预处理返回真实列定义，包装过的执行错误保留原 MySQL 错误码。20 步隔离 MO 4.2.8/Connector-J 对照中，前 19 步输出相同；最后先准备无符号列、再重建为有符号列的场景，参考客户端把实际 `-1` 读为 `255`，本实现返回 `1615/HY000` 要求重新预处理。列数变化也会要求重新预处理；其他类型及元数据变化尚未完整覆盖。镜像与固定源码是否同版仍为 Unverified。
