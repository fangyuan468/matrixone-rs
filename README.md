<h1 align="center">
  <img src="docs/assets/matrixone-rs.svg" alt="matrixone-rs" width="380">
</h1>

<p align="center"><strong>Go 协议网关 · Rust 数据库内核 · 向量化执行</strong></p>

<p align="center">
  <a href="#docker-快速开始">本地试跑</a> ·
  <a href="#和-matrixone-有什么不同">与 MO 对比</a> ·
  <a href="#一条-sql-看懂向量化">向量化执行</a> ·
  <a href="#与-matrixone-429-对比">历史性能</a> ·
  <a href="#开发路线">开发路线</a>
</p>

**matrixone-rs 是一个以替代 MatrixOne（MO）为目标的独立数据库系统。** 我们以 MO 的客户端协议、SQL 语义和事务行为为兼容标准，用 Rust 重新设计存储引擎、查询执行器和事务机制。

当前单机版将 Go 网关和 Rust 内核集成在一个 `mors` 进程中。你可以用 MySQL 客户端建表、执行事务、做多表分析和向量检索。

```mermaid
flowchart LR
    client["MySQL 客户端"] --> gateway["Go 网关<br/>连接 · 认证 · 会话"]
    gateway -->|进程内调用| kernel["Rust 内核<br/>SQL · 执行 · 事务"]
    kernel --> hot["RocksDB<br/>热数据与索引"]
    kernel --> cold["MOBJ v2<br/>本地不可变列块"]
    style kernel fill:#bd4d34,stroke:#a23e28,color:#fff
```

> [!IMPORTANT]
> **单机 Alpha，适合在独立空库中试用。** 当前服务按读已提交（READ COMMITTED）执行。部分 SQL、权限和错误码仍与 MO 有差异，尚未通过生产替换验收。请勿挂载现有 MO 数据目录。

## 和 MatrixOne 有什么不同

我们用[固定版本的 MO](upstream/matrixone.toml) 做对照。同一条 SQL，除了看结果值，还要核对列名、类型、错误码，以及不同用户和事务能看到哪些数据。

