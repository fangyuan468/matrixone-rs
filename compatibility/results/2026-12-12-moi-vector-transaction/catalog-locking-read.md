# 新库 ID 的并发锁读

MOI 的 `nativeDatabaseID` 在当前 SQL 连接上执行以下查询。`NativeDatabaseID(ctx, name, true)` 用于登记及清理数据库时核实原生 ID。应用另有一条附带创建标记的普通读。此处比较登记时的加锁读。

```sql
SELECT dat_id
FROM mo_catalog.mo_database
WHERE account_id = current_account_id() AND datname = ?
FOR UPDATE
```

## 固定版本的行为

使用固定 MO f964de9b、Go MySQL 驱动、两个独立连接和 READ COMMITTED。模型事务持有未提交行时，另一连接独立建库，普通读和加锁读均能取得有效 ID。固定版本的建库和删库在 `pkg/sql/compile/ddl.go` 中调用 `lockMoDatabase`，按账号与库名编码键。第二个连接是否在持锁连接结束前返回、是否得到正确的 ID，均由应用驱动检查。

| 持锁或待提交的操作 | 另一连接的操作 | 固定 MO 实测 |
| --- | --- | --- |
| 写模型行 | 查新库 ID 并加锁 | 在模型事务结束前取得 ID |
| 锁读一个已存在的库 | 锁读同库 | 等待提交或回滚，返回相同 ID |
| 锁读一个已存在的库 | 删同库 | 等待后成功 |
| 锁读一个已存在的库 | 锁读另一个库、创建其他库 | 可在持锁期间完成 |
| 锁读不存在的库，返回零行 | 创建同名库 | 可在持锁期间完成 |
| 删库并同名重建，尚未结束事务 | 锁读同库 | 等待，提交后返回新 ID，回滚后返回旧 ID |

[固定版本逐项结果](catalog-id-reference.log) · [MOI 原始查询的驱动](lock-scope-catalog-read.go.txt) · [同库、异库及未命中对照](catalog-id-controls.go.txt) · [删库重建](catalog-id-recreate.go.txt) · [开启重映射的会话](catalog-id-remap.go.txt)

## 内核调用链和范围

`Session` 在 READ COMMITTED 锁读进入 `row_lock_sql::candidate`。前一构件对虚拟系统表直接返回空候选，`acquire_sql_lock` 因而申请全局独占逻辑锁。修前双连接实验可重现无关事务等待。[修前结果](catalog-id-before.log)

本批在绑定到虚拟 mo_database、谓词为当前账号和规范的单一库名时，复用自动提交建库所用的逻辑键。未命中采用意向锁。获得锁后按既有 READ COMMITTED 机制刷新快照、重算锁集合，再执行原查询。其他目录、多表查询、系统库名称和实际被重映射的关系沿用保守路径。

## 业务、官方用例及性能

前一批普通 linux/amd64 构件 ddee3cc2 在 local-dev 完成登录、工作区及知识库的创建和重开读回，但创建语义模型超时、工作流连接失败。五组向量 DAO 对照的返回契约通过。该轮 Rust 与现役 MO 4.2.8 的 auth_me P95 分别为 57.892 和 9.988 毫秒，批量 L2 分别为 42.178 和 22.587 毫秒。两个负载各 20 次。此次业务报错本身无法唯一确定等待的 SQL。[配对业务记录](paired-lock-scope.log) · [实际延迟](paired-lock-scope-latencies.tsv)

固定套件中已搜索直接针对 mo_database 的 FOR UPDATE 语句。现有目录与悲观事务原件对整条 MOI 双连接时序缺少直接断言，本批以真实驱动单独取证。全能力和全套件的历史覆盖仍见[前批说明](lock-scope.md)。

## 修复后的双连接验证

Linux/arm64 调试构件 a605c491 对上述六类行为给出了与固定版本一致的等待顺序和 ID 结果。开启驱动插值时，原始锁读从修前等待释放变为持锁期间 5 ms 返回。通过二进制协议预处理时为 8 ms，两个连接都开启 enable_remap_hint 时为 2 ms。每个数字是单次观察。仅开启重映射选项、没有对应改写规则时，模型写可按表锁定。锁读侧与写入侧均检查有效规则。两个账号可以同时锁读各自的同名库。既有 10 项模型和审计、3 项资源归属并发复验均在外层事务结束前完成，同键冲突仍等待。[驱动逐项记录](catalog-id-after.log) · [跨账号用例](catalog-id-tenant.go.txt) · [只对读取连接开启选项](catalog-id-reader-remap.go.txt)

**保留的差异**　锁读 A 库时，在另一连接删除 B 库，固定 MO 可直接完成，Rust 需要等待。DROP DATABASE 同时处理所属表、索引和权限，仍请求全局锁。后续需在缩小删库范围前验证库内对象依赖与并发写保护。另有同表异键写和显式事务异名建库等待。[异库删除对照](catalog-id-other-drop.go.txt)

