# ADR 0195：阶段 A 第 3a 刀将 JOIN 收拢到向量化执行器

状态为已实施，接续 [ADR 0194](0194-unify-vector-executor-p2.md)。

## 决策

- JOIN 在 `execute/compile/` 绑定来源、连接条件及投影，沿 `execute/` 的物理树执行。连接计划使用哈希、嵌套循环及受支持的半连接和反连接算子。相关 `generate_series` 与 `UNNEST` 使用 APPLY 算子，按左侧行求值并保留候选预算。哈希外连接跟踪匹配状态以输出未匹配行，溢写复用 `execute/spill.rs` 的预算、分区和临时文件生命周期。
- 多表 SELECT 即使在 legacy 模式下也通过向量化 JOIN 路径执行。多表 UPDATE 和 DELETE 使用同一 JOIN 路径读取待更新行，再交给既有写入流程。派生表、视图和子查询可通过共享的 JOIN 入口消费结果，各自的查询主体留给第 3b/3c 刀。单表 MATCH 投影和谓词继续使用已提交的倒排索引候选和原有可见性扫描。
- 退役 `crates/kernel/src/join.rs`、`join/external.rs` 和 `join/codec.rs`。级联探测、哈希键和运行时过滤测试随执行路径迁至 `execute/join/`。
- `join/mod.rs` 保留槽位绑定、行大小和子查询哈希键等共享辅助函数，并声明规划、全文谓词校验和预算模块。派生表行计费、子查询哈希键等过渡调用在第 3b/3c 刀随调用方收口。

锁定读在扫描时编码行身份，经 JOIN、投影和排序传递。查询只用实际参与的行身份取锁，外连接产生的 NULL 补行没有行身份。

## 3a 补修

- 写入投影以引用原视图名的单来源 SELECT 作为派生输入。视图定义只在现有视图入口展开，按定义库、持久关系、列和依赖校验以及 DEFINER / INVOKER 链执行。外层目标和别名仍在调用会话绑定。
- PREPARE 和 JOIN EXPLAIN 将只绑定模式传到共享编译状态，派生查询与序列复用各自的准备接口。类型、列名、权限仍需检查。普通执行继续生成实际行。EXPLAIN 不增加派生回退执行器。
- JOIN 输出按向量块投影，把行直接交给已有 RowSink，消费端返回 false 后沿物理树的停止信号结束。锁定读仍需先处理行身份和最终切片。分组、排序以及派生缓存可能仍需保留数据。与 [MO Limit.Call](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/limit/limit.go#L66-L94) 一样，提前结束只约束后续输入。当前块内表达式可能已求值。
- 重放 `derived_join_sink_stops_before_later_projection_error` 时，无 LIMIT 的 10,000 行输入仍触发 1264。外层 LIMIT 1 从溢出改为只返回首值，父预算归零。此测试验证消费时机，未测吞吐收益。

### 旧测试约束的去向

| 旧约束 | 当前直接证据 |
|---|---|
| 整数直探准入、行计费 | `batch_direct_integer_admission_and_row_charge` 用相反槽位、混合整数宽度和 NULL 验证 KeyLayout 和探测。CompactHashTable 的实际分配与预算增量相等，含长文本并核对释放。旧逐行拼接字节估算、同宽限制和专用快路径命中计数随旧实现退役。残余谓词由 `join_group_consumes_matched_columns_and_keeps_fallbacks` 验证。 |
| 构建侧和运行时过滤 | `cold_multikey_runtime_filter_matches_disabled_scan` 在左右互换后检查物理计划的构建侧、过滤发布和关闭过滤的行值对照。取消冷层统计读取及 `authoritative_text_probe_cancel_after_batch_returns_1317` 覆盖取消。 |
| 重复执行和溢写清理 | `large_three_way_join_matches_forced_binary_spill` 对照同一 SQL 的内存与强制溢写结果。`s2a_forced_join_agg_sort_spill_parity_and_cleanup` 和 `s2a_spill_cap_exceeded_returns_resource_error_without_leak` 验证正常与超限清理。旧引擎重试次数不再代表新算子行为。 |
| 关联子查询和视图 CTE | 关联 IN 分组和 NOT IN 含 NULL 分别核对 5、97 行、元数据与实际分区计数。视图 CTE 的 JOIN 消费允许重排，标量消费要求保序，不能复用重排结果。各执行一次，物理 spool 为 0，父预算归零。 |

## 验收边界

验收覆盖连接结果和列元数据、外连接 NULL 扩展、残余谓词与溢写、运行时过滤、事务内可见性及多表 UPDATE。门禁结果见 [CHANGELOG](../../CHANGELOG.md)。兼容结论以固定 MO 的实际回放为限，回放结果见[兼容矩阵](../compatibility.md)。
