# ADR 0138：会话 auto_increment_offset 与建表起始序号

- 日期：2026-11-18
- 状态：Implemented（有界共同机制；集中验收已完成）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/frontend/variables.go` 将 `auto_increment_offset` 定义为动态整数变量，默认值 1，合法范围 1–65535。`SystemVariableIntType::Convert` 接受范围内的整数、整值浮点和整数字符串，其他值返回整数转换错误。

`pkg/sql/plan/build_ddl.go::buildCreateTable/getAutoIncrementOffsetFromVariables` 在建立表定义时读取会话变量；值大于 1 时把 `value - 1` 写入 `TableDef.AutoIncrOffset`。随后的非零表级 `AUTO_INCREMENT` 选项以 `option - 1` 覆盖该值。`pkg/incrservice/types.go::GetAutoColumnFromDef` 把这个建表偏移传给每个自增列，步长仍为 1。因此变量在 CREATE TABLE 时固定到序号元数据，后续改变变量不会重写已有表的下一个值。

Rust 原来把 `@@auto_increment_offset` 固定读为 1，会话赋值返回 1235；`write.rs` 只从表级选项初始化 `Sequences::create`。官方 `auto_increment17` 因而无法通过会话变量让新表分别从 10 和 100 开始。

## 决策

`Session` 保存独立的 `auto_increment_offset: u64`，新会话从 1 开始。`session_vars.rs` 接受无作用域修饰、SESSION、LOCAL 及 `@@session` 的直接字面量赋值；支持 DEFAULT、1–65535 的整数、整值浮点和整数字符串，非法值保持原会话值并返回固定 MO 的 20101 整数转换错误。参数化或 PREPARE 的 SET、表达式赋值及 GLOBAL 赋值继续明确拒绝。`variables.rs` 的未限定及 SESSION readback 返回当前会话值；GLOBAL readback 在本块未实现全局写入的边界下保持默认值 1。

该值经现有 `EvalContext` 传入普通执行、SQL PREPARE/EXECUTE 和会话临时表写路径。`write.rs` 在 CREATE TABLE 统一选择序号起点：非零表级 `AUTO_INCREMENT` 选项优先，否则使用当前会话偏移；表选项 0 不覆盖会话值。Rust 的 sidecar 直接保存下一个可分配值，所以传入起点本身，对应 MO 保存 `value - 1` 后再分配的表示差异。

已有表继续使用 `sequences.redb` 中的当前高水位，之后的 SET 不影响它。自动值、LAST_INSERT_ID、自治提交、冲突和业务 ROLLBACK 产生的序号空洞、持久表重开以及临时表生命周期全部复用原 owner。新会话及进程重开后的新会话恢复默认偏移 1；持久表已经固定的序号不重置。

## 边界

接受会话级 `auto_increment_offset` 的直接赋值、readback、DEFAULT、合法值校验、会话隔离，以及其对持久和临时 AUTO_INCREMENT 表建表起点的共同作用；覆盖非零表选项优先、零选项回退、SQL PREPARE 写入、LAST_INSERT_ID、自治回滚高水位和重开。

GLOBAL 赋值与全局变量持久化不在本块，`auto_increment_increment` 仍只支持默认值 1 的读取。完整 AUTO_INCREMENT、BIGINT 大起始值、signed TINYINT 起始值 254、耗尽诊断、小数显式赋值截断、ODKU 自增更新、NO_AUTO_VALUE_ON_ZERO 和分布式序号保持独立边界。

没有新增依赖、存储字段、存储格式、ABI、wire 或 spill；最大格式 v68，ABI 14，feature bits 31。现有 4 MiB 内部读/重塑预算和 16 MiB 写集边界不变。真实断电、满盘及跨进程恢复不由本块声明验证。

## 聚焦验证

新增 `auto_increment_offset.rs` 三个测试在旧实现上均因 SET 返回 1235 而失败；实现后覆盖上述会话、建表、临时表、PREPARE、事务和重开路径。最终 17 个 Rust 集中目标为 **86 通过、0 失败、4 个旧 reader 条件忽略**。冻结二进制 `bfa5ea308394593b14c786e943fe0559548003238e4f53b47cf6311f53b5b81b` 串行回放五份官方原文件，主文件由 **287 成功/34 失败** 变为 **292/29**，只解除第 **431、434、436、439、442** 行，旧成功丢失、新增失败及共同错误块变化均为 0；另四份 success/error 与同 HEAD 基线逐字一致。完整结果见 `docs/mo-regression.md` 和 `compatibility/results/2026-11-18-auto-increment-offset-final-audit-macos-arm64.json`。
