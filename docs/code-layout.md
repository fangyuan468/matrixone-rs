# 目录与代码文件组织

目录按领域职责组织；Rust 先用两个 crate、内部模块保持单向依赖。
下文分别列出**已存在文件**与**按阶段创建的规划文件**。规划目录不会提前创建空代码或成功占位接口。

## 当前文件

```text
matrixone-rs/
├── README.md                         # 定位、当前状态、设计入口
├── AGENTS.md                         # 开发与变更约束
├── CHANGELOG.md                      # 实际交付及验证记录
├── LICENSE / NOTICE                  # Apache-2.0 与来源
├── Cargo.toml / Cargo.lock           # Rust workspace；锁定依赖
├── rust-toolchain.toml               # 固定 Rust 工具链
├── go.mod                           # Go module，当前无第三方依赖
├── Makefile                         # build / check / clean
├── .gitignore                       # 编译、数据与 profile 产物
├── .github/workflows/ci.yml          # Linux / macOS 构建验证
├── upstream/matrixone.toml           # MO 参考提交与推进规则
├── api/native/mors.h                 # 已实现的 C ABI 声明
├── cmd/mors/main.go                  # 程序入口；目前仅 version
├── internal/kernel/
│   ├── native.go                    # 唯一 cgo 包；ABI/版本读取
│   └── native_test.go               # 真实 Go→C→Rust 链接测试
├── crates/
│   ├── kernel/
│   │   ├── Cargo.toml               # mors-kernel
│   │   └── src/lib.rs               # 内核版本与能力声明
│   └── bridge/
│       ├── Cargo.toml               # mors-bridge，staticlib / rlib
│       └── src/lib.rs               # 三个只读 C ABI 导出及测试
└── docs/
    ├── architecture.md              # 分层、行为与不变量
    ├── code-layout.md               # 本文：文件职责与依赖
    ├── native-api.md                # 跨语言契约与演进
    ├── compatibility.md             # MO 能力、证据与状态
    ├── roadmap.md                   # 阶段验收、测试与交付门禁
    └── adr/0001-go-application-rust-kernel.md
```

`target/`、`bin/` 为生成物，不提交；数据库数据、临时文件与性能采样不放源码目录。
当前没有 SQL server、数据目录初始化命令和数据库运行配置。

## Go 应用层规划

以下文件在对应功能进入实施时创建。阶段编号见 [路线图](roadmap.md)。

| 路径/文件 | 责任及主要输出 | 阶段 |
|---|---|---|
| `cmd/mors/main.go` | CLI 解析、组合根、启动与关闭；不写数据库业务 | 已有；P1 扩展 |
| `internal/config/config.go` | 启动参数解析与校验；区分应用和内核配置 | P1 |
| `internal/gateway/server.go` | 监听、连接限额、接入停止及连接排空 | P1 |
| `internal/gateway/connection.go` | 握手/命令/结果协议状态与断连处理 | P1 |
| `internal/gateway/protocol.go` | 包编码、错误映射、能力协商；优先评估成熟库 | P1 |
| `internal/session/session.go` | 认证身份、租户、角色、请求与内核句柄关联 | P1 |
| `internal/session/variables.go` | 会话变量类型、作用域与内核同步 | P2 |
| `internal/auth/authenticate.go` | 认证协议及凭证校验，不直接操作数据库文件 | P1 |
| `internal/auth/authorize.go` | 对 Rust 提供的访问集合执行权限策略 | P2；P1 限定单一主体 |
| `internal/kernel/native.go` | cgo 入口、版本协商与原生类型转换 | 已有 |
| `internal/kernel/engine.go` | Open/Close、内核配置、健康；封装引擎句柄 | P1 |
| `internal/kernel/session.go` | Session、事务请求与生命周期适配 | P1 |
| `internal/kernel/statement.go` | Prepare/Execute、访问集合及授权结果适配 | P1/P2 |
| `internal/kernel/cursor.go` | 批次租约、Arrow 释放、取消和背压 | P1 |
| `internal/kernel/error.go` | 原生错误到 Go 类型；不吞掉未知提交结果 | P1 |
| `internal/admin/http.go` | 受控健康与管理入口，权限独立检查 | P1/P2 |
| `internal/admin/metrics.go` | 聚合两侧指标并导出；保持原始计费口径 | P1 |

Go 包依赖：`cmd` 组合各包；`gateway` 使用 `session/auth/kernel`；`auth` 通过 `kernel` 读取受限元数据；`admin` 调用 `kernel`。
`kernel` 不导入 gateway/auth/session。公共身份与访问类型先放唯一 owner 附近，不为打破循环建立泛化 `common` 包。
只有 `internal/kernel` 出现 `import "C"`。其他包不接触原生指针、Arrow release 函数或 Rust 分配器。
Go 不出现 SQL parser、优化器、WAL 或事务冲突判定的第二套实现。

## Rust bridge 规划

| 文件 | 责任 | 阶段 |
|---|---|---|
| `crates/bridge/src/lib.rs` | C ABI 导出、参数校验与请求适配；错误不得 unwind 过边界 | 已有；P1 扩展 |
| `crates/bridge/src/handles.rs` | 不透明引擎/会话/语句/游标句柄；失效与释放规则 | P1 |
| `crates/bridge/src/error.rs` | 稳定状态码、SQLSTATE、显式错误释放 | P1 |
| `crates/bridge/src/stream.rs` | Arrow C Data/Stream 适配与批次租约 | P1 |

