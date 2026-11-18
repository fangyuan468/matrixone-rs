# ADR 0145：ODKU 非唯一自增列更新与共同高水位

- 日期：2026-11-19
- 状态：Implemented（有界共同机制；最终验收范围见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/build_insert.go` 将 ODKU 冲突结果接入更新计划；`pkg/sql/plan/build_dml_util.go::buildUpdatePlans` 在含自增列的 ODKU 更新流中接入 `PRE_INSERT(IsNewUpdate=true)`。`pkg/sql/colexec/preinsert/preinsert.go::shouldConvertZeroToNull` 对更新流保留显式零，`pkg/incrservice/column_cache.go::insertAutoValues/updateTo` 推进显式正数高水位。主键或唯一键目标仍由 `build_constraint_util.go` 在绑定期拒绝。

Rust 已让普通 UPDATE 通过 `Sequences::record_update/advance_update` 复用自治序号 sidecar，但 ODKU 的预绑定和冲突行投影都以 `allow_auto_increment=false` 调用 UPDATE 绑定，连非唯一自增列也一并拒绝。仅放开绑定会漏掉冲突替换后的高水位。

## 决策

ODKU 继续复用 `update_assignments` 和 `updated_row`，允许更新不属于主键或唯一索引的整数自增列。既有唯一目标检查先于该放行，主键、唯一键及重复赋值的拒绝不变。候选行仍先经过 `Sequences::fill`，因此候选分配、显式正数、`NO_AUTO_VALUE_ON_ZERO` 和 `LAST_INSERT_ID` 保持原语义。

`DuplicateState` 新增按列高水位暂存。每次冲突替换后，以实际更新行和实际赋值的自增列调用普通 UPDATE 的 `Sequences::record_update`；多行连续冲突只保留各列最大正数。全部候选完成冲突状态处理后、二级索引校验和行写入前，统一调用 `advance_update`，沿用 Immediate 自治提交。业务 ROLLBACK 回滚行和索引，不回退已推进的序号。

显式零和 signed 负数保留在结果行且不推进高水位；较小正数和 no-op 不降低高水位。NULL 继续走 UPDATE 的非空约束并返回 3819，不改用 INSERT 自动生成。`BIGINT UNSIGNED` 的 `u64::MAX` 及零耗尽哨兵复用原实现。持久表、会话临时表、SQL PREPARE、重开和语句原子性均走原 owner。

## 边界

本块只接受 ODKU 更新非主键、非唯一键的整数自增列及其共同高水位。主键或唯一键更新、非常量 NULL 的自动生成、外键、分区、完整 AUTO_INCREMENT、`auto_increment_increment`、分布式序号和多写者不在范围内。

没有新增依赖、存储字段、存储格式、ABI、wire、spill 或预算变化；最大格式 v68，ABI 14，feature bits 31。现有 4 MiB 内部读预算和 16 MiB 写集边界不变。真实断电、满盘、跨进程恢复和分布式序号语义不由本块声明验证。

## 聚焦验证

`on_duplicate_key.rs` 新增四个测试，覆盖 `VALUES()` 与表达式、显式零/负数、小值及 no-op、多自增列、SQL PREPARE、业务 ROLLBACK、重开、临时表、NULL 错误原子性、无符号耗尽及主键/唯一键目标守护；`auto_increment_update.rs` 的普通 UPDATE 守护保留。聚焦两目标为 13/13，最终 20 个集中目标为 104 通过、0 失败、4 个既有旧 reader 条件忽略。

最终冻结程序 SHA256 为 `7c4992d94d826f67fae5160d57c9b6861178ff4bd38a06e16062cc1841b788cd`。五份未改官方文件以同一副本串行回放，success/error 均与同 HEAD 基线逐字一致，新增/丢失成功、新增失败行及共同错误块变化均为 0；这些文件没有新路径的直接组合，只作相邻行为守护。最终命令、逐文件计数、覆盖边界和集中测试结果见 `docs/mo-regression.md`，完整证据见 `compatibility/results/2026-11-19-odku-auto-increment-update-final-audit-macos-arm64.json`。
