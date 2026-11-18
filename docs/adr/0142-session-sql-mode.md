# ADR 0142：会话 sql_mode、DML 除零与显式零自增

- 日期：2026-11-18
- 状态：Implemented（有界共同机制；集中验收结果见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/frontend/variables.go::SystemVariableSetType` 对 SET 值按大小写归一、去掉成员末尾空格、按位去重并按声明顺序读回。`sql_mode` 是动态变量。当前 Rust 只实现其中 `ERROR_FOR_DIVISION_BY_ZERO`、`NO_AUTO_VALUE_ON_ZERO` 和 `STRICT_TRANS_TABLES` 三个成员，因此接受集合是有界子集，未知成员不能被静默保存。

`pkg/sql/plan/function/baseTemplate.go::checkDivisionByZeroBehavior` 规定普通 SELECT 除零返回 NULL；INSERT/UPDATE 只有严格模式与 `ERROR_FOR_DIVISION_BY_ZERO` 同时开启时才返回除零错误。INSERT IGNORE 有独立规则，不在本块扩展。`pkg/sql/colexec/preinsert/preinsert.go::shouldConvertZeroToNull/convertZeroToNull` 只在未开启 `NO_AUTO_VALUE_ON_ZERO` 时把 INSERT 的自增显式零转成 NULL；UPDATE 路径明确跳过该转换。

Rust 原先把 `@@sql_mode` 固定报告为两个默认成员，拒绝全部 SET，并在 DML 中固定启用除零错误。`Sequences::fill` 又把 NULL 和整数零统一作为自动分配输入，无法表达实时会话模式。用户变量赋值的右值快捷分支还把 `@@sql_mode` 误当成用户变量名。

## 决策

`Session` 保存规范化的 `sql_mode` 字符串，新会话及进程重开后的新会话使用 `ERROR_FOR_DIVISION_BY_ZERO,STRICT_TRANS_TABLES`。现有 `EvalContext` 传递当前会话值；未限定及 SESSION readback 返回该值，GLOBAL readback 在没有 GLOBAL 写入的边界下继续返回默认值。

`session_vars.rs` 接受无作用域、SESSION、LOCAL 及对应 `@@session` 形式的单变量 SET。右值复用现有标量表达式 owner，支持字符串、`DEFAULT`、TEXT 用户变量和 `CONCAT_WS` 等已支持标量表达式。`session_prepare.rs` 的表达式上下文提取为共享辅助函数，同时让 `@@...` 进入系统变量求值。求值和完整校验成功后才替换会话字符串；未知模式、非 TEXT、NULL、GLOBAL、参数化 SET、PREPARE SET 和组合赋值保持明确拒绝且不改变原值。

DML 的除零标志按当前语句类型和实时模式计算：INSERT、UPDATE、DELETE 及其现有来源查询只有在 `STRICT_TRANS_TABLES` 与 `ERROR_FOR_DIVISION_BY_ZERO` 同时存在时返回既有 1365/22001；普通 SELECT 始终返回 NULL。SQL PREPARE 只保存语句，EXECUTE 使用当时的会话模式。

`Sequences::fill` 增加是否把零作为自动分配输入的参数，并继续作为 INSERT VALUES、INSERT SELECT 和 ODKU 候选行的共同入口。NO_AUTO 模式下 signed/unsigned 显式零原样保留、不消耗序号且不更新 LAST_INSERT_ID；NULL 和省略列仍自动分配，正数显式值仍推进高水位。持久 sidecar、会话临时 sidecar、自治提交、业务 ROLLBACK 空洞、重开和多自增列复用原实现。UPDATE 继续使用 `record_update/advance_update`，显式零保持且不改写本块 INSERT 开关。

## 边界

本块只接受三个上述模式成员及其已描述语义。`STRICT_ALL_TABLES`、`ONLY_FULL_GROUP_BY`、其它 MO 默认模式、完整 SQL mode、GLOBAL 写入及持久化、数值 SET、INSERT IGNORE、LOAD DATA、`auto_increment_increment`、ODKU 自增列更新和分布式序号不在本块范围。LOAD DATA 文件中的会话赋值及恢复可以作为依赖通过，不代表 LOAD DATA 已执行。

没有新增依赖、存储字段、存储格式、ABI、wire、spill 或预算变化；最大格式 v68，ABI 14，feature bits 31。现有 4 MiB 内部读/重塑预算和 16 MiB 写集边界不变。真实断电、满盘及跨进程恢复不由本块声明验证。

## 聚焦验证

新增 `session_sql_mode.rs` 四个集中测试。产品改动前四项均以 exit 101 失败：SET sql_mode 返回 1235，`SET @old_sql_mode=@@sql_mode` 返回用户变量名错误。实现后覆盖会话隔离、大小写/重复成员规范化、原子拒绝、DEFAULT、用户变量与标量表达式、普通和预编译 DML、SELECT NULL、signed/unsigned 显式零、LAST_INSERT_ID、高水位、INSERT SELECT、ODKU、多自增列、UPDATE、持久/临时表、自治 ROLLBACK 和重开。最终 Rust、构建、静态检查及官方逐文件结果见 `docs/mo-regression.md` 与本块机器审计。
