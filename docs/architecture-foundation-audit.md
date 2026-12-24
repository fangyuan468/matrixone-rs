# 基础架构审计与开发地图

更新时间：2026-12-25

本文记录主线在进入 S-01 后的结构审查结果。它用于判断后续拆分和并行化的先后关系，不替代功能、兼容、性能或恢复验收。

## 结论

当前地基的硬边界稳定，继续开发的主要风险集中在模块内部的职责耦合和证据覆盖范围。

- Go 与 Rust、Rust 内核与 C ABI、热层与冷列存的边界已经固定。
- 查询、写入、事务、列批执行和结果桥接已经有清晰的共同入口。
- `scripts/code_inventory.py` 在原审计时通过，报告 570 个代码文件和 346,534 行，未发现内核顶层直接模块环、越界 cgo/C 导出或新增模块级 `allow` 豁免。
- 这个脚本的依赖环检查按 `crates/kernel/src/*.rs` 的顶层文件工作，嵌套模块和函数级调用图仍需在结构重构任务中单独核对。
- S-01 已收尾。S-01a（04675b3a）拆分 `execute/physical/`，S-01b（ad517453）、S-01c（09210ca7）、S-01d（31e3acc8）分别拆分 SQL、写入与引擎。[C-08.2a 至 2d](adr/0204-multicore-morsel-scheduler.md) 已完成基线、同投影、冷热输入和排序敏感性测量。只有冷块扫描命中多 lane，排序主体仍由 producer 执行。
- [代码布局](code-layout.md)与 `crates/kernel/src/engine/` 下七个新增模块对应。`lifecycle.rs` 负责打开和初始化，`admission.rs` 负责准入与取消，`metadata.rs` 处理关系授权与元数据，`session_view.rs` 管读取视图和 CTE，`session_execute.rs` 分派语句，`session_transaction.rs` 管隔离、锁升级和事务结束，`write_commit.rs` 管持久写入与提交。

## 已核实的稳定边界

| 边界 | 当前实现 | 审查结论 |
| --- | --- | --- |
| 语言和工作区 | Workspace 只包含 `mors-kernel` 与 `mors-bridge`。Go 的 cgo 只在 `internal/kernel`，C ABI 只由 `crates/bridge` 导出 | 通过清单脚本核对，后续不得把 SQL、事务或存储逻辑移到 Go 或 ABI 层 |
| 查询入口 | `engine.rs` 接收会话请求，`sql.rs` 负责解析、绑定前置处理和命令分类，SELECT 进入 `execute::route`、列批编译和 `execute/physical/` | A-4 已统一执行入口，结构拆分应保持外部调用方不变 |
| 写入入口 | `engine/session_execute.rs` 等调用 `write::validate_prepare`、`write::execute` 或 `write::execute_staged`，写层维护约束、索引、外键、列存发布和回滚 | 写入状态必须留在同一事务 owner，S-01c 已按此拆分 |
| 存储格式 | RocksDB 保存热层和目录，本地 MOBJ v2 保存不可变冷列块，`STORAGE_FORMAT_VERSION` 为 91 | 格式变化必须另开设计和恢复验收，S-01 不触碰格式 |
| 资源和取消 | `execute/scheduler.rs` 提供共享 worker 上限，`batch/lease.rs` 提供 `Budget`，`execute/spill.rs` 提供外排资源，执行器有 stop 和 cancel 传播 | C-08 基础机制已收口，算子主体并行化仍要用同一资源 owner |
| 外部契约 | ABI 15.3，`feature_bits = 31`，默认 JSON 保持不变。typed batch 仍是窄路径且没有广告能力位 | 后续优化不能用新路径覆盖默认契约，能力扩展要单独更新矩阵和 fixture |

## 结构风险

### 大文件集中职责

31e3acc8 的主要结构集中点如下。行数是审查信号，不能单独决定拆分边界。

| 文件 | 物理行数 | 当前责任 | 后续处理 |
| --- | ---: | --- | --- |
| `crates/kernel/src/sql.rs` | 584 | 前端门面 | S-01b 已完成 |
| `crates/kernel/src/write.rs` | 51 | 写入门面 | S-01c 已完成 |
| `crates/kernel/src/engine.rs` | 768 | 引擎与会话公共状态 | S-01d 已完成 |
| `crates/kernel/src/expr.rs` | 4,473 | 标量表达式求值及相关状态 | 暂不拆，等实际行为改造或阶段 E |
| `crates/kernel/src/storage.rs` | 4,116 | 目录、事务视图和冷热存储共同状态 | 暂不拆，先完成持久化和恢复审查 |
| `crates/kernel/src/rocks.rs` | 2,950 | RocksDB 事务适配和底层读写 | 暂不拆，避免在存储 owner 未稳定时扩大边界 |
| `crates/kernel/src/snapshots.rs` | 2,874 | 快照、分支和恢复调用链 | 暂不拆，等恢复语义专项或阶段 E |

