# matrixone-rs

目标：对外替代 MatrixOne（MO），内部采用 **Go 应用层 + Rust 数据库内核**。
借鉴 MO 及成熟数据库的设计，允许重新设计内部组件、数据结构和存储格式。

**当前处于架构阶段。尚不能连接数据库、执行 SQL 或替代 MO。**
已实现的代码仅验证 Go → C ABI → Rust 的构建与版本协商；能力标识为零。
完整能力对齐是最终验收目标，不能用首个可运行原型代替该目标。

## 设计入口

| 文档 | 内容 |
|---|---|
| [架构](docs/architecture.md) | 职责、依赖、数据流、事务、存储、资源与隔离 |
| [目录及代码文件规划](docs/code-layout.md) | 当前文件、后续模块、文件职责与禁止依赖 |
| [原生接口](docs/native-api.md) | 现有 ABI 与计划中的请求、授权、结果流、生命周期 |
| [MO 替代能力矩阵](docs/compatibility.md) | 能力范围、证据、状态、替代验收 |
| [实施阶段与质量门禁](docs/roadmap.md) | 阶段产物、测试、迁移与切换条件 |
| [架构决策](docs/adr/0001-go-application-rust-kernel.md) | 已确定方向、候选实现及待验证选择 |
| [变更记录](CHANGELOG.md) | 每次实际交付、验证、限制与兼容变化 |
| [参考基线](upstream/matrixone.toml) | 固定的 MO 参考提交及升级规则 |

## 分层

```text
客户端 / SDK / ORM
        │
Go：协议、会话、认证、权限策略、管理入口
        │  查询 / 事务 / 管理请求；批量结果 / 状态 / 指标
版本化 C ABI（进程内）
        │
Rust：SQL → 绑定/优化 → 执行 → 事务/MVCC → 存储/恢复
        └─ 向量、全文、索引、导入导出及后续分布式内核
```

## 本地构建

需要 Go 1.25.7、Rust 1.97.1、C 链接工具链与 Make；启用 cgo。
当前代码没有第三方 Go/Rust 运行时依赖，也没有启动数据库后台服务。

```sh
make check
./bin/mors version
```

当前输出：

```json
{"kernel_version":"0.0.1","abi_major":1,"abi_minor":0,"feature_bits":0,"stage":"architecture"}
```

`version` 是当前唯一命令；查询服务将在后续阶段实现。
本地当前已验证 macOS arm64；已配置 Linux/macOS CI，但首次远端运行在启动阶段失败，未执行平台测试，见 [CHANGELOG](CHANGELOG.md)。

## 开发约束

- 实现前读取 [AGENTS.md](AGENTS.md) 与对应模块设计。
- 每次行为变化同步更新 `CHANGELOG.md`；能力声明必须附验证证据。
- 对外能力以 MO 为目标；内部实现不导入 MO Go 内核。
- 不兼容行为单独登记，不能以“内部重设计”为理由静默改变外部契约。
- Apache-2.0；来源与后续复用要求见 [NOTICE](NOTICE)。仓库当前保持私有。
