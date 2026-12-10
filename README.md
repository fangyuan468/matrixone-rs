<h1 align="center">
  <img alt="matrixone-rs" src="docs/assets/matrixone-rs.svg" width="288">
</h1>

<p align="center"><strong>Go 网关 · Rust 内核 · 面向 MatrixOne 兼容</strong></p>

<p align="center">
  <a href="#docker-快速开始">快速开始</a> ·
  <a href="#与-matrixone-对比">MO 对比</a> ·
  <a href="docs/compatibility.md">兼容矩阵</a> ·
  <a href="#开发与文档">开发文档</a>
</p>

**本地 Alpha。** `mors` 是单机服务，可通过 MySQL 客户端连接。适合在隔离空库中试用；完整的 MatrixOne（MO）兼容、业务验收和迁移回退仍待完成。

## Docker 快速开始

需要 Docker Compose 和本仓库的访问权限。将示例密码替换为本地试用密码，在仓库根目录运行：

```sh
git clone https://github.com/fangyuan468/matrixone-rs.git
cd matrixone-rs
export MORS_PASSWORD='<your-local-development-password>'
export MORS_REVISION="$(git rev-parse HEAD)"
docker compose -f deploy/docker-compose.yaml up -d --build --wait
```

用 MySQL 8 客户端连接，按提示输入密码：

```sh
mysql --ssl-mode=DISABLED -h 127.0.0.1 -P 16001 -u root -p default
```

```sql
CREATE TABLE IF NOT EXISTS quickstart (id INT PRIMARY KEY, label VARCHAR(32));
INSERT INTO quickstart VALUES (1, 'matrixone-rs');
SELECT * FROM quickstart;
```

预期返回 `1 | matrixone-rs`。示例的 `INSERT` 在同一张表上只需执行一次。宿主连接默认只监听 `127.0.0.1:16001`，当前连接无 TLS。

<details>
<summary>停止服务、端口和数据卷</summary>

- `docker compose -f deploy/docker-compose.yaml down` 停止服务并保留 `mors-mo-data` 卷；重启使用卷中已有的账户和密码。
- 宿主端口冲突时，启动前设置 `MO_HOST_PORT` 并使用对应端口连接。同一 Docker 网络 `mors-moi` 上的客户端使用 `mo:6001`。
- [单独构建镜像、Colima 端口转发及 Matrixflow 接入](docs/container-replacement.md)。

</details>

## 当前能力

- **SQL 与事务**：已有建表、读写、JOIN、聚合和显式事务；复杂 SQL、并发事务语义、客户端命令和角色权限仍有差异。
- **向量与全文**：已有精确向量检索、事务性 IVFFlat 向量索引，以及有限的持久全文索引。
- **存储与恢复**：RocksDB 是唯一内置持久化后端；新库默认采用列布局，已有 RocksDB 库沿用原布局。命名快照、表级时间点恢复及本地发布订阅已有验证记录。跨引擎迁移需要逻辑导出、导入与校验；两者使用独立存储格式。

完整范围、已知缺口和替换条件见[兼容矩阵](docs/compatibility.md)。

## 与 MatrixOne 对比

**结论：本地 Alpha 适合在隔离空库试用，距离全面替换 MO 仍有差距。** 12 月 7–8 日的同机基线里，matrixone-rs 跑完 TPC-H 用时为 MO 的 **2.62 倍**，单独点查吞吐约为 MO 的 **18%**。差距最大的是混合负载中的更新，吞吐约为 MO 的 **1.5%**。这组结果指向优先改善混合写入；当前版本的差距需在同条件下复测。

### SQL 兼容性：回放 MO 官方用例

