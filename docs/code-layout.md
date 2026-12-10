# 目录、文件规模与组合方式

按变化原因和领域职责拆文件，先跑通真实路径，不预建空模块。当前只有两个 Rust crate。
每个代码文件的物理行数见 [自动清单](code-size-report.md)，运行 `make inventory` 刷新；包含测试、实验、头文件和工具，排除依赖与构建产物。

## 文件规模标准

- 行数、文件数和 diff 大小只作人工检查提示，不设置统一区间或硬上限，不作为质量目标或验收依据。
- 共同维护同一状态、事务或资源生命周期约束的代码优先放在一起，保持 owner 和关键约束可见。
- 混入独立变化的职责、依赖或生命周期且增加理解、修改或测试成本时，才按实际职责拆分。
- 不通过压缩格式、随意搬函数或拆空接口满足行数；先指出不同职责和调用关系。
- 函数表达可命名的用例步骤；错误处理和事务边界不因拆分变得难以追踪。
- 测试跟随 owner，端到端和恢复测试独立；每次能力变化刷新清单与 CHANGELOG。

## 当前目录与责任

```text
cmd/mors/main.go                 version / ping / serve、配置与信号关闭
cmd/mors-compare/main.go         第 103 块工作负载校验、双目标执行与新原始报告入口
deploy/Dockerfile                锁定工具链的多阶段 Linux 构建、非 root 运行时与认证健康检查
deploy/docker-compose.yaml       独立容器、卷、网络及 127.0.0.1:16001 并排入口
deploy/matrixflow-mo.override.yaml Matrixflow mo 服务切换、原端口/卷完整替换
internal/gateway/
  server.go                     MySQL 接入、显式非 loopback 选项、认证后切库、会话生命周期、超时与准入
  mysqlproto/                   go-mysql 服务端局部分支、摘要认证与安全随机挑战
  auth_native_test.go           摘要握手、畸形响应和认证切换验收
  account_login_test.go         初始管理员真实登录/显式角色、租户隔离及重启验收
  packet_budget.go              无压缩帧头、命令和预处理长参数预算
  packet_budget_test.go         真实客户端/畸形包及分片、流水线边界测试
  long_data_budget_test.go      真实客户端长参数、失败与资源释放验收
  result.go                     Rust 类型到 MySQL 文本/二进制结果编码
  server_test.go                真实驱动、认证、事务、向量、重启与关闭验收
  catalog_test.go               真实驱动目录查询与预处理结果验收
  autocommit_test.go            真实驱动自动提交、状态与会话隔离验收
  varchar_test.go               VARCHAR 文本/二进制元数据、Unicode 约束及恢复验收
  unicode_identifiers_test.go   Unicode 对象名普通/预处理查询、UTF-8 标签及类型名验收
  json_test.go                  JSON 元数据、预处理写入、原子性和重启验收
  scalar_float_test.go          FLOAT 字段、二进制/文本结果及真实驱动验收
  vector_metrics_test.go        指标与归一化的文本/二进制字段和真实驱动验收
  vector_ops_test.go            向量及布尔字段、参数、空结果的真实驱动验收
  vector_unary_test.go          向量 abs/sqrt、NULL 与负零的真实驱动验收
  vector_slice_test.go          切片空向量、参数、字段和无效 native 值验收
  vector_literal_test.go        向量字面量、错误及预处理写入真实驱动验收
internal/compare/
  workload.go                   固定官方/合成输入、语句身份与确定性 SHA-256
  runner.go                     统一 MySQL 会话、原始结果、交替批次与 cgroup/du 采样
  report.go                     原始报告 schema、正确性比较、资格汇总与完整性校验
  compare_test.go               输入一致性、NULL/空串、schema 与测量资格回归
internal/kernel/
  native.go / native_test.go    ABI/版本协商
  database.go                   唯一 cgo 适配、句柄、请求、取消与释放
  database_test.go              并发关闭、取消、父子生命周期、无效请求
  account_test.go               账号摘要跨语言一致性、查询与并发关闭
  tenant_test.go                内部租户会话跨 Go/C/Rust 隔离、回滚与重启
  recovery_test.go              SQL/native 子进程强杀恢复、损坏头拒绝
  experiments*.go               可选批量 FFI/取消实验
api/native/mors.h               正式 C ABI；experiments.h 是隔离实验接口
crates/bridge/src/
  lib.rs                        版本及能力位导出
  database.rs                   具体句柄表、C 请求/结果所有权、panic 边界
  experiments.rs                可选 FFI 组件实验
crates/kernel/src/
  lib.rs                        模块与已验收子集能力位
  batch.rs                      类型化列批、独立 NULL 有效性、JSON 列化解码与批行引用
  engine.rs                     引擎/会话、事务与内部租户生命周期、用例编排
  engine/accounts.rs            账号目录、创建/删除事务、校验与故障注入
  engine/account_sql.rs         有限账号 SQL 识别、管理员校验与摘要生成
  engine/protected_databases.rs protected_databases 变量、v71 租户持久值与普通角色写保护
  engine/query_result.rs         保存结果 sidecar、GLOBAL/SESSION、连接历史、依赖鉴权与生命周期
  engine/derived_query.rs       有界派生来源执行、真实来源鉴权与事务快照
  engine/subquery.rs            同一事务内的独立谓词/标量子查询、逐来源鉴权、缓存和预算
  engine/insert_select.rs       同一授权事务内的来源物化、类型化赋值与直接字面量转换
  engine/temporary.rs           会话私有 RocksDB、临时表路由、事务保存点、数据库代际及预算
  catalog_query.rs              从事务目录视图生成 DESC/SHOW 元数据和建表文本
  sql.rs                        单一 parser、参数绑定、支持范围校验
  bind.rs                       名称/表达式类型与函数形状校验
  context.rs                    语句求值使用的会话状态
  schema.rs                     表定义、Unicode 名称简单小写与比较、约束、写入类型校验
  default_expr.rs               确定性算术及 TypedString 默认值的 DDL 常量折叠
  json.rs                       JSON 赋值校验、路径候选及 MO 可见文本格式
  unnest.rs                     七列 UNNEST Schema、JSON 直接子成员行与 outer/预算边界
  series.rs                     生成行源识别、UNNEST 路由及有界 APPLY 计划
  expr.rs                       标量/编译批求值、三值选择集、NULL/比较、保守主键定位选择
  time_zone.rs                  会话时区解析、UTC 与本地日历转换
  timestamp.rs                  TIMESTAMP 赋值、比较、展示与主键编码
  temporal_extract.rs           EXTRACT 分来源类型绑定与时间/时长格式
  temporal_conversion.rs        有界日期转换、解析及 DATE_FORMAT 日历/时钟 token
  string_cast.rs                文本/字节类型声明、显式 CAST 与赋值边界
  string_functions.rs           字符串函数绑定、类型化求值及字节/码点操作
  labels.rs                     MO 未别名 SELECT 表达式的统一递归标题格式
  aes_functions.rs              AES ECB/CBC 字节求值、padding、密钥折叠及取消/结果预算
  decimal.rs                    精确 DECIMAL CAST/赋值、比较、算术及取整
  numeric_cast.rs               数值 CAST、Go 十六进制浮点文本归一及受检转换
  scalar_math.rs                标量数学重载、常量刻度、精确取整及 MO 诊断
  comment_storage_tests.rs      列注释目录、最低读取格式的故障注入和强杀恢复
  unicode_name_storage_tests.rs Unicode 目录名称及 v63 读取门禁的故障注入和强杀恢复
  binary_storage_tests.rs       二进制目录、行与索引的故障注入和强杀恢复
  query.rs                      过滤、窗口接入、投影、排序、LIMIT 与内部输出类型
  sort.rs                       普通结果与窗口共用的方向、NULLS FIRST/LAST 和标量比较
  window.rs                     有界 ROW_NUMBER 绑定、过滤后物化、分区排序与稳定编号
  aggregate.rs                  标量/列批输入共用组键与聚合状态机、分组/DISTINCT 预算及 spill
  write.rs                      DDL/DML 校验、准备/执行共享目标与赋值绑定、写集合与原子应用
  storage.rs                    RocksDB 租户键与视图、目录读取、行定位、标量扫描与同事务列批扫描
  load.rs                       文本/Parquet 导入、有序并行文本批解析与原单写事务写回
  sequences.rs                  独立序号存储生命周期、格式身份、对象及批量分配
  vector.rs                     f32/f64 文本解析、向量解码/转换、切片、维度/有限值、abs/sqrt 与 L2/L2²
  vector_metrics.rs             精确指标与归一化、输入精度和数值边界
  vector_ops.rs                 向量运算类型推导、逐元素/标量计算与比较
  variables.rs                  当前 alpha 系统变量读取和直接投影命名，未知变量拒绝
  types.rs                      值、schema、错误、预算与取消的共享类型
  bin/*_lab.rs                  可选存储、向量和账号启动实验
crates/kernel/tests/batch_plane.rs 跨批过滤/聚合与标量对照、点查、极值、文本并行导入和原子回滚
crates/kernel/tests/local_sql.rs Rust SQL/事务/向量/边界验收
crates/kernel/tests/protected_databases.rs protected_databases 的 MOI 原形状、账号隔离、写保护、重开与格式验收
crates/kernel/tests/query_results.rs 保存结果、历史、扫描/metadata、依赖权限、损坏/orphan 与重开验收
crates/kernel/tests/auto_increment_offset.rs 会话建表偏移、变量校验、持久/临时序号与重开验收
crates/kernel/tests/transaction_snapshots.rs 只读稳定快照、首次持久写升级、写纪元冲突与临时/PREPARE 边界
crates/kernel/tests/transaction_isolation.rs RC 语句行/目录快照、写等待、超时、取消、SET TRANSACTION 与 SI 守护
crates/kernel/tests/predicate_subqueries.rs 独立谓词/标量子查询的作用域、NULL、基数、权限、事务及预算
crates/kernel/tests/expression_labels.rs 普通、聚合、派生、JOIN 与 PREPARE 的 MO 自动列名
crates/kernel/tests/string_search.rs 字符串搜索、替换、切分、计数转换及 ISNULL 边界
crates/kernel/tests/string_assignments.rs 类型化文本赋值、直接字面量错误、列数、参数与默认值恢复
crates/kernel/tests/string_composition.rs 精确中间计算、ANY_VALUE、分组及 UTC 语句时间共同依赖
internal/gateway/string_composition_test.go 字符串组合普通/预处理值、字段与 UTC 时间验证
crates/kernel/tests/string_dml_binding.rs DML 准备期绑定、执行重绑定、权限、临时表及事务隔离
internal/gateway/string_dml_binding_test.go 真实客户端 DML 准备/执行错误、参数、原子性及 schema 生命周期
crates/kernel/tests/temporary_tables.rs 会话临时表遮蔽、事务、权限、目录、生命周期和预算
crates/kernel/tests/unicode_identifiers.rs Unicode 名称绑定、碰撞、租户/授权、格式及旧读取器拒读
internal/gateway/temporary_test.go 临时表普通/预处理协议、回滚、断连及错误诊断
crates/kernel/tests/catalog_queries.rs 目录查询、失败边界、重新建表和重启验收
crates/kernel/tests/autocommit.rs 自动提交、事务 DDL、断连及删库预算验收
crates/kernel/tests/varchar.rs   VARCHAR 写入/事务、读取版本和身份损坏验收
crates/kernel/tests/scalar_float.rs FLOAT 精度、混合计算、写入/恢复与读取版本门禁
crates/kernel/tests/tenant_namespaces.rs 内部租户目录/行隔离、事务、格式门禁与重启
crates/kernel/tests/account_directory.rs 内部账号持久化、隔离、损坏与旧版本门禁
crates/kernel/tests/account_drop.rs 账号删除、旧会话、实际键清理、重启和旧版本门禁
crates/kernel/tests/vector_metrics.rs 指标/归一化、精度、事务及重启验收
crates/kernel/tests/vector_ops.rs 算术/比较、参数、错误原子性及回滚重启验收
crates/kernel/tests/vector_unary.rs abs/sqrt 精度、负零、NULL 与结果字段验收
crates/kernel/tests/vector_slice.rs 切片组合、可变长度写入与读取版本/事务验收
crates/kernel/tests/vector_literal.rs 文本精度、错误、失败语句及事务验收
crates/kernel/tests/common/mod.rs 两组 SQL 集成测试共用的临时引擎/目录 Fixture
scripts/code_inventory.py        行数与已有语言/模块边界检查
scripts/mo_compare.py            独立双容器生命周期、环境证据、官方 TPCH 与派生对比摘要
scripts/test_mo_compare.py       性能资格、错误保留与四份官方文件严格完整性测试
scripts/mo_regression.py         单范围官方 case/result、临时 SQL 服务与完整性判定
scripts/mo_regression_isolate.py 对领域异常文件续跑隔离服务/JVM、增量保存结果
scripts/mo_regression_report.py  核对输入/二进制后合并领域与隔离报告
scripts/mo_regression_suite.py   分领域隔离 JVM/引擎、冻结二进制和汇总
scripts/prepare_mo_tester.py      固定官方工具版本、严格列数补丁和 Java 回归
scripts/test_mo_regression.py     零执行/部分执行/异常/忽略/超时不能误报通过
scripts/autocommit_probe.py      隔离服务、可选 MO 容器及 JDBC 自动提交差分
scripts/admin_role_probe.py      隔离服务和临时 MO 容器的初始管理员角色差分
scripts/vector_metric_probe.py   隔离服务及可选 MO 容器的向量指标差分
scripts/vector_ops_probe.py      向量算术/比较差分和本地 smoke
scripts/vector_unary_probe.py    向量 abs/sqrt、类型推导差分和本地 smoke
scripts/vector_slice_probe.py    切片差分、旧读取器拒绝与新读取器重启验收
scripts/vector_literal_probe.py  向量文本及错误的隔离服务差分和本地 smoke
scripts/vector_hex_probe.py      十六进制向量字面量、事务和参数的隔离服务差分
scripts/scalar_float_probe.py    FLOAT JDBC 差分、旧读取器与双向 ABI 门禁
scripts/vector_hex_oracle.go     固定种子生成数值边界并输出 Go 浮点参考结果
scripts/VectorMetricProbe.java   向量数值、错误与实际 JDBC/wire 元数据探针
scripts/VectorOpsProbe.java      逐元素/标量运算与比较 JDBC 差分样例
scripts/VectorUnaryProbe.java    abs/sqrt、混合精度与嵌套表达式 JDBC 样例
scripts/VectorSliceProbe.java    向量切片、列写入及重启读取 JDBC 样例
scripts/VectorLiteralProbe.java  向量文本、列写入及预处理错误 JDBC 样例
scripts/VectorHexProbe.java      十六进制向量文本、写入、回滚和 JDBC 参数样例
scripts/ScalarFloatProbe.java    FLOAT 写入、计算、事务和 JDBC 字段样例
scripts/AutocommitProbe.java     JDBC 文本、预处理、事务和跨连接可见性探针
scripts/AdminRoleProbe.java      JDBC 账号角色、错误身份与权限边界探针
scripts/CheckConnect.java        临时参考容器 SQL 就绪探针
scripts/TesterMetadataCheck.java 列数不同必须返回不相等，保留元数据比较
upstream/mo-tester-metadata.patch 官方比较器列数越界修补，不修改 case/result
upstream/mo-tester-builtin-cleanup.patch 官方测试器复用内置库保护清单
experiments/run.py               组件实验；service_smoke.py 为独立 CLI 验收
experiments/mysql-auth-probe/     不进入生产构建的摘要认证握手实验
```

