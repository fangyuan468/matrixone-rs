# matrixone-rs

目标：对外替代 MatrixOne（MO），内部采用 **Go 应用层 + Rust 数据库内核**。
借鉴 MO 及成熟数据库的设计，允许重新设计内部组件、数据结构和存储格式。

**当前已实现可连接的本地 alpha：MySQL 协议 → Go 会话 → Rust SQL/事务/redb → 精确向量查询。仍不能替代 MO。**
测试通过的子集与所有差异见能力矩阵；完整对齐、迁移和资源验收仍是最终目标。

## 设计入口

| 文档 | 内容 |
|---|---|
| [MO 复用与服务拓扑评估](docs/mo-reuse-and-topology-assessment.md) | 哪些资产能复用、切换边界、CN/TN/LogService 与行业方案 |
| [架构](docs/architecture.md) | 职责、依赖、数据流、事务、存储、资源与隔离 |
| [目录及代码文件组织](docs/code-layout.md) | 实际文件、职责、组合与禁止依赖 |
| [每个代码文件行数](docs/code-size-report.md) | `make inventory` 自动生成 |
| [本地实现决策](docs/adr/0003-local-sql-vertical-slice.md) | redb、SQL 子集、事务、向量、ABI 与已知边界 |
| [自增存储决策](docs/adr/0004-local-auto-increment.md) | 独立序号提交、读取版本与会话生成键 |
| [VARCHAR 决策](docs/adr/0005-varchar-and-reader-gates.md) | Unicode 长度、类型元数据及单调读取门禁 |
| [目录元数据与主键错误](docs/adr/0006-catalog-metadata-and-duplicate-keys.md) | 隔离 MO 4.2.8 差分及协议行为 |
| [会话自动提交与隐式事务](docs/adr/0007-session-autocommit.md) | 双连接、JDBC 与事务 DDL 的实现和边界 |
| [向量指标与归一化](docs/adr/0008-vector-metrics.md) | 精度、结果类型与 MO 批处理差异 |
| [向量运算](docs/adr/0009-vector-operators.md)与[向量函数](docs/adr/0010-vector-unary.md) | 算术、比较、abs/sqrt 与结果字段 |
| [向量文本与错误](docs/adr/0012-vector-literal-errors.md) | 已验证的输入形式、错误契约和保留差异 |
| [原生接口](docs/native-api.md) | 现有 ABI 与计划中的请求、授权、结果流、生命周期 |
| [MO 替代能力矩阵](docs/compatibility.md) | 能力范围、证据、状态、替代验收 |
| [MO 原始用例回归](docs/mo-regression.md) | 固定官方测试器、实际通过/失败/未执行、复现与缺口 |
| [实施阶段与质量门禁](docs/roadmap.md) | 阶段产物、测试、迁移与切换条件 |
| [架构决策](docs/adr/0001-go-application-rust-kernel.md) | 已确定方向、候选实现及待验证选择 |
| [本地与集群拓扑决策](docs/adr/0002-local-and-cluster-topology.md) | 本地合并部署、集群存储/日志职责与定案门禁 |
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

需要 Go 1.25.7、Rust 1.97.1、Python 3.11+、C 链接工具链与 Make；启用 cgo。
正式路径依赖 redb、sqlparser、serde 与 Go MySQL 协议库；无需外部数据库进程。
SQLite 和 USearch 仅可选组件实验，需要 C/C++ 编译工具链。

```sh
make check
./bin/mors version
```

当前输出：

```json
{"kernel_version":"0.0.1","abi_major":3,"abi_minor":2,"feature_bits":31,"stage":"local-alpha"}
```

启动独立本地服务（不要使用 MO 数据目录或占用现有 6001 端口）：

```sh
export MORS_PASSWORD='<your-local-password>'
./bin/mors serve --data /tmp/mors-local-alpha --listen 127.0.0.1:16001 --user local
# 另一终端，密码交互输入：
mysql --ssl-mode=DISABLED -h 127.0.0.1 -P 16001 -u local -p default
```

```sql
CREATE TABLE items(id BIGINT PRIMARY KEY, tenant INT, embedding VECF32(2));
INSERT INTO items VALUES(1,1,'[0,0]'),(2,1,'[3,4]');
SELECT id,l2_distance(embedding,'[0,0]') AS distance
FROM items WHERE tenant=1 ORDER BY distance LIMIT 2;
```

