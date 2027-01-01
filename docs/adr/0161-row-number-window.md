# ADR 0161：有界 ROW_NUMBER 分区编号

- 日期：2026-11-20
- 状态：Confirmed（有界共同机制；最终验证范围见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与目标

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 在 `pkg/sql/plan/function/list_window.go` 注册无参数 `ROW_NUMBER`，返回 `T_int64`；`pkg/sql/colexec/aggexec/window.go` 在排序后的每个分区内从 1 开始逐行递增。Matrixflow `moi/pkg/dao/system/data_share.go:253-273` 以 subscription/publication 身份分区，按 `started_at`、命令纳秒时间戳和 `saga_id` 倒序编号，派生表外只保留 `command_rank = 1`。

目标是在普通表、JOIN、派生来源和既有聚合输出上使用同一窗口机制，不增加 data_share 专用逻辑。JSON_VALID、嵌套 JSON_EXTRACT/UNQUOTE 继续由第 90 块 owner 求值。

## 决策

`window.rs` 只识别当前 SELECT 和 ORDER BY 中的 `ROW_NUMBER() OVER (PARTITION BY ... ORDER BY ...)`。绑定器拒绝参数、命名窗口、frame、WHERE 中的窗口以及其他窗口函数；分区键复用聚合标量键的 NULL、浮点零和类型边界，排序键复用普通 ORDER BY 的 JSON 限制。多个窗口分别生成隐藏 `INT` 列，星号投影在加入隐藏列前展开，未命名窗口投影保留原 SQL 标签。

`query.rs` 的公共入口先建立窗口计划，再调用不处理窗口的内部执行体，避免泛型自递归。输入在 PREPARE 时不执行；执行时先应用原 WHERE/HAVING，再在有界缓冲中逐行计算分区键和排序键。分区按类型化键相等，窗口内按共享 `SortKey` 排序；完全相同的排序键以原输入序号决胜，保证编号稳定。编号写回原输入位置，最终结果顺序仍由外层 ORDER BY/LIMIT 决定，窗口 ORDER BY 不隐式替代结果 ORDER BY。

`sort.rs` 保存原有 `SortDirection`、`SortKey` 和 NULL/方向比较器，普通全排序、TOP-N 与窗口共用同一语义。聚合仍先完成分组和 HAVING，窗口随后可对组键或聚合输出编号；派生表外层的 `command_rank = 1` 是普通谓词。

窗口状态包括过滤后的输入行、各窗口分区/排序键和编号，累计限 4 MiB。输入、键计算、排序比较和输出均检查取消；比较错误延迟到排序结束后返回，不吞掉错误。无新增依赖、存储字段、格式、ABI、wire 或 spill，最大存储格式保持 v70，ABI 14、feature bits 31 不变。

## 保留边界

本块只接受无 frame 的 ROW_NUMBER。RANK、DENSE_RANK、聚合窗口、命名窗口、窗口 frame、WHERE 直接窗口过滤、JSON 分区键和完整窗口规划不在范围内并明确报错。通用 SELECT CTE、多来源持久视图和官方文件中的其他独立 SQL 缺口不因本块扩张。

## 验证要求

集中测试覆盖多分区、NULL 分区/排序键、稳定同分编号、空输入、星号元数据、WHERE 后编号、多窗口、聚合输出、参数化派生表过滤、MOI 原形状、非法语法、取消和 4 MiB 拒绝。相邻回归覆盖聚合、派生表、JOIN、JSON、PREPARE、显式 NULLS FIRST/LAST 和视图权限。

最终运行全目标 Clippy、release build、inventory 和静态检查；以第 91 块冻结程序采集 `window/window.sql` 基线，再用本块同一冻结候选串行回放并逐语句比较成功 SQL 与完整错误块。官方文件未覆盖的 Matrixflow 原形状由 Rust 参数化测试验收。

## 2026-12-12 的默认窗口框架

沿用有界窗口排序与物化预算处理 COUNT、MIN、MAX、SUM 与 FIRST_VALUE。无 ORDER BY 时使用整个分区；有 ORDER BY 时聚合纳入当前排序键相同的全部行。显式窗口框架需单独实现。

多窗口执行时，`FIRST_VALUE` 的实参保持延迟求值。分区键和排序键完成排序后，仅计算该分区首行的实参并复用结果，避免被丢弃行的易变或可失败表达式提前执行。首行实参的错误仍传播，空分区不计算实参。该保护属于 mors 本地执行契约，固定 MO 与 DuckDB 的窗口物化实现仅作为排序后值函数时机的语义参考。