`target/`、`bin/` 和临时数据库为生成物。测试只使用合成数据，不连接现有 MO。
`make check` 与 `make experiments` 顺序运行，Go 链接同一 Rust 静态库产物。
主模块 Go 检查覆盖 `cmd/...` 与 `internal/...`，不遍历 `target/` 中的临时探针；如主模块新增其他 Go 源码目录，须同步扩展 Makefile 中的检查范围。独立实验模块由 `make experiments` 检查。
构建把 Rust archive/头文件摘要加入 cgo flags，使 Go 缓存失效；避免仅修改 Rust 后仍链接或测试旧内核，不清空用户全局缓存。

## 列式存储代码与 SQL 接线

当前 SQL 通过 [engine.rs](../crates/kernel/src/engine.rs) 和 [storage.rs](../crates/kernel/src/storage.rs) 访问权威行数据和[派生列块](../crates/kernel/src/storage/column_blocks.rs)。下表对应 [ADR 0178](adr/0178-rocksdb-column-engine.md) 在集成分支上的权威列布局候选。

| 职责 | 代码与覆盖范围 |
|---|---|
| 格式和键空间 | [format.rs](../crates/kernel/src/storage/column_engine/format.rs) 定义有序键、MCOL 列值、ZoneMap 与 Bloom 编码。[column_space.rs](../crates/kernel/src/rocks/column_space.rs) 在 RocksDB 默认 CF 中隔离该键空间。 |
| 写入和封存 | [write.rs](../crates/kernel/src/storage/column_engine/write.rs) 管理有界私有片段并借用现有事务写租约。[layout.rs](../crates/kernel/src/storage/column_engine/layout.rs) 管理热行、点查定位、排序封存和候选发布。 |
| 投影和扫描 | [read.rs](../crates/kernel/src/storage/column_engine/read.rs) 在同一快照下读取投影列，合并可见热行和删除版本。逐列持久统计与 SQL 谓词绑定待接线。 |
| 提交和快照 | [mvcc.rs](../crates/kernel/src/storage/column_engine/mvcc.rs) 管理提交水位、目录根和原子发布。候选读视图可借用 SQL 已选定的 RocksDB 快照。 |
| 目录和门禁 | [catalog.rs](../crates/kernel/src/storage/column_engine/catalog.rs) 管理稳定列 ID、布局代次、块目录和候选启用标记。[object_ids.rs](../crates/kernel/src/object_ids.rs) 在现有事务内预留持久 ID。普通 SQL Engine 最高读取格式 83。 |

