<div align="center">
  <img alt="matrixone-rs" src="docs/assets/matrixone-rs.svg" width="400">
</div>

<p align="center">
  <a href="#本地构建">本地构建</a> ·
  <a href="docs/compatibility.md">兼容矩阵</a> ·
  <a href="docs/architecture.md">架构设计</a> ·
  <a href="CHANGELOG.md">变更日志</a>
</p>

# matrixone-rs

目标：对外替代 MatrixOne（MO），内部采用 **Go 应用层 + Rust 数据库内核**。
借鉴 MO 及成熟数据库的设计，允许重新设计内部组件、数据结构和存储格式。

**当前已实现可连接的本地 alpha：MySQL 协议 → Go 会话 → Rust SQL、事务、存储和查询执行。RocksDB 是唯一内置存储后端。**
已有精确向量、事务性 IVFFlat、有限的持久全文倒排、命名快照和本地发布订阅。RocksDB 候选还接入了空表分段文本导入、表级时间点恢复和同库直接父子分支合并。能力范围、验证证据和替换门禁见[兼容矩阵](docs/compatibility.md)。完整功能、性能和迁移验收仍待完成。

本分支标准服务新建库启用受限列布局候选；现有旧库仍使用原行布局。候选仅覆盖单整型主键表的自动提交 INSERT VALUES、扫描和点查等有限路径，其他 SQL 和完整持久化尚未验收。目标布局在同一 RocksDB 库中保存热行、权威列块、目录和索引，进展见 [ADR 0178](docs/adr/0178-rocksdb-column-engine.md#实现与验证状态)。

## 设计入口

| 文档 | 内容 |
|---|---|
| [MO 复用与服务拓扑评估](docs/mo-reuse-and-topology-assessment.md) | 哪些资产能复用、切换边界、CN/TN/LogService 与行业方案 |
| [架构](docs/architecture.md) | 职责、依赖、数据流、事务、存储、资源与隔离 |
| [目录及代码文件组织](docs/code-layout.md) | 实际文件、职责、组合与禁止依赖 |
| [每个代码文件行数](docs/code-size-report.md) | `make inventory` 自动生成 |
| [本地实现决策](docs/adr/0003-local-sql-vertical-slice.md) | 早期存储决策、SQL 子集、事务、向量与 ABI |
| [RocksDB 列式存储引擎](docs/adr/0178-rocksdb-column-engine.md) | MO TAE 设计映射、物理格式、MVCC、集成状态和验收 |
| [自增存储决策](docs/adr/0004-local-auto-increment.md) | 独立序号提交、读取版本与会话生成键 |
| [VARCHAR 决策](docs/adr/0005-varchar-and-reader-gates.md) | Unicode 长度、类型元数据及单调读取门禁 |
| [目录元数据与主键错误](docs/adr/0006-catalog-metadata-and-duplicate-keys.md) | 隔离 MO 4.2.8 差分及协议行为 |
| [会话自动提交与隐式事务](docs/adr/0007-session-autocommit.md) | 双连接、JDBC 与事务 DDL 的实现和边界 |
| [向量指标与归一化](docs/adr/0008-vector-metrics.md) | 精度、结果类型与 MO 批处理差异 |
| [向量运算](docs/adr/0009-vector-operators.md)与[向量函数](docs/adr/0010-vector-unary.md) | 算术、比较、abs/sqrt 与结果字段 |
| [向量文本与错误](docs/adr/0012-vector-literal-errors.md) | 已验证的输入形式、错误契约和保留差异 |
| [原生接口](docs/native-api.md) | 现有 ABI 与计划中的请求、授权、结果流、生命周期 |
| [MO 替代能力矩阵](docs/compatibility.md) | 能力范围、证据、状态、替代验收 |
| [容器替换入口](docs/container-replacement.md) | Linux 镜像、独立非 6001 Compose、健康检查与 Matrixflow override |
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

需要 Go 1.25.7、Rust 1.97.1、Python 3.11+、C/C++ 链接工具链、libclang 与 Make；启用 cgo。
使用 `make build` 构建嵌入式 RocksDB 版本。已有 RocksDB 数据目录沿用原布局，旧 redb 目录会被拒绝且不会自动迁移。布局和迁移边界见 [ADR 0173](docs/adr/0173-rocksdb-sql.md)。
SQLite 和 USearch 仅可选组件实验，需要 C/C++ 编译工具链。

```sh
make check
./bin/mors version
```

`version` 报告当前构建的内核版本、ABI 和能力位。能力位的范围见[原生接口](docs/native-api.md)。

启动独立本地服务（不要使用 MO 数据目录或占用现有 6001 端口）：

```sh
export MORS_PASSWORD='<your-local-password>'
./bin/mors serve --data /tmp/mors-local-alpha --listen 127.0.0.1:16001 --user local
# 另一终端，密码交互输入：
mysql --ssl-mode=DISABLED -h 127.0.0.1 -P 16001 -u local -p default
```

首次服务启动会将用户名和密码摘要写入数据目录；之后环境变量不覆盖持久密码，应使用 `ALTER USER` 改密。重启时 `--user` 必须与原用户名一致，`MORS_PASSWORD` 仍须非空。启动会将目录格式升级至至少 v17，首次表数据授权授撤升级至 v18；旧二进制无法读取新格式，升级前应保留一致备份。旧目录若已有与启动用户名同名的系统用户或角色，启动会拒绝升级，须先解决身份冲突。

实验性双槽 WAL 发布默认关闭。服务进程设置 `MORS_PAIRED_WAL=1` 可显式启用；未设置或 `0` 关闭，其他值拒绝启动。仅既有受限 RC 自动提交热行点 UPDATE 有机会配对，其余路径仍同步提交；可另设 `MORS_BATCH_TELEMETRY=1` 输出无行数据的准入候选、普通同步提交及成功双槽 flush 事件。候选数不等于成功配对数，普通同步提交事件还包含内部写入。该开关不改变默认持久性或声明性能收益。

```sql
CREATE TABLE items(id BIGINT PRIMARY KEY, tenant INT, embedding VECF32(2));
INSERT INTO items VALUES(1,1,'[0,0]'),(2,1,'[3,4]');
SELECT id,l2_distance(embedding,'[0,0]') AS distance
FROM items WHERE tenant=1 ORDER BY distance LIMIT 2;
```

服务默认只监听 loopback；显式 `--allow-non-loopback` 仅开放地址限制，所有模式仍要求认证。Linux 镜像、独立非 6001 Compose、真实认证健康检查和 Matrixflow override 见[容器替换入口](docs/container-replacement.md)。当前支持启动身份改密、有限账号创建/删除、系统及非系统普通用户默认角色、部分角色继承、对象所有权和授权。启动用户名不能包含 `:` 或 `#`；启动管理员显式 `public` 角色登录尚未实现。完整角色/RBAC、TLS、账号生命周期、类型、系统表、完整 ANN 和复杂查询仍有缺口。删除不主动断开空闲连接，后续 SQL 才检查身份；具体边界见[兼容矩阵](docs/compatibility.md)。
支持 VECF32/VECF64(1..4096)、向量 CAST、四则运算/比较、向量 abs/sqrt、subvector 切片、L2/L2²、维度、范数、负内积、余弦、求和和归一化的精确扫描子集；abs/sqrt 的标量重载、其他类型组合、余弦批处理与部分错误行为仍有差异。[事务性 IVFFlat](docs/adr/0153-transactional-ivfflat.md)已支持已验证的建索引、查询与维护路径。
向量文本支持已验证的十进制及有限十六进制浮点写法，并区分元素/维度错误；MO 接受的 NaN/Inf 仍不支持，预处理执行的部分错误码也有差异。
支持 INT/BIGINT AUTO_INCREMENT、空值/零值/省略生成、起始值及 LAST_INSERT_ID()；按 MO 返回最后生成值。
支持 VARCHAR(1..65535)，省略长度默认 65535；按 Unicode 标量计数、保留尾空格，超长严格拒绝。隐式数字转换、完整排序规则和字符串函数仍未对齐。
DECIMAL/NUMERIC 已支持精确列值、有限比较和聚合；算术、CAST、完整隐式转换与约束仍未对齐，详见[决策记录](docs/adr/0082-decimal-columns.md)。
已支持现有表类型的 DESC、无过滤 SHOW [FULL] COLUMNS 和 SHOW CREATE TABLE；指定样例的结果字段已和隔离的 MO 4.2.8 对照，标识符原始大小写及其他元数据仍有差异，SHOW CREATE 不用于备份自增水位。
保持默认会话状态选项的 Connector/J 8.0.15 已验证连接、查询及 `setAutoCommit`/提交/回滚，探针另外设置 UTC 和 `useServerPrepStmts=true`；原始用例回放使用 `useLocalSessionState=true`。关闭自动提交后查询也会占用唯一写者，其他写事务返回 1205，完整并发与事务隔离尚未对齐。
自有存储格式仍处于 alpha。Go 网关与 Rust 内核须使用匹配的 ABI。兼容版本和历史升级条件见[兼容矩阵](docs/compatibility.md)。升级前需保留一致备份。
自增目录包含 mors.rocks 与独立 sequences.rocks，必须一起保留；没有在线备份/复制工具，不支持单独恢复旧序号快照。不能复用 MO 文件，无 MO 数据迁移或通用升级工具。
仅含 VARCHAR 而从未启用自增的目录不创建 sequences.rocks。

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

## 许可证

[Apache License 2.0](LICENSE) · [第三方声明](NOTICE)