上一批现场按 Rust 先跑和 MO 先跑各执行一次。四并发、每端每轮 48 次成功的 auth_me，Rust P95 为 109.501 和 106.623 ms，MO 4.2.8 为 28.966 和 27.797 ms。[现场并发原始记录](lock-scope-http-perf.log) · [持有模型事务时的目录读测量程序](catalog-id-bench.go.txt)

## 业务登记的三个并发条件

MOI 的 service/catalog/database.go 在事务中先经 LockDatabasesByName 按顺序锁定父目录，再查所有同名投影，锁定目标父目录，核实原生 ID，写入投影并按需写资源显示映射。这里分别对照独立语句和连续事务。连续事务采用产品的表定义和同形 SQL，使用合成数据与 Go MySQL 驱动。若某步超过 1.5 秒则释放外层事务以继续诊断，只有释放前的步骤算并发完成。驱动不涵盖整条产品 HTTP 调用。

- 固定 MO 在外层模型写入未结束时完成全部九步。验证登记的 ID 等于建库后首次读取的 ID。
- 仅包含原生目录修复的 a605c491 在第 4 步按 database_name 锁读时等待。独立对照中去掉排序仍等待。适用的整数主键表改为锁定非主键文本等值条件匹配的所有物理行，未命中只申请意向锁，锁后按快照重查。e9ae03ef 在持锁期间完成 5 个独立锁读和连续事务的前 7 步。
- 第 8 步的显示映射使用 INSERT VALUES ON DUPLICATE KEY UPDATE。普通插入可完成，加上重复键更新分支便等待。会话在锁分类之前已将暂存事务切换为独占写入。单改分类的反例仍返回 1205。暂存写还需要用自己的行与索引视图查唯一键。
- 对手在本次语句等待期间首次插入同一唯一键，随后提交，固定 MO 在三轮中均报 1062。e9ae03ef 用加法更新得到 3。若对手回滚，两端得到 2。该差异独立于无关表并发。保留为待验收的冲突处理条件。

[逐阶段对照](catalog-intermediate.log) · [原表五项对照](catalog-dao-scope.go.txt) · [连续登记事务](catalog-chain.go.txt) · [唯一键冲突](catalog-upsert.go.txt)

## 仅含原生目录修复的普通构件

在 local-dev 的两套隔离空库上，正常 linux/amd64 构件 0edfeaf2 与现场 4.2.8 使用相同 MOI，模型写事务持续持有。每端预热 5 次后采样 30 次，所有返回 ID 一致且非零。锁读 P50 / P95 分别为 Rust 0.588 / 0.829 ms，MO 0.425 / 0.498 ms。含 BEGIN 和 COMMIT 的事务为 Rust 0.751 / 0.975 ms，MO 0.549 / 0.646 ms。现场版本与固定源码版分别记录。当前用户和批量 L2 的 P95 仍较慢。语义模型超时，工作流连接失败。已确认现场健康和清场。[产品步骤](paired-catalog-role.log) · [分位数](paired-catalog-role-latencies.tsv)

调试构件 a605c491 定向回放固定 45 文件 4,713 条。修前和本版均成功 3,554 条，失败 888 到 886，忽略均为 166，异常 105 到 107。insert.test 的 6 秒超时在两轮分布不同。独立复跑两端各 276 条，成功记录多重集一致，均为 167 条。该用例仍超时，不能凭总数判全套件通过。[逐文件](official-catalog-lock-files.tsv) · [逐记录变化](official-catalog-lock-deltas.tsv) · [重跑](official-catalog-insert-retry.tsv)

## 完整修复的调试构件

Linux/arm64 c4f79dc7 在持锁期间完成九个步骤并读回相同 ID。两个连接均开启 enable_remap_hint。独立五项业务目录锁读、模型与审计的十个对照、三种资源归属写、同库等待、未命中允许创建、同名重建和跨账号同名锁读均保留预期行为。非主键条件匹配两行、冲突阻塞、释放后可重新锁定，以及 UPSERT 插入和更新两个分支的同事务再更新和回滚读回由内核测试覆盖。[逐项结果](catalog-staged-driver.log)

同键首次并发提交时仍有前述 1062 差异。原有跨库 DROP、同表异键等待和显式事务异名建库的差异未关闭。现有 14 个驱动程序的退出码只证明执行完成，逐行判断是否符合固定版本。

本构件与 f0aae675 各回放 45 份原件，共 4,713 条。成功均为 3,554，失败 888 到 887，忽略均为 166，异常 105 到 106。成功记录差异集中在 insert.test 第 209 和 210 行。两个版本都出现连续自插入达到 6 秒超时。另回放 5 份事务原子性、预处理与重复键更新原件，成功记录和错误语句位置逐项一致，1,048 条中成功 862，失败 165，忽略 20，异常 1。仍有失败且全部结果仅代表这些原件。

[45 份文件](official-catalog-upsert-files.tsv) · [记录变化](official-catalog-upsert-deltas.tsv) · [5 份补充原件](official-duplicate-files.tsv) · [补充记录变化](official-duplicate-deltas.tsv)
