# MO 替代能力矩阵

最终目标是 MO 的对外能力对齐；以下分期顺序不构成永久删减。
当前仅跨语言构建骨架可用，**不能替代 MO**。

## 基线与证据口径

参考版本固定于 [`upstream/matrixone.toml`](../upstream/matrixone.toml)：
`matrixorigin/matrixone@f964de9bf3494da9afed7e001f0b44ba23b6f8eb`。
基线是当前检查的源码，不等于本机运行镜像，也不保证涵盖所有 MO 商业服务。

**Confirmed：** 已查看的源码存在 parser/plan/compile/vm/TAE、向量和全文实现；
[`test/distributed/cases`](https://github.com/matrixorigin/matrixone/tree/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases)
含 775 个 `.sql` 文件及下表领域目录。这证明可作为能力调查与测试输入，不证明测试都通过或本项目已兼容。

**Unverified：** 全部测试在参考版本的运行结果、具体并发隔离语义、真实业务 SQL 覆盖率、生产迁移与性能收益。
README 的产品能力描述只用于列出范围，不代替行为证据。
MO 与 MySQL 并非所有行为一致，见
[`mysql-compatibility-exceptions.md`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/docs/cn/mysql-compatibility-exceptions.md)。
因此“客户端使用 MySQL 协议”不能作为 SQL 完全兼容的证明。

## 状态定义

| 状态 | 含义 |
|---|---|
| Planned | 已规划，无对应实现 |
| Implemented | 已有实现，尚未完成该能力的验收 |
| Verified | 指定版本、配置与范围内的验收通过；须关联证据 |
| Gap | 已发现可复现的对外差异，必须登记用例与处理阶段 |
| Unverified | 目标语义或环境缺少证据，需调查，不能直接推定兼容 |

状态必须细化到具体行为/用例，不能用一条 SELECT 通过把整行能力改为 Verified。
源码证据状态与新实现状态分开维护；尚未实现不等同于发现具体实现 bug。

## 能力与替代门禁

下表源码路径均相对 MO 参考提交；测试目录相对 `test/distributed/cases/`。
P0–P7 见 [路线图](roadmap.md)。未列出的新能力应在跟进上游时补入，不视为默认不支持。

| 对外能力 | 已核对的基线位置 / 测试目录 | 本项目状态 | 验收重点 / 阶段 |
|---|---|---|---|
| Go/Rust 原生版本协商 | 本仓库 `native_test.go`、bridge 单测 | Verified：本地 macOS arm64 | ABI major、版本与零能力位；P0 |
| MySQL 协议、驱动与 ORM | `pkg/frontend/`；`prepare`、`system_variable` | Planned | 握手/认证、包边界、字符编码、预处理、metadata、错误；P1/P2 |
| SQL 方言、类型、NULL、转换 | `pkg/sql/parsers/`、`pkg/sql/plan/`；`dtype`、`expression`、`charset_collation`、`pg_cast` | Planned | 不止语法，含精度、排序、时区和错误；P1/P2 |
| DDL、目录、系统表 | `ddl`、`database`、`table`、`metadata`、`view`、`temporary` | Planned | 依赖、原子变更、隐式提交、information_schema；P1/P2 |
| DML、主键、约束和索引 | `dml`、`replace_statement`、`foreign_key`、`auto_increment`、`sequence`、`fake_pk` | Planned | 错误及 affected rows、回滚、唯一性、并发冲突；P1/P2 |
| 事务与隔离、锁、取消 | `pkg/vm/engine/tae/`；`optimistic`、`pessimistic_transaction`、`disttae` | Planned；精确隔离语义 Unverified | 并发历史、read-your-writes、死锁、DDL、未知提交结果；P1/P2/P6 |
| 连接、聚合、子查询、CTE、窗口 | `join`、`subquery`、`cte`、`recursive_cte`、`window`、`union`、`time_window` | Planned | 结果多重集、NULL、相关查询、内存压力与 spill；P3 |
| 优化器、统计、EXPLAIN、计划缓存 | `optimizer`、`analyze`、`hint`、`plan_cache` | Planned | 语义等价、失效、真实计划、关键业务性能；P3 |
| 多租户、账号、角色、权限 | `tenant`、`security`、`zz_accesscontrol`、`sql_inject` | Planned | 所有对象与旁路隔离、撤权、重绑定、恢复后权限；P2 |
| 数组、向量类型/函数及检索 | `pkg/vectorindex/`；`array`、`vector` | Planned | 距离/top-k、过滤、更新删除、索引恢复、快照可见性；P4 |
| 全文与融合查询 | `pkg/fulltext/`；`fulltext` | Planned | 分词/评分/DDL、事务新写入、标量过滤与关联；P4 |
| JSON、地理与扩展函数 | `function`、`geo`、`dtype` | Planned | 函数、返回类型和异常；函数清单需逐项提取；P2/P5 |
| LOAD/导入导出、Stage、外部数据 | `load_data`、`stage`、`save_query_result`、`query_result` | Planned | 格式、权限、部分失败、原子性与大数据内存；P5 |
| UDF、过程及插件能力 | `udf`、`procedure`、`plugin` | Planned | 语言/协议覆盖、资源限制、安全与错误；P5 |
| 备份/恢复、增量与灾难恢复 | `pkg/sql/parsers/tree/backup.go`；`snapshot`、`pitr` | Planned | 一致性点、格式、故障中断与恢复后校验；P5 |
| 快照、时间旅行、分支/合并 | `snapshot`、`pitr`、`git4data` | Planned | 目录与数据历史、冲突、权限、保留水位；P5 |
| 发布订阅及变更交换 | `publication_subscription`；CDC 具体协议待调查 | Planned；CDC 契约 Unverified | 位点、顺序、重放、租户与保留关系；P5 |
| 分布式存储、事务及扩缩容 | `disttae`、`pkg/vm/engine/tae/`；节点协议专项调查 | Planned；故障语义 Unverified | fencing、副本、跨片提交、分区与恢复；P6 |
| 运维、配置、指标和系统任务 | `system`、`system_variable`、`task`、`feature_limit` | Planned | 可服务状态、参数、关闭、资源限制与外部管理契约；贯穿各阶段 |
| 应用替换、数据迁移与回退 | 需引入实际应用查询/驱动清单 | Planned；业务覆盖 Unverified | 迁移前后数据、并发行为、性能及故障演练；P7 |

以上为领域清单，不是完整 SQL/函数枚举。P1/P2 必须从上游测试和真实调用中生成更细的机器可执行清单。
云平台私有控制面不从开源仓库推定存在；如应用依赖对应接口，将其登记为额外待验证外部契约。
内部节点端口与拓扑不要求照搬，但客户端实际依赖的管理/监控接口不能静默取消。

## 差分测试规则

每条能力记录应含：目标 MO SHA/镜像摘要、查询/协议输入、前置数据/配置、预期类型及结果、错误码/SQLSTATE、事务状态、本项目版本、原始证据和结论。
参考服务以独立临时实例运行，避免污染本机正在使用的 MO；不以版本不一致的本机实例自动生成权威结果。
运行器必须理解上游 case 的账号切换、等待、并发和结果规则，不能只按分号切 SQL。

结果比较需区分有序结果与无序多重集；后者保留重复项。
精确比较类型、NULL、decimal 和错误，不默认把所有数值转 float；近似向量召回使用明确阈值和精确基线。
不得把偶发超时、权限错误或损坏错误归一化成“环境差异”后忽略。
一致性用历史与故障测试验证，不只比较最终表内容。

## 差异与升级记录

目前尚无可执行 SQL 实现，具体行为差异用例尚未产生；表中 Planned 不表示兼容。
开始实现后每条 Gap 包含复现、影响面、目标阶段、修复或显式不兼容决策与回归测试。
用户要求的对齐能力不能由开发者自行标记为“无需实现”；更改最终范围需用户决定。

跟进 MO 新版本：固定新 SHA → 检查上游能力/行为变化 → 更新清单 → 在两侧运行相关回归 → 记录差异 → 更新 `upstream/matrixone.toml` 和 `CHANGELOG.md`。
构建不自动下载或执行 upstream latest；版本推进与日常构建解耦，既可持续跟进又保持可复现。

## 最终替代判定

只有在目标能力逐项验收、实际业务轨迹通过、迁移与回退演练完成、崩溃/隔离验证通过且资源预算达标后，才能声明指定版本/场景可替代 MO。
任何未验证领域都必须保留在能力报告中；阶段完成不等于所有场景通过。