| 对比项 | MatrixOne | matrixone-rs |
|---|---|---|
| 内核 | 主要用 Go 实现 SQL 和存储引擎 | Go 负责连接与会话，Rust 负责 SQL、事务与存储 |
| 查询 | [列式算子](https://github.com/matrixorigin/matrixone/tree/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec)按批处理数据 | [向量化执行器](crates/kernel/src/execute/)已承接扫描、聚合、窗口函数、JOIN、集合、派生来源、视图和受支持的子查询形状。未实现或尚未完成对齐的形状按[兼容矩阵](docs/compatibility.md)单列 |
| 存储 | [TAE](https://github.com/matrixorigin/matrixone/tree/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/tae) 存储引擎，支持对象存储 | RocksDB 接收写入，后台将数据封装为本地不可变的 MOBJ 列块 |
| 部署 | 支持单机部署和存算分离的分布式部署 | 单机、单进程，可用 Docker 启动 |

**两者都用向量化执行。** 应用可以沿用 MySQL 客户端，数据文件不能互换。迁移前请核对[兼容矩阵](docs/compatibility.md)。

## 一条 SQL 看懂向量化

有四笔订单，只统计购买数量至少为 3 的订单，总销售额是多少？

```sql
CREATE TEMPORARY TABLE orders (price INT, qty INT);
INSERT INTO orders VALUES (10, 2), (20, 3), (30, 4), (40, 5);

SELECT SUM(price * qty) AS revenue FROM orders WHERE qty >= 3;
```

把这一批订单看成两列。第一笔的数量只有 2，筛掉它，再按位置将剩下的单价和数量相乘。

```text
price      [ 10,  20,  30,  40 ]
qty        [  2,   3,   4,   5 ]
                   │    │    │    qty >= 3
price × qty       60  120  200
                   └────┼────┘
SUM                    380
```

**向量化**指扫描、过滤、聚合等步骤之间按批传递数据。内核的[常规批次](crates/kernel/src/batch.rs)可容纳 **1,024 行**。乘法仍然要做，按批处理能减少逐行调用的开销。遇到排序等需要看完整输入的操作，执行器仍可能需要暂存数据。

**向量化执行**讲的是数据库怎样计算，**向量检索**讲的是用户要查什么。比如用 `l2_distance` 找出最相近的商品，就是一次向量检索。普通订单表没有向量字段，也能用向量化执行。

## Docker 快速开始

准备好 Docker、Compose 插件和 MySQL 8 客户端。在 Bash 中执行以下命令，按提示为本地试用设置一个非空密码。

```bash
git clone https://github.com/fangyuan468/matrixone-rs.git
cd matrixone-rs
read -rsp 'Local database password: ' MORS_PASSWORD && echo
export MORS_PASSWORD
export MORS_REVISION="$(git rev-parse HEAD)"
docker compose -f deploy/docker-compose.yaml up -d --build --wait
mysql --ssl-mode=DISABLED -h 127.0.0.1 -P 16001 -u root -p default
```

连接后粘贴上面的[订单示例](#一条-sql-看懂向量化)，应得到 `revenue = 380`。当前对这条单表聚合执行 `EXPLAIN` 会返回错误 `1235`。

<details>
<summary><strong>再试一次向量检索</strong> · 找出离原点最近的商品</summary>

```sql
CREATE TEMPORARY TABLE items (id INT PRIMARY KEY, embedding VECF32(2));
INSERT INTO items VALUES (1, '[3,4]'), (2, '[0,1]');

SELECT id, l2_distance(embedding, '[0,0]') AS distance
FROM items ORDER BY distance LIMIT 1;
```

预期结果为 `id = 2`、`distance = 1`。两张示例表都是临时表，断开连接后自动释放。

</details>

退出客户端后，在同一终端运行 `docker compose -f deploy/docker-compose.yaml down` 停止服务。

- **连接**　默认只发布到 `127.0.0.1:16001`。当前连接没有 TLS，请保持本机访问或使用隔离网络。
- **数据**　停止服务会保留 `mors-mo-data` 卷。重启沿用原密码，修改环境变量不会重置已有密码。当前只接受[存储格式 91](docs/adr/0192-single-column-engine.md)，旧开发库需要另建新库。

<details>
<summary><strong>从源码构建</strong> · 工具链与开发检查</summary>

使用 Go 1.25.7、Rust 1.97.1、Python 3.11+、Make、C/C++ 工具链和 libclang，启用 cgo。在仓库根目录运行以下命令。

```bash
make build
./bin/mors version
```

在 macOS 上用 `make check-docker` 运行完整检查。详见[开发门禁](docs/development-gates.md)和[容器配置](docs/container-replacement.md)。

</details>

## 与 MatrixOne 4.2.9 对比

**历史性能基线** · 2026 年 12 月 7–8 日，在同一台 Linux ARM64 虚拟机上交替运行，两侧各限 2 vCPU、4 GiB 内存。下表为三轮中位数，TPS 表示每秒完成的事务数。测试使用早期版本 [`b6469bde`](https://github.com/fangyuan468/matrixone-rs/commit/b6469bde4466d6f1ba81f89ea300d972d3635a58)，此后存储和执行器都已变化，当前主线仍需同条件复测。

| 负载 | MatrixOne 4.2.9 | matrixone-rs |
|---|---:|---:|
| TPC-H SF1，22 条查询总耗时，越低越好 | 10.456 秒 | 27.398 秒 |
| 单独点查，越高越好 | 5,229 TPS | 952 TPS |
| 混合负载中按主键更新，越高越好 | 273 TPS | 4 TPS |

三轮 TPC-H 的 22 条查询均通过结果校验。混合更新差距最大，matrixone-rs 第二轮出现 15 次超时。两侧会话都显示可重复读，但当时的 Rust 服务实际按读已提交执行，事务隔离条件未证实等价。

[三轮原始明细与测试条件](https://github.com/fangyuan468/matrixone-rs/blob/b762c685f4fffaf2f541ae9be98669cf5c29dad8/README.md#与-matrixone-429-对比) · [历史混合写入分析](docs/archive/2026-12-17/plan/mixed-workload-optimization.md)

## 开发路线

**执行器统一已合入**　[统一列存](docs/adr/0192-single-column-engine.md)、[JOIN](docs/adr/0195-unify-vector-executor-p3a.md)、[集合与派生来源](docs/adr/0196-unify-vector-executor-p3b.md)、[基础子查询](docs/adr/0197-unify-vector-executor-p3c1.md)、[关联子查询](docs/adr/0198-unify-vector-executor-p3c2.md)、[统一子查询绑定和物理执行](docs/adr/0199-unify-vector-executor-p3c3.md)以及[统一查询执行入口](docs/adr/0200-single-query-executor.md)。已接入的查询来源共用列批编译器和物理执行路径，尚未实现的查询形状按兼容矩阵单列，不再保留旧执行器迁移任务。

| 阶段 | 要解决的问题 |
|---|---|
| **A · 已完成** | 统一查询执行入口，移除旧执行器与回退开关 |
| **B · 事务** | 降低读写等待，验证真正的可重复读 |
| **C · 当前** | 先建立 JSON 通道基线，再设计和实现跨语言二进制批量传输，并继续做成本优化 |
| **D · 检索** | 完善已有的 IVFFlat，实现目前尚不支持的 HNSW，验证向量与全文混合查询 |
| **E · 单机验收** | 回放固定 MO 用例，检查业务、性能、存储与恢复 |
| **F · 分布式** | 单机达标后评审复制、对象存储和读写扩展 |

[架构设计](docs/architecture.md) · [开发顺序与验收条件](docs/roadmap.md) · [代码导览](docs/code-layout.md) · [开发门禁](docs/development-gates.md) · [变更日志](CHANGELOG.md) · [Apache 2.0](LICENSE) · [第三方声明](NOTICE)