### 依赖图覆盖不足

当前清单脚本能证明顶层模块图没有直接环，不能证明嵌套目录模块和函数级调用图没有环。原审计对 `write.rs` 的只读扫描已经看到赋值相关函数之间的互递归，以及 `execute` 和 `execute_with_columns` 之间的入口耦合。同类拆分每次都要保留以下证据。

1. 以基线源码建立顶层项和函数级调用图。
2. 用 Tarjan SCC 找出互递归集合，并将集合内聚到同一子模块，或记录必须保留的门面边。
3. 扫描所有 `crate::`、`super::` 和外部模块引用，生成重导出与可见性清单。
4. 逐段对照基线和拆分结果，确认测试、属性、注释、错误文案和调用次数没有静默变化。
5. 用窄测、全量 Docker 门禁和清单脚本验证结构调整没有改变行为。

## 开发地图

```text
主线已合入
  A-4 统一查询入口
  C-08 worker / Budget / spill / cancel 基础
  C-09.0 → C-09.4b 结果通道与 typed batch 窄路径
  M-01 固定 MO 全量基线摸底
  S-01a execute/physical 拆分
  S-01b sql.rs
  S-01c write.rs
  S-01d engine.rs
  C-08.2a 1/2/4/8 worker producer 基准
  C-08.2b 同投影排序归因
  C-08.2c 热行与冷块输入归因
  C-08.2d 规模、键宽和外排 run 数复核
本工作树完成
  C-10 ORDER BY 成本估算和计划选择，保留生产路径
后续
  按慢查核对基数估算与访问路径，排序满足复评条件再启动实验
  阶段 D IVFFlat / HNSW / 混合检索
  阶段 E 单机 MO 替代范围签收
  阶段 F 分布式可行性评审
```

### S-01 的完成条件

- 每刀保持 `crate::sql::*`、`crate::write::*` 或 `crate::engine::*` 的外部调用契约不变。
- 不新增生产模块级 `#![allow(dead_code)]` 或 `#![allow(unused)]`。
- 不改默认 JSON、ABI 15.3、feature bits、存储格式或持久化规则。
- 每刀在独立工作树完成，先跑窄测，再跑 `make check-docker`、`make inventory`、清单脚本、结构等价性和依赖 DAG 检查。

### C-08.2 算子主体并行化的启动条件

C-08.2 不能因为已经有 worker lane 就直接改 Hash Join、聚合、排序或关联子查询主体。必须先在 Release 构建中用相同输入和相同语义测量 1、2、4、8 worker，量出 producer 单核占比、扫描和构建次数、Budget 峰值、spill、取消和结果哈希。只有最大真实瓶颈明确后，才选择首个算子进入实现。

### C-10 排序计划选择

[ADR 0204 的 C-10 决策](adr/0204-multicore-morsel-scheduler.md#c-10-order-by-成本估算与计划选择2026-12-25)保留生产路径。冷块 40 万行 INT 从 4 增至 171 个 run，写出记录量相同，八路扫描配置下比较墙钟中位数从 75.65 降到 30.92 ms，归并从 39.29 升到 84.04 ms。只并行比较无法覆盖归并成本。全量并行还会增加缓冲、文件和取消回收压力。

复评时同时检查 Budget 和实际分配。171 个读者仅文件缓冲就需 10.6875 MiB，当前未单独记入 Budget。已有清场证据只覆盖现有路径，新增排序任务的调度开销、取消尾延迟和净收益均待测。

## 证据边界

- 本审计在主线执行了 `python3 scripts/code_inventory.py`，退出码为 0，结果为 570 个代码文件和 346,534 行。
- 清单通过只证明脚本覆盖范围内的边界和顶层依赖规则通过，不能替代 `make check-docker`、官方 MO 回放、恢复故障注入或性能对照。
- M-01 的 1,009 份原例仍按报告中的直跑、隔离替换、未报告和报差分别统计，不能把基线摸底当作全面兼容签收。
- C-08 已验证调度和资源清理边界，没有同输入的算子主体加速结论。
