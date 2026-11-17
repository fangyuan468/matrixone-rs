# ADR 0139：自增耗尽的分配后校验与自治高水位

- 日期：2026-11-18
- 状态：Implemented（有界共同机制；集中验收结果见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/incrservice/column_cache.go::insertAutoValues` 先通过 `applyAutoValues` 从序号范围调用 `ranges.next()`，再在回调中检查 `v > max || v == 0`。因此转换失败之前已经消费该值；后续分配继续使用下一个序号。各整数类型的回调经 `moerr.NewOutOfRangef` 返回具体类型和实际越界值，`BIGINT UNSIGNED` 使用独立的耗尽诊断。

Rust 的 `Sequences::fill` 在检查 `next > maximum(field)` 时直接返回通用 1264 错误，sidecar 事务随之回滚。连续失败会重复报告同一个不可见序号，同一批次中已经取出的有效值也没有固定到自治高水位。该行为同时影响持久表和临时表，以及所有有符号和小宽度无符号整数自增列。

## 决策

自动值仍由现有 `Sequences` owner 分配。对 `BIGINT` 及 `TINYINT`、`SMALLINT`、`INT` 和对应无符号类型，先保留本次 `allocated`，推进内存中的下一个值，再检查目标列上限。越界时把具体 SQL 类型和实际分配值放入 MO 对应的 1690/22001 错误；内部零耗尽形状按 MO 映射为该类型上限加一。

序号 sidecar 在返回列赋值错误之前按既有 `Durability::Immediate` 提交。同一批次中较早的自动值、当前越界值以及本批显式正数高水位因此不会因语句失败或后续业务 ROLLBACK 而回退；主行、主键和二级索引仍在原业务事务中原子失败。`LAST_INSERT_ID()` 保持最后一次成功生成值。

`BIGINT UNSIGNED` 继续以零作为持久耗尽哨兵。批次中分到 `u64::MAX` 后再次发生自动分配时，提交零哨兵及此前高水位，再返回既有 1690 诊断，后续语句及重开后不能再次分配最大值。

## 与 MO 的表示差别和边界

MO 使用 `incrservice` 范围缓存和向量回调；Rust 直接推进 `sequences.redb` 或会话内存 sidecar 中的下一值，并在同一个 sidecar 事务末尾提交。没有引入第二套序号 owner、区间缓存或向量执行器。

本块接受上述整数类型的分配后范围校验、具体耗尽诊断、失败语句的自治高水位、显式事务回滚、重开、持久表及临时表。建表起点大于列上限、sqlparser 的 u32 表选项边界、显式小数转换、普通整数字面量诊断、LOAD DATA、ODKU 自增更新、`NO_AUTO_VALUE_ON_ZERO` 和分布式序号保持独立边界。

没有新增依赖、存储字段、存储格式、ABI、wire 或 spill；最大格式 v68，ABI 14，feature bits 31。真实断电、满盘、两文件同恢复点和跨进程恢复不由本块声明验证。

## 聚焦验证

新增 `auto_increment_exhaustion.rs` 四个测试，覆盖七种有符号及小宽度无符号列类型、连续越界值、失败多行批次、业务 ROLLBACK、重开、`LAST_INSERT_ID()`、临时表和 `BIGINT UNSIGNED` 零哨兵。最初三个测试在产品改动前均因旧 1264 通用错误失败；无符号失败批次测试用于固定本块补充的耗尽哨兵场景。

第一次完整 18 目标回归以 exit 101 停在 `integer_32` 的旧 1264 断言，实际为本块预期的 1690。更新 `integer_32`、`narrow_integers` 和 `local_sql` 四处直接受影响的错误码预期后，三个目标先行复验通过，完整 18 目标最终为 **90 通过、0 失败、4 个既有旧 reader 条件忽略**，用时 **672.46 秒**。序号提交故障与强杀守卫另为 **2/2**。扩大全目标 Clippy、release build、版本、fmt/gofmt、18 项 Python 单测、inventory 和 diff check 均通过。

冻结二进制 SHA256 `ea6f75bf63b2219c0d25612edf9c258dcb653762860cb7f26026d0f47b5ccf28` 串行回放五份未改官方文件。`auto_increment.sql` 从第 69 块交付代码的 **292 成功/29 失败** 变为 **297/24**，只解除第 **86、100、122、304、305** 行；`auto_increment_columns.sql` 从 **265/21** 变为 **276/10**，只解除第 **68、92、189、214、378、384、390、396、402、408、414** 行。两份均旧成功丢失 0、新增失败 0、共同错误块变化 0；索引元数据、ODKU edge 和事务 PREPARE 保持严格完整通过且 success/error 逐字一致。完整证据见 `docs/mo-regression.md` 和 `compatibility/results/2026-11-18-auto-increment-exhaustion-final-audit-macos-arm64.json`。
