# MO 复用、切换与 CN/TN/LogService 评估

> **历史归档 · 2026-12-17**　来自 `089da878` 的旧版材料。文中的“当前”、操作命令、候选和阶段编号仅限原记录。现行入口见[系统架构](../../architecture.md)、[开发路线](../../roadmap.md)和[归档说明](../../archive/README.md)。

日期：2026-11-10。基线：MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`，本项目架构基线 `8e0be69`。
本次检查源码调用链与官方行业资料，没有运行 MO 差分、迁移或分布式故障实验。
后续已完成可执行依赖图、FFI、存储及向量组件实验，见 实测记录（历史路径 `../experiments/README.md`）；不改变上述未验范围。
本文为设计评估；后续本地 alpha 已实现，当前 ABI/能力位见[原生接口](native-api.md)，验收范围见[能力矩阵](../../compatibility.md)。

## 1. 评估结论

- **Refuted：现在可以将数据库业务无缝切到 mo-rust。** 当前已有本地 SQL/事务/向量子集，尚无完整 MO 差分、业务验收或迁移路径。
- **Partially confirmed：Go 应用层可以搬迁。** 职责划分成立；可抽取协议常量与局部编码逻辑，但现有 session/auth/frontend 依赖 Go AST、计划、事务、目录和 batch/vector，不能整包原样迁移。
- **Confirmed：大量能力定义、测试资产和设计经验与语言无关。** 可作为 Rust 的行为规范和验收输入；测试 harness 和内部数据表示需要适配。
- **Refuted：整体工作只是简单搬迁。** 可复用算法与成熟组件，但类型、MVCC、持久化、权限、索引及故障语义仍需实现验证。Rust 版本的资源收益目前为 **Unverified**。
- **建议：保留逻辑职责，按场景部署。** 本地单进程；集群优先评估存储分片与复制日志共同部署；独立共享日志仅在云端弹性需求证明收益后引入。

“Go + Rust”连接方式可以很薄；迁移难度主要在边界两端的数据库语义，而不是 C ABI 函数数量。

## 2. 四种“无缝”必须分别验收

| 切换对象 | 当前可否直接切换 | 最终目标与条件 |
|---|---|---|
| 现有应用、驱动、ORM、SQL | 不能，目标服务尚不存在 | 指定应用通过协议/SQL/错误/变量/权限/事务差分后，争取仅改连接配置；不能由 MySQL wire 兼容推定全部兼容 |
| MO Go 源码 | 不能整包替换；局部资产可抽取 | 保留协议及策略意图，重新接入 Rust 结果、绑定对象和事务 API，切断 Go 内核依赖 |
| 已有数据库、用户、权限、历史数据 | 不能直接接管 | 独立导入、元数据映射、数据校验；已有快照/PITR/分支历史也需专门迁移或明确保留旧系统查询，不能只搬当前表数据便宣称全量迁移 |
| 旧 CN/TN/LogService 节点及磁盘目录 | 不提供混跑兼容承诺 | 不实现旧节点滚动替换和旧数据目录直读；数据库外部切换与内部集群协议兼容是两件事 |

账号/租户/角色的对外语义需保留；不要求内部整数 ID 不变，但所有引用必须一致映射。
密码验证记录能否安全导入取决于算法/插件和格式评估，当前 **Unverified**，不能承诺用户无需重新认证或迁移凭证。
端口、TLS、管理与监控等真实外部依赖同样属于切换清单。

## 3. 哪些复用，哪些适配，哪些 Rust 实现

| 资产/模块 | 处理方式 | 核对依据及边界 |
|---|---|---|
| SQL 用例、预期结果、协议行为、错误规则 | 高优先复用为契约输入 | `test/distributed/cases/`；需要支持其账号切换、并发与结果规则，不是复制文件后就算通过 |
| 字符集/排序规则编号、协议常量 | 可抽取原始定义并保留来源 | `mysql_protocol_predefines.go:17–26` 为不依赖内核的映射；编号存在不等于实现了对应排序语义 |
| MySQL packet/握手/结果编码 | 保留 Go，抽取或采用成熟库后适配 | `mysql_protocol.go:37–51` 依赖 MO batch/vector、plan、process，结果编码需改接 Rust 批次 |
| 会话、预处理、变量 | Go 保留客户端状态，内核状态交给 Rust | `session.go:643–661` 创建 Go 事务处理和编译上下文；不能搬整个 Session |
| 认证、角色和权限 | Go 复用策略语义；重做受限元数据与授权接口 | `session.go:1327–1347` 用后台 SQL/事务查账号；`authenticate.go` 大量依赖 AST、目录与后台执行器 |
| 管理、监控、备份/历史入口 | 复用外部契约，按新 owner 改接 | 不携带旧 HAKeeper/事务/文件操作实现进入 Go 应用层 |
| parser/binder/optimizer/SQL 执行 | Rust 实现或组合成熟 Rust 查询框架 | `mysql_cmd_executor.go:60–80` 直接依赖 compile/parsers/txn/engine；不能保留第二条 Go 内核执行路径 |
| 事务、MVCC、目录、存储、恢复 | Rust 内核统一实现；优先评估可用组件 | 复用 MO 不变量、测试和算法意图，不照搬旧 RPC/线程/缓存层次 |
| 向量与全文库 | 先核对现有 native 资产，再决定 Rust 适配 | MO `vectorindex/hnsw/model.go:38` 使用 USearch，`vectorindex/usearchex/search.go:20–22` 已有 C 接口；不能把这部分算成纯 Go 算法重写收益 |
| protobuf、对象与日志格式 | 借鉴契约信息，不默认沿用兼容包袱 | 即使能生成 Rust 类型，也不代表旧提交、快照、租约和恢复协议已兼容 |

本次没有逐函数完成源码搬迁/许可证审计；“可抽取”是候选边界，不是零修改可编译的证明。
复制/改编代码或测试必须保留适用版权和许可，记录来源 SHA，见 `NOTICE`。
不估算“可直接复用百分比”：没有依赖裁剪与编译实验时，这个数字没有可靠依据。

## 4. MO 三类服务实际做什么

### CN：应用入口、查询计算与事务客户端共同存在

**Confirmed：** `cnservice/server.go:563–570` 创建 frontend；`distributed_tae.go:38–102` 装配事务客户端、共享文件服务、disttae、Logtail 消费；`server.go:794–812` 创建事务客户端和锁服务。
因此 CN 不是等同于未来的 Go gateway，也不是完全没有可恢复缓存/执行状态的简单转发器。

读取链路还与快照有关：`disttae/txn_table.go:2461–2490` 订阅分区状态并检查其能否服务目标快照；不足时尝试历史 checkpoint 路径。
`logtail_consumer.go:1550–1562` 推进已消费时间戳，`txn/client/operator.go:1459–1467` 在 RC 路径等待提交时间戳可见。
这些同步不能在 Rust 版本中直接删除后仍声称读写语义不变。

**迁移建议：** CN 的 Go 入口归 gateway/session/auth/admin；SQL、执行、事务客户端和快照读取归 Rust 的 sql/optimizer/exec/txn。
缓存按查询/租户计费，按需加载；集群独立查询节点必须验证目录、数据和删除增量对读快照均已可见。

### TN：事务与存储 owner，不只是落盘代理

**Confirmed：** `tnservice/factory.go:213–239` 配置 WAL、checkpoint、GC、merge 和 Logtail 服务；
`txn/storage/tae/storage.go:59–82` 启动 TAE 与 Logtail，`:91–112` 委派 Commit/Prepare。
`txn/service/service_cn_handler.go:261–300` 有单分片提交路径与多分片 prepare 路径；这不证明任意线上部署当前都使用多分片事务。

**迁移建议：** Rust 的 txn/catalog/storage/index 是这类职责的 owner。本地直接调用，集群按分片路由。
单分片提交与跨分片事务分开设计；副本一致性不自动提供跨分片原子性。

### LogService：复制日志与控制面托管

**Confirmed：** TN 为 TAE 注入 `WalClientFactory`；TAE 使用 logservice driver。
driver 批量提交调用 `client.Append`，服务端 `handleAppend` → `store.append` → Dragonboat `SyncPropose`。
`store.append` 还检查日志租约结果；不能简化为“普通文件 append”。
`logservice/store.go:444–455` 启动 HAKeeper 的 Raft 状态机；HAKeeper coordinator 检查 CN/TN/日志节点并调度。
因此删除独立 LogService 时，需要重新安置**持久提交、复制、writer fencing、恢复/截断和集群元数据管理**，不是删除业务日志输出。

重要边界：TAE `db/open.go:122–125` 本身已有本地 WAL 分支，但 TN factory 正常 TAE 路径会注入日志客户端。
不能从底层支持 LocalHandle 推出“现有 MO 加一个 standalone 标志就完全不需要 LogService”。本次未追踪所有启动配置组合。

上述事实不证明 CN、TN、LogService 分别占用多少 RSS/CPU；服务资源归因和新拓扑净收益仍为 **Unverified**。

## 5. 可借鉴的行业方案

下表事实来自官方资料；“融入方式”为本项目的设计判断，不是来源对本项目的性能背书。

| 方案 | 可核对的设计 | 融入 mo-rust 的方式 | 不直接照搬的部分 |
|---|---|---|---|
| [DuckDB](https://duckdb.org/docs/2.0/connect/overview) | 支持本地持久数据库与超内存工作负载 spill | 本地完整引擎、明确内存与结果预算；逻辑分层不强制变成网络服务 | 不以其 OLAP 实现推定已满足 MO OLTP/权限/分布式语义 |
| [TiDB/TiKV](https://docs.pingcap.com/tidb/stable/tikv-overview/) | 分片由 Raft 复制，存储节点承担事务；多分片事务另外协调 | 集群优先评估分片 owner 与复制日志同节点部署，查询角色可独立扩展 | 不要求本地运行完整 TiDB/TiKV/PD，也不把 KV 引擎当作完整融合数据库 |
| [Neon](https://neon.com/docs/introduction/architecture-overview) | WAL quorum 确定持久化，pageserver 物化页面，对象存储保存长期历史 | 借鉴“提交日志、数据物化、历史保留”分离，以及精确读取位点；云端弹性场景再评估独立日志 | 不照搬 PostgreSQL 页格式，也不先同时建设独立日志、pageserver 和多套副本系统 |
| [Apache DataFusion](https://datafusion.apache.org/user-guide/introduction.html) | 可扩展 Rust 查询框架，提供优化、批量执行与数据源扩展 | 优先做查询能力接入实验，减少重写成熟算子；MO 类型/方言与事务仍由本项目负责 | 不把现成 query engine 等同于 MO 完整数据库 |
| [raft-rs](https://github.com/tikv/raft-rs#design) | 提供共识核心；日志、状态机、传输仍需集成 | 集群共识候选之一，选型后验证持久化顺序、快照、成员变更与恢复 | 不认为引入 crate 就完成 LogService 或高可用数据库 |

2026-11-14 已将这些名称从拓扑建议收敛到 [ADR 0122 的逐项决策与候选登记](../../adr/0122-single-node-transaction-evolution.md#按决策记录取舍候选与采用门禁)：分别记录适用场景、官方机制、许可证、维护成本、当前采用边界和失败条件。本表仍负责 MO 职责与拓扑对照，候选是否采用及协议互斥约束以 ADR 0122 为准；当前没有新增这些运行时依赖。

## 6. 建议融入的拓扑

### 本地：一套内核，一个进程

```mermaid
flowchart TB
    App[客户端] --> Go[Go 协议 / 会话 / 认证 / 权限 / 管理]
    Go --> ABI[批量 C ABI]
    ABI --> Query[Rust SQL / 优化 / 执行：原 CN 计算职责]
    Query --> Txn[Rust 目录 / MVCC / 事务：原 TN 职责]
    Txn --> Store[Rust 存储 / 索引 / 恢复]
    Store --> WAL[本地 WAL / group commit]
    Store --> Segments[本地不可变数据段 / manifest]
