<h1 align="center">
  <img src="docs/assets/matrixone-rs.svg" alt="matrixone-rs" width="380">
</h1>

<p align="center"><strong>Go 协议网关 · Rust 数据库内核 · 向量化执行</strong></p>

<p align="center">
  <a href="#docker-快速开始">本地试跑</a> ·
  <a href="#已验证的场景">已验证的场景</a> ·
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
> **单机 Alpha，适合在独立空库中试用。** Docker 默认使用读已提交（READ COMMITTED）。部分 SQL、权限和错误码仍与 MO 有差异，尚未通过生产替换验收。请勿挂载现有 MO 数据目录。

## 已验证的场景

以下场景分别在[兼容矩阵](docs/compatibility.md)标注的版本上验证。普通查询、SQL `PREPARE` 和 MySQL 二进制预处理是三种不同的执行入口。

| 想做什么 | 已验证的范围 | 仍需注意 |
|---|---|---|
| [按另一张表的记录更新或删除数据](docs/compatibility.md#e14-write-exists) | 单目标 `UPDATE` 和 `DELETE` 的 `WHERE` 可用 `EXISTS` 或 `NOT EXISTS`。三种入口都测过事务内回读、回滚和撤权 | 重复键等错误的 SQLSTATE 与 MO 仍有差异 |
| [在事务中重复读取同一份数据](docs/adr/0203-service-repeatable-read.md) | 服务可选可重复读（REPEATABLE READ），已验证固定快照、读取自己的写入和提交冲突 | 部分写入无法保持原快照时会被拒绝 |
| [按向量相似度排序](docs/compatibility.md#d13a-cosine) | 余弦距离查询覆盖精确计算和 IVFFlat 索引 | 只搜索部分分桶可能漏掉近邻。尚不支持 HNSW 索引 |
| [运行 MOI 应用](docs/compatibility.md#e14-moi) | 在隔离空库中验证了登录、创建工作区、保存工作流，以及重启后读取内置 JQ 作业结果 | 测试跳过了默认资源初始化，应用内建表仍受阻 |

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

对于例子中的 `qty >= 3`，[过滤算子](crates/kernel/src/execute/expression.rs)可以直接比较整型列和常量，记录满足条件的行位置。后续计算只处理选中的三行。

查询结果也能按批传递。对普通查询和二进制预处理执行，Rust 将支持的结果列编码成[二进制列批](docs/adr/0206-typed-select-result-bridge.md)，Go 网关边读取边写出 MySQL 结果行。没有结果集或遇到不支持的列类型时，内部仍用 JSON。客户端沿用 MySQL 协议。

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

连接后粘贴上面的[订单示例](#一条-sql-看懂向量化)，应得到 `revenue = 380`。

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

开发时按[修改范围](docs/development-gates.md#2-选择本次开发门禁)验证。正式替换 MO 前，明确指定时才用 `make check` 运行完整检查。macOS 用 `make check-docker`，定向 Rust 测试也在独立 Linux 容器内运行。另见[容器配置](docs/container-replacement.md)。

</details>

## 与 MatrixOne 4.2.9 对比

2026 年 12 月 7–8 日的[三轮测试记录](https://github.com/fangyuan468/matrixone-rs/blob/b762c685f4fffaf2f541ae9be98669cf5c29dad8/README.md#与-matrixone-429-对比)使用早期版本 `b6469bde`。两侧三轮都通过了 TPC-H SF1 全部 22 条查询的结果校验。混合写入测试中 mors 出现超时，双方的事务隔离条件也未证实等价。此后存储、执行器和结果传输均有变化，当前版本的性能差距需要同条件复测。

## 开发路线

**当前重点是单机应用兼容与重启恢复。** 查询已统一使用[列批执行入口](docs/adr/0200-single-query-executor.md)。接下来优先处理以下问题。

1. **确保应用建表后能查到对应的目录记录。** 主线验收时，MOI 建表请求失败，未留下表。[未合入的候选版本](docs/compatibility.md#e14-catalog-blocked)在请求失败后留下了物理表，却没有对应的目录记录。
2. **查清重启后应用失去租约的原因。** 租约用于确认服务仍有权继续工作。需要验证重启后能从页面重新打开工作区、知识库、表和作业。
3. **继续回放固定版本的 MO 用例。** 逐项核对查询结果、类型、错误码、权限和事务行为。单机通过[替代验收](docs/development-gates.md#6-从开发通过到替换放行)后，再评审分布式方案。

[架构设计](docs/architecture.md) · [开发顺序与验收条件](docs/roadmap.md) · [代码导览](docs/code-layout.md) · [开发门禁](docs/development-gates.md) · [变更日志](CHANGELOG.md) · [Apache 2.0](LICENSE) · [第三方声明](NOTICE)
