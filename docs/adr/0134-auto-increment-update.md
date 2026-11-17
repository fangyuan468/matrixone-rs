# ADR 0134：UPDATE 自增列显式赋值与高水位

- 日期：2026-11-17
- 状态：Confirmed（有界单机共同机制；`4c966cc7…` 冻结候选的集中验收见 `docs/mo-regression.md` 的 2026-11-17 记录及[机器审计](../../compatibility/results/2026-11-17-auto-increment-update-final-audit-macos-arm64.json)）。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/bind_update.go::bindUpdate` 标记实际赋值的自增列，在更新投影后接入 `PRE_INSERT(IsNewUpdate=true)`。`pkg/sql/colexec/preinsert/preinsert.go::shouldConvertZeroToNull` 对该路径保留显式零，`pkg/incrservice/column_cache.go::insertAutoValues/updateTo` 只推进显式正数高水位，不为普通 UPDATE 的零或负数分配序号。

Rust 已在 INSERT 中实现自主提交的 `sequences.redb`，并在单表、JOIN、多目标、UPDATE FROM 和有序 UPDATE 中实现原始行投影、主键替换、唯一索引及原子写入，但两个 UPDATE 绑定入口仍一律拒绝自增列。简单放开绑定会遗漏高水位，并可能把 INSERT 的零／NULL 生成规则误用到 UPDATE。

## 决策

普通 UPDATE 允许给已存在的整数自增列赋显式值；ODKU 的自增冲突更新保持既有拒绝。直接单表扫描与物化 UPDATE 在每个实际目标的表达式求值后、主键和唯一索引校验前调用同一个 `Sequences::advance_update`。扫描时 `record_update` 只保留每个已赋值自增列的正数高水位，不暂存整行。

显式零保持为零，负数不推进序号；正数把对应 sidecar next 至少推进到该值加一。多自增列按实际赋值列独立推进，no-op 行也经过同一高水位计算。`BIGINT UNSIGNED` 的零耗尽哨兵保持不变，显式 `u64::MAX` 使后续自动生成按既有规则报告耗尽。UPDATE 结果中的 NULL 由写层按非空约束拒绝；INSERT 仍绕过该分支并由 `fill` 自动生成。本块不接受 MO 对非常量 NULL 表达式可能进行的 UPDATE 自动生成。

sidecar 继续使用 Immediate 自主提交：后续主键、唯一索引冲突或业务事务 ROLLBACK 只回滚行和索引，不回退已经推进的高水位。所有目标仍在同一 redb 主事务中完成校验和原子写入。高水位按语句、按目标批量提交，不在逐行扫描中持有 sidecar 写事务。

## 与 MO 的具体差别和边界

MO 使用计划树、PRE_INSERT 向量算子和 incrservice 区间缓存；Rust 复用行式 UPDATE、现有 sidecar 和紧凑的列高水位，没有移植计划树、向量执行器或区间缓存，也没有把序号合并进业务事务。

接受普通单表、带 ORDER BY/LIMIT 的单表、JOIN、多目标及 UPDATE FROM 的显式自增列赋值，覆盖主键及非主键、多自增列、SQL PREPARE、冲突、回滚和重启。完整 AUTO_INCREMENT、ODKU 自增更新、非常量 NULL 表达式的 UPDATE 自动生成、NO_AUTO_VALUE_ON_ZERO、临时关系写入和通用大规模流式 UPDATE 不在本块。内部 SELECT/JOIN 保持 4 MiB 物化预算，写集保持 16 MiB，无 spill。

无新增依赖、存储字段、存储格式、ABI 或 wire 变化；最大格式 v68，ABI 14，feature bits 31。真实断电、满盘、两文件同恢复点、跨格式迁移和分布式序号语义未验证。
