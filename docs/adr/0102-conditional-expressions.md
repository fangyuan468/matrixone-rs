# ADR 0102：条件表达式的整数、文本和 NULL 子集

## 决定

在现有标量绑定与求值路径中支持 searched/simple `CASE`、`IF`、`IFNULL`、`COALESCE` 和 `NULLIF` 的整数、文本、布尔和 NULL 子集。查询投影、过滤、连接条件和写入谓词复用同一实现；先绑定所有分支，再只求值选中分支，simple CASE 的操作数和 NULLIF 的第一个参数在求值时缓存。输出类型在绑定时确定，同为有符号或同为无符号的整数按较宽类型处理，整数与文本转换为文本；有符号/无符号混合及尚未支持的转换明确拒绝。比较、逻辑及 NULL 判断等已测布尔结果保留布尔类型。常量 NULL 的 searched CASE 条件报错，`IF(NULL, ...)` 选择第三参数，来自可空整数列的 NULL 条件作为不匹配处理。

沿用已有 SQL 最大 64 KiB、解析深度 24、结果及排序 4 MiB 上限和按行取消检查；该阶段未引入依赖、ABI 或存储格式。视图持久化 SQL，旧版读取器无法执行这些表达式，因此创建或替换视图时遍历定义并拒绝条件表达式；已有视图的外层查询可用，后续需要单独解决版本门禁。权限、事务和预处理参数继续由现有路径执行。

## 参考与取舍

- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`operatorSet.go::caseCheck`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/operatorSet.go#L92) 对 searched CASE 的条件及共同结果类型做绑定检查；[`base_binder.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/base_binder.go#L1177) 将 NULLIF 和 IFNULL 归约到 CASE；[`func_binary.go::coalesceCheck`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_binary.go#L914) 选择 COALESCE 的共同类型。借鉴其绑定边界和已测行为，复用本项目 sqlparser AST、表达式求值与认证/事务路径，未移植 MO 向量执行器或其完整类型转换表。
- [PostgreSQL 条件表达式](https://www.postgresql.org/docs/current/functions-conditional.html)记载 CASE 和 COALESCE 对选中分支的求值与共同类型约束；此处的 IF、错误和具体转换以 MO 源码及隔离实测为准，不据此假设数据库间完全一致。
- LIKE 全量混合报告中，CASE 或相关条件函数文本与“函数未实现”或“表达式未实现”错误共现 **177 条/30 份原文件**；同一 SQL 也可能依赖其他未实现能力，不能将共现数视作修复数。官方原 case/result 为主要回归依据，独立 MO 4.2.8 / Connector-J 探针只作补充；镜像与固定源码是否同版 **Unverified**。

## 限制

小数、浮点结果、日期时间、JSON、向量、混合数字文本的比较及完整字符集、collation、错误码尚未对齐；不支持的结果类型和比较组合会明确报错。隔离 MO 实测部分有符号/无符号混合会产生浮点字段，本阶段整体拒绝该混合，未按数值范围推定结果类型。MO 对布尔字面量和布尔列与整数比较的处理不同，表达式绑定当前不能保留足够的来源信息，因此 simple CASE 和 NULLIF 暂拒绝布尔与整数的混合比较；布尔和布尔可比较。IF 条件支持已测整数、浮点、文本与 NULL，但文本到布尔的所有边界尚未验证。`CASE WHEN ?` 在预处理形状阶段会被当作常量 NULL 而拒绝；其他参数的准备与执行元数据依赖现有参数绑定行为，尚未完成完整预处理类型推断。复杂嵌套表达式的自动列标签可能与 MO 不同。具体回归与实际差异见[回归记录](../mo-regression.md)。

2026-12-13 补充。原条件表达式视图禁令保留在旧定义读取路径。新建普通视图可按[持久绑定视图](persisted-bound-views.md)的 v82 规则保存与重绑定条件表达式，绑定错误仍在创建时返回。
