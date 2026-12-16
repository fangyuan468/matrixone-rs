# ADR 0196：阶段 A 第 3b 刀统一集合、表函数、派生查询和视图执行

接续 [ADR 0195](0195-unify-vector-executor-p3a.md)。

## 绑定和执行

- 查询编译递归处理集合树及括号查询，叶子复用 SELECT 绑定。分支与外层分别绑定排序、LIMIT 和 OFFSET。按列位置对齐类型和可空性，保留左侧投影标签。运行时转换后再计算相等键。UNION ALL 依次消费分支，向下传递停止信号。DISTINCT、INTERSECT 和 EXCEPT 的键和计数受查询预算及既有 DISTINCT 上限约束。
- 表函数先绑定形状，执行时求值并按批交付。独立序列写入的快速路径保留参数与来源辅助。保存结果的查找在绑定阶段只取可见元数据。关联表函数继续接入 APPLY。集合子计划可出现在已支持的 EXPLAIN 形状中，根节点为集合运算时保留既有拒绝。
- 普通关系按谓词和排序形状选择扫描。符合条件的单表向量排序在列批扫描执行期复用 IVFFlat 候选检索，PREPARE 只绑定类型和列头。命名快照扫描沿用历史近邻排序的 NULL 位置。
- 派生来源直接消费物理子计划的列批。子计划的标量和 IN 槽位须保留各自的执行环境，或者在拼入父节点时完整重映射。仅对同一语句内绑定、参数、身份、快照、顺序要求一致的可共享片段使用 SpoolNode。易变、关联和有副作用的片段各自执行。只有完整执行成功的物化结果可复用，复用既有预算、溢写和租约清理。
- 视图入口解释持久定义、目录依赖和权限，视图主体调用相同的绑定器。逐层切换 DEFINER / INVOKER 身份，使用定义库和同一快照的 without_temporary() 读取来源。CREATE VIEW、PREPARE 和普通 EXPLAIN 只获取绑定元数据。单纯的普通多表 SELECT 直接连接持久视图时仍沿用既有拒绝。视图外层的相关表达式按调用者作用域绑定，仅读取视图主体时切换作用域。关系鉴权先于列批绑定，绑定保留缺库、缺表和缺列诊断。列头校验完成后才可执行，磁盘格式及视图定义格式保持当前版本。
- 写入来源沿同一查询编译路径消费。目标表、更新行身份、去重和语句事务仍由现有写入调用者维护。锁定读通过列批传递真实行键，外连接 NULL 补行没有真实行键。

## 调用方和退役范围

| 现有调用 | 迁移目标 |
|---|---|
| engine.rs 普通查询、历史读、重映射、PREPARE、CTE 声明检查 | 选定快照及身份后使用统一查询入口。未引用的声明同样绑定和授权。 |
| execute/route.rs 及 compile/select.rs | 移除 3b 专用 legacy 分流、legacy 计数和 InlineRows。 |
| engine/derived_query.rs、engine/view_query.rs、views.rs | 独立 INSERT 来源辅助、视图授权和有效测试迁出。移除两份旧执行文件和 views.rs 的 query::select 绑定调用。 |
| engine/insert_select.rs、CTAS、multi_update.rs、select_lock.rs | 采用新入口，统一视图绑定后移除 wrap_view_sources。 |
| engine/subquery.rs、context.rs、execute/compile/subquery.rs | 移除 select_derived、select_view_leaf、select_view_derived 和被物理 spool 取代的派生缓存。复核子查询槽位以及嵌套查询的作用域。 |

3c 继续处理子查询去关联与 APPLY 的通用合流。本轮保留仍有调用的关联求值与类型绑定接口。第 4 刀处理 compile_select 的 Option 回退、MORS_EXEC_ENGINE 及 query.rs / aggregate.rs 的剩余执行调用。

## 第二次补修的编译诊断

独立子查询试编译在缺少当前行作用域时允许延后列解析。JOIN 的 ON 子句看不到后续并列来源的别名，但完整外层作用域可能提供同名引用。原始子查询进入标量或谓词兜底后，复用已有绑定接口检查完整外层作用域。物理计划无法成立时，把该检查产生的错误原样交给执行和 PREPARE 调用方。对裁剪过的槽位做计划探测时，缺列仍可由后续计划处理。关系鉴权先于上述检查。

无 FROM 的派生和集合分支使用同一列绑定过程。标量子查询列数错误复用标量绑定诊断，多列 IN 继续按其自身的元组与 NULL 规则绑定。SELECT 叶子与集合外层的排序位置沿用共用校验。PREPARE 仅绑定和读取元数据。

第二轮文本、SQL PREPARE、二进制预处理和执行对照、原 43 条 SQL 与固定 MO 逐文件结果保存在 `target/p3b-fix2/` 和 `target/mo-regression/`。完整 Linux 门禁保存在 `target/p3b-fix2-check-*/`。

## 验证

冻结主线二进制，按固定 MO 版本逐文件建立 13 份对照基线，再用同一候选二进制重放全部原例。以语句位置、实际值、元数据和错误逐项核对差异。用 Linux 容器执行内核专项、真实客户端与完整门禁。专项验证集合重复度和提前停止、表函数执行时机、派生和 CTE 的作用域与共享、嵌套视图权限、写入原子性、锁定读以及成功和异常路径的资源释放。

主线基线匹配 1,251 项，另有 53 项差异和 3 项忽略。差异来自 APPLY 10 项、LEFT JOIN 12 项、视图 17 项及 PREPARE 14 项。主要限制包括 OUTER APPLY、部分 JSON 谓词、MO 故障注入接口、EXPLAIN 文本、连接倾斜保护、部分视图定义与谓词形状，以及用户变量、时间边界与无符号数元数据。逐文件原始证据保存在开发工作树的 `target/mo-regression/`，版本快照和逐条对照保存在 `target/p3b-candidate/`，Linux 门禁日志保存在 `target/p3b-check-*/`。补修的专项、普通构建和逐项对照保存在 `target/p3b-fix/`，完整门禁及源码补丁保存在 `target/p3b-fix-check-*/`。

固定 MO 的 INTERSECT ALL 使用右侧键和计数，左侧按批探测并减计数。沿用这一状态边界，另计 DISTINCT 所需的去重键。固定 MO 显式拒绝 EXCEPT/MINUS ALL，在统一校验和物理绑定阶段以 1235 / 0A000 拒绝，覆盖嵌套查询、未引用的 CTE 和 PREPARE。[固定 MO 的 INTERSECT ALL](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/intersectall/intersectall.go#L102) · [固定 MO 的集合语法检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/utils.go#L992)