第六轮候选中，目录列键保存校验后的对象范围引用；[rocks.rs](../crates/kernel/src/rocks.rs) 为持久数据库派生专用对象根并同步其父目录。封存对象和 SQL 接入的完整验收仍待合流，见 [ADR 0178](adr/0178-rocksdb-column-engine.md)。

## 高内聚、低耦合的组合

```mermaid
flowchart TD
    CLI[Go cmd/mors] --> Gateway[Go gateway]
    Gateway --> Adapter[Go internal/kernel]
    Adapter --> Bridge[Rust bridge]
    Bridge --> Engine[Rust engine]
    Engine --> SQL[sql]
    Engine --> Query[query]
    Engine --> Write[write]
    Engine --> CatalogQuery[catalog_query]
    Engine --> Storage[storage]
    Engine --> Sequences[sequences]
    Write --> Sequences
    CatalogQuery --> Schema[schema]
    CatalogQuery --> Storage
    Sequences --> Storage
    Query --> SQL
    Write --> SQL
    Query --> Expr[expr]
    Write --> Expr
    SQL --> Bind[bind]
    SQL --> DefaultExpr[default_expr]
    Write --> DefaultExpr
    DefaultExpr --> Expr
    DefaultExpr --> Schema
    Expr --> Bind
    Bind --> Schema
    Expr --> Schema
    Schema --> Vector[vector]
    Expr --> Vector
    Expr --> VectorOps[vector_ops]
    Bind --> VectorOps
    VectorOps --> Vector
    Bind --> Variables[variables]
    Expr --> Variables
    Variables --> Types
    Storage --> Types[types]
    Vector --> Types
```

