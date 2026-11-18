# ADR 0140：INSERT 裸浮点字面量的范围检查后截断

- 日期：2026-11-18
- 状态：Implemented（有界共同机制；集中验收结果见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/bind_insert.go` 只对 `VALUES` 行中的裸 `tree.NumVal` 调用 `MakeInsertValueConstExpr`。整数列由 `pkg/sql/util/eval_expr_util.go::SetInsertValueNumber` 处理：`P_float64` 先经 `checkOverFlow` 和 `pkg/sql/plan/function/func_cast.go::overflowForNumericToNumeric` 检查范围，再执行 Go 的浮点到整数转换，去掉小数部分。范围检查本身使用 `math.Round`，因此例如 `127.5` 不能写入 `TINYINT`，而 `126.5` 截断为 126。括号、一元符号、显式 CAST 和其他表达式继续经普通 binder 与目标 CAST。

Rust 的 `INSERT VALUES` 与 UPDATE 等路径共用行赋值转换。裸小数先求值为 `Cell::Float`，随后由通用 `numeric_cast::cast` 舍入。`INSERT INTO ai VALUES(16.898291)` 因而写入 17，既有自增高水位继续生成 18；MO 的对应结果是 16 和 17。

## 决策

保留现有 `assignment` 和 `numeric_cast::cast` owner，只在 `INSERT VALUES` 调用形状下拦截整数目标列的裸 `Value::Number`，且字面量包含小数点或科学计数标记。先按原路径求值为有限 `FLOAT64`，复用通用数值转换完成既有范围检查；检查成功后对原值调用 `trunc()`，再复用同一转换生成目标整数 Cell。范围错误仍在写入行和推进自增高水位之前返回，多行语句保持原子性。

`schema.is_none()` 将该分支限定为直接 `INSERT VALUES`（包括 parser 归一化的 INSERT SET 和执行时的 SQL PREPARE）。UPDATE 传入实际行 Schema，INSERT SELECT 走投影赋值，括号、一元 `+/-`、函数及显式 CAST 也不符合裸字面量形状，全部保留既有通用舍入语义。自增列在截断后继续使用既有 `Sequences` 显式正数高水位、自治回滚和重开机制。

## 边界

本块接受整数列的裸小数及科学计数字面量在范围检查后向零截断，以及该结果驱动既有自增高水位。普通整数、字符串、十六进制、DECIMAL 列、FLOAT/DOUBLE 列、表达式、UPDATE、INSERT SELECT 和显式 CAST 的语义不变；不扩展到 MO 的整数溢出诊断、LOAD DATA 或其他写入来源。

没有新增依赖、存储字段、存储格式、ABI、wire 或 spill；最大格式 v68，ABI 14，feature bits 31。真实断电、满盘及跨进程恢复不由本块声明验证。

## 聚焦验证

新增 `insert_numeric_literals.rs` 三个测试，覆盖有符号及无符号窄整数、范围检查、失败多行批次、INSERT SET、SQL PREPARE、持久与临时自增表、LAST_INSERT_ID、自治 ROLLBACK 和重开；另以括号、负号、UPDATE、INSERT SELECT 和独立断言的 `CAST(1.5 AS SIGNED)` 固定通用舍入边界。产品改动前三个测试均失败，实际值分别为 17、127、2、3 和 18 等旧舍入结果；最终源码的三个测试全部通过。

最终 11 个 Rust 集中目标为 57 通过、0 失败、3 个既有旧 reader 条件忽略，用时 64.30 秒；忽略不计为通过。冻结二进制哈希、九份官方原文件结果及逐语句差分见 `docs/mo-regression.md` 和 `compatibility/results/2026-11-18-insert-numeric-literals-final-audit-macos-arm64.json`。
