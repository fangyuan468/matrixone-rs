<div align="center">
  <img alt="matrixone-rs" src="docs/assets/matrixone-rs.svg" width="400">
</div>

<p align="center">
  <a href="#docker-快速开始">Docker 快速开始</a> ·
  <a href="#与-matrixone-429-对比">与 MO 对比</a> ·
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

本分支标准服务新建库默认启用列布局存储；现有旧库仍保留原行布局。列布局在同一 RocksDB 库中保存热行、权威列块、目录和索引，已承接常规 DDL/DML、显式事务、JOIN、聚合、命名快照和表级 PITR 等已测路径；冷热路径仍在迭代，完整功能、性能和持久化验收见[兼容矩阵](docs/compatibility.md)与 [ADR 0178](docs/adr/0178-rocksdb-column-engine.md#实现与验证状态)。

## Docker 快速开始

需要 Docker Engine 和 Docker Compose 插件，以及该私有仓库的 GitHub 访问权限。在仓库根目录运行 Compose。下列密码值是占位符，运行前用本地试用密码替换。

```sh
git clone https://github.com/fangyuan468/matrixone-rs.git
cd matrixone-rs
export MORS_PASSWORD='<your-local-development-password>'
export MORS_REVISION="$(git rev-parse HEAD)"
docker compose -f deploy/docker-compose.yaml up -d --build --wait
docker compose -f deploy/docker-compose.yaml ps
docker compose -f deploy/docker-compose.yaml exec -T mo \
  mors ping --listen 127.0.0.1:6001 --user root
```

用宿主机上的 MySQL 8 客户端连接。密码由客户端交互读取。

```sh
mysql --ssl-mode=DISABLED -h 127.0.0.1 -P 16001 -u root -p default
```

```sql
SELECT 1;
CREATE TABLE quickstart (id INT PRIMARY KEY, label VARCHAR(32));
INSERT INTO quickstart VALUES (1, 'matrixone-rs');
SELECT * FROM quickstart;
```

默认容器为 `mors-mo`，宿主只发布 `127.0.0.1:16001`。同一 Docker 网络 `mors-moi` 上的客户端使用 `mo:6001`。服务使用独立命名卷 `mors-mo-data`，空卷首次启动时初始化认证和存储。用 `docker compose -f deploy/docker-compose.yaml down` 停止服务，卷会保留。重启需使用卷中已有的用户名和密码。若宿主端口已用，启动前设置 `MO_HOST_PORT`。当前连接无 TLS，试用时保留 loopback 绑定或使用隔离容器网络。 [容器配置及 Colima 转发说明](docs/container-replacement.md)

### 单独构建和使用镜像

从干净的 Git 检出构建。多阶段 Dockerfile 在容器中编译 Go 网关和 Rust/RocksDB 内核，输出可运行的 Linux 镜像。构建参数写入源代码提交标签，运行阶段以 UID/GID 10001 启动。

```sh
export MORS_REVISION="$(git rev-parse HEAD)"
export MATRIXONE_IMAGE="mors:$(git rev-parse --short HEAD)"
docker build -f deploy/Dockerfile \
  --build-arg MORS_REVISION="$MORS_REVISION" \
  -t "$MATRIXONE_IMAGE" .
docker image inspect "$MATRIXONE_IMAGE" \
  --format '{{ index .Config.Labels "org.opencontainers.image.revision" }}'
docker run --rm "$MATRIXONE_IMAGE" version
```

启动已构建的本地镜像时，沿用上一节的 `MORS_PASSWORD`、端口、网络和卷。Compose 通过 `MATRIXONE_IMAGE` 选择镜像。

```sh
docker compose -f deploy/docker-compose.yaml up -d --no-build --pull never --wait
```

MOI 开发试用建议连接独立空库，先走真实工作流、知识库和租户路径。Matrixflow 的 Compose override 用于独立开发环境的服务切换。应用前校验完整合并配置，核对隔离卷和 MOI 的连接设置。现有 MO 文件卷与 Rust 的存储格式不同，迁移需走逻辑导入并校验数据。 [Compose override](deploy/matrixflow-mo.override.yaml) · [Matrixflow 接入步骤](docs/container-replacement.md#3-matrixflow-compose-替换)

## 与 MatrixOne 4.2.9 对比

截至 2026-12-07（`main`：`b6469bde`），**TPC-H SF1 的差距已明显缩小。下一步优先定位大规模分组聚合和高并发点查的开销，混合写入最需要补测。** 下表按负载区分近期 MatrixOne-RS 实测与历史对照；当前主线与 MO 4.2.9 的同批交替复测仍待完成。

近期 MatrixOne-RS 测试使用 Linux ARM64 容器（各限 2 vCPU、4 GiB），执行模式为 `auto`，并行执行使用 2 个 worker。Docker 快速开始也沿用 `auto` 默认执行模式。QPS 指每秒查询或语句数，TPS 指每秒事务数。

| 负载 | 近期 MatrixOne-RS 实测 | MO 4.2.9 历史参照与证据边界 |
|---|---|---|
| TPC-H SF1，22 条分析查询 | [S2C `e1edf0f4`](CHANGELOG.md#2026-12-07--s2c-相关子查询去关联hashsemihashantimors_exec_engine-默认-auto-与热路径批处理优化)：合计 **18.010 s**（`c101e25` 为 84.418 s）；22/22 通过预期结果校验，全部由新物理执行树完成。 | 两次历史测试分别为 **8.530 s**（12 月 4 日）和 **3.955 s**（12 月 5 日），均为 Linux ARM64、2 vCPU / 4 GiB。跨轮粗比约为 MO 耗时的 **2.1～4.6 倍**。 |
| 50 并发点查 | [S3A `f9102b47`](CHANGELOG.md#2026-12-07--s3a-oltp-索引更新60s-稳态点查抗衰减与-mors_paired_wal-实证评估)：10 表 × 2 万行、封存后持续 60 秒，**2,925.9 QPS**，p50 **11.79 ms**，零错误。`auto` 下符合条件的单表查询可直接走索引。 | 12 月 4 日同场：MO **10,658 QPS**，旧版 MatrixOne-RS **2,933 QPS**。两次测试的数据量和时长不同；新版相对吞吐与尾延迟待同批测量。 |
| 并发更新、删除插入 | S3A 在带二级索引的表上单项测试，20 并发、10 秒窗口：按非主键索引定位的更新 **411.1 QPS**，按主键定位的更新 **429.5 QPS**。 | 12 月 4 日混合负载中的删除插入：MO **466 TPS**，旧版 MatrixOne-RS **111 TPS**。单项结果验证了索引更新路径；当前主线的点查、更新和删除插入同跑时，吞吐、错误率和 p99 仍待采集。 |

[12 月 4 日同机对照及当时的完整结果](https://github.com/fangyuan468/matrixone-rs/blob/abb3753330209d4311bcbcba7faecb347c6b45a7/README.md#与-matrixone-429-对比)。

### 下一步测什么

1. **分析查询：先拆 Q18，再看 Q1。** Q18 在 S2C 用时 1.973 s，12 月 5 日 MO 历史计时为 137 ms；S2C 记录了 32 路外排、约 47 MB 临时数据和约 630 MiB 查询峰值内存。分别计量分组状态构建、分区写出和读回归并。Q1 在 S2C 用时 1.552 s，MO 历史计时为 424 ms，优先拆扫描解码和聚合计算。两题约占 S2C 总耗时的 20%。
2. **点查：区分单次请求成本与并发等待。** 用同一批主键，比较 1 并发与 50 并发、热行与已封存行，分别测索引定位、列块取值和端到端延迟。
3. **混合写入：量锁等待和同步提交。** 带二级索引的 `sbtest` 表开启双槽预写日志后，成功配对提交为 0 次，该开关继续默认关闭。混合负载中分别记录事务的行定位、锁等待、索引维护和持久化提交耗时。

**正式复测口径。** 固定当前 `main` 和 MO 4.2.9，在相同 Linux ARM64、2 vCPU / 4 GiB 条件下交替顺序跑三轮。分析端按每题比 MO 多花的毫秒数排序；事务端固定 10 表 × 10 万行，记录点查、更新和删除插入的吞吐、错误率及请求级 p95/p99。

**使用建议。** MatrixOne-RS 可用于隔离空库试用。现役 MOI 建议继续使用 MO 4.2.9。正式发布和切换仍需通过当前交付版本的完整门禁、真实 MOI 验收及迁移和回退演练。 [能力范围及替换门禁](docs/compatibility.md)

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
| [开发门禁执行手册](docs/development-gates.md) | 按变更选测试、用固定 MO 原始文件验证、判读报告、分步整改 |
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
make build
./bin/mors version
```

`version` 报告当前构建的内核版本、ABI 和能力位。运行 `make check` 可执行完整开发检查。 [原生接口](docs/native-api.md)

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
make mo-regression MO_SOURCE=/path/to/matrixone SCOPE=set/set_transaction.sql LABEL=set-run-001
python3 scripts/autocommit_probe.py --output target/autocommit-probe-001
python3 scripts/vector_metric_probe.py --output target/vector-probe-001
python3 scripts/vector_ops_probe.py --output target/vector-ops-probe-001
python3 scripts/vector_unary_probe.py --output target/vector-unary-probe-001
python3 scripts/vector_slice_probe.py --output target/vector-slice-probe-001
python3 scripts/vector_literal_probe.py --output target/vector-literal-probe-001
```

每个 LABEL 唯一，证据保留在 `target/mo-regression/`；runner 使用独立临时服务和原始用例副本。验证多份用例请按[执行手册](docs/development-gates.md)固定同一二进制逐文件回放。`make mo-regression-suite` 按领域运行，分别记录 SQL 差异、上游忽略、阻塞和未执行；套件通过要求清单非空、报告完整并完成实际比对。编排验收证据与兼容性限制见手册第 5 节。
JDBC 探针可额外传入 `--reference-image matrixorigin/matrixone:4.2.8 --mo-source /path/to/matrixone`；它只使用本机现有镜像创建独立临时容器、随机端口和合成数据，完成后移除。

## 开发约束

- 实现前读取 [AGENTS.md](AGENTS.md) 与对应模块设计。
- 每次行为变化同步更新 `CHANGELOG.md`；能力声明必须附验证证据。
- 对外能力以 MO 为目标；内部实现不导入 MO Go 内核。
- 不兼容行为单独登记，不能以“内部重设计”为理由静默改变外部契约。
- Apache-2.0；来源与后续复用要求见 [NOTICE](NOTICE)。仓库当前保持私有。

## 许可证

[Apache License 2.0](LICENSE) · [第三方声明](NOTICE)
