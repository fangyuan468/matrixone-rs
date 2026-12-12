# 独立建库与跨表写的并发验收

## 比较条件

固定 MatrixOne f964de9b 的 pkg/sql/compile/ddl.go 在 createDatabase 中调用 lockMoDatabase，键由租户 ID 和数据库名称组成。行修改的 lockop 接收表 ID 和键。独立连接均使用 READ COMMITTED。参考库在外层事务结束前即可完成其他表的写入或独立建库。原候选在模型及审计十项中有七项等待，在归属表三项中有两项等待。[修前复现](model-creation-lock.md)

修复沿用现有行和唯一索引范围、获取逻辑锁后的快照重绑及原生单写提交。需要目录排他的其他 DDL 保持保守等待。修复只涉及内核的锁绑定与准入，不更换磁盘格式。固定服务的同键竞争在外层提交后报告重复，外层回滚则另一连接成功。固定服务也允许同表异键并发，以及显式事务建库时在另一连接创建不同名称。后两类行为是当前保守范围的局限，须逐项核对。[竞争条件与错误码](lock-scope-conflicts.log) · [双连接驱动](lock-scope-conflict.go.txt)

## Linux 内核回归

新增双连接用例验证外层写模型并更新时，另一连接能建库和插入复合主键，冲突写在超时时间内不能越过保护，外层提交后相同复合键触发 1062。回滚和重开后独立提交的库和归属行存在。原有字符串主键并发回归也通过。[两项用例及退出结果](lock-scope-kernel.log)

修后 Linux/arm64 调试构件经 Go MySQL 驱动完成 13 组无关操作。模型原表及简化对照从 3/10 提升到 10/10，工作流归属表从 1/3 提升到 3/3，均与固定 MO 在外层释放前完成的结果一致。另跑 9 项竞争条件：同键或同库名提交后的错误码和回滚后的成功均签明；两组同表异键以及显式事务异名建库仍会等待，固定 MO 均可并行。[修后逐项](lock-scope-debug-driver.log)

## 固定原件

锁改动前普通 arm64 构件 b109aae1 已回放固定 72 域、1,009 份原件。122 份全通过，498 份有差异，290 份异常，91 份未执行，另有 7 份上游忽略及 1 份空原件。dml 和 pessimistic_transaction 没有完整摘要。本批不能用旧构件的原件结果代替修后验证。[逐域](official-full-b109aae1-domains.tsv) · [逐文件](official-full-b109aae1-files.tsv)

## 性能验收

按[开发替换达标线](../../../docs/plan/dev-replacement-roadmap.md)对每个指定负载比较。修前相同 MOI、相同资源的 local-dev 参考为 4.2.8，20 次预热后请求中，auth_me 的 P50 为 MO 9.421 毫秒、Rust 48.479 毫秒，批量 L2 为 20.062 和 38.094 毫秒，词法查询为 2.572 和 1.631 毫秒。模型和工作流失败计入业务结果。这些数据的样本量、参考版本与资源条件仅支持该轮观测，固定源码版正式对照和并发负载需要独立计量。[修前分位数](paired-catalog-release-latencies.tsv)


## 下一项已复现的目录行为

MOI 的 nativeDatabaseID 通过 mo_catalog.mo_database 查询新库 ID，注册时附加 FOR UPDATE。让连接 A 保持模型写事务，在连接 B 独立建库、发起事务并读取 ID。固定 MO 的普通读和加锁读均在 A 释放前完成。修后的调试构件能独立建库和普通读，锁读等到释放 A 才返回有效 ID。内核对虚拟系统表缺少局部锁候选，属于同类全局逻辑锁回退。此为产品原始 SQL 的驱动复现，实际新业务首差需由普通构件的 MOI 请求记录确认。[两端结果](lock-scope-catalog-read.log) · [驱动](lock-scope-catalog-read.go.txt)