图省略上层对共享类型、schema 和 storage 的直接依赖；源码直接模块依赖环检查纳入 `make check`。
组合使用具体类型与直接调用，没有通用插件、反射式 registry 或空 CN/TN 包。
bridge 的句柄表只管理现有引擎、会话、缓冲区的实际所有权。

| 变化 | 修改 owner | 不应影响 |
|---|---|---|
| MySQL 包/结果编码 | gateway | SQL 求值、磁盘格式 |
| ABI 布局/缓冲区释放 | bridge + internal/kernel | Rust SQL/存储语义 |
| 标量运算 | bind + expr；向量计算归 vector / vector_metrics / vector_ops | Go 不计算 SQL、行格式不变 |
| VARCHAR 类型/长度 | types + schema；write 原子提高最低读取版本 | Go 不检查字符长度；Cell::Text 不新增副本类型 |
| SQL 形状 | sql + query/write 用例 | Go 不增加第二套 parser |
| 行定位/目录读取 | storage | wire protocol |
| DESC/SHOW 建表文本 | catalog_query + sql；目录事实仍由 storage/schema 所有 | Go 不重复解析表定义 |
| 当前系统变量读取 | variables + bind/expr | Go 不伪造初始化 SQL 结果 |
| 提交/回滚/失败状态 | engine + 存储契约测试 | Go 不自行判断提交结果 |

当前执行器直接消费 sqlparser AST，schema 也使用 AST，这是已有小型子集的实际耦合。
接入真实优化规则或第二个执行框架时，再引入必要的类型化计划，不预建 optimizer/plan 空层。
storage/vector/types 不依赖 parser；通用错误构造归 types，避免底层反向依赖 SQL。
当前没有 Arrow 流、完整优化器、ANN 持久索引或集群实现；未来按真实能力创建文件。