bridge 只依赖内核公开 API，不含 SQL/存储业务。`unsafe` 限制在实际 FFI 必需位置，每处写明安全前提。
`api/native/mors.h` 与实现同步演进；当前不把尚未实施的函数提前写成可调用声明。

## Rust kernel 规划

所有路径相对 `crates/kernel/src/`；同一领域小规模时可先用单文件，达到实际复杂度再拆为表内文件。
这里给出稳定职责和建议落点，不要求第一阶段创建所有文件。

| 模块与文件 | 责任 | 首次阶段 |
|---|---|---|
| `lib.rs`、`engine.rs` | 最小公开 API、引擎配置、请求编排及关闭顺序 | 已有/P1 |
| `types/mod.rs`、`scalar.rs`、`column.rs`、`batch.rs`、`ids.rs` | 统一类型/NULL/批次、稳定对象与事务标识 | P1 |
| `runtime/mod.rs`、`memory.rs`、`cancel.rs`、`metrics.rs` | 内存租约、取消、可观测状态 | P1 |
| `runtime/scheduler.rs` | 查询并行与后台任务配额；不引入通用调度平台 | P3 |
| `sql/mod.rs`、`parse.rs`、`bind.rs` | 方言解析、名称与类型绑定、访问依赖 | P1 |
| `sql/logical.rs`、`physical.rs` | 逻辑/物理计划表示，供优化和执行共享 | P1/P3 |
| `sql/functions.rs` | 函数签名、类型与求值语义；按实际增长再细分 | P2 |
| `optimizer/mod.rs`、`rules.rs`、`cost.rs` | 语义保持的规则、统计与代价；不执行查询 | P3 |
| `exec/mod.rs`、`pipeline.rs`、`expr.rs`、`scan.rs`、`write.rs` | 批量数据流、表达式、读写算子 | P1 |
| `exec/join.rs`、`aggregate.rs`、`sort.rs`、`spill.rs` | 连接、聚合、排序及溢写 | P3 |
| `catalog/mod.rs`、`schema.rs`、`snapshot.rs` | 对象定义、目录版本、系统表读视图 | P1/P2 |
| `txn/mod.rs`、`transaction.rs`、`mvcc.rs`、`conflict.rs` | 事务状态、快照、冲突与提交协调 | P1/P2 |
| `storage/mod.rs`、`wal.rs`、`recovery.rs` | 存储边界、日志、恢复与文件格式 | P1 |
| `storage/manifest.rs`、`segment.rs`、`checkpoint.rs` | 段元数据、列式段、检查点与回收 | P1/P3 |
| `index/mod.rs`、`primary.rs`、`secondary.rs` | 主键定位、二级索引维护与一致性 | P1/P2 |
| `index/vector.rs`、`fulltext.rs` | 检索索引、增量可见性与恢复 | P4 |
| `history/mod.rs`、`snapshot.rs`、`pitr.rs`、`branch.rs` | 历史视图与分支操作，复用事务时间线 | P5 |
| `exchange/mod.rs`、`import.rs`、`export.rs`、`cdc.rs` | 数据交换与提交位点管理 | P5 |
| `extension/mod.rs`、`udf.rs`、`procedure.rs` | 外部函数与过程能力；安全边界单独设计 | P5 |
| `replication/mod.rs`、`log.rs`、`shard.rs` | 副本日志、分片及分布式提交入口 | P6 |

`mod.rs` 只用于模块声明、必要公开类型和小规模领域代码，不创建空模块树。
物理计划、表达式与类型的归属统一，不能在 sql/optimizer/exec 各维护一套可漂移的结构。
是否采用 Arrow/DataFusion/现成存储库会改变文件实现量；选型后更新本表，不照着目录重新实现第三方库。
禁止依赖方向与持久化 owner 以 [架构第 4 节](architecture.md#4-内核分层与依赖方向)为准。

## 测试与工具组织

以下均为规划，功能实施时同步创建真实用例：

| 路径 | 验证内容 |
|---|---|
| Go 同目录 `*_test.go`、Rust 单元测试 | 纯逻辑、状态转换与边界 |
| `crates/bridge/tests/` | 真实 ABI、所有权、并发、取消与释放 |
| `crates/kernel/tests/` | 内核端到端、事务历史、格式与恢复 |
| `tests/protocol/` | MySQL 客户端/驱动、包边界、预处理、错误和断连 |
| `tests/compat/` | MO 差分运行器、基线清单、输出规范化与差异登记 |
| `tests/recovery/` | 子进程 crash、故障注入、文件损坏与旧格式 fixture |
| `tests/workloads/` | 应用迁移与业务事务轨迹；只用合成/获授权脱敏数据 |
| `bench/` | 固定查询、数据生成器、环境与原始测量结果说明 |
| `scripts/` | 当前确实需要的构建/测试辅助脚本；不放业务规则 |

不直接把上游全部测试复制进来后声称通过；先确认 harness、权限、环境依赖和结果语义。
差分测试的排序、时间戳与随机值归一化必须精确限定，不能吞掉类型、错误、NULL 或事务差异。
性能产物保存版本与执行命令；真实数据库文件、凭证、机器 profile 不提交。

## 文件规模与变更原则

新增文件必须能指向当前能力、测试或明确设计文档。先实现纵向路径，再按真实边界拆分。
不提前引入独立微服务、插件 registry、全局 manager、跨模块 `utils`、多套配置框架或通用仓储层。
跨领域行为变更同步改 owner、调用方、契约测试、能力矩阵及 `CHANGELOG.md`。
