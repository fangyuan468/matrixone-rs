# MOI 创建语义模型与发布工作流的跨连接锁等待

## 产品请求

普通 Linux/amd64 构件 3d10c176 在 local-dev 通过启动、登录、工作区及知识库基础读写。请求创建语义模型时，45 秒未得到响应，后续发布工作流连接失败。另以同源码、增加锁诊断的构件复现，等待记录同时标明了请求语句、持锁事务的语句和锁类型。模型写入持有全局排他锁，直接阻塞独立的建库、审计写入、进程租约锁读，之后的请求又排在建库后面。观察时数据库及应用容器都在运行，未发生 OOM 或容器重启。[普通构件](paired-catalog-release.log) · [锁等待与持有方](model-lock-observations.log)

固定 Matrixflow 15c90801 的调用链为 `composition/service_boundaries.gen.go` 的知识模型创建边界（19964 行附近），外层租户事务内调用 `knowledge.CreateModel`。它经 `createModelDataDomain` 插入 semantic_models 并更新模型，随后经 `createInitialModelSourcesDataDomain` 调用 `catalog.CreateDatabase`。catalog/database.go 第 270 行显式脱离当前事务，在 actor 自己的连接上运行建库，返回后才继续认领和注册。外层请求等待建库返回才可能提交。这构成应用层的循环等待，数据库锁记录只包含内层等待外层这一条边。

## 最小干预

同一 Go MySQL 驱动、两条物理连接、READ COMMITTED、合成空库。模型表直接取自当前产品 tenant/tables.go。连接 A 留着事务，连接 B 执行独立建库或审计写入。等待 1.25 秒仍未完成就释放 A，不取消 B。记录 B 是否能在释放前完成、释放后多久完成，并核对独立操作的持久结果和模型行的提交或回滚。固定 MO f964de9b 十组均能在释放前完成，Rust 普通 arm64 b109aae1 有七组等待。

- 空读事务配合建库、简单显式主键写配合跨表审计，两端均可并行。简化自增表显式给主键也能并行写审计。
- 简单显式主键写配合独立建库，在 Rust 上仍然等待。因此单独改善自增主键写入的并发性不足以解决目录操作。
- 简化自增表省略主键会阻塞独立审计写入；原产品表即使显式给主键也会阻塞。这表明还需覆盖带唯一二级索引和自动更新时间的真实表形状。
- 用产品原表、省略自增主键时，固定 MO 的建库在 A 回滚或提交前都已完成。Rust 两次都等满 1.25 秒，A 回滚后 14 毫秒、A 提交后 40 毫秒才完成。两边都读回独立建库的标记，模型行只在 A 提交时留下。其他等待组也都在释放 A 后完成。

[双端十组输出](model-ddl-wait.log) · [驱动输入](model-ddl-wait.go.txt) · [产品原表](model-table.sql.txt)

## 内核归属

`row_lock_sql::classify` 对生成主键且省略主键列的 INSERT 无法预先绑定物理主键；带索引且不能共享写入的形状同样回退。CREATE DATABASE 没有绑定到具体库名的锁候选。`Session::acquire_sql_lock` 在缺少候选或暂存事务写入不能共享时申请 `Lock::Exclusive`，`row_locks::Lock::conflicts` 将它与所有行、范围及意向锁判为冲突。修复需要同时保障独立写入、同名建库竞争、DROP/同名重建、提交失败及强杀恢复。扩大超时只会延长这次等待。

## 模型超时后的工作流连接被拒

普通发布构件再次通过空库启动、登录、工作区和知识库读写。创建模型等待 45 秒后读超时，紧接着的工作流发布连接被拒。此时两个容器均在运行，重启计数为零，SQL 连接能执行 SELECT 1，应用健康端点已不可达。产品在 runtime.go 第 3218 行记录 Mowl runtime stopped，同时给出 Mowl runtime process session was lost 和 process lease lost。另一次同源码锁观测中，进程租约的锁读等待模型事务。两次复验共同解释了这一顺序。

固定产品的 mowl/runtime.go 第 2901 行在进程租约丢失时结束运行时，composition/application.go 第 4561 行接收该错误，第 4584 行停止接收新连接并关闭 HTTP 服务。这次连接被拒发生在新的工作流请求进入处理器之前。[同一轮的逐请求、租约和探活结果](model-cause.log) · [模型事务下的租约锁等待](model-lock-observations.log)

## 跳过模型，先发布工作流

普通发布构件在另一个空库通过登录、工作区和知识库读写，直接调用发布工作流，45 秒读超时。同样观察到进程租约丢失、应用健康端点不可达、数据库仍可连接。现场参考 MO 4.2.8 发布和读回工作流成功，可以运行至 completed。[独立工作流普通构件](workflow-alone.log) · [同版 MOI 参考端](paired-catalog-release.log)

锁诊断定位到租户事务的 INSERT INTO iam_resource_ownership。系统事务已对工作区和工作流执行加锁读，持有范围锁。management.go 第 820 行离开该事务调用 registerWorkflowCandidateOwnership，deployment_creation.go 第 632 至 644 行启动租户事务并登记归属。内层插入请求全局排他锁，等待外层事务，外层必须等登记返回才能释放锁。进程租约及审计又排在该排他请求后面。观测到 37 种等待关系，共 58 次。锁记录把两个加锁读归给同一持锁事务，不能单凭该记录把阻塞唯一归给其中一条。[工作流等待与持有方](workflow-alone-locks.log)

产品原表以工作区、资源类型、资源 ID 三列作为联合主键，另有两个二级索引。Rust 内核 row_lock_sql.rs 对多列主键的插入在 single_primary() 处无法生成局部锁候选，acquire_sql_lock 随即申请全局排他锁。用双连接隔离了这条分支：A 只锁另一张表的一行，B 分别写单主键表、无二级索引的三列主键表和原版归属表。固定 MO 的三次写入都在 A 结束前完成。普通 Rust 的单主键对照通过，后两次均要释放 A，随后独立写入的行都能读回。[双端结果](workflow-ownership-wait.log) · [真实驱动](workflow-ownership.go.txt) · [产品原表](workflow-ownership.sql.txt)

模型与工作流可归入同一项事务锁粒度修复，须保留两条独立回归。模型覆盖生成主键写入与独立建库，工作流覆盖复合主键写入与无关表的锁读。通过标准还包括同键并发、回滚、重开、原先通过的业务和两个真实请求均完成。
