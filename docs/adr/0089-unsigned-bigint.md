# ADR 0089：BIGINT UNSIGNED 的纵向子集

日期：2026-11-12。状态：已实施有界子集，完整能力仍为缺口。

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的
[`pkg/container/types/types.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/types/types.go)、
[`pkg/sql/plan/build_util.go::getTypeFromAst`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_util.go) 和
[`pkg/frontend/mysql_cmd_executor.go::convertEngineTypeToMysqlType`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go)
分别定义无符号 64 位类型、建表映射及 MySQL 类型与无符号标志。原始
`test/distributed/cases/dtype/bigint.test` 要求超过 i64 最大值的主键、查询和删除。
隔离 MO 4.2.8/Connector-J 实测可保存和读取 `0..18446744073709551615`，包括默认值、
主键、最值和自增终值；镜像与固定源码是否同版尚未核实。

复用仓库中锁定的 sqlparser 0.53.0、redb 4.5.0、现有单列主键与有界聚合，
不新增依赖。sqlparser 的 MySQL AST 已区分 `UnsignedBigInt`，redb 已提供本项目
使用的事务和恢复边界；重新实现解析器或独立存储引擎不能消除 MO 类型和协议
适配工作，故未采用。新增独立 u64 值，
以无符号顺序编码主键；非负有符号值比较时不截断，负数小于所有无符号值。序列的
零计数表示无符号空间耗尽，避免最大值加一回绕；新 schema、行和视图需要最低读取
格式 v56，写入同事务升级。Rust/Go JSON 值和列类型扩展后 ABI 主版本升至 11。
旧程序拒读升级后的主库；格式不降级，升级前需要主库和序列文件的一致备份。

建表、加列、字面量默认值、有限赋值和比较、单列主键、分组/MIN/MAX、文本和
预处理参数及结果均有实现。浮点/小数转换、无符号算术、`CAST(... AS UNSIGNED)`
和完整转换规则仍未实现。2026-11-18 起 `LAST_INSERT_ID()` 按固定 MO 返回 uint64，
宽自增起点及读回见 [ADR 0141](0141-auto-increment-create-start.md)。
跨类型或非法输入未覆盖全部 MO 行为。单列主键更新及完整自增语义也仍为缺口。

隔离 MO 4.2.8 和 Connector/J 的 31 次调用，保存的结果含值、JDBC 类型、精度、
signed 标志和错误，30 次输出一致；最后的 `CAST` 在本实现被明确拒绝。参考镜像
与固定源码是否同版仍为 Unverified；不把这些调用当作完整元数据或全部类型语义验证。
输入及两端输出见[差分证据](../../compatibility/results/2026-11-12-unsigned-bigint-probe-macos-arm64.json)，
官方原始用例另见[回归记录](../mo-regression.md)。

真实 v55 读取器分别拒读新表、加列和无符号常量视图生成的 v56 数据；失败或空 DDL
不升级。加列的故障注入与进程强杀覆盖目录、回填数据和格式原子性，自增耗尽的
序列提交前后亦有故障注入及强杀测试；实际断电、满盘及完整迁移回退未验证。
实际 ABI 10 Go/11 Rust 与 ABI 11 Go/10 Rust 两方向混链均拒绝；C 布局、所有权
和能力位不变。升级前需一致备份主库和序列文件，格式不降级。
