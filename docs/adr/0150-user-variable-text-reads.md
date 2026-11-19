# ADR 0150：会话用户变量的共同文本读取

- 日期：2026-11-19
- 状态：Confirmed（有界单机共同机制；集中验收见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/base_binder.go` 将用户变量表达式绑定为 TEXT，与变量当前保存的值类型无关。执行期 `pkg/sql/colexec/evalExpression.go::VarExpressionExecutor` 通过 `ResolveVariable` 取得会话值，再由 `pkg/sql/util/eval_expr_util.go::GenVectorByVarValue/getVal` 转为文本字节。`pkg/frontend` 保存结果向量中的原始类型值；BOOL 使用 `true/false`，TIME、DATETIME 使用 scale 0 的 `String()`，TIMESTAMP 使用声明 scale 和时区的 `String2`。

Rust 已支持 SET、表达式读取、SQL PREPARE 和 `EXECUTE ... USING`，但 `variables::user_value` 只接受 TEXT/NULL。整数、DECIMAL、二进制和时间值在赋值成功后仍无法直接读取，准备好的语句也会随变量当前值失败。仅删除拒绝会破坏 TEXT schema 和 gateway 的 Cell/Kind 合同；把所有整数直接文本化又会丢失 BOOL 语义，TIMESTAMP 还需要声明 scale 与赋值时区。

## 决策

会话在原始 `Cell` 旁保存赋值表达式的 `Kind`；TIMESTAMP 同时保存赋值时 `TimeZone`。独立的 `user_variable.rs` 保存这些元数据并执行读取转换，避免求值上下文与系统变量模块形成依赖环。`session_prepare::evaluate` 复用现有绑定器和求值器生成这两部分，布尔表达式复用 `conditional::boolean_expr` 保留 BOOL。`SET @copy=@source` 继续完整复制原值及元数据，staged SET、失败原子性和变量预算继续使用同一 map。预算仍只按变量名和原始 Cell 有效载荷计算。

`variables::user_read` 在 live session 中统一产生 TEXT 语义：BOOL 输出 `true/false`，整数和 DECIMAL 输出十进制文本，文本保持原值，二进制保留原始字节，JSON 输出规范化文本，DATE 输出日期，DATETIME/TIME 按 scale 0 输出，TIMESTAMP 按声明 scale 和赋值时区输出。后续改变 `@@time_zone` 不改变已经保存的变量文本。查询绑定继续把用户变量暴露为 TEXT；普通 SELECT、表达式、DML、子查询和 SQL PREPARE 复用同一入口，绑定阶段也检查不支持类型，因此空结果不会隐藏错误。

`EXECUTE ... USING @var` 继续提取原始 Cell，不经过文本读取，既有数值和时间参数行为不变。VIEW、DEFAULT、CHECK 等没有 live session 的位置继续拒绝用户变量。

本块接受 BOOL、整数、DECIMAL、文本/二进制、JSON、DATE、DATETIME、TIME、TIMESTAMP 的直接读取及其既有表达式、DML、PREPARE 组合。FLOAT/FLOAT32 和向量读取继续明确拒绝；本块不新增浮点格式化器。JSON/UUID CAST 赋值、标量子查询赋值、SEQUENCE 赋值和布尔比较赋值是独立缺口，不在本块范围。

MO 保存动态类型值并在执行期生成文本常量向量。Rust 保持行式表达式求值和每次 EXECUTE 重新编译原 SQL 的边界，只补充会话元数据和同一读取入口，没有移植物理向量执行器。没有新增依赖、存储字段、存储格式、ABI、wire、spill 或预算变化；最大格式 v68，ABI 14，feature bits 31。现有 4 MiB 内部读预算和 16 MiB 写集边界不变。

## 聚焦验证

`user_variables.rs` 集中覆盖标量与边界整数、DECIMAL、文本/原始二进制、JSON、时间 scale、TIMESTAMP 赋值时区稳定性、动态 PREPARE、DML、空结果、staged SET、失败原子性、会话隔离、ROLLBACK 不回滚变量、EXECUTE USING 原始值及 FLOAT/向量拒绝。`string_crc32.rs` 将旧数值变量拒绝断言改为共同文本读取断言，同时保留 live-session 守护。

新增测试先在旧实现运行，3 个目标测试因 `only TEXT/NULL user variable reads are implemented` 失败，拒绝边界测试通过。首次静态检查发现 `context ↔ variables` 依赖环后，将值元数据和读取转换归入独立模块，再重新构建并冻结候选。

最终 SHA256 `11c9415678704cd247152004aa0f7abcb5769d0fbdc6583102e1bfb98658b73f` 串行回放四份未改官方原文件：SET VARIABLE 从 12/6 变为 18/0，SEQUENCE 从 20/55 变为 33/42，PREPARE 从 486/22 变为 487/21，事务 PREPARE 保持 101/0 且逐字一致；四份均无丢失成功、新增失败或共同错误块变化。最终 20 个 Rust 集中目标为 126 通过、0 失败、3 个旧 reader 条件忽略及 4 个经冻结基线确认的显式排除。完整计数、排除项、静态检查和产物哈希见 `docs/mo-regression.md` 与 `compatibility/results/2026-11-19-user-variable-text-reads-final-audit-macos-arm64.json`。