```

上述框内职责在同一进程，通过 Rust 内部调用组合；不增加独立 CN/TN/LogService 进程。
使用组件 WAL 或 COW 的持久化确认；不启动 Raft/发现/跨节点心跳，不提供机器故障下多副本 HA 承诺。
故障模型必须明确：同机进程崩溃可恢复不等于磁盘或整机损坏后仍可恢复。

### 集群：计算可分离，存储与日志优先共同部署

```text
Go 应用入口 + Rust Query（可与数据节点共同部署，也可独立扩展）
                  │ 快照读取 / 写集合 / 事务请求
                  ▼
Rust 分片 owner：MVCC + 索引 + 数据段 + 复制日志
                  │ 同一分片的副本协议
                  ├── 其他故障域的分片副本
                  └── checkpoint / 对象存储（按部署场景）

集群元数据：placement / epoch / 路由 / 故障处理；本地模式没有该网络依赖
```

集群元数据需要自己的正确性契约，可在同一组数据节点上托管独立元数据共识组，不要求起一个独立进程。
这是部署建议；具体共识库、跨分片协议、时间戳分配与路由缓存尚未定案。
外置对象存储不自动替代复制；ACK、可服务水位、checkpoint 上传完成与 GC 安全位点必须分别定义。

独立共享日志为云端场景备选：只有弹性计算启停、独立扩容或恢复指标证明确有收益时，才替换对应持久提交路径。
不在同一事务热路径无依据叠加“存储 Raft 确认 + 独立日志 quorum 确认”两套提交权威。
不能将“复制日志与存储共同部署”曲解为禁止派生数据做必要的恢复落盘。
完整责任和门禁见 [ADR 0002](../../adr/0002-local-and-cluster-topology.md)。

## 7. 最先做的工程验证

1. 协议抽取实验：最小 Go gateway 仅依赖 native 适配，不导入 `matrixone/pkg/sql`、`txn`、`vm`、`container/vector`；验证真实客户端包与 Rust 批次编码。
2. 认证/授权实验：去掉后台 Go SQL 执行，验证受限目录查询、绑定对象访问集合、角色与撤权；不采用循环调用自己登录的通用 SQL 路径。
3. 本地纵向路径：单分片事务、组件持久化/崩溃恢复、基本读写与预算；这是 P1，不是完整替代。
4. 查询框架实验：以 MO 类型、NULL、decimal、join/aggregate、事务快照、取消和 spill 判定复用边界。
5. 集群前置实验：fencing、复制日志落盘/应用顺序、落后副本读取、未决事务恢复、分片移动、跨片原子性。
6. 对相同负载分别测本地、共同部署副本、共享日志方案；包含长期恢复成本、网络、缓存和后台任务，再决定是否服务拆分。

上述端到端、兼容及集群实验尚未运行；组件级实验已另附实测记录。
没有可靠依据将工作量描述为简单代码搬迁，也没有理由先搭完整分布式服务再开始本地引擎。

## 8. 关键源码证据

以下链接全部固定参考 SHA；上述行号对应本次实际读取的本地源码。

| 核对内容 | 源码 |
|---|---|
| 协议对内核表示的依赖 | [mysql_protocol.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_protocol.go#L37) |
| 会话初始化及登录的后台事务 | [session.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/session.go#L643) |
| CN 的 disttae / Logtail 装配 | [distributed_tae.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/cnservice/distributed_tae.go#L38) |
| 快照与分区状态 | [txn_table.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/disttae/txn_table.go#L2461) |
| RC 提交后的可见性等待 | [operator.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/client/operator.go#L1459) |
| TN 注入 WAL/存储配置 | [factory.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/tnservice/factory.go#L213) |
| 单/多分片事务分支 | [service_cn_handler.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/service/service_cn_handler.go#L261) |
| TAE 的本地/远端 WAL 分支 | [open.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/tae/db/open.go#L122) |
| WAL 批量 append 客户端 | [group_committer.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/tae/logstore/driver/logservicedriver/group_committer.go#L114) |
| LogService 的共识提交、租约与 HAKeeper | [store.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/logservice/store.go#L444) |
| 控制面协调对象 | [coordinator.go](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/hakeeper/checkers/coordinator.go#L105) |

评估结论：**Usable with notes**。可据此开展分层与选型实验；不足以据此切换数据库或确定分布式协议。
已检查：上述调用方、owner、适用配置分支、官方方案资料；未检查：全部启动组合、运行资源归因、兼容与故障实验、迁移及回退演练。
