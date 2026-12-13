# ADR 0159：JSON_VALID 与有界 JSON 通配路径

- 日期：2026-11-20
- 状态：Confirmed（有界共同机制；最终验证范围见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与目标

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/function/func_builtin_json.go:1226-1241` 将内部 JSON 视为始终有效，对文本尝试解析并返回 BOOL；NULL 由一元函数框架传播。`pkg/container/bytejson/bytejson.go:342-444` 按路径段传播候选集合：对象 `.*` 和数组 `[*]` 展开所有成员，单结果保持原值，多结果合并为 JSON 数组；对象缺少键不产生候选，数组越界产生 JSON null 候选，全部为空候选时返回 SQL NULL。

Matrixflow 的直接需求是 `workflow.go:2250-2258` 的 `CASE WHEN JSON_VALID(workflow) ... END IN ?`，`data_share.go:253-273` 的嵌套 `IF(JSON_VALID(...), ..., NULL)`，以及 `agent_conversation.go:785-797` 的 `$._moi_turn.facts.messages[*].parts` 与参数化 LIKE ESCAPE 组合。本块在同一个 JSON owner 内实现这些共同语义，不增加业务查询专用分支。

## 决策

`JSON_VALID` 只接受 JSON 或文本输入。内部 `Cell::Json` 已在写入和构造时校验，直接返回 1；文本经 `serde_json` 完整解析后返回 0 或 1；NULL 保持 NULL。绑定结果为 `Kind::Bool`，运行值沿用现有 BOOL 的整数单元表示，因此过滤、CASE/IF、GROUP BY 和结果元数据共用既有边界。

`JSON_EXTRACT` 的路径解析新增 `AnyIndex` 和 `AnyKey`。求值从根节点的单候选集合开始，逐段生成下一集合；普通对象键、固定数组下标和固定 MO 已有的对象 `$[0]` 自动包装行为保持。数组越界用独立的 `MissingNull` 候选表示，与文档中实际存在的 JSON `null` 分开；后续路径段只传播该空候选。最终无候选或全部为空候选返回 SQL NULL，部分有效时把空候选保留为 JSON null。一个有效候选不包装，多个候选按路径顺序包装成 JSON 数组，之后复用原有 JSON 渲染、4 MiB 结果预算和 JSON_UNQUOTE 规则。

字面量路径在绑定期调用同一个解析器，普通执行与 PREPARE 因而不是一个拒绝、一个静默接受；列、参数和其他动态路径仍在执行期校验。本块只接受固定键/下标、`[*]` 和 `.*`。递归 `**`、数组范围、`last`、多路径参数和其他 JSON_EXTRACT 变体继续明确拒绝，不把官方文件中的这些未实现形状登记为通过。

本块不新增依赖、存储字段、格式、ABI、wire 或 spill。最大存储格式保持 v70，ABI 14、feature bits 31 不变。

## 保留边界

只接受 JSON_VALID 的 JSON/文本重载，不扩张为任意 SQL 类型的隐式转换。通配投影不实现递归下降、范围、负下标或多路径合并。对象键顺序沿用现有规范化 JSON map；完整 ByteJSON 数值类型保真、JSON 操作数 LIKE 和其他 JSON 函数不属于本块。

## 验证要求

集中测试覆盖合法对象/数组/字符串/数字/NULL 文本、非法文本、内部 JSON、三值过滤和分组，以及 Matrixflow 的 CASE/IN、嵌套 IF 和 `messages[*].parts` 原形状。通配测试覆盖单/多匹配、对象与数组通配、缺失键、空数组、越界、部分 JSON null、UNQUOTE、非法路径的普通执行与 PREPARE 一致性。

相邻回归覆盖条件表达式、聚合、PREPARE、LIKE、字符串组合、用户变量和持久视图权限。最终运行全目标 Clippy、release build、inventory 和静态检查；以第 89 块冻结程序采集 `func_json_valid.test`、`func_json_extract.test`、`dtype/json.test` 和 `ddl/json_type.sql` 基线，再用本块同一冻结候选串行回放并逐语句比较成功 SQL 与完整错误块。官方文件未直接覆盖的 Matrixflow 形状由 Rust 参数化测试验收，不能用官方汇总替代。

## 2026-12-13 JSON 修改函数

`JSON_SET`、`JSON_INSERT` 和 `JSON_REPLACE` 接受文档及一组或多组路径和值，输出 JSON。复用 JSON 值构造及路径解析；修改路径支持对象键、数组下标、`last` 和 `last-N`，拒绝通配、递归和范围。路径和值分别限额，最终结果沿用 4 MiB 上限，并检查取消及嵌套深度。先校验路径，再按参数顺序修改表达式的私有值。SQL NULL 与文档内存在的 JSON null 分别处理。表更新沿用语句原子性和事务回滚；持久视图定义仍拒绝这些函数。存储 JSON 编码保持不变。
