# MO 全功能缺口账本

**Confirmed（2026-11-13）：** 日期时间字段提取最终二进制已取得 72 领域、1009 份官方原文件报告，234 份含异常文件隔离复跑后的混合口径为 **45 通过、952 失败、7 上游忽略、4 异常、1 未执行**；另有两份失败文件清理写事务冲突。混合结果不是跨领域端到端执行，完整状态与聚类见[全量回归](mo-regression.md#2026-11-13-日期时间字段提取二进制全量与隔离复跑)。函数、通用 SQL、表达式、约束和 ALTER 的拒绝覆盖不同依赖；几何、JSON、字符串、连接、权限及存储等目标均保留。

**Confirmed（2026-11-13）：** 日期时间字段提取已有有限子集；最终二进制的 33 份目标原文件为 3 通过、30 失败，此前 42 份通过项保持，目标同夹具新增 313 次匹配、丢失 0 次。目标文件无异常或基础设施错误，守护范围中的其他文件仍有异常或未执行项；这不是全量结果。完整日期时间转换、持久视图及元数据仍待对齐；TIME `HOUR` 的固定源码与隔离镜像行为不同，详见 [ADR 0118](adr/0118-temporal-components.md) 和[阶段回归](mo-regression.md#2026-11-13-日期时间字段提取阶段回归)。

**Confirmed（2026-11-13）：** 有限整数和浮点标量 `/`、`DIV`、`%`、`MOD` 及默认严格写入的除零行为已实现；精确十进制表达式、部分混合类型、动态 SQL 模式及持久视图仍有缺口。1009 份原文件的领域运行与 234 份异常文件隔离复跑的混合口径为 **42 通过、955 失败、7 上游忽略、4 异常、1 未执行**，另有两份清理写冲突，既有 42 份通过项保持；混合结果不是跨领域端到端执行。45 份目标在同夹具新增 162 次匹配、丢失 0 次，均仍失败。详见 [ADR 0117](adr/0117-scalar-division.md) 和[全量回归](mo-regression.md#2026-11-13-标量除法二进制全量与隔离复跑)。

**Confirmed（2026-11-13）：** 数值 `CAST` 有[整数和浮点子集](adr/0116-numeric-cast.md)，支持部分字符串和数值来源及 SIGNED/UNSIGNED 别名。该二进制对 1009 份原文件均取得领域报告，并隔离复跑 234 份含异常文件；混合口径为 **42 通过、955 失败、7 上游忽略、4 异常、1 未执行**，另有两份清理写冲突，既有 42 份通过项保持。混合结果不是一次跨领域端到端运行，仍含异常语句；11 份声明系统身份的补跑均失败但异常为零。完整类型转换、浮点文本语法、持久视图和错误/元数据仍待对齐，详见[全量回归与聚类](mo-regression.md#2026-11-13-数值-cast-二进制全量与隔离复跑)。

**Confirmed（2026-11-13）：** 非相关整数 `generate_series` 通过既有查询及逐表权限路径支持有限 SELECT、JOIN 和 INSERT SELECT；10 万行、准备参数、极值和权限撤销有定向覆盖。1009 份官方原文件的混合口径为 42 通过、955 失败、7 上游忽略、4 异常、1 未执行；另有 2 份清理写冲突，之前 41 份通过项保持。同范围可比的 232 份文件新增 43 次匹配、丢失 10 次，丢失涉及数据准备成功后触发扫描及连接预算。[回归口径](mo-regression.md#2026-11-13-整数系列二进制全量与隔离复跑)。日期时间系列、相关 APPLY、其他表函数、通用 `CAST(... AS BIGINT)` 和大结果流式执行仍缺失，原 `function/table_func_generate_series.test` 仍有不一致；详见 [ADR 0115](adr/0115-integer-series.md)。

**Confirmed（2026-11-13）：** 大对象删表、删库、截表和删索引改用事务内范围清理，不再受原有行或索引键物化预算限制；redb 本身资源成本、取消边界及并发差异仍在。480 份相关或守护官方原文件中 41 通过、421 失败、1 上游忽略、16 异常、1 未执行，另有一份同步连接错误；此前 41 份通过项保持，529 份本阶段未选。`window/window.sql` 中此前丢失的两条删除重新匹配，两个事务插入文件未再出现删库清理错误但仍失败。详见 [ADR 0114](adr/0114-range-cleanup.md) 与[阶段回归](mo-regression.md#2026-11-13-事务范围清理阶段回归)。

**Confirmed（2026-11-13）：** 有界 `INSERT ... SELECT` 复用同一事务视图及目标写入、索引约束和来源鉴权；自读、空结果列数、预处理、权限撤销和失败原子性已有定向覆盖。CTE、UNION、表函数、IGNORE、冲突更新、完整类型转换和大结果 spill 仍待实现；4 MiB 来源结果预算及所测参考差异见 [ADR 0113](adr/0113-insert-select.md)。该版 1009 份官方原文件均有领域报告，234 份含异常文件隔离复跑后的混合口径 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），5 份另有基础设施错误，既有 41 份通过项保持。该口径不是跨领域端到端执行；同夹具可比的 153 份目标新增 258 次匹配、丢失 4 次，当时涉及删表和删库超过扫描预算、并发事务重试不同。删除路径后续调整见 [ADR 0114](adr/0114-range-cleanup.md)。详见[全量回归](mo-regression.md#2026-11-13-insert-select-二进制全量与隔离复跑)。

**Confirmed（2026-11-13）：** TIME 二进制的 72 领域和 234 份异常文件隔离复跑覆盖 1009 份官方原文件；混合口径 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突，既有 41 份通过项保持。混合结果不是跨领域端到端执行；直接拒绝 INSERT 查询来源涉及 205 份文件，包含表函数等其他未实现的前置条件，不可按文件数推算收益。[逐文件与聚类](mo-regression.md#2026-11-13-time-二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** TIME 列和协议已有有限子集；最终二进制的 114 份相关及守护原文件为 **41 通过、73 失败**，此前 41 份通过项保持，另 895 份未在该二进制上重跑，214 条异常集中于一份测试身份不匹配文件。空字符串结果和原 result 存在影响数据的差异，完整转换、函数、算术及协议仍有缺口；格式 v60 不可降级，见 [ADR 0112](adr/0112-time-columns.md) 和[阶段回归](mo-regression.md#2026-11-12-time-列阶段回归)。

**Confirmed（2026-11-12）：** 主键更新二进制的 72 领域和 234 份异常文件隔离复跑覆盖 1009 份官方原文件；混合口径 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），3 份另有同步或清理错误，既有 41 份通过项保持。混合口径不是跨领域端到端执行；主键/自增更新及重复赋值共用拒绝仍涉及 9 份，无精度 `TIME` 拒绝涉及 36 份，原因可重叠或连锁，不能按文件数预测收益。[逐文件与聚类](mo-regression.md#2026-11-12-主键更新二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 非自增单列主键更新和从旧行计算赋值已有有限实现；主键、二级索引及事务故障恢复经过定向验证。121 份相关及守护原文件 **41 通过、80 失败**，此前 41 份通过项保持，其他 888 份本阶段未重跑；48 份目标在相同夹具下新增 177 次匹配、丢失 0 次。自增列更新、复合主键、外键、UPDATE JOIN、完整转换与错误等仍缺失；详见 [ADR 0111](adr/0111-primary-key-update.md) 和[阶段回归](mo-regression.md#2026-11-12-非自增单列主键更新阶段回归)。

**Confirmed（2026-11-12）：** 字符串截取二进制的 72 领域和 234 份异常文件隔离复跑覆盖 1009 份官方原文件；混合口径为 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），另有 3 份同步或清理错误，且仍有异常语句。该混合口径不是跨领域端到端执行。直接拒绝主键/自增更新或重复赋值涉及 48 份文件，`TIME` 无精度类型拒绝涉及 36 份；类别混杂且可连锁，不可按文件数推算收益。[全量回归与聚类](mo-regression.md#2026-11-12-字符串截取二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 字符串截取及左右截取已有有界子集。95 份相关及守护原文件 **41 通过、54 失败**，此前 40 份通过项保持并新增一份通过；其他 914 份本阶段未重跑。23 份目标同夹具新增 193 次匹配、丢失 0 次，不能视为完整字符串功能对齐。DECIMAL 等转换、持久视图、字符集和部分元数据仍有缺口，详见 [ADR 0110](adr/0110-string-slices.md) 与[原 case 记录](mo-regression.md#2026-11-12-字符串截取阶段回归)。

**Confirmed（2026-11-12）：** `LTRIM`、`RTRIM`、`REVERSE`、`UPPER`/`LOWER` 及别名已有有界子集。92 份相关及守护原文件 **40 通过、52 失败**，此前 40 份通过项保持；其他 917 份本阶段未重跑。20 份目标同夹具新增 59 次匹配、丢失 0 次，不能视为完整字符串功能对齐。DECIMAL 等隐式转换、持久视图、字符集及部分元数据仍有缺口，详见 [ADR 0109](adr/0109-string-transformations.md) 和[原 case 记录](mo-regression.md#2026-11-12-字符串转换阶段回归)。

**Confirmed（2026-11-12）：** 删列与重命名二进制对 72 领域的 1009 份官方原文件均取得报告，并隔离复跑 234 份含异常文件。混合口径 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份清理写事务冲突与失败文件重叠；此前 40 份通过项保持。混合口径不是一次跨领域端到端运行。函数未实现涉及 333 份、表达式未实现 151 份，类别及连锁失败可重叠；详见[全量记录](mo-regression.md#2026-11-12-删列与重命名二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 单列删除与重命名已有有限实现，调整行、索引、自增槽位和嵌套通配视图。113 份相关及守护原文件 **40 通过、73 失败**；另 896 份本阶段未重跑，214 条异常源于一份文件的系统测试会话连接失败。41 份目标同夹具新增 147 次匹配、丢失 0 次，不能视为完整 ALTER 对齐。MODIFY/CHANGE、多列、外键、复合主键、完整视图依赖、大表在线变更及迁移回退仍是缺口，详见 [ADR 0108](adr/0108-alter-column-reshape.md) 和[原 case 记录](mo-regression.md#2026-11-12-删列与重命名阶段回归)。

**Confirmed（2026-11-12）：** 在自增列前加列后，计数器身份随 schema 保持稳定，不再因列位置变化而使实例停止；首次使用稳定槽位需升级至 v59，旧程序拒读，已由旧程序错误重排的 schema 不能自动推断修复。122 份相关及守护原文件为 **40 通过、82 失败**，此前 40 份通过项保持，其余 887 份本阶段未重跑；主口径含 417 条会话连接失败后的异常，三份声明系统身份的文件另行补跑后异常为零但仍失败。自增预分配、其他 ALTER 及迁移仍有缺口，具体风险和证据见 [ADR 0107](adr/0107-stable-sequence-columns.md) 与[阶段回归](mo-regression.md#2026-11-12-加列自增计数器阶段回归)。

**Confirmed（2026-11-12）：** 谓词子查询二进制已完成 72 领域、1009 份官方原文件报告及 234 份异常文件隔离复跑。混合口径 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写事务冲突；此前 40 份通过项保持。混合结果不是一次跨领域端到端运行，原 case/result 和资源摘要未变；完整状态、基础设施错误和共同根因见[全量记录](mo-regression.md#2026-11-12-谓词子查询二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 独立 `EXISTS`、`NOT EXISTS` 和单列 `IN`、`NOT IN` 谓词子查询有有限实现，相关及行值子查询、完整转换、写入和持久视图仍缺失。125 份相关及守护原文件为 **40 通过、85 失败**，此前 40 份通过项保持；66 条后续语句因三个原文件的租户连接失败而异常，另 884 份未在本阶段重跑。事务视图、逐对象鉴权、逻辑预算与差分见 [ADR 0106](adr/0106-independent-predicate-subqueries.md) 和[阶段回归](mo-regression.md#2026-11-12-独立谓词子查询阶段回归)。

**Confirmed（2026-11-12）：** `SHOW DATABASES` 和 `SHOW TABLES` 的 `LIKE`、有限 `WHERE` 与指定库已有子集；93 份相关及守护原文件为 **40 通过、53 失败**，此前 40 份通过项保持，其余 916 份未在本阶段重跑。`SHOW FULL TABLES`、完整目录元数据、参数化过滤、快照和发布订阅等仍缺失；参考、权限与资源边界见 [ADR 0105](adr/0105-show-catalog-filters.md)，详细口径见[阶段回归](mo-regression.md#2026-11-12-数据库与表目录过滤阶段回归)。

**Confirmed（2026-11-12）：** DISTINCT 二进制完成 72 领域、1009 份官方原文件的领域运行及 234 份含异常文件隔离复跑；混合口径 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），与文件状态重叠的基础设施错误为 3 份。补充隔离复跑显示其中一份连接超时不再出现，另一份清理写冲突仍存在；两份原文件均未通过。原输入及资源未变，既有 40 份通过项保持；混合口径不是一次跨领域端到端运行，详见[全量记录](mo-regression.md#2026-11-12-distinct-二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 普通 `SELECT DISTINCT` 的有限标量去重已用于单表、普通表连接、聚合和单派生来源；147 份相关及守护原文件为 **40 通过、107 失败**，此前 40 份通过项保持，另 862 份未在本阶段重跑。214 条异常集中在一份文件的系统会话夹具，使用原文件声明的身份补跑后异常为零但仍失败；范围、资源上限、参考和剩余缺口见 [ADR 0104](adr/0104-select-distinct.md) 与[阶段回归](mo-regression.md#2026-11-12-select-distinct-阶段回归)。

**Confirmed（2026-11-12）：** 派生表二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突。此前 40 份通过项保持；混合口径不是一次跨领域端到端运行。详见[全量记录](mo-regression.md#2026-11-12-派生表二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 单个非 LATERAL 派生来源已有有界实现，支持嵌套、列别名、内层普通表连接、既有聚合和逐表鉴权；163 份相关及守护原文件为 **40 通过、123 失败**，此前 40 份通过项保持，其余 846 份未在该阶段选择中重跑。当时外层 JOIN、相关及表达式子查询、CTE、UNION、DISTINCT 和持久视图尚未实现；此后 DISTINCT 已补子集，物化预算和元数据差异见 [ADR 0103](adr/0103-derived-table-sources.md) 与[阶段回归](mo-regression.md#2026-11-12-派生表阶段回归)。

**Confirmed（2026-11-12）：** 条件表达式二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突。此前 38 份通过项保持；混合口径不是一次跨领域端到端运行。实际“子查询未实现”涉及 54 份，派生表或表函数拒绝涉及 98 份；类别和连锁错误可重叠。11 份原文件声明系统测试身份的补充回放均失败但异常为零，与主统计分开；详见[全量记录](mo-regression.md#2026-11-12-条件表达式二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** `CASE`、`IF`、`IFNULL`、`COALESCE`、`NULLIF` 的整数、文本、布尔和 NULL 子集已接入标量查询、过滤和写入谓词。100 份相关及守护原文件为 **40 通过、60 失败**，此前 38 份通过项保持；其他 909 份未在该阶段选择中重跑。完整类型转换、混合布尔/整数比较、有符号/无符号结果、持久视图及预处理类型推断仍有缺口；参考与取舍见 [ADR 0102](adr/0102-conditional-expressions.md)，具体结果见[阶段回归](mo-regression.md#2026-11-12-条件表达式阶段回归)。

**Confirmed（2026-11-12）：** LIKE/NOT LIKE 的有限文本、NULL、过滤、连接和写入谓词，以及 ASCII ILIKE、预处理参数和普通字符串中 `\_`/`\%` 的解析已有子集。96 份相关及守护原文件为 **38 通过、58 失败**，此前 37 份通过项保持；其他 913 份未在该阶段选择中重跑。持久视图中的 LIKE、非 ASCII ILIKE、显式 ESCAPE、完整类型转换及排序规则仍未对齐；见 [ADR 0101](adr/0101-like-and-string-escapes.md) 和[阶段回归](mo-regression.md#2026-11-12-like-阶段回归)。

**Confirmed（2026-11-12）：** BETWEEN 二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **37/960/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突。此前 37 份通过项保持；混合口径不是一次跨领域端到端运行。函数、表达式、子查询未实现分别涉及 338、160、54 份；派生表或表函数拒绝涉及 98 份，类别及连锁错误可重叠。[全量记录](mo-regression.md#2026-11-12-between-二进制全量与隔离复跑)记录了 LIKE 及解析器共同根因。

**Confirmed（2026-11-12）：** `BETWEEN` / `NOT BETWEEN` 已接入有界标量比较、过滤、连接及写入谓词；元组、完整隐式转换、错误和持久视图定义仍有缺口。121 份相关及守护原文件为 37 通过、84 失败，此前 37 份通过项保持；其他 888 份未在该阶段选择中重跑。完整限制与参考见 [ADR 0100](adr/0100-bounded-between.md)，官方逐文件证据见[阶段回归](mo-regression.md#2026-11-12-between-阶段回归)。

**Confirmed（2026-11-12）：** 普通表连接二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **37/960/7/4/1**（通过/失败/上游忽略/异常/未执行），三份另有同步超时或清理写冲突。领域口径及混合口径的语句异常仍分别为 29441 和 2029；混合结果不是一次跨领域端到端执行。此前 35 份通过项保持。实际错误中函数、表达式、子查询分别涉及 337、180、54 份；派生表或表函数拒绝涉及 98 份。类别重叠且可能连锁，不能直接推算修复收益；详见[全量记录](mo-regression.md#2026-11-12-普通表连接二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 普通表的有界连接子集已实现，阶段回归的 99 份原文件为 36 通过、63 失败，其他 910 份未在该阶段选择中重跑；先前 35 份通过项保持。110 条异常来自一份文件的显式测试身份与默认夹具不符；用该文件声明的身份补跑后进入比较但仍失败。连接视图/系统表、USING/NATURAL、混用逗号与 JOIN、派生表、spill 和完整资源治理等仍是缺口，参见 [ADR 0099](adr/0099-bounded-table-joins.md)与[阶段证据](mo-regression.md#2026-11-12-普通表连接阶段回归)。

**Confirmed（2026-11-12）：** 数值聚合二进制的 1009 份原文件已完成领域报告；234 份含异常文件全部隔离复跑。混合口径通过/失败/上游忽略/异常/未执行为 **35/962/7/4/1**，另有两份清理写冲突与文件状态重叠；不是一次跨领域端到端运行。此前 35 份通过项保持；本轮实际错误中 JOIN 拒绝涉及 155 份、多 FROM 拒绝 78 份、函数未实现 334 份；类别可重叠且可能连锁失败。完整口径和证据见[全量记录](mo-regression.md#2026-11-12-数值聚合二进制全量与隔离复跑)。

目标是固定版本 MO 的完整对外能力，而非现有应用 SQL 的子集。能力状态和已经实现的细节以
[兼容矩阵](compatibility.md)为准；阶段门禁见[路线图](roadmap.md)，原始回归记录见
[mo-regression](mo-regression.md)。本表是实施队列，不代表任何整类能力已验收。

基准为 `matrixorigin/matrixone@f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 和官方
`mo-tester@309a0ca650e0c55e90292767fd61e4976818d66d`；以下用例路径均相对其
`test/distributed/cases/`，同目录 `.result` 是原始预期。列出的文件是入口和代表样例，
不是限定范围；每项实施时须跑受影响的原始 case/result，记录失败、上游忽略和未执行，
不改预期或把自写测试当作替代。源码与本机 4.2.8 镜像是否同版仍为 Unverified。

## 当前最大的执行阻塞

**Confirmed（2026-11-12）：** 字符串函数最终二进制对 1009 份原文件完成 72 领域报告；领域口径 23/751/7/227/1，234 份异常文件隔离复跑后的混合口径 35/962/7/4/1（通过/失败/上游忽略/异常/未执行），语句 40016/53078/1179/2029。2 份清理写冲突与文件状态重叠，混合结果不是一次跨领域端到端运行；35 份既有通过项保持。详见[全量记录](mo-regression.md#2026-11-12-字符串函数二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 关系别名二进制对全部 1009 份原文件完成领域报告，领域口径 23/751/7/227/1；234 份含异常文件隔离复跑后的混合口径为 35/962/7/4/1（通过/失败/上游忽略/异常/未执行），语句 39960/53134/1179/2029。两份清理写冲突与文件状态重叠，混合结果不是一次跨领域端到端运行。全部原 case/result 摘要未变，具体口径和剩余异常见[全量记录](mo-regression.md#2026-11-12-关系别名二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 关系别名的全量混合报告中，函数未实现涉及 356 份、表达式未实现 173 份，JOIN 拒绝涉及 155 份，派生表/表函数拒绝涉及 98 份。长度及拼接函数名与未实现函数错误共现 219 条、涉及 64 份文件；各类可重叠且可能有连锁失败。字符串、整数、BOOL、DATE 和 NULL 的有界子集现已实现，完整转换、持久视图及字段标签仍未完成；参考和取舍见 [ADR 0097](adr/0097-string-functions.md)，[实际聚类](../compatibility/results/2026-11-12-alias-full-suite-clusters-macos-arm64.json)不等于通过收益。

**Confirmed（2026-11-12）：** 单来源关系别名和列限定已有有限实现；相关及守护原文件 96 份为 35 通过、61 失败，此前 35 份通过项保持，另 913 份未在新二进制上重跑。完整 JOIN、子查询和派生表仍未完成；详见[阶段回归](mo-regression.md#2026-11-12-单来源关系绑定阶段回归)。

**Confirmed（2026-11-12）：** 显式事务 DDL 二进制的 72 领域 1009 份文件均有报告；领域口径为 23/751/7/227/1，234 份异常文件隔离复跑后的混合口径为 35/962/7/4/1（通过/失败/上游忽略/异常/未执行），语句匹配/不一致/忽略/异常为 39924/53170/1179/2029。3 份同步连接超时或清理写冲突与文件状态重叠。混合口径不是跨领域端到端执行；详见[全量回归](mo-regression.md#2026-11-12-显式事务-ddl-二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 显式事务 DDL 新二进制的 101 份相关及守护文件为 35 通过、66 失败，其余 908 份本阶段未重跑；32 份历史通过项保持。89 条异常均来自一个文件的测试会话身份不匹配，该文件使用其声明的测试身份补跑后仍有 39 条不一致。与旧二进制比较的一条删库匹配因单写者冲突造成后续状态差异而减少；详见[阶段回归](mo-regression.md#2026-11-12-显式事务-ddl-阶段回归)。

**Confirmed（2026-11-12）：** 删除索引后二进制的 72 领域 1009 份文件均有报告：领域口径 20 通过、754 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 32/965/7/4/1，语句 39510/53584/1179/2029。23 份含异常语句，2 份清理写冲突与文件状态重叠。混合口径不是一次跨领域端到端执行；详见[全量回归](mo-regression.md#2026-11-12-删除索引后二进制全量回归)。

该报告的实际未实现错误涉及函数 356 份、表达式 210 份、连接/别名/表函数 247 份、外键 66 份；显式事务 DDL 拒绝有 179 条/37 份。各类别可能重叠或包含连锁错误，不能直接推定修复收益。显式事务中的有限库、表、视图及索引 DDL 已按 [ADR 0095](adr/0095-explicit-transaction-ddl.md) 接入已有 redb 事务；完整并发、授权 DDL 与失败语义仍须继续验证。逐项分类见[机器证据](../compatibility/results/2026-11-12-drop-index-full-suite-clusters-macos-arm64.json)。

**Confirmed（2026-11-12）：** 对已有行创建索引后二进制的 72 领域 1009 份文件均有报告：领域口径 20 通过、754 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 32/965/7/4/1，语句 39470/53624/1179/2029。此前 31 份通过项保持；23 份含异常语句、2 份清理写冲突与文件状态重叠。混合报告不是一次跨领域端到端运行；详见[全量回归](mo-regression.md#2026-11-12-对已有行创建索引后二进制全量回归)。

删除索引阶段先重跑 81 份相关及守护文件，32 通过、49 失败；32 份历史通过项保持。该阶段报告的 928 份未重跑项随后在本节首段的删除索引二进制全量运行中得到记录；详见[阶段回归](mo-regression.md#2026-11-12-删除索引阶段回归)。

此前对已有行建索引的阶段回归另有 101 份相关及守护文件：32 通过、69 失败；89 条异常另用原文件 dump 夹具补跑后进入比较。两条先前匹配因新建成功而 DROP INDEX 当时尚未实现变为不一致；详见[阶段回归](mo-regression.md#2026-11-12-对已有行创建索引阶段回归)。

全量混合报告的未实现错误聚类涉及函数 356 份、表达式 210 份、连接/别名/表函数 247 份，外键 66 份；`SHOW` 的 `ShowVariable` AST 涉及 111 份，包含不同 SHOW 语句而非单一系统变量根因。同一文件可重叠，且可能有前置或连锁错误；进一步分类见[机器证据](../compatibility/results/2026-11-12-create-index-full-suite-clusters-macos-arm64.json)。函数名是 SQL 共现而非已证实的失败函数；实施时须核实实际语义与依赖。建表时有限普通/唯一索引、有限 SHOW INDEX 和对已有行创建索引已落地；优化器、ALTER INDEX、单项 INDEX 权限和完整约束仍缺失，见 [ADR 0091](adr/0091-secondary-indexes.md)、[ADR 0092](adr/0092-show-index.md)、[ADR 0093](adr/0093-create-index.md) 和 [ADR 0094](adr/0094-drop-index.md)。

**Confirmed（2026-11-12）：** JSON 二进制的 72 领域全部 1009 份文件均有报告，领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 31/966/7/4/1，语句 37601/55493/1179/2029。此前 31 份通过项保持；23 份含异常语句、2 份有清理写事务冲突。另以不同的 root/dump 夹具补充回放 11 份，均仍失败，原先完全异常的 `clone_dup.sql` 已进入比较。混合结果不是一次跨领域端到端运行；异常不能等同独立 SQL 缺陷，详见[全量回归](mo-regression.md#2026-11-12-json-二进制全量与隔离复跑)。

JSON 列已有[有限子集](adr/0090-json-columns.md)，比较、排序、函数和完整转换仍缺失。新报告中表约束、ALTER、列选项实际错误分别涉及 158、74、82 份；约束首个被拒项按 AST 分类为普通索引 80、唯一约束 48、外键 64、全文索引 9 份，另有 37 份实际遇到 `CREATE INDEX` 未实现。同一文件可属于多个类别，不能按数量推定通过数。索引须完整维护事务、数据和元数据，不能静默忽略声明；具体根因及逐项证据见[分类报告](../compatibility/results/2026-11-12-json-full-suite-clusters-macos-arm64.json)。

**Confirmed（2026-11-12）：** BIGINT UNSIGNED 阶段 72 领域的 1009 份文件均有报告，领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 31/966/7/4/1，语句 37145/55949/1179/2029。23 份含异常语句，2 份有清理写事务冲突；一次隔离复跑超时，延长时限后取得失败报告。显式 root 夹具的补充回放另行记录，混合结果不是一次跨领域端到端运行。详见[全量回归](mo-regression.md#2026-11-12-bigint-unsigned-子集与全量回归)。

BIGINT UNSIGNED 的 u64 值、单列主键、有限比较和自增、持久化及客户端已有[子集](adr/0089-unsigned-bigint.md)，完整转换、运算和 `LAST_INSERT_ID()` 等仍有缺口。本次实际建表/加列错误中表约束涉及 158 份、ALTER 操作 74 份、列选项 82 份、JSON 55 份；类别与文件可重叠，约束和 ALTER 各含多种语义，不能把数量当作预计修复数。

**Confirmed（2026-11-12）：** BOOL 阶段 72 领域的 1009 份文件均有报告，领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后混合口径为 31/966/7/4/1，语句 36649/56445/1179/2029。混合口径中 23 份含异常语句，2 份有清理写事务冲突，显式 root 会话的 12 条语句仍未执行；混合结果不是一次跨领域端到端执行。BOOL 仅有[有限子集](adr/0088-boolean-columns.md)，非 0/1 整数赋值仍拒绝，详见[全量回归](mo-regression.md#2026-11-12-bool-列子集及全量回归)。

BOOL 阶段的实际建表/加列错误涉及表约束 158 份、ALTER 操作 74 份、BIGINT UNSIGNED 73 份、JSON 53 份；这是旧二进制统计。同一文件与多类错误可重叠，也可能有后续阻塞。此前表约束的逐语句分类见[机器证据](../compatibility/results/2026-11-12-defaults-table-constraint-clusters-macos-arm64.json)。

**Confirmed（2026-11-12）：** TIMESTAMP 阶段 72 领域的 1009 份文件有报告，领域口径为 18 通过、756 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后混合口径为 30/967/7/4/1，语句 36434/56660/1179/2029。混合结果包含 2 份准备/清理错误和 23 份含异常语句的文件；显式 root 夹具连接失败的 12 条语句仍未执行。混合口径不是一次跨领域端到端执行。TIMESTAMP 和会话时区仅有[有限子集](adr/0087-timestamp-session-time-zone.md)，夏令时边界仍与参考服务不同，详情见[全量回归](mo-regression.md#2026-11-12-timestamp-与会话时区阶段回归)。

**Confirmed（2026-11-12）：** DATETIME 阶段冻结二进制对 1009 份原 case 的 72 领域官方执行均有报告；领域口径为 18 通过、756 失败、7 上游忽略、227 异常、1 未执行。234 份含异常文件独立复跑后混合口径为 30/967/7/4/1，语句 35014/58080/1179/2029；2 份有准备/清理错误，与文件状态重叠。混合结果不是一次跨领域端到端执行，详见[全量回归](mo-regression.md#2026-11-12-datetime-二进制全量及隔离复跑)。

DATETIME 列、精度、单列主键和有限比较已有[子集](adr/0085-datetime-columns.md)。新混合报告的实际错误中，表约束和 ALTER 操作分别涉及 154、74 份，但各自混有多种语义；TIMESTAMP 类型涉及 103 份。列选项错误经 MySQL AST 解析后，首个被拒选项为字面量默认值的涉及 87 份，其他有 UNIQUE、COMMENT、表达式默认值等，见[分类证据](../compatibility/results/2026-11-12-datetime-ddl-option-clusters-macos-arm64.json)。这些文件可重叠，也可能继续被其他缺口阻断，不能当成修复后通过数。DATE 阶段另有影响数据的整数谓词/DELETE 对照差异，见 [ADR 0084](adr/0084-date-columns.md)。

字面量默认值已有[有限子集](adr/0086-literal-column-defaults.md)，动态表达式、完整类型转换和 ALTER 仍是缺口；上述 87 份的统计来自此前 DATETIME 二进制，不代表当前已解除的文件数。新二进制的[全量及隔离报告](mo-regression.md#2026-11-12-字面量默认值阶段回归)中，TIMESTAMP 缺失涉及 107 份；表约束错误经 AST 分类为外键 64、唯一约束 47、普通索引 80、全文索引 9 份，类别可重叠，且存在其他后续阻塞。
已按建表依赖聚类补 TINYINT/SMALLINT 的四种有符号和无符号窄整数，取值范围、持久格式和客户端边界见 [ADR 0079](adr/0079-narrow-integer-types.md)；随后补 INT UNSIGNED、MEDIUMINT 和整数声明宽度及所测元数据，详见 [ADR 0080](adr/0080-integer-32-types.md)。旧二进制混合报告中 403 条建表失败直接报告 CHAR 未实现，涉及 154 份文件；现已补 [CHAR 列子集](adr/0081-char-columns.md)，不能把 154 份当成已修复文件。同一报告中 193 份文件的 618 条错误直接报告 DECIMAL 建表或加列未实现，现已补[精确 DECIMAL 列子集](adr/0082-decimal-columns.md)，这些文件仍可能被完整 DECIMAL 算术、日期、字符语义及约束阻断。函数、语法/表达式和连接/事务是不同根因簇；不能将缺表连锁错误当作独立修复收益。COUNT/MIN/MAX/SUM/AVG、GROUP BY/HAVING 均只有子集；完整聚合、类型/连接依赖、spill 与字段标签仍有缺口，见 [ADR 0078](adr/0078-bounded-grouped-aggregation.md)和 [ADR 0098](adr/0098-numeric-aggregates.md)。

**Confirmed：** 早期 72 领域回归选中 1009 个文件，汇总为 5544 success、24706 failed、
1179 ignored、64873 abnormal，649 个文件没有比较结果；这些数字来自旧二进制，不能当作当前覆盖率，
也不能把 abnormal 或无结果文件逐条算成 SQL 缺陷。`database/config_1.sql:2` 建账号之后即切换身份，
当时建账号失败；官方测试器 `ConnectionManager.getConnection` 在新连接失败后将 `isServerUp`
设为 false，后续连接直接返回空。因此这类后续结果首先标记为**连接/租户阻塞，原因待解除后复测**，
还需逐个区分其余 abnormal 原因，不能宣称上述全部数字都是账号导致。

**Confirmed：** 目前已支持有限的账号创建/删除、初始管理员登录及参数化账号创建，见 [ADR 0020](adr/0020-account-login-slice.md) 至 [ADR 0023](adr/0023-account-prepared-creation.md)。系统及非系统账号的有限普通用户、默认角色登录、建库授权/撤销、库表所有权和单个用户/角色删除见 [ADR 0025](adr/0025-default-role-login.md) 至 [ADR 0027](adr/0027-system-roles-lifecycle.md)。`public` 与直接角色成员、批量用户创建/删除见 [ADR 0029](adr/0029-public-and-role-membership.md) 和 [ADR 0030](adr/0030-batch-user-ddl.md)。租户初始管理员及普通用户的有限改密见 [ADR 0031](adr/0031-alter-user-password.md)；`role6` 改密后的连接阻塞解除，但两个原始改密文件仍失败，系统启动用户持久改密及相同 root 夹具下的连接阻塞修复见 [ADR 0038](adr/0038-system-bootstrap-credentials.md) 与[原始回归](mo-regression.md#系统启动用户改密阶段复测)；显式 public 登录和完整用户选项仍缺失。多个角色对多个用户的直接成员授撤子集见 [ADR 0032](adr/0032-batch-role-membership.md)；多级角色继承和部分权限传播见 [ADR 0033](adr/0033-role-inheritance.md)；普通用户有限主副角色切换见 [ADR 0034](adr/0034-set-role.md) 和 [ADR 0036](adr/0036-secondary-roles.md)；完整用户选项、管理员及事务角色切换、完整副角色和继承、完整对象权限、通用权限和连接关闭仍缺失；连接异常不逐项算独立 SQL 缺陷。
库级建表权限授撤、角色继承和删库清理有有限实现，见 [ADR 0035](adr/0035-database-create-table-grants.md)；表数据权限授撤和对象生命周期有有限实现，见 [ADR 0039](adr/0039-table-data-grants.md)；已支持权限的条件撤权见 [ADR 0040](adr/0040-revoke-if-exists.md)。其他通用权限及完整副角色仍为缺口。账号生命周期、授权、断连/撤销和持久性仍须贯穿真实连接交付，未支持的服务端操作要求明确拒绝，客户端自动回退仍需单独验证。

CREATE/DROP/ALTER USER 和 CREATE/DROP/ALTER ROLE 的账号级授权已有普通角色子集，并在实际操作的写事务内检查权限；角色修改目前只有改名，限制和格式见 [ADR 0041](adr/0041-account-management-grants.md)、[ADR 0046](adr/0046-alter-role.md)。库级 CREATE TABLE 和普通角色转授有有限实现，见 [ADR 0042](adr/0042-create-table-grant-option.md) 和 [ADR 0043](adr/0043-role-grant-option.md)；账号级 DROP DATABASE 与库级 DROP TABLE 的授撤和转授见 [ADR 0044](adr/0044-drop-privileges.md)。权限缓存开关和单表 SELECT 缓存见 [ADR 0045](adr/0045-privilege-cache.md)；`MANAGE GRANTS` 角色成员管理及其转授选项见 [ADR 0047](adr/0047-manage-grants.md)，账号、数据库和表级 `ALL` 的有限转授见 [ADR 0048](adr/0048-account-all.md)、[ADR 0049](adr/0049-database-all.md)、[ADR 0050](adr/0050-table-all.md)。单项表权限和视图 SELECT 已有有限转授选项，见 [ADR 0074](adr/0074-individual-table-grant-option.md)、[ADR 0075](adr/0075-view-select-grant-option.md)；其他权限及内置角色转授、完整 public 自定义授权和完整缓存仍为缺口。

2026-11-11 已补视图 DDL 权限、定义者/调用者视图及有限 SELECT/OWNERSHIP 授撤和转授，见 [ADR 0062](adr/0062-view-privileges.md)、[ADR 0064](adr/0064-definer-view-slice.md)、[ADR 0065](adr/0065-invoker-views.md) 和 [ADR 0076](adr/0076-view-ownership.md)；多表视图、完整权限、视图元数据与依赖重绑定仍缺失。密码强度、认证重试及租户级历史已有有限实现，见 [ADR 0066](adr/0066-password-validation.md)、[ADR 0067](adr/0067-login-retry.md)、[ADR 0069](adr/0069-password-history.md)；完整密码生命周期仍缺失。`mo_user`、`mo_role`、`mo_account`、`mo_database`、`mo_tables` 只有真实状态的有限只读投影，`mo_columns`、`mo_role_privs` 及完整系统表/列仍未实现，旧物理 `mo_catalog` 未迁移或覆盖。会话角色的阶段结果与 `current_role()` 预处理回退差异见[当时回归](mo-regression.md#会话当前角色阶段复测)；全量证据以本页上方链接的独立运行口径为准。

## 领域与依赖

“前置”表示阻断其他领域的真实验证或替换；“可并行”表示可独立开发，不表示可跳过其自身的事务、
安全、恢复门禁。路径前缀 `R1`–`R8` 对应下方真实来源及取舍，均为候选或已有基础，
不是未经实验就决定引入的依赖。

| 能力 / 次序 | 对外影响与现状 | 代表性 MO 原始用例 | 阻塞与借鉴 |
|---|---|---|---|
| 租户、账号、登录 | 已支持账号创建/删除、初始管理员及系统与非系统账号普通用户默认角色登录子集；`ALTER ACCOUNT`、状态、主动断连和完整身份缺失，其他用户连接仍阻断后续用例 | `database/config_1.sql`、`system_variable/lower_case_table_names.sql`、`tenant/privilege/create_account_case_sensitive.sql`、`statement_query_type/prepare.sql` | **前置**：补齐账号生命周期、用户/角色和撤销语义；参考 R1/R2/R3，当前取舍见 ADR 0020/0021/0022/0025/0027。 |
| 用户、角色、权限 | 普通用户支持默认/public 角色登录、有限直接角色成员、建库授权、库级建表授权、表数据授权和所有权，批量用户创建/删除和角色 DDL 子集；完整用户选项、完整角色继承与切换、public 对象授权、其他通用权限、完整对象权限和管理语义缺失 | `tenant/privilege/role.test`、`tenant/privilege/owner.sql`、`tenant/privilege/alter_user_password.sql` | **前置**：按资源、会话与缓存统一验证授权，覆盖跨账号和撤销；R1/R2，有限实现取舍见 ADR 0025/0027/0028/0029/0030/0035/0039。 |
| 协议与客户端 | MySQL 握手、二进制预处理、结果元数据和初始化只有子集；SQL `PREPARE`/用户变量已有会话子集，完整语句、能力协商/TLS 未完成 | `prepare/prepare.test`、`prepare/prepare_transaction.sql`、`dml/show/show.test` | 登录与结果正确性是**前置**；其他客户端能力可并行。认证评估 R2；SQL 子集复用现有解析与参数绑定，取舍见 [ADR 0018](adr/0018-session-sql-prepare.md)。 |
| 类型、转换和 DDL | 字符/数值/时间/JSON/向量等只有部分类型，ALTER、默认值、排序规则等会影响建表和读取 | `dtype/char.test`、`dtype/decimal_256.test`、`ddl/alter_table_change_column.sql` | 类型和目录是查询/迁移**前置**，可分类型并行；R4 的列式类型可复用，但转换/错误须按 MO 验证。 |
| DML、约束、索引 | 基础行写入及有限二级索引的创建、删除存在，复合主键、外键、ALTER INDEX、多表 DML 等缺口影响数据完整性和执行 | `dml/insert/on_duplicate_key_edge.sql`、`dml/update/update_index.test`、`ddl/desc_table_with_foreign_key.sql` | 完整约束、索引事务和恢复是**前置**；有限索引的事务和恢复证据见 [ADR 0091](adr/0091-secondary-indexes.md)、[ADR 0093](adr/0093-create-index.md)、[ADR 0094](adr/0094-drop-index.md)，存储以 R5 为基础，不照搬 MO 物理格式。 |
| 事务与隔离 | 当前单写者及事务子集无法保证 MO 所有并发、savepoint、DDL 和隔离语义 | `optimistic/isolation_1.sql`、`optimistic/isolation_2.sql`、`prepare/prepare_transaction.sql` | **前置**：事务历史、错误原子性、冲突、崩溃恢复；R5 只提供存储事务，不替代 MO 语义验证。 |
| IN、连接、聚合、子查询、窗口、优化 | 标量及行值 IN 列表有有限子集；类型转换、IN 子查询、多表与分析查询、相关子查询和计划选择缺失 | `operator/row_constructor.sql`、`optimizer/in_domain.test`、`join/join.sql`、`subquery/subquery-with-in.sql`、`window/window.sql`、`optimizer/joinorder.test` | 可与账号开发**并行**，正式组合查询依赖类型/快照/授权；IN 取舍见 [ADR 0024](adr/0024-in-list.md)，连接/聚合仍须实验 R4 的 planner、内存和取消，避免重写成熟算子。 |
| 向量、ANN、全文融合 | 当前是部分 f32/f64 精确距离，无索引、全文或事务一致的融合检索 | `vector/vector_ivf.sql`、`vector/vector_index.sql`、`fulltext/fulltext.sql`、`fulltext/fulltext_bm25.sql` | 可**并行**实验，交付依赖行版本、授权和恢复；R6 已有本地实验，R7 为全文候选。验证过滤召回、更新/删除/回滚和重建，不能只测搜索速度。 |
| JSON 与扩展函数 | JSON 类型/路径/函数、文本/时间及其他扩展函数缺失 | `dtype/json.test`、`function/func_json_length2.test`、`function/func_upper_lower.sql` | 可**并行**；R4/已有 Rust 库只处理通用部分，路径、类型、NULL 和错误须经原始结果验证。 |
| 导入、导出、备份恢复 | CSV/JSONL/Parquet 导入、快照和一致恢复缺失；不能安全搬运或恢复数据 | `load_data/load_data.sql`、`load_data/load_data_parquet.sql`、`snapshot/snapshot_restore_table_level.sql` | **替换前置**；R4 的格式 reader/writer、R8 的一致快照思路可评估，恢复须覆盖目录、索引、权限和版本。 |
| 迁移、校验与回退 | 现有 redb 和自增 sidecar 无 MO 数据迁移或新库写后回传；直接换镜像会丢失原有数据语义 | `load_data/load_data.sql`、`snapshot/snapshot_database_level.sql`；迁移/回退没有单个原始 case 可完全覆盖 | **替换前置**；原 case 验证相关能力，另在隔离数据上演练一致导出、schema/数据/索引/权限校验与写后回退；参考 R8，不假设 MO 支持 MySQL 专属锁语义。 |
| 同负载资源验收 | 只有组件/空服务测量，没有与 MO 同数据、功能和持久性下的 CPU/RSS、吞吐和尾延迟对比 | 使用已通过的上述原始 case 作为正确性门槛；无单一原始 case 能证明资源目标 | **替换前置**；测冷启动、空闲、读写/向量混合及恢复，固定版本、并发、预算和原始数据；不以关闭功能或降低召回换取资源数字。 |
| 快照/PITR、分支、发布订阅、CDC、过程/UDF、集群 | 历史、共享、扩展及分布式能力尚未完整实现或验证；单机子集不代表全功能替代 | `snapshot/snapshot.sql`、`git4data/branch/privilege/branch_privilege.sql`、`tenant/pub_sub.sql` | 与单机基础可**并行**设计；正式能力依赖事务、权限和恢复；单机不强制启动 MO 的 CN/TN/LogService 拓扑。 |

## 来源、复用与取舍

- **R1 MO：** [`pkg/frontend/authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 的 `GetTenantInfo`、`TenantInfo` 和权限检查，以及 [`pkg/frontend/session.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/session.go) 的身份绑定，是登录输入和权限行为的参考；不复制与原 CN/TN 耦合的前端、系统表和服务拓扑。
- **R2 MySQL 服务认证：** 上游 [go-mysql v1.16.0 `server/authentication_handler.go`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/authentication_handler.go) 的成功钩子已用于修复认证前切库，见 [ADR 0015](adr/0015-authenticated-initial-database.md)；其 `Conn.salt` 不公开、默认 `Credential` 只接受原始密码。现复用原服务端的受维护局部分支，支持摘要和随机挑战，取舍、实验及同步成本见 [ADR 0019](adr/0019-native-hash-protocol.md)；初始管理员目录接入见 [ADR 0020](adr/0020-account-login-slice.md)。候选 [Vitess v0.22.4 `go/mysql/auth_server.go`](https://github.com/vitessio/vitess/blob/v0.22.4/go/mysql/auth_server.go) 的静态摘要认证短响应会 panic、超长有效响应可被接受；[真实握手实验](../experiments/README.md#7-使用密码摘要进行-mysql-认证的最小实验)验证接口边界校验长度可避开此问题，直接更换网关仍须验证预处理、资源和生命周期。
- **R2 接口约束：** 上游 go-mysql 的[初始连接](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/conn.go)和[认证切换](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/resp.go)用 `math/rand` 的 [`RandomBuf`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/mysql/util.go) 生成挑战；当前局部分支已改为 `crypto/rand`，这不能单独证明认证安全。另外，[go-sql-driver/mysql v1.10.1](https://github.com/go-sql-driver/mysql/blob/v1.10.1/auth.go) 拒绝第二次认证插件切换；不能通过无条件再发一次切换包绕过私有 salt，当前路径已验证一次切换。
- **R3 租户键：** [CockroachDB `pkg/keys/sql.go`](https://github.com/cockroachdb/cockroach/blob/master/pkg/keys/sql.go) 的 SQL codec/租户前缀值得借鉴：身份必须进入所有对象访问的存储边界；具体是否使用键前缀、独立存储或其他方式须实验并覆盖已有格式升级。无需引入其分布式集群来支持本地模式。
- **R4 查询：** [Apache DataFusion `datafusion/core/src/physical_planner.rs`](https://github.com/apache/datafusion/blob/main/datafusion/core/src/physical_planner.rs) 与 [`physical-plan/src/windows/window_agg_exec.rs`](https://github.com/apache/datafusion/blob/main/datafusion/physical-plan/src/windows/window_agg_exec.rs) 提供成熟执行计划/窗口算子；优先评估嵌入而非重写。其默认 SQL 方言、资源、授权、事务和取消不自动等同 MO，必须先实验并补齐适配。
- **R5 存储：** [redb](https://github.com/cberner/redb) 是当前已接入的事务组件；[已有 COW/WAL 与进程强杀实验](../experiments/README.md#3-本地事务是否要先自研-wal)支持先复用，不证明完整故障模型、并发语义或在线备份。SQLite 是实验比较，不是拟将 Rust SQL 内核整体替换为 SQLite。
- **R6 向量：** [USearch `rust/lib.rs`](https://github.com/unum-cloud/usearch/blob/main/rust/lib.rs) 的过滤搜索已有[可运行实验](../experiments/README.md#4-向量索引标量过滤与事务可见性)；MO `pkg/vectorindex/hnsw/model.go` 亦使用 USearch。参考 [pgvector `src/ivfbuild.c`](https://github.com/pgvector/pgvector/blob/master/src/ivfbuild.c) 比较 IVF 构建与召回；已有实验不等于生产可见性、恢复或 IVF 已完成。
- **R7 全文：** [Tantivy `src/indexer/index_writer.rs`](https://github.com/quickwit-oss/tantivy/blob/main/src/indexer/index_writer.rs) 是可评估的索引组件，不假定其分词/评分、事务可见性及 MO 行为相同；须对照 MO 原始全文 case 及更新/恢复场景后选型。
- **R8 导出与备份：** [MyDumper 一致快照设计](https://github.com/mydumper/mydumper#how-does-consistent-snapshot-work) 展示并行导出需要共同一致点；不假设其 MySQL 锁协议可原样用于 MO 或本内核。实际工具选型还要验证许可证、类型、权限、错误和双向回退。

外部链接指向查询时的上游源码位置；正式引入依赖前应固定版本、记录许可证和本地实验结果。
