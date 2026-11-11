# ADR 0080：32 位无符号整数与整数声明宽度

日期：2026-11-12。状态：以下子集已实施，完整整数兼容尚未完成。

## 依据与选择

固定 MO 全量的混合隔离报告中，127 条失败的建表语句直接报 `type INT UNSIGNED is not implemented`，分布在 77 个文件；76 条直接报 `type INT(11) is not implemented`，分布在 32 个文件。它们只是旧二进制的报错统计，不等于可通过文件数，也不包含其他前置条件。`dtype/int.test`、自增和目录原文件还共同依赖默认值、十六进制字面量、其他类型和约束。

- 固定源码 `pkg/container/types/types.go` 定义 `T_int32/T_uint32`，`pkg/sql/plan/build_util.go::getTypeFromAst` 将 INT 与 MEDIUMINT 映射到这两种类型，`pkg/frontend/mysql_cmd_executor.go::convertEngineTypeToMysqlType` 使用 MySQL LONG 和 signed 标记。复用现有 i64 Cell 以完整覆盖 u32，而不引入新数值包或把 uint64 截断为 i64。
- 固定源码 `pkg/sql/parsers/tree/types.go` 的注释引用显示宽度上限 255；独立 MO 4.2.8 实例接受 `INT(256)`、`TINYINT(256)` 和更大宽度，宽度不改变已测数值范围。采用实测行为并继续以未改的官方原 case/result 比较；参考镜像与固定源码是否同版为 Unverified。
- 独立 MO/JDBC 实测 MEDIUMINT 接受完整 i32/u32 数值范围，结果字段为 LONG、精度 32，`DESCRIBE` 则显示 INT(24)。保存 24 位声明身份以复现目录行为，实际值仍沿用 i32/u32 范围。已有 sqlparser AST 和 redb 事务足够，不复制 MO 内部向量实现。

## 方案与限制

有符号和无符号 INT/INTEGER、MEDIUMINT 及已支持整数类型的声明宽度复用现有建表、加列、主键、自增、过滤、聚合和 wire 路径。首次持久化新类型时，同一事务准备旧格式所需目录并将读取门禁升至 v47；v46 reader 必须拒读，格式不降级。INT/BIGINT 的结果字段精度需以普通及服务端预处理实测为准。

BIGINT UNSIGNED 的完整 u64 值超出现有 Cell::Int 表示范围，不能截断或静默接受；完整十六进制字面量、默认值、整数 CAST/隐式转换与其他类型仍为缺口。升级前需要一致备份；真实断电、满盘及完整迁移回退另行验证。

声明宽度目前接受到 i64 最大值，且不影响范围或结果宽度；隔离 MO 对 `INT(18446744073709551615)` 实际返回内部 panic 错误，本实现明确拒绝，不复制该错误。INT/BIGINT 普通与服务端预处理字段精度分别改为 32/64；这也修正所测 COUNT 结果的 64 位精度，聚合字段标签、NULL 类型和其他元数据仍有差异。

## 验证

冻结二进制 SHA-256 `03dbcf1edcc8a9fdd32468c1a13f3b89f12c616d7798b3a2696cd70eab43a98e`，53 份官方原文件分别运行于独立临时服务和官方 JVM：20 通过、33 失败，语句 2930/1917/72/0（匹配/不一致/上游忽略/异常）；此前 19 份通过文件全部守住，成功 SQL 多重集新增 155、丢失 0。详细结果、输入摘要和 26 步隔离 MO/JDBC 对照见[回归记录](../mo-regression.md#2026-11-12-32-位整数阶段回归)及[机器证据](../../compatibility/results/2026-11-12-integer-32-macos-arm64.json)。这不是新版本的全量复跑。

数值边界、主键、自增、查询、持久化重启及真实客户端已测；创建与加列的目录、行、视图和 v47 格式变更经历故障注入与进程强杀，真实 v46 旧 reader 拒读 v47。
