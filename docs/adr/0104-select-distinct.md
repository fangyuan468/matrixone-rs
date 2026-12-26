# ADR 0104：有界 SELECT DISTINCT

## 决定

在共享的 SELECT 投影执行路径加入有界去重，作用于已有单表、普通表连接、聚合和单来源派生表查询。去重位于投影之后、排序和 LIMIT 之前，复用分组的类型化键，NULL 相等，浮点正负零归为同一键。初版去重状态限 4 MiB，当前统一执行器使用[列批哈希聚合](0200-single-query-executor.md#a-4-全文评分去重和关系读取)及其共享预算和溢写机制。准备和 `LIMIT 0` 仍执行绑定和类型检查。

排序表达式必须与投影表达式或别名相匹配，有限支持正整数列位置；括号内的别名先按固定 MO `order_binder.go::BindExpr` 展开为当前查询层投影，再做匹配，不进入子查询作用域。不匹配时显式拒绝。`ORDER BY NULL`（包括括号包裹的 NULL）不产生排序键。排序名与多个输出列重名时保守拒绝，避免错误选择第一列；这也拒绝 MO 可以接受的部分重复投影。向量去重、完整 collation、类型转换、复杂排序表达式和持久化 DISTINCT 视图仍未实现；持久视图先拒绝以避免旧读取器无法执行新定义。无新增外部依赖、ABI 或存储格式。

## E-14.8 SELECT DISTINCT 的非数字 JSON 键

仅最终投影的 `SELECT DISTINCT` 可用 JSON 做键。列批哈希聚合用解码后规范化的 JSON 内容比较，保留首个输入值及 JSON 类型。对象按解码后的键排序，数组保留顺序，字符串保留大小写与尾空格。SQL NULL、JSON null 和 JSON 字符串 `"null"` 是三个不同值。赋值、JSON 构造与提取等入口通常生成规范化文本，列块解码只保证合法 JSON，因此在键边界处理转义及对象顺序。

存储文本无法可靠区分原数值类型。实际输入键中的 JSON 数字（包括嵌套数字）在执行时报 `1235/0A000`。准备期仍绑定类型和列，过滤掉的行和 `LIMIT 0` 不读取 JSON 键。非零 LIMIT 在去重之后应用。采用当前列批哈希聚合的共享预算、取消、分区溢写及回收机制。写入溢写分区前校验 JSON 键，回读使用同样的规范化及相等规则。GROUP BY、聚合 DISTINCT、JSON 极值、排序以及集合运算继续由各自入口检查类型。

- 固定 MO 的 [分组执行](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/group/exec2.go)保留首次命中的列值，[字符串哈希](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/common/hashmap/strhashmap.go#L110)读取列字节，[ByteJSON](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/bytejson/bytejson.go#L988)对解码后的对象键排序并保留数值类型。固定版探针显示 `1` 与 `1.0`、`[1]` 与 `[1.0]` 分别保留。
- DuckDB 固定提交的 [DISTINCT 计划](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/execution/physical_plan/plan_distinct.cpp)复用物理哈希聚合。其 [JSON 类型](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/common/types.cpp#L2058)是 VARCHAR 别名。mors 复用哈希聚合，键相等以固定 MO 的 JSON 内容为依据。

## 参考

- 固定 MO 源码 [`pkg/sql/plan/query_builder.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/query_builder.go#L3244) 按 PROJECT、DISTINCT、SORT、LIMIT 的次序构造计划，[排序绑定](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/query_builder.go#L3807)跳过括号内外的 NULL；[`order_binder.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/order_binder.go#L130) 对 DISTINCT 的非投影排序表达式报错。采用对外语义而非复制 MO 计划树。
- 本机缓存的 [DataFusion 46.0.1 `replace_distinct_aggregate.rs`](https://github.com/apache/datafusion/blob/46.0.1/datafusion/optimizer/src/replace_distinct_aggregate.rs) 将普通 DISTINCT 转为全部投影列分组，验证了共用分组相等规则的方向；其 `DISTINCT ON` 转换涉及有序 FIRST_VALUE，本阶段没有实现。此前的 DataFusion 连接实验暴露了排序语义与依赖版本差异，事务快照、授权和预算适配尚未验证，见 [ADR 0099](0099-bounded-table-joins.md)，故不为本阶段引入该执行框架。
- 内核已有 `aggregate.rs` 的有界分组和聚合 DISTINCT 类型键；复用同一相等规则和标准库树集合，不引入第二套 equality/hash 语义或新依赖。其字符串比较和类型限制不代表完整 MO collation。
- 隔离无挂载 MO 4.2.8 / Connector-J 的合成数据探针确认 NULL 去重、浮点正负零去重、排序后 LIMIT、分组结果去重及派生表内部去重；非投影列排序报 1149。最终候选复用已记录的参考输出，重新在临时服务执行相同探针；该镜像与固定源码是否同版 **Unverified**，探针不包含后续修正的 `ORDER BY NULL` 和重复输出名。[逐步差异](../../compatibility/results/2026-11-12-distinct-probe-macos-arm64.json)记录了元数据等不一致。

## 覆盖依据

派生表二进制的全量混合报告中，207 条含 `SELECT DISTINCT` 的 SQL 因通用子句检查失败，分布于 75 份文件；SQL 可能还有其他未实现项或前置失败，不能将共现数量当成预计修复数。[聚类证据](../../compatibility/results/2026-11-12-distinct-clusters-macos-arm64.json)包含脚本和逐语句摘要。[派生表阶段回归](../mo-regression.md#2026-11-12-派生表阶段回归)中的 `from-subquery.sql` 也有两条 DISTINCT 子句受阻。官方原 case/result 为主要验收，隔离差分只是补充。
