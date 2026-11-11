# ADR 0086：列字面量默认值

日期：2026-11-12。状态：有限子集已实现；完整默认值语义仍未完成。

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`pkg/sql/plan/build_util.go::buildDefaultExpr`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_util.go) 将原始表达式与类型化默认值分别保存；`getDefaultExpr` 区分无默认值的非空列和可空列。`pkg/sql/plan/bind_insert.go`、`build_alter_add_column.go` 及原始 `ddl/alter.sql`、`dml/insert/insert_duplicate.sql` 是插入和加列行为参考。完整回归中首个被拒列选项为字面量默认值的有 214 条/87 份文件，其他缺口可能重叠，不代表预期通过文件数。

复用已有 sqlparser 字面量 AST、类型赋值转换及 redb 目录/行的同事务更新；不引入依赖，不照搬 MO 的执行计划或内部存储。目录保存经目标类型验证的值和用于目录展示的字面量；省略列或显式 `DEFAULT` 使用保存的值，显式 `NULL` 仍按列约束处理。加列对已有行回填同一值，保持原本的扫描、写集和取消预算。形状校验清空字符串以避免 SQL 重解析改变输入；因此该阶段只检查默认值的形状，实际转换使用原始 AST。加列直接复用列 AST，避免重新解析含转义的默认值。只实现已有标量类型的有限字面量；动态函数、一般表达式、向量默认值、完整隐式转换及其他 ALTER 仍明确拒绝或保留缺口。带参数的 CREATE TABLE 尚不支持，避免预处理时错误报告参数数量。

旧版本会忽略新增的序列化字段并错误插入 NULL，因此有效持久化非空默认值的表或加列必须在同一事务提升最低读取格式至 v53；空操作、失败和回滚的 DDL 不提升，默认 NULL 定义不要求提升。视图字段不继承写入默认值。故障注入和进程强杀覆盖建表及加列的目录、已有行、依赖视图和版本原子性；实际 v52 二进制分别拒读新表及加列产生的 v53 文件。升级前需一致备份，格式不降级，真实断电、满盘及完整迁移回退尚未验证。

隔离 MO 4.2.8/Connector-J 探针 27 步中，候选二进制与参考的 22 步输出一致，包含省略列、`INSERT/UPDATE ... DEFAULT`、无默认值的非空列、加列回填、目录展示、重复默认声明和预处理插入。5 步均为错误码、状态或文本差异：两次对非空列显式写入 NULL、DEFAULT NULL 的非空列、无法转换的整数字面量，以及自增列带默认值。探针比较结果和错误字符串，未比较结果元数据；源码为 [`scripts/DefaultProbe.java`](../../scripts/DefaultProbe.java)，逐步结果及二进制摘要见[机器证据](../../compatibility/results/2026-11-12-column-defaults-probe-macos-arm64.json)，原始输出在 `target/default-probe-20261112/`。该镜像与固定源码是否同版 Unverified，所测结果不代表完整默认值语义。