这是 loopback-only 服务；支持启动身份、有限 `CREATE ACCOUNT`、初始管理员登录及有限 `DROP ACCOUNT`，初始管理员也可显式指定 `accountadmin`；启动用户名不能包含 `:` 或 `#`。没有普通用户、通用角色/RBAC、TLS、完整账号生命周期、完整类型/系统表、ANN 索引或复杂查询。删除不主动断开空闲连接，后续 SQL 才检查身份；具体边界见 [ADR 0020](docs/adr/0020-account-login-slice.md)、[ADR 0021](docs/adr/0021-account-deletion.md) 和 [ADR 0022](docs/adr/0022-explicit-account-admin-role.md)。
支持 VECF32/VECF64(1..4096)、向量 CAST、四则运算/比较、向量 abs/sqrt、subvector 切片、L2/L2²、维度、范数、负内积、余弦、求和和归一化的精确扫描子集；abs/sqrt 的标量重载、其他类型组合、余弦批处理与部分错误行为仍有差异。
向量文本支持已验证的十进制及有限十六进制浮点写法，并区分元素/维度错误；MO 接受的 NaN/Inf 仍不支持，预处理执行的部分错误码也有差异。
支持 INT/BIGINT AUTO_INCREMENT、空值/零值/省略生成、起始值及 LAST_INSERT_ID()；按 MO 返回最后生成值。
支持 VARCHAR(1..65535)，省略长度默认 65535；按 Unicode 标量计数、保留尾空格，超长严格拒绝。隐式数字转换、完整排序规则和字符串函数仍未对齐。
已支持现有表类型的 DESC、无过滤 SHOW [FULL] COLUMNS 和 SHOW CREATE TABLE；指定样例的结果字段已和隔离的 MO 4.2.8 对照，标识符原始大小写及其他元数据仍有差异，SHOW CREATE 不用于备份自增水位。
保持默认会话状态选项的 Connector/J 8.0.15 已验证连接、查询及 `setAutoCommit`/提交/回滚，探针另外设置 UTC 和 `useServerPrepStmts=true`；原始用例回放使用 `useLocalSessionState=true`。关闭自动提交后查询也会占用唯一写者，其他写事务返回 1205，完整并发与事务隔离尚未对齐。
自有格式为 alpha：读取 v1–v9；首次 VECF64 表至少提升至 v2、自增表至 v3、VARCHAR 表至 v4，写入实际长度与列声明不同的类型化向量时同事务提升至 v5，首次创建 FLOAT 表提升至 v6，首次创建非系统空间提升至 v7，首次创建账号提升至 v8，首次实际删除账号提升至 v9。旧 alpha 拒绝超出自身支持的新格式，版本不降级；v9 数据不能用旧读取器打开。Go 与 Rust 必须使用相同 ABI 主版本 3。
自增目录包含 mors.redb 与独立 sequences.redb，必须一起保留；没有在线备份/复制工具，不支持单独恢复旧序号快照。不能复用 MO 文件，无 MO 数据迁移或通用升级工具。
仅含 VARCHAR 而从未启用自增的目录不创建 sequences.redb。

本地当前已验证 macOS arm64；已配置 Linux/macOS CI，但首次远端运行在启动阶段失败，未执行平台测试，见 [CHANGELOG](CHANGELOG.md)。

可复现实验：

```sh
make experiments MO_SOURCE=/path/to/matrixone
python3 experiments/service_smoke.py  # 可选，需要 mysql CLI，使用临时独立端口
make inventory
```

实测代码、原始结果、召回/延迟、30 次进程强杀及限制见 [实验说明](experiments/README.md)。
实验使用临时目录和合成数据，不连接现有数据库；不传 `MO_SOURCE` 时跳过上游依赖图调查。

直接回放固定 MO 源码的原始 case/result（另需 Java 17、Maven、Git）：

```sh
make mo-tester
make mo-regression MO_SOURCE=/path/to/matrixone SCOPE=vector LABEL=vector-run-001
make mo-regression-suite MO_SOURCE=/path/to/matrixone LABEL=all-run-001
python3 scripts/autocommit_probe.py --output target/autocommit-probe-001
python3 scripts/vector_metric_probe.py --output target/vector-probe-001
python3 scripts/vector_ops_probe.py --output target/vector-ops-probe-001
python3 scripts/vector_unary_probe.py --output target/vector-unary-probe-001
python3 scripts/vector_slice_probe.py --output target/vector-slice-probe-001
python3 scripts/vector_literal_probe.py --output target/vector-literal-probe-001
```

每个 LABEL 唯一，证据保留在 `target/mo-regression/`。全套按领域使用独立引擎/JVM，默认 2 个并行任务；兼容缺口返回非零并保留报告。不会连接现有 MO 或修改上游用例。当前不支持的租户清理仍会阻塞整体通过；语句成功数不等于功能覆盖率，详见回归记录。
JDBC 探针可额外传入 `--reference-image matrixorigin/matrixone:4.2.8 --mo-source /path/to/matrixone`；它只使用本机现有镜像创建独立临时容器、随机端口和合成数据，完成后移除。

## 开发约束

- 实现前读取 [AGENTS.md](AGENTS.md) 与对应模块设计。
- 每次行为变化同步更新 `CHANGELOG.md`；能力声明必须附验证证据。
- 对外能力以 MO 为目标；内部实现不导入 MO Go 内核。
- 不兼容行为单独登记，不能以“内部重设计”为理由静默改变外部契约。
- Apache-2.0；来源与后续复用要求见 [NOTICE](NOTICE)。仓库当前保持私有。
