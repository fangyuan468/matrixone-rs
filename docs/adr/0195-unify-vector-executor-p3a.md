# ADR 0195：阶段 A 第 3a 刀将 JOIN 收拢到向量化执行器

状态为已实施，接续 [ADR 0194](0194-unify-vector-executor-p2.md)。

## 决策

- JOIN 在 `execute/compile/` 绑定来源、连接条件及投影，沿 `execute/` 的物理树执行。连接计划使用哈希、嵌套循环及受支持的半连接和反连接算子。相关 `generate_series` 与 `UNNEST` 使用 APPLY 算子，按左侧行求值并保留候选预算。哈希外连接跟踪匹配状态以输出未匹配行，溢写复用 `execute/spill.rs` 的预算、分区和临时文件生命周期。
- 多表 SELECT 即使在 legacy 模式下也通过向量化 JOIN 路径执行。多表 UPDATE 使用同一 JOIN 路径读取待更新行，再交给既有写入流程。派生表、视图和子查询可通过共享的 JOIN 入口消费结果，各自的查询主体留给第 3b/3c 刀。单表 MATCH 投影和谓词继续使用已提交的倒排索引候选和原有可见性扫描。
- 退役 `crates/kernel/src/join.rs`、`join/external.rs` 和 `join/codec.rs`。级联探测、哈希键和运行时过滤测试随执行路径迁至 `execute/join/`。
- `join/mod.rs` 保留槽位绑定、临时投影批、行大小和子查询哈希键等共享辅助函数，并声明规划、全文谓词校验和预算模块。派生表投影、子查询哈希键等过渡调用在第 3b/3c 刀随调用方收口。

锁定读在扫描时编码行身份，经 JOIN、投影和排序传递。查询只用实际参与的行身份取锁，外连接产生的 NULL 补行没有行身份。

## 验收边界

验收覆盖连接结果和列元数据、外连接 NULL 扩展、残余谓词与溢写、运行时过滤、事务内可见性及多表 UPDATE。门禁结果见 [CHANGELOG](../../CHANGELOG.md)。兼容结论以固定 MO 的实际回放为限，回放结果见[兼容矩阵](../compatibility.md)。
