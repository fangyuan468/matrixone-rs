# 同机同负载能力与性能对比

本入口比较独立 MatrixOne（MO）与 mo-rust 容器的数据库层行为。第 103 块只接受本页列出的固定输入、共同功能正确性和合格性能批次；完整 Matrixflow 产品套件与开发替换达标线不在此入口内自动判定。

## 1. 固定输入与构建

- `compatibility/workloads/stage103.json` 覆盖第 82–101 块各一个代表场景，并定义 16 行 `workflow_app` 数据、索引、MOI 代表查询和窗口查询。
- DDL、八份 INSERT、`10_select_count.sql`、`q1.sql`、`q6.sql` 直接读取 `upstream/matrixone.toml` 固定 revision 的 MO 源码，不复制官方 SQL。
- `stage103.parquet` 是三行合成整数输入，以只读方式挂载到双方的 `/fixtures/stage103.parquet`。
- 默认 MO 基线为本地 `matrixorigin/matrixone:4.2.8`。镜像内 `mo-service` 的 commit 与固定 MO 源码的完整对应关系必须单独记录，不能由版本标签推定。
- 双方统一使用 `github.com/go-sql-driver/mysql v1.10.1`、显式启用的 `mysql_native_password`、UTC、`utf8mb4`、READ COMMITTED 和 `+00:00` 会话时区。

先编译 Go runner 并只读校验工作负载：

```sh
go build -o bin/mors-compare ./cmd/mors-compare
bin/mors-compare \
  -workload compatibility/workloads/stage103.json \
  -mo-source /path/to/matrixone \
  -validate-only
```

构建包含当前源码 revision 的 mo-rust 镜像：

```sh
docker build \
  --build-arg MORS_REVISION="$(git rev-parse HEAD)" \
  -f deploy/Dockerfile \
  -t mors:local .
```

官方正确性回放还需要已经编译的固定 tester；准备方式见 `make mo-tester` 和 `scripts/prepare_mo_tester.py`。tester 既有 `RSMetaData.java` 补丁保持原样。

## 2. 一次性隔离运行

下面的标签和输出目录必须未被使用。把 MO 源码路径替换为本机固定检出：

```sh
python3 scripts/mo_compare.py \
  --mo-source /path/to/matrixone \
  --tester-source target/mo-tester \
  --compare-binary bin/mors-compare \
  --mors-image mors:local \
  --label stage103-local \
  --output target/stage103-comparison/stage103-local \
  --warmup 2 \
  --repeat 3 \
  --operations 3 \
  --concurrency 1,4
```

脚本为双方分别创建全新容器和命名卷，发布动态 loopback 非 6001 端口，统一限制为 2 CPU、4 GiB memory 和 8 GiB memory-swap。Parquet 输入只读挂载。脚本不连接现有业务库，并在前后核对受保护容器的 ID、状态、启动时间和镜像。

Colima 的 VM loopback 发布端口若在 macOS 宿主不可达，脚本使用 `colima ssh-config` 启动独立 SSH 转发。转发显式设置 `ControlMaster=no`、`ControlPath=none` 和 `ExitOnForwardFailure=yes`，只转发本次端口；结束时终止本次 SSH 进程。其他 Docker 运行时若端口不可达会明确失败。

脚本先通过同一比较器的 `-readiness-only` 入口确认双方 SQL、认证和会话初始化可用，在空容器上完成官方 TPCH 生命周期，再运行会留下 publication 等自定义状态的能力与性能负载，避免 tester 的结尾清库受到后续场景干扰。脚本只清理由自己成功创建的容器和卷。官方 tester 返回 SQL 失败时保留结果和退出码，不将其改写成通过；runner、输入、资源采样或证据缺失等基础设施错误会使整个命令失败。

## 3. 正确性和性能资格

`report.json` 保存每条 SQL 的原文及 SHA-256、目标、开始时间、纳秒时延、列名和数据库类型、行值、affected rows、last insert id 及结构化错误。行值使用可空字符串，NULL 与空串保持不同。

能力场景和 TPCH 先在双方执行。性能查询随后逐条 preflight，只有双方成功且行值、列名完全一致才进入预热和正式批次。语义差异、单侧错误、相同或不同错误、元数据差异分别记录；跳过原因进入 `performance_skips`，不会计为通过。

正式批次按查询、重复和并发交替双方顺序。每个 worker 和 operation 都有原始测量；批次保存墙钟、吞吐、成功数、错误数、行摘要以及前后资源快照。预热错误、正式错误或行摘要偏离 preflight 都会取消性能资格。`derived-summary.json` 仅在双方全部重复合格、无错误且批次数完整时生成时延、吞吐和 CPU 比率。

## 4. 官方 TPCH 正确性

双方使用同一个 `scripts/mo_regression.py` 外部端点入口和同一个固定 tester 回放完整 `benchmark/tpch` scope，再分别提取以下四份文件：

- `01_DDL/01_create_table.sql`
- `02_LOAD/10_select_count.sql`
- `03_QUERIES/q1.sql`
- `03_QUERIES/q6.sql`

`official-selected.json` 保留 tester/wrapper 退出码、逐文件 total/success/failed/ignored/abnormal、上游跳过和基础设施诊断。只有文件执行完整、全部成功且没有忽略、异常、跳过或基础设施错误时，该文件才严格完整通过。官方 `.result` 用于正确性，不作为性能时延。

## 5. 证据与测量边界

输出目录包含：

| 文件 | 内容 |
|---|---|
| `environment.json` | 主机、Docker、源码 revision、镜像 ID、双方二进制 SHA-256、输入哈希和资源限制 |
| `targets.json` | 非秘密连接配置、客户端参数、持久性描述、数据规模和索引 |
| `report.json` | 全部逐语句结果、比较状态、原始时延、批次、汇总、资源和存储 |
| `derived-summary.json` | 非匹配项、性能资格及合格比率 |
| `official-selected.json` 与 `official/` | 四份官方文件的选择结果和完整 tester 证据 |
| `run-state.json` | 完成状态、创建资源和清理结果 |
| `protected-containers-*.json` | 既有容器前后状态 |
| 日志与 inspect | runner、官方 tester、容器、端口转发及最终容器配置 |

CPU 和 I/O 来自容器 cgroup v2 前后差值；平均容器 CPU 使用资源快照 `ObservedAt` 的实际采样窗口作为分母，包含采样命令开销，不使用更短的 SQL 批次墙钟。`memory.peak` 是容器启动以来的峰值。存储来自在线 `du`，不是原子快照。采样在批次墙钟外进行。数据规模以官方计数查询和 dataset 查询核对，不能把清单中的预期行数当作执行成功证明。

MO quickstart 使用 checksum-free DISK-V2，mo-rust 使用 redb `Durability::Immediate`；二者持久性保证不等价，真实断电和满盘恢复未由此框架验收。小数据、短批次和单容器结果不能外推到生产规模、分布式部署或宿主机全局资源。

能力场景是代表 SQL，不是完整功能矩阵。本运行不覆盖跨账号订阅重连、S3 网络 IO、完整 MOI 产品套件、完整 SQL 输入空间或真实故障恢复。任何性能结论只适用于具备资格的查询和当次冻结环境。