使用 MatrixOne 固定源码提交 [`f964de9b`](https://github.com/matrixorigin/matrixone/tree/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases) 的原始 SQL 和预期结果，使用固定测试器 `309a0ca6` 比对输出和结果元数据。以下是 2026-12-10 冻结候选的独立回放样例：

| MO 用例（.sql） | 匹配 | 差异 | 忽略 |
| --- | ---: | ---: | ---: |
| [insert_duplicate][insert-case] | 427 | 143 | 0 |
| [on_duplicate_key][duplicate-case] | 130 | 9 | 8 |

两份文件均执行完毕，异常为 0；忽略项来自上游已知问题标记。[单文件报告与二进制摘要][sql-evidence]

另一个冻结候选的[集成回放][suite-evidence]纳入 72 个领域、1,009 份原始用例文件。实际比较 60,157 条断言，其中 **42,917 匹配、17,240 差异**；另有 1,078 条忽略、29,457 条异常和 71 份文件未执行。`dml` 与 `optimizer` 触及领域时间预算。单文件与集成回放分别记账，结论限于各自样本和运行条件。

[回放方法与结果口径](docs/mo-regression.md)

[insert-case]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/dml/insert/insert_duplicate.sql
[duplicate-case]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/dml/insert/on_duplicate_key.sql
[sql-evidence]: compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#延迟断连的写锁释放
[suite-evidence]: compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界纯主键比较合取

<a name="与-matrixone-429-对比"></a>

### 性能：同机对比 MatrixOne 4.2.9

**历史性能基线 · 2026-12-07 至 12-08。** 使用 MO 官方 `mo-tpch` 和 `mo-load`，对比 matrixone-rs `b6469bde` 与 `matrixorigin/matrixone:4.2.9`。两侧在 Apple M5 上同一 Colima 虚拟机内逐个运行（Linux ARM64，各 2 vCPU / 4 GiB，独立空卷），交替顺序跑三轮。

| 负载（三轮中位数） | matrixone-rs | MO 4.2.9 | 对 MO |
| --- | ---: | ---: | ---: |
| TPC-H SF1（22 条） | 27.398 s | 10.456 s | 2.62× |
| 单独点查 | 952 TPS | 5,229 TPS | 18% |
| 混合点查 | 497 TPS | 1,275 TPS | 39% |
| 混合删除插入 | 52 TPS | 230 TPS | 23% |
| 混合更新 | 4 TPS | 273 TPS | 1.5% |

最后一列为 matrixone-rs 相对 MO 的耗时或吞吐。TPC-H 比较 22 条查询总耗时，两侧三轮均通过结果校验。`mo-load` 用 10 表 × 100,000 行，单独点查 50 并发，混合负载三组各 20 并发，每种约 10 分钟。TPS 为每秒事务数；混合更新按主键定位、更新非键列，matrixone-rs 第二轮有 15 次读超时。

该版 matrixone-rs 会话显示可重复读，内核按读已提交执行；双方的执行隔离等价性尚未验证。当前版本性能仍需复测。见[完整性能报告：版本、镜像摘要、逐轮数据与限制](compatibility/results/2026-12-08-mo-performance-baseline-linux-arm64.md)。

#### 对照覆盖范围

- **事务（TP）｜已测。** 官方 `mo-load` 的 Sysbench 用例覆盖单独点查和混合读写。[独立 60 秒探针](compatibility/results/2026-12-08-mo-performance-baseline-linux-arm64.md#oltp独立请求延迟探针)补充成功请求的 P95/P99 延迟；TPC-C 和冲突重试率暂无同条件对照。
- **分析（AP）｜已测。** 官方 `mo-tpch` 覆盖单机 TPC-H SF1，报告保留逐条和总耗时；星型基准（SSB）和多计算节点并行暂无对照。
- **事务与分析混跑（HTAP）｜待测。** `mo-load` 混合负载只包含点查、删除插入和更新。同库并跑事务与分析查询（如 CH-benCHmark），以及两类负载对彼此的影响，尚无同条件结果。
- **业务回放和检索｜部分验证。** 有[隔离空库的应用启动与租户链路验收](docs/mo-regression.md#2026-11-21-fresh-moi-启动租户链路与第-82100-块汇集回放)和[向量、全文的功能验证](docs/plan/dev-replacement-roadmap.md#32-普通全文和向量索引)；完整业务回放和高过滤比下的向量、全文混合检索召回率及 P99 延迟，暂无同条件对照。

## 开发与文档

MySQL 客户端 → Go 网关（协议与会话）→ C 应用二进制接口 → Rust 内核（SQL、事务与存储）。

本地构建需要 Go 1.25.7、Rust 1.97.1、Python 3.11+、C/C++ 工具链、libclang 和 Make，并启用 cgo。

```sh
make build
./bin/mors version
make check
```

- [架构](docs/architecture.md) · [代码组织](docs/code-layout.md) · [原生接口](docs/native-api.md) · [RocksDB 列布局](docs/adr/0178-rocksdb-column-engine.md#实现与验证状态)
- [开发规则](AGENTS.md) · [验证门禁](docs/development-gates.md) · [MO 能力对齐计划](docs/plan/mo-capability-alignment.md) · [变更日志](CHANGELOG.md)

## 许可证

[Apache License 2.0](LICENSE) · [第三方声明](NOTICE)
