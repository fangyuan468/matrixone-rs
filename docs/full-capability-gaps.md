# MO 全功能缺口账本

> 这里保留分版本的回放证据和未解决项。历史候选的通过数不能相加，也不能当作 main 当前结果。复验使用[开发门禁](development-gates.md)，工作顺序见[开发路线](roadmap.md)。

第六十七版单跑 index.test 118 匹配、11 差异、无异常，较第六十五版新增 5 条，余下包括 EXPLAIN、MASTER、CLUSTER BY 及 300 万行二级索引预算。case_when、func_coalesce_1、view 单跑分别仍有 3、1、21 条差异。第六十六版 DDL 5148/2102/2/90，比第六十三版少 2 条匹配，2000 万行主键写入后删除主键与向事务表复制均超时。

第六十三版正式 sixtythird-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 237 过、605 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56348 匹配、19606 差异、5797 异常、599 忽略。可比 875 份比第五十八版整份 +1/-0，语句 +8/-0。25 条读超时，DML 49、optimistic 22、optimizer 21、pessimistic_transaction 42 未报告。snapshot 77 份 6 过、46 差异、25 仅异常，17706 条 9586 匹配、2330 差异、5790 异常。第六十五版 insert_ignore 单跑第 76 行已匹配，仍余 3 条分区相关差异。第六十三版有 26 条失败记录同时出现 mo_ctl 和预期、实际列宽 -1、0，收益待正式核实。

第六十四版单跑 index.test 三处全删超时已消失，较第六十一版新增匹配 8 条、无丢失，剩余 16 条差异，首差第 14 行。insert_ignore 第 76 行本次匹配，仍须排除时延波动。第六十三版同负载合成探针 5.9885 秒，等待同步占 345/715 执行样本。

第五十八版正式 fiftyeighth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 236 过、606 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56340 匹配、19614 差异、5797 异常、599 忽略。比第五十三版可比 875 份无整份增减，多匹配 1 条。23 条读超时，DML 49、optimistic 22、optimizer 21、pessimistic_transaction 42 份未报告。snapshot 77 份 6 过、46 差异、25 仅异常，17706 条中 9586 匹配、2330 差异、5790 异常，固定测试器会话认证阻塞仍在。第六十一及六十二版 index.test 单跑 105/21/3/0，全表删除第 96、110、120 行超时。第六十二版 insert_ignore 单跑 39/4/1/14，仍有退化。第六十三版 set_operator 单跑 21 条全过，系统变量两份仍有 88、95 条差异。

第五十三版正式 fiftythird-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 236 过、606 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56339 匹配、19614 差异、5798 异常、599 忽略。第五十八版全量尚在进行，DML 仍阻塞。单跑 replace_workspace 19 条全过，delete_workspace 16/3，首差为故障注入函数，insert_ignore 41/3/0/14，not_null_check 46/13。第五十九版 optimizer/index.test 单跑 98/31，无异常，复合主键首次 10 万行双索引写超 32 MiB，合成探针 1037。窗口自追加与 SLEEP 限时、快照会话认证阻塞仍未解除。

第五十三版正式 fiftythird-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 236 过、606 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56339 匹配、19614 差异、5798 异常、599 忽略。24 条 socket 超时，166 份无比较。DML、optimistic、optimizer、pessimistic_transaction 未报告各 49、22、21、42 份。snapshot 77 件 6 过、46 差异、25 仅异常，17706 条中 9586 匹配、2330 差异、5790 异常。DML 到 select.test 第 307 行，delete_workspace 第 7 行、insert_ignore 第 76 行、replace_workspace 第 11 行读超时。第五十四版窗口仍超时。第五十五版 not_null_check 第 46 行匹配，第 47 行超写集。第五十六版 optimizer/index.test 单跑第 51 行超时。恢复账号的四份集群原件及四份事务相关原件已在第五十三版正式通过。

第四十八版正式 fortyeighth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 228 过、614 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56280 匹配、19673 差异、5798 异常、599 忽略。第五十二版四份单跑通过，snapshot/restore_dropped_account.sql 第 88 行首次失败于 RANGE COLUMNS 分区，tenant/drop_account.sql 第 13 行跨库外键未实现。第五十三版单跑 minus 比第四十九版增加 3 条匹配，union_and_union_all 增加 2 条，第 92 行起布尔与整数的集合共同类型仍缺。set_operator 第 26 行 SET 表达式未实现。第五十三版普通双连接合成 20 万 BIGINT 主键及普通索引插入 5.0306 秒，COUNT 1.1519 秒，点查、重开、更新正确。

第四十八版正式 fortyeighth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 228 过、614 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56280 匹配、19673 差异、5798 异常、599 忽略。166 份无比较，22 条 socket 超时。DML 49、optimistic 22、optimizer 21、pessimistic_transaction 42 份未报告。DML 最后记录为 replace_workspace，not_null_check 第 46 行读超时。optimizer 最后在 index.test 第 97 行，未记录 socket 超时。snapshot 77 件 2 过、50 差异、25 仅异常，17706 条中 9573 匹配、2343 差异、5790 异常。窗口 1135 仍超时。第四十九版 minus 第 250、256、268 行因重复标题重绑定而出现错误结果。临时表 TRUNCATE 仍返回未实现，固定 MO 原件期望找不到该持久表。

第四十四版正式 fortyfourth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份中 226 过、616 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条中 56222 匹配、19731 差异、5798 异常、599 忽略。25 条读超时，166 份无比较。未报告为 dml 49、optimistic 22、optimizer 21、pessimistic_transaction 42。比第三十九版新增 28 条匹配，失去 tenant/pub_sub.sql 第 53、71 行。拒绝事务列存生命周期 DDL 32 条，其中 11 条 TRUNCATE、12 条 DROP、6 条 ALTER、3 条准备语句。第四十八版单跑 restore_dropped_account_with_cluster 剩 2 条差异。

第四十四版正式 DML 至 show/IndexMetadata.test 附近超时，delete_workspace 第 7 行、insert_ignore 第 76 行、not_null_check 第 46 行和 replace_workspace 第 11 行均出现 6000 ms 超时。第四十五版有界预留将 5242880 行自追加的身份同步等待从 691 个样本中的 324 个降为 632 个中的 20 个，但有 275 个样本等待文件同步。自追加实际耗时从 4.3182 秒变为 5.0798 秒，仍需减少串行等待。restore_simple_read 的 3 条 EXCEPT 与 39 条历史 SHOW CREATE TABLE 属于两组独立问题。

第三十九版正式 thirtyninth-full 退出 1。72 域中 5 过、63 失败、4 超时。1009 份中 226 过、616 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条中 56196 匹配、19757 差异、5798 异常、599 忽略。仍缺 DML 49、optimistic 22、optimizer 21、pessimistic_transaction 42 份，25 条读超时。第 1134 行整型自追加 5242880 行退化，第三十九版合成探针报 2013，源扫描 482 个样本中 289 个落在表达式求值。第四十三版私有追加提速后删除仍用 1.4798 秒，排查取余过滤。第四十二版 IGNORE 的 213 个执行样本中 84 个落在身份预留同步。

第三十九版正式 DML 在 select.test 附近超时，delete_workspace.sql 第 7 行、insert_ignore.sql 第 76 行、replace_workspace.sql 第 11 行读超时。optimistic 的 isolation.sql 第 109 行期望两个写入先成功，第一事务提交时报 w-w conflict。服务按 ADR 0181 实际执行悲观 RC，同键锁等待阻塞串行原件，显示 REPEATABLE-READ 不切换执行策略。第四十版单跑 union.sql 剩第 54 行，五行内容一致，原件预期列名 text，首分支显式别名 text1。固定 MO query_builder.go 第 2377 行继承首分支标题，第 4452 行保留别名。该项保留差异，待真实 MO 核实。两份全文各余三条 EXPLAIN。

第三十八版修订单跑 fulltext.sql 207/4/0/0、fulltext_bm25.sql 192/3/0/0。两份各余三条 EXPLAIN，前者另有第 447 行带独立 WITH 的 UNION ALL。第三十五版正式丢失两条匹配的状态须经新全量验证。DML 第三十五、三十六版分别约 41、45 秒在 delete.test 内部。4194304 行事务追加出现 6 秒超时，第三十九版待普通验证。

第三十五版普通 388657390acc73e259072641f05d82d28587c387140f7ccbaa438136f1c60caf 正式 thirtyfifth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份中 226 过、616 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条报告内 56193 匹配、19760 差异、5798 异常、599 忽略。比第二十九版修订 875 份可比，整份无增减，新增 78 条匹配、失去 2 条。ddl/alter.sql 303、304、306 恢复，fulltext.sql 380 与 fulltext_bm25.sql 377 回填退化。 仍有 dml 49、optimistic 22、optimizer 21、pessimistic_transaction 42 份阻塞。第三十六版单跑恢复百万行显式 NULL 序列，更新写集、故障注入和 CLUSTER BY 未解决。第三十七版 group 第 35 行冷块删除与后续语句恢复，not_null_check 第 30 行触及客户端限时。

第三十四版单跑已恢复 ddl/alter.sql 第 301、311 行及写后计数，第 303、313 行同主键唯一回填受预算限制，304、314 缺目录定义。optimizer/group.test 仍有 23 条差异和 1 条异常，含 CLUSTER BY 不支持。第三十三版全文单跑剩 6 和 5 条差异，仍含 3840001 行索引回填。正式全量以第二十九版修订为准，未消除正式退化。

### 第二十九版修订正式回放

第二十九版修订正式全量退出 1。72 域通过 / 失败 / 阻塞 5 / 63 / 4。1009 份文件通过 / 失败 / 仅异常 / 未报告 / 上游忽略 / 无语句 226 / 616 / 25 / 134 / 7 / 1。语句匹配 / 差异 / 异常 / 忽略 56117 / 19830 / 5804 / 599，日志含 32 条套接字超时。与第十九版相比，875 份可比，整份通过无增减，新增 37 条匹配，丢失 3 条。恢复 fulltext.sql 第 450 行。ddl/alter.sql 第 301 行字符串主键拼接写入超时，后续会话找不到表，303、304、306 行退化。未报告来自 dml 49、optimistic 22、optimizer 21、pessimistic_transaction 42。最后记录分别在 not_null_check.sql、isolation_2.sql、index.test 和 ddl_atomicity.sql。snapshot 仍有 5790 条异常。第三十二版修订在单跑恢复 fulltext 的密集回表，倒排回填仍超预算。第二十八版门禁出现三项连接测试失败，未通过。

### 全文索引后续单跑

第二十九版修订两份单跑 177 / 33 / 1 / 0 和 162 / 32 / 1 / 0。第三十版双引号写入命中批量路径，fulltext.sql 从第 379 行超时推进到第 380 行回填超预算；412、414 行及 bm25 对应两行新超时。30001 行独立探针复现逐键读取冷块超时。第三十一版多列原生 JSON 已通过定向，文本列的 JSON 解析、持久倒排回填和 gojieba 仍缺。

### 第十九版正式全量与后续定位

[逐域](../compatibility/results/2026-12-12-official-sql/nineteenth-full-domains.tsv) 5 通过、63 失败、4 阻塞，226 份通过、616 份差异、25 份仅异常、134 份未报告，7 份上游忽略、1 份无语句。56083 匹配、19864 差异、5804 异常、599 忽略。与第十二版可比范围内，恢复 subquery-with-in，失去 fulltext.sql 第 450 行匹配。function 恢复正式报告。snapshot 仍有 5790 条异常。pessimistic_transaction 三份向量原件的有效 SLEEP 合计 135 秒，超出 90 秒域限时，且 15、20、60 秒分别超过 6 秒套接字限时。保留真实等待行为。

第二十一版独立 delete.test 通过，计数原件仍差 10 条。第二十三版修复默认栈的派生 SELECT 溢出。twentythird-dml 仍退出 1，tester 143，49 份未报告，delete.test 用时 44.493 秒。超时位置为 delete_workspace.sql 第 7 行、insert_ignore.sql 第 76 行和 not_null_check.sql 第 25 行。第二十四版单跑恢复 fulltext.sql 第 450 行和 hint.sql 第 541 行，三份全文原件的大写入仍超时。第二十五版单跑 delete_workspace 两轮大事务匹配，余下第 12、13、19 行故障注入函数。第二十六版已核对列编码等价性。仍需正式复核原退化、非空目标 IGNORE、复合唯一索引和物理倒排记录。

第二十七、二十八版独立 insert_ignore 均为 39 匹配、4 差异、1 异常、14 忽略。第 61 行分区 DDL 尚缺，第 76 行千万行写入仍超时，第 77 行计数随之失败。双引号文本在第二十八版 200 万行同形输入上触发 6 秒超时，单引号同内容为 2.4492 秒。第二十九版已定向修正重复全文列和无索引 MATCH 的诊断，仍需核对正式退化、JSON 跨列位置、gojieba 和物理倒排写入。

第十八版 delete 单跑 320 匹配、6 差异、0 异常、22 忽略。提交和提交后计数已恢复，余下双竖线一处及四个连锁计数、EXPLAIN ANALYZE 一处。第十九版 subquery-with-in 单跑 714 匹配、21 忽略。第十九版正式 dml 到 insert_ignore.sql 仍受 90 秒域限时阻塞。第二十批双竖线已定向验证，尚待同一普通候选套件复核。

### 2026-12-12 — 固定版本全量回放续作

[第十二版正式全套](../compatibility/results/2026-12-12-official-sql/twelfth-full-domains.tsv) 125 份通过，365 份未报告。dml 缺报告，另四域超时。44986 匹配、16288 差异、5804 异常、374 忽略。比第三版增加 6 份通过，原通过文件无损失，subquery-with-in.sql 的超时由第 1122 行移到 1123 行，仍有一条匹配损失。

第十三版时间序列第 75 行超时已消除。第十四版三份聚合原件均无异常，但结果有差异。第十五版修复 delete.test 第 346 行，宽文本第 44 行超时且计数失配。第十六版两组事务 DELETE 及 COUNT 均恢复，delete.test 仍有 8 条差异。第 198 行归并超过 256 MiB，第 199 行计数受影响。第十七版宽文本单跑 56 条匹配。DML 单域越过 DELETE 到 INSERT，仍达 90 秒限时，49 份无报告。第十八批小预算提交、故障清理与结果未知重开已定向验证。二级索引十万行 UPDATE 采样发现每行重复解析表布局。

第十二版独立原件已消除集群快照恢复及百万复合键首个超时。账号恢复仍有 SHOW ACCOUNTS 差异。snapshot 单域连接失败后有 5790 条异常，原始会话指令与固定解析器的空格处理不匹配。第十三批处理 blockfilter.test 第 75 行文本时间序列。delete.test 第 191、196 行是大表稀疏删除，第 214、223 行为事务内大范围删除，第十六版独立原件这些语句均匹配。

**[历史回放交接](archive/2026-12-17/mo-regression-handoff.md)**。第三版全套新增通过 7 份，原通过文件退化 0，新增匹配 1932、失去 14，365 份未报告。第四版单跑账号快照登录异常已消除，集群快照首个阻塞为整库外键。第五版单域新增 4602 条匹配，未损失匹配，剩余 42 份零比较。第七版 Linux 调试构建解决本库视图前置失败，整域下一个中断来自集群恢复时的发布库。zz_accesscontrol 单域的改密后登录已正常，剩余 389 条差异。第八批复合主键写入已过定向测试。第九批发布关系恢复 11 项内核测试、28 项调试插桩强杀通过。snapshot 调试域 90 秒超时，77 份未报告，等待普通构建原件复验。

本轮 main 普通构建按 72 域原件回放，5 域通过、62 域失败、5 域阻塞，112 份文件通过、404 失败、122 仅异常、365 未报告、6 上游忽略。P0 首先处理 snapshot 账号登录链和外键快照、DDL 事务内临时写集，以及超时域的批量发布。第二版单跑 ddl 新增匹配 1504 条、通过 5 份，原始有效文件零比较从 25 降到 0。第三版单跑恢复已删除账号的快照原件，异常从 21 降到 4。pessimistic_transaction/create_table.sql 的第 65 行发生退化，第四版已补空暂存事务处理，服务原件已通过，须核对完整回放。以上范围不得合并计为全量结果。

以 [本批证据](../compatibility/results/2026-12-12-official-sql/README.md) 为准。下文旧批次中涉及内核目录、事务和恢复的审批停点已获得本轮隔离开发授权。账号注释和空私有表追加列已完成首轮隔离对照，账号状态、集群表和删除账号后的快照恢复仍有缺口。DDL 中事务删除、批量写提交和超时分别追踪。单文件结果不替换全套回放。

### 事务 DDL 和变量查询

[固定 MO 与 Rust 同驱动验证](../compatibility/results/2026-12-12-moi-vector-transaction/test-quality.md)。独立核对错误后的可写性、回滚及重开。

| 入口及条件 | 固定 MO | 本批范围 |
| --- | --- | --- |
| 先建表，再创建普通或唯一索引、删除索引 | 成功，事务内目录反映变化 | 仅限事务私有新表的普通和唯一索引，特殊索引另验 |
| 显式事务给新建表加列 | 新列可写可读 | Rust 返回 1235。需解决初始列定义和已有私有行的共同变更 |
| 显式事务给已有表加列，先前出现重复列 | 重复列 1060 后可加另一列 | Rust 保留早先写入，但对新列返回 1235。需要版本化列定义和历史行读取验证 |
| SHOW VARIABLES LIKE '%' | 包含 validate_password.length | Rust 返回 1235。需从变量定义和作用域清单核对完整枚举 |

### MOI 知识检索与工作流

| 能力 | 固定 MO 或现场对照 | Rust 实测与待验依赖 |
| --- | --- | --- |
| 单表 UPDATE 的 WHERE EXISTS 关联子查询 | 固定 MO 对可见已启动的目标行更新，可回滚。隐藏、缺失、未启动和已完成的 case 不变 | Rust 在写谓词绑定时返回 1235，工作流发起后不能完成。[业务与 SQL 对照](../compatibility/results/2026-12-12-moi-vector-transaction/moi-index-state.md) |
| 带来源标记的用户变量和二进制 CAST | local-dev 的 MO 4.2.8 成功 | 当前普通候选返回 1064。与角色标记分开定位 |
| MOI 当前用户、工作区列表和向量检索的指定负载性能 | 固定 MO 在相同资源、正确性、持久性和并发下作为达标基准 | 修前现场同版本 MOI 的 20 次串行热读中，4.2.8 与 Rust 的批量 L2 P95 为 21.110 和 40.882 ms，当前用户为 11.248 和 75.103 ms。固定 MO、吞吐与尾延迟另验。[分位数与条件](../compatibility/results/2026-12-12-moi-vector-transaction/lock-scope.md) |
| 显式事务 INSERT VALUES ON DUPLICATE KEY UPDATE 与无关模型写 | 固定 MO 在写入无关表时允许显示映射 UPSERT 在外层释放前提交 | e9ae03ef 附加更新分支后等待。c4f79dc7 已在模型事务释放前完成登记提交，详见[逐步驱动](../compatibility/results/2026-12-12-moi-vector-transaction/catalog-staged-driver.log)。 |
| 并发首次写入同一唯一键后执行 UPSERT | 对手提交，固定 MO 三次返回 1062。对手回滚则插入成功 | e9ae03ef 和 c4f79dc7 提交后执行了更新，回滚后插入。单列为并发冲突处理，需区分已存在的行和等待期间出现的行。 |
| 锁读整数主键表的非主键文本列 | MOI 的 LockDatabasesByName 按 database_name 查询，固定 MO 在无关模型事务中立即返回空集合 | Rust a605c491 在有无 ORDER BY 两种情况下均等待。c4f79dc7 未命中立即返回。同名多行、行冲突和回滚由内核验证。[双端复现](../compatibility/results/2026-12-12-moi-vector-transaction/catalog-dao-before.log) |
| 无关模型写事务尚未结束，另一连接按库名锁读原生目录 ID | 固定 MO 普通读与 FOR UPDATE 都在释放前完成，同库锁读和删库等待 | Rust 调试构件在插值、协议预处理及开启重映射但目标无规则时均可返回正确 ID。同库冲突、回滚与同名重建已验证。锁读 A 库时删除 B 库仍等待，需验证 DDL 对库内对象的保护范围。[驱动与锁行为](../compatibility/results/2026-12-12-moi-vector-transaction/catalog-locking-read.md) |
| READ COMMITTED 下，外层写模型且未提交，另一连接独立建库和写审计 | 固定 MO 在产品原表、简化表的 10 个对照中均在外层提交或回滚前完成 | 普通 Rust 在 7 个对照中等待外层事务释放。local-dev 语义模型请求确实由模型 INSERT 持有全局排他锁，独立 CREATE DATABASE 在等它。需同时处理新库名的目录锁和写事务退化为全局排他锁的范围。[因果复现](../compatibility/results/2026-12-12-moi-vector-transaction/model-creation-lock.md) |
| 业务事务进行期间，MOI 应能独立续进程租约并接受新请求 | 同流程现场 MO 4.2.8 完成模型和工作流调用 | 候选的租约锁读等待模型事务，MOI 记录进程租约丢失并停止接收 HTTP。此后发布工作流被拒，SQL 仍可达。[调用链与探活](../compatibility/results/2026-12-12-moi-vector-transaction/model-creation-lock.md) |
| 工作流系统事务锁定工作区后，独立租户事务写入三列主键的资源归属表 | 固定 MO 在外层结束前完成，现场 MO 4.2.8 能发布、读回并执行工作流 | Rust 的复合主键写入请求全局排他锁，等待不相关的系统表。独立发布 45 秒超时，原表和无索引简化表均可复现，单主键对照通过。[等待链与驱动](../compatibility/results/2026-12-12-moi-vector-transaction/model-creation-lock.md) |
| 建库标记、目录身份、提交和恢复 | 固定 MO 的真实驱动和产品 DAO 可以按标记取得本次创建的库 ID；使用错误标记得到零行 | 改前 Rust 建库成功但返回 NULL，导致产品按标记查不到库。按库 ID 持久化原文，Linux 回归覆盖提交、回滚、重开和库快照恢复。[逐项对照](../compatibility/results/2026-12-12-moi-vector-transaction/database-create.md) |
| 事务中新建向量表后建 IVFFLAT，查询目录、回滚、提交和重开 | 固定源码与双端 DAO 可见性对照 | 真实 DAO 通过。22 项向量设置中 20 项仍有默认值或赋值差异，继续核对训练和检索执行路径。 |
| 缺成员登录后由 MOI 自动配置账号 | 固定服务返回 20101/HY000 并指出缺少的用户 | 旧候选返回 1449，真实语义模型创建返回 500。修后驱动覆盖缺租户、用户、角色和成功登录。 |
| 租户初始管理员以显式授予的角色或 public 登录 | 固定源码真驱动可分别读取 reader、public；普通成员和默认管理员对照均成功 | 4a194a83 对管理员的两个显式角色都报 20101 缺用户。现有目录将该管理员和普通用户分开存储；普通构件 956f0bda 在真实驱动中已能选择 reader/public，并按角色执行授权和拒绝。[握手对照](../compatibility/results/2026-12-12-moi-vector-transaction/explicit-admin-role.log) |
| 余弦距离升序和相似度降序的 Top-5 及计划 | 固定源码 EXPLAIN 中距离升序可进入 ivf_search，相似度降序保留基表排序。现场 4.2.8 的两个查询轴均已核对结果。 | 普通 da956543 在 512 条八维数据上两种排序的 Top-5 主键正确，距离升序带索引 P50 为 0.754–0.803 ms，相似度降序为 3.652–3.789 ms。候选公开 EXPLAIN 返回 1235。大数据召回、真实模型查询条件和并发仍待验。[计划及原始数据](../compatibility/results/2026-12-12-moi-vector-transaction/README.md) |
| 已连接的角色会话在撤销成员资格后继续读取 | 固定 MO 默认配置和关闭全局权限缓存两次复现：已建立会话仍能读回 42，重新登录遭拒 | 项目已有逐语句重验角色关系的契约；在显式管理员受限角色上独立核对撤销后的现有连接与新连接。 [固定端逐项结果](../compatibility/results/2026-12-12-moi-vector-transaction/fixed-role-revocation.log) |
| READ COMMITTED 事务持有业务表锁，另一连接写无关审计表 | 固定源码 24/24 在 1.5 秒内写入，现场 4.2.8 工作流运行至 completed | 候选从 5/24 到 20/24。四组重复键更新仍占全局锁；真实发布、重连和两次重启读回需各自取证。 |
| 第三事务排队时无关租户表的加锁读 | 源码服务中，工作区一行被锁，另一个事务排队做重复键更新时，租户 roles 的锁读仍成功。 | 候选超过 1.5 秒；第三连接为普通更新时候选通过。真实发布时 roles 的锁读等待 44.97 秒，辨认实际持锁与排队语句后再定修复范围。[排队差分](../compatibility/results/2026-12-12-moi-vector-transaction/queue-probe.log) |
| MOI 的带来源注释会话初始化 | 固定源码的普通成员执行带或不带 cloud_nonuser 的 SET ROLE、SET enable_remap_hint 均成功 | 956f0bda 可完成显式角色登录，随后真实模型创建因带注释命令返回 1235。修正会话命令分派，回放 save_query_result 原件并核对业务读回。[驱动差分](../compatibility/results/2026-12-12-moi-vector-transaction/tagged-session-before.log) |
| 连接属性的反引号用户变量 | 固定 MO 可赋值并按名读取，支持转义反引号、空格、多变量 | 修前候选返回 1064。MOI 仅在存在用户标签时发送第三条 SET。需验赋值、读回、错误和连接隔离。[变量差分](../compatibility/results/2026-12-12-moi-vector-transaction/tagged-session-before.log) |
| 整数主键用字符串参数锁读时的跨表并发 | 固定 MO 的预处理绑定整数、字符串均可完成。原表十种外层持锁和 remap 开关组合均通过 | 修前整数成功，文本十组全超时。真实等待图中申请全局独占锁的是角色查询本身。修后使用本表的锁范围，保留原谓词执行和锁后重绑。[等待关系](../compatibility/results/2026-12-12-moi-vector-transaction/workflow-lock-owners.log) |
| MOI 源文档检索的结果集合 | 固定 MO 的相同产品 DAO 读回预期的记录 ID 与顺序 | 4a194a83 的五种入口均匹配，包括文件过滤、禁用行、批量 L2 和省略向量投影。合成数据的首次距离、相似度和词法分值也吻合，仍需覆盖真实模型生成、多并发和大数据召回。[逐项结果](../compatibility/results/2026-12-12-moi-vector-transaction/retrieval-dao.log) |
| VECF32/VECF64 Base64 解码 | 固定源码按精度还原元素、维数和 NULL，两个函数有上游 Go 测试，官方 SQL 原件中均未找到直接调用 | a4de82fd 对八个解码、维数、往返和 NULL 对照均返回 1235。标量算术和比较结果单列。[驱动差分](../compatibility/results/2026-12-12-moi-vector-transaction/vector-arithmetic-codec.tsv) |
| HNSW 开关、两行目录、搜索计划和重建 | 固定源码对 f32/f64 均能启用、建索引、返回两条目录记录、按索引搜索并重建 | 4a194a83 可顺序扫描得到最近行，但开关 1193/1235、建索引和 EXPLAIN 均报 1235。异步增删改可见性与多节点缓存一致性仍待查。[双端记录](../compatibility/results/2026-12-12-moi-vector-transaction/hnsw-public.log) |


[本批原始记录、性能和输入](../compatibility/results/2026-12-12-moi-vector-transaction/README.md)

## 2026-12-10 — 主干回放的领域超时与身份阻塞

实施树基线为 `36af55c0bb1504a5043765ad9bea36bb5b1f012d`。**历史制品身份复核：** 最初报告引用的 `mors` SHA-256 `11adf666aed47f95b42e10ca414eec8cc0d283c9d252eb63f24f3d2f62fba57c`，经 `go version -m` 确认内嵌 `578cc73ba5ad256fc29afe32b12bf6fe4cd28594`；从该提交到实施基线有 69 份产品文件变更。它只用于两个 runner 版本在相同普通二进制上的受控前后对照。当前主干的证据须由本树普通构建后另立。

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`、tester `309a0ca650e0c55e90292767fd61e4976818d66d`；`make mo-tester` 的严格元数据和系统库清理自检通过。编译类及 JAR SHA-256 `59dd596e085da34b264c4bcc6d10e1a5eafc3765d71624bdb72497c428108fc3`，补丁 SHA-256 `7de6d54e64cfcde1f8181bf1d054facbf5e8c3dfe1efdc9fe2d0a218edf87812`。领域 90 秒、JDBC 读超时 6 秒、`REPEATABLE-READ`、UTC、严格列元数据、两个并行域；回放使用独立空库。历史原始全套 72 域、1,009 文件、304 份无正式比较证据，`dml` 和 `optimizer` 超时。原始全套、各回放与真客户端证据独立保留。

| 行为编号与状态 | 固定参考与修前反例 | 修复、证据位置与下一项 |
| --- | --- | --- |
| `RUN-TIMEOUT-PROGRESS` · Implemented | 固定 tester `Tester.java::executeRunMethod` 在整域结束后写 `report.txt`，`Executor.java::run` 先写逐文件完成日志。原 `suite-012` / `suite-031` 分别有 2 / 5 份完成日志，正式报告缺失，所有 49 / 21 份均登记为无记录。 | runner 将合法完整计数单列为 `completed_before_timeout`，保留正式比较、未报告文件和失败退出口径。`target/mo-regression/batch1-progress/` 为同一普通制品修后全套；`batch1-original-checkpoint-1/2` 均保持 30 匹配、2 差异、2 忽略。两次独立 `mors serve` 的 MySQL 客户端均读回 `COUNT=3, SUM=16, MIN=-2, MAX=11`。全套和完整门禁结果待核对。 |
| `DML-DOMAIN-BUDGET` · Gap | `suite-012` 截止时仍在 `dml/delete/delete.test`，单文件 `base-dml-tail` 用原预算约 86 秒，302 匹配、16 差异、22 忽略、8 异常。 | Rust 写入和查询；先定位大批量自读取 INSERT、计数和清理各阶段。日志完成记录不能解除领域超时。 |
| `OPT-DOMAIN-BUDGET` · Gap | `suite-031` 前五文件用约 47 秒，第六份 `optimizer/group.test` 未完成；`base-opt-tail` 单文件约 39 秒，26 匹配、20 差异、零异常。 | 查询、写入与 runner；先对照第六份中产生慢执行的实际 SQL，区分累积耗时和语义错误。 |
| `RUN-PESSIMISTIC-FIXTURE` · Implemented | `restore_skip_experimental_index_flag_check.sql:30–31` 声明系统用户 `dump`，固定 MO `pkg/frontend/system_initialize.go` 初始化该管理员。`base-fixed-mo-fixture` 在固定 MO 制品上 83/83；`base-snapshot-default` 缺该身份时 13 匹配、70 异常。固定 tester `ConnectionManager.java::handleConnectionError` 在持续连接错误后关闭本 JVM 的连接通路；历史原域有 4,208 条异常。 | `batch2-combined-032` 保持原顺序；`fixture_user=dump`、`fixture_password_source=case-session`，快照完成日志 71 匹配、12 差异、零异常，且未出现该连接故障。域在 `ddl_atomicity.sql` 达到 90 秒，18 份完成日志仅为诊断，42 份缺正式报告。`batch3-snapshot-guard` 单文件正式 71/12/0/0（匹配/差异/忽略/异常）。两个真实 MySQL 实例均验证登录、写入、读回、错误密码 1045/28000 和未配置 `sys:root` 1449/HY000。原文件 HNSW 等差异、DDL 耗时和当前普通制品复验继续跟踪。 |
| `RUN-COMMENT-ONLY` · Implemented | `fixed-mo-comment-only` 与 `batch3-comment-only-before` 在固定 MO 和历史普通 `mors` 均由 tester 读取 `function/udf.sql` 并输出零语句（tester 退出 0、runner 退出 1）；旧 runner 将其归为未执行。 | `batch3-empty-1/2` 独立复跑均单列 `no_statement_files=[function/udf.sql]`、`unexecuted_files=[]`，独跑仍严格退出 1。用有 SQL 的漏跑、tester 日志重复或截断、原报告截断和全零范围守门；正式 SQL 比较必须非空。`batch3-metadata-guard` 保持 34/34。`function/udf.sql`、同名结果和孤立 `function/func_args_length.result` 原样保留，UDF 行为另行取证。 |

历史二进制的受控全套（均退出 1，证据位于 `target/mo-regression/`）：

| 标签 | 超时域：正式缺失文件数 / 日志完成记录数 | 正式 SQL 匹配 / 差异 / 忽略 / 异常 | 零比较文件 |
| --- | --- | --- | --- |
| `batch1-progress` | `dml` 49/2，`optimizer` 21/11，`function` 231/225 | 32,122 / 13,357 / 853 / 29,462 | 533 |
| `batch2-combined` | `dml` 49/2，`optimizer` 21/7，`function` 231/197，`pessimistic_transaction` 42/18 | 31,457 / 13,382 / 470 / 25,255 | 537 |
| `batch3-zero-statement` | `dml` 49/2，`optimizer` 21/11，`function` 231/194，`pessimistic_transaction` 42/18 | 31,768 / 13,074 / 470 / 25,252 | 537 |

第三轮 `function` 域没有完整原报告，`function/udf.sql` 在该轮继续为 `unexecuted`，独立复跑不填回全套。逐项核对前两个全套的 72 个子报告、1,009 对 case/result、严格元数据、tester、二进制及会话配置；清单 SHA-256 `1f8a0da8dcec5e0b0d7865d5257bcba8e9177e0e0fca7cb104c58c7f81a4a4ed`。固定 MO 的 case 与 resource Git 树分别为 `6b3e662f8ed275edbcc0bff18ea924510312e665`、`995af3b05f07e5c8d7d3c94a93ae94450178eec6`。同轮编译和回放负载会影响域到期位置，表中计数用于诊断，不作为性能变化。批次摘要及复核路径见[受控回放证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md)。

### 当前主干的受控回放与下一个共享机制

本树重新构建的普通制品 `abe85d383ad25ddc0a5a97c9b6f3b3f30fe9ab2b1b5718c4aed3c6875a0def2c` 的版本、源码边界、运行环境和原始路径见[当前主干证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#当前主干的普通制品)。两轮正式套件逐字节使用同一二进制、分别审计 72/72 域和 1,009 对原件，均退出 1。旧 runner 有 304 份无正式比较，`dml`、`optimizer` 超时；修后 308 份无正式比较，三域超时，其中悲观事务域已通过身份前置，停在 `ddl_atomicity.sql`。三域在到期前分别有 7、5、18 份逐文件完成记录，均保留原正式缺报告状态。两次真实 TCP 客户端均精确读回 `3,16,-2,11`；`metadata` 34/34，零语句单文件两次分类一致，快照身份对照由 70 条异常降为零，仍有 12 条产品差异。

| 行为编号与状态 | 配置、固定参考与修前反例 | 证据、负责模块与下一项 |
| --- | --- | --- |
| `RUN-ZERO-FAILED-DOMAIN` · Implemented | `current-runner-after-019` 的 tester 退出 1，原报告和完成日志均为 `udf.sql` 记录零语句；固定 `Tester.java:183–192` 写报告后再按成功阈值退出。 | runner 在保留领域失败和计数的同时分类完整报告中的零语句，套件用原件验证。同普通制品 `b5d3ca6f…` 的 `hot-dedup-function-serial` 读完 231 份原件，单列 `udf.sql`，保留 4 份异常未执行；套件重验同一原报告通过且领域保持失败。定向 26 项及全 Python 门禁覆盖分类；UDF 的公开行为仍需独立取证。 |
| `COL-SCAN-HOT-PAYLOAD` · Implemented | 固定 MO 原 `dml/delete/delete.test` 为 326 / 0 / 22 / 0，`optimizer/group.test` 为 46 / 0 / 0 / 0；当前候选分别在第 183、13 行首先触发 JDBC 6 秒。环回 MySQL 探针中 DML 第 183/184 行为 7.729/17.089 秒，optimizer 第 17 行 `COUNT(*)` 为 4.850 秒。样本和直接 Rust 反例证实旧列扫描先读并解码可见热行，再读位置和同一载荷；两个可见热行产生四次载荷读取。 | Rust 列存布局和共享 SQL 扫描；复用已经校验的载荷，保留同一读视图、页行数/字节限制、错误和提前停止。修后热路径 77 项通过；最终用例另验提前停止，退出 0。普通制品 `b5d3ca6f…` 的两次真实 MySQL 过滤读取和回滚通过，诊断从 `408/408/8` 变为 `408/0/8`。同制品 DML 第 183/184 行仍为 6.011/9.144 秒，下一项为可逆发布前两遍遍历暂存载荷及每行重复的表级元数据访问。同候选官方 `group.test` 完成 26/20/0/0，首差移至第 21 行；`delete.test` 完成 300/18/22/8，首差仍在第 183 行；两份文件及整套仍失败。串行 `make check` 退出 0、普通重建字节一致，Rust 1,995 通过和 60 忽略，最终 Python 113 项另验。外层源差异和初次两项失败见证据。[构建与真实客户端](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#共享热行读取的普通候选)。 |
| `FK-CHECKS-SESSION` · Gap | 固定 MO `variables.go:1442` 默认启用、支持会话和全局；`build_dml_util.go::IsForeignKeyChecksEnabled` 由规划和 DML 消费。`fixed-mo-foreign-key-checks` 19/19，`current-foreign-key-checks` 15/19，首差第 2 行 SET 返回未实现。 | Rust 会话变量、DDL 和外键规划。固定 MO 的同驱动双会话已验证隔离；禁用时可删父表，父表缺失时 `SHOW CREATE` 隐藏关系，同名重建后恢复，新孤儿插入拒绝。建议先复用原外键定义，目录解析时区分父表缺失与重绑定，并将重绑定与 DDL 原子发布；保留旧定义可读，无历史回填。待批准后验证回滚、重开、同名不兼容重建和跨租户拒绝，再跑四份原文件。 |
| `DDL-IN-WRITE-TRANSACTION` · Gap | `fixed-mo-prepare-transaction-original` 101/101；`current-prepare-transaction-original` 95/101，第 64 行执行预编译 CREATE 时明确拒绝该表形态。`current-optimistic-atomicity-original` 首差同一目录门禁，第 11 行普通 CREATE；固定 MO 单机回放自身有 7 项差异，需独立配置乐观模式再裁决第 124 行的提交契约。 | 固定 MO 双会话验证无主键建表的自身可见性、回滚和预编译建表的提交可见性；候选和参考逐步记录见热行普通候选目录。Rust 目录和事务共同追普通与预编译路径，同时区分默认悲观和显式乐观模式。 |

`COL-PUBLISH-MERGE` · **Implemented**：固定 MO `pkg/sql/colexec/insert/insert.go:417–459` 将输入批次交给事务工作区；同驱动双连接对照提交前外部读零行，提交后 `8999,40504578,2,9001`，主键查得 `(10,99),(9001,1)`，回滚保持提交值。`column-publish-plan/{fixed-mo-wire,mors-before-wire}.jsonl` 保留同输入基线。真实 25,000 行 SQL `COMMIT` 修前六份碎片读 24 次，修后读 12 次；Rust 共享提交和暂存布局复用有界合并索引。保留保存点、净空提交水位、碎片损坏拒绝、取消、重开及同批次发布的原子性。冻结普通制品 `ecb8c8a7…` 两次真实 MySQL 复验包含重开，均退出 0；`delete.test` 多匹配 3 条，首超时从第 183 行移至第 184 行（同输入诊断 8.267 秒）；`group.test` 首差仍为聚簇键，`metadata` 34/34。正式套件退出 1，16,963 条差异、308 份无正式比较。相对热行候选，`function` 恢复 229 份文件的正式比较，其中 96 份重新达到文件级通过；无已比较或已通过的文件丢失。同普通件 `make check` 和 16 路 RESTORE 进程强杀均通过，普通制品还原后与冻结件逐字节一致。原件、正式套件和普通制品门禁见[批次证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#暂存写集合版本索引)。下一项并行取证第 184 行发布成本，以及 `insert_duplicate.sql:31` 的独立 SET 求值差异。

`COL-PUBLISH-TABLE-TOKEN` · **Implemented**：固定 MO 的真实复合主键和悲观事务探针记录其他连接在提交前后的可见性；候选真实 25,000 行提交的精准反例分别观测到 25,000 次表变更序号和热索引标记写入，修正后各一次。保留逐行冲突检查、原提交字节、原生同步和故障分类。同件 `7d6bdf42…` 已通过双轮复合键客户端、近邻格式及 16 路 RESTORE 强杀；`make check` 退出 0，114 项 Python、2,013 项 Rust 通过、60 项忽略，Go race 和 vet 通过；门禁后补丁及普通件与冻结副本逐字节一致；仍未达成自读 INSERT、悲观 `BEGIN` 代提交和 optimizer 百万行的 6 秒要求。同件定向 `update_workspace.sql` 和 `metadata` 完整通过，`delete.test` 与 `optimistic/insert.test` 到达 90 秒且无正式报告。`blockfilter.test` 与 `index.test` 保留此前差异；正式 `security` 域异常保持为零。正式全套确认安全夹具消除 140 条异常，仍退出 1，239 份零比较、四个域缺正式报告；`subquery-with-in.sql:1124` 的正式新差异在两代候选均由第 1123 行更新超时复现，独立读者看到原值。同件诊断以独立 75 秒时限复现 30.019524 秒的百万行 `BEGIN`，独立客户端验证提交后首、中、尾行；采样区分逐行发布（约前 19.5 秒）与原生同步提交（约后 10 秒），两个阶段均跨越正式 6 秒上限。下一项核查保持原字节、逐行冲突、写集预算及同步性的批索引和原生点读合并机会。[批次证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#同表列存发布集中刷新目录)。

`SET-SCALAR-QUERY` · **Implemented**：固定 MO `pkg/frontend/mysql_cmd_executor.go:871–878` → `pkg/frontend/util.go:195–245` 用会话内查询计算表达式；`set-scalar-subquery/{mo,mors}-boundary.jsonl` 记录单列、空集 NULL、多行 20101、变量旧值保留及读表权限要求。原普通 `ecb8c8a7…` 缺执行器报 1235；固定 MO 的 `insert_duplicate.sql` 为 570/570，旧件 427/570。`mo-read-contract-nocache.jsonl` 确认三个系统变量入口接受子查询，并在关闭角色改写和权限缓存后确认撤权使 `SELECT` 与 `SET` 都拒绝读表且保持变量旧值。新实现复用常规查询的 AST 校验、`DUAL`、关系规则、会话读视图和逐表授权；已落地正式 Cargo 定向测试，20 通过、1 个历史 v73 reader 专项忽略。普通 `1d21258f…` 六次独立真实客户端通过；同件原件 `insert_duplicate.sql` 新增 20 匹配，首差移到索引目录相关 PREPARE；序列新增 5 匹配，两份向量原件各新增 2 匹配。`metadata` 34/34、角色 136/136，八个对照范围无现有成功断言减少。同件 `make check` 退出 0（Python 113 项、Rust 2,000 通过和 60 忽略、Go race/vet），源码与普通制品复核一致；同件 `set-scalar-suite` 审计 72 域、1,009 对原件，正式退出 1；新增 50 条匹配，已比较与已通过文件集合不变，三个域仍超时、308 份无比较。角色过滤、锁和事务差异独立保留。[同件逐断言证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#set-与普通查询共用会话读取)。

`SET-SCALAR-BOUNDARIES` · **Gap**：同一固定 MO 探针中，普通投影应用角色规则而同源赋值返回被过滤的行；还观察到嵌套 `FOR UPDATE`、嵌套 CTE、多列取首值等行为。保留候选的角色过滤和非锁定读边界。`SET` 隐式提交独立阻塞：固定 MO 的第二连接在赋值前读旧值、赋值后读已发布新值，回滚无法撤销该更新。此差异会改变既有写事务的数据结果，待确认事务方案，继续独立的只读求值。

`INDEX-CATALOG-QUERYABLE-RELATION` · **Gap**：`index-catalog-contract/{fixed-mo,mors}.jsonl` 用两个真实连接和合成唯一索引验证：固定 MO 的 `mo_indexes.index_table_name` 返回可查询的名字，索引投影显示同行的键值；写事务读到更新，外部在提交前读旧值，回滚恢复，删基表后索引名不可读。候选 `1d21258f…` 的投影与 SET 都返回 NULL（`engine/relation_catalog.rs::index_rows`），使 `insert_duplicate.sql:32` 的 PREPARE 失败；`ddl/create_index.sql:143` 也触及同一契约。固定 MO `pkg/sql/plan/build_ddl.go:2019–2148` 建唯一索引关系，`pkg/catalog/types.go:351–364` 声明命名和字段。下一项先核对既有索引 ID、权限、快照和事务覆盖能否派生只读目录名与索引行，确保与基表同一读视图、删除后失效、拒绝越租户访问；沿用当前存储字节，不新增或迁移目录。原例中直接写内部索引表、需要新增持久目录或改变已有索引数据的范围单列，待批准后实施。

`INDEX-CATALOG-INTERNAL-ACL` · **Gap，存在授权停点**：`index-catalog-contract/mo-acl-shape-typed.{jsonl,exit}` 在固定 MO 上用真实普通角色复验。基表有 4 行，普通索引保留 4 行（含 NULL），单列和复合唯一索引分别只保留 3、2 个非 NULL 键。复合键和普通索引键暴露 MO 序列化的字节；单列唯一索引直接暴露原值，三类索引均暴露基表主键。撤销该角色唯一的基表 SELECT 并禁用权限缓存后，基表查询返回 20101，三个已知名字的索引仍可查询，`COUNT(*)` 分别返回 4、3、2。固定 `pkg/frontend/authenticate.go:2229–2232,6609–6617` 的计划权限收集跳过内部索引前缀。建议将确定性的索引关系标识、类型和键编码、事务内可见性作为只读目录机制设计，访问和角色过滤沿用基表权限；该安全策略须单列为与固定 MO 的差异，直到决定是否允许更宽的数据暴露。内部索引直写、独立持久关系和权限例外均未实施；后续取证补无基表授权时目录发现、直接投影、预处理撤权和跨租户拒绝。

`RECURSIVE-READ-FRONTIER` · **Gap**：固定 `f964de9b…` 的 `pkg/sql/plan/query_builder.go:2647–2760` 绑定起始和递归成员，`pkg/sql/colexec/mergecte/mergecte.go:118–135` 在工作集非空时执行下一轮。`target/mo-regression/recursive-cte-read-contract/{mo,mors}.jsonl` 用同一真实驱动验证单源递增、图连接、重复保留、多递归成员、前置声明依赖、空起始集、字符串递增及拒绝条件。固定 MO 的空起始集在深度 0 成功；产生 `1,2,3` 需深度 3（含最后一次空结果探测），超界 20819；另一连接的默认深度仍是 1000。普通 `1d21258f…` 在解析层拒绝递归读取，保留外层锁的 20105，且未实现深度变量。下一项：在现有查询绑定和同一读取视图中引入语句内递归工作集，共用 JOIN、聚合、授权、类型、取消及资源校验。用一份实现同时支持普通读取和准备；先固定作用域、元数据与零行分支的反例，再回放 `recursive_cte` 原件和现有 `cte` 守护。持久视图、写入、历史来源及百万行预算单独验收。补充固定 MO `recursive-cte-read-contract/mo-boundaries.{jsonl,exit}`：未引用声明仍绑定，坏锚点返回 20301，有效声明在深度 0 可跳过执行；`VARCHAR(2)` 的递归值长度 3 返回 20101，NULL 锚点递归值为文本；成员外连接和 DISTINCT 返回 1064，聚合返回 20101。`cte_max_recursion_depth` 支持 SESSION/GLOBAL（默认 1000），更改 GLOBAL 只改变新会话的初始值；字符串整数及 TRUE 成功，负数与小数拒绝。

`DML-OPT-BUDGET-PHASES` · **Gap**：普通 `ecb8c8a7…` 在真实 MySQL 客户端执行两份固定原件的慢语句。`delete.test:184` 早窗落在 `insert_select::materialize` 和热行候选扫描，晚窗有 1,420 个 `apply_cancellable_sql_column_rows` 栈样本；`group.test:13` 命中同一列提交路径，`:17` 落在独立的聚合路径。同件第 184 行诊断 10.134 秒，真实聚合 `524288,2147745792,1,8192`，回滚后一致。两份原件的场景共用行版本发布，也有独立的扫描和聚合成本；采样用于归因。新普通 `194a3577…` 的真实 25,000 行 SQL 将表级 token、版本、热索引 marker 读取由每项 25,000 降为 1；双连接提交、回滚和重开两次通过；同一冻结源码的 `make check`、16 路 RESTORE 进程强杀及普通制品同字节重建通过。`delete.test:184` 仍超时，`group.test` 的首差仍在第 21 行。正式 `publish-metadata-suite` 退出 1、三个域超时、308 份无比较；前三处读取在同身份的逐文件对照中两件都匹配；克隆故障注入在两件均为独立语义缺口。全套超时的回归因果尚未证实。下一项对比同一冻结件的逐阶段时间，拆开只读扫描与大语句行发布；二级索引预算另行修复。[采样证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#dml-与-optimizer-的共同发布热点)。

`DML-INDEX-LARGE-WRITE` · **Gap（已实现并验证部分写入边界）**：固定 MO 接受 100,000 行单索引和 60,000 行混合索引写入，写者可读自身，其他连接在提交前读旧值，回滚恢复，尾部唯一冲突为 1062。`target/mo-regression/large-index-write/{mo-v2,mors-red-v2}.jsonl` 同驱动对照记录旧普通件 `f3f36ec9…` 两条大写入均被 `indexes.rs::prepare_regular` 的内联物化预算拒绝。列存及暂存 DML 现共用语句私有索引写集；`22866ded…` 两次真客户端及 Rust 索引、事务和故障守护通过。同一源码通过 `make check`、16 路 RESTORE 以及普通制品重建同字节核对；同件进程在提交前强杀后基表和索引均为空，收到提交确认后强杀再开保留 60,000 行和普通、唯一索引，唯一约束仍报 1062。`optimizer/index.test:7,8,12`、范围过滤第 6/7 行和子查询第 1122 行恢复正式匹配；`delete.test` 定向缺正式报告，第 337 行待核。`optimizer/index.test:11,96,110,120` 触发 `write_regular` 按全语句累积键与开销的预算，子查询第 1123 行在大数据上触发 6 秒客户端超时。`target/mo-regression/subquery-update-phase/` 的显式事务隔离出独立根因：固定 MO 更新 100,000 行成功，普通发布件 `7d6bdf42…` 在写语句阶段耗尽 75 秒诊断限时，尚未进入提交。采样及 `write.rs::apply_target_writes` 源码同指逐目标遍历来源映射。普通 `4071ee13…` 已按目标键直接查找原来源，确定性回归的来源探测从 8,385 次降到 129 次，并守住原行身份、重定位、重复键和回滚。相同冻件的正式索引 UPDATE 148/148、metadata 34/34；`subquery-with-in.sql` 713 匹配 / 0 差异 / 21 忽略 / 1 异常，第 1123 行仍超时。`optimizer/index.test` 保持 92 / 36 / 1，`optimistic/insert.test` 90 秒内仍无正式报告。两轮 6 秒真实客户端均报 2013，显式事务隔离探针在 UPDATE 阶段报 1037 工作区上限。75 秒诊断的自动提交在 7.762 秒确认 100,000 行，独立读者读回 20、末行值为 0；早窗见同一目标目录逐行重读，晚窗见索引、行发布及原生提交。下一项对自动提交验证同视图目录只解析一次；显式事务单独定位写集的收费来源。原生发布时限及其他语句的资源界限继续单列。[同一普通制品和逐断言证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#暂存列存-update-的目标行血缘)。

`target/mo-regression/index-budget-boundaries/{mo,mors}-rc-v1.{log,exit}` 以默认 RC 补齐固定参考。两个探针各退出 0：固定 MO 的复合主键加普通、唯一索引 INSERT 影响 100,000 行，唯一索引读回尾行；旧候选报 1037，基表和索引为空，首键可重用。整表 DELETE 前两批 INSERT 确认共 150,000 行，改键成功；固定 MO 删除后第二连接读到基表和旧索引键为空，该次 OK 包报告 100,001 行。需要用删前 COUNT、不同批次数据和未改键对照确定报告行数的契约。旧候选 DELETE 报 1037，保留 150,000 行和两端唯一索引值。上一轮显式 SI 的参考 1146 继续单列。复合键的语句索引记账、整表删的表身份/自增/历史契约分别取证，先设计方案；持久变更等待授权。

`DML-STAGED-UPDATE-WORKSPACE` · **Gap**：同一主键范围匹配 100,000 行时，固定 MO 的原值和改值 UPDATE 均成功；普通 `4071ee13…` 仅改值触发 1037。`target/mo-regression/update-workspace-charge-reference/lldb-v3-instance/initial.server.log` 在普通件的实际拒绝分支记录事务工作区上限 33,554,432 字节。无索引：已用 33,554,373，`put_column` 申请 530 字节驻留条目失败。有普通索引：已用 33,554,292，`write_regular → remove → put_kv` 申请 501 字节索引撤销记录失败，尚未应用列增量。真实双连接断言整句回滚、外部读零、主动回滚；诊断无源码改动。同目录 `*-commit-accumulated-v2` 用分批 UPDATE 证实第二处缺口：无索引 45,000/50,000 行、有索引 25,000 行写入均确认，COMMIT 分别在重放预留及整份快照复制预留报 1037，固定 MO 全部提交。候选失败后私有数据保留，外部为零；回滚后清零。下一项先评估现有提交边界能否直接遍历稳定写集，去掉整份快照复制；再评估行增量与索引撤销能否共同复用有界片段。守住额度、保存点、退账、行锁、同步 WAL 和原子发布；如需改变持久编码，先交方案。

**CLUSTER BY 持久定义停点（待批准）：** 普通候选 `b5d3ca6f…` 的 `optimizer/group.test:21,40`，以及固定 MO 和候选的 `*-cluster-wire.jsonl` 双会话对照。固定 MO `pkg/sql/plan/build_ddl.go:1563–1602` 绑定聚簇列；`SHOW CREATE` 保留顺序，重复值与 NULL 可写，候选在语法阶段返回 1064。建议只为新建列存表持久保存有序聚簇列标识，继续用独立隐藏行身份，按定义组织列块；已有普通表定义与物理布局保留。格式兼容策略、旧版拒绝边界、索引/ALTER/快照兼容及回退演练在获准后定，先用独立实例验单列和复合列、拒绝、NULL、重复行、回滚、重开和原文件。保留 `Gap`。

**KEY 分区持久格式停点（待批准）：** 建议按已有格式保护机制新增一个版本，只为新建 `PARTITION BY KEY` 表记录逻辑表的算法、键列、分区标识和路由定义；现有无分区表原样读取，无迁移或历史回填。定义与建表提交原子发布，随快照和恢复保留。旧程序应拒绝打开已启用新格式的库；回退用实施前的副本，或先逻辑导出并验证可导入旧版本的范围。先在独立空库验证 `SHOW CREATE TABLE`、分区目录、路由、索引、双会话锁、回滚、重开和旧版本拒绝，再回放 `select_for_update.sql`。只加解析无法保留重开后的路由和目录语义；具体格式版本与编码设计待批准后再定。历史目录单独出方案。本轮编排未触及业务表、现役数据或持久格式。

`COL-TXN-APPEND-READ` · **Implemented，普通候选本地门禁通过**：固定 MO 在真实连接中读出 4,300,001 及范围 0..4,300,000，第二连接提交前读 1。`27513bee…` 在私有 LIMIT 因全局版本合并额度返回致命 1105。`d20b5415…` 两轮真实客户端通过私有 LIMIT、精确聚合、外部隔离、拒绝提交后的活性和新事务回滚。Rust 回归从 48 次私有片段读降至 1 次；覆盖变更走原路径，额度错误继续事务，片段损坏拒绝并隔离重开。`COMMIT` 仍按原 256 MiB 合并预检拒绝，固定 MO 同数据能提交。同件官方 `delete_workspace.sql` 从 10/8/1 到 12/6/1（匹配/差异/异常），首差从第 7 行 INSERT 移至第 9 行 COUNT；真实客户端验证 8,192,000 行暂存和 1,000 行 DELETE 成功，覆盖后的 COUNT 报 1037，连接可用且回滚后零行。`update_workspace.sql` 45/45、`metadata` 34/34。REPLACE 工作区和 LIMIT 原件仍有独立的 INSERT 超时。下一项用现有私有片段序号验证追加前缀与稀疏覆盖，分开测读和大提交。[证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#单调追加的事务私有扫描)。

`COL-TXN-SELF-INSERT-PUBLISH` · **Gap**：`optimistic/insert.test:219–225,232–236`、`dml/delete/delete.test:188–199` 使用同一个自读 `INSERT`。固定 MO 和 `d20b5415…` 的双连接探针 `target/mo-regression/self-read-insert/{mo,mors}-v2.log` 将读写暂存与提交分开：候选 524,289 行暂存在 3.70 秒确认，写者读回 `1,048,578 / 274,878,431,232 / 0 / 524,288`（计数、和、最小、最大），提交前独立读者仍见 524,288 行；`COMMIT` 超出 6 秒报 2013。固定 MO 的相同提交耗时 4.58 毫秒。262,144 行自动提交候选也超时，首次事后读取观察到种子行；另一轮诊断观察到全量发布，客户端超时后提交结果可能不确定。候选的 `commit-sample-instance/commit-{early,middle}.sample` 在该目录记录提交进入 `RowPublisher::apply`、`commit_row_with_head` 及 RocksDB 事务的读取与键追踪。它定位了写批组装的热点，尚未量出最终同步提交成本。主键目录普通件 `359e56fa…` 的严格复跑 `strict-before.exit=1`：同一客户端时限下 262,145 行显式提交耗时 5.62 秒，262,144 行自动提交仍报 2013，524,289 行显式提交仍报 2013。下一项以真实 SQL 回归量化同表变更令牌与热索引标记的重复写入，保留逐行冲突检查、原子提交与取消边界。optimizer 逐键目录和域登录分别跟踪。

普通 `24e58e0b…` 的两次六秒隔离探针均确认暂存成功与双连接隔离，COMMIT 6.001 / 6.009 秒报 2013；第 4.85–5.85 秒附近的样本仍在组装逐行原生事务并做点锁检查。[同件采样与日志](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#同件自读-insert-的六秒提交采样)。加同事务标记的独立诊断变体在两轮 2013 后均观察到标记由空转为 `(1)`，新写者也成功；提交继续发布，最终全值聚合仍达六秒时限。RocksDB 11.8.1 的 `Transaction::MultiGet` 在当前绑定调用的重载内部逐键 `GetImpl`，`RebuildFromWriteBatch` 也逐项走 `Transaction::Put`。现有无主键 RESTORE 会逐行写行头、位置和隐藏主索引；有主键批量装载的块目录依赖主键排序、范围和重复检查。直接切换这些入口无法消除已定位的逐行成本。

**持久布局停点（方案待批准）：** 先设计无用户主键、无二级/外键的批量纯追加列块，沿现有不可变列对象、保留行号分配和 `Publisher` 同步提交，评估用块描述符和行号连续范围定位初始行版本。若需要新持久目录编码，新增明确版本门禁；旧行和旧列块维持现有读写能力，无历史数据回填。提交锁内重验身份、表定义及世代，目录、水位及提交结果一次原子发布；并发 UPDATE/DELETE、重复值、保存点、断连、快照与重开必须保留各行身份和可见性。失败、未知提交和对象清理沿现有分类；用故障注入验证确认前后强杀及格式拒绝，再测原六秒负载和官方回放。批准前不修改持久布局或事务发布规则。

`RUN-SYSTEM-SESSION-FIXTURES` · **Implemented，正式覆盖已核对**：五份固定原件与同一普通 `27513bee…` 的单文件对照确认，隔离引导 `root` / `dump` 消除系统登录的连锁异常。新普通 `d20b5415…` 的正式 `private-column-scan-suite` 核对六域实际身份、72 域和 1,009 对原件，正式恢复 70 份比较：DDL 29、克隆 9、JOIN 8、租户 24；20 份新增通过。乐观域启用身份后于 `insert.test:225` 自读取写入附近超时，22 份缺报告；先与 DML 自读插入共同取证。租户域剩 11 份零比较，`tenant/clustertable.sql:3` 拒绝 `CREATE ACCOUNT` 选项使真正的租户无法登录；快照和访问控制的账号创建/恢复前置单列。整套仍退出 1，239 份零比较，`formal-previous-delta.json` 保留增减和各类缺口。[固定参考、诊断和下一项](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#系统会话夹具与租户前置差异)。

`RUN-SECURITY-SYSTEM-FIXTURE` · **Implemented，正式域入口与线协议已核对**：`security/password.sql:1` 独立声明 `dump`。正式域入口在同一 `359e56fa…` 从默认 `fixture` 的 10 匹配、140 异常变为 `dump` 的 87 匹配、63 差异、零异常；`security-formal-after-{1,2}` 两轮同结果，固定 MO `security-session-fixed-mo` 为 150/150。正式选项红转绿及 114 项 Python 检查通过；`security-fixture-isolation/` 保存两轮裸 `dump`、`sys:dump` 握手与读写、错密码和未配置身份拒绝及 `formal-identity-audit.txt`，严格比较和原件摘要保持。两轮正式域仍退出 1，首个产品差异为第 21 行 `SHOW VARIABLES`。下一冻结件在正式全套收录此映射；密码策略行为单列。

`row-publication-suite/zero-comparison-trigger-audit.json` 将同表发布件的 239 份零比较对回原日志。134 份无正式执行记录，97 份连接异常，7 份上游忽略，1 份无语句；孤立 `function/func_args_length.result` 另计。固定 tester `ConnectionManager.java:58–106,109–119` 在任一会话首次建连失败后关闭整个领域的连接获取，切换文件仅复位连接槽。日志确认快照 68 份由删除账号后恢复失败、`restore_dropped_account_with_account_sp.sql:25` 无法登录触发；租户 11 份与访问控制 18 份分别由建号第 3 / 16 行的 `COMMENT` 拒绝导致，随后第 14 / 18 行的租户登录触发同一熔断。三域的系统夹具并非本轮首因；保留 tester 行为和正式记录。

**账号注释与账号恢复停点（待批准，分两项）**：`tenant/clustertable.sql:3`、`zz_accesscontrol/account_restricted.sql:16` 的 `CREATE ACCOUNT … COMMENT` 需要保存一份可读回的账号注释；建议在明确的目录版本中为新写入保存可选注释，旧记录按固定 MO 的空注释语义读回，无回填。含该新字段的目录需在旧程序打开前被版本保护拒绝，降级先导出核对。账号恢复另做方案：先固定同账号恢复、删除后同名恢复、跨账号恢复与不授权场景的账号标识、对象、角色及权限归属；禁止靠忽略标识校验恢复。两项分别用合成账号验权限、事务失败、重开及旧版拒绝，获批准后才改持久目录与恢复写入。

**账号恢复的审批方案。** 固定 MO `pkg/frontend/snapshot.go:758–826,829–875` 先校验恢复权限；系统账号从历史快照解析源 ID，缺现态同名目标时从快照一致点的账号记录重建目标，再解析目标 ID。当前 V2 成员只记录租户 ID 和账号名，`restore_scopes.rs:135–156` 会拒绝已不存在的源。建议先用四种合成隔离对照锁定同名重建、同名已被复用、显式跨账号和无权恢复的规则；对需要重建的账号，为新快照保存恢复所需的身份及授权材料，并和当前快照清单一起做完整性及旧读者版本保护。历史源 ID 和现态目标 ID 分别校验，目标新 ID 沿现有分配器建立；校验完成后把身份与对象在同一提交中发布，禁止覆盖活跃的无关账号或放宽授权。旧快照继续支持当前范围，缺恢复材料时明确拒绝，无历史回填。以两租户双连接、原角色与索引、拒绝后的旧状态、进程故障前后重开作为验收；再跑首因原件及完整快照域，逐文件核对覆盖。具体格式和任何恢复写入等批准。

`OPT-COLUMN-PRIMARY-CATALOG` · **Gap**：`optimizer-budget-isolation/stage-samples/` 在原 `blockfilter.test:11,75` 的标准 6 秒窗口取四个进程栈。第 11 行早晚窗口各有 571 / 631 个 `stage_column_table_write` → `column_layout::lookup` 样本，其中 322 / 353 进入 `catalog_if_present`；第 75 行早窗同样落到逐键目录和 RocksDB 点查，晚窗还进入暂存和 `commit_sql_write`。两个原句再次报 2013，外部读零；参考件同句确认 100 万 / 525,601 行。已在普通 `359e56fa…` 复用固定快照的同表目录；48 行复合键插入从 48 次目录读取降为 1 次，逐键重验、冷块覆盖、事务冲突和原格式守护通过。同一制品的 16 路恢复和 `make check` 退出 0，普通重建与冻件逐字节一致。同一制品两轮客户端的第 11、75 行仍报 2013，原件首差仍是第 6 行 `CLUSTER BY`。`blockfilter-phase/{mo,mors}.{log,exit}` 对原第 11 / 75 行做显式事务诊断：固定 MO 暂存 0.705 / 0.347 秒、提交 0.004 / 0.011 秒；普通发布件 `7d6bdf42…` 暂存 3.742 / 3.411 秒、提交 24.573 / 12.495 秒；两端独立读者在提交前读零、提交后读 1,000,000 / 525,601 行。跨第 6 秒的采样仍在逐行发布，后续进入 RocksDB 原生提交。第 11 行独立 `COUNT(*)` 在并行构建负载下还耗费 8.861 秒，单列读路径。`blockfilter-phase/commit-stack-counts.json` 复核 21 份提交采样：两句分别命中逐行发布 1,283 / 689 次、点锁 443 / 210 次、事务批或底库读取 416 / 262 次、批写入 491 / 304 次、原生写 355 / 180 次。可见 `ReadOptions` 构造和销毁分别仅 2 / 1 次；这些是可重叠的栈帧计数，不能相加为耗时。现有证据优先指向减少事务批查找和原生锁/写的成本；尚无证据支持仅复用读配置会解决 6 秒缺口。下一项核实原生批量读取能否保留事务中已有行版本、孤儿键拒绝与逐键冲突。原 6 秒时限和聚簇语法缺口保持。[批次证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#批量主键查找的目录读取)。

`DML-STAGED-COMMIT-REPLAY` · **Implemented（38,000 行反例）；更大工作区仍为 Gap**：冻结普通 `24e58e0b…` 直接借用暂存写集，保留重放收费、取消、锁和同步提交。在原 32 MiB 单事务、128 MiB 实例与六秒客户端限制内，两轮分批 UPDATE 38,000 行均提交（1.040 / 0.898 秒），双连接验提交前不可见、提交后 50,000 键逐值一致，进程强杀重开通过。45,000 行两轮均在 COMMIT 报 1037，拒绝后未半发布且完整回滚；固定 MO 三组均提交。`make check`、源码和普通件字节复核通过。正式两基线对照丢失 0 个通过、首次比较 0 个、可归因原件修复 0 个。大单语句工作区和自读 INSERT 发布时延独立跟踪。[临界反例及同件证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#暂存-commit-复用写集)。

`SQL-PIPE-CONCAT-PREDICATE` · **Gap**：固定 MO `pkg/sql/parsers/dialect/mysql/mysql_sql.y:343,12524–12534` 将 `||` 按 OR 优先级解析为 CONCAT；真实驱动证实结果为字符串，谓词按 `pkg/container/types/tools.go::ParseBool` 转换。固定 MO 的派生表、DML 子查询和 operator 原件分别 75/75、113/113、120/120；普通 `d1520fee…` 对应差异数为 2、3、22。共同目标是派生表及 DML 条件里的管道表达式、普通投影和预处理中的拼接结果。文本布尔转换、会话 `PIPES_AS_CONCAT` 和持久视图的旧版读取约束分别验收。[严格原件与真实客户端基线](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#管道拼接的严格原件基线)。六秒大写入及其他 operator 差异另计。

`BRANCH-DIFF-ORDINARY-COLUMN-INPUTS` · **Gap**：固定 MO `pkg/frontend/data_branch_privilege.go:205–224,460–479` 逐表检查 SELECT；同驱动 `target/mo-regression/data-branch-read-reference/mo-v{2,3,4}.log` 验证限定名、跨库同名、零授权和单边授权拒绝、双边授权及撤销，以及已开始事务拒绝。冻件 `d462cbb3…` 的普通列存非限定 DIFF 报 1235，限定名报 1064。`git4data` 原报告有 30 份首差是列存访问拒绝：25 份首差为 CREATE、5 份首差为 DIFF；另 11 份先失败在 V2 历史绑定。仅推进普通表的只读 DIFF，按原件逐句确认变化；CREATE、历史绑定和 `OUTPUT AS` 分开计数。

**列存 Data Branch CREATE 停点（待批准）：** 固定 MO 在同一事务创建目标和不可见保护快照并登记父子关系。现有 Rust 代码在同一主事务登记目标表、内部保护表和 `data_branches_v1` 边，复制路径仍使用旧行布局。建议先在合成空库验证同租户、普通有主键表，沿常规列存 CLONE 的数据复制 owner 复用同一源读视图；目标、内部保护副本及现有 ID 边用一个同步提交发布，保留源行、索引、权限与分支身份。优先沿用现有持久记录，不回填旧分支；如果旧 reader 无法安全校验有列存保护表的记录，先另交版本门与回退设计。先验证现有受保护对象拒绝、第二连接提交前后、目标独立修改、父表同名重建、失败三点与强杀重开，再跑原件。V2 快照绑定、历史账号恢复、无主键分支事件和写入导出各为独立授权边界。

## 固定版本公开契约清单（首组，分母未闭合）

以下清点以固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 为源。协议源锚点相对于 `pkg/frontend/mysql_cmd_executor.go`（`ExecRequest` 分派）或 `pkg/frontend/mysql_protocol.go`。候选源码边界为 `36af55c0…`；只有上节明确给出的冻结件实测可归属于 `abe85d38…`。表中引用 SQL 原文件的地方保留 SQL 文本命令和 MySQL 二进制命令的差别；缺 wire 原例的行为独立用真实客户端补测。

| 行为编号与契约 | 固定 MO 入口 | 候选负责模块、状态、证据／补测 |
| --- | --- | --- |
| `WIRE-QUERY-TEXT` 单条文本请求的结果与错误返回 | 执行器 `3573–3614` | Go 网关 `HandleQuery` 与 Rust 执行。当前候选有双实例精确写读证据；完整类型、失败和事务状态 `Unverified`，需同驱动记录响应及下一条查询。 |
| `WIRE-QUERY-MULTI` 多条 SQL 文本请求的结果顺序与中间错误 | 执行器 `mysql_cmd_executor.go:3376–3400,3421–3505,3573–3614` 先解析全请求，再逐语句鉴权、执行和响应；`session.go:1763–1773` 写下一结果位。 | Go `HandleQuery` 与 Rust SQL 入口，`Gap`。`target/mo-regression/wire-multi-contract/{mo,mors}.jsonl` 两端使用 PyMySQL：固定 MO 按序返回结果，第二句绑定错误只保留首句副作用，后续语法错误使整包未执行，显式事务每个结果带对应状态并可回滚；`f3f36ec9…` 对合法多句返回 1235，后续单句仍可用。固定 MO 在客户端未请求能力及 `COM_SET_OPTION(1)` 后仍执行文本多句；该边界另行确认。混合 USE、SET、SELECT 探针中参考第 4 句报 1105，保留为独立差异。`prepare/prepare_transaction.sql` 是单句预处理的守护；下一项用 Rust 解析整个请求、由 Go 按执行时的状态逐结果发送，保留二进制 PREPARE 的单句约束。 |
| `WIRE-SELECT-DATABASE` 协议选择数据库并改变随后解析的默认库 | 执行器 `3615–3624` | Go `UseDB`，`Unverified`；`database` 域 SQL `USE` 作为近邻。补 `mysql_select_db()` 的有效/缺失/无权数据库及拒绝后当前库。 |
| `WIRE-FIELD-LIST` 默认库前置与空列表响应 | `mysql_cmd_executor.go:732–805,813–824,3625–3634` 检查默认库，固定版本中表字段读取已停用；`authenticate.go:6368–6370` 无表级权限分派。 | `wire-field-list-probe/{mo,mors}.jsonl`：同驱动上固定 MO 无默认库返回 1046；选库后对现有表、通配符和缺表均返回空列表 EOF，自动提交/事务状态位分别为 2/3；`b5d3ca6f…` 均返回 1235。两边每个请求后均可继续查询。Go 网关 `Gap`；补普通租户、失败选库后状态及 `metadata` 域守护。 |
| `WIRE-PING` 返回带当前事务状态的成功包 | 执行器 `3635–3638` | Go 协议 `COM_PING`，`Unverified`；补空闲、事务中、事务结束的客户端状态位。 |
| `WIRE-QUIT` 关闭连接，回收事务和会话对象 | 执行器 `3571–3572` | Go 协议和会话退出，`Unverified`；用第二连接验主动关闭后的行锁及未提交行，再验重连和临时对象。 |
| `WIRE-PREPARE-METADATA` 服务端准备返回参数和列定义 | 执行器 `3640–3664`、协议 `WriteColumnDefBytes:3550` | Go `HandleStmtPrepare` 和 Rust 绑定，`Unverified`；`prepare` 域 SQL PREPARE 补共享绑定，真实驱动逐列核对 prepare 元数据和未知对象拒绝。 |
| `WIRE-PREPARED-EXECUTE` 绑定二进制参数并返回二进制结果 | 执行器 `3666–3682`、`parseStmtExecute:3749` | Go `HandleStmtExecute` 和 Rust，`Unverified`；真实驱动验证 NULL、类型变更、错误、执行前撤权与准备对象复用。 |
| `WIRE-PREPARED-SEND-LONG-DATA` 追加长参数并约束错误 | 执行器 `3684–3691` | Go `handleStmtSendLongData`，`Unverified`；真实驱动追加多片、空值、错误参数下标和执行后状态。 |
| `WIRE-PREPARED-RESET` 清除当前语句已积累的参数 | 执行器 `3715–3734` | Go `handleStmtReset`，`Unverified`；真实驱动追加长参后重置、重新绑定和未知语句编号。 |
| `WIRE-PREPARED-CLOSE` 释放已准备的句柄 | 执行器 `3693–3713` | Go `handleStmtClose`，`Unverified`；测试合法句柄释放、未知句柄响应和后续查询。 |
| `WIRE-SET-OPTION` 选项响应和连接能力位 | 执行器 `3736–3741`、`handleSetOption:4273` | Go 已实现；[既有 ADR](adr/0185-mysql-set-option.md)记录不同输入的真实探针。源中非法请求的分支与顶层回复分开核对；当前冻结件未复验，`Unverified`。 |
| `WIRE-UNSUPPORTED-COMMAND` 未分派命令错误码与连接复用 | 执行器 `3744–3746` | Go `HandleOtherCommand` 走不支持回复，`Unverified`；补同连接返回错误后 `PING`、边界协议状态。 |
| `WIRE-HANDSHAKE` 协议 4.1 协商、认证及 TLS 入口 | 协议 `HandleHandshake:1520`、`analyseHandshakeResponse41:1684` | Go 握手和授权。当前双实例覆盖隔离管理员登录和拒绝，`Unverified` 保留两租户、TLS 校验、交互位及插件降级分支；后续按每个分支另编号。 |

固定提交的 `cmd/mo-tool/main.go:18–22,35–39` 将四个辅助目录作为包导入，并注册 `debug`、`inspect`、`dashboard`、`object`、`ckp`；`mo-service` 单独启动。下列编号用于追踪，子命令参数和边界还需逐项拆分。反向核对的候选入口为 `cmd/mors/main.go::run` 的 `serve`、`ping`、`verify`、`version` 及 `cmd/mors-compare/main.go::run` 的双目标对照。`mors-compare` 作为候选侧对照工具登记；现有源码扫描尚未找到固定 MO 的同契约入口。

| 工具行为编号 | 固定 MO 源锚点与前提 | 候选关联与下一项 |
| --- | --- | --- |
| `TOOL-SERVE-LAUNCH` | `cmd/mo-service/main.go:65–70`：用 `cfg`/`launch` 选择配置，另有版本、后台、代理和处理器选项。 | 候选 `serve` 按 CLI 选择独立数据目录、端口、隔离和认证；`ping` 使用真实认证连接，`version` 返回内核身份。已有隔离启动证据；代理、待机、参数及退出差异待逐项取证，`Unverified`。 |
| `TOOL-DEBUG-GOROUTINE` | `cmd/mo-debug/goroutine.go:39–90`：交互读取 goroutine 转储，支持解析、筛选、排行、输出、计数、重置及分组。 | 候选无同名入口。先取一份合成转储，固定文件和环回来源及错误行为，再核对现有进程诊断能覆盖的契约，`Unverified`。 |
| `TOOL-INSPECT-CATALOG` | `cmd/mo-inspect/main.go:22–25` 委派至 `pkg/vm/engine/tae/rpc`；`inspect.go:71–122` 登记目录、对象和存储用量查询。 | 候选 CLI `verify --data` 是完整读取校验，和交互目录/用量输出分别验。先选同一合成表对照目录、对象和失败诊断，`Unverified`。 |
| `TOOL-INSPECT-CONTROL` | `pkg/vm/engine/tae/rpc/inspect.go:71–122` 登记合并策略、检查点忽略、修剪、transfer、GC、数据导出/应用及 manifest。 | 每个会改变引擎状态的命令先确定授权、隔离范围和回滚；从只读策略状态与 manifest 取证起，`Unverified`。 |
| `TOOL-DASHBOARD-LIFECYCLE` | `cmd/mo-dashboard/main.go:58,131,212,295,325,405–424`：Grafana 建立、列举、按目录或仪表板删除；依赖模式和数据源。 | 需要获准隔离 Grafana 与 Prometheus；先记录只读清单和失败诊断，`Unverified`。 |
| `TOOL-OBJECT-OFFLINE` | `cmd/mo-object-tool/{object,info,view}.go`：本地 MO 对象文件摘要与数据读取。 | 候选 `verify` 可作为完整性对照入口；补固定 MO 生成的合成对象、正常和截断文件，记录格式差异和诊断，`Unverified`。 |
| `TOOL-CHECKPOINT-OFFLINE` | `cmd/mo-object-tool/ckp/checkpoint.go:28–44,98–139`：从目录读检查点信息/内容。 | 区分检查点读取和真实恢复；需要固定 MO 生成的独立合成检查点及候选恢复对照，`Unverified`。 |

固定 `README.md:66–108,246–276,282–337` 的公开文档另外引出以下行为。当前表登记可定位的入口和验证缺口；每组仍需按参数、失败与场景拆分，签收前清点全部文档和源码反向映射。

| 行为编号 | 固定版本入口、场景与参考前提 | 候选状态与取证任务 |
| --- | --- | --- |
| `DEPLOY-PROXY-MULTI-CN` | `README.md:284–300`、`etc/DEV_README.md:258–320`、`etc/launch-with-proxy/`：代理接入多个计算节点并可单独重启节点。 | 候选架构第 9 节记录单实例边界，**Gap**；先冻结固定 MO 的代理与多节点模式，验证节点重启时会话、提交结果及旧节点隔离。候选多节点实现和目标环境均待补。 |
| `DEPLOY-OBJECT-STORAGE-MODES` | `etc/DEV_README.md:96–244` 提供文件与 MinIO 两种部署，`etc/launch-hdfs/` 提供 HDFS 配置种子。 | **Unverified**；按实际启用配置分别对照启动、配置错误、外部存储断开与重连。候选本地 RocksDB 启动只提供本地模式证据。 |
| `SDK-PY-SYNC-ASYNC` | `README.md:329–337`，`clients/python/pyproject.toml:5–8,32–40`：固定树含 `matrixone-python-sdk` 0.1.16 的同步/异步驱动。 | **Unverified**；冻结客户端包与实际依赖，在同一驱动测试事务、绑定及向量、全文、历史、账号，覆盖同步与异步生命周期。直接 PyMySQL 探针只覆盖驱动的独立子项。 |
| `SDK-PY-ORM-DIAG` | `clients/python/pyproject.toml:81–85` 注册 `mo-diag` 和 SQLAlchemy `matrixone` 方言。 | **Unverified**；按子命令和方言入口对账，验证真实反射、参数、类型和诊断命令的输出及退出码。外部框架教程按实际版本另立探针。 |
| `TOOL-MO-CTL-STANDALONE` | `README.md:302–306` 引用独立仓库的部署、升级、备份与健康检查入口。 | **Unverified**；先固定对应的工具版本并核对候选 `serve`、`ping` 或缺失入口，再在获准隔离环境演练生命周期。SQL `mo_ctl` 是另一条公开路径。 |
| `OPS-BACKUP-RESTORE` | `pkg/frontend/backup.go:26–42` 经共享存储调用 `pkg/backup.Backup`。 | **Unverified**；核对原始 SQL、后端和恢复工具；在隔离目标验证并发写一致点、真实恢复和失败清理。命名快照恢复的现有证据保留在独立项。 |
| `OPS-CDC-TASK-RESUME` | `pkg/frontend/cdc_handle.go:43–78` 分派创建、暂停、恢复、重启、删除与查看；`pkg/cdc` 负责读取与投递。 | **Unverified**；先拆分权限、状态转换与恢复位点，补获准的合成源/订阅端，验证断线重放、顺序与重复约束。Publication/subscription 原件不能单独签收 CDC。 |

远程仪表板、闭源、云控制面和多节点仍待固定契约与获准独立环境。`target/mo-regression/public-contract-inventory/source-seeds.tsv` 从固定提交的 `gSysVarsDefs` 和四个函数列表导出 371 个变量注册位置和 469 个函数注册位置（SHA-256 `7c24a201e5ee1081392f1f04ab0a4d216db9f6c50d1cc1904303cc0dba4d186d`）。下一步逐项核对可达性、别名、重载、作用域及官方原文件；注册表包括内部和测试入口，也有辅助函数生成的重载。工具入口和源码登记数均为查漏进度，双向分母和未映射总数待定。

`target/mo-regression/public-contract-inventory/case-to-ledger-first-pass/` 将 72 域的全部 1,009 对原件及摘要归到指南的八个负责组，正反两份 TSV 保留逐文件编号线索。机械提取在现有编号行中找到 8 份原件、9 个行为编号的 11 条显式关联；另有 1,001 份在这次提取中无显式关联。该数只描述提取范围，后续还须核对已有专题记录，以及每份原件实际覆盖的语句与行为。其中 `prepare/prepare_transaction.sql` 是文本多语句的独立近邻；索引引用需要人工确认后方可计入分母。

`target/mo-regression/public-contract-inventory/merged-reviewed-links-v9/` 汇总 20 组人工关联。正反输入逐组相等，范围对齐正式 `inventory.json` 的 1,009 对原件；292 对已有人工关联的文件均用固定 MO Git 内容核对 SQL、预期的 SHA-256 和行号。合计 859 条文件行段到行为关联、626 个关联行为编号。`summary.json` 记录输入与输出摘要，`pending-files.tsv` 列 717 份尚无人工关联的原件。292 份仍须查漏；本次更新只补覆盖索引。

`merged-reviewed-links-v10/` 补 `GROUP_CONCAT` 与 `COALESCE` 四份函数原件的 33 条关联，覆盖内部排序、DISTINCT、空输入、类型合并、视图和 JOIN。正反索引覆盖 296 份、892 条关联、655 个行为编号；当时余 713 份缺人工关联。此数描述原件映射进度，已关联条目还需查漏及同交付件验证。

`merged-reviewed-links-v11/` 增补三份 `git4data/clone/` 原件的 17 条关联，区分快照时点与现态克隆行值、隐藏主键与自增键值、表/库克隆的提交和回滚、故障拒绝后保留源表。`clone_autoincrement_col.sql` 对比键值，目标表插入时的自增分配另需探针。固定 `pkg/frontend/clone.go:160,298,308` 提供表、故障点和库入口。`clone-transaction-file-review/` 保存原件及预期哈希、行号和正反索引；现共 299 份、909 条关联、669 个行为编号，710 份待关联。三份在 `24e58e0b…` 的正式回放仍有差异，这次盘点不提升能力验收状态。

`merged-reviewed-links-v12/` 继续核对 `clone_privilege.sql`、`snapshot_mismatch.sql` 与 `clone_dup.sql`：系统库作为源或目标时区分系统账号与普通租户；按集群、账号、库、表校验快照出处；双连接验证源表并发 UPDATE 无重复主键与克隆事务提交。`clone_dup.sql` 未读回目标，所以目标克隆的行集仍需独立证据。固定实现锚点为 `pkg/sql/plan/build_table_clone.go:191–234,263–285` 和 `pkg/frontend/clone.go:203–217,252–279`。`clone-scope-concurrency-file-review/` 保存原件和预期哈希、14 条双向关联；累计 302 份原件、923 条关联、683 个行为编号，707 份待关联。三份正式匹配/差异分别为 15/14、20/5、11/1，能力分母仍待闭合。

`view-file-review/` 新增 10 对原件的 87 条关联。分开跟踪 `ALTER VIEW` 的同库及跨库引用循环、替换失败后的原定义、多列元数据、视图作为读来源与写入目标、派生表、三种子查询和 `mo_sessions`／`mo_transactions` 等管理表函数。建、删、改定义的固定计划入口为 `pkg/sql/plan/build_ddl.go:377,4046,4372`。`view/view-from-subquery.sql:101–103,111–113` 单列持久视图里的管道谓词；普通查询复验只覆盖同语法的非持久路径。下一项追踪定义持久化与依赖联动、会话授权以及管理函数的实际入口，补原始回放与重开对照。

`secondary-index-file-review/` 的 57 条关联覆盖七对 `ddl` 原件。区分普通和唯一索引的建表、回填、NULL 与重复键、删除和主键改写、`SHOW` 和两种目录投影，以及 `MASTER` 的类型限制和查询形状。`ddl/create_index.sql:142–146` 另关联通过目录名读内部索引的行为，仍受其授权停点约束。`ddl/secondary_index_insert.sql:68–80` 同时关联大索引写入及 FLUSH；下一项补同件原文件和适用的写入、目录、权限及故障证据。

`subquery-file-review/` 的 64 条正反关联覆盖四对原件，区分派生表、ANY/ALL、EXISTS、IN 的输入形状、三值逻辑、相关层级、查询阶段及官方忽略。`subquery-with-in.sql:1117–1124` 分别关联大索引写入和更新后读回，第 1123 行的六秒异常归写入机制；第 1186 行的 FLUSH 也有单独关联。固定 `pkg/sql/plan/base_binder.go::baseBindSubquery` 与 `flatten_subquery.go::flattenSubquery` 分别提供绑定和重写入口。`update-statement-fixed-mo-{from,any,exists,in}/summary.json` 的严格原件均退出 0，分别是 75、271、235、714 匹配；上游对应忽略 0、3、14、21 条，均无差异或异常。同一普通 `4071ee13…` 的四份报告为派生表 73 匹配／2 差异、ANY 245／26（3 忽略）、EXISTS 233／2（14 忽略）、IN 713／0（21 忽略、1 异常）。派生表两处首差都在 `||` 的绑定；固定 grammar 把它解析为与 OR 同优先级的 CONCAT，真实客户端确认结果及文本条件转换。ANY 首差第 67 行行值宽度；EXISTS 首差第 210 行 HAVING 外层引用，另一处为 DECIMAL 乘 EXISTS。下一步按这些独立机制复验并补验官方忽略所涉行为；原件关联仅作覆盖索引。

`auto-increment-file-review/` 新增 83 条关联，覆盖两个 `auto_increment/` 原件。固定 `pkg/incrservice/{service,table_cache,column_cache}.go` 及 `pkg/sql/colexec/preinsert/preinsert.go:395–457` 分开追踪分配、显式值推进、列与表隔离、初始化和 `LAST_INSERT_ID()`；临时表、类型边界、拒绝和装载单列。普通 `7d6bdf42…` 正式结果依次为 321/321 与 278 匹配、8 差异、0 异常。`row-publication-suite-002/error.txt` 的可见差异分为低于 `BIGINT` 最小值（两处）、CSV 第 4 行列数（两处）、`AUTO_INCREMENT` 与 `DEFAULT` 组合拒绝（四处）。`target/mo-regression/auto-increment-ddl-reference/{mo,mors}.{log,exit}` 的六秒客户端对照确认：固定 MO 对原第 367–370 行及可空自增列的 `DEFAULT NULL` 都拒绝 20301，旧件分别报 1235 和接受。两边都保留其他列的算术默认值、自增和准确读回 `(3,1)`。显式 NOT NULL、主键隐含 NOT NULL、无效转换的拒绝优先级须按原探针分开验证。下一项修共同 DDL 默认值绑定的显式声明识别，再分别处理整数转换和 CSV 行宽；已有序列、持久记录与业务数据保持。

`system-tables-file-review/` 新增 44 条关联，覆盖 `database/system_table.sql`、`mo_cloud/information_schema.sql`、`log/show_table.sql` 和 `snapshot/snapshot_restore_system_table.sql`。区分 `information_schema` 与 `mysql` 的查询形状、系统/指标表的 `SHOW CREATE TABLE`，以及 UDF、阶段、存储过程、用户与角色授权、集群表的历史恢复；注释和已知缺陷块单列。固定 `pkg/util/sysview/predefined.go` 与 `pkg/frontend/system_initialize.go` 提供系统目录定义和初始化锚点。同一较早的 `7d6bdf42…` 正式报告依次记录 40 匹配/1 忽略、7 匹配/1 差异、3 差异、365 异常；恢复文件位于已证实发生连接熔断的 `snapshot` 域，单列该文件不构成产品恢复失败的独立证据。查询成功、列元数据、填充状态和租户/角色可见性应分别取证；恢复与认证字段继续遵守授权边界。下一批核对这些入口与现有目录投影的缺列、权限及客户端差异。

`CATALOG-INFORMATION-TABLE-CONSTRAINTS` · **Implemented，完整契约仍有缺口**：`target/mo-regression/table-constraints-reference/{mo,mors}-v{2,3}.{log,exit}` 使用固定 MO 与普通 `4373b74f…`。固定 `pkg/util/sysview/predefined.go:525–533` 按 `mo_indexes` 的每条索引列记录输出约束；复合主键、复合唯一键和普通索引隐含的主键别名均保留行数。10 条合成表结果在普通角色授权前、授权后和撤权后一致；普通角色直读 `mo_indexes` 或基表数据仍报 20101。写者私有新增索引增加两行，外部连接和回滚后保持 10 行；第二租户同名表只显示自己的两行。旧件的公开投影执行报 1235，底层合成索引行数已一致。普通 `d462cbb3…` 从同一事务视图复用索引列枚举；两轮真实客户端结果一致，直接前件的十个 1235 场景恢复为与固定 MO 相同的行及已比较元数据。`mo_cloud/information_schema.sql:54` 严格通过（整份 8/8），`database/system_table.sql` 40 匹配、1 官方忽略，`metadata` 34/34。`table/system_table_cases.sql:89` 由 1235 变为可读的计数差异（0 对 134），原 52 条通过均保留。详见[批次证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#只读表约束目录)。固定 MO 正式 `table-constraints-fixed-mo-original` 8/8、`table-constraints-fixed-mo-metadata` 34/34，均退出 0。固定 MO 全库另有系统索引行（`mo_catalog` 97、`mo_debug` 4、`mo_task` 4、`mysql` 29），旧件底层仅 `mo_catalog` 10；`SHOW COLUMNS` 宽度与可空性、星号列名大小写也有差异。目录行批次单独评估；既有持久视图对源类型和列名的重绑保护保持。

`partition-file-review/` 新增 63 条关联，覆盖 `ddl` 中 `alter_table_add_partition`、`hash_key_partition`、`partition`、`partition2`、`partition_metadata`、`partition_prune` 六份原件。全部第 1 行均为 `@skip:issue#16438`；建立索引后仍属正式套件上游忽略，专项待验。固定 MO `pkg/sql/plan/build_ddl.go` 的分区 DDL、`pkg/partitionservice` 的路由与目录、`pkg/partitionprune` 的谓词裁剪分别归账。映射拆出 KEY、HASH、LINEAR HASH、RANGE/LIST 表达式与列元组，分区命名和数量、唯一键与类型拒绝，以及 `ADD PARTITION`、目录、搬键、事务可见性和回滚。裁剪原件仅比较行集，另需计划或扫描证据证明实际读取了哪些分区。`%!%…` 内部分区名读回属于测试诊断入口，公开性和授权须另核。持久分区定义继续等批准。

### 2026-12-11 普通现态 DIFF 后的优先级

同一普通件 `7837c588…` 的[正式 72 域证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#普通现态-data-branch-diff)确认七条 DIFF 断言改善。正式仍有 239 份零比较。已识别的最大待批组为快照历史账号恢复 68 份；受阻的 DML 49、悲观事务 42、乐观事务 22、optimizer 21 不合并计算。正式日志中，DML 和乐观事务分别有多轮自读写入超过 6 秒，optimizer 含百万行写入和独立查询差异；悲观事务是前序 DDL 事务限制、后继 `BEGIN` 六秒和指定不存在的数据库重连连锁失败，留待同件隔离区分。批量列块发布和快照身份的既有审批停点继续有效。

正式诊断 `function is not implemented` 涉及多种函数。按实际 SQL 提取可复核候选，`ST_GeomFromText` 出现在 22 份、SLEEP 出现在 13 份，记录于 `target/mo-regression/data-branch-direct-metadata/read-function-priority-candidates.json`。这些计数包括复合表达式和级联；按单因逐条核对后才计为产品改善。

`SLEEP-CLIENT-TIMEOUT` · **Gate blocker**：固定 MO 同版隔离实例用原测试器和 6,000 ms JDBC 回放 `statement_query_type/statement_query_type_3.sql:87`，`SELECT sleep(15)` 已实测报读超时（`target/mo-regression/sleep-fixed-mo-query-type-3/{summary.json,error.txt,tester.log}`），专用的 `function/func_sleep.sql` 在同一参考通过 64/64。保留第 87 行及预期 `0`。`target/mo-regression/pessimistic-sleep-reference-v2/mo.jsonl` 用同一固定 MO、隔离实例和六秒 PyMySQL 读时限，单独执行悲观域的 `fulltext/fulltext_async.sql:23`、`vector/vector_hnsw_async.sql:27`、`vector/vector_ivf_async.sql:51` 原句，20、15、60 秒睡眠分别在 6.002、6.004、6.002 秒报 2013；每条异常后新连接均通过 `SELECT 1`，探针退出 0。此处是原语句隔离诊断，整文件由正式 JDBC 回放判定。在保留六秒读时限时，长睡眠的自然完成与零超时签收条件冲突；需要验收规则的明确处理决定。独立的向量写入及事务等待继续验证。

`FUNCTION-DOMAIN-COVERAGE` · **Gate blocker**：普通件 `be979b34…` 的正式 72 域出现第五个超时域。`func_sleep.sql` 单件固定 MO 和 mors 均严格通过 64/64，分别耗时 29.858、29.639 秒；同件正式汇总在函数域后部达到 90 秒时限，交付报告缺 229 份原先有比较的文件，其中 96 份原先通过。同件保留顺序、原件与比较规则独占回放 87.558 秒，恢复全部 229 份原比较、96 份原通过；退出 1 保留既有差异和 1 异常。统计聚合候选 `0e12f918…` 在正式 72 域按现有 `--jobs 1` 串行复验，89.088 秒收齐函数域 231 份报告，恢复 229 份比较和 96 份历史通过。距 90 秒预算不足一秒，仍有大写入超时一处；独占结果独立保留。正式 72 域的 17 个新匹配源位置与这批缺失覆盖分开归因；见 [SLEEP 的固定 MO 对照](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#sleep-的固定-mo-对照)。

`JSON-RESULT-WIRE` · **Gap**：统计候选的正式原件有 5 份、51 个仅 JDBC JSON 宽度不同的断言。固定 MO `pkg/defines/type.go::MysqlType.GetLength` 与 `target/mo-regression/json-width-expressions-reference/{mo,mors}-v2.jsonl` 的真实 MySQL 字段包均证实构造表达式及 JSON 列的宽度是 `4294967295`，固定 MO 使用同版 JDBC、原件和六秒时限通过 `func_json_array.sql` 46/46、`func_json_object.sql` 42/42，预期中的 `2147483647` 在参考上可满足。两个普通件的 JSON 构造值一致；固定 MO 对合成 JSON 字段用字符集 63，候选用 33。直接 JSON 列两端均为 63；JSON 提取和 `->>` 还有独立的类型、列名差异。普通冻件 `d1398148…` 已通过文本、预处理、二进制结果和五份原件的定向审计，确认 51 处只涉及构造字段宽度的断言恢复，线协议宽度、原预期和比较规则保持。正式与整仓证据另见[候选记录](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#json-构造字段字符集)。

`SQL-EXECUTABLE-COMMENTS` · **Gap**：正式统计候选的四份首差为 `ddl/mysql_ddl_1.sql:5`、`ddl/mysql_ddl_3.sql:11`、`ddl/mysql_ddl_4.sql:8` 和 `table/create_pub_table.sql:5`；另外两份同报「只能有一条 SQL」的原件实际是文本多语句。`target/mo-regression/executable-comment-reference/` 的 16 项真实客户端对照证实，固定 MO 的 `scanner.go::readVersion` 消费恰好五位可选版本号，不按当前版本跳过；它执行注释正文并保留原有语法检查。旧 mors 对独立注释常报 1235，对 `SELECT 1 /*!40000 + 1 */ AS n` 则忽略正文返回 1，固定 MO 返回 2。普通字符串中的同样字符和报错后的连接均保持可用。真实 `COM_STMT_PREPARE` 的对照另见 `prepare-{mo,mors}.jsonl`：固定 MO 在正文中的 `?` 返回一参数、一结果列，空正文与两句正文分别报 1064、20105。正文起始的 `--` 会吞掉该行剩余 SQL；尾部缺 `*/` 时参考仍可接受正文，该边界须先核查安全拒绝与完整语句规则。同一统计冻件的普通服务红测 `gateway-red.log` 在内联正文断言得到 1、期望 2。四份隔离官方前件 `executable-comment-before-*` 分别为 26/17/3/0、15/19/0/0、8/14/3/0、15/5/0/0（匹配/差异/忽略/异常）；均用原件、严格元数据和六秒 JDBC，保留独立报告。下一步复用同一词法结果供普通执行、预处理和 LOAD LOCAL 协商，补权限、长度及空语句守护，再复跑四份原件；真正多语句的契约单列。

普通 `c6a502c4…` 已通过真实网关、11 个固定原件位置及整仓检查；函数域串行 90 秒仍超时，已单列记录，稍宽域预算诊断确认 96 份原通过。随后 `09ee6a39…` 的活跃查询 `SQL_NO_CACHE` 通过四项真实网关回归、`tenxcloudtest.sql` 6/6 和 `NoReservedKeyword.sql` 55/55。持久定义、权限语句及嵌套词法边界保留 Gap。见[候选证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#可执行版本注释)。

`public-contract-inventory/{select-options-file-review,merged-reviewed-links-v26}/` 将 `tenxcloudtest.sql:7` 和 `NoReservedKeyword.sql:65` 的实际修饰与引用行为分别关联到固定 Git 原件、同名预期和 MO 文法。v26 累计 **416/1,009 份、1,494 条关联、1,106 个行为编号**，593 份仍待关联；审计退出 0，登记本身不增加认证计数。

`public-contract-inventory/{executable-comment-file-review,merged-reviewed-links-v23}/` 为这四份固定 Git 原件新增 17 条双向关联，拆开空正文、完整语句、内联修饰、会话设置、视图、分区和相邻注释。v23 累计 **407/1,009 份、1,441 条关联、1,072 个行为编号**，602 份原件仍待关联；审计退出 0，本轮仅识别覆盖。

`JSON-PATH-MUTATION` · **Gap**：统计候选四份正式首差为 `function/func_json_{insert,replace,set}.sql:1` 与 `tenxcloud_xx/json_test.sql:30`。`target/mo-regression/json-mutator-reference/{mo,mors}.jsonl` 的 35 项六秒真实客户端对照中，候选对 34 项修改调用均报 1235，连接继续可用。固定 MO 经 `func_builtin_json.go::buildJsonFunction` 验证所有路径及转换值，再由 `bytejson.go::Modify` 按输入次序应用 INSERT、REPLACE、SET。参考实测区分已有项与缺失项、缺父或父为 NULL 时保持旧值、越界下标只追加一项、`last`、带引号的键、JSON 文档内的 NULL 与 SQL NULL，以及 JSON 外观的文本仍是字符串。保留参数个数及 wildcard 的 20203；`json-mutator-write-reference/mo.jsonl` 进一步核对：固定 MO 在真实双连接中，语句先保留正常的私有写入，再在第二行遇 wildcard 时返回 20203；失败语句的首行没有发布，既有私有写入可回读，回滚恢复旧值，自动提交后外部连接准确读到新值。另证实 `$[last-1]`、空数组 `last`、低于零的相对下标、对象 `[0]` 自身寻址，以及按路径顺序在 SQL NULL 与 wildcard 错误之间短路。固定 MO 允许数值文档隐式输入，DECIMAL 值保留小数末尾零；Rust 现有 `serde_json::Value` 默认经过浮点表示，精确数值需要另证。本证据仅校验参考，候选实现和持久视图仍待验证。

`public-contract-inventory/{json-mutator-file-review,merged-reviewed-links-v24}/` 核对四份固定 Git 原件及预期，新增 19 条双向断言关联；v24 累计 **411/1,009 份、1,460 条关联、1,081 个行为编号**，598 份原件仍待关联；审计退出 0，认证计数保持。

`WINDOW-RANKING` · **Gap**：固定 MO 的 `pkg/sql/colexec/window/window.go::processFunc` 提供分区及并列组边界，`pkg/sql/colexec/aggexec/window.go` 计算排名、比例与分桶。`target/mo-regression/window-ranking-reference/` 的六秒真实客户端结果区分并列、NULL、无排序、单行及空输入；排名和分桶返回可空标志的 BIGINT，两种比例返回可空标志的 DOUBLE。NTILE 的桶数均分后把余数放在开头；负数、零和非整数分别验证了 20101 诊断。固定 MO 接受显式帧的排名查询，也接受持久排名视图；分区动态桶数表现受执行批次内的参数索引影响。这三项单独保留。普通冻件的真实网关红测 `gateway-red.log` 在首条排名查询报 1235，未计产品改善。

`public-contract-inventory/{window-ranking-file-review,merged-reviewed-links-v25}/` 新增 32 条双向关联，核对 `function/func_{cume_dist,ntile,percent_rank}.sql` 和 `window/window.sql` 四对原件与预期。v25 累计 **414/1,009 份、1,492 条关联、1,104 个行为编号**，595 份仍待关联。对应审计退出 0，产品认证计数保持。

`AGG-STATS` · **Implemented（部分）**：普通件 `0e12f918…` 支持普通分组及全局总体/样本方差和标准差；固定 MO 真实对照 19/19，十份隔离原件确认 189 个源位置改善，`func_aggr_sample.sql` 严格 9/9。正式 72 域相对 07:32 保留 212 份原通过、首次正式比较 0，累计 216 份通过，239 份零比较与四个超时域保持。统计聚合正式确认 9 份原件的 146 个源位置改善，覆盖恢复与继承修复另计。窗口、持久视图、角色改写、BIT 和 DECIMAL256 单列。见[冻件记录](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#分组方差与标准差)。

`AGG-STATS` / `AGG-BITWISE` · **原差异与剩余 Gap**：最新正式 `function-families-priority.json` 将统计聚合和位聚合分别关联至 10 份/158 个位置和 7 份/92 个位置。该排序包含达到域时限前的 tester 诊断，只说明同语句遇到未实现函数或修饰符。固定 MO 的独立 `statistical-aggregate-reference-v2` 验证总体和样本的空组、单值、去重、BIT、DECIMAL 返回精度、标量包装和窗口；两端数值表均建表插入成功，mors 在全局聚合报 1235、分组绑定报 20302。`BIT(8)` 建表拒绝单列为持久类型缺口。`bitwise-aggregate-reference` 验证 NULL、无符号位模式、二进制值、参数类型及诊断。固定参考 `bitwise-width-reference/mo-v2.jsonl` 补验等长 BINARY/VARBINARY 的原始字节、三种变长不等长操作均报 20101、BLOB 和十六进制字面量报 20203。三种 DISTINCT 的固定诊断存在分支：AND/OR 报 20101，XOR 报 1064；窗口仍为独立边界。`public-contract-inventory/aggregate-family-file-review/` 为 17 份原件补 73 条映射；v20 累计 **381/1,009 份、1,342 条关联、991 个行为编号**，628 份待关联；输入对固定 Git 的审计退出 0。

**GEOMETRY / GEOMETRY32 持久方案（待批准，尚未实施）。** 固定 MO `pkg/container/types/types.go:79–82` 将两者定义为独立类型，以 float64 / float32 表示 WKB 坐标；`func_unary.go:984–1019` 解析 WKT 及 SRID。固定 `sleep-geometry-reference/mo.jsonl` 用六秒客户端验证直接字段为 MySQL 类型 255，文本显示 `POINT(1 2)`、SRID 4326、标准 WKB、空几何、NULL 与非法输入分别可区分。建议统一语句内几何表示、有限解码与 SRID 校验，然后单独定义列类型及版本化行/列编码；旧库和旧快照保持可读，旧读者遇到新格式明确拒绝，首个新编码与目录在现有同步事务中原子发布，不执行已有数据回填。实施前评估快照恢复、复制/导出及旧读者。验收需覆盖两种精度、大小和取消边界、非法 SRID/形态、写入回滚、重开、进程强杀、跨租户权限、旧库和旧快照读回，并回放原件。审批等待期间继续独立只读机制。

### 连接与会话组原件首轮人工审阅

下表编号用于定位可区分的对外行为，均待逐项验证；涉及日志落盘、全局变量持久设置或既有数据的实施仍遵守授权停点。首轮审阅覆盖该组 7 域全部 32 对原件，各自已有至少一条边，合计 22 个行为编号、27 条直接断言和 6 条生产端关系。完整行号及正反向关系见 `target/mo-regression/public-contract-inventory/session-file-review/`；`audit.py` 从固定提交复核原件与预期摘要。文件已有映射只表示找到首组行为，该组全部语句与其他公开入口仍待核查，这些关系不提升 `Verified` 数。日志生产端的文件只登记产生该行为的输入，读取 `statement_info` 的文件另登记断言。SQL PREPARE 与二进制协议各有独立入口和证据。

| 行为编号 | 固定 MO 入口与可观察结果 | 候选负责模块和待验场景 |
| --- | --- | --- |
| `SQL-PREPARE-REBIND` | `pkg/frontend/mysql_cmd_executor.go:1274–1333`、`session.go:1142–1185`：命名 SQL 准备、重新绑定变量和释放句柄。 | Rust `engine/session_prepare.rs`；验证重绑不同值、撤权后重用、释放后再次执行。 |
| `SQL-PREPARE-PARAM-TYPE` | `mysql_cmd_executor.go:1334–1384`、`util.go:896`：参数与准备计划合成执行请求。 | Rust 同一绑定入口；逐类型验有符号、无符号、时间及 NULL 的读回与元数据。 |
| `SQL-PREPARE-INSERT-AUTOID` | `util.go:896` → `pkg/sql/plan/build_dml_util.go:148`：带参数及空值列表的预编译 INSERT 走写入计划。 | Rust SQL 准备与自增分配；验显式值、默认值、分配与回滚后的序号。 |
| `SQL-PREPARE-PATTERN` | `mysql_cmd_executor.go:1309–1333` 解析字符串中的 LIKE 表达式。 | Rust SQL 解析与模式计算；验反斜杠、百分号与 SQL 模式。 |
| `SQL-PREPARE-TXN-DML` | `util.go:896`、`mysql_cmd_executor.go:2867–2887,3468–3501`：准备语句和普通语句复用当前事务。 | Rust 会话；验自动提交开关、两连接可见性、提交与回滚。DDL 限制见 `DDL-IN-WRITE-TRANSACTION`。 |
| `VAR-SELECT-LIMIT` | `pkg/frontend/variables.go:1377–1384`：无符号会话变量与 DEFAULT 恢复。 | Rust 查询默认行限与会话；验读值、实际截断及事务内重置。 |
| `VAR-IDENTIFIER-CASE` | `variables.go:1297–1304`、`mysql_cmd_executor.go:2496–2505`：取 `lower_case_table_names` 参与解析。 | Rust 关系名称解析；验同租户和新连接、库表列的不同大小写规则。 |
| `VAR-PACKET-LIMIT` | `mysql_cmd_executor.go:825–975,1024–1162`：表达式设置 `max_allowed_packet`，SHOW 读会话值。 | Go 包限制与 Rust 会话；分别验转换、拒绝、超过限制的真实包和连接状态。 |
| `VAR-TRANSACTION-CHARACTERISTICS` | `mysql_cmd_executor.go:2867–2887` 的事务执行入口；`set/set_transaction.sql:2–5` 提供 GLOBAL、SESSION 与组合设置反例。 | Rust 会话隔离和读写模式；验作用域、多个特征的顺序及实际可见性。 |
| `VAR-PREPARED-EVALUATION` | `variables.go:1240–1247`、`mysql_cmd_executor.go:277–285`：读取会话 SQL 模式并刷新准备执行进程设置。 | Rust 变量求值、远端或本地执行、准备重绑；分别验普通、聚合、锁定读和模式切换。 |
| `VAR-TIMEOUT-DEFAULTS` | `variables.go:1289–1336`、`mysql_cmd_executor.go:825–975`：DEFAULT 与超时作用域。 | Go 连接期限和 Rust 会话；分别验空闲、读写超时与新连接默认值。 |
| `VAR-TENANT-MAX-CONNECTIONS` | `variables.go:2331–2338`、`session.go:1680–1722`：账号全局值和会话读取。 | Go 接入、Rust 账号变量；先区分显示值、实际连接限额与跨租户隔离。 |
| `VAR-TENANT-GLOBALS` | `session.go:275,1680–1722`：连接从账号范围初始化全局变量。 | Rust 会话及账号配置；验时区、SQL 模式、自动提交和权限缓存各自的生效点。 |
| `VAR-SESSION-RAND-SEED` | `variables.go:2827–2834`：INT 种子声明；SET/SHOW 同会话。 | Rust 会话；先验同账号两连接隔离、作用域拒绝和 RAND 消费者。 |
| `LOG-STATEMENT-SOURCE` | `pkg/frontend/util.go:1401–1443` → `mysql_cmd_executor.go:249`：SQL 注释来源进入语句记录。 | Go 会话和日志目录；逐类验来源、终态、租户及语句文本。 |
| `LOG-STATEMENT-QUERY-TYPE` | `mysql_cmd_executor.go:183,249–252`：将 AST 查询类别写入语句记录。 | Go 会话和日志目录；验普通、带来源标记、准备语句和执行语句的分类。 |
| `LOG-STATEMENT-ERROR-AGG` | `pkg/util/trace/impl/motrace/report_statement.go:122,522,684` 附近的聚合和导出路径。 | Go 日志目录；验相同错误汇总、不同错误分离及账号过滤。 |
| `LOG-STATEMENT-STATUS` | `mysql_cmd_executor.go:183–252,3383–3393`：记录已解析与解析失败语句。 | Go 会话和日志目录；验成功、解析错误、运行错误及连接主机字段。 |
| `LOG-STATEMENT-TCP-COUNT` | `pkg/frontend/session.go:517–529` → `report_statement.go:695–698`：发送包计数进入统计数组。 | Go 线包和日志目录；验配置开关及文本、INSERT、普通和本地文件路径。 |
| `LOG-STATEMENT-DB-AGG` | `mysql_cmd_executor.go:183–252`、`report_statement.go:122,522` 附近的会话来源及聚合导出。 | Go 日志目录；验 USE 后的库、LIMIT 0 和聚合计数。 |
| `LOG-STATEMENT-RESULT-COUNT` | `report_statement.go:522,684`：发送行数写入持久日志行。 | Go 结果和日志目录；验查询、LIMIT、修改和失败各自的记录数。 |

系统变量清点已从注册名推进到固定源字段：`target/mo-regression/public-contract-inventory/variable-definition-audit.tsv`（SHA-256 `79d384ba17c94416216026e57c5436eda3d2e1afee09addab7849feee521199e`）逐个记录作用域、动态设置、`SET_VAR` 提示、类型、默认值及会话更新回调。371 条声明分为 174 条全局、165 条双作用域和 32 条会话。`system_variable`、`set`、`prepare` 三域的原件文本提供 27 个变量的候选锚点；344 条需扩大查找或补探针。此清点仍是入口证据：别名、内建测试变量、生效点、拒绝语义及端到端证据需逐项裁定。

`security-system-variable-file-review/` 中新增编号先记 **Unverified**。下表的变量展示、值设置和实际消费者分别取证；源码位置相对于固定 MO。

| 行为编号 | 原件断言与源码入口 | 下一项 |
| --- | --- | --- |
| `VAR-SERVER-ID-READ`、`VAR-INIT-CONNECT-SHOW`、`VAR-SYSTEM-TIME-ZONE-SHOW` | `system_variables.sql:14–17,33–34,73–74`；`pkg/frontend/variables.go:974,1086,1281,1313`。`server_id` 的 SHOW 被上游忽略，`@@server_id` 有比较。 | 用固定客户端补忽略处，核对当前服务标识、`init_connect` 的展示与连接执行、目录过滤及系统时区的真实值。 |
| `VAR-AUTO-INCREMENT-INCREMENT`、`VAR-CHARSET-DEFAULTS`、`VAR-SQL-MODE-READ-WRITE` | 原件 `:22–30,190–196,207–214`；`variables.go:1158,1182,1240,1265`。 | 分别验表达式设置、会话 `DEFAULT` 和新连接继承；实际行号增长、字符转换和 SQL 模式消费者另验。 |
| `VAR-LONG-QUERY-TIME-DEFAULT`、`VAR-PROFILING-VARIABLES`、`VAR-OPTIMIZER-SWITCH` | 原件 `:217–220,231–253`；`variables.go:1345,2291,3939,3947`。 | 验类型、作用域、重置及错误；长查询记录、历史容量和 optimizer 开关实际影响分别取证。 |
| `CATALOG-PROFILING-READ`、`VAR-SQL-LOG-BIN-READ-WRITE` | `system_variables.sql:135–136` 的 `DESCRIBE` 与查询（`pkg/util/sysview/predefined.go:206`）；`system_variables_new.sql:93–94,114,131,146` 的会话设置和多连接读（`variables.go:3171`）。 | 验列元数据、可见性、实际产生记录的条件；`sql_log_bin` 先用同账号两连接核对，再判定日志消费者。 |

以下两项由真实 PyMySQL 对照拆出。参考为固定 `f964de9b…` 的隔离二进制 `a7db832a…`，对照普通候选 `194a3577…`；输入、列元数据、逐句结果及退出码见 `target/mo-regression/public-contract-inventory/{variable-consumer-wire.py,mo-variable-consumer.jsonl,mors-variable-consumer.jsonl}` 和同名 `.exit`。探针被设计为记录错误，退出 0 只表示逐句采集结束。

| 行为编号与状态 | 固定参考、原件锚点与修前反例 | 负责模块与下一项 |
| --- | --- | --- |
| `VAR-SELECT-LIMIT` · **Gap** | `pkg/frontend/variables.go:1377`，`system_variable/system_variables.sql:167–174` 和 `system_variables_new.sql:31–32,87–88`。会话默认字符串 `18446744073709551615`，设为 1 后读取字符串 `1`，第二连接保持默认。固定 MO 在合成表上仍返回 3 行，显式 `LIMIT 1` 返回 1 行。候选的变量读取报 1193，设置报 1235。 | Rust 会话变量；先补全全局继承、显式作用域、`DEFAULT`、负数后的读回和转换证据，再复用变量读取、赋值和 `SHOW` 的共同入口，保持显式 `LIMIT` 语义。 |
| `VAR-GROUP-CONCAT-LENGTH` · **Gap** | `pkg/frontend/variables.go:1971`。会话默认字符串 `4`，设为 5 后读取 `5`，设为 3 返回 20101，第二连接保持默认；固定 MO 的排序聚合在默认值、会话赋值和 `SET_VAR(...=6)` 下都返回同一完整字符串 `abcdef,bcdefg,cdefgh`。候选变量读取报 1193，赋值报 1235；排序聚合独立报 1235。 | Rust 会话变量。变量定义的原件锚点仍待补；实际排序聚合另行签收。 |
| `AGG-GROUP-CONCAT-ORDER` · **Gap** | 固定 `pkg/sql/plan/having_binder.go:234–288` 绑定内部排序项，`pkg/sql/plan/query_builder.go:3184–3211` 在聚合前按分组键与累计的顺序项排序。`function/function_group_concat.sql:42–49,59–60,98–99,129–130,167`。两端真实回放 `target/mo-regression/group-concat-order/{wire.py,mo.jsonl,mors.jsonl}` 记录：同一 SELECT 的两个相反排序聚合共享第一排序项，普通 `GROUP_CONCAT` 也消费排序后的输入；支持 NULL 位置、分隔符、位置参数，非法位置 1149、缺列 20301、直接子查询 20105。普通 `194a3577…` 在绑定层拒绝排序，报 1235。 | `group-concat-shared-sort/{mo,mors}-v{2,3}.log` 在固定 MO 与普通 `4373b74f…` 补证：HAVING 中的聚合排序键先于投影绑定；后续排序键可打破首键并列；JOIN、临时派生表、SQL PREPARE 和无别名列头有可复核反例。固定 MO 在探针中对正零、负零分组分别返回两行，现有候选共享等价键合并两者，保留独立缺口。下一批按语句绑定一次输入排序，复用 WHERE、组状态、取消、内存及溢写边界，执行定向红绿、两轮 MySQL 和不变原件；`7d6bdf42…` 的正式 `function_group_concat.sql` 为 123 匹配/20 差异/0 异常。 |

**有序聚合视图停点（待批准）：** 固定 MO 在真实客户端接受 `CREATE VIEW` 并能从另一条 SQL 读回排序结果。候选对已有无序聚合视图使用绑定定义格式；若直接开放有序表达式，接受该既有格式的旧读者会在重绑时失败。建议沿用版本保护，只在新定义使用内部 `ORDER BY` 时启用阅读能力门槛；保留已有定义与业务数据，验证重开、定义者/调用者权限、旧读者拒绝和逻辑导入范围。普通 SELECT、JOIN、派生来源和预处理可独立推进。

扩展对照 `target/mo-regression/public-contract-inventory/{variable-state-wire.py,mo-variable-state.jsonl,mors-variable-state.jsonl}` 证实 `sql_select_limit=-2` 按无符号值读回 `18446744073709551614`，字符串和 `26.0` 返回 20101；`group_concat_max_len` 接受数字字符串，拒绝 NULL 和小于 4 的值。固定 MO 的多项赋值按顺序执行，后项失败时前项仍生效；`DEFAULT` 恢复声明值，旧连接保留会话值，新连接继承全局值。`pkg/frontend/types.go:1328–1372` 在发布全局运行值前持久保存租户设置。全局实现停在持久化边界：先审查能否复用现有租户设置及事务发布，若需新键或格式则先确认方案；当前不实现全局持久写入，也不改变既有 SET 事务语义。

`system-variable-catalog-file-review/` 补 26 条关联，六份 `system_variable` 原件均已有人工行段，状态仍按单项取证。新增条目为 **Unverified**：

| 行为编号 | 固定入口及场景 | 下一项 |
| --- | --- | --- |
| `CATALOG-INFORMATION-TABLE-LIST`、`CATALOG-INFORMATION-COLUMNS-READ`、`CATALOG-INFORMATION-VIEWS-DEFINER` | `system_variables.sql:124–133` 显示目录、列投影与视图定义者；`pkg/util/sysview/predefined.go:173,366`。 | 固定系统/普通账号各自的列表、元数据和无权对象过滤。 |
| `CATALOG-INFORMATION-USER-PRIVILEGES`、`CATALOG-INFORMATION-SCHEMATA`、`CATALOG-INFORMATION-CHARACTER-SETS`、`CATALOG-INFORMATION-TRIGGERS` | 原件 `:139–148,222–229`；`predefined.go:233,240,249,256`。同名库的两租户场景应保留作用域。 | 先分别核对空/非空、列类型和受限用户，再联动真实授权及定义生命周期。 |
| `CATALOG-MYSQL-USER`、`CATALOG-MYSQL-DB`、`CATALOG-MYSQL-PROCS-PRIV`、`CATALOG-MYSQL-COLUMNS-PRIV`、`CATALOG-MYSQL-TABLES-PRIV` | 原件 `:150–165` 的查询和部分 DESCRIBE；`predefined.go:26,81,108,121,132`。 | 验目录可见性、类型和租户过滤；涉及持久权限定义时先提交方案。 |
| `VAR-IDENTIFIER-CASE-SYSTEM-RELATIONS`、`VAR-IDENTIFIER-CASE-COLUMNS`、`VAR-IDENTIFIER-CASE-VIEW-REFERENCES` | `lower_case_table_names.sql:109–139,141–162,166–213` 分别测系统库名、列名和外键/视图中的表引用；`pkg/frontend/variables.go:1297–1304` 和 `mysql_cmd_executor.go:2496–2505`。 | 使用真实客户端拆解析和目录键语义；若实施影响持久标识或旧名称读取，先交方案。 |

### 系统表逐项计数原件

`target/mo-regression/public-contract-inventory/merged-reviewed-links-v13/` 增补 `table/system_table_cases.sql` 的 17 条正反关联，已核对固定用例与预期的 Git 内容和 SHA-256。累计 303 份原件、940 条关联、686 个行为编号、706 份待关联。第 89 行统计全部约束目录行，预期 134；`mo_cloud/information_schema.sql:45–54` 校验 `system` 过滤下的空结果及严格元数据，两处分别保留证据。第 65–67 行缺 `mo_task`，第 93–95 行分别保留 `mo_columns`、`mo_database`、`mo_tables` 定义差异。

`CATALOG-SYSTEM-INDEX-ROWS` · **Gap**：固定 MO 的隔离目录计数为 134 条系统索引列；普通 `d462cbb3…` 的 `mo_indexes` 无系统索引列。分库明细和原件第 89 行见[对照证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#只读表约束目录)。下一步按固定初始化定义核对系统表的可见索引、列序、账号范围和元数据；保留用户目录枚举行及原比较规则。

`CATALOG-RELATION-ID-UNIQUENESS` · **Gap**：同一探针确认持久用户表的 ID 103/104 与虚拟 `mo_ccpr_log/mo_ccpr_tables` 重叠，`mo_indexes.table_id = mo_tables.rel_id` 误联十行。`relation_catalog.rs::system_table_id` 生成的公开虚拟 ID 与 `object_ids.rs::FIRST_USER_ID` 开始的分配区间重叠。方案先核对虚拟 ID 的所有读写方、租户作用域、保留 ID 区间、旧读取器和当前公开查询的依赖。持久 ID、分配器和旧记录保持原样；若改动会改变既有公开 ID 或持久身份，先交方案并取得批准。验收用新旧实例、两账号、无重复的目录 JOIN 和系统/用户约束分别计数。

`target/mo-regression/public-contract-inventory/merged-reviewed-links-v14/` 在 v13 基础上增加 Data Branch 的 `diff_2.sql`、`diff_7.sql`、`diff_12.sql` 和 `branch_privilege.sql`，区分普通表内容、输出模式、跨库和事务、双表授权、历史绑定及写入。`data-branch-diff-file-review/` 保存固定 Git 文件与预期摘要及 25 条双向关联；累计 307 份原件、965 条关联、706 个行为编号，702 份待关联。映射只记录覆盖，验收状态单独更新。

`merged-reviewed-links-v16/` 加入 `git4data/branch/diff` 其余 10 份原件的 43 条逐段关联，区分历史输入、共同祖先、快照保护与 GC、无主键事件、投影及输出。`data-branch-remaining-diff-file-review/` 的输入与固定 Git 中 case/result 逐字节一致。累计 320 份原件、1,034 条关联、765 个行为编号，689 份原件待关联；覆盖范围与产品验收单独记账。

`merged-reviewed-links-v17/` 和 `join-file-review/` 加入 JOIN 域全部 12 对原件的 78 条逐段关联，覆盖匹配与补 NULL、键比较和转换、复合来源、租户权限、相关子查询、APPLY、排序和溢写。原件摘要与固定 Git 逐字节核对，正反映射集合一致。累计 **332/1,009 份原件、1,112 条关联、838 个行为编号**，677 份原件待关联；本轮只增加已审阅覆盖。

`merged-reviewed-links-v18/` 和 `geometry-file-review/` 增加 22 对几何原件的 103 条正反向关联，覆盖 WKT/WKB、GeoJSON、SRID、平面和测地计算、类型与持久列等场景。独立重算与归档逐字节一致（`geometry-inventory-recheck.exit=0`）。累计 **354/1,009 份原件、1,215 条关联、941 个行为编号**，655 份原件待关联；只计映射，产品验证数保持原值。持久类型与编码继续等待审批。

`merged-reviewed-links-v19/` 和 `sleep-file-review/` 追加 16 份 SLEEP 相关原件的 54 条关联，其中 10 份首次获得映射；累计 **364/1,009 份原件、1,269 条关联、958 个行为编号**，645 份原件待关联。区分等待、逐行求值、参数诊断、与会话时钟及其他机制的交互，单列 `DO` 及连接时限。`sleep-file-review.audit.v2.exit=0`，逐份核对固定 Git 的输入及预期。此清单只登记行为关联。

`merged-reviewed-links-v21/` 与 `concat-json-file-review/` 对 13 份原件增加 42 条关联，11 份首次获得映射。累计 **392/1,009 份原件、1,384 条关联、1,030 个行为编号**，617 份待关联。区分有序 `GROUP_CONCAT` 的排序、去重和作用域，以及标量 JSON 构造与 JSON 聚合；Git 原件和预期字节及双向索引审计退出 0。本组不增加产品验证数。

`merged-reviewed-links-v22/` 与 `snapshot-read-file-review/` 为 11 份快照原件首次建立 40 条关联，累计 **403/1,009 份原件、1,424 条关联、1,063 个行为编号**，606 份待关联。区分历史读点、删表删库后的目录、恢复窗口、历史数据重载全文索引和跨账号目标。`snapshot-read-file-review.audit.exit=0`；本组仅登记契约，账号恢复和持久变化仍在原审批边界。

`target/mo-regression/public-contract-inventory/merged-reviewed-links-v15/` 增加 `operator/in_range_operator.sql`、`between_and_operator.sql`、`bit_operator.sql`。26 条新关系分别记录区间端点和 NULL、主键与普通列、JOIN、位运算类型转换及写入使用。`IN_RANGE` 百万行断言按 INT、FLOAT、DECIMAL、VARCHAR 拆分；第 522 行写入超时与后四条 DECIMAL 谓词结果独立归因。`range-bit-operator-file-review/` 保存固定 Git 输入、预期摘要和双向索引；累计 310 份原件、991 条关联、732 个行为编号、699 份待关联。该轮只登记覆盖。

### 元数据域原件首轮人工审阅

`target/mo-regression/public-contract-inventory/metadata-file-review/` 保存两对固定 Git 原件、源码入口与候选负责模块的六条正反映射。冻结普通件 `359e56fa…` 的 `primary-catalog-after-metadata` 严格单域 34/34、退出 0，其中 `information_schema.sql` 为 2/2，`information_schema_statistics.sql` 为 32/32。这里保留已通过的原文件范围，逐行为的真实客户端与其余边界继续跟踪。

| 行为编号与状态 | 固定原件和入口 | 下一项 |
| --- | --- | --- |
| `CATALOG-FK-KEY-USAGE-EMPTY` · **Implemented** | `metadata/information_schema.sql:1–20` 对同一约束的两张目录连接并返回空结果；固定 `pkg/util/sysview/predefined.go:158,405`；候选 `Relation::InformationKeyColumnUsage`、`InformationReferentialConstraints`。 | 补合成外键非空连接、撤权及元数据，现有空结果保留为守护。 |
| `CATALOG-INFORMATION-TABLE-TYPE` · **Implemented** | 同原件 `:22–25` 过滤 `mo_catalog` 的基表、投影目录名和引擎；固定 `predefined.go:281`，候选 `Relation::InformationTables`。 | 补普通库、视图及租户授权下的类型分类。 |
| `CATALOG-STATISTICS-INDEX-SHAPE` · **Implemented** | `metadata/information_schema_statistics.sql:8–24` 比较主键、唯一及普通复合索引的列序与 `non_unique`；`:26` 同步关联 `DML-SHOW-INDEX-DIRECTORY`；固定 `predefined.go:380`，候选 `relation_catalog.rs::statistics_rows`。 | 补真实连接元数据、事务内增删索引和失败后可见性。 |
| `CATALOG-STATISTICS-DATABASE-ISOLATION` · **Implemented** | 同原件 `:28–62` 比较两库同名表、同名索引的可空性和分组计数；同一只读目录入口。 | 补显式库限定、基表撤权和连接数据库切换。 |
| `CATALOG-STATISTICS-TENANT-ISOLATION` · **Implemented** | 同原件 `:64–104` 对两个账号使用同名库、表和索引，另一租户删库后系统账号读数保持。 | 补普通角色、无权目录查询及跨租户拒绝。物理索引关系的权限例外在 `INDEX-CATALOG-INTERNAL-ACL` 独立跟踪。 |

### 安全域原件首轮人工审阅

固定版本的 `security` 域含 `password.sql` 和同名预期。原例要求 `dump`（第 1 行）；测试夹具与产品权限分别核对。下表保留固定源码及修前反例。普通 `4373b74f…` 已实现前三项展示子范围：两轮真实客户端覆盖强度、历史与登录变量，旧连接、重连、普通用户只读事务、双租户、文本类型和 LIKE；固定原件 22 条展示均匹配。同件 `make check` 退出 0，普通重建与冻件、源码与冻结差异逐字节相同。整域仍有 41 条差异，首差第 24 行。全能力签收须在最终候选复验。[当前普通件、红绿和原件证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#密码策略变量复用会话和全局读视图)。

| 行为编号与状态 | 固定原件和源码 | 候选及下一项 |
| --- | --- | --- |
| `AUTH-POLICY-SHOW-STRENGTH` · **Implemented** | `security/password.sql:21,48`；`pkg/frontend/mysql_cmd_executor.go:1024–1093,1148–1155` 过滤、格式化、排序；`variables.go:3819–3881` 定义八个变量。 | 固定 MO 和普通 `4373b74f…` 均返回八个有序文本对，两列协议类型均为 15，空结果保留类型；修前返回 1235。通用变量过滤仍单列，最终候选须复验。 |
| `AUTH-POLICY-SHOW-LIFECYCLE` · **Implemented** | `security/password.sql:147–150,165–168,199–202,239–242,267–270`；`variables.go:3891–3921` 声明历史、重用间隔和两项登录限制。 | 同一 `SHOW` 分派通过四项默认值和原件显示；历史、期限和登录限制的实际消费者继续独立验收。 |
| `AUTH-POLICY-GLOBAL-SESSION-READ` · **Implemented** | `security/password.sql:7–21,34–48,153–168`；`pkg/frontend/types.go:1313–1325,1373–1411` 区分当前全局值与连接初始化的会话值。 | `password-policy-show/wire-{1,2}-{strict,tenants,transaction}.log` 与固定 MO 对照：已有会话读原值，新连接继承全局；租户一设 14 后租户二和系统仍为 8；普通用户只读事务中 SESSION 8、GLOBAL 13，重连后 SESSION 13。沿用已提交策略事实，连接快照只在内存。 |
| `AUTH-POLICY-STRENGTH-WRITE` · **Gap** | `security/password.sql:24–27,51–54,78–81,105–107`；`pkg/frontend/password_management.go:146–308` 检查长度、用户名和 LOW/MEDIUM 字符规则。 | `password-strength-boundary/{mo,mors}.{log,exit}` 用四组官方原句和合成账号取证：固定 MO 15 条 CREATE USER 中 9 条拒绝为 20301，6 条创建成功；`4373b74f…` 的 15 条全报 1235，随后四组用户目录读回失配。该 1235 发生在角色语句尾随注释检查，修复后再逐条核对真实准入、错误码及安全文案；密码不回显和既有持久记录保持。 |
| 补充：`AUTH-POLICY-STRENGTH-WRITE` 的已验子范围 | 尾注释修复后，同件 15 条 CREATE USER 的 9 条 20301、6 条成功及四组目录读回和固定 MO 一致。 | 原件第 24 行仍因错误文案严格比较有差异；继续审计不回显口令的安全边界和其他策略场景。见[原件与客户端证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#角色语句尾随普通注释)。 |
| `AUTH-ROLE-DDL-SUFFIX-COMMENT` · **Implemented** | `security/password.sql:24–27,51–54,78–81,105–107`；固定 MO 接受语句末普通注释。原普通 `4373b74f…` 在 Rust 角色分派将尾注释识别为未支持的选项，返回 1235。 | `8a0a7d56…` 的精准红绿、两轮同驱动、无权用户、尾注释后第二语句拒绝、`metadata` 34/34 和 `make check` 通过。安全域 123 匹配、27 差异、零异常；内部注释与 `/*!…*/` 独立跟踪。见[同件证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#角色语句尾随普通注释)。 |
| `AUTH-POLICY-WRONG-GLOBAL` · **Unverified** | `security/password.sql:118–125,293–296`；`types.go:1328–1378` 转换失败先于持久写入和运行值发布。 | 用同一真实连接验证拒绝、精确错误及新旧连接读回；暂不更改持久配置。 |
| `AUTH-PASSWORD-REUSE-COUNT`、`AUTH-PASSWORD-REUSE-INTERVAL` · **Unverified** | `security/password.sql:190–221,259–285`；`password_management.go:396–485` 分别判定历史条数、时间间隔及组合。 | 候选历史策略子集独立于 SHOW；补两条规则各自触发、边界、拒绝后明确定义的目录及重开行为。 |
| `AUTH-LOGIN-ATTEMPTS-LIMIT`、`AUTH-LOGIN-LOCK-RECOVERY` · **Unverified** | `security/password.sql:231–252` 设置限制并留注释要求客户端模拟；`pkg/frontend/session.go:2268–2327` 附近是会话侧读取与累计。 | 原件无真实失败握手断言。另用合成用户测阈值、期限、阈值 0、失败后成功和另一租户；保留同一制品的握手日志。 |
| `AUTH-PASSWORD-EXPIRATION` · **Unverified** | `variables.go:3883–3890` 声明 `default_password_lifetime`；此原件无有效期断言。 | 核对固定源码的登录消费者和真实失效条件，若补实现需要持久字段，先交方案。 |

### 优化器组原件首轮人工审阅

以固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 21 对 `optimizer` 原件为输入。下面分别登记实际查询结果和计划输出；计划断言按原 tester 的严格预期或原文件的 `@regex` 保留。`DML-INDEX-LARGE-WRITE` 仍单独登记写入和恢复，`OPT-DOMAIN-BUDGET` 单独登记整域耗时。`target/mo-regression/public-contract-inventory/optimizer-file-review/` 保存正反索引和审计：逐对重核 21 组 SQL 与结果的固定摘要，22 条首批断言关系指向 18 个编号，`file-contracts.tsv` SHA-256 `97958c0f514ee3bd7493173a7385f97daf8309d4bd0fbe518b07201205ecfab6`。此表为参考契约；进一步拆分原件内的独立行为及候选逐项验证待完成。

| 编号（均 Unverified） | 固定参考和可区分的行为 | 负责模块与下一项 |
| --- | --- | --- |
| `OPT-TABLE-STATS-PATCH` | `pkg/sql/colexec/table_function/table_stats.go:56,118,130,156`：读、刷新与 patch 共用同一目标表的统计状态，`associative.sql:34,103–173` 有注入统计读回及计划判断。 | Rust 表函数与查询规划；分别验目标解析、合法更新、坏输入、跨账号拒绝和计划消费，持久化变化先确认。 |
| `OPT-SCAN-EXPLAIN-PRUNE` | `pkg/sql/plan/stats.go:1653–1674` → `pkg/sql/compile/compile.go:2936`：剪枝条件进入扫描；`blockfilter.test:20–26` 和 `explain_index.sql:13–27` 含计划及实际读取。 | Rust 优化器和扫描；合成热/冷对象分别验过滤结果及实际读取，观察计划文本；聚簇定义另行授权。 |
| `OPT-DATE-FORMAT-PLAN` | `pkg/sql/plan/opt_misc.go:898–924`：支持的日期格式和值重写为范围，其他输入保留函数谓词；`datetime.test:7–19` 给出正反例。 | Rust 表达式与 EXPLAIN；验边界日期、NULL、精度、算法实际影响及计划输出。 |
| `OPT-EXPLAIN-CHECK` | `explain_check.sql:24–54` 的 `CHECK` 匹配计划文本；ANALYZE 暴露实际行数与字节等字段，缺少指定文本时失败。 | Rust 计划、执行诊断和结果编码；对照 CHECK 失败、真实扫描统计、别名绑定及子查询 LIMIT。 |
| `OPT-HOT-AGG-ROWS` | `pkg/sql/colexec/aggexec/count2.go:31–53` 和 `group.test:6–19`：多批写入、删除后聚合可见行数及分组总和。 | Rust 快照扫描与聚合；两连接分别验提交前后、旧视图、删除及 `FLUSH` 后的数据；耗时证据独立记录。 |
| `OPT-IN-DOMAIN-PLAN` | `pkg/sql/plan/expr_opt.go:48,273,318–387`：常量 IN 与排除条件、等值或范围合并；`in_domain.test:9–36` 同时覆盖计划和值。 | Rust 谓词绑定和下推；验空域、含 NULL 和内外层 OR，防止 UNKNOWN 被当成真。 |
| `OPT-REGULAR-INDEX-PLAN` | `pkg/sql/plan/apply_indices.go:899,1098,1152,1259,1833`：普通索引可参与过滤或连接；由 `index.test:19–23`、`like.test:11–24` 和 `secondary_index_range.sql:19–45` 固定计划和行集。 | Rust 索引、谓词与 EXPLAIN；分别验等值、LIKE 前缀、开闭范围、组合键、回表和快照。 |
| `OPT-INDEX-CAST-PLAN` | `apply_indices.go:1098–1151` 识别可用索引条件；`index_cast_optimization.sql:20–35,48–60` 给出保值转换和不可等价转换的计划、结果。 | Rust 类型转换与索引谓词；比较原值计算、是否走索引和 EXPLAIN，补浮点、DECIMAL、非整数与 NULL。 |
| `OPT-INLINE-FILTER-PLAN` | `inline_filter.sql:35–69`：支持的条件进入表扫描，实际读取仍受谓词约束；物理计划对 `tablescan` 和独立 `filter` 作断言。 | Rust 扫描与物理计划；验投影、算术、LIKE、全选、空集和聚合。 |
| `OPT-INSERT-EXPLAIN` | `pkg/sql/plan/build_insert.go:33,364` 和 `insert.test:2–17`：普通 INSERT 计划及唯一键、缺省列和自增路径。 | Rust 写入与 EXPLAIN；真实执行验无副作用的 EXPLAIN、唯一键和顺序。 |
| `OPT-JOIN-ORDER-PLAN` | `pkg/sql/plan/join_order.go:207,380,396`：关联条件及输入估计形成连接顺序；`joinorder.test:20–21` 观察计划和 COUNT。 | Rust 连接规划；验大小表交换、基数估算和真实连接结果。 |
| `OPT-OUTER-JOIN-OR-ROWS` | `pkg/sql/plan/pushdown.go:228–249,382–407`：空值排除条件决定能否收窄外连接；`left_join_or_filter.test:26–72` 和 `rightjoin.test:16–23` 覆盖空扩展、OR 和 NULL。 | Rust JOIN 与谓词；分别证实缺匹配、有空键和混合过筛。 |
| `OPT-LEFT-JOIN-LIMIT` | `pkg/sql/plan/pushdown.go:576,628`：Top 和 LIMIT 下推保留外层排序/限制；`pushdown.test:29–41` 含 OFFSET 和准备语句。 | Rust JOIN、排序与参数绑定；补内外层 LIMIT、重复匹配及重绑定。 |
| `OPT-RUNTIME-FILTER-PLAN` | `pkg/sql/plan/runtime_filter.go:55–66`：连接路径决定运行时过滤；`runtimefilter.test:19–29` 覆盖子查询和不同连接键。 | Rust JOIN 与过滤发布；分别验无过滤时结果一致、构建时取消及原文件实验前置。 |
| `OPT-SHUFFLE-PLAN` | `pkg/sql/plan/shuffle.go:469,631,707`：连接、聚合和扫描配置重分布；`shuffle.test:16–26` 同时断言计划和行数。 | Rust 查询与集群；先分别验结果和计划，再在隔离多节点验证实际分布。 |
| `OPT-TOP-OFFSET-ROWS` | `pkg/sql/colexec/top/top.go:107,274,426`：有序 Top 维护边界；`top.test:20–26` 覆盖正反方向、偏移和 JOIN。 | Rust 有界排序与 JOIN；验重复键、偏移、NULL、取消及溢写边界。 |
| `OPT-UNION-DISTINCT-PLAN` | `pkg/sql/plan/query_builder.go:2221` 和 `union.test:9–19`：比较同源/异源 UNION 及主键、非主键分组的计划。 | Rust 集合与聚合；对比保留去重与等价折叠、复合键前缀和实际重复行。 |

热聚合的参考配置已分开取证：固定 MO `pkg/cnservice/types.go:365–375` 默认给悲观模式选择读已提交；`server.go:705–713` → `pkg/txn/client/client.go:524–528,819` 将计算节点设置用于真实事务。`target/mo-regression/hot-read-cursors/mo-reference-v2.log` 显示会话执行 `SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ` 后，默认参考实例的读事务仍在另一连接提交后看到新聚合值。独立配置 `[cn.txn] isolation = "SI"` 的 `mo-explicit-si.log` 通过同一探针：写者读到私有更新，回滚复原；读者在写者提交后保持 `[(0,4000,16004000),(1,4000,16000000)]`，本事务结束后读到 `[(0,4000,16011500),(1,3999,15999999)]`。两种配置分别用于参考。普通 `22866ded…` 的 `before-wire.exit=1` 记录独立隔离反例：即使启动参数和会话请求均为 `REPEATABLE-READ`，读者也在同一事务看到外部的新聚合值。`engine.rs` 创建服务引擎时将实际隔离设为读已提交，单独保留展示级别；`mo-rc-wire.exit` 与 `before-rc-wire.exit` 均为 0，正确配对的两组读已提交测试验证写者私有读取、回滚、其他连接提交后的读回。热读游标批次保留实际读已提交行为；显式快照隔离能力仍为 Gap，需另行核对公开服务配置和事务保证后决定方案。

`COL-SCAN-HOT-CURSORS` · **Implemented**：`target/mo-regression/hot-read-cursors/red.exit=101` 在实际 RocksDB 热行读取中记录 8 行打开 24 个点读迭代器。共享 `ScanSource` 现在在同一 RocksDB 快照复用行位置、行头、载荷迭代器，保留精确键检查、预算和 CPU 许可交接。正式 Rust 回归 `green-v2.exit=0` 确认有热索引 marker 时为 3 个，位置扫描回退时为 2 个；删除精确载荷键后报告存储故障且释放预算。向量与布局定向测试分别 158、36 项通过。冻结普通候选 `2afd088b…` 的 `official-audit.txt`：`optimizer/group.test` 保持 26 匹配、20 差异、首差第 21 行；`dml/delete/delete.test` 仍超时且缺正式报告；`table_func_metadata_scan.sql` 保持 32 匹配、27 差异；`metadata` 34/34。`vector-mo-v2`、`vector-before-1-v3`、`vector-after-{1,2}-v3` 均退出 0：同一 PyMySQL 用例核对 DECIMAL 类型码 `0`、标度 `2`、空输入 NULL、私有更新、回滚和提交值；两轮候选还验证重开。`mors_scan` 按同一查询 ID 确认走向量入口、实际交付 4 热行/0 冷行并完成。`group.test:19` 的常规回放与该向量探针分开记；旧分页聚合另有入口，领域超时因果仍待证实。正式 `hot-cursor-suite` 退出 1，72 域、1,009 对原件的身份通过审计，42,610 匹配、16,907 差异、695 忽略、25,250 异常、308 份无正式比较。DML、optimizer、悲观域仍超时；已比较及通过文件集合与上件相同。`fulltext/fulltext.sql:414` 与 `fulltext/fulltext_bm25.sql:411` 新增 JDBC 6 秒超时，两条都是 `COUNT(*)` 加全文谓词及聚合后 `LIMIT 1`，固定原件要求 30,001；保留为 `FULLTEXT-AGGREGATE-MEMBERSHIP` 的独立诊断项。下一步在默认与 BM25 配置上先做同驱动有无 LIMIT 的对照，核对 `query.rs` 的全文候选读回和计数路径，避免把输出 LIMIT 推到聚合输入。`make check` 初次拒绝测试中手动释放无析构的 `Publisher`；改用局部作用域后，定向 `repro-final` 和整仓 `check-v2` 均退出 0，183 个 Rust 测试制品汇总 2,006 通过、0 失败、60 条件忽略，113 项 Python 与 Go race、vet、恢复特性编译通过。当前源码差异与 `source-v2.patch`、普通重建与冻件和正式全套制品逐字节一致。下一项验证普通重名建库锁前拒绝，并隔离全文计数超时；会扩大自动升格范围的百万列投影批写停在方案阶段。

### CTE 与递归查询原件首轮人工审阅

`target/mo-regression/public-contract-inventory/cte-file-review/` 对账固定 MO 的 4 对原件，25 条关系指向 23 个行为编号。`file-contracts.tsv` 与 `contract-files.tsv` 互查，`identity.json` 保存固定文件摘要和 `aafc5cfb…` 的正式比较。此轮只登记原件覆盖；各行为仍需独立验收。

| 行为范围 | 固定原件 | 当前证据与下一项 |
| --- | --- | --- |
| 普通 CTE 读取和行锁 | `cte/cte.sql:19–43`；`recursive_cte/recursive_cte1.sql:8–60,260–262` | 正式 `cte` 域 13/13。`cte-file-review/{mo,mors}-lock-v3.{log,exit}` 用原文件的两种 `FOR UPDATE` 查询验证同样的选行、冲突写等待、回滚释放及最终两行的值。固定 MO 允许不相交的写入在锁持有期间完成；候选即使先发不相交写，也等到回滚。普通查询和 CTE 均复现，登记为共享锁准入差异。继续单验角色拒绝、列别名数量错误与预处理。 |
| 递归工作集、起始成员与终止 | `recursive_cte/recursive_cte.sql:10–30,41–49`、`recursive_cte/recursive_cte1.sql:84–159,249–259` | `RECURSIVE-READ-FRONTIER` 保留固定 MO 探针；候选第 10 行当前拒绝递归。分别验证前置声明、每轮多个成员、起始成员去重、类型与长度、会话深度和错误，以及服务端预处理的元数据。第 33 行百万行写入另有 JDBC 超时；第 34 行的读预算独立验。 |
| CTE 参与 DML 和视图 | `recursive_cte/with_insert.sql:17–66`、`recursive_cte/recursive_cte1.sql:160–248,263–275` | `with_insert.sql:19` 当前返回 `only SELECT is implemented`。普通 CTE 写入、递归 SELECT 作为写入来源、递归子查询和非法写入目标分开验；持久递归视图继续保留授权停点。 |

### DML 组原件首轮人工审阅

下表拆分写入、读取、目录和运维契约。`target/mo-regression/public-contract-inventory/dml-file-review/` 保留逐文件行范围、正反索引和固定 Git 内容审核，`file-contracts.tsv` SHA-256 `ee554d05c8e733e1022bf7b67c65e6e5b5a28bba3f5251dd0541f45ee21c53b2`。此轮为契约识别；每份原件中的其他独立行为仍需拆分，候选验证按各条证据登记。`summary.json` 核对 49 对原件、53 条关系和 35 个编号；这三类计数均用于分母盘点。写集与执行预算沿用 `DML-INDEX-LARGE-WRITE`、`DML-OPT-BUDGET-PHASES`；SET 和 CDC 所涉文件分别关联 `SET-SCALAR-QUERY`、`OPS-CDC-TASK-RESUME`。

| 编号 | 固定原件中的契约 | 候选负责模块及取证项 |
| --- | --- | --- |
| `DML-CHECKPOINT-SNAPSHOT` | `checkpoint.test:23–34`：检查点、写入删除、命名快照和现态读回。 | 存储和历史查询；单列控制命令返回、快照可见性、重开与当前值。 |
| `DML-LOGTAIL-RECONNECT` | `connectlogtail.test:2–21`：固定故障点下接收/订阅异常，清除故障后数据库目录仍可写读。 | 分布式订阅与会话；需获准独立多节点环境，分别验恢复位点、数据与后续调用。 |
| `DML-INDEXED-DELETE` | `delete_index.test:12–19`、`delete_index_table.sql:79–83`：等值、NULL、复合谓词及空表读回。 | 索引与 DML；补点查、范围、隐藏主键及回滚。 |
| `DML-INDEXED-UPDATE` | `update_index.test:6–13`：修改已有索引值后可重用旧键。 | 索引与 DML；补更新后可见性、唯一冲突和按索引读取旧视图。 |
| `DML-MULTI-TARGET-WRITE` | `delete_multiple_table.sql:33–42`、`update_multiple_table.sql:28–40`：JOIN 目标集、空扩展及多个目标原子更新。 | 写入规划、行身份和提交；两端验重复命中、别名、权限及失败回滚。 |
| `DML-UPDATE-FROM-RELATION` | `update_pg_style_from.sql:28–41`：`UPDATE ... FROM` 使用关系值计算新列，目标按条件更新。 | 绑定与写入；分别验无匹配、多匹配、别名和向量赋值。 |
| `DML-WORKSPACE-ROW-CHANGES` | `delete_workspace.sql:6–19`、`replace_workspace.sql:7–19`、`update_workspace.sql:8–44`：大事务内连续写入、读回、回滚或提交。固定 MO `pkg/vm/engine/disttae/txn.go:607–720` 在事务工作区达阈值时转储输入批次，保留语句回滚边界。 | **Gap**。`duplicate-database-admission/{mo,mors}-delete-workspace-wire.{log,exit}` 双连接验证 8,192 行近邻，两端事务内计数 9,184，外部读取与回滚后均为零；原件 8,192,000 行第 7 行固定 MO 约 0.65 秒确认，候选 `aafc5cfb…` 约 6 秒客户端报 2013，外部仍为零。`mors-delete-workspace-sampled-instance/timeout-*.sample` 早窗进入 `insert_select::materialize`，2/4 秒窗口进入 `execute_persistent_write` → `write::execute_with_columns` 的逐行 JSON 编码，尚未到提交发布。`transaction-series-staging/{red,green-v3}.{log,exit}` 证明独立整数序列投影在真实内核会话中由整组收集 48 行变为直接暂存；迟到 1690/22001 前确有私有碎片同步，失败语句撤销、前序写保留、保存点、双会话可见性及提交后的格式 85 检查均通过。普通 `27513bee…` 的双连接正反例、重开和两次强杀通过；原件第 7 行仍在 6 秒报 2013，完整 DELETE 文件保持 10 匹配 / 8 差异 / 1 异常。独立 4,300,000 行窗口内写入约 4.94 秒成功，外部仍读 1；随后私有 `LIMIT 1` 触发全局版本合并预算并使实例停止。固定 MO 同场景私有 LIMIT、计数及提交成功。下一项先修私有扫描；提交合并和原件写入时限独立验收。涉及持久布局时先提交方案。[本批证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#显式事务中的独立整数序列暂存)。 |
| `DML-PRIVATE-SPARSE-OVERLAY` | **Implemented**。固定 MO 暂存 4,300,000 行并删除 1,000 行后读回 `4,299,001 / 0 / 4,300,000`。修前 `7d6bdf42…` 读时报 1037，`d1520fee…` 从首个覆盖开始建立版本索引，两轮六秒客户端复现上述读值、外部只见已提交的一行与完整回滚。精准红绿、格式和 16 路进程恢复通过。 | 同件 `update_workspace.sql` 45/45、`metadata` 34/34。`delete_workspace.sql` 的 8,192,000 行前置 INSERT 在第 7 行报 2013，大事务写入继续按原六秒预算分别查暂存与发布；提交预检、DELETE/REPLACE 余差和整域门禁保持开放。[冻结证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#私有列存读取的稀疏覆盖)。 |
| `DML-STAGED-UPDATE-COMMIT-BUDGET` | **Implemented，真实连接和恢复专项通过。** 固定 MO 同一合成负载可提交 38,000 / 45,000 行；修前 `8a0a7d56…` 均在 COMMIT 返回 1037。 | 普通 `24e58e0b…` 消除重放前的第二份暂存写集，两轮 38,000 行都在六秒内提交并精确校验；45,000 行预算拒绝、回滚与强杀重开均验证。同件正式 72 域退出 1；212 份原通过无丢失、首次正式比较 0，仍有 239 份零比较和 4 个受阻域。安全域新增的 36 条匹配已存在于直接前件；本批可归因于 COMMIT 的修复由合成协议反例确认。同件 `make check` 退出 0、普通件和源码补丁逐字节一致；正式套件仍保留独立失败。原生百万行发布、自读 INSERT、事务内 DDL 和 100,000 行 UPDATE 工作区继续分别跟踪。[冻结证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#暂存-commit-复用写集)。 |
| `DML-AUTO-EXPLICIT-KEY` | `insert_auto_pk.sql:22–36`：显式键、删除和多次生成键不得产生重复主键。 | 自增和写入；验提交、回滚、第二连接和重开。 |
| `DML-TEMPORAL-ASSIGNMENT` | `insert_current_timestamp_precision.sql:13–35`、`insert_datetime_precision_edge_cases.sql:20–24`、`insert_timestamp_scale_0.sql:13–28`：源时间精度、列精度、舍入和跨类型赋值。 | 类型转换和写入；用固定时区和边界时间验值与字段元数据。 |
| `DML-DUPLICATE-KEY-ASSIGNMENT` | `insert_duplicate.sql:35–59`、`on_duplicate_key.sql:3–9`、`on_duplicate_key_edge.sql:15–27`：已有行与候选输入求值、主键和唯一冲突、NULL。 | 共享写入规划；补冲突优先级、效果计数、失败和同语句可见性。 |
| `DML-DUPLICATE-KEY-IGNORE` | `insert_ignore.sql:3–12`、`on_duplicate_ignore.sql:3–11`：两类忽略语法、批内重复和 NULL。 | 同一冲突规划；分别验键冲突和其他赋值错误的处理。 |
| `DML-FUNCTION-ASSIGNMENT` | `insert_with_function.sql:13–21`：标量函数结果经 VALUES 或 SELECT 写入。 | 表达式和目标列赋值；核对相同表达式的函数结果、类型与失败时持有原值。 |
| `DML-NOT-NULL-ASSIGNMENT` | `not_null_check.sql:7–13`：显式 NULL、跨表 SELECT 和 NOT NULL 结果。 | 写入赋值入口；验默认值、显式 NULL、SELECT 产生 NULL 和批量失败。 |
| `DML-REPLACE-ROW` | `replace.test:8–15`：`REPLACE` 的 VALUES、SET 和省略列。 | 写入规划；补默认、唯一键、影响行数和事务失败。 |
| `DML-SELECT-DUAL-RESOLUTION` | `dual.sql:4–8`：内建 DUAL、同名实表、引号与显式库限定。 | 关系名称绑定；补同名表优先级、权限和错误。 |
| `DML-SELECT-LIMIT-VALUES` | `limit.sql:4–10`：零、负值、无符号上界的 LIMIT/OFFSET。 | SQL 绑定、截取及结果元数据；补两种次序、准备语句和大偏移。 |
| `DML-SELECT-SET-OPERATORS` | `minus.sql:15–17`、`union_and_union_all.sql:32–56`：集合去重、左右操作数及内外排序。 | 集合执行和类型归并；验 NULL、分支类型、名称和 LIMIT。 |
| `DML-SELECT-ORDER-BINDING` | `order_by_clause.sql:58–76`、`order_by_with_nulls.sql:24–30`、`union_order_by_field.sql:24–40`：投影名、序号、表达式、NULL 及集合排序。 | 排序绑定和执行；拆分唯一/冲突别名、表达式、位置和集合输出名。 |
| `DML-SELECT-REMAP-HINT` | `remap_hint.sql:9–17`：按关系名重写来源，保留别名、投影绑定和 JOIN。 | 关系绑定和鉴权；核对重写授权、关停、无效输入及是否引用持久查询定义。 |
| `DML-SELECT-SELF-JOIN` | `select_issue7858.sql:7–13`：重复表名及别名在自连接、多表连接中的绑定。 | JOIN 列位置；验歧义、重复来源和结果列。 |
| `DML-SELECT-GROUP-PROJECTION` | `select.test:15`：分组键、聚合投影和排序。 | 聚合和绑定；验输入重复、空值、各组行数与列元数据。 |
| `DML-SELECT-SUBQUERY-PREDICATE` | `subquery.sql:136–143`：相关 IN/NOT IN、外层引用及空值差异。 | 子查询和作用域；补两侧 NULL、空集和重复。 |
| `DML-SELECT-VALUES-RELATION` | `values.sql:1–7`：裸 VALUES、派生 VALUES、列别名、排序和向量。 | VALUES 绑定和派生关系；验列数、类型合并、别名数量与顺序。 |
| `DML-SYSTEM-TABLE-DIRECTORY` | `sp_table.sql:1–2`：目录关系种类、系统表名称与账号过滤。 | 目录投影和授权；分开核对列值、系统对象、租户权限与旧快照。 |
| `DML-SHOW-DIRECTORY-COUNTS` | 固定 `pkg/sql/plan/build_show.go:369,414`；`database_statistics.sql:4–19`、`show4.sql:20–22`：表数和列数、限定库与错误。 | SHOW 规划、目录权限和元数据；补账号边界。 |
| `DML-SHOW-INDEX-DIRECTORY` | 固定 `build_show.go:833`；`IndexMetadata.test:17–18`、`show6.sql:8`：索引顺序、类型与字段。 | 索引和 SHOW；与 `INDEX-CATALOG-QUERYABLE-RELATION` 的可读物理目录边界分开。 |
| `DML-SHOW-CREATE-ROUNDTRIP` | 固定 `build_show.go:85`；`show_create_table.sql:15–31`：改表后展示默认等表定义。 | DDL 和渲染；验结果值、元数据、授权及语法重放。涉及持久定义变化先确认。 |
| `DML-SHOW-COLUMN-DIRECTORY` | 固定 `build_show.go:278,521`；`show.test:17–30`、`show4.sql:24–29`、`show5.sql:19–28`：表/视图列、FULL、LIKE、WHERE 和库名。 | SHOW 和目录授权；多租户验证并分别审查结果字段。 |
| `DML-SHOW-SESSION-GLOBAL` | 固定 `build_show.go:1037`；`show2.test:2–7`：局部和全局变量读回。 | 会话变量和目录；沿已有变量清点拆分作用域、过滤和权限。 |
| `DML-CLUSTER-PARTITION-DDL` | `show3.sql:3–7`：聚簇和分区的合法及非法语法组合。 | 持久表定义停点；保持既有业务、数据和格式边界。 |
| `DML-STATEMENT-INFO-DIRECTORY` | `show7.sql:8–14`：采集后的 `system.statement_info` 行与 SHOW TABLE STATUS。 | 查询采集、目录、权限；需验真实采集时序、过滤和失败。 |

### 全文组原件首轮人工审阅

`target/mo-regression/public-contract-inventory/fulltext-file-review/` 双向索引覆盖固定的 9 对原件、35 条断言关系和 26 个行为编号；`file-contracts.tsv` SHA-256 `8a06a921d75037351c4aefaa8585eb3b6a00a10c3220c0a23158d8745990d224`。`identity.json` 将固定 Git 内容与 `hot-cursor-suite` 的逐文件摘要及比较计数对账。该轮只记盘点。整域严格比较为 685 匹配、273 差异、3 忽略、6 异常，9 份均有正式报告；`fulltext_membership.sql` 22/22、`fulltext_pushdown.sql` 14/14。两份原件的通过证据覆盖指定输入的结果，变量的真实生效、索引访问路径和授权仍分开验收。

| 行为组 | 固定原件与下一项 |
| --- | --- |
| `FULLTEXT-AGGREGATE-MEMBERSHIP` | `fulltext.sql:406–414`、`fulltext_bm25.sql:403–411`。在两种评分模式及同一 JDBC 时间约束下比较有无输出 `LIMIT`；另验排除词和短语产生的候选超集仍精确过滤。 |
| `SEARCH-FULLTEXT-FILTER-PUSHDOWN-SWITCH`、`SEARCH-FULLTEXT-MEMBERSHIP-*` | `fulltext_membership.sql:11,40–51,79–86,111–120`、`fulltext_pushdown.sql:4,50–81`。分别验不同主键、过滤组合、计数、排序、开关的会话隔离和作用。 |
| `SEARCH-FULLTEXT-RELEVANCY-SESSION`、`SEARCH-FULLTEXT-SCORE-ROW-LIMIT` | `fulltext.sql:7`、`fulltext_bm25.sql:2,315–320`。分开核对会话变量、FLOAT 返回及单行检索的评分和排序。 |
| `SEARCH-FULLTEXT-INDEX-*`、`SEARCH-FULLTEXT-PREPARE-INDEX`、`SEARCH-FULLTEXT-COMPOSITE-KEY-WRITES` | `fulltext1.sql:5–15,25–51`、`fulltext2.sql:62–95,124–152,157–186,197–201`、`fulltext.sql:163–175`。分开核对 DDL、事务可见性、失败与重开；涉及已有业务数据或持久格式的方案先确认。 |
| `SEARCH-FULLTEXT-JSON-*`、`SEARCH-FULLTEXT-GOJIEBA-*`、`SEARCH-FULLTEXT-DATALINK-*` | `jsonvalue.sql:4–78`、`gojieba.sql:18–30,161–181,306–314`、`datalink.sql:1–24`。分别取证 JSON 值和短语、中文分词、阶段文件与 PDF、错误和写入原子性。资源和权限按各入口单列。 |

### 向量和数组组原件首轮人工审阅

`target/mo-regression/public-contract-inventory/vector-array-file-review/` 的正反索引关联固定的 20 对原件、52 条断言关系和 38 个行为编号；`file-contracts.tsv` SHA-256 `634412864d23de2b3ec9149f200a16cdf3a20b3f99aa64e5534d030fdc92bbad`。`identity.json` 按固定 Git 原件核验每对输入和预期的摘要，对应 `hot-cursor-suite` 全部 20 份正式报告：1,997 匹配、247 差异、2 忽略、0 异常。该轮只记盘点。`vector_ivf_membership.sql` 20/20、`vector_ivf_mode_advanced.sql` 41/41、`vector_ivf_pre_bloomfilter.sql` 33/33 只证明该候选的指定输出；仍须证实命中对应检索路径、会话开关和预算边界。

| 行为组 | 固定原件与下一项 |
| --- | --- |
| `VEC-*-DISTANCE-CONTEXTS`、`VEC-SCALAR-OVERLOADS`、`VEC-DIMENSIONS-NONFINITE-WIRE` | `vector_ivf.sql:15–142`、`vector_ivf_f64.sql:17–145`、`vector_func.sql:16–211`、`array.sql:61–99`。逐重载核对 F32/F64 的中间精度、SQL 类型、二进制交换、NULL 与非法输入；分开测投影、谓词、聚合和预处理。 |
| `IVF-DDL-*`、`IVF-TRANSACTIONAL-DML`、`IVF-ROW-MUTATION-KEY-SHAPES` | `array_index.sql:18–286`、`array_index_1.sql:18–286`、`vector_index.sql:150–211`。覆盖索引创建、失败与重建，分别核对三类主键的写入、回滚和已确认提交后的搜索；涉及持久格式或已有数据的方案先确认。 |
| `IVF-PREFILTER-*`、`IVF-RANK-*`、`IVF-REGULAR-INDEX-FILTER-COMBINATION` | `vector_ivf_membership.sql:20–104`、`vector_ivf_mode.sql:34–433`、`vector_ivf_retry.sql:10–255`。分开核对不同主键、过滤组合、会话默认与显式模式的优先级、重试，以及受限探测下的结果与计划。 |
| `IVF-HOT-*-CHUNKING`、`IVF-ENTRIES-DIRECT-*` | `vector_ivfflat_committed_search.sql:9–54`、`vector_ivfflat_inmem_search.sql:14–26`、`vector_ivfflat_entries_panic_repro.sql:96–151`、`vector_ivfflat_null_entry_panic_minimal.sql:24–59`。区分普通客户端的跨批、混合冷热检索和直接访问隐藏表的目录、权限及写入契约；后者先查实际开放前提，保留独立缺口。 |

`SNAPSHOT-READ-REVOKE` 与 `SNAPSHOT-READ-REPLACEMENT-GRANT`：`target/mo-regression/public-contract-inventory/snapshot-read-authorization/{mo,mors}.{log,exit}` 用普通 `sys:` 角色和独立管理员在固定 MO、普通 `7d6bdf42…` 上对照，两边退出 0。禁用权限缓存后，撤销表级 SELECT 在已开启的读事务内立即使历史 SELECT 返回 20101；回滚后当前和历史读取均拒绝。管理员将同名表重建为值 99，仅授予新表的 SELECT 时，两端都读到当前值 99；固定 MO 也能读历史值 10，候选依旧拒绝。显式授予 `archive.*` 后，两者历史读取均得到 INT 值 10。固定 `pkg/frontend/authenticate.go:6609–6624` 将查询计划的库名、表名和快照交给权限检查；候选 `engine/roles.rs::authorize_snapshot_select` 用冻结对象 ID 区分替换表。撤权行为已真实验证，仍待同件完整相关原件及协议预处理复验；同名授权为 `Gap`，扩大旧数据可见范围先确认。后续补普通角色服务端预处理、跨租户和库级授权撤销；保持当前保护。

### 悲观事务组原件首轮人工审阅

`target/mo-regression/public-contract-inventory/pessimistic-file-review/` 保存正反索引及逐对固定 Git 内容审计：42 对原件、52 条断言关系和 2 条前置关系，关联 47 个编号。`file-contracts.tsv` SHA-256 为 `c0c1d8c7c59910e0596d4e29114a6cd617cdc95d5c05b29a0f607d8bf39bec77`。行范围以索引中的固定原件为准。该轮仅识别部分契约；正式全套缺该域的 42 份比较报告，日志诊断及历史冻件的子范围证据均独立保留。下一步把锁历史按配置和冲突类型拆开，补每份原件其余断言、运行前提和候选实测。

`PESSIMISTIC-TXN-DROP-VISIBILITY` · **Gap，需先确认方案**：固定 tester 的 `ConnectionManager.java::reset` 关闭编号 1 起的连接，保留默认连接 0；`pessimistic_transaction/create_table.sql:14,63` 在默认连接设置 `autocommit=0` 并提交。`target/mo-regression/pessimistic-autocommit-chain/{mo,mors}-v2.log` 中，固定 MO `a7db832a…` 和候选 `359e56fa…` 均在 `COMMIT` 后保留 `@@session.autocommit='0'`，小事务的后续 `BEGIN` 均低于 1 ms。执行 `drop_table.sql:9` 时，固定 MO 在事务内接受删表，独立连接提交前仍读到旧表，提交后查询返回 1064；候选返回 1235，另一连接在提交后仍能读到旧表。两端独立连接均读到同一事务提交的另一张表的合成写入。拟让目录删除进入事务写集，覆盖提交、回滚、可见性、撤权、进程恢复和重开，沿用现有持久格式；实施等待授权。

`PESSIMISTIC-BEGIN-PRIOR-PUBLISH` · **Gap**：将 `dedupjoin.test:11–15` 的原语句放回同一个手动提交会话后，两端都暂存 1,000,000 行，下一文件第 8 行的 `BEGIN` 在固定 MO 约 8.25 ms，`359e56fa…` 约 6 秒后返回 2013；`pessimistic-autocommit-chain/mors-million-strict-before.exit=1`。诊断客户端将该条的等待放至 45 秒，实际约 34.31 秒返回成功；原 6 秒测试规则保持。`mors-million-long-instance/begin.sample` 的 SQL 线程 1,456 样本进入 `Session::finish_transaction → commit_sql_write`，其中 1,451 个进入 `apply_cancellable_sql_column_rows`；RocksDB 锁追踪和事务写批组装在栈内。这复现了正式 `BEGIN` 超时的发布机制，也与自读 INSERT 的提交热点重合。第二轮长等待 `mors-million-long-eq.exit=0`，`BEGIN` 在 25.13 秒返回，独立连接在提交后分别点读到首、中、尾主键 `1 / 500,000 / 1,000,000`；提交前目录不可见。首轮百万行 `COUNT(*)` 和另轮组合 `IN` 查询各有独立的 6 秒超时，另行分类。下一候选用同一 6 秒驱动复验，并独立核对 `ddl_retry` 清理和 DDL 能力差异。

`large-index-write-suite-032/tester.log` 把三种问题分开：`atomicity.sql:130` 的另一会话建库和 `ddl_atomicity.sql:135,142` 的外键增删各超过 JDBC 6 秒；`ddl_atomicity.sql` 自身耗时 36.376 秒。`dedupjoin.test` 到达后，第 2 行被显式事务建表限制拒绝，第 4、5、6、8 行 DEDUP JOIN 语法被拒绝；第 12–14 行无有效比较。90 秒是整域累计上限；目前证据未确定最后在执行哪条语句。同驱动隔离探针 `target/mo-regression/pessimistic-ddl-timing/{fixed-mo,indexed-candidate}.log` 复现三个等待：固定 MO `a7db832a…` 在 0.5 ms 内返回重名库 1007，外键增删分别约 11/6 ms 成功；普通 `22866ded…` 三条均在 6 秒后由客户端报 2013。写连接在两端仍能提交、表和父行均可读。候选静止时可成功增外键，无并发写即可推进；运行中 DDL 进入共用逻辑排他及写者准入。外键 DDL 与暂存父写的并行涉及持久约束和已在途写入，先交方案。DEDUP JOIN 的前置与逐步执行计时另验。

`DML-COLUMN-DELETE-LIMIT` · **Implemented，原件阻塞**：固定 MO `pkg/sql/colexec/limit/limit.go:66–91` 在达到上限后停止请求下游批次。`column-delete-limit/red.log` 的真实 Rust 会话语句从 4,096 行选三行时扫描了全表；普通列存有限 DELETE 改用同一视图的逐行选取，停止点位于谓词之后。仍在选行完成后应用所有变更；保持嵌套读取、有序和二级索引入口的原校验。`green-v2` 确认只访问 33 行，四个近邻 Rust 目标合计 72 项通过。冻结普通件 `538c310c…` 两次双连接确认事务内私有写、影响 3 行、回滚和提交，提交后总行数为 19,997、谓词匹配 1,815。`official-audit.txt` 核对 `delete_multiple_table.sql`（89 匹配 / 2 忽略）和 `metadata`（34/34）保持通过；`delete.test` 修前修后都在 90 秒内无正式文件报告，最后记录第 254 行；`delete_workspace.sql` 保持 10 匹配 / 8 差异 / 1 异常，首差仍是第 7 行的 8,192,000 行 INSERT。`bounded-delete-suite` 同字节正式回放退出 1；72 域、1,009 对原件、42,613 匹配、16,906 差异、695 忽略、25,248 异常、308 份无比较；DML 域前缀本次记录 2 份，上一件 6 份。`formal-previous-delta.json` 确认正式有比较及通过文件集合相同，克隆原件一条从异常转差异。整仓 `make check` 退出 0，门禁后有效源码差异与普通制品逐字节核对通过。`delete-jdbc-timeout-lines.txt` 对账两代原件的七次 JDBC 6 秒超时，首个是第 184 行自引用 INSERT；`tail-{reference,candidate}.log` 隔离覆盖第 237–256 行，DROP 与后续连接复用均成功。该链路与第 7 行工作区分开。下一项把可独立求值的 INSERT 源投影接入原格式的有界私有暂存，再单独测私有读和发布限制。[结果与证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#无序列存-delete-的有界选行)。

`OPT-COMPOSITE-INDEX-WORKSET` · **Gap**：`target/mo-regression/optimizer-budget-isolation/{mo,mors}-v2.{log,exit}` 在相同原件第 7–12 行及 6 秒驱动约束下，固定 MO 第 11 行接受 100,000 行，普通 `aafc5cfb…` 返回 `1037 secondary index write set exceeds transaction budget`，仅第 12 行的 50,000 行可见。去掉二级索引的同宽单主键与复合主键均可写 100,000；保留原复合及二级索引并拆成两个诊断语句也各写 50,000。第 20 行在修前原数据上快速返回空；补齐同一批键后约 1.75 秒读到固定 MO 的同一行。独立实例未复现正式域第 20 行的 6 秒超时，保留整域负载缺口；分批只用于归因。第 96 行另见显式事务 `SQL transaction workspace limit exceeded`；固定 MO 私有计数为零、外部保持 150,000、回滚保持外部值，客户端受影响行数为 100,002。候选拒绝后仍读到私有先前写入、外部未泄漏。`optimizer-budget-isolation/series-staging-formal-lines.txt` 对账最近两代正式前缀：`index.test:20` 都是返回零行的比较差异；实际记录 JDBC 6 秒超时的是 `blockfilter.test:11` 的百万行复合主键整数表达式 INSERT 及第 75 行的时间序列 → VARCHAR 主键 INSERT。第 96 行完整原文件为自动提交，独立显式事务是额外反例。`{mo,mors}-blockfilter-windows.log` 用固定原句和一致 6 秒驱动独立复现：固定 MO 第 11/75 行约 0.448/0.223 秒确认 1,000,000 / 525,601 行；`27513bee…` 两句均报 2013，外部在错误后读到 0，新连接仍可查询。下一项细分前两句的源物化、暂存和发布，再核对二级索引大语句去重、撤销和显式事务逻辑私有预算。

`FULLTEXT-AGGREGATE-MEMBERSHIP` · **Gap**：`target/mo-regression/fulltext-aggregate-membership/wire-audit.json` 对账热读和重名冻件的两套共 16 个隔离日志。固定 MO 独立建索引两种算法都读到 30,001，输出 `LIMIT 0` 为空；候选同样读对，未独立复现超时。重名件独立建索引无限制约 0.77–0.81 秒，紧接的 `LIMIT 1` 约 5.41–5.65 秒；同期后台冷块和热行混合可见，同一查询诊断记录 30,002 路（含单键回表）。内联入口同规模约 0.21–0.32 秒，1,000 行约 0.014 秒。两轮的日志与正式 suite 分开。下一项对比同一查询和冷/热布局，减少有序候选路径重复的单键目录访问，验证短语、排除词和 `LIMIT` 继续由聚合后控制。

`TXN-DDL-DUPLICATE-DATABASE-ADMISSION` 的默认 RC 真实客户端反例见 `target/mo-regression/duplicate-database-admission/{mo,mors}-reference-v2.{log,exit}`：两个探针均退出 0；固定 MO 的普通重名建库在约 0.45 ms 返回 1007/HY000 `database admission_probe already exists`，旧普通件设置 1 秒服务器锁等待后约 1.001 秒返回 1205。两端均拒绝未获 CREATE 权限的角色，写者提交后新表可读。固定 `pkg/sql/compile/ddl.go::CreateDatabase` 对已存在库在锁前返回，而成功的 `IF NOT EXISTS` 另走 `pkg/frontend/status_stmt.go` 的兼容模式与隐式授权，实测报告 1 行。该批先处理普通重名失败：鉴权后用当前可见目录拒绝，保留加锁后的创建检查。成功路径的影响行数、隐式权属和并发行为独立取证；其中持久权限行为先确认。`mo-reference-v4.log` 证明撤销显式 CREATE 权限后，固定 MO 同一连接仍返回 1007，新连接返回 20101；`mors-reference-v4.log` 两种连接均返回 20101。候选保留即时撤权。两个租户都能在自身目录创建同名库，并且第二租户读不到系统租户的私有表；固定 MO 返回缺表诊断 1064，候选返回 1146。参考 v4 的退出 1 来自探针当时把 1146 当作双方期望，原日志保留；独立的缺表错误码差异不影响普通重名修复。

重名建库的实现与定向状态：`target/mo-regression/duplicate-database-admission/red.exit=101` 精确复现 `1205` 对预期 `1007`；`green.exit=0` 确认已有库返回 `1007/HY000`，新库仍等待写者，持锁事务提交后原表可读且新库可建。`explicit-ddl.exit=0` 覆盖事务内 DDL 授权与回滚。方案实现于 Rust 会话鉴权及目录读取边界；锁内重查、显式事务、`IF NOT EXISTS` 和持久格式保持原样。固定 MO 的独立 JDBC 原件 `duplicate-db-fixed-mo-atomicity`、`duplicate-db-fixed-mo-database_operator` 分别为 210 匹配/12 忽略和 156/156，均退出 0。修前 `duplicate-db-before-atomicity/error.txt` 第 130 行记录 6,000 ms 后未返回结果；后续提交、删库仍出现在 `success.txt`。冻结普通件 `aafc5cfb…` 两次 PyMySQL 均退出 0，在持锁事务中约 0.091/0.080 ms 返回 1007；未授权连接仍拒绝，新建表在提交后可读，租户同名目录独立。`duplicate-db-after-atomicity` 为 179 匹配、31 差异、12 忽略、0 异常，`atomicity-window.txt` 核对固定 MO 与候选的 `success.txt` 六句窗口（分别第 107、97 行）；修前该窗口缺一条且第 130 行记录 6 秒超时。对比修前只增加该条严格匹配。`duplicate-db-after-database_operator` 保持 117 匹配、39 差异；第 215 行仍属于事务内先删后重建语义缺口，错误详情新增库名。`metadata` 保持 34/34。见 `official-audit.txt`、`line-audit-v2.txt` 及[候选身份和日志索引](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#普通重名建库的写者准入)。同字节 `duplicate-db-suite` 退出 1：72 域、1,009 对原件，42,613 匹配、16,905 差异、695 忽略、25,249 异常，308 份无有效比较。相对前件，已比较文件和已通过文件的集合不变；`database/new_database.test:21` 新增严格匹配。DML、optimizer、悲观事务缺正式报告的文件为 49/21/42，超时前完成记录分别为 6/7/21；最后记录到 `delete_workspace.sql:7`、`index.test:20`、`drop_table.sql:7`。`formal-previous-delta.json` 保留逐文件变化。全文 COUNT 两条本轮严格匹配，不能解释前件的 6 秒超时，继续用两种算法在隔离实例检查；本轮克隆第 52 行新增 JDBC 异常，单列待查。 同件 `make check` 退出 0：183 个 Rust 测试制品汇总 2,007 通过、0 失败、60 条件忽略，另有 113 项 Python、Go race/vet、恢复特性编译和普通构建。`check-audit.txt`、`complete.txt` 及 `sha256.txt` 核对同一产品源码、普通重建和正式套件制品。**普通重名准入与第 130 行窗口复验通过**；两份事务原件和正式套件仍未通过。

默认 RC 的 `{mo,mors}-rc-v1.{log,exit}` 均记录完整探针。`pessimistic-ddl-timing/` 再现普通重名 1007、外键增删成功和候选三处约 6 秒断连。`dedupjoin-phases/` 在隔离小输入上分别复现候选事务内无主键建表 1235 和 DEDUP JOIN 1064；自动提交创建同形表并装入 1,000 行正常。独立主键表的 `dedupjoin.test:12` 同形百万行 INSERT，固定 MO 约 0.22 秒确认 1,000,000 行，旧候选约 6 秒客户端报 2013，另一连接即时观察到零已提交行。参考第 13 行返回 1062（键 `1000000`），第 14 行计数 1,000,000。候选的 `independent_source` 仅接受通配符，原件直接投影 `result` 会错过既有列存批写入口。`dedupjoin-phases/{mo,mors}-projection-v1.{log,exit}` 用同一生成序列、独立空表对照：固定 MO 的通配符、列名和限定列别名均确认百万行；候选通配符约 1.42 秒确认百万行，两个直接投影均约 6 秒断连，另一连接即时读到零行。直接投影扩大既有块导入准入暂缓。`Engine::open_configured` 给新普通服务库选择格式 85；`column_catalog::publish` 首次写入块索引时升至 86，首次写入压缩 MCOL 时升至 87。将原走热行的 SQL 放进块导入会扩大自动升格范围，影响旧读者的版本兼容。拟先仅对已支持输出块格式的库复用既有批写，保留非空表、计算表达式、约束和旧格式的原路径；无迁移、无回填。默认格式 85 的百万行缺口须另验有界热行路径，或先获明确授权评估自动升格（原版本切回依赖旧数据目录或隔离逻辑导出导入）。草案尚未应用，正式整域超时继续独立核对。

| 编号 | 固定原件识别的行为 | 负责机制和下一步 |
| --- | --- | --- |
| `TXN-DML-COMMIT-ROLLBACK`、`TXN-FAILED-DML-STATEMENT-ROLLBACK` | 显式事务的 INSERT、UPDATE、DELETE 随提交发布、随回滚撤销；重复键或未知列失败后，可提交此前成功的语句。 | Rust 写入事务；固定基表和二级索引的前后精确值，区分 autocommit 开关、隐式状态和显式 BEGIN。 |
| `TXN-AUTOCOMMIT-WRITER-VISIBILITY`、`TXN-AUTOCOMMIT-READER-VISIBILITY`、`TXN-EXPLICIT-WRITER-VISIBILITY`、`TXN-EXPLICIT-READER-VISIBILITY` | 两个会话在 autocommit 关闭或显式 BEGIN 后读取未提交写入前后的行集合；另测读者自己持有事务。 | 固定 `pkg/frontend/txn.go::SetAutocommit` 与 `pkg/txn/client`，用固定 MO 悲观模式的实际隔离行为分开验 RC 和 SI。 |
| `TXN-WRITE-CONFLICT-RECHECK`、`TXN-UNIQUE-SECONDARY-DML` | 同行写入等待并在持锁事务结束后重验；二级唯一键处理默认值、NULL、重复和更新。 | Rust 加锁、约束和发布；分别核对成功、拒绝、回滚、等锁时限和重开。 |
| `TXN-TRUNCATE-CONCURRENT-VISIBILITY`、`TXN-TRUNCATE-CONCURRENT-WRITE`、`TXN-DROP-CANCELS-PENDING-DELETE` | TRUNCATE 在提交/回滚前后的双方可见性、并发 INSERT 恢复；同事务先删行再删表时提交和目录读取完成。 | 目录与事务发布；用双连接记录提交先后，并核对索引和自增。持久目录或格式变更须先确认。 |
| `TXN-DDL-COLUMN-REWRITE`、`TXN-DDL-TABLE-LIFECYCLE`、`TXN-DDL-DATABASE-LIFECYCLE`、`TXN-DDL-VIEW-VISIBILITY` | 事务内增改列、创建/删除数据库和表、创建视图，核对数据、可见对象和提交/回滚结果。 | Rust 目录和 DDL；先实测各操作的状态机与权限，涉及持久定义的实现先确认。 |
| `TXN-DDL-INDEX-IN-WORKSPACE`、`TXN-DDL-CONCURRENT-RENAME-REBIND`、`TXN-DDL-PREPARE-REBIND` | 同事务增列后建索引；并发改名时旧列更新失败、新列可用；预处理锁定读在改类型和等待后执行。 | Rust 目录版本、索引和绑定；核对取锁后重验、列元数据、执行时授权和索引重开。 |
| `TXN-DDL-FAULT-ATOMICITY`、`TXN-DDL-RETRY-ATOMICITY`、`TXN-DDL-EXTERNAL-RELATION-VISIBILITY` | 故障下表和库的互斥操作、重试后目录/数据读回，以及事务内外部表的跨会话可见性。 | Rust DDL、故障注入与数据交换；固定参考的故障点和文件输入分别取证，持久定义待确认。 |
| `QUERY-DEDUP-JOIN`、`QUERY-DEDUP-JOIN-LARGE-INPUT`、`TXN-BULK-INSERT-SERIES` | `dedupjoin.test:12–14` 的百万行写入是大输入连接的独立前置。固定 MO 悲观 RC 与 SI 的 `target/mo-regression/dedupjoin-phases/mo-semantics-{rc,si}.log` 一致：返回右边未冲突的行，左边补 NULL；右输入空集返回零行；左侧内部重复本身允许，右侧内部重复或两侧键重合报 1062。单侧过滤在重复检查前生效；复合条件可排除单列重合。 | 固定 `pkg/sql/colexec/dedupjoin` 与 `rightdedupjoin`，先补 NULL 与组合键元数据、错误顺序和乐观模式，按绑定、重复检查及受限内存执行分别复验。直接投影批写单列。 |
| `TXN-INSERT-EXPRESSION-VALUES`、`TXN-FAILED-BULK-DUPLICATE` | VALUES 中表达式的目标列赋值；大批重复主键失败后原行数保持且可完成事务。 | 绑定与写入；固定小/大规模和事务内/外的错误、受影响行数与读回。 |
| `TXN-EXPLICIT-TABLE-LOCK-LIFETIME`、`TXN-EXPLICIT-TABLE-LOCK-ROLLBACK`、`TXN-SAVEPOINT-ROLLBACK` | 显式事务中的读写表锁、UNLOCK、提交和回滚；保存点后的部分撤销。 | 固定 `pkg/sql/plan/build_ddl.go::buildLockTables` 与会话事务路径；补第二会话、失败后复用及回滚后的锁释放。 |
| `TXN-ROW-LOCK-FILTERED-SET`、`TXN-KEY-PARTITION-LOCK-PREREQUISITE`、`TXN-ROW-LOCK-RELATION-PROVENANCE` | 过滤后的行集合、KEY 分区表构造前置，以及视图/派生表/CTE 的回溯行锁。 | 下文的历史子范围保留原冻件；分区目录和路由设计待确认。 |
| `TXN-DIAGNOSTIC-VIEW-SCHEMA`、`TXN-DIAGNOSTIC-LOCK-OWNER`、`OPS-TXN-FLUSH-VISIBILITY` | 系统与普通租户的诊断视图字段；活跃锁与事务所有者关联；事务内外 FLUSH 后的行可见性。 | 目录、权限和运维；分开验证数据、元数据和实际锁状态。 |
| `TXN-CLONE-SNAPSHOT-DEPENDENCIES`、`TXN-CLONE-COLUMN-REWRITE` | 快照克隆保留源定义中的依赖，改列后克隆读回对应版本的数据和列。 | 历史与目录；验各版本来源、权限与恢复，持久历史目录方案待确认。 |
| `TXN-RESTORE-EXPERIMENTAL-SEARCH-OPTIONS`、`TXN-RESTORE-HNSW-CATALOG` | 恢复历史索引时的会话开关、账号身份与恢复后的索引定义。 | 历史与检索；分别验系统会话和原件显式身份、实际检索及重开。 |
| `SEARCH-FULLTEXT-SYNC-BACKFILL-WRITES`、`SEARCH-FULLTEXT-ASYNC-CLONE` | 有数据表与空表上的全文索引创建、后续写入；异步全文索引改名及克隆后查询和定义读回。 | 检索与 DDL；分开验构建、发布、失败及重开。 |
| `SEARCH-HNSW-ALTER-TABLE-CONSISTENCY`、`SEARCH-HNSW-F32-FLAG-DEFINITION`、`SEARCH-HNSW-F64-FLAG-DEFINITION` | HNSW 与增删列的组合；F32/F64 的开关和建索引参数、SHOW CREATE 结果。 | 检索与列目录；分别核对两种精度、合法及非法开关、结果和恢复。 |
| `SEARCH-HNSW-F32-ASYNC-QUERY`、`SEARCH-HNSW-F64-ASYNC-QUERY`、`SEARCH-IVFFLAT-ASYNC-REINDEX` | F32/F64 异步索引的查询，IVFFLAT 异步索引及强制同步重建后的读回。 | 检索和异步任务；固定就绪条件、DDL 与状态，验证前后召回、并发和恢复。 |

### 租户组原件首轮人工审阅

`target/mo-regression/public-contract-inventory/tenant-file-review/` 保存正反索引：36 对固定原件、36 条首批关系、29 个行为编号。`file-contracts.tsv` SHA-256 为 `d08610279401bebd7e56317a9f06dffd3b3cbc9dfb0a25b1fbb75544f4d21f1e`。下表是首轮映射；同一原件内其余断言、配置、可达分支和候选证据还需拆分。系统会话恢复比较只证明编排覆盖。账号注释、状态和级联删除的产品实现仍受持久目录、权限及恢复的授权停点约束。

| 行为编号（首轮映射） | 固定 MO 源锚点 | 下一项 |
| --- | --- | --- |
| `TENANT-ACCOUNT-NAME-RESOLUTION`、`TENANT-ACCOUNT-NAME-VALIDATION`、`TENANT-ACCOUNT-ALTER`、`TENANT-DROP-DEPENDENT-OBJECTS`、`TENANT-PUBLIC-ACCOUNT-DIRECTORY` | `authenticate.go::InitGeneralTenant, doAlterAccount, doDropAccount`，`mysql_cmd_executor.go::handleShowAccounts`。 | 分开验账号名称解析和拒绝、状态及注释读回、删除带依赖对象的账号，以及目录结果的角色和行边界。 |
| `TENANT-USER-NAME-RESOLUTION`、`TENANT-USER-CATALOG-LIFECYCLE`、`TENANT-USER-LOCK-LOGIN`、`TENANT-USER-ROLE-DEPENDENCY`、`TENANT-DEFAULT-ROLE-ACTIVE-PRIVILEGES` | `authenticate.go::InitUser, doAlterUser, doDropUser, doSwitchRole`，账户和数据库的语句授权路径。 | 对照重名、引用角色、用户删除、锁定/解锁与已连接或重连状态；继续固定默认角色的前置和授权范围。目录探针只记录可见性和列类型，不记录认证载荷。 |
| `TENANT-CLUSTER-ROW-VISIBILITY`、`TENANT-CLUSTER-DDL-SCOPE`、`TENANT-RESERVED-SCHEMA-WRITE`、`TENANT-NAMESPACED-DDL-AND-READ` | `authenticate.go::isClusterTable, determinePrivilegeSetOfStatement, authenticateUserCanExecuteStatementWithObjectTypeDatabaseAndTable`。 | 以系统账号和两个合成普通账号分别验集群表定义、跨账号行过滤、保留 schema 写拒绝和同名普通库对象。 |
| `TENANT-ROLE-NAME-RESOLUTION`、`TENANT-ROLE-CATALOG-LIFECYCLE`、`TENANT-ROLE-GRAPH-GRANT`、`TENANT-REVOKE-ROLE-IF-EXISTS`、`TENANT-REVOKE-PRIV-IF-EXISTS` | `authenticate.go::InitRole, doDropRole, doGrantRole, doRevokeRole, doGrantPrivilege, doRevokePrivilege`。 | 拆出引用缺失对象、原子性、继承环和重复边；验拒绝前后目录与实际访问分别保持。 |
| `TENANT-SYSTEM-PREDEFINED-ROLE`、`TENANT-ACCOUNT-PREDEFINED-ROLE`、`TENANT-OBJECT-OWNERSHIP`、`TENANT-INHERITED-GRANT-OPTION`、`TENANT-INHERITED-RELATION-GRANT-OPTION` | `authenticate.go::GetAccountAdminRole, isPredefinedRole, checkRoleWhetherTableOwner, checkRoleWhetherDatabaseOwner, doGrantPrivilege`。 | 逐项验系统/普通管理员保护、活动角色与对象归属、表和视图的授权转授；覆盖撤权后的老会话与新会话。 |
| `TENANT-PRIVILEGE-CACHE` | `variables.go:1426–1443`，`mysql_cmd_executor.go:900–920`。 | 分开验证缓存开关、显式清理，以及 GRANT/REVOKE 对既有连接和第二连接的可见性。 |
| `TENANT-PUBLICATION-ACCOUNT-LIST`、`TENANT-CROSS-ACCOUNT-SUBSCRIPTION`、`TENANT-PUBLICATION-SUBSCRIPTION-DISCOVERY`、`TENANT-SUBSCRIPTION-LOCAL-AUTHZ` | `publication_subscription.go::doCreatePublication, doAlterPublication, doDropPublication, doCreateSubscription, doShowPublications, doShowSubscriptions`；授权沿 `authenticate.go`。 | 分开验发布账号集合、订阅发现和本地对象权限；对照列表调整、撤回发布后旧读与新连接读取。 |

### 快照身份与历史读取首轮人工审阅

`target/mo-regression/public-contract-inventory/snapshot-identity-file-review/` 保存 4 对固定 Git 原件与 9 条正反索引，`audit-v3.exit=0`；`file-contracts.tsv` 摘要 `d8918e00d18826753814200ca58db32ba5bcc7cb2da0517abc04f1caa1189529`。以下是盘点锚点。正式 `primary-catalog-suite-050` 对 `cluster/restore_dropped_account_with_account_sp.sql` 为 10 匹配、3 差异、21 异常；其余三份分别有 556、242、244 异常且无比较。

| 行为 | 固定原件和负责机制 | 下一项 |
| --- | --- | --- |
| `SNAPSHOT-ACCOUNT-IDENTITY-AT-CAPTURE`、`SNAPSHOT-DROPPED-OWNER-SYSTEM-READ` | `cluster/restore_dropped_account_with_account_sp.sql:7–20` 把写入身份、创建快照与删账号后的系统读取拆开。固定 `snapshot.go::doCreateSnapshot,doResolveSnapshotWithSnapshotName`；Rust `snapshots/v2.rs::create` 和 `engine/snapshot_query.rs::bind`。 | 两端独立确认账号名复用、快照 owner 稳定 ID 和系统读授权；在就绪候选上另验同名库与现态隔离。 |
| `SNAPSHOT-DROPPED-ACCOUNT-RESTORE-IDENTITY`、`SNAPSHOT-CLUSTER-RESTORE-IDENTITY-SETS` | `cluster/restore_dropped_account_with_account_sp.sql:22–25` 与 `restore_dropped_account.sql:349–379` 分别观察单账号和集群拓扑恢复。固定 `snapshot.go::getFromAccountIdAndToAccountId` 与 `checkRestorePriv`；Rust `snapshots/restore_scopes.rs::execute`。 | 首份第 22 行返回 `V2 source account identity changed`，第 25 行真实租户登录失败并使后续域连接失效。补行为涉及历史身份、凭证与对象归属，保留方案确认停点。 |
| `SNAPSHOT-IMPLICIT-OWNER-USER-ROWS`、`SNAPSHOT-OWNER-HISTORICAL-DIRECTORY`、`SNAPSHOT-OWNER-RESTORE-AND-RETAIN` | `nonsys_create_snapshot_without_account.sql:41–60` 分开历史基表、历史虚拟目录和恢复后仍可读快照。Rust 从 `engine/snapshot_query.rs` 解析历史数据；`engine/relation_catalog.rs` 的虚拟目录使用当前视图。 | 历史授权按 `snapshot_query.rs::bind → roles::authorize_snapshot_select` 复查当前角色和对象身份；补显式事务内撤权及同名对象重建，并将历史目录需求留在持久格式授权边界。 |
| `SNAPSHOT-SYSTEM-RESTORE-TO-EXISTING-ACCOUNT`、`SNAPSHOT-NONSYSTEM-TO-SYSTEM-REJECT` | `sys_restore_to_newnonsys_account.sql:21–42,350–361` 分开系统发起的目标账号恢复和普通源覆盖系统的拒绝。固定 `snapshot.go:758–845`；Rust `restore_scopes.rs::execute`。 | `target/mo-regression/public-contract-inventory/snapshot-existing-account-restore/{mo,mors}.{log,exit}`：同驱动隔离双账号，两端系统管理员均恢复至既有目标，源库保留现态 `live`，目标旧/新连接都读到快照 `frozen`，目标独有库被移除（1049），恢复的唯一索引拒绝重复（1062）。双方均拒绝普通源覆写目标和普通快照覆写 `sys`，拒绝后目标和系统标记不变。两项拒绝固定 MO 均为 20101、普通件 `7d6bdf42…` 均为 1235；记录为错误契约差异。下一项用源账号自行创建的快照对照跨账号拒绝优先级，再验角色与定义范围。 |

### 乐观事务组原件首轮人工审阅

`target/mo-regression/public-contract-inventory/optimistic-file-review/` 保存固定 Git 原件审计：22 对、23 条断言关系、19 个行为编号；`file-contracts.tsv` SHA-256 为 `134a40520ede95fb565c3a47b8dd450dec766844f35eeb48d4a177f5e898616e`。共用行为沿用上表编号，证据按乐观模式另验。固定 MO 的默认悲观 RC、显式快照隔离和乐观模式分别记录；上游注释和历史预期存在冲突时，以固定配置实测复核。首轮索引只计盘点。

| 独立编号 | 固定原件识别的行为 | 后续验收 |
| --- | --- | --- |
| `TXN-OPTIMISTIC-PRIVATE-PRIMARY-DUPLICATES` | `atomicity_1.sql:122–126`、`rollback_stmt.sql:13–21`、`rollback_stmt2.sql:4–13`、`rollback_stmt4.sql:18–29`：同事务内两次写同主键，分别观察提交之前、之后和二级索引状态。 | `atomicity_1.sql` 同形固定 MO 实测见下方暂存主键条目；其余形状需逐一复核配置、可见值和提交结果。 |
| `TXN-OPTIMISTIC-COMMITTED-KEY-CONFLICT`、`TXN-OPTIMISTIC-COMPOSITE-PRIMARY-CONFLICT` | `rollback_stmt4.sql:4–16` 访问既有键后出现提交诊断；`special.sql:6–14` 覆盖已有复合键、批内重复和前后读回。 | Rust 写入与提交校验；双连接区分事务启动时已存在、其他提交新增和本事务自写，保留错误及索引原子性。 |
| `TXN-OPTIMISTIC-PRIMARY-UPDATE-FINISH`、`TXN-OPTIMISTIC-WRITE-CONFLICT` | `conflict_transation.sql:17–30` 两事务更新到同一主键；`ww_conflict.sql:6–15` 两事务更新同一行。 | 按固定模式实测诊断出现的语句和提交先后，核对最终数据、重试和可继续使用的会话状态。 |
| `TXN-NESTED-BEGIN-RESTART`、`TXN-SESSION-AUTOCOMMIT-STATE`、`TXN-IMPLICIT-DML-COMMIT-ROLLBACK` | `autocommit.test:4–11`、`drop_table_truncate.sql:3–15` 连续 BEGIN 后读回；`autocommit_1.sql:8–29` 验变量状态及非法赋值；`autocommit_atomicity.sql:4–16` 验关闭自动提交后的提交和回滚。 | Go 会话状态与 Rust 事务边界；用两连接和实际重开区分读己之写、提交及回滚。涉及既有数据语义和持久变更先确认。 |

### 外键组原件首轮人工审阅

`target/mo-regression/public-contract-inventory/foreign-key-file-review/` 保存固定 Git 原件审计：17 对、29 条断言关系、25 个行为编号；映射 SHA-256 `d3b70d1d8c22bfe974cda7d21c425a5a8cbeb5e18901bce3ce2a6f2472ea4289`。首轮索引只计盘点。固定 MO 从 `build_ddl.go`、`build_dml_util.go::IsForeignKeyChecksEnabled` 追开关和约束计划；候选从 Rust `foreign_keys.rs` 追绑定、依赖、行检查及 DDL 保护。

| 行为编号 | 固定原件要区分的结果 | 后续验收 |
| --- | --- | --- |
| `FK-CHECKS-SESSION`、`FK-CHECKS-REENABLE-NEW-WRITES`、`FK-CHECKS-DEFERRED-PARENT-RESOLUTION` | 关闭检查时导入子表定义或数据；重新开启后，对已存在的父表恢复新写校验。 | 参考两连接开关隔离；重开后核对历史行、新孤儿写和批内失败。 |
| `FK-CHECKS-MISSING-PARENT-AFTER-REENABLE`、`FK-CHECKS-REPLACEMENT-PARENT-REBIND` | 被引用表缺失时的行为与同名父表重建后不同。跨库和双父表原件保留两种阶段。 | 分别验证 SHOW、父表形状不兼容、跨租户拒绝及原子重绑定；持久定义按前述方案待授权。 |
| `FK-PARENT-DDL-DEPENDENCY`、`FK-PARENT-DEPENDENCY-LAST-CONSTRAINT`、`FK-PARENT-DROP-DATABASE-SCOPE` | 父表 DROP/TRUNCATE、删除最后一条引用前后、同库与跨库 DROP DATABASE。 | 保留多个引用和复合依赖，失败后读回父子表与索引；库内级别和租户级别分别核对。 |
| `FK-DDL-RENAME-REFERENCE-UPDATE`、`FK-DDL-DUPLICATE-NAME-ATOMICITY`、`FK-TENANT-DDL-INDEPENDENCE` | 父子表与列重命名后仍检查引用；两项同名约束的 ALTER 失败；不同租户同名对象及重建各自独立。 | 同一真实驱动验证 DDL 前后、失败后重试、权限撤销与重开。 |
| `FK-DELETE-REFERENTIAL-ACTIONS`、`FK-PARENT-KEY-NOOP-UPDATE`、`FK-TYPED-KEY-NULL-AND-MISSING-PARENT` | RESTRICT、SET NULL 与 CASCADE；父键未变的 UPDATE；字符键、NULL 及不存在的父值。 | 按类型、动作和写语句区分错误、受影响行数、旧值与回滚。 |
| `FK-DELETE-PARALLEL-CASCADE`、`FK-UPDATE-MULTILEVEL-REFERENTIAL-ACTIONS`、`FK-DELETE-MULTILEVEL-REFERENTIAL-ACTIONS` | 三条并行级联删除均生效；多层约束覆盖更新与删除的动作传播。 | 加同一子行命中多边、传播中失败及回滚；数据语义变更先确认。 |
| `FK-SELF-REFERENCE-RESTRICT`、`FK-SELF-REFERENCE-MULTIPLE-EDGES`、`FK-SELF-COMPOSITE-NULLABLE-KEYS`、`FK-SELF-REFERENCE-REPLACE` | 自引用限制、多边、复合 NULL 键和 REPLACE 冲突。 | 分别对照批内后置父行、循环、NULL 和唯一冲突，验证失败前后状态。 |
| `FK-ALTER-ADD-VALIDATE-EXISTING-ROWS`、`FK-ALTER-DROP-DISABLES-CHECK` | 增约束校验表中已有行；移除约束后允许原先拒绝的新写。 | 先完成隔离参考对照，涉及持久定义或既有行的实现另获授权。 |
| `FK-CATALOG-SCHEMA-BY-TENANT`、`CATALOG-SHOW-FIELDS-BY-TENANT` | `mo_foreign_keys` 及其他系统关系的 SHOW COLUMNS / DESC，在系统和普通租户中各自检查。 | 分开核对列元数据、可见行和基表授权；系统租户与普通租户结果分存。 |

2026-12-12：local-dev 的现役 MOI 在两个独立空库均于第一张系统表建表失败，原版 MO 4.2.8 创建 226 张表。见[复现、对照与官方回放逐文件清单](../compatibility/results/2026-12-12-moi-bootstrap/README.md)及[Codex 修复任务](archive/2026-12-17/plan/moi-parity-repair-prompt.md)。

## 2026-12-10 全能力对齐第一批

冻结候选 `578cc73ba5ad256fc29afe32b12bf6fe4cd28594`；固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`、tester `309a0ca650e0c55e90292767fd61e4976818d66d`。本机证据在 `target/mo-regression/`：套件 `alignment-9UgX0W3f-suite`，候选 SHA-256 `44a57c71ee140d6d5cbe55ab7d1ba30af39545b7de8b6f38ad69c06e487369c0`。每个领域使用独立空库，`REPEATABLE-READ`，严格列元数据比较，领域预算 90 秒，客户端读取超时 6 秒；定向复跑沿用同一二进制及客户端设置，单文件预算 180 秒。

套件退出 1；72 个领域均有编排记录，1,009 份文件均在清单中。实际完成 59,683 条比对，41,999 匹配、17,684 差异；另有 1,078 忽略及 29,931 异常计数。文件状态为 190 通过、511 失败、7 上游忽略、230 异常、71 无执行覆盖记录。`dml`、`optimizer` 的领域进程超时且未落盘汇总，其中一些文件已在 `tester.log` 留下完成记录；`metadata` 被清理错误阻塞。完整覆盖状态和各文件证据分别见套件 `files.json`、`domains.json` 和 `first-mismatches.json`。这些计数描述回放，能力覆盖须按对外契约另验。

组合候选 `7aed8d448a0e842227088af12c4b919c17d8f59006680f338274df18180e4fc0` 的[固定输入回放与真实客户端证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md)已登记。套件 `publication-suite` 退出 1：72 个领域、1,009 份文件，45,016 条实际比较中 31,270 匹配、13,746 差异。目录 34/34；`dml`、`function`、`optimizer` 达到领域时间预算，301 份文件缺套件内执行覆盖。分别保留套件和同二进制定向报告。

下表的回放标签均以 `alignment-9UgX0W3f-` 开头。身份为隔离空库的系统管理员测试用户，除原文件显式创建的其他连接外。

| 能力或阻塞 | 原文件与首差 | 负责模块、状态和下一条验收 |
| --- | --- | --- |
| 系统库保护和测试库生命周期 | `metadata/information_schema.sql` 2 项和 `information_schema_statistics.sql` 32 项均匹配；`metadata` 回放仅在测试器的 `DROP DATABASE IF EXISTS information_schema` 处被拒绝，对照 `metadata-statistics` 退出 0。固定 MO `authenticate.go` 中 `DropDatabase` 的直接写标记和 `authenticate2.go::verifyLightPrivilege` 拒绝真实客户端改系统库；`zz_accesscontrol/inner_object.result:154` 也期望拒绝。 | 固定 MO `sys:root:moadmin` 与候选的 bootstrap 连接均返回 20101/HY000（`reference-probe`）。修复 tester 自动清理复用内置库清单；候选 `metadata-cleanup-fixed` 和固定 MO `fixed-mo-metadata-after` 均 34/34 严格通过。固定 MO 用原 tester 的 `fixed-mo-metadata-before` 同样被清理拒绝阻塞。自检覆盖大小写和普通库仍执行 DROP；`cleanup-authz-guard` 原文件主动 DROP 系统库的拒绝断言仍通过，该文件另有 28 项差异、16 项忽略。 |
| 列存表的 `mo_ctl FLUSH` 名称解析 | 固定 MO `pkg/sql/plan/function/ctl/cmd_flush.go:48–81` 按表 ID 或库、表及可选账号解析目标。`reference-probe/flush-column-mo` 中系统管理员两种按名输入均成功，普通账号被拒绝。`*-column-flush-before-*` 四份原文件和 `reference-probe/flush-column-before` 复现按名访问列目录时报 1235；按 ID 继续成功。 | Rust 管理命令与列目录，名称解析和本地提交屏障子范围 `Verified`。冻结 `df8a727d…` 已通过完整门禁，真实客户端验证短名、账号后缀、ID、普通租户拒绝和事务回滚；11 条原 SQL 严格匹配，5 条只剩列精度差异，4 条因上游 DATA BRANCH 缺表。见[逐行审计](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#列存-flush-按名解析)。物理封块、磁盘清理和跨节点控制单独验收。 |
| `mo_ctl` 的 wire 列定义 | 固定 MO 真实客户端 `reference-probe/set-subquery-mo/control-metadata.stdout`：FLUSH 与 CHECKPOINT 为 `VAR_STRING`、字符集 33、列长 4294967295；冻结 mors 的 CHECKPOINT 为 `BLOB`、字符集 46、列长 0。`diff_10.sql`、向量 NULL entries 用例期望 JDBC 精度 -1；`diff_7.sql`、`clone_appendable_obj.sql` 中的旧预期为 0。 | Rust 控制命令结果定义与 Go wire 映射，`Gap`。按固定 MO 实测统一核对文本和预处理；原文件间的预期差异分别保留，不修改测试器或结果。 |
| 会话空闲超时 | 固定 MO `pkg/frontend/server.go:661–733` 在每个命令读取前应用 `wait_timeout`，握手按 `CLIENT_INTERACTIVE` 取 `interactive_timeout`。`reference-probe/idle-timeout` 中默认 86400 秒的 MO 连接空闲 33 秒后可用，设置 `wait_timeout=2` 后空闲 3 秒断开；冻结 mors 默认 30 秒断开，拒绝会话设置，仍可执行下一语句。`function/func_mo.sql` 在域内回放出现连接已空闲 44.306 秒的清理错误，同 SHA 单文件无基础设施错误。 | Go 连接生命周期及 Rust 会话变量。`bb63ed11…` 的会话赋值、两变量读取、空闲断开、交互位、执行及收包期限边界为 `Verified`。两份原变量文件的会话断言通过，原函数域的清理断连消失；完整门禁和[客户端差分](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#mysql-会话空闲时限)已核对。全局持久设置、部署自定义上限、通用变量查询／赋值、二进制 PREPARE 诊断文本及 `net_write_timeout` 仍为 `Gap`。 |
| SET 用户变量的标量子查询 | 固定 MO `pkg/frontend/mysql_cmd_executor.go::doSetVar` 逐项求值更新；`reference-probe/set-subquery-mo` 验证单值、空集、多行报错、取多列结果首列和上一项变量可见。冻结 mors 的 `set-subquery-before` 对七条 SET 中子查询均返回 1235。`sequence/seq_func2.sql` 和两个 IVFFLAT 原文件有直接覆盖。 | Rust 会话变量求值和授权查询，`Gap`。复用查询的事务视图、鉴权、取消和预算。多列子查询取首列、后续项失败前序赋值保留，以及 MO 实测 SET 后回滚仍保留本事务写入，分别跟踪语义和安全边界。 |
| `mo_ctl` 磁盘清理控制 | `dml/checkpoint/checkpoint.test:48,50` 预期 DiskCleaner `stop_gc` 与 `start_gc` 成功，`dml-first` 返回命令不支持；30 匹配、2 差异、2 忽略。固定 MO `cmd_disk_cleaner.go:27–114`、`handle_debug.go:741–770`、`controller.go:483–548,576–598` 路由到删除回收定时任务、取消并排空已运行任务，以及重新调度回收。`reference-probe/disk-cleaner-contract` 实测重复停止成功，重复启动返回 20101/HY000 `duplicate job`，普通用户返回权限错误，CN 目标返回 20105/HY000。 | Rust 管理命令与后台列对象回收，`Gap`。MO 控制器日志证实停启进入实际管理路径；下一步用可回收对象证明停用期间保留、恢复后回收，覆盖运行中回收与快照保护。 |
| JOIN 驱动多表 DELETE | `dml/delete/delete.test:13` 的跨库 `DELETE ... USING ... JOIN` 被明确拒绝；`dml/delete/delete_multiple_table.sql:34` 的单目标 `DELETE t1 FROM t1 LEFT JOIN ...` 也被拒绝。分别见 `dml-stalled`、`dml-delete-multiple`。固定 MO `build_delete.go::buildDelete` 绑定目标，复用 `deleteToSelect` 生成待删行。 | Rust DML、JOIN 与事务写入，`Gap`。共享多表 UPDATE 的行键投影并把各物理表的删除送进同一外键和索引写入批次。定向内核覆盖双连接、索引、逐表授权和外键；官方回放与真实客户端证据见下。 |
| 大批量自读取 INSERT 与后续 COUNT | `dml-stalled` 约 99 秒完成，273 匹配、45 差异、22 忽略、8 异常。`delete.test:190,195` 的 `INSERT ... SELECT * FROM t` 触发 6 秒限制，之后第 192、197、199 行 COUNT 都返回 524,224，期望 8,387,584。JOIN 删除拒绝和大批量路径分别跟踪。 | Rust INSERT SELECT、事务写入及取消。客户端超时及下游行数差已复现；`reference-probe/large-insert-timed` 中 262,144→524,288 行耗时 9.635 秒，下一次翻倍耗时 25.190 秒；131,072 行的显式事务翻倍后回滚恢复到 131,072。优先定位来源物化、目标写入与 COUNT 三阶段的成本，保持写入边界及取消语义。 |
| 优化器统计表函数、聚簇键与领域计时 | `optimizer/associative.sql:34` 的 `table_stats(..., 'patch', ...)` 返回表函数未实现；`optimizer/blockfilter.test:6` 的多列 `CLUSTER BY` 定义发生语法错误。`optimizer-first` 17 条比对，`optimizer-slow` 约 34 秒；领域前五份已执行，`optimizer-stalled` 的 `group.test` 单文件约 35 秒完成。 | Rust 表函数、DDL 和查询规划，各为独立 `Gap`；基线有累积耗时与报告丢失。分别比较统计的读写与重置、聚簇键定义和可观察的数据/计划行为；超时单列。 |
| `MAX` 未定型 `NULL` 的返回类型 | `function/func_aggr_max.test:2` 双方值均为 NULL，期望 JDBC `TINYINT` 宽度 8，候选给 `VARCHAR`。`function-timeout` 单独运行完成 213 匹配、13 差异、2 忽略，无 `synccommit` 基础设施错误。固定 MO `list_agg.go` 与 `type_check.go::fixedUnaryAggTypeCheck` 为极值聚合的未定型 NULL 选择第一个支持类型 `uint8`。 | Rust 聚合绑定与客户端元数据，`Gap`。对照 `MAX(NULL)`、`MIN(NULL)`、显式类型的 NULL、全 NULL 的列及 PREPARE 元数据；大 DECIMAL 的失败独立验证。 |
| 单表 `DELETE … ORDER BY … LIMIT` | `dml/delete/delete.test:99–100` 在组合候选报 1235；固定 MO `build_constraint_util.go:888–954` 把 WHERE、ORDER BY 和 LIMIT 传给同一删除选行计划。`reference-probe/delete-order-edge` 复现多键、NULL 顺序、参数、临时表和 LIMIT 0 校验。 | Rust 选行与原子写入。`ordered-target-delete` 第 99–100 行和真实客户端基本用例通过，已验证可见列、有界排序、预处理和回滚子范围。隐藏行标识序号仍为 `Gap`；原文件首差移至第 125 行的列存非主键自增。 |
| 列存非主键与多个 `AUTO_INCREMENT` 列 | `dml/delete/delete.test:125`、`auto_increment/auto_increment.sql:27`、`auto_increment/auto_increment_columns.sql:133` 均命中同一列存建表拒绝。固定 MO 客户端探针覆盖独立计数、显式高值、UPDATE、回滚、二级索引和 TRUNCATE。 | Rust 表定义、自治序列、并发写入与恢复。已验证逐列序列、唯一约束、快照数据和索引、重开，修后 `auto_increment.sql` 321/321、`update.test` 168/168。`LAST_INSERT_ID()`、快照恢复后序列分配块、重复键诊断及越界诊断仍为 `Gap`。DELETE 首差移到第 184 行批量自读取 INSERT。 |
| 索引定义与命名快照 | `snapshot/nonsys_create_snapshot_without_account.sql:618,644` 先加索引，再创建账户快照；`reference-probe/index-ddl-snapshot-before` 用合成表复现同一引擎停止。固定 MO `pkg/sql/compile/ddl.go` 的 ADD INDEX 处理与真实客户端 `index-ddl-snapshot-mo` 均支持该序列。 | Rust 二级索引 DDL、列目录与命名快照。ADD KEY 路由到 CREATE INDEX，回填索引并更新 SQL 目录；物理列目录保留创建时的索引副本。修复将 SQL 成员中事务可见的二级索引定义与物理代次分别冻结：索引增删后的快照与恢复子范围为 `Verified`：真实客户端与固定 MO 一致，三份原文件均通过 `sp16` 断言，四级恢复强杀通过。历史目录、集群表等剩余差异见[原文件结果](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#索引-ddl-后的命名快照)。 |
| 快照历史系统目录 | 两份非系统账号快照文件的第 48–51 行要求历史读取 `mo_tables`、`mo_database`、`mo_columns`。固定 MO `pkg/frontend/snapshot.go:1760–1798` 把历史时间点、租户和快照范围交给绑定器。`reference-probe/historical-catalog-mo` 显示账号、库、表三级快照都能读到快照时同租户其他库的目录；删表、删库和改列后仍读取旧定义，另一租户不可读取该快照。 | Rust 历史绑定和虚拟目录，`Gap`。`historical-catalog-before` 中账号快照读目录报 1146，表/库级报 1235，跨租户拒绝保留。当前 v88 表/库快照只保存目标库的成员，无法从现有成员恢复其他库的历史目录，也不能从实时目录补齐。完整方案需要冻结同租户历史目录元数据，和表数据的恢复范围分开；持久元数据方案及兼容策略须单独确认。 |
| 暂存事务的主键与二级索引校验顺序 | `optimistic/atomicity_1.sql:124` 的第二次同主键写入曾触发 `unexpected secondary index entry`；`reference-probe/index-duplicate-before-recheck` 用两个索引的合成表复现引擎停止和事务未提交。 | Rust 暂存列写。先解析主键身份，再检查普通索引完整性；重复键仅拒绝该语句，事务、引擎与重开保持可用，此子范围为 `Verified`。原文件第 125 行提交及清理恢复，第 124、126 行仍有乐观语义差异：固定 MO Optimistic/SI 提交同主键两行，默认悲观模式保留首行并返回 1062/HY000，mors 返回 1062/23000。乐观语义和 SQLSTATE 为 `Gap`。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#暂存事务中的重复主键)。 |
| 列存锁定读的过滤行集合 | 固定 MO `pkg/sql/plan/query_builder.go` 在 WHERE 后加入锁算子，`pkg/sql/colexec/lockop/lock_op.go::performLock` 按过滤后的主键加锁。`pessimistic_transaction/select_for_update.sql:115–127,166–169` 用两个会话验证未命中写入。固定 MO 的真客户端对照另覆盖等待后命中集合变化、空集合及事务自身写入。 | Rust 读已提交行锁，有界列存整数范围加过滤的子范围已通过定向测试和冻结真实客户端差分；[官例与完整门禁](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#锁定读的首个独立阻塞)分别验收。有界纯主键比较合取见下项；其余未覆盖形状仍为 `Gap`。 |
| 无显式主键列存表的锁定读与自提交 INSERT | 固定 MO `pkg/sql/plan/build_insert.go:329–334` 排除用户 INSERT 列中的隐藏主键；`select_for_update.sql:196–205` 验证持锁时另一连接可插入并读回。真实客户端修前连已有唯一键的 INSERT 也等待。 | Rust 隐藏行锁、意向锁与普通唯一索引锁。冻结 `113f0de9…` 的第 204–205 行严格匹配；真实客户端和重开验证无冲突 INSERT 及重复键拒绝，完整门禁另记。第 271、280 行在冻结 `58dfd308…` 上已严格匹配；无主键表的其他谓词与显式事务写入仍为 `Gap`；自提交 DELETE 单列。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#隐藏行锁与普通自提交-insert)。 |
| 列存整数 `IN` 锁定读 | `pessimistic_transaction/select_for_update.sql:350–358`；固定 MO 在有无二级索引时均允许不同主键的 INSERT 和未命中行 UPDATE，命中行的 UPDATE 和空结果时的 DDL 等待。 | 冻结 `d426e9f4…` 在无 NULL 有界整数列表上通过双连接、重开、原版第 357–358 行和两个守护文件。含 NULL 的返回行差异和其他形状仍是 `Gap`。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界整数-in-与空结果-ddl)。 |
| 列存二级索引 `BETWEEN` 锁定读与并发写 | `pessimistic_transaction/select_for_update.sql:447–461`；固定 MO 允许锁定结果外的 INSERT 和显式事务 UPDATE，命中行的 `LIKE` UPDATE 等待。 | 冻结 `d8e6afaa…` 的有界整数 `BETWEEN` 锁定读和非主键暂存范围 UPDATE 通过真实客户端与原版第 451、461 行；命中行冲突、索引原子提交和重开均已验证。空二级范围的加列和 TRUNCATE 仍为 `Gap`。[双连接对照](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#后续二级索引-between-的对照)。 |
| 列存有界纯主键比较合取的锁定读 | 固定 MO `pkg/sql/plan/query_builder.go::collectLockTargets`、`pkg/sql/colexec/lockop/lock_op.go` 对实际命中行加锁。真实双连接确认边界、间隙和命中行的不同锁行为；固定原版缺这组三项并发断言。 | 冻结 `aaf5dfa7…` 通过三项 DML 差分，命中同行写入仍等待；三份原版逐条结果保留。独立 `DROP INDEX … ON` 在空结果下仍等待，为 `Gap`；保留 `ADD COLUMN` 与 `TRUNCATE TABLE` 等待语义。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界纯主键比较合取)。 |
| 无显式主键列存表的并发 DELETE | `pessimistic_transaction/select_for_update.sql:469–508`；固定 MO 对已锁行等待，对不同隐藏行的显式及自提交删除均可在放锁前完成。同值重复行按各自行身份删除；显式事务可读到自己的删除，另一连接仍读到原行，回滚恢复。 | Rust 隐藏行读锁、原生和暂存删除。冻结 `2603a33d…` 的有界自提交 DELETE 通过真实客户端、重开、原版第 503、504、507 行和完整 `make check`；冻结 `e4c172f7…` 的有界显式 DELETE 已通过真实三连接、保存点、重开和提交前后进程强杀，完整门禁被历史延迟 FIN 释放超时阻塞。其他无主键写入和复杂 DELETE 仍为 `Gap`。[显式 DELETE 证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#无显式主键列存表的暂存-delete)。[三连接对照](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#无显式主键-delete-的独立对照)。 |
| 预处理 `IN` 删除与整数算术锁定读 | `pessimistic_transaction/select_for_update.sql:698,722`；固定 MO 允许不命中的整数列表删除及算术谓词不匹配的点写，实际命中行仍冲突。 | 冻结 `bd7def7b…` 的有界列存子范围已通过真实客户端、重开和原版两行及三个邻近断言。其他表达式形状及显式事务的 `IN` 删除仍沿用原分类。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界整数-in-删除与算术谓词锁定读)。 |
| `EXISTS` / `IN` 锁定读只锁实际命中的外表行 | `pessimistic_transaction/select_for_update.sql:898–926`；固定 MO `pkg/sql/plan/query_builder.go:3355–3376,5771–5816` 按 WHERE 改写后的左侧关系选择锁目标。 | 冻结 `907148b6…` 在两表各至多 256 行、简单正向谓词的范围通过真实客户端、重开、原版第 906、920 行及同冻结 `make check`。其他子查询形状仍为 `Gap`。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界子查询谓词锁定读)。 |
| CTE、派生表、视图 LIMIT 的锁定范围 | `pessimistic_transaction/select_for_update.sql:963–996`；固定 MO 对命中行锁定，排除 LIMIT 之外的行，普通 JOIN 两侧按参与结果的基表行锁定。 | 冻结 `26102319…` 的有界列存子范围为 `Verified`：真实 MySQL 客户端 34 项与固定 MO 一致，原版第 969、994 行及两条读回新增匹配。顶层正数 LIMIT 保留截断前的行锁，LIMIT 0 不取行锁。超预算、聚合、DISTINCT、表达式子查询等继续按原分类；直接 JOIN 持久视图仍为 `Gap`。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#limit-视图派生表和-cte-的锁定读)。 |
| 递归 CTE 的锁定读诊断与普通读 | 固定 MO `pkg/sql/plan/query_builder.go:2647–2665,4597–4660`；`pessimistic_transaction/select_for_update.sql:984`。 | 冻结 `302b91bd…` 在直接引用、单声明及单递归成员的形状返回 `20105/HY000`，真实客户端与官方断言通过。递归查询执行及其余形状仍为 `Gap`。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#递归-cte-锁定读诊断)。 |
| KEY 分区表、目录和重开 | 原版 `pessimistic_transaction/select_for_update.sql:542`；固定 MO 支持建表、分区目录、普通字段更新、回滚与重开，主键改变诊断需独立确认。 | 冻结 `2603a33d…` 建表报 1064；`Gap`。涉及持久目录及格式，待确认后接入解析、分区身份与路由生命周期。[真实客户端](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#key-分区表的持久目录与回滚边界)。 |
| `COM_SET_OPTION` | 固定 MO `pkg/frontend/mysql_cmd_executor.go:3736–3741,4273–4292`：选项 1 清除连接多语句标志，其他请求保留原值，所有请求返回 OK。 | Go 命令分派。`86ad0e95…` 的命令确认和标志行为 `Verified`。两种握手请求下 12 帧和 6 次 C 客户端选项调用成功，后续 PING 及单语句可用；OK 包扩展字段仍有差异。[对照](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#com_set_option-命令)。 |
| 文本多语句 | 固定 MO 广告 `CLIENT_MULTI_STATEMENTS`；客户端请求位为 0 或 1、及发送关闭选项后，文本查询均返回两组结果。后句运行错误保留前序结果并截断；整包语法错误不执行首句写入；二进制预处理报 20105/HY000。候选对有效文本和预处理批次均报 1235/0A000。见[真实客户端对照](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#mysql-文本多语句参考契约)。 | Go 结果流和 Rust 会话，`Gap`。先做整包语法检查，再逐句执行并顺序发送结果；分别验证同连接授权、事务状态、运行错误截断和预处理拒绝。 |
| `WIRE-COM-QUERY-MULTI` · **Gap** | 固定 MO `pkg/frontend/mysql_cmd_executor.go:2475–2505,3421–3501` 先解析整个 `COM_QUERY` 请求，再逐条执行；`pkg/frontend/session.go:1762–1772` 为中间响应设置 `SERVER_MORE_RESULTS_EXISTS`。 | `target/mo-regression/wire-multi-contract/{mo,mors}.{jsonl,exit}`：两边探针退出 0。固定 MO 在两种握手下都发送中间结果，即使执行过选项 1；后段语法错在第一结果前报 1064，运行时缺列在第一条写入成功后报 20301，尾部写入不执行。同一连接成功处理后续请求。`f3f36ec9…` 对有效多语句包报 1235，对语法错报 1064。固定参考混合 `CREATE/USE/SET/SELECT @wm` 返回 1105，单列跟踪。下一步在 Rust SQL 入口共用词法和整包语法检查，在 Go 逐条沿用当前会话和结果输出；补取消、空包、预处理拒绝和两种驱动的状态位对照。文本批次有真实驱动探针，`prepare/prepare_transaction.sql` 是单语句预处理近邻。 |
| `WIRE-FIELD-LIST-SESSION` · **Implemented** | 固定 MO `pkg/frontend/mysql_cmd_executor.go:3625–3634`。原普通 `194a3577…` 返回 1235；固定 MO 无库返回 1046/HY000，有库返回空 EOF，事务和自动提交位随连接状态，且表名、通配符和无 SELECT 的角色都沿用这一路径。C 客户端把空字段结果报告为 2008/HY000。 | Go 网关复用 Rust 会话当前库及现有状态位。普通 `f3f36ec9…` 六项 Go race、两次真实线包、15.1/15.2 双向混链通过；`metadata` 34/34，`database` 179/23/1（与上件一致）。同件 `make check` 已通过并完成源码和制品字节核对；正式 `field-list-suite` 退出 1，72 域和 1,009 对原件身份核对通过，三个领域超时、308 份无比较。`mysqlshow` 可通过 SQL 读到列表；Collation、Privileges 以及独立列目录授权仍为 `Gap`。见[证据](../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#字段列表使用当前库状态)。 |
| 停用的函数样例与孤立结果 | `function/udf.sql` 只有注释及空行，`function-empty` 零比对；同名历史结果文件仍在。套件另列只有结果文件的 `function/func_args_length.result`。 | 官方输入覆盖空白，`Unverified`。保留原文件，另用固定 MO 对照各 UDF 公开类型与执行权限；按实际函数签名补证据。 |

71 份缺执行覆盖记录的文件均已单独回放（已有标签加 `missing-001` 至 `missing-064`）：10 通过、60 失败、1 阻塞（`function/udf.sql` 零比对）。`isolate/records.json` 记录全部 254 份异常文件的独立回放：27 通过、227 失败，0 超时及漏报；其中 59 份仍有不完整执行、9 份有基础设施错误、224 份有比较差异（分类可重叠）。这些补充结果和套件原报告独立保留。`fixture-dump` 用原文件要求的合成身份回放 `optimistic/transaction_enhance.sql`，异常从 202 降至 1，剩余 64 项失败，首差为事务内列生命周期 DDL 拒绝。`fixture-root` 回放 `tenant/privilege/alter_user_password.sql` 为 65 匹配、5 差异，首差为未实现的 `ALTER USER` 选项。协议、权限、并发事务、恢复、工具、运维、集群和官方 SQL 未覆盖的契约继续按[对齐计划](archive/2026-12-17/plan/mo-capability-alignment.md#3-能力清单谁负责什么算覆盖)逐项取证。云或闭源行为在能取得对应契约与可用环境前保持 `Unverified`。

固定 MO 多表删除的参考锚点：`pkg/sql/plan/build_delete.go:25–96` 绑定目标并建立逐表删除计划，`build_constraint_util.go:888–954` 从原 JOIN/WHERE 投影，`build_dml_util.go:2822` 执行写前投影/去重，`pkg/frontend/authenticate.go:6559–6602` 对物理目标要求 DELETE、其他来源要求 SELECT。`reference-probe/delete-join-cte` 表明，单目标带 JOIN 而没有 `WHERE` 时，固定 MO 的 SELECT 只匹配键 1，DELETE 却删除键 1 和 3；CTE 与普通派生源均复现。`build_delete.go:69` 的清空表准入只检查目标数量、WHERE 和 LIMIT。`reference-probe/delete-join-truncate-control` 确认 `delete_opt_to_truncate` 默认启用，关闭后相同 CTE DELETE 保留未匹配的键 3，显式 `WHERE` 的 `USING` 形式在默认开关下也保留键 3。候选按 JOIN 匹配行删除；默认开关的差异单列为 `Gap`。`reference-probe/delete-join-contract` 记录 RESTRICT 拒绝后两张表保持原状；固定 MO 返回 20101/HY000，候选沿用外键 1451/23000。诊断与事务完整对齐均保留 `Gap`。

列存 CTE 候选 `af0591c90812555e661fb01f6bb31ac9cfa594c0a3c1bda8182facfd20a1d11a` 的 `column-cte-*` 回放（匹配／差异／官方忽略／异常）：`delete_multiple_table.sql` **89/0/2/0**、`delete.test` **289/28/22/9**、`func_aggr_min.test` **54/10/7/0**、`func_aggr_max.test` **214/12/2/0**、`metadata` **34/0/0/0**、`update.test` **159/9/17/0**。多表 DELETE 对照原基线消除 35 处差异；`delete.test` 第 46–47 行 CTE 写和后续查询通过，首差移至第 99 行 `DELETE … ORDER BY … LIMIT`，第 196 行新增超时相关差异。UPDATE 守护新增第 33–34 行 CTE 通过。真实客户端对照 `reference-probe/delete-join-column-final` 覆盖两种删除语法、预处理的回滚、外连接、同表别名和级联的 3 行影响计数；MIN/MAX 的类型、长度、标度及 `UNSIGNED`/`NUM` 匹配，mors 仍额外设置 `BINARY`。

`reference-probe/large-insert-cancel-phase` 中，冻结基线在约 1 秒断连后保持 262,144 行，约 6 秒断连后为 524,288 行。后者的同进程采样仍在 `commit_sql_write → Publisher::prepare_columns_many → apply_sql_column_rows`，即原生持久提交前的可逆逐行写入。确定性测试在写入第一行后注入取消：修前返回成功且 2 行受影响；改用自动提交语句的取消标记检查每行及回调结束边界后，返回 1317/70100，数据与二级索引保持，重试和重开得到预期值。显式 COMMIT、成对提交的已接管阶段和已进入原生持久提交的结果分类沿用原契约。大批量性能仍为独立 `Gap`。

**2026-12-03 W3A 施工状态：** ADR 0181 的 staged 私有工作区、事务工作区 32 MiB 硬上限和原子发布已接线，13 项定向验收通过，行锁回归两项旧语义断言失败，交付版本及完整指定回归尚待验证；实例级双层预算及三处进程强杀留待切片 2。

**2026-12-02 W3A 未完成：** SQL 服务已分离隔离级别显示与 RC 执行，但显式事务仍跨语句持有原生写资源。事务私有工作区、覆盖所有写形态的锁后重验、事务/实例写集预算及对应强杀恢复均待实现和验收。逻辑锁等待图已接入 holder 与 FIFO 边，锁定读的双事务死锁回滚有局部测试；写写死锁验收仍返回 1205。READ ONLY 访问模式及超时默认值候选见 [ADR 0154](adr/0154-transaction-access-mode.md) 和 [ADR 0181](adr/0181-single-node-pessimistic-rc.md)，不代表并发写已对齐。

Confirmed（读已提交语句快照与单写者等待，`b146818e…`）：固定 MO 的 RC 每语句快照推进和锁等待后重读已改编到 ADR 0124 的 redb 两态事务。RC 在每条命令刷新未升级快照，首次持久写等待活跃写者并响应取消与超时；SI 保留稳定快照和 20619。`SET TRANSACTION` 按 MO 只接受语法，实际隔离由显式服务配置或会话变量控制。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

同一最终候选回放五份未改官方原文件：悲观 FLUSH **35 成功/0 失败/0 官方忽略/0 异常/0 未执行**，悲观 WW conflict **59/0/0/0/0**，SET TRANSACTION **4/0/0/0/0**，乐观 FLUSH **35/0/0/0/0**，事务 PREPARE **101/0/0/0/0**，五份均严格完整通过且开启元数据比较，无解析或基础设施诊断，结果不加总。[逐文件证据与审计](mo-regression.md#2026-11-16-读已提交语句快照与单写者等待)。

本块接受 `read_committed_statement_refresh_subscope_accepted=true`、`read_committed_single_writer_wait_subscope_accepted=true`、`set_transaction_frontend_noop_subscope_accepted=true`，`selected_official_files_accepted=true` 仅限这五份文件。`multi_writer_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_deadlock_detection_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。自动提交及内部权限写仍立即冲突；行/表/范围锁、锁 owner 图、死锁检测、持久事务 ID、多写者语句合并、分布式事务、完整协议和真实持久恢复仍是缺口。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（有序多操作 ALTER 的统一 Schema／行键／索引／视图重塑，`23871f24…`）：固定 MO `buildAlterTableCopy` 的顺序 `CopyTableDef` 改写已改编到现有 Rust 行式事务。`ADD/DROP/RENAME COLUMN` 与 `ADD/DROP PRIMARY KEY` 先形成最终 Schema、行键、二级索引和多层通配视图写集，再做首次 redb 修改；后段语义失败不会留下前序变更。纯 RENAME 不扫描行，DROP/PRIMARY 复用两阶段索引重塑。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

同一最终候选回放四份未改官方原文件：Add/Drop Column **312 成功/154 失败/6 官方忽略/0 异常/0 未执行**，Primary **239/26/0/0/0**，Rename **184/85/0/0/0**，`ddl/index_metadata.sql` **89/0/0/0/0** 严格完整通过。Add/Drop 新增成功 4、丢失成功 0；Primary/Rename 成功日志逐字不变，Index 成功及空错误日志逐字不变。四份均开启元数据比较且无解析或基础设施诊断，结果不加总。[逐文件证据与审计](mo-regression.md#2026-11-16-有序多操作-alter-的统一-schema行键索引视图重塑)。

本块接受 `ordered_multi_operation_alter_subscope_accepted=true`、`final_schema_row_key_and_secondary_index_reshape_subscope_accepted=true`、`ordered_wildcard_view_reshape_subscope_accepted=true`、`late_validation_explicit_transaction_atomicity_subscope_accepted=true`。只有 Index 官方文件严格完整通过，三份 ALTER 文件及合范围未验收：`selected_official_files_accepted=false`、`multi_operation_alter_support=false`、`full_alter_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。

MODIFY/CHANGE、RENAME TABLE、多操作索引、外键、分区、自增类型转换、大语句、在线 DDL、事务隔离与锁、协议和真实持久恢复仍是缺口。最终 `make check` 仅在三项既有 Clippy 诊断处 exit 2，后续 workspace/Go 全量步骤未执行；三个既有非 ALTER 测试断言差异保留，未记为通过。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（标量数学共同重载与精确 DECIMAL 取整，`406e06eb…`）：固定 MO 的函数重载、`generalMathMulti` 常量刻度、整数/浮点/DECIMAL 算法和诊断已接入 `scalar_math.rs`、`decimal.rs` 及现有表达式 owner。SIN/COS/TAN/COT/ASIN/ACOS/ATAN/ATAN2、SINH/EXP、LN/LOG/LOG2/LOG10、DEGREES/RADIANS/PI/SIGN/POWER、SQRT 与 ROUND/CEIL/FLOOR/TRUNCATE 共用类型检查、定义域和溢出策略；动态或 NULL 刻度按 MO 拒绝。CEIL/FLOOR 的文本直接采用 ParseFloat 语义，精确 DECIMAL 不经过浮点中间值。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

同一最终候选串行执行 19 份 `func_math_*` 和两份 DECIMAL 官方原文件：17 份零忽略严格完整通过，ABS 与 ROUND 含官方忽略通过；FLOOR 为 **81 成功/14 失败/0 官方忽略/0 异常/0 未执行**，DECIMAL 为 **518/64/8/0/0**。全部 21 份均无未报告、解析或基础设施诊断，结果不加总；相对本块首轮候选新增成功 13 条、丢失成功 0 条。[逐文件证据与审计](mo-regression.md#2026-11-16-标量数学共同重载与精确-decimal-取整)。

本块接受 `scalar_math_common_overload_subscope_accepted=true`、`scalar_math_domain_and_overflow_subscope_accepted=true`、`constant_math_scale_validation_subscope_accepted=true`、`decimal_scaled_exact_rounding_subscope_accepted=true`、`scalar_math_text_parse_float_subscope_accepted=true`。17 份对应文件的严格验收为 true，ABS/ROUND 仅含官方忽略通过；FLOOR、DECIMAL 和 21 文件合范围未验收，`selected_official_files_accepted=false`、`full_expression_evaluation_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。

FLOOR 余下 13 条空来源 INSERT 的缺列默认值诊断及 1 条 DECIMAL→DATE 转换属于独立 owner；DECIMAL 仍有普通裸字面量、UINT/hex 赋值、科学计数比较、UNSIGNED DDL、DELETE LIMIT、CAST、聚合、EXPLAIN 和元数据缺口。完整 SQL mode、无符号 DIV、事务、协议、持久恢复及其他数学表达式组合未由本块关闭。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（单机 mo_ctl 持久化控制屏障，`21abb907…`）：FLUSH、CHECKPOINT、GLOBALCHECKPOINT 已接入现有 SYNCCOMMIT owner。FLUSH 在调用者事务 View 解析表 ID 或 `db.table[.account]`，三类命令随后验证 fresh committed redb read snapshot；现有 Immediate 写入提供本地持久化基础，不伪造 TN/S3 flush、checkpoint manifest 或跨节点状态。MO 形状 JSON、自动列名、duration 参数、PREPARE metadata 和跨账号目标有窄测；SIGKILL 后重开已验证已提交行。格式保持 v67，ABI 14，feature bits 31。

同一最终候选回放六份未改官方原文件：`optimistic/flush.test` **34 成功/1 失败/0 官方忽略/0 异常/0 未执行**，`pessimistic_transaction/flush.test` **33/2/0/0/0**，`subquery/subquery-with-in.sql` **714/0/21/0/0**（含官方忽略通过），`dml/checkpoint/checkpoint.test` **26/6/2/0/0**，`dml/replace/replace.test` **104/80/0/0/0**，`array/array.sql` **182/18/0/0/0**。六份均 0 基础设施及解析诊断，不加总；IN 相对上一交付仅新增第 1186 行 FLUSH，旧成功全部保留。

本块只接受 `mo_ctl_flush_committed_barrier_subscope_accepted=true`、`mo_ctl_checkpoint_committed_barrier_subscope_accepted=true`、`mo_ctl_globalcheckpoint_committed_barrier_subscope_accepted=true`、`mo_ctl_relation_id_and_account_target_subscope_accepted=true`、`mo_ctl_prepare_metadata_subscope_accepted=true`。`selected_official_files_accepted=false`、`full_mo_ctl_support=false`、`full_mo_ctl_flush_support=false`、`full_checkpoint_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。专用 FLUSH 文件仍有单 writer 并发 INSERT 及级联，CHECKPOINT 仍有 snapshot/DiskCleaner，REPLACE 和数组仍有其他能力失败；真实 TN/S3 屏障、跨节点控制、完整事务与持久恢复仍是缺口。进程强杀已测，真实断电、满盘和跨格式恢复未测。`make check` 在未改代码的三处既有 Clippy 告警处 exit 2；未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐文件证据与审计](mo-regression.md#2026-11-16-单机-mo_ctl-flush--checkpoint--globalcheckpoint-持久化控制屏障)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（IN 子查询括号集合形状与共同绑定诊断，`31d40397…`）：固定 MO 的括号 UNION 操作数、标量 IN 多列诊断及无表通配诊断已接入现有 Rust 解析和绑定路径。`sql.rs` 将该 IN 形状交给既有 `parse_query`，并把多层括号 IN 归一前移到解析出口；`bind.rs`、`query.rs`、`views.rs` 和防御性执行分支共用诊断。行值 IN 宽度、UNION 执行、MARK/NULL、OuterScope 与预算未改，无新增依赖、执行器、wire、spill 或格式变化，最大格式 v66。

同一最终候选回放未改 `subquery/subquery-with-in.sql`：**713 成功/1 失败/21 官方忽略/0 异常/0 未执行**，相对 `6b2c7a94…` 仅第 **10、11、33、34、553** 行新增成功，丢失成功 0、新增失败 0；第 **1186** 行 `mo_ctl FLUSH` 仍是唯一失败。`predicate_subqueries` 为 **21 通过、3 个既有失败**，`relation_catalog` 7/7、lib `sql::` 2/2 通过。make build、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、106094 行。

本块只接受 `parenthesized_union_in_subquery_shape_subscope_accepted=true`、`scalar_in_subquery_width_diagnostic_subscope_accepted=true`、`no_table_wildcard_diagnostic_subscope_accepted=true`。`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_subquery_support=false`、`full_wire_metadata_verified=false`、`mo_ctl_flush_support=false`；完整 IN/UNION 语法、通用诊断、真实 FLUSH、完整目录、索引大语句与 spill、事务隔离与锁、协议和持久恢复仍是缺口。既有索引/JOIN/CTAS/IN/UNION 子范围未改。JOIN/rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-in-子查询括号集合形状与共同绑定诊断)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（非唯一二级索引两阶段校验与分批维护，`886007ce…`）：固定 MO 的逐批二级索引投影、主表/索引删除后插入和有界写缓冲已改编到现有 Rust 行式写路径。`indexes.rs` 对超过原条数或编码字节预算的纯非唯一索引语句重新执行完整两阶段校验，`write.rs` 按索引和 4096 个行变更分块应用，每块最多 8192 条增删项，批路径在旧行仍在时先维护索引再写行。小语句和唯一索引保持原全量增量集、预算和写序；DDL reshape/backfill 不改。Rust 没有 MO 向量批、隐藏索引表或 S3 writer，本块不提供 spill、通用流式 DML 或完整索引写路径，最大格式 v66。

同一最终候选回放未改 `subquery/subquery-with-in.sql`：**708 成功/6 失败/21 官方忽略**，相对 `0d20a6c2…` 仅第 1123、1124 行新增成功，丢失成功 0、新增失败 0，剩余第 10、11、33、34、553、1186 行；`join/join.sql` **180/0/0**，成功及失败日志逐字一致。两份均 0 异常、0 未执行，不加总。核心 Rust 守护 **39 通过/0 失败/0 忽略**，lib 故障/强杀矩阵 1/1；`predicate_subqueries` 另有 19 通过及 3 个既有失败。make build、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、105905 行。

本块只接受 `bounded_nonunique_secondary_index_batch_maintenance_subscope_accepted=true`。`full_secondary_index_maintenance_support=false`、`secondary_index_spill_accepted=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`；既有 JOIN、CTAS、mo_indexes、数值赋值及 IN/UNION/REAL 子范围保持。完整二级索引批量维护、唯一索引大语句、DDL 大语句、spill、事务隔离与锁、协议和完整持久恢复仍是缺口。第 1124 行旧式类型标记差随级联失败消失，不证明完整 wire 元数据一致。rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-非唯一二级索引两阶段校验与分批维护)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（INNER JOIN 有界 Build/Probe 侧选择与配对发射次序，`4caaddeb…`）：固定 MO `determineBuildAndProbeSide` 的加权侧选择及 hashjoin 的 Probe/Build 配对发射次序已改编到现有 Rust 行式路径。`storage.rs` 在同一事务 View 上有界累计直接存储表的实际行数和编码行值字节，`join.rs` 对直接存储叶的等值 INNER HASH JOIN 使用 `rows*pow(bytes,0.1)`；左侧完整且右侧精确权重或真实下界更大时左建右探，其余保持原方向。每侧最多读取 1025 项，以 1024 为完整扫描阈值；编码字节与 MO `SizeMap` 单位不同，不虚构 `Outcnt`。既有 Build 物化、Probe 流式、桶内顺序、Top-N 和投影列序未改，无新执行器、依赖、wire、spill 或格式变化，最大格式 v66。

同一最终候选回放未改 `join/join.sql`：**180 成功/0 失败/0 官方忽略**，tester exit 0，整份原文件严格完整通过；相对 `5a869ebf…` 仅第 201 行新增成功，丢失成功 0、新增失败 0，第 176–178、187–188、192、199、200、203 行保持成功。`subquery/subquery-with-in.sql` **706/8/21**，成功及失败日志逐字不变。两份均 0 异常、0 未执行，不加总。定向 Rust **30 通过/0 失败/0 忽略**；make build、fmt check、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105625 行。

本块接受 `bounded_inner_hash_join_build_probe_side_selection_subscope_accepted=true`、`inner_join_pair_emission_order_subscope_accepted=true`、`join_official_file_strict_accepted=true`。`ctas_follow_on_join_accepted=true` 仅限未改 `join/join.sql` 第 199–203 行的既有 CTAS 行集及后续 COUNT/ORDER BY+LIMIT 配对结果；`full_ctas_support=false`、`full_join_support=false`、`full_mo_statistics_optimizer_support=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`、`full_mo_catalog_support=false`、`system_table_wildcard_support=false`。MO overlay 的运行时统计与实际交换为 `Unverified`，缺少 `usearch.h`/`xxhash.h` 及纯 Go 模式的既有 CGO 依赖；Rust 根因已由旧/新配对方向和官方结果确认。完整统计优化器、通用 JOIN/CTAS/子查询、spill、事务隔离与锁、协议和完整持久恢复仍是缺口；既有 Top-N、混合批次 CTAS、mo_indexes、JOIN 流式、数值赋值及 IN/UNION/REAL 等子范围未改。rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-inner-join-有界-buildprobe-侧选择与配对发射次序)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（有界 Top-N 并列键堆语义，`5742fda6…`）：固定 MO 的定容堆比较、严格堆顶替换和 `container/heap` Init/Fix/Pop 已改编到 `query.rs::select_rows_with`。有限 ORDER BY+LIMIT/OFFSET 的并列键只比较排序键，无界全排序保持原 sequence 决胜；流式输入、聚合、预算和提前停止不变，无新依赖、执行器、wire、spill 或格式变化，最大格式 v66。

同一最终候选回放未改 `join/join.sql`：**179 成功/1 失败/0 官方忽略**，`subquery/subquery-with-in.sql`：**706/8/21**。相对 `a9500010…`，两份成功日志逐字一致，新增成功 0、丢失成功 0、新增失败 0；JOIN 第 201 行仍因上游 JOIN 配对输入次序失败，subquery 成功及失败日志逐字不变。两份均 0 异常、0 未执行，不加总。定向 Rust **30 通过/0 失败/0 忽略**；make build、fmt check、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105487 行。

本块接受 `bounded_top_n_equal_key_heap_semantics_subscope_accepted=true`，范围仅为有内存边界的并列键比较、堆替换和截断次序。`join_official_file_strict_accepted=false`、`ctas_follow_on_join_accepted=false`、`full_ctas_support=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`。固定 MO 的 INNER JOIN build/probe 统计选择尚未改编；旧式 result 打印的类型标记差不是完整 wire 验收。完整 JOIN/CTAS/子查询、通用物理行序、spill、事务隔离与锁、协议和完整持久恢复仍是缺口；既有混合批次 CTAS、mo_indexes、JOIN 流式、数值赋值及 IN/UNION/REAL 等子范围未改。rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-有界-top-n-并列键堆语义)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（混合 INSERT 批次物理行集与无序 CTAS LIMIT，`581a072f…`）：固定 MO 的 8192 行 block 和 workspace 小批次合并边界已改编到 Rust 行式 redb 隐藏行键。无主键表按实际 INSERT 行数以 4096 为边界选择低段追加或 `1 << 62` 起始的大批次段，复用原二级索引、事务 View、扫描、LIMIT 和 CTAS；主键表不变，无新依赖、执行器、wire、spill、目录字段或格式变化，最大格式 v66。

同一最终候选回放未改 `join/join.sql`：**179 成功/1 失败/0 官方忽略**，仅第 200 行新增成功，丢失成功 0、新增失败 0；第 201 行保留并列键 Top-N 顺序和元数据差。`subquery/subquery-with-in.sql` **706/8/21**，成功及失败日志逐字不变。两份均 0 异常、0 未执行，不加总。定向 Rust **27 通过/0 失败/0 忽略**，含 16 组故障/强杀恢复组合；make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105347 行。

本块接受 `mixed_insert_batch_physical_row_set_subscope_accepted=true` 和 `ctas_unordered_limit_mixed_batch_row_set_subscope_accepted=true`，范围仅为上述隐藏行段及既有扫描/LIMIT/CTAS 行集。`full_ctas_support=false`、`ctas_follow_on_join_accepted=false`、`join_official_file_strict_accepted=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`。完整 CTAS/JOIN/子查询、通用无序物理行序、ORDER BY tie、spill、事务隔离与锁、协议和完整持久恢复仍是缺口；既有 mo_indexes、JOIN 流式、数值赋值及 IN/UNION/REAL 等子范围保持。rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-混合-insert-批次物理行集与无序-ctas-limit)。

Confirmed（mo_indexes 完整 15 列通配投影，`0496fcf5…`）：固定 MO 的 `genInsertMOIndexesSql` 与 `index_metadata.go` 使用同一 15 列索引目录布局。Rust 复用现有 Schema、目录行、持久 ID、租户可见性、事务 View 和扫描预算，`query.rs` 仅允许已完整的 `SystemTable::Indexes` 通过通配完备性检查；其他部分系统表通配及目录写入继续拒绝。无新依赖、执行器、wire、spill 或格式变化，最大格式 v66。

同一最终候选回放未改 `join/join.sql`：**178 成功/2 失败/0 官方忽略**，0 异常、0 未执行。相对 `a75338d…`，第 192 行新增成功，丢失成功 0、新增失败 0；第 176–178、187–188、199、203 行保持成功，第 200/201 行逐字不变。定向 Rust **18 通过/0 失败/0 忽略**，make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105094 行。

本块接受 `mo_indexes_wildcard_projection_subscope_accepted=true` 和 `mo_indexes_complete_15_column_projection_accepted=true`，范围是单来源通配及既有过滤/标量子查询路径的 15 列投影。`full_mo_indexes_catalog_accepted=false`、`full_mo_catalog_support=false`、`system_table_wildcard_support=false`、`join_official_file_strict_accepted=false`、`ctas_follow_on_join_accepted=false`、`full_wire_metadata_verified=false`。固定 MO 的 CTAS LIMIT 只截断上游 batch，无序行集依赖 Go block/batch 物理布局；当前 Rust 行式 redb 路径没有同构布局，本块未改行序或 tie。完整目录元数据、CTAS 后续结果、subquery 原 8 条、spill、事务隔离与锁、协议和持久恢复仍是缺口，既有 JOIN/IN/CTAS 等子范围未改。subquery、rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-mo_indexes-完整-15-列通配投影)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（子 JOIN 与派生表探测侧流式，`8541b50f…`）：固定 MO 的 hashbuild 构建侧批次保存及 hashjoin/loopjoin Build→Probe→Finalize 已改编到现有 Rust 行式路径。`join.rs::execute_node` 每个节点仅物化有界 build 侧，probe 侧子 JOIN 逐行接入父哈希桶或嵌套循环；RIGHT 建左探右，FULL matched 补行、残差复验和父子共享候选预算保持。`scan_with` 去掉派生来源的 JOIN 第二次收集并传播停止，派生执行器自身结果预算及 APPLY 收集边界不变。无新执行器、依赖、wire、spill 或格式变化，最大格式 v66。

同一最终候选回放两份未改官方原文件：`join/join.sql` **177 成功/3 失败/0 官方忽略**，`subquery/subquery-with-in.sql` **706/8/21**，均为 0 异常、0 未执行。相对 `dd72825…`，两份成功及失败日志逐字一致，新增成功 0、丢失成功 0、新增失败 0；join 第 176–178、187–188、199、203 行保持成功，第 192、200/201 行及 subquery 原 8 条逐字不变。定向 Rust **37 通过/0 失败/0 忽略**，make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105033 行。

本块接受 `bounded_nested_join_probe_streaming_subscope_accepted=true` 和 `bounded_derived_join_probe_streaming_subscope_accepted=true`，范围是有界 build、流式 probe 及父聚合/Top-N/LIMIT。新增守护覆盖 30005 行内层匹配、嵌套父 COUNT=30001、父 LIMIT 1 提前停止和派生 probe 的确定性 Top-N。build 侧、派生执行器结果、哈希构建、聚合状态及客户端结果仍受原预算；`nested_join_fully_streaming_accepted=false`、`join_streaming_spill_accepted=false`、`ctas_follow_on_join_accepted=false`。双侧全流式、通用 spill、完整 JOIN/派生表和 wire 未验收，完整 mo_indexes、CTAS 后续结果、subquery 原 8 条、事务隔离与锁、协议和持久恢复仍是缺口。既有最终 JOIN 聚合/Top-N、数值赋值、CTAS、SOME/ANY、WHERE/HAVING、IN/UNION/REAL 子范围保持接受。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-子-join-与派生表探测侧流式)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（JOIN 最终产出流式聚合与有界 Top-N，`b4acd343…`）：固定 MO 的 Build/Probe/Finalize、定容 Top-N 和 LIMIT ExecStop 已改编到现有 Rust 行式路径。`join.rs::execute_node` 最终通过 `RowVisitor` 接入 `aggregate.rs::execute_with` 与 `query.rs::select_rows_with`，保留哈希/嵌套循环、残差复验、外连接补行、APPLY 和候选预算。子 JOIN 输入继续有界物化，原聚合、Top-N 和结果预算保持，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`join/join.sql` **177 成功/3 失败/0 官方忽略**，`subquery/subquery-with-in.sql` **706/8/21**，均为 0 异常、0 未执行。join 成功日志逐字不变，新增成功 0、丢失成功 0、新增失败 0；第 192 行不变，第 200/201 行从 JOIN 中间物化预算错误改分类为 CTAS 物理行序导致的结果/元数据差，仍保留失败。subquery 成功/失败日志逐字不变。定向 Rust **36 通过/0 失败/0 忽略**，make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104905 行。

本块接受 `bounded_join_output_streaming_subscope_accepted=true`、`bounded_join_streaming_aggregation_subscope_accepted=true`、`bounded_join_top_n_streaming_subscope_accepted=true` 和 `join_limit_early_stop_subscope_accepted=true`，范围为最终 JOIN 到 COUNT/分组聚合、ORDER BY+LIMIT/OFFSET 和无排序 LIMIT。叶子/子 JOIN 输入、哈希构建、聚合状态和客户端结果仍受原预算；全管线流式、通用 spill、完整 JOIN 和 wire 未验收。官方 CTAS 后续 JOIN 结果差、完整 mo_indexes、subquery 原 8 条、事务隔离与锁、协议和持久恢复仍是缺口。既有数值赋值、CTAS、SOME/ANY、WHERE/HAVING、IN/UNION/REAL 子范围保持接受。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-join-最终产出流式聚合与有界-top-n)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（数值除法/取余结果的整数目标列共同转换，`fa16b07f…`）：固定 MO 的 INSERT SELECT 目标 `forceCastExpr`、浮点整数 `math.Round` 和范围检查已改编到 `schema.rs::coerce`。VALUES、INSERT SELECT 和 UPDATE 的共同写入边界将有限 `Cell::Float` 交给现有 `numeric_cast::cast`，复用有符号舍入、目标宽度检查、负值无符号拒绝和错误路径。现有 Float 除法、浮点取余、结果元数据、事务 View、鉴权、取消和预算保持，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`join/join.sql` **177 成功/3 失败/0 官方忽略**，`subquery/subquery-with-in.sql` **706/8/21**，均为 0 异常、0 未执行。相对紧邻候选，join 第 176–178 行恢复，新增成功 3 条、丢失成功 0 条、新增失败 0 条；第 192、200、201 行失败字段不变，仍分别是完整 mo_indexes 通配和 JOIN 4 MiB 中间物化限制。subquery 成功/失败日志逐字不变。定向 Rust **21 通过/0 失败/2 个既有条件忽略**，make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104832 行。

本块接受 `bounded_numeric_division_insert_assignment_subscope_accepted=true` 和 `division_remainder_integer_target_assignment_accepted=true`，范围仅为现有有限浮点 `/`、浮点 `%` 结果写入整数目标列，覆盖表列、常量、prepare、VALUES、INSERT SELECT 和 UPDATE。通用 DECIMAL 除法、完整 MO 算术类型提升、完整隐式转换、非有限值及完整数值 wire 未验收。既有 CTAS、SOME/ANY、WHERE/HAVING、量化 IN、epoch 比较、括号 IN、REAL、DML IN、UNION 和独立/相关 IN 子范围保持接受。完整 mo_indexes、JOIN 有界执行、subquery 原 8 条诊断/括号 UNION/二级索引预算及级联/mo_ctl、spill、事务隔离与锁、协议和持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-数值除法取余结果的整数目标列共同转换)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（CTAS SELECT 子句与 Schema 推导，`11e77ad7…`）：固定 MO 的 `CreateTable.AsSource`、`genAsSelectCols/buildTableDefs` 和 `Scope.CreateTable` 已改编到现有 Rust 查询与写入路径。CTAS 保留现有直接 SELECT 的 WHERE/ORDER BY/LIMIT/OFFSET，从查询推导持久 Schema，建表后在同一事务复用 INSERT SELECT；通配及未限定直接列保留 nullable/default/float display。原事务 View、鉴权、取消、写入和 JOIN 预算保持，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`join/join.sql` **174 成功/6 失败/0 官方忽略**，`subquery/subquery-with-in.sql` **706/8/21**，均为 0 异常、0 未执行。相对紧邻候选，join 第 199、203 行恢复，新增成功 2 条、丢失成功 0 条、新增失败 0 条；第 176–178、192 行失败字段不变，第 200/201 行仍由 JOIN 4 MiB 中间物化预算拒绝。subquery 成功/失败日志逐字不变。`insert_select` **6/6**、make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104709 行。

本块接受 `bounded_ctas_query_clause_subscope_accepted=true`、`ctas_limit_offset_query_clause_accepted=true`、`ctas_schema_inference_subscope_accepted=true` 和 `ctas_direct_column_default_inheritance_subscope_accepted=true`；既有 SOME/ANY、WHERE/HAVING、量化 IN、epoch 比较、括号 IN、REAL、DML IN、UNION 和独立/相关 IN 子范围保持接受。显式列定义/约束、集合操作来源、限定直接列默认值继承、完整 CTAS 类型/约束、无序扫描物理行序一致和后续大结果 JOIN 未验收。`full_ctas_support=false`、`ctas_follow_on_join_accepted=false`，完整 JOIN、子查询和 wire 未验收。数值 INSERT、完整 mo_indexes、诊断、括号 UNION、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-ctas-select-子句含-limitoffset与-schema-推导)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（SOME/ANY 量化比较与 WHERE/HAVING 聚合语义前置校验，`03b99395…`）：固定 MO 的 ANY/MARK 比较、WhereBinder 聚合拒绝和 HavingBinder 分组列约束已改编到现有 Rust AST 与子查询路径。等值 ANY 复用 IN 哈希/MARK，其余比较复用物化 rows 和比较预算；各查询自身的 WHERE 在参数与相关列绑定前拒绝聚合，HAVING 沿用既有 GROUP BY 检查。原 OuterScope、事务 View、鉴权、取消与预算保持，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **706 成功/8 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 第 746–753、944、952 行直接恢复，新增成功 10 条、丢失成功 0 条、新增失败 0 条，其余失败字段不变；join 成功/失败日志逐字不变。两项新增及八项既有 IN 守护、REAL 各 1 项通过，`aggregate` **10/10**；make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104476 行。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不转写为本块结果。

本块接受 `bounded_any_some_scalar_quantified_comparison_accepted=true` 和有界 `any_some_quantified_comparison_accepted=true`，以及 `where_aggregate_semantic_validation_accepted=true`、`having_group_column_semantics_subscope_accepted=true`；既有 IN、REAL、DML IN、UNION 与相关引用子范围保持接受。行值 ANY、ALL、完整量化类型系统、完整 HAVING/诊断、子查询、JOIN、DML、REAL、UNION、派生表及 wire 未验收。通配符文案、括号 UNION、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-someany-量化比较与-wherehaving-聚合语义前置校验)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（IN 量化左操作数形状与 epoch 时间数值比较对齐，`e085fa80…`）：固定 MO 在量化谓词展开前拒绝左操作数子查询，并逐列绑定比较；Rust 在 `bind.rs` 复用只读 AST visitor 实现共同拒绝，在 `expr.rs` 复用 epoch 微秒和 DECIMAL 比较支持整数/DECIMAL 与 DATETIME/TIMESTAMP 双向组合。原 MARK、物化、哈希回退、OuterScope、事务 View 与预算不变，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **696 成功/18 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 第 339、624、634 行直接恢复，新增成功 3 条、丢失成功 0 条、新增失败 0 条，其余失败字段不变；join 成功/失败日志逐字不变。八项 IN 相关守护及 REAL 各 1 项通过；make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104162 行。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不转写为本块结果。

本块只接受 `quantified_in_left_operand_shape_accepted=true` 和 `in_epoch_temporal_numeric_comparison_accepted=true`，既有括号 IN、REAL 声明、DML IN、UNION 对齐、独立/相关 IN 子范围保持接受；完整 IN 类型系统、ANY/SOME/ALL、子查询、JOIN、DML、REAL、UNION、派生表及 wire 未验收。DATE/TIME/浮点组合、HAVING 与诊断、括号 UNION、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-in-量化左操作数形状与-epoch-时间数值比较对齐)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（多层括号标量 IN/NOT IN 子查询形状归一，`bf843880…`）：固定 MO 递归 `select_with_parens` 保持括号子查询形状；Rust 在 `sql.rs::Bind` 将单元素且 Nested 链末端为 Subquery 的 `InList` 归一为 `InSubquery`，保留左表达式及 NOT。普通括号值和多元素列表不改，执行继续复用既有物化、MARK、哈希、OuterScope、事务 View 与预算，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **693 成功/21 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 第 1071、1072、1082、1083、1085、1086 行直接恢复，新增成功 6 条、丢失成功 0 条、新增失败 0 条，其余失败字段不变；join 成功/失败日志逐字不变。新增形状、相关 IN、UNION IN、独立单列/行值 IN、DML IN 和 REAL 定向守护各 1 项通过；make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104030 行。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不转写为本块结果。

本块只接受 `nested_parenthesized_scalar_in_shape_accepted=true`，既有 REAL 声明、DML IN、UNION 对齐、独立/相关 IN 子范围保持接受；完整子查询、JOIN、DML、REAL、UNION、派生表及 wire 未验收。第 553 行括号 UNION 解析、IN 类型扩展、ANY/SOME、HAVING 与诊断、1123/1124、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-多层括号标量-innot-in-子查询形状归一)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（REAL → DOUBLE 容器类型声明共同机制，`9fbf8c5d…`）：固定 MO 将 REAL 声明归一为 64 位 DOUBLE 并保留显示参数；Rust 在 `schema.rs` 复用 `Kind::Float`、`FloatDisplay`、赋值和持久路径，`sql.rs` 复用 DDL 浮点参数归一化，CAST 继续由 `numeric_cast.rs` 既有 REAL→FLOAT 负责。行值 IN、哈希、UNION、视图和重开路径未改，无新类型、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **687 成功/27 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 第 290 行直接成功，第 291–300、302 行共 11 条缺表级联恢复，新增成功 12 条、丢失成功 0 条、新增失败 0 条，其余失败字段不变；join 成功/失败日志逐字不变。`scalar_float` 3/3、固定浮点守护 1/1、release build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、103948 行。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不转写为本块结果。

本块只接受 REAL 作为 DOUBLE 的列声明、显示参数及现有执行复用子范围；完整 REAL 语义、类型系统、两文件合范围和完整 DML、子查询、JOIN、派生表及 wire 未验收。单列整数对 REAL 的 IN 类型扩展、ANY/SOME、双重括号、诊断、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-real--double-容器类型声明共同机制)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（UPDATE/DELETE IN/NOT IN 子查询共同机制，`e22f2639…`）：固定 MO 将 UPDATE/DELETE 目标列和原 WHERE 交给 SELECT 绑定；Rust 在行式写入路径复用既有子查询执行器，支持外层谓词中的独立及相关 IN/NOT IN。目标名/别名映射为 OuterColumn，持久 prepare、临时目标、显式事务和自动提交共用 selection 校验及执行器。独立哈希、相关按行求值、MARK 三态、事务 View、鉴权、取消和预算保持，无新引擎、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **675 成功/39 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 第 651/653 行直接成功，第 652/654 行结果级联恢复，新增成功 4 条、新增失败 0 条，其余失败字段不变；join 成功/失败日志逐字不变。新增 DML IN 2 项、JOIN 9 项和 relation binding 2 项守护通过；完整 `predicate_subqueries` 为 14 通过、3 失败，保留 EXISTS UNION 列数错误及两处 `rows_v1` 嵌套打开。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、103880 行。

本块接受 `bounded_update_delete_in_subquery_subscope_accepted=true`，既有 UNION、独立/相关 IN 子范围保持接受；两文件合范围和完整 DML、子查询、JOIN、派生表及 wire 未验收。外层 EXISTS/标量子查询、SET 标量子查询、INSERT VALUES、LIMIT、IN 类型扩展、ANY/SOME、REAL、诊断、双重括号标量 IN、CTAS、完整 mo_indexes、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-updatedelete-innot-in-子查询共同机制)。

以下为各自历史候选记录，不覆盖本次验收。


Confirmed（UNION 分支共同类型对齐，`444a0177…`）：固定 MO 的 `buildUnion` 列数检查、`coalesce` 类型推导及 CAST 对齐已改编到现有 Rust 行式递归 UNION。分支先按原事务 View 和鉴权执行，再在 DISTINCT/ORDER/LIMIT 与子查询消费前转换两分支行；相同类型、NULL、既有整数/浮点、DECIMAL 和文本/数值子范围复用原转换 owner。括号 SELECT 分支展开，首分支列名保持；OuterScope、MARK、独立/相关 IN 缓存未改，无新集合运算引擎、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **671 成功/43 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 10 条新增成功、0 条新增失败；原 UNION 类别仅保留第 553 行双重括号解析边界，其余 43 条失败字段不变。join 日志逐字不变。新增 UNION 2 项、相关 2 项、独立行值 2 项、单列 IN 3 项和 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 12 通过、3 失败，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、103615 行。

本块接受 `bounded_union_branch_type_alignment_subscope_accepted=true` 和括号 SELECT 分支子范围，既有独立/相关子查询子范围保持接受；两文件合范围和完整 UNION、子查询、JOIN、派生表及 wire 未验收。剩余 43 条包括 REAL 及级联 12、其他表达式/类型 15、诊断 10、结果/元数据 3、UNION 解析 1 和两个单项类别；DECIMAL+浮点、混合有符号/无符号整数、通用相关 UNION、双重括号标量 IN、LATERAL、REAL、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-union-分支共同类型对齐)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（相关子查询外层引用共同机制，`b1cc3765…`）：固定 MO 的 parent/`CorrColRef` 外层绑定已改编为 Rust `OuterScope` 链。本地列优先，限定/未限定引用可解析父级和祖级；相关子查询按当前外层行重绑定并执行，独立子查询保留物化、EXISTS 和 MARK 索引缓存。派生表内部保持非 LATERAL，HAVING 对外层列仍执行分组规则；原事务 View、逐来源鉴权、取消和资源预算不变。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **661 成功/53 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 59 条新增成功、0 条新增失败；原相关拒绝 50 条直接通过、8 条改由 UNION 或双重括号标量 IN 阻断，另有 9 条未限定外层名称错误通过，改分类未通过案例不计收益。join 日志逐字不变。新增 2 项相关窄测、独立行值 2 项、单列 IN 3 项和 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 10 通过、3 失败，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、103268 行。

本块接受 `bounded_correlated_outer_reference_subscope_accepted=true`，既有独立单列/行值 IN 子范围保持接受；两文件合范围和完整子查询、JOIN、派生表及 wire 未验收。剩余 53 条包括 REAL 及级联 12、UNION 11、其他表达式/类型 15、诊断 10、结果/元数据 3 和两个单项类别；通用 UNION、双重括号标量 IN、LATERAL、REAL、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-相关子查询外层引用共同机制)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（独立行值 IN/NOT IN 共同机制，`72955c7c…`）：固定 MO 的行比较展开和 MARK 三态已改编到现有 Rust 子查询缓存。多列非空可哈希行使用复合键 bucket，含 NULL 右行逐行残差复验；任一列确定不等优先于其他列 NULL，匹配优先于 UNKNOWN，NOT IN 只否定最终非 NULL MARK。不兼容类型回退原扫描与比较预算，单列路径、4 MiB 上限、取消、事务 View 和逐来源鉴权保持，无 spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **602 成功/112 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 原行值拒绝有 36 条转为成功、27 条仍由其他类别阻断、0 条新增失败；join 结果与失败字段不变。新增 2 项行值窄测、单列 IN 3 项和 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 8 通过、3 失败，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、102756 行。

本块只接受 `bounded_independent_row_valued_in_mark_hash_subscope_accepted=true`，相关外层引用、两文件合范围和完整子查询、JOIN、派生表及 wire 未验收。剩余 112 条包括相关引用 58、名称绑定 15、REAL 及级联 12、UNION 9、其他表达式/类型 9 和其他小类别；通用 UNION、REAL、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-独立行值-innot-in-共同机制)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（独立单列 IN/NOT IN 子查询有界哈希 MARK Probe，`52fa6603…`）：固定 MO 的子查询 MARK 改写和 hashjoin/loopjoin Build/Probe 已核对。Rust 在同一子查询物化缓存上建立一次 typed-key bucket，保留匹配、未命中、NULL 三态及桶内原比较复验；空集、重复键、null-only、有符号/无符号整数和有限浮点正负零有窄测。DECIMAL、JSON、向量、非有限浮点、混合运行时键及不兼容左值保留原扫描与比较预算。构建另有 4 MiB 上限和取消检查，无 spill。

同一最终候选回放两份未改官方原文件：`join/join.sql` **172 成功/8 失败/0 官方忽略**，原第 187–188 行进入成功日志；`subquery/subquery-with-in.sql` **566/148/21**，均为 0 异常、0 未执行。join 其余失败字段与上一候选一致；subquery 剩余为行值、相关、名称绑定、UNION、表达式/类型、诊断和结果差异等类别。其相对 11 月 13 日历史日志的成功 SQL 多重集新增 13、丢失 0 不归因于本块。新增 3 项窄测和 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 6 通过、3 失败，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、102466 行。

本块只接受 `bounded_independent_single_column_in_mark_hash_subscope_accepted=true`，两文件合范围和完整子查询、JOIN、派生表及 wire 未验收。相关/行值/多列子查询、通用 UNION、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-独立单列-innot-in-子查询有界哈希-mark-probe)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（JOIN 等值哈希候选工作路径，`85e5a953…`）：固定 MO 的等值条件拆分、hashbuild/hashjoin 状态机、残差复验及 FULL 匹配位图已改编到现有 Rust Node 树。可证明同键表示的 AND 跨侧直接列等值使用有界 Build/Probe；RIGHT 建左探右，其余建右探左，重复 bucket 保持原始行序，完整 ON 逐候选复验。混合数值、DECIMAL、BOOL、JSON、向量、不同精度时间及其他不安全共键表达式保留嵌套循环。

同一最终候选回放三份未改官方原文件：fullouterjoin 90/0、join 170/10、rightjoin 16/0（成功/失败），均为 0 官方忽略、0 异常、0 未执行。fullouterjoin 第 109 行和 join 第 185–186 行已进入成功日志，fullouterjoin 与 rightjoin 整文件严格完整通过。9 项 Rust 守护及 release build、fmt、inventory、定向 Clippy、diff check 通过，inventory 为 408 个代码文件、102206 行。严格库 Clippy 仍只在未改的 `sql.rs:900 collapsible_if` 失败。

本块接受有界等值哈希 JOIN 子机制，三文件合范围和完整 JOIN/派生表能力未验收。哈希构建、候选、输出与取消均有预算，无通用 spill。join 剩余子查询比较预算、完整 mo_indexes 通配、CTAS 及缺表级联和数值 INSERT 类别保持；NestedJoin alias、LATERAL/相关派生表、多来源持久视图、通用 EXPLAIN 与其他表达式类别也保持缺口。事务隔离与锁、协议、DDL/索引剩余能力和持久恢复继续按各自机制推进。三份结果不加总，leftjoin 和 from-subquery 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐文件证据与审计](mo-regression.md#2026-11-15-join-等值哈希候选工作路径)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（DROP/ADD PRIMARY 原子主键替换，`96ed07b1…`）：有序双操作主键替换、复合主键删成员后的剩余主键、类型化 rekey、二级索引和 mo_indexes/SHOW 同源投影已实施。固定 MO 计划重建和 copy 预检改编为现有 redb 事务内预检、写集准备和一次提交；无新依赖或格式版本。

同一最终候选的 `secondary_index_alter.sql` 58/0、`primary_key_transfer.sql` 33/0、`secondary_index_create.sql` 66/0 均零忽略完整通过，`index_metadata.sql` 86/3 仅保留 FULLTEXT 及 statistics/DROP 级联。17 项集成守护和 1 项故障恢复矩阵通过；release build、fmt、inventory 和 diff check 通过。严格 Clippy 在未改基线代码上的两个既有位置失败，未夹带清理。

本块不接受完整 ALTER 或完整主键/索引 DDL。其他多操作、单独 DROP PRIMARY、视图 nullability 全量迁移、FULLTEXT、会话变量/PREPARE、事务隔离与锁、协议和持久恢复仍按共同机制推进。create_index 与 join 未重跑，不更新旧计数；四份结果不加总，级联不算独立收益。未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-14-dropadd-primary-原子主键替换)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（非 LATERAL 派生来源 JOIN 共同机制，`adbc4015…`）：普通表与非 LATERAL 派生查询已共用有界 JOIN/逗号来源绑定、准备和物化，保留独立派生 schema/列别名、合并后 ON 绑定、同事务 View、逐对象鉴权、取消和连接预算。无别名派生输入可参与非限定绑定和通配展开；实现通过回调注入保持内核模块无环。

同一最终候选回放五份未改官方原文件，合计 **429 条、355 成功、74 失败、0 忽略、0 异常、0 未执行**。只有 `join/rightjoin.sql` 以 **16/0/0/0/0** 严格完整通过；from-subquery、join、leftjoin、fullouterjoin 分别为 **57/18**、**161/19**、**47/21**、**74/16** 成功/失败，五文件合范围未验收。24 项最小 Rust 守护及 build/Clippy/fmt/inventory/diff check 通过，inventory 为 405 个代码文件、98197 行。

剩余失败已逐行分类为表达式、文本/复合主键及级联、CTAS/EXPLAIN、`mo_ctl`、GROUP_CONCAT 修饰、USING/NATURAL、括号 JOIN 来源和既有候选对预算，不据此推算修复收益。LATERAL/相关派生表、混用逗号与 JOIN、多来源持久视图、通用 spill 和完整 wire 仍未完成；事务隔离与锁、协议、DDL/索引和持久恢复等硬域继续按各自机制推进。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐文件证据与审计](mo-regression.md#2026-11-14-非-lateral-派生来源-join-共同机制)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（TEXT 两文件块，`111d5f11…`）：未改 `dtype/text.test`、`dtype/text_1.sql` 在同一最终候选分别为 **103/0/0/0/0**、**268/0/0/0/0**（完整/忽略/失败/异常/未执行），原 34 新增严格完整 **2** 份。44 项 Rust 通过、1 个既有条件忽略，Go 7 项通过，build/Clippy/fmt/inventory/diff check 通过。

本块接受 TEXT 宽度、直接字符串常量 VARCHAR/CHAR(0) 元数据、混合 `+/-/*`、直接数字写入、三参数切片类型、CHAR/VARCHAR 与 TIMESTAMP CAST、UPDATE LIMIT、首次出现组序、RIGHT JOIN 右侧主序及 TEXT UNION/UNION ALL。其他 UNION 类型提升、INSERT SELECT UNION、持久 UNION 视图和通用 UPDATE 排序仍未开放；单机 staged 写入、权限、事务视图与预算保持，ADR 0122 不变。

最终候选只执行这两份官方原文件；其余 **1007** 份未执行，其中原 34 剩余 **32** 份。`string_expansion_stage_accepted=false`，完整 MO 替代和完整 wire 未验收，历史失败与其他已交付子块未重跑、不加总。未跑 make check、1009、历史长清单或全仓 Go 检查；未触碰现有 MO 容器或数据。[逐文件证据与审计](mo-regression.md#2026-11-14-text-完整两文件块)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（generate_series 原文件块，`c2eea141…`）：未改 `function/table_func_generate_series.test` 从旧候选 **29/27/0/0** 到最终 **56/0/0/0**，原 34 新增严格完整 **1** 份、剩余 **31** 份未在本候选执行。日期时间系列、固定种子随机表函数、相关整数 `CROSS APPLY` 与对应 EXPLAIN 已在该原文件边界内接受；20 项最小 Rust 守护及 build/Clippy/fmt/inventory/diff check 通过。

文本起止参数的计划输出为 VARCHAR，按起止文本最大 scale 显示；显式 DATE/DATETIME 参数保持 DATETIME。随机实现移植 Go `math/rand` 并保留 BSD 许可。APPLY 仅限一个存储左表和一个相关整数系列右来源，复用真实准备、逐表鉴权、系统表可见性、取消与 JOIN 预算；通用 `LATERAL`、`OUTER APPLY`、多左表 APPLY、其他相关表函数和持久表函数视图仍是缺口。未新增依赖、ABI、wire 结构或持久格式变化，格式保持 v64。

最终候选只执行这一份官方原文件；其余 1008 份未执行，字符串整块和完整 MO 替代未验收。首个 runner 启动超时及中间 55/1 候选均留档，不与最终结果加总。未跑 make check、1009、历史长清单、已交付 INSERT/JSON/LIMIT 子块、全仓 Go race/vet 或 make experiments；未触碰现有 MO 容器或数据。[逐文件证据与审计](mo-regression.md#2026-11-14-generate_series-完整原文件块)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（LIMIT/OFFSET 子块，`9b7c953d…`）：完整 UINT64 OFFSET、存储/派生/聚合/整数系列行流和稳定 Top-K 已实施，官方 `dml/select/limit.sql` 27/27。普通客户端最终结果预算保持；INSERT SELECT 仍保存转换行与序列化写集，无通用流式写集或 spill。以下历史候选中的系列十万行预检、派生累计物化及 INSERT SELECT 4/16 MiB 限制由 [ADR 0120](adr/0120-streaming-limit.md) 接续，不据此宣称完整大结果能力。


Confirmed（BASE64/SERIAL 与无别名单来源派生表，`46e2ad26…`）：在当前头先复现 `function/func_encode_decode.sql` **46/61/0/0**，实现后该原文件 **107/0/0/0**，新增严格完整 **1** 份，在原 34 外。与已通过的另一份 `func_decode_encode.sql` 不同。最终同一冻结二进制串行回放 **47** 份未改官方原文件，其中 **46** 份严格完整，旧 45 份在本候选直接重跑保持、不计新增；OCT **45/0/1/0** 仍含一条官方忽略、不算严格完整。原 34 在最终范围仍执行 **12** 份、新增 **0** 份，另 **22** 份未在最终范围执行；其余 **962** 份未在最终 47 范围执行，包含那 22 份，不相加。

用户可见变化：TO_BASE64/FROM_BASE64 支持既有有界文本转换、NULL 与无效编码；TO_BASE64 也接受向量原始小端字节。保留固定 MO 的标准有 padding 编码、解码忽略 CR/LF、允许非零尾部未用位、无效编码返回 NULL，以及 FROM_BASE64 按原输入 DecodedLen 返回整个缓冲区（padding/换行可能留下尾 NUL）的行为。内核返回类型为 TEXT/BLOB，沿用现有网关映射，不改 wire。SERIAL 任一值 NULL 则返回 NULL，SERIAL_FULL 编码 NULL；来源整数宽度/符号、BOOL、FLOAT32/64、DECIMAL64/128、文本/二进制及 VECF32/64 按固定 MO 元组格式编码，输出 VARCHAR 并保留任意字节。MIN/MAX 复用既有字节比较。SERIAL_EXTRACT(data, index AS type) 用真实 AST 保存目标类型；NULL 传播、负/越界索引诊断、固定类型不匹配诊断，以及 Varlena 按目标字节解释均有验证。小端向量使用安全字节读取，不按声明维度补字节。

单个非 LATERAL 派生来源现在允许省略别名，复用现有事务视图、权限/租户检查、八层深度与 4 MiB 物化预算；无别名来源只能使用非限定列名，重复列名仍拒绝。未新增派生表连接或 LATERAL 能力。SERIAL_EXTRACT 公开语法要求 AS 类型，直接公开内部三个参数的写法仍拒绝。

407 项构建输入冻结。固定 MO 编码方法仅替换分配器为 Go append，431 组编码与 Rust 原型及原型解码往返一致；其中两组 DECIMAL64 原始系数超出 SQL DECIMAL(18) 精度，未冒充可接受 SQL。429 组合法 SERIAL 样本及 274 组 Go 标准 BASE64/MO 缓冲区样本，共 703 组在最终生产 SQL 路径核对一致；未运行完整 MO 引擎。32 项不同 Rust 窄测（含未信任字节前缀、取消、预算、失败写入原子性、聚合、绑定、派生表和预处理），1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory、diff 检查通过；重复回放/测试次数不加总。inventory 为 398 个代码文件、91360 物理行，每个文件行数见 code-size-report.md。

`accepted_encode_decode_file=true` 仅指新原文件；`accepted_oct_file=false`、`selected_scope_accepted=false`（47 合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。SERIAL/提取限已验收的数值、文本/二进制和向量；日期/时间、JSON、DECIMAL256 等仍拒绝，不宣称完整 MO 隐式类型推断、批次错误顺序或完整元组类型。负索引、截断/未知格式和非有限/非整元素向量安全拒绝；目标 DECIMAL 采用声明 scale 解读编码系数。每值输入/输出限 4 MiB，循环分块检查取消，无新的持久化函数视图或存储格式。

本轮另行探索的 `function/func_like.test` **40/8/0/0** 未纳入最终范围、不提升：原行 13 值正确，但正确标签/BOOL 与旧期望标签/VARCHAR 冲突；原行 46–52 的七处 JSON_EXTRACT/JSON_UNQUOTE 仍未实现，不将 JSON 扩成共同前置。其余历史 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE、RTRIM/LTRIM/REPEAT/SPACE/SUBSTRING/LIKE operator/FIELD/TEXT 等未在本轮最终回放，不提升状态。OCT 的官方 issue#3156 忽略保持。

官方 case/result/resources、固定 tester、比较器和 wire 均未改；每份原文件串行独立引擎/JVM，不是跨领域端到端。metadata_compared=true、full_wire_metadata_verified=false。遵从用户要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments。新增 base64 0.22.1（MIT OR Apache-2.0，无新增传递依赖；纯内存转换，不新增 I/O/网络或凭证），复用既有预算与取消；NOTICE 保留 MO/FoundationDB 编码许可。无 ABI、持久格式、配置或部署变更，未触碰现有 MO 容器。编译接入失误、测试假设与更正均留在审计，不改官方 tester 迎合。

[逐文件、来源与审计](mo-regression.md#2026-11-14-base64serial-与无别名单来源派生表)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（SPLIT_PART 计数列转换与四文件验收，`5ebc737c…`）：当前头十份原文件基线中，另一个 SPLIT_PART 文件 **21/1/0/0**，HEX/INSTR/SUBSTRINGINDEX 三份已完整；后者只补验收、未重做实现。修复后同一冻结二进制串行回放 **46** 份未改官方原文件，其中 **45** 份严格完整，OCT **45/0/1/0** 仍含一条官方忽略、不算严格完整。仅新增四份完整验收，旧 41 份在本候选直接重跑保持，不计新增。原 34 在最终范围仍执行 **12** 份、新增严格完整 **0** 份，另 **22** 份未在最终范围执行；其余 **963** 份未在最终 46 范围执行，包含那 22 份，不相加。

用户可见变化：直接 SPLIT_PART 投影在拆分前先验证整数计数列的 UINT32 范围；后行负数会先于前行零值的拆分错误报出。signed INT8/16/24/32 负数按固定 MO 列转换诊断为 uint，INT64/UINT64 窄化沿用 uint32；NULL 计数跳过。仅限无 WHERE/LIMIT、一个直接 SPLIT_PART 加普通列/常量投影，前两参数为文本列或文本/NULL 常量、第三参数为直接整数列，带括号/别名可用。其他函数/多个 SPLIT_PART、计数表达式、过滤与 LIMIT 保持既有路径；不提前执行跳过分支或 EXISTS 投影。复用既有 scalar 拆分与 numeric_cast，不改变标量/参数负数诊断、输出元数据、预算、取消、失败写入原子性及持久视图 gate。未宣称通用向量执行、MO 批次划分或任意表达式错误顺序完成。

404 项构建输入冻结。840 组十种整数列宽、边界、NULL/零/负数/越界、行顺序与 NULL 文本在固定 MO 摘取 cast/SplitSingle、Rust 原型及生产 SQL 路径逐项一致；源码实验仅以等义 map 替代 NULL bitmap 类型，不改转换和拆分函数体，未运行完整 MO 引擎/优化器。13 项不同 Rust 窄测、1 项普通/预处理真实客户端及 build、库 Clippy、fmt、inventory 通过；重复测试次数不加总。原始 Go 摘取实验两次依赖编译失败与只读路径错误均保留在审计中。

`accepted_split_count_file=true`、`accepted_hex_file=true`、`accepted_string_instr_file=true`、`accepted_string_substringindex_file=true` 仅指四份新原文件；`accepted_oct_file=false`、`selected_scope_accepted=false`（46 合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。十份基线合范围仍未接受。RTRIM/LTRIM **152/2/0/0**、REPEAT **107/1/0/0**、SPACE **55/0/2/0**、SUBSTRING **255/4/0/0**、LIKE operator **156/4/0/0**、encode_decode **46/61/0/0** 均只在实现前已交付二进制复现，未在最终新二进制重跑、不提升。前五份仍是已登记元数据/测试器或跨能力缺口；BASE64/SERIAL 未实施。此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败及其他历史缺口不提升。

官方 case/result/resources、固定 tester、比较器和 wire 均未改；每份文件串行独立引擎/JVM，不是跨领域端到端。metadata_compared=true、full_wire_metadata_verified=false。遵从用户要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments。无新依赖、ABI、持久格式、配置或部署，未触碰现有 MO 容器。

[逐文件、来源与审计](mo-regression.md#2026-11-14-split_part-计数列转换与四文件验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（有界 OCT/IS UNKNOWN 与 LOCATE 验收，`e8c0e2dd…`）：当前头先复现 OCT **39/6/1/0**、LOCATE **95/0/0/0** 与 encode_decode **46/61/0/0**。修复后在同一冻结二进制串行回放 **42** 份未改官方原文件，严格完整 **41** 份；OCT 为 **45/0/1/0**，六处真实失败已消除，但保留一条上游忽略，**不算严格完整**。仅新增 LOCATE 一份严格完整验收（基线已通过，未重做实现）；此前 40 份在本候选重跑保持，不计新增、不跨候选加总。原 34 本次仍执行 **12** 份、新增严格完整 **0** 份，另 **22** 份未在最终范围执行；全部其余 **967** 份未在最终 42 范围执行，包含那 22 份，不相加。

用户可见变化：OCT 文本按 DATETIME(6)、DATE、signed i64 顺序解析；日期取年份，TIMESTAMP 按执行会话时区取年份。浮点采用与固定 MO printf 后 ParseInt/ParseUint 相同的取整与范围诊断，包含负零拒绝；输出保持 DECIMAL(38,0)。文本输入上限 64 字节，超预算明确拒绝；日期时间词法只扩展现有 parser 与固定 HH:MM:SS[.digits] 回退，未宣称覆盖 MO 全部宽松日期语法。IS UNKNOWN/IS NOT UNKNOWN 分别检查 NULL/非 NULL，返回 BOOL，保留子表达式错误，不做 truth 转换；普通/预处理、条件、聚合及 DML 共用 owner。新持久 OCT 与 UNKNOWN 视图仍拒绝，未改持久格式。

402 项构建输入冻结。336 组输入在固定 MO 摘取的 oct/octFloat/OctString、原日期 parser/decimal formatter 与 Rust 原型一致；生产 SQL 中 328 组相同，另 8 组由既有非有限参数或 FLOAT32 越界入口提前拒绝，**不是 336 组全路径一致**。源码实验未运行完整 MO 引擎/优化器。54 项不同 Rust 窄测、1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过；1 项要求 v60 reader 的既有条件测试未运行。

`accepted_locate_file=true` 仅指 LOCATE；`accepted_oct_file=false`、`selected_scope_accepted=false`（42 文件合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。本轮 encode_decode 基线仍 **46/61/0/0**（BASE64/SERIAL 缺口），未在新二进制重跑，不提升；此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四份失败和更早登记缺口未重跑、不提升。原 34、历史失败合范围和字符串整块继续未验收。

[逐文件、来源与审计](mo-regression.md#2026-11-14-有界-octunknown-与-locate-验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（DATE LIKE 与四份原文件，`64826fd3…`）：当前头先复现五份原文件，其中 LPAD/RPAD **110/0/0/0**、CONCAT_WS **53/0/0/0**、UPPER/LOWER **28/0/0/0** 已严格完整，本次只补验收、不重做实现；LEFT 为 **99/1/0/0**，行 98 的 DATE 列 LIKE 被类型检查拒绝。修复后同一冻结二进制串行回放 **40** 份未改官方原文件，全部严格完整，失败/忽略/异常/infra 为 0。新增验收四份（LEFT **100/0/0/0**），其余 36 份在本候选重跑保持，不计新增、不跨候选加总。原 34 本次执行 **12** 份、新增验收 **2** 份（LPAD/RPAD、CONCAT_WS）、另 **22** 份未在最终范围执行；全部其余 **969** 份未在最终 40 范围执行，包含那 22 份，不相加。

用户可见变化：普通 LIKE/NOT LIKE 的任一参数支持 DATE，复用现有 DATE 规范 YYYY-MM-DD 值和类型化字符串转换；NULL 传播。固定 MO 的 LIKE 使用 fixedTypeMatch，DATE 可隐式转字符串；ILIKE 的 checkFn 不同，DATE ILIKE 仍明确拒绝，DATETIME/TIMESTAMP/TIME 也不扩展。本次只改 Rust 绑定和 LIKE 参数转换，不重做 LEFT、padding、CONCAT_WS、大小写转换；保留匹配器、标签、预算/取消及新增持久 LIKE 视图 gate。

400 项构建输入冻结。404 组日期/模式/两侧方向/NULL 在固定 MO 原 Date parser/formatter 与摘取的 regularMatchForLikeOp、Rust 原型和生产 SQL 参数路径逐项一致；这是源码对照实验，未运行完整 MO 引擎/优化器或全部常量优化路径。18 项不同 Rust 窄测通过，另 1 项要求 v50 reader 的既有条件测试未运行；1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过。首次 Rust 命令误写 date 测试目标、冻结后的编排脚本误读不存在的报告路径均已修正留证，后者在官方 SQL 开始前退出；没有重复编译或替换冻结候选来混算。

探索失败保留：`function/func_string_oct.test` 在本轮实现前已交付二进制上为 **39/6/1/0**，含 1 条上游忽略；六失败涉及越界诊断、文本/CHAR 来源和 IS UNKNOWN。未在最终候选重跑，不算严格完整，不提升状态；五份探索合范围仍未接受。encode_decode（BASE64/SERIAL）与此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败本轮未重跑、不提升；更早已登记缺口保持。

官方 case/result/resources、固定 tester、比较器和 wire 均未改。每份文件串行独立引擎/JVM，不是跨领域端到端；metadata_compared=true 不能证明完整 wire 元数据一致，full_wire_metadata_verified=false。按用户本轮要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments；target 内独立源码实验不启用产品实验 feature。无新依赖、ABI、持久格式、配置或部署变化，未触碰现有 MO 容器。

`selected_scope_accepted=true` 仅指 DATE LIKE 与四份新验收、36 份直接回归的 **40 文件子范围**，`accepted_date_like_subscope=true`；`round_exploratory_scope_accepted=false`、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。旧失败合范围与字符串整块仍未通过，不将新四份与旧二进制结果相加。

[逐文件、来源与审计](mo-regression.md#2026-11-14-date-like-与-padding-拼接大小写四文件验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（POSITION 与有界标量 EXPLAIN，`b7fc8fc2…`）：当前已交付头上先复现 POSITION 原文件 **6/13/0/0**；实现后同一冻结二进制串行回放 **36** 份未改官方原文件，全部严格完整，失败/忽略/异常/infra 为 0。仅新增 `function/func_string_position.test` **19/0/0/0** 一份（原 34 外），此前 35 份在本候选重新回放保持，不计新增、不跨候选加总。原 34 本次执行 **10** 份、新增 **0**、另 **24** 份未在最终范围执行；全部其余 **973** 份未在最终 36 范围执行，包含那 24 份，不相加。

用户可见变化：`POSITION(needle IN haystack)` 通过 Rust 方言归一到既有 LOCATE 两参数 owner，复用类型化转换、Unicode 15 简单大写、字符位置、NULL、4 MiB 输入预算及取消边界；保留函数名大小写和普通逗号式结果标签。公共逗号调用拒绝，AST Display 的逗号式仅用于内部 sanitized shape 复验；不通过文本重写/参数拼接执行 SQL。新增持久视图/default/check 沿用原 gate。

EXPLAIN 仅接受无 FROM、无额外查询子句、无子查询/聚合的标量 SELECT。经完整形状校验、真实 SELECT 准备绑定与普通 SELECT 鉴权后，报告实际单行空来源的 Project / Values Scan；不执行投影，不展示未采用的优化。计划标题为 `TP QUERY PLAN`，第二行保留固定 MO formatter 的箭头缩进与尾空格。FROM（含 DUAL）、WHERE/ORDER/LIMIT/DISTINCT/UNION、ANALYZE/VERBOSE/FORMAT 及其他语句明确拒绝；不宣称一般查询优化器或 EXPLAIN 已完成。

399 项构建输入冻结；403 组字符串/NULL 输入在固定 MO 摘取行逻辑、Rust 原型与生产 SQL 路径逐项一致。固定 MO 原 parser 确认 IN 语法、逗号调用拒绝及大小写表头；explain 格式核对仅为源码摘取 formatter 与源码检查，未运行完整 MO 优化器/引擎。21 项不同 Rust 窄测、1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过；重复运行不加总。首次谓词转字符串测试假设已移除；crate 名误写、继承 Git 环境导致基线版本校验失败、完整 explain 包因缺 usearch.h/xxhash.h 编译失败及 parser 负例的 panic 均保留审计。

官方 case/result/resources、固定 tester、比较器和 wire 均未改。每份文件串行独立引擎/JVM，不是跨领域端到端；完整 wire 元数据未核。按用户本轮要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments；target 内独立实验不启用产品实验 feature。无新依赖、ABI、持久格式、配置或部署变化，未触碰现有 MO 容器。

`selected_scope_accepted=true` 仅指本次 POSITION 与直接回归的 36 文件子范围，`accepted_position_subscope=true`。encode_decode（BASE64/SERIAL）及此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败未在本候选重跑、不提升；更早 FIELD/HEX/REPEAT/RTRIM/LTRIM/SUBSTRING/SPACE/LIKE/insert_with_function/TEXT 状态保持。旧 29 文件、其他历史失败合范围与字符串整块仍未验收（`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`）。

[逐文件、来源与审计](mo-regression.md#2026-11-14-position-与有界标量-explain-子范围验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（字符串搜索与切片原文件验收，`627e64cd…`）：本轮沿用已交付 CRC32 二进制，产品源码、构建输入和运行语义未改；七份所选原文件在当前头初次回放均已严格完整，无需重做实现。随后在同一冻结二进制上重新串行执行 **35** 份未改官方原文件，全部严格完整通过，失败/忽略/异常/infra 为 0。仅新增 REVERSE、OCTET_LENGTH、INSTR、MID、SPLIT_PART、SUBSTRING_INDEX、SUBSTR **七份原文件验收，均在原 34 内**，其余 28 份保持，不计新增。原 34 本次执行 **10** 份、新增验收 **7**、另 **24** 份未在最终范围执行；全部其余 **974** 份未在最终 35 范围执行，包含那 24 份，也包含本轮另行探索的两个失败文件，不相加。[逐文件与审计](mo-regression.md#2026-11-14-字符串搜索与切片七份原文件验收)。

本轮探索另行保留失败：`function/func_encode_decode.sql` **46/61/0/0**（17 处 BASE64 调用未实现、18 处 serial/serial_full 调用未实现、26 处 serial_extract 语法拒绝）；`function/func_string_position.test` **6/13/0/0**（12 处 POSITION 表达式拒绝、1 处 EXPLAIN SELECT 拒绝）。两份不在最终 35 文件子范围内，未修复、不算通过；不把 serial、向量序列化、派生表或 EXPLAIN 扩成共同前置。此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败及更早登记缺口未重跑、不提升；旧 29 文件、其他历史失败合范围和字符串整块仍未通过。

397 项构建输入与 HEAD/已交付 manifest 逐项一致，官方 case/result/resources、固定 tester、比较器与 wire 均未改。每个原文件串行独立引擎/JVM，不是跨领域端到端；完整 wire 元数据未核。`make inventory` 通过且逐文件物理行数报告无变化；本轮只新增验收证据与文档，未重编译、未新增实现实验、未跑 Rust/Go 单测、Clippy、make check、1009、历史守护或旧读取器。无依赖、配置、ABI、权限、存储或部署变化，未触碰现有 MO 容器。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（CRC32 原文件子范围，`627e64cd…`）：同一冻结二进制仅串行执行 **28** 份未改官方原文件，全部严格完整通过，失败/忽略/异常/infra 为 0。`function/func_crc32.sql` 从本轮已交付候选 `79f42b71…` 重新复现的 **39/29/0/0** 转为 **68/0/0/0**；仅新增严格完整 **1 份，在原 34 外**，既有 27 份保持，不计新增。原 34 仍只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 **981** 份未在最终候选执行，包含那 31 份，不相加。[逐文件、固定源码与审计](mo-regression.md#2026-11-14-crc32-子范围验收)。

用户可见变化：CRC32 按 IEEE 对文本/BLOB 原字节及有界非数字 JSON 的 MO ByteJSON 计算，返回 UINT32；SQL NULL 传播，数字 JSON 与未接入类型转换明确拒绝。`@a` 复用原会话变量表，接入大小写不敏感的 TEXT/NULL 读取、执行时动态取值、同批 SET staged 读取及失败原子性；原 SET/EXECUTE USING 的非文本变量能力保留。新持久变量表达式和 CRC32 视图拒绝，不改变持久格式。新增锁定 crc32fast 1.5.3（MIT OR Apache-2.0），输入/ByteJSON 输出各限 4 MiB，节点与 64 KiB 哈希块检查取消。无 ABI、权限策略或部署变化，未触碰现有 MO 容器。

147 组固定 MO Go/Rust 原型 ByteJSON 字节及 checksum 相同，最终生产 SQL checksum 再次全同；22 项不同 Rust、1 项普通/预处理真实客户端、库 Clippy/build/fmt/inventory 通过。初次新测试断言和预算输入长度假设修正留证；首轮真实客户端发现 CRC32 使用了仅供 UINT64 的 Cell::UInt，已在 Rust 改为现有 UINT32 所需 Cell::Int，不改 wire。397 份构建输入与官方输入/resources/tester 不变，完整 wire 元数据未核。

只有当前 28 文件子范围通过。CONV 大文件、BIN、FIND_IN_SET、REGEXP_REPLACE 及更早登记失败未在本候选重跑、不提升；旧 29 文件及其他历史失败合范围、字符串整块仍未通过。按要求未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（DUAL 与 RIGHT/前后缀原文件子范围，`79f42b71…`）：同一候选仅串行回放 **27** 份未改官方原文件，全部严格完整通过，失败/忽略/异常/infra 为 0。`function/func_string_startsWith_endsWith.test` 从已交付基线 `66237924…` 的 **26/5/0/0** 转为 **31/0/0/0**；`function/func_string_right.test` 基线与最终均为 **28/0/0/0**，仅新增原文件验收、未重做 RIGHT。新增严格完整验收 **2 份，均在原 34 外**；此前 25 份回归保持，不计新增。原 34 仍只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 **982** 份未在最终候选执行，包含那 31 份，不相加。[逐文件、固定源码及审计](mo-regression.md#2026-11-14-dual-与-right-前后缀子范围验收)。

用户可见变化：Rust SQL 编译入口按固定 MO 将未限定库名的 DUAL（包括反引号/大小写及简单别名）归为单行无列来源；`db.dual` 保留真实表查找与准备/执行鉴权，撤权立即生效。先验证完整 SQL 形状再归一，不丢弃未实现修饰；已有过滤/聚合、参数、派生/标量子查询与 INSERT SELECT 复用原 owner。DUAL JOIN、表修饰/列别名列表和新增持久 DUAL 视图明确拒绝；旧持久 SQL 继续原关系解释，不升级格式。54 组固定 MO parser 加 VALUE_SCAN 判定/Rust 原型/生产 SQL 一致，20 项 Rust 与 1 项普通/预处理真实客户端、库 Clippy/build/fmt/inventory 通过。无新依赖、ABI、权限策略或格式变化，未部署/触碰现有 MO 容器。

只有本次 27 文件子范围通过。上轮 CONV 大文件、BIN、FIND_IN_SET、REGEXP_REPLACE 四份失败未在本候选重跑，旧 29 文件合范围和其他历史失败阶段仍未通过；不改 case/result/tester/wire 或忽略分类。CRC32 仅在旧 `66237924…` 新增基线 **39/29/0/0**：25 处缺函数、行 60 JSON 转换、行 84 `@a` 被当作列、行 81/87 是 UPDATE 行 78 失败后的级联；本轮未实现、未在最终候选重跑，不计入当前通过数。字符串整块仍未通过。按要求未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；完整 wire 元数据未核。

Confirmed（有界 CONV 与 EMPTY 原文件子范围，`66237924…`）：同一候选串行回放 **29** 份未改官方原文件，严格完整 **25**、失败 **4**；文件内共 **27** 条上游忽略，异常/infra 为 0。`function/func_other_conv.test` 从本轮已交付基线 `d7698037…` 的 **6/21/0/0** 转为 **27/0/0/0**；`function/func_string_empty.test` 基线与最终均为 **11/0/0/0**，仅新增原文件验收、未重做 EMPTY。新增严格完整验收 **2 份，均在原 34 外**；既有 23 份保持，不计新增。原 34 仍仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 980 份未执行，重叠不加总。[逐文件、固定源码与审计](mo-regression.md#2026-11-14-conv-与-empty-子范围验收)。

用户可见变化：新增 CONV 的 2–36 进制常量 INT64 子集；文本完整解析，负整数 UINT64 补码、小写输出，数值输入忽略来源进制，有限且在 INT64 内的 FLOAT/DOUBLE 向零截断。1,805 组 Go/标准库原型/最终生产 SQL 对照一致，60 条固定匹配器、40 处固定 tester 反射、19 项不同 Rust、11 项普通/预处理客户端及库 Clippy/build/fmt/inventory 通过。4 MiB 输入、64 字节结果缓冲；无新依赖、权限、ABI、格式或部署变化。DECIMAL（包括非科学计数小数字面量）/BOOL/日期/JSON 等来源、越界浮点、函数/变量/列进制、未类型化进制参数与新持久视图明确拒绝；完整 wire 未核。

保留失败：`func_conv.sql` **7/39/27/0**（39 处值正确但旧完整表头 precision 65 与默认 VARCHAR 显示 -1 冲突，行 193 另含 id/hex_value 旧列宽）；BIN **33/1/0/0**（行 44 旧期望标签尾空格及 VARCHAR，对实际正确标签与 INT32）；FIND_IN_SET **29/7/0/0**（两处命名主键拒绝、五处级联）；REGEXP_REPLACE **46/2/0/0**（既有两处期望标签尾空格）。不改 case/result/tester/wire，不变更忽略分类，不扩主键/分组类型为共同前置。仅 CONV other-file 与 EMPTY 子范围通过，29 文件合范围、历史失败整组和字符串整块均未验收。按要求未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；首轮新测试误将 VARCHAR 直接 SUM 的失败及两次诊断断言修正已入审计。

Confirmed（有界 AES 子范围，`d7698037…`）：同一候选串行回放 **24** 份未改官方原文件，严格完整 **23**、失败 **1**，忽略/异常/infra 为 0。`function/func_string_aes.test` 从本次已交付基线 `d16b168a…` 的 **6/26/0/0** 转为 **32/0/0/0**，新增严格完整通过 **1 份，在原 34 外**；既有 22 份直接回归保持，不计新增。REGEXP_REPLACE **46/2/0/0** 原行 1/4 的正确标签与旧 result 尾空格冲突保持失败。仅 AES 子范围通过，24 文件合范围、此前 INSTR/REPLACE 的 23 文件合范围及字符串整块仍未通过。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 985 份未执行，重叠不加总。[逐文件、源码与实验](mo-regression.md#2026-11-14-aes_encrypt--aes_decrypt-子范围验收)。

用户可见变化：新增 AES_ENCRYPT/AES_DECRYPT，均返回 BLOB；默认 AES-128-ECB、另支持 AES-256-CBC 及会话级模式设置/读取，保留 XOR folding、PKCS7、NULL/IV 和固定 MO 全消息 unpadding 规则。1,410 组固定 Go/RustCrypto 原型/生产 SQL 字节对照一致，210 条匹配器记录、19 项不同 Rust 窄测、10 项普通/预处理客户端及库 Clippy/build/fmt/inventory 通过。新增锁定 cbc/ecb 两项纯内存模式依赖，不加 block-padding 传递包；各输入/密钥/IV/输出限 4 MiB，每 64 KiB 检查取消。GLOBAL 模式访问、复杂/参数化 SET、JSON/未接入转换及新增持久视图明确拒绝；其他模式返回 NULL，空模式用默认。无认证、ABI、格式或部署变化；完整 wire 未核。

官方输入、tester、比较器和 wire 未改。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器。首次原型 fetch 缺 main target、Go driver 未使用 import 和产品调用方 Option 类型误读均已修正；编译日志保留，Go 首次错误日志被成功运行覆盖，仅保留审计中的已观察错误说明。FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 未重跑、不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（REGEXP_INSTR 子范围，`d16b168a…`）：同一候选串行回放 **23** 份未改官方原文件，严格完整 **22**、失败 **1**，忽略/异常/infra 为 0。REGEXP_INSTR 从本次实跑基线 `2c108c49…` 的 66/35/0/0 转为 **101/0/0/0**，新增严格完整通过 **1 份，在原 34 外**；其余 21 份直接回归保持，不计新增。REGEXP_REPLACE 为 **46/2/0/0**，仍失败，23 文件整组与字符串整块未通过。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 986 份未执行，重叠不加总。[逐文件、源码和实验](mo-regression.md#2026-11-14-regexp_instr--regexp_replace-子范围验收)。

用户可见变化：新增有界 REGEXP_INSTR 和 REGEXP_REPLACE，复用现有正则/类型转换 owner、预算及取消，无新依赖、ABI、格式或部署。INSTR 保留字节位置、INT64 结果和 INT8 返回选项；REPLACE 保留字面 replacement 和固定 MO 的区间重匹配。440 组输入中 863 次支持内操作与固定 Go/原型/生产 SQL 一致，16 次显式边界及 1 次源码负选项 panic 在本地明确拒绝；546 条匹配器记录、18 项 Rust、9 项普通/预处理客户端窄测及库 Clippy/build/fmt/inventory 通过。INSTR 负选项、切开 UTF-8 的位置、已有不支持正则语法/转换及新增持久视图仍拒绝；完整 wire 未核。

REGEXP_REPLACE 原行 1/4 的值正确，固定 tester 读取的原 result 表头为 `Result `（尾空格），SQL 别名和实际表头为 `Result`。固定 parser、alias 到协议路径及 tester 反射实验已确认；fullMetaInfo=false，只改精度仍被拒绝，仅消除标签差异便匹配，所以首次将失败归因于精度 0/-1 的解释已被 Refuted。保留两处失败，不改 official/tester/wire，不改记 upstream-ignore。初次新增 Rust 断言两处有误（类型名、词边界手算值），修正断言后通过，未改产品输出；初版实验比较器错误地比较错误返回的零值，修正后对照无差异。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器。既有 FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 未重跑、不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（REGEXP_LIKE / REGEXP_SUBSTR 子范围，`2c108c49…`）：同一候选仅串行回放 **21** 份未改官方原文件，全部严格完整通过，无失败、忽略、异常或 infra。两份新原文件由已交付基线 `1183ddc4…` 的 45/15/0/0、35/17/0/0 转为 **60/0/0/0、52/0/0/0**，新增严格完整通过 **2 份，均在原 34 外**；其余 19 份回归保持，不计新增。仅本次子范围通过，字符串整块及历史失败阶段仍未通过。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 988 份未执行，重叠不加总。[逐文件、源码和实验](mo-regression.md#2026-11-14-regexp_like--regexp_substr-子范围验收)。

用户可见变化：新增有界正则谓词和提取，固定 MO 的 i/c/m/n、NULL、左优先/空匹配及字节位置规则；返回 BOOL / VARCHAR。复用已锁定 regex，引入现有传递包 regex-syntax 的直接依赖以检查 AST，不增加包版本。1,170 组代码实验中 932 组支持范围内原型/生产 SQL 与固定 MO 一致，238 组超范围明确拒绝（部分先返回已核准位置错误）；294 条固定匹配器记录、40 项不同 Rust 窄测（其中 4 项在最终源码再次通过）、8 项真实客户端普通/预处理窄测及库 Clippy/build/fmt/inventory 通过。Unicode property、非 ASCII 折叠、非 UTF-8 字节/字节中间位置、部分差异语法/转换及新持久视图仍拒绝；不是完整 RE2 或完整转换兼容。缓存、编译/输入/累计工作预算及取消有界。无 ABI、格式、认证或部署变化；官方输入/tester/wire 未改。

首次官方回放在候选启动、SQL 尚未执行时中止，summary 为 blocked；同二进制独立启动探针通过后以新 label 重跑，最终 21 份均通过。首次启动原因 Unverified（空日志、旧 runner 未记录子进程 exit code），保留证据、不把重试前中止记为通过。初次编译类型别名冲突、元数据测试断言及两条 Clippy 告警均已修正，日志保留。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核。既有 FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 本次未重跑，状态保留。

以下为各自历史候选，不覆盖本次验收。

Confirmed（UUID 校验与字节转换子范围，`1183ddc4…`）：同一候选仅串行回放 **19** 份未改官方原文件，全部严格完整通过，无失败、忽略、异常或 infra。`function/func_string_uuid2.test` 从本次已交付基线 `a0215a94…` 的 `4/57/0/0` 转为 `61/0/0/0`，新增完整通过 **1 份，在原 34 外**；其余 18 份回归保持，不计新增。仅本次子范围通过，历史失败阶段和字符串整块仍未通过。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 990 份未执行，重叠不加总。[逐文件、固定源码和代码实验](mo-regression.md#2026-11-14-uuid-校验与字节转换子范围验收)。

用户可见变化：新增 IS_UUID、UUID_TO_BIN、BIN_TO_UUID；严格格式校验、固定时间段交换/逆变换、非零小数/精确 DECIMAL 标志及 NULL 优先级按固定 MO。返回 BOOL/默认 VARBINARY/默认 VARCHAR，保留既有 wire 映射和原字节，源码诊断核准后实施。730 组解析/交换对照、18 组标志实验（15 匹配、3 明确未实现）及 105 条匹配器记录完成；最终 36 项 Rust、7 项普通/预处理客户端窄测及库 Clippy/build/fmt/inventory 通过，385 份构建输入及官方输入/tester 不变。十六进制/分隔符浮点标志文本、JSON/未接入转换和新增持久函数视图仍拒绝，4 MiB 解析输入上限；无新依赖、认证、ABI、格式或部署。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；完整 wire 未核，既有失败范围本次不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（ENCODE / DECODE 子范围，`a0215a94…`）：`function/func_decode_encode.sql` 从本次已交付基线的 `0/13/0/0` 转为 `13/0/0/0`，新增严格完整通过 **1 份，在原 34 外**。最终同一候选仅串行执行 18 份原文件，其余 17 份回归保持，无失败、忽略、异常或 infra；不跨候选加总。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 991 份未执行，重叠不加总。仅本次子范围通过，不提升历史五/六/11/14 文件阶段或字符串整块。[逐文件、源码与代码实验](mo-regression.md#2026-11-14-encode--decode-子范围验收)。

ENCODE/DECODE 已非整体未实现：固定 AES-256-CTR 行逻辑与 RustCrypto 的 93 组对照、输入/密钥 84 条匹配器实验通过；保留 BLOB/VARCHAR、NULL、原始字节和固定无认证标签语义。输入/密钥各限 4 MiB，JSON、未接入转换和新增持久函数视图仍拒绝；不宣称完整转换/字符集/协议兼容。最终 44 项 Rust、6 项普通/预处理客户端窄测及库 Clippy/build/fmt/inventory 通过，首次新增边界断言失败修正后通过、日志保留。仅增加锁定 RustCrypto aes/ctr 和 cipher/inout，无认证、ABI、格式或部署变化。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核；FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 本次未重跑，状态保留。

以下为各自历史候选，不覆盖本次验收。

Confirmed（SOUNDEX 子范围，`b320b9a9…`）：新增 SOUNDEX 原文件严格完整通过 `21/0/0/0`，本次已交付候选实跑基线为 `6/15/0/0`；新增 **1 份，在原 34 外**。最终同一候选只串行回放 17 份原文件，其余 16 份直接回归保持，全部无失败、忽略、异常或 infra。仅本次子范围通过，不提升历史五/六/11/14 文件整组或字符串整块。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 992 份未在最终候选执行，重叠不加总。[逐文件、源码与代码实验](mo-regression.md#2026-11-14-soundex-子范围验收)。

SOUNDEX 已非整体未实现：固定 MO 源码对照 301 组非 NULL 结果及 21 来源匹配器实验完成，复用现有 Unicode 简单大写/类型化字符串，保持固定四字符和原始字节规则。JSON、未接入转换、新增持久函数视图仍拒绝，4 MiB 输入限制不代表完整字符集/转换兼容。40 项 Rust、5 项普通/预处理真实客户端窄测及库 Clippy/build/fmt/inventory 通过；未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核。无新依赖、ABI、格式或部署变化；FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 本次未重跑，状态保留。

以下为各自历史候选，不覆盖本次验收。

Confirmed（字符串摘要子范围）：同一 `302c8fb1…` 严格串行回放 16 份未改官方原文件，全部严格完整通过，无失败、忽略、异常或 infra。新增 MD5 `19/0/0/0`、SHA/SHA1 `28/0/0/0`、SHA2 `12/0/0/0` 三份，**均在原 34 外**；十三份既有文件回归保持，不计新增。仅本次子范围通过，历史五/六/11/14 文件整组及字符串整块仍未通过。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份及全部其余 993 份未在最终候选执行，重叠不加总。[逐文件与源码实验](mo-regression.md#2026-11-14-字符串摘要子范围验收)。

用户可见变化：类型化值与原始二进制字节可计算 MD5、SHA/SHA1、SHA2，返回小写十六进制 VARCHAR；保留 DECIMAL scale、NULL、SHA2 家族/非法位数规则。新增锁定 RustCrypto md-5/sha2 依赖，复用现有 sha1/digest，MIT OR Apache-2.0，NOTICE 已更新；无认证、ABI、格式或部署变化。4 MiB 单次输入上限，未接入的位数类型转换及新增持久函数视图仍拒绝。81 组摘要实验、80 条匹配器记录完成；最终 32 项 Rust、4 项普通/预处理客户端窄测、库 Clippy/build/fmt/inventory 通过，379 份构建输入与官方输入/tester 不变。首次新增测试类型名断言修正后通过，日志保留；未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核，既有失败范围本次不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（字符串选择与位集合，`6d71bb82…`）：ELT、MAKE_SET、EXPORT_SET 三份原文件新增严格完整通过，**均在原 34 外**；同一候选只串行回放 14 份，严格完整 13、失败 1，无忽略、异常或 infra。既有十份直接回归保持，不计新增；原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份及全部其余 995 份未在最终候选执行，重叠不加总。三函数子范围通过，FIELD、14 文件整组和字符串整块仍未通过，不提高历史五/六/11 文件阶段。[逐文件、源码和代码实验](mo-regression.md#2026-11-14-字符串选择与位集合子范围验收)。

FIELD `61/15/0/0`：行 11/12 的单列原值正确，固定 tester 读原 result 时把表头 CR 转 LF，原解析器/比较器反射确认，仍保留 failed，不改 official/tester/wire 或 ignored。行 87/92 的 CHAR 主键、130/135 的 DOUBLE 主键建表拒绝是跨能力缺口，另 9 处为少表级联，不当独立缺陷；本次不扩主键前置。四函数不再整体未实现，DECIMAL 位掩码、非有限/越界浮点位掩码和未接入二进制数值转换、新增持久视图继续拒绝。完整 wire 未核；历史 HEX/UNHEX、REPEAT/RTRIM、SUBSTRING、SPACE、LIKE、INSERT with function 和 TEXT 本次未重跑，状态保留。最终 28 项 Rust 与普通/预处理客户端窄测、库 Clippy/build/fmt/inventory 通过；未跑 make check、1009 或历史守护，无依赖/ABI/格式/部署变化。

以下为各自历史候选。

Confirmed（字节转换子范围，`3b52375a…`）：ASCII、ORD、CHAR、UNHEX 四份官方原文件新增严格完整通过，**均在原 34 外**；上一轮六份直接相关文件保持，不计新增。同一候选仅串行回放 11 份，严格完整 10、失败 1，无忽略、异常或 infra。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行，全部其余 998 份未在最终候选执行，不与旧候选或重叠范围加总。四函数子范围通过，11 文件整组、此前五/六文件阶段及字符串整块仍不通过。[逐文件与代码实验](mo-regression.md#2026-11-14-字符串字节转换子范围验收)。

HEX/UNHEX `138/1/0/0` 唯一剩余失败为原行 80：固定 tester 将单列表头四空格误拆成两列，原值正确；原解析器反射实验确认 expected width=2、实际 width=1，保留 failed，不改工具/expected/wire、不登记为 upstream-ignore。四函数字节转换已非整体未实现，CHAR 的二进制到数值等未接入转换、新增持久函数视图仍拒绝，完整转换/字符集/wire 仍有边界。本次未重跑历史 REPEAT/RTRIM/SUBSTRING/SPACE、LIKE、INSERT with function、TEXT 失败范围，不提高其状态。27 项 Rust 和普通/预处理客户端窄测、库 Clippy/build/fmt/inventory 通过；未跑 make check、1009 或历史守护，无新依赖、ABI、格式或部署。

以下为各自历史候选。

Confirmed（字符串编辑子范围，`4e23b53f…`）：QUOTE、STRCMP、INSERT 三份官方原文件新增严格完整通过，**均在原 34 之外**；FORMAT/LENGTH/REPLACE 三份保持严格通过，不计新增。同一候选只串行执行上述六份，原 34 新增 0、另 31 份未执行，其余 1003 份未在最终候选执行；无忽略、异常或 infra。三函数子范围通过，不提升此前五/六文件或字符串整块状态。[逐文件及代码实验](mo-regression.md#2026-11-14-字符串编辑函数子范围验收)。

本次先在 `7986f924…` 复现 `dtype/text.test` 96/7/0/0、`dtype/text_1.sql` 231/37/0/0，涉及分页/UPDATE LIMIT、文本算术、TEXT 元数据/主键、CHAR/TIMESTAMP 转换及 UNION；本次不扩为这些共同前置，未在最终候选重跑。QUOTE/STRCMP/INSERT 已不再是整体未实现；完整转换/字符集/协议、持久函数视图仍不宣称完成。保留既有 LIKE/INSERT with function 失败、REPEAT/RTRIM tester 表头拆列、SUBSTRING BLOB/旧 VARCHAR 预期冲突和 SPACE 忽略的历史状态，本次未重跑。未跑 make check、1009 或历史守护，无部署或格式变化。

以下为各自历史候选。

Confirmed（本次五文件，`7986f924…`）：FORMAT/LENGTH/REPLACE 严格完整通过 3 份，均为已通过范围的当前核实，新增完整通过 **0**；LIKE operator `156/4/0/0`、INSERT with function `40/9/0/0` 仍失败。数值 LIKE 两处、OCT NULL 及其少行级联、CHAR 错误截断导致的多行差异已消除，不计为完整文件通过。原 34 另 29 份未执行，不与 c97 六文件或 f9 十文件加总；五文件、原六文件及字符串整块均未通过。[本次逐文件、源码和实验](mo-regression.md#2026-11-14-数值-likeoct-null-及-char-写入边界定向核查)。

本次剩余：LIKE 原行 195/203 派生表连接、231 TEXT 宽度、237 变量 WHERE（真实版本身份也不同）；INSERT 原行 34 常量转换诊断、55 UNIX_TIMESTAMP、56 DATE_ADD 语法、57 少行级联、87 FLOAT(M,D)/DOUBLE(M,D) 及 88/89/90/95 四处级联。级联不另算能力缺口。LIKE 辅助文件 `function/func_like.test` 只在 c97 实跑为 40/8/0/0，不在原 34，旧标签/类型预期和 JSON 函数缺口未实施修复，也未在当前候选重跑。常量错误含大量空格的旧 expected 也被 tester 分成多列，仍保留 failed；不改诊断、wire、tester 或忽略状态凑过。TEXT 大宽度转换特殊路径、完整协议及既有 REPEAT/RTRIM/SUBSTRING/SPACE 差异继续登记，本轮不扩成无限共同依赖。

以下六文件及更早条目均为各自历史候选。

Confirmed（指定六文件当前候选）：同一 `c97b8827…` 上 FORMAT `219/0/0/0`、LENGTH `55/0/0/0` 严格完整通过；REPEAT `107/1/0/0`、RTRIM/LTRIM `152/2/0/0`、SUBSTRING `255/4/0/0` 仍失败，SPACE `55/0/2/0` 含忽略。IN 两处投影类型/标签已修，SUBSTRING 不算通过。严格完整通过 **2 份**，相对本轮起点 3fa 新增 FORMAT **1 份**；原 34 另 28 份未跑，不加总历史。三处 tester 拆列与四处 BLOB/旧 VARCHAR 预期冲突已用固定源码、反射实验和实际回放核准，保留 failed，不改为 ignored。六文件阶段与字符串整块未通过。19 项字符串窄测、库 Clippy、构建、fmt、inventory 通过，未跑 make check/1009；完整 wire 元数据未核。直接 IN 投影 BOOL，持久视图/嵌套表达式保留原有类型契约；无新依赖、ABI、格式或部署。[当前逐文件、实验和边界](mo-regression.md#2026-11-14-in-投影修正及指定六文件定向核查)。

以下为历史候选记录，不覆盖本次验收。

Confirmed（FORMAT 有界子范围）：同一 `be039156…` 上 FORMAT `219/0/0/0`、LENGTH `55/0/0/0` 均严格完整通过，无忽略、异常或 infra；相对已提交上一候选 `3fa16f8b…`，新增 FORMAT **1 份**。原 34 另 32 份及历史守护未跑，不与 f9 十文件加总；字符串整块仍未验收。9 项窄测、库 Clippy、构建、fmt、inventory 通过，未跑 make check 或 1009。七组固定 MO/std 数学实验、文本转换和三处诊断均有源码及实际结果。默认 scale 之外的舍入、DECIMAL 舍入、BOOL/二进制数学、非有限结果和新增持久视图仍拒绝，无依赖/ABI/格式或部署变动；完整 wire 元数据未核。REPEAT、RTRIM/LTRIM、SPACE、SUBSTRING 待当前候选复现。[本次逐文件及实验](mo-regression.md#2026-11-14-format-数学组合子范围验收)。

Confirmed（有界接续）：最终 `3fa16f8b…` 仅实跑 LENGTH `55/0/0/0`（本次新增严格完整通过 **1**，原 34 内）及 FORMAT `207/12/0/0`（仍失败）；原 34 另 32 份未执行。LENGTH 子范围通过，字符串整块未通过；不与 `f9e8c78` 已推送的 bbd 十文件或历史守护相加。前一 `7b9d2722…` 的 SUBSTRING `253/6/0/0` 仍失败，最终未重跑。35 项前一候选窄测及 BIGINT 改动后 20 项窄测分别通过，不相加；最终 Clippy、构建和 inventory 通过，不跑 `make check` 或 1009。

当前有界关键缺口：FORMAT 的 8 处数学依赖、1 处文本 MOD 转换、3 处拒绝诊断差异；SUBSTRING 的 2 处 IN BOOL/表头与 4 处 BLOB 返回类型的旧预期冲突（在 7b 上观察）。REPEAT 1、RTRIM/LTRIM 2 处 tester 拆列失败及 SPACE 2 条忽略在 bbd 六文件基线重现，最终候选未重跑，不改 ignored 状态、不计完整通过。上述每处保留具体 SQL/源码 owner/实际输出；不为消除它们改原 case/result、wire 类型或比较器，也不以总缺口清单扩展本轮范围。[定向结果及源码证据](mo-regression.md#2026-11-14-length-子范围及-formatsubstring-定向接续)。

Confirmed（十文件子范围）：同一 `bbd67008…` 上本轮统一重跑原 34 中指定十份官方原文件，**10 份严格完整通过**、0 失败、0 忽略、0 异常、0 infra，另 24 份未执行，不与历史候选相加。通过范围按当前授权收口提交推送；其余字符串文件、完整字符串能力和 MO 替代均未完成。下一批限定为 LENGTH、REPEAT、RTRIM/LTRIM、SPACE、FORMAT、SUBSTRING，先在当前候选复现再按 MO 源码修复；tester 表头拆列失败单独归因并保留失败，不阻挡十文件子范围交付，不扩展到外键/CTE/窗口/几何。本轮未重跑全仓门禁、历史守护或 1009，沿用构建输入完全相同的已有门禁。[统一验收证据](mo-regression.md#2026-11-14-字符串十文件子范围统一验收)。下文均为历史阶段记录。

Confirmed：最新未提交冻结 `bbd67008…` 的 SPLIT_PART 102/0/0/0、预处理事务 101/0/0/0 两份原文件均严格完整通过，实际 d5f 基线亦均通过，无忽略、异常或基础设施错误。原 34 本轮只执行 SPLIT_PART、新增严格完整通过 **0**，另 33 份未执行；预处理事务不在原范围内。其余全部 1007 份及历史守护未跑，不加总历史候选。两文件子阶段通过，字符串整块仍未验收，未提交推送、未跑全量。一次集中 `make check` 通过（Rust 433 通过、0 失败、46 条件忽略；Go race/vet、真实客户端及恢复通过），368 份构建输入一致，359 个代码文件、82261 行。旧读取器条件项单独执行 0 项，完整 wire 元数据未核验。[逐文件、基线及失败日志](mo-regression.md#2026-11-14-字符串-dml-准备期绑定共同依赖定向验收)。

准备期绑定已有支持范围内的目标/schema、WHERE、UPDATE 赋值和 INSERT VALUES 字符串目标转换检查，SQL/协议入口共用 Rust owner；不能再将该子集整体列为未实现。完整参数类型推导仍缺失（准备使用 NULL 替换），非字符串完整赋值转换和其它未支持 DML 仍受限；两份回归原文件不覆盖所有非法 PREPARE 语义。TEXT 列与字面量类型区别、完整转换/隐式重载、字符集、完整协议元数据、DECIMAL256/除法/取余及混合算术、普通直接字面量类型推导，外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE 和完整主键等缺口保留。动态 UTC 精度与新增表达式持久视图仍拒绝。无新依赖、ABI、格式或部署；RTRIM/LTRIM、REPEAT 的 tester 拆列历史失败未重跑、未改忽略状态。历史守护严格 42、含忽略 3 本轮未执行。以下 d5f 与更早记录均为历史证据，不覆盖当前候选。

Confirmed（历史）：未提交冻结 `d5f0c1a7…` 仅串行回放 CONCAT_WS 原文件，53/0/0/0 严格完整通过，无忽略、异常或基础设施错误；实际 e202 基线为 46/7/0/0，原 34 新增严格完整通过 1 份，另 33 份、全部其余 1008 份及历史守护未执行，不加总旧结果。单文件子阶段通过，字符串整块仍未验收，未提交推送、未跑全量。`make check` 返回 0（Rust 428 通过、0 失败、46 条件忽略；Go race/vet、真实客户端及恢复通过），366 份构建输入与官方回放一致，357 个代码文件、81843 行。旧读取器条件项单独执行 0 项，完整协议元数据未核验。[逐文件、基线及失败日志](mo-regression.md#2026-11-13-字符串组合共同依赖定向验收)。

本次补入 ANY_VALUE、分组校验及通用列名诊断、DECIMAL64/128 精确加减乘、语句内稳定的 UTC_TIMESTAMP(0–6)，无新依赖、ABI 或持久格式（仍 ABI 14/v63）。DECIMAL256、除法/取余、完整混合转换、普通直接字面量类型、动态 UTC 精度和新增表达式持久视图仍受限。TEXT、完整转换/预绑定、字符集、完整协议元数据，以及外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE、完整主键/类型转换和类型化参数等关键缺口保留。RTRIM/LTRIM、REPEAT 的历史 tester 拆列失败本轮未重跑、未改 upstream-ignore；历史守护仍为此前核准的严格 42、含忽略 3，本轮未跑。以下 e202 与更早记录均是历史候选证据，不覆盖当前二进制。

Confirmed（历史）：未提交冻结候选 `e202c722…` 的两份直接原文件均严格完整通过：SUBSTR 89/0/0/0、MID 91/0/0/0，无忽略、异常或基础设施错误。相对实际执行过的 `eda52db9…`（SUBSTR 85/4、MID 91/0），新增严格完整通过 SUBSTR 1 份，MID 保持；两份均在原 34 目标内，另 32 份、全部其余 1007 份及历史守护未执行，不加总旧候选或重叠范围。两文件子阶段通过，字符串整块仍未验收、未提交推送、未启动 1009 全量。集中 `make check` 通过（Rust 424 通过、0 失败、46 条件忽略；Go race/vet、普通/预处理真实客户端及恢复检查通过），364 份构建输入与官方回放一致。本轮未单独补跑旧读取器条件项，完整协议元数据仍未核验。[逐文件与冻结证据](mo-regression.md#2026-11-13-字符串切片及绑定共同依赖定向验收)。

本组补入切片 CHAR/BLOB 重载、精确位置转换，以及表达式缺列诊断和单表/聚合/JOIN/派生表未命名投影的通用外层括号规则，复用现有 bind、numeric_cast 和字符串 owner，无新依赖、ABI 或持久格式（仍 ABI 14/v63）。TEXT 三参数结果类型仍与未类型化字面量混用，UPDATE PREPARE 仍延后绑定表达式；完整转换/隐式重载、字符集、完整协议元数据、DECIMAL 中间计算/类型化参数、外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE 和完整主键等缺口保留。新增持久切片视图仍拒绝。RTRIM/LTRIM、REPEAT 的 tester 表头拆列历史失败未在新候选重跑，保留原失败记录，未改原 case/result、比较器或 upstream-ignore 状态。

Confirmed（历史）：未提交冻结候选 `8ae8fcf6…` 已补入精确 DECIMAL CAST、整数/等长二进制 AND/OR/XOR 及 DATE 诊断去空白，无新依赖、ABI 或持久格式（沿用 ABI 14/v63）。`make check` 通过（Rust 420 通过、46 条件忽略；Go race/vet、普通/预处理真实客户端及恢复通过），本轮未单独执行旧读取器条件项。只串行回放两份未改官方原文件：REVERSE 79/0/0/0 保持严格完整通过，RTRIM/LTRIM 152/2/0/0 仍失败；无忽略、异常或基础设施错误。原 34 本轮新增严格完整通过 **0**，另 32 份、全部其余 1007 份及历史守护未执行，不加总旧结果。剩余第 173、174 行为固定 tester 表头拆列，仍记失败；旧特殊字符标签跳过及旧错误文本被解析为零行表的比较盲区也已独立复现，匹配数不能证明完整元数据或旧拒绝行为一致。两文件阶段和字符串整块仍未通过验收，未提交推送、未启动全量。FLOAT/DOUBLE 到 DECIMAL、完整转换/隐式重载、字符集、完整协议元数据、位聚合、通用 DECIMAL 中间计算/类型化参数，以及外键及级联、CTE、持久 JOIN 视图、LOAD_FILE、完整主键等缺口保留。[当前逐文件、比较盲区与冻结证据](mo-regression.md#2026-11-13-字符串数值转换及位运算共同依赖定向验收)。以下 `0ea7413d…` 等均为各自历史冻结结果，不覆盖当前候选；历史 45 份 passed 守护中严格 42、含忽略 3 本轮均未重跑。

Confirmed（历史）：未提交冻结 `0ea7413d…` 的两份直接原文件中，REVERSE 79/0/0/0，新增严格完整通过 1 份；RTRIM/LTRIM 147/7/0/0，仍失败；无上游忽略、异常或基础设施错误。两份均属原 34，另 32 份、全部其余 1007 份及历史守护未执行，不与旧候选加总。工程检查通过（Rust 417 通过、46 条件忽略；Go race/vet、真实客户端及恢复通过），Unicode 名称及 v63 原子门禁的故障恢复、真实 v62 拒读四场景通过。两文件阶段和字符串整块仍未验收通过，未提交推送、未跑全量。当前剩余 7 处为 DECIMAL CAST 2、位运算/旧诊断 2、非法日期错误空白 1、固定 tester 表头误拆列 2；后者独立复现且仍记失败，未改原文件、产品标签或比较器。完整转换、字符集、完整协议元数据、外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE、完整主键、DECIMAL 中间计算与类型化参数等缺口继续保留。[当前逐文件与边界](mo-regression.md#2026-11-13-unicode-名称共同依赖定向验收)。以下 e62c97ac 等均为历史冻结证据，不覆盖当前候选。

Confirmed：未提交冻结候选 `e62c97ac…` 的四份直接官方原文件均严格完整通过：REPLACE 119/0/0/0、INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0、LOCATE 95/0/0/0，无忽略、异常或基础设施错误。原 34 目标实际执行三份、新增严格完整通过 REPLACE 1 份，另 31 份未执行；LOCATE 在范围外。其余全部 1005 份及历史守护未重跑，不与旧候选或重叠范围加总。四文件子阶段通过，字符串整块仍未验收、未提交推送、未启动 1009 全量。工程门禁通过（Rust 409 通过、45 条件忽略；Go race/vet、真实客户端及恢复通过），真实 v61 读取器拒读 v62 已单独通过；其余旧读取器条件项未逐一补跑，完整协议元数据仍未核验。[逐文件与冻结证据](mo-regression.md#2026-11-13-replace-目录与时间提取共同依赖定向验收)。 本组实现持久列注释及 v62 读取门禁、分来源 EXTRACT、文本除法/DIV，以及列依赖 UPDATE/显式投影 INSERT SELECT 的文本超长诊断。现有检查、常量与直接 VALUES 路径及失败原子性保持，无新增依赖或 ABI。完整转换、字符集、完整协议元数据、外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE、完整主键、DECIMAL 中间计算与类型化参数等关键缺口继续保留。

**Confirmed（临时表及解析共同依赖）：** 冻结候选 `61d323a6…` 的 INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0、LOCATE 95/0/0/0 均严格完整通过，无忽略、异常或基础设施错误。新增 LOCATE 在原 34 之外；原范围只执行两份，新增严格完整通过 0，另 32 份未执行。其余 1006 份及历史守护未重跑，不加总。三文件子阶段通过，字符串整块仍未验收、未提交推送、未启动全量。工程门禁通过（Rust 401 通过、44 条件忽略；Go race/vet、真实客户端和恢复通过），同归档关闭会话探针通过；旧读取器未补跑，完整协议元数据仍未核验。会话临时表已有私有内存存储、事务回滚、遮蔽、数据库删建代际及持久视图隔离子集，不能称临时表完整能力；临时 ALTER/TRUNCATE/后建索引/DROP TEMPORARY TABLE、CTAS、外键等仍拒绝。完整转换、字符集、协议、外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE、主键和 DECIMAL 等关键缺口保留。[本候选验收](mo-regression.md#2026-11-13-会话临时表及解析共同依赖定向验收)；下列均为各自冻结历史。

**Confirmed（类型化字符串赋值共同依赖）：** 冻结候选 `9963233b…` 的 INSTR、SUBSTRING_INDEX 严格完整通过，LOCATE 82/13/0/0 仍失败（解析文案 1、临时表建表拒绝 1、级联 11）。原 34 仅执行两份，新增严格完整通过 SUBSTRING_INDEX 1 份，另 32 份未执行；LOCATE 在原范围外。其余 1006 份及历史守护未重跑，无忽略、异常或基础设施错误，不与旧结果加总；三文件阶段及整块仍未通过，未提交推送、未启动全量。类型化 VALUES/UPDATE/INSERT SELECT、文本默认值归一和 INSERT 列数/长度错误已有有限实现，无新 ABI/格式；工程门禁通过（Rust 393 通过、44 条件忽略），旧读取器未单独补跑。完整转换及通用错误、DECIMAL 中间运算和类型化参数、字符集与协议元数据、外键、CTE、临时表、位聚合、持久 JOIN 视图和 LOAD_FILE 等缺口保留。[本候选验收](mo-regression.md#2026-11-13-类型化字符串赋值共同依赖定向验收)；下文各候选均为冻结历史。

**Confirmed（字符串标量表达式共同依赖）：** 冻结候选 `0d5922df…` 三份直接官方原文件为 INSTR 91/0/0/0、SUBSTRING_INDEX 95/2/0/0、LOCATE 80/15/0/0（匹配/失败/忽略/异常）；严格完整通过 1 份、失败 2 份，无忽略、异常或基础设施错误。原 34 只执行两份，新增严格完整通过 INSTR 1 份，另 32 份未执行；LOCATE 在原范围之外。其余 1006 份及历史守护未重跑，不与前一搜索候选或重叠范围加总。三文件阶段及整块未通过，未提交推送、未启动全量。最终 `make check` 返回 0，Rust 389 通过、44 条件忽略，Go race/vet、真实客户端和恢复检查通过；旧读取器条件测试未单独重跑。`make inventory` 为 342 个代码文件、76657 行，逐文件行数、边界与无环检查通过。SUBSTRING_INDEX 剩余两处为 DML 错误文案；LOCATE 剩余两处 VARCHAR 超长文案、一处解析文案和临时表建表拒绝及十一处级联。独立标量子查询及 ISNULL 已有有限子集，相关查询及新持久视图仍拒绝，完整转换和协议元数据未对齐。[最新定向证据](mo-regression.md#2026-11-13-字符串标量表达式共同依赖定向验收)。

此前搜索冻结候选 `9286ae29…` 的工程门禁通过，六份定向原文件仅 EMPTY 严格完整通过（原 34 之外），另五份失败；原 34 执行三份、严格通过零份、另 31 份未执行。该结果不覆盖后续标量子查询与 ISNULL 接续；历史守护、全量未重跑，整块未交付。下文 SHA `35d38860…` 为更早冻结历史；外键、CTE、临时表、位聚合、持久 JOIN 视图、LOAD_FILE、完整转换、DECIMAL 中间运算及类型化参数、字符集和协议元数据等缺口仍在。

**Confirmed（此前字符串扩展字面量共同入口）：** 冻结候选 SHA `35d38860…` 仅串行运行 4 份直接相关官方原文件：严格完整通过 2 份、失败 2 份。其余 1005 份未执行，原 34 目标中另 32 份未执行；历史守护未重跑，不与旧候选或重叠范围加总。整块尚未验收通过，未提交推送、未启动 1009 全量。 二进制持久列不再列为未实现；完整转换、外键、位聚合、CTE、临时表、字符集与协议元数据仍是关键缺口。新数值入口和 DATE/TIME/TIMESTAMP 有限子集的证据见[本候选定向记录](mo-regression.md#2026-11-13-字符串扩展字面量共同入口定向验收)。

**Confirmed（此前冻结候选 SHA `473b4333…`，字符串扩展二进制列与表达式）：** 最终候选（SHA `473b4333…`）集中执行 6 份直接原文件：严格完整通过 2、失败 4，无忽略、异常或基础设施错误；其余 1003 份（含原 34 目标另 31 份）未执行，历史守护未重跑。整块未通过验收，未提交推送、未启动全量。 BINARY/VARBINARY/BLOB 持久列与 v61 门禁、字节组合、HEX、有效 UTF-8 LIKE 及 UINT64 长度结果赋值已实现有限子集，复用既有 owner，无新依赖。最终 `make check` 返回 0，Rust 377 通过、44 条件忽略，Go race/vet、真实客户端及恢复检查通过；真实 v60 读取器拒读 v61 单独通过，其余条件项未逐一补跑。 非 UTF-8 文本/LIKE、通用 DECIMAL、无符号算术、外键、CTE、位聚合、LOAD_FILE、完整转换及协议仍有缺口。[逐文件与限制](mo-regression.md#2026-11-13-字符串扩展二进制列与表达式定向验收)。

**Confirmed（此前未提交候选 SHA `6a29e56a…`）：** 字符串扩展共同依赖的三份直接原文件中，仅 LPAD/RPAD 新增严格完整通过 1 份；SPACE passed 含 2 条上游忽略，REPEAT 因固定 tester 将原表头的连续空格拆为两列而仍失败。该解析路径已独立复现，不能改原 case/result、忽略失败或算完整通过。阶段未全部通过，未提交推送；该旧候选其他 1006 份未执行，历史守护未重跑，未启动全量。二进制持久列、非 UTF-8 转换、通用 DECIMAL、完整日期转换、持久视图及协议元数据仍保留；见[定向证据](mo-regression.md#2026-11-13-字符串扩展共同依赖定向验收)。

**Confirmed（2026-11-13 接续验收）：** 字符串扩展有界实现及共同转换已通过工程门禁，原 45 份通过文件全部保持，但 34 份目标仍全部失败，**新增完整通过文件为 0**。范围内混合报告为 45/420/1/16/1（通过/失败/上游忽略/异常/未执行），无记录的基础设施错误；526 份未进入本轮范围，没有启动 1009 文件全量。二进制字符串、TINYTEXT/MEDIUMTEXT/LONGTEXT、TRIM/OCT/SPLIT_PART/GROUP_CONCAT、FROM_UNIXTIME/TO_DATE、部分表达式/赋值及协议元数据仍阻止原文件闭环，完整目标不变。复合 DECIMAL 和类型化 DECIMAL 参数、持久视图及表达式深度资源差异见 [ADR 0119](adr/0119-string-expansion.md)，精确口径见[接续验收](mo-regression.md#2026-11-13-字符串扩展接续验收)。

**Confirmed（2026-11-13）：** `LPAD`、`RPAD`、`REPEAT` 和 `SPACE` 已有有界子集；34 份目标原文件仍全部失败，旧版同夹具新增 195 次匹配、丢失 0 次，45 份通过项保持。阶段范围外 526 份未重跑；范围内尚有异常和清理连接错误，完整类型、持久视图及结果差异仍是缺口。见[阶段回归](mo-regression.md#2026-11-13-字符串填充与重复阶段回归)和 [ADR 0119](adr/0119-string-expansion.md)。

**Confirmed（2026-11-13）：** 日期时间字段提取最终二进制已取得 72 领域、1009 份官方原文件报告，234 份含异常文件隔离复跑后的混合口径为 **45 通过、952 失败、7 上游忽略、4 异常、1 未执行**；另有两份失败文件清理写事务冲突。混合结果不是跨领域端到端执行，完整状态与聚类见[全量回归](mo-regression.md#2026-11-13-日期时间字段提取二进制全量与隔离复跑)。函数、通用 SQL、表达式、约束和 ALTER 的拒绝覆盖不同依赖；几何、JSON、字符串、连接、权限及存储等目标均保留。

**Confirmed（2026-11-13）：** 日期时间字段提取已有有限子集；最终二进制的 33 份目标原文件为 3 通过、30 失败，此前 42 份通过项保持，目标同夹具新增 313 次匹配、丢失 0 次。目标文件无异常或基础设施错误，守护范围中的其他文件仍有异常或未执行项；这不是全量结果。完整日期时间转换、持久视图及元数据仍待对齐；TIME `HOUR` 的固定源码与隔离镜像行为不同，详见 [ADR 0118](adr/0118-temporal-components.md) 和[阶段回归](mo-regression.md#2026-11-13-日期时间字段提取阶段回归)。

**Confirmed（2026-11-13）：** 有限整数和浮点标量 `/`、`DIV`、`%`、`MOD` 及默认严格写入的除零行为已实现；精确十进制表达式、部分混合类型、动态 SQL 模式及持久视图仍有缺口。1009 份原文件的领域运行与 234 份异常文件隔离复跑的混合口径为 **42 通过、955 失败、7 上游忽略、4 异常、1 未执行**，另有两份清理写冲突，既有 42 份通过项保持；混合结果不是跨领域端到端执行。45 份目标在同夹具新增 162 次匹配、丢失 0 次，均仍失败。详见 [ADR 0117](adr/0117-scalar-division.md) 和[全量回归](mo-regression.md#2026-11-13-标量除法二进制全量与隔离复跑)。

**Confirmed（2026-11-13）：** 数值 `CAST` 有[整数和浮点子集](adr/0116-numeric-cast.md)，支持部分字符串和数值来源及 SIGNED/UNSIGNED 别名。该二进制对 1009 份原文件均取得领域报告，并隔离复跑 234 份含异常文件；混合口径为 **42 通过、955 失败、7 上游忽略、4 异常、1 未执行**，另有两份清理写冲突，既有 42 份通过项保持。混合结果不是一次跨领域端到端运行，仍含异常语句；11 份声明系统身份的补跑均失败但异常为零。完整类型转换、浮点文本语法、持久视图和错误/元数据仍待对齐，详见[全量回归与聚类](mo-regression.md#2026-11-13-数值-cast-二进制全量与隔离复跑)。

**Confirmed（2026-11-13）：** 非相关整数 `generate_series` 通过既有查询及逐表权限路径支持有限 SELECT、JOIN 和 INSERT SELECT；10 万行、准备参数、极值和权限撤销有定向覆盖。1009 份官方原文件的混合口径为 42 通过、955 失败、7 上游忽略、4 异常、1 未执行；另有 2 份清理写冲突，之前 41 份通过项保持。同范围可比的 232 份文件新增 43 次匹配、丢失 10 次，丢失涉及数据准备成功后触发扫描及连接预算。[回归口径](mo-regression.md#2026-11-13-整数系列二进制全量与隔离复跑)。日期时间系列、相关 APPLY、其他表函数、通用 `CAST(... AS BIGINT)` 和大结果流式执行仍缺失，原 `function/table_func_generate_series.test` 仍有不一致；详见 [ADR 0115](adr/0115-integer-series.md)。

**Confirmed（2026-11-13）：** 大对象删表、删库、截表和删索引改用事务内范围清理，不再受原有行或索引键物化预算限制；redb 本身资源成本、取消边界及并发差异仍在。480 份相关或守护官方原文件中 41 通过、421 失败、1 上游忽略、16 异常、1 未执行，另有一份同步连接错误；此前 41 份通过项保持，529 份本阶段未选。`window/window.sql` 中此前丢失的两条删除重新匹配，两个事务插入文件未再出现删库清理错误但仍失败。详见 [ADR 0114](adr/0114-range-cleanup.md) 与[阶段回归](mo-regression.md#2026-11-13-事务范围清理阶段回归)。

**Confirmed（2026-11-13）：** 有界 `INSERT ... SELECT` 复用同一事务视图及目标写入、索引约束和来源鉴权；自读、空结果列数、预处理、权限撤销和失败原子性已有定向覆盖。CTE、UNION、表函数、IGNORE、冲突更新、完整类型转换和大结果 spill 仍待实现；4 MiB 来源结果预算及所测参考差异见 [ADR 0113](adr/0113-insert-select.md)。该版 1009 份官方原文件均有领域报告，234 份含异常文件隔离复跑后的混合口径 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），5 份另有基础设施错误，既有 41 份通过项保持。该口径不是跨领域端到端执行；同夹具可比的 153 份目标新增 258 次匹配、丢失 4 次，当时涉及删表和删库超过扫描预算、并发事务重试不同。删除路径后续调整见 [ADR 0114](adr/0114-range-cleanup.md)。详见[全量回归](mo-regression.md#2026-11-13-insert-select-二进制全量与隔离复跑)。

**Confirmed（2026-11-13）：** TIME 二进制的 72 领域和 234 份异常文件隔离复跑覆盖 1009 份官方原文件；混合口径 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突，既有 41 份通过项保持。混合结果不是跨领域端到端执行；直接拒绝 INSERT 查询来源涉及 205 份文件，包含表函数等其他未实现的前置条件，不可按文件数推算收益。[逐文件与聚类](mo-regression.md#2026-11-13-time-二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** TIME 列和协议已有有限子集；最终二进制的 114 份相关及守护原文件为 **41 通过、73 失败**，此前 41 份通过项保持，另 895 份未在该二进制上重跑，214 条异常集中于一份测试身份不匹配文件。空字符串结果和原 result 存在影响数据的差异，完整转换、函数、算术及协议仍有缺口；格式 v60 不可降级，见 [ADR 0112](adr/0112-time-columns.md) 和[阶段回归](mo-regression.md#2026-11-12-time-列阶段回归)。

**Confirmed（2026-11-12）：** 主键更新二进制的 72 领域和 234 份异常文件隔离复跑覆盖 1009 份官方原文件；混合口径 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），3 份另有同步或清理错误，既有 41 份通过项保持。混合口径不是跨领域端到端执行；主键/自增更新及重复赋值共用拒绝仍涉及 9 份，无精度 `TIME` 拒绝涉及 36 份，原因可重叠或连锁，不能按文件数预测收益。[逐文件与聚类](mo-regression.md#2026-11-12-主键更新二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 非自增单列主键更新和从旧行计算赋值已有有限实现；主键、二级索引及事务故障恢复经过定向验证。121 份相关及守护原文件 **41 通过、80 失败**，此前 41 份通过项保持，其他 888 份本阶段未重跑；48 份目标在相同夹具下新增 177 次匹配、丢失 0 次。自增列更新、复合主键、外键、UPDATE JOIN、完整转换与错误等仍缺失；详见 [ADR 0111](adr/0111-primary-key-update.md) 和[阶段回归](mo-regression.md#2026-11-12-非自增单列主键更新阶段回归)。

**Confirmed（2026-11-12）：** 字符串截取二进制的 72 领域和 234 份异常文件隔离复跑覆盖 1009 份官方原文件；混合口径为 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），另有 3 份同步或清理错误，且仍有异常语句。该混合口径不是跨领域端到端执行。直接拒绝主键/自增更新或重复赋值涉及 48 份文件，`TIME` 无精度类型拒绝涉及 36 份；类别混杂且可连锁，不可按文件数推算收益。[全量回归与聚类](mo-regression.md#2026-11-12-字符串截取二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 字符串截取及左右截取已有有界子集。95 份相关及守护原文件 **41 通过、54 失败**，此前 40 份通过项保持并新增一份通过；其他 914 份本阶段未重跑。23 份目标同夹具新增 193 次匹配、丢失 0 次，不能视为完整字符串功能对齐。DECIMAL 等转换、持久视图、字符集和部分元数据仍有缺口，详见 [ADR 0110](adr/0110-string-slices.md) 与[原 case 记录](mo-regression.md#2026-11-12-字符串截取阶段回归)。

**Confirmed（2026-11-12）：** `LTRIM`、`RTRIM`、`REVERSE`、`UPPER`/`LOWER` 及别名已有有界子集。92 份相关及守护原文件 **40 通过、52 失败**，此前 40 份通过项保持；其他 917 份本阶段未重跑。20 份目标同夹具新增 59 次匹配、丢失 0 次，不能视为完整字符串功能对齐。DECIMAL 等隐式转换、持久视图、字符集及部分元数据仍有缺口，详见 [ADR 0109](adr/0109-string-transformations.md) 和[原 case 记录](mo-regression.md#2026-11-12-字符串转换阶段回归)。

**Confirmed（2026-11-12）：** 删列与重命名二进制对 72 领域的 1009 份官方原文件均取得报告，并隔离复跑 234 份含异常文件。混合口径 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份清理写事务冲突与失败文件重叠；此前 40 份通过项保持。混合口径不是一次跨领域端到端运行。函数未实现涉及 333 份、表达式未实现 151 份，类别及连锁失败可重叠；详见[全量记录](mo-regression.md#2026-11-12-删列与重命名二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 单列删除与重命名已有有限实现，调整行、索引、自增槽位和嵌套通配视图。113 份相关及守护原文件 **40 通过、73 失败**；另 896 份本阶段未重跑，214 条异常源于一份文件的系统测试会话连接失败。41 份目标同夹具新增 147 次匹配、丢失 0 次，不能视为完整 ALTER 对齐。MODIFY/CHANGE、多列、外键、复合主键、完整视图依赖、大表在线变更及迁移回退仍是缺口，详见 [ADR 0108](adr/0108-alter-column-reshape.md) 和[原 case 记录](mo-regression.md#2026-11-12-删列与重命名阶段回归)。

**Confirmed（2026-11-12）：** 在自增列前加列后，计数器身份随 schema 保持稳定，不再因列位置变化而使实例停止；首次使用稳定槽位需升级至 v59，旧程序拒读，已由旧程序错误重排的 schema 不能自动推断修复。122 份相关及守护原文件为 **40 通过、82 失败**，此前 40 份通过项保持，其余 887 份本阶段未重跑；主口径含 417 条会话连接失败后的异常，三份声明系统身份的文件另行补跑后异常为零但仍失败。自增预分配、其他 ALTER 及迁移仍有缺口，具体风险和证据见 [ADR 0107](adr/0107-stable-sequence-columns.md) 与[阶段回归](mo-regression.md#2026-11-12-加列自增计数器阶段回归)。

**Confirmed（2026-11-12）：** 谓词子查询二进制已完成 72 领域、1009 份官方原文件报告及 234 份异常文件隔离复跑。混合口径 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写事务冲突；此前 40 份通过项保持。混合结果不是一次跨领域端到端运行，原 case/result 和资源摘要未变；完整状态、基础设施错误和共同根因见[全量记录](mo-regression.md#2026-11-12-谓词子查询二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 独立 `EXISTS`、`NOT EXISTS` 和单列 `IN`、`NOT IN` 谓词子查询有有限实现，相关及行值子查询、完整转换、写入和持久视图仍缺失。125 份相关及守护原文件为 **40 通过、85 失败**，此前 40 份通过项保持；66 条后续语句因三个原文件的租户连接失败而异常，另 884 份未在本阶段重跑。事务视图、逐对象鉴权、逻辑预算与差分见 [ADR 0106](adr/0106-independent-predicate-subqueries.md) 和[阶段回归](mo-regression.md#2026-11-12-独立谓词子查询阶段回归)。

**Confirmed（2026-11-12）：** `SHOW DATABASES` 和 `SHOW TABLES` 的 `LIKE`、有限 `WHERE` 与指定库已有子集；93 份相关及守护原文件为 **40 通过、53 失败**，此前 40 份通过项保持，其余 916 份未在本阶段重跑。`SHOW FULL TABLES`、完整目录元数据、参数化过滤、快照和发布订阅等仍缺失；参考、权限与资源边界见 [ADR 0105](adr/0105-show-catalog-filters.md)，详细口径见[阶段回归](mo-regression.md#2026-11-12-数据库与表目录过滤阶段回归)。

**Confirmed（2026-11-12）：** DISTINCT 二进制完成 72 领域、1009 份官方原文件的领域运行及 234 份含异常文件隔离复跑；混合口径 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），与文件状态重叠的基础设施错误为 3 份。补充隔离复跑显示其中一份连接超时不再出现，另一份清理写冲突仍存在；两份原文件均未通过。原输入及资源未变，既有 40 份通过项保持；混合口径不是一次跨领域端到端运行，详见[全量记录](mo-regression.md#2026-11-12-distinct-二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 普通 `SELECT DISTINCT` 的有限标量去重已用于单表、普通表连接、聚合和单派生来源；147 份相关及守护原文件为 **40 通过、107 失败**，此前 40 份通过项保持，另 862 份未在本阶段重跑。214 条异常集中在一份文件的系统会话夹具，使用原文件声明的身份补跑后异常为零但仍失败；范围、资源上限、参考和剩余缺口见 [ADR 0104](adr/0104-select-distinct.md) 与[阶段回归](mo-regression.md#2026-11-12-select-distinct-阶段回归)。

**Confirmed（2026-11-12）：** 派生表二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突。此前 40 份通过项保持；混合口径不是一次跨领域端到端运行。详见[全量记录](mo-regression.md#2026-11-12-派生表二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 单个非 LATERAL 派生来源已有有界实现，支持嵌套、列别名、内层普通表连接、既有聚合和逐表鉴权；163 份相关及守护原文件为 **40 通过、123 失败**，此前 40 份通过项保持，其余 846 份未在该阶段选择中重跑。当时外层 JOIN、相关及表达式子查询、CTE、UNION、DISTINCT 和持久视图尚未实现；此后 DISTINCT 已补子集，物化预算和元数据差异见 [ADR 0103](adr/0103-derived-table-sources.md) 与[阶段回归](mo-regression.md#2026-11-12-派生表阶段回归)。

**Confirmed（2026-11-12）：** 条件表达式二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突。此前 38 份通过项保持；混合口径不是一次跨领域端到端运行。实际“子查询未实现”涉及 54 份，派生表或表函数拒绝涉及 98 份；类别和连锁错误可重叠。11 份原文件声明系统测试身份的补充回放均失败但异常为零，与主统计分开；详见[全量记录](mo-regression.md#2026-11-12-条件表达式二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** `CASE`、`IF`、`IFNULL`、`COALESCE`、`NULLIF` 的整数、文本、布尔和 NULL 子集已接入标量查询、过滤和写入谓词。100 份相关及守护原文件为 **40 通过、60 失败**，此前 38 份通过项保持；其他 909 份未在该阶段选择中重跑。完整类型转换、混合布尔/整数比较、有符号/无符号结果、持久视图及预处理类型推断仍有缺口；参考与取舍见 [ADR 0102](adr/0102-conditional-expressions.md)，具体结果见[阶段回归](mo-regression.md#2026-11-12-条件表达式阶段回归)。

**Confirmed（2026-11-12）：** LIKE/NOT LIKE 的有限文本、NULL、过滤、连接和写入谓词，以及 ASCII ILIKE、预处理参数和普通字符串中 `\_`/`\%` 的解析已有子集。96 份相关及守护原文件为 **38 通过、58 失败**，此前 37 份通过项保持；其他 913 份未在该阶段选择中重跑。持久视图中的 LIKE、非 ASCII ILIKE、显式 ESCAPE、完整类型转换及排序规则仍未对齐；见 [ADR 0101](adr/0101-like-and-string-escapes.md) 和[阶段回归](mo-regression.md#2026-11-12-like-阶段回归)。

**Confirmed（2026-11-12）：** BETWEEN 二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **37/960/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突。此前 37 份通过项保持；混合口径不是一次跨领域端到端运行。函数、表达式、子查询未实现分别涉及 338、160、54 份；派生表或表函数拒绝涉及 98 份，类别及连锁错误可重叠。[全量记录](mo-regression.md#2026-11-12-between-二进制全量与隔离复跑)记录了 LIKE 及解析器共同根因。

**Confirmed（2026-11-12）：** `BETWEEN` / `NOT BETWEEN` 已接入有界标量比较、过滤、连接及写入谓词；元组、完整隐式转换、错误和持久视图定义仍有缺口。121 份相关及守护原文件为 37 通过、84 失败，此前 37 份通过项保持；其他 888 份未在该阶段选择中重跑。完整限制与参考见 [ADR 0100](adr/0100-bounded-between.md)，官方逐文件证据见[阶段回归](mo-regression.md#2026-11-12-between-阶段回归)。

**Confirmed（2026-11-12）：** 普通表连接二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **37/960/7/4/1**（通过/失败/上游忽略/异常/未执行），三份另有同步超时或清理写冲突。领域口径及混合口径的语句异常仍分别为 29441 和 2029；混合结果不是一次跨领域端到端执行。此前 35 份通过项保持。实际错误中函数、表达式、子查询分别涉及 337、180、54 份；派生表或表函数拒绝涉及 98 份。类别重叠且可能连锁，不能直接推算修复收益；详见[全量记录](mo-regression.md#2026-11-12-普通表连接二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 普通表的有界连接子集已实现，阶段回归的 99 份原文件为 36 通过、63 失败，其他 910 份未在该阶段选择中重跑；先前 35 份通过项保持。110 条异常来自一份文件的显式测试身份与默认夹具不符；用该文件声明的身份补跑后进入比较但仍失败。连接视图/系统表、USING/NATURAL、混用逗号与 JOIN、派生表、spill 和完整资源治理等仍是缺口，参见 [ADR 0099](adr/0099-bounded-table-joins.md)与[阶段证据](mo-regression.md#2026-11-12-普通表连接阶段回归)。

**Confirmed（2026-11-12）：** 数值聚合二进制的 1009 份原文件已完成领域报告；234 份含异常文件全部隔离复跑。混合口径通过/失败/上游忽略/异常/未执行为 **35/962/7/4/1**，另有两份清理写冲突与文件状态重叠；不是一次跨领域端到端运行。此前 35 份通过项保持；本轮实际错误中 JOIN 拒绝涉及 155 份、多 FROM 拒绝 78 份、函数未实现 334 份；类别可重叠且可能连锁失败。完整口径和证据见[全量记录](mo-regression.md#2026-11-12-数值聚合二进制全量与隔离复跑)。

目标是固定版本 MO 的完整对外能力，而非现有应用 SQL 的子集。能力状态和已经实现的细节以
[兼容矩阵](compatibility.md)为准；阶段门禁见[路线图](roadmap.md)，原始回归记录见
[mo-regression](mo-regression.md)。本表是实施队列，不代表任何整类能力已验收。

基准为 `matrixorigin/matrixone@f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 和官方
`mo-tester@309a0ca650e0c55e90292767fd61e4976818d66d`；以下用例路径均相对其
`test/distributed/cases/`，同目录 `.result` 是原始预期。列出的文件是入口和代表样例，
不是限定范围；每项实施时须跑受影响的原始 case/result，记录失败、上游忽略和未执行，
不改预期或把自写测试当作替代。源码与本机 4.2.8 镜像是否同版仍为 Unverified。


## 当前最大的执行阻塞

**Confirmed（2026-11-12）：** 字符串函数最终二进制对 1009 份原文件完成 72 领域报告；领域口径 23/751/7/227/1，234 份异常文件隔离复跑后的混合口径 35/962/7/4/1（通过/失败/上游忽略/异常/未执行），语句 40016/53078/1179/2029。2 份清理写冲突与文件状态重叠，混合结果不是一次跨领域端到端运行；35 份既有通过项保持。详见[全量记录](mo-regression.md#2026-11-12-字符串函数二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 关系别名二进制对全部 1009 份原文件完成领域报告，领域口径 23/751/7/227/1；234 份含异常文件隔离复跑后的混合口径为 35/962/7/4/1（通过/失败/上游忽略/异常/未执行），语句 39960/53134/1179/2029。两份清理写冲突与文件状态重叠，混合结果不是一次跨领域端到端运行。全部原 case/result 摘要未变，具体口径和剩余异常见[全量记录](mo-regression.md#2026-11-12-关系别名二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 关系别名的全量混合报告中，函数未实现涉及 356 份、表达式未实现 173 份，JOIN 拒绝涉及 155 份，派生表/表函数拒绝涉及 98 份。长度及拼接函数名与未实现函数错误共现 219 条、涉及 64 份文件；各类可重叠且可能有连锁失败。字符串、整数、BOOL、DATE 和 NULL 的有界子集现已实现，完整转换、持久视图及字段标签仍未完成；参考和取舍见 [ADR 0097](adr/0097-string-functions.md)，[实际聚类](../compatibility/results/2026-11-12-alias-full-suite-clusters-macos-arm64.json)不等于通过收益。

**Confirmed（2026-11-12）：** 单来源关系别名和列限定已有有限实现；相关及守护原文件 96 份为 35 通过、61 失败，此前 35 份通过项保持，另 913 份未在新二进制上重跑。完整 JOIN、子查询和派生表仍未完成；详见[阶段回归](mo-regression.md#2026-11-12-单来源关系绑定阶段回归)。

**Confirmed（2026-11-12）：** 显式事务 DDL 二进制的 72 领域 1009 份文件均有报告；领域口径为 23/751/7/227/1，234 份异常文件隔离复跑后的混合口径为 35/962/7/4/1（通过/失败/上游忽略/异常/未执行），语句匹配/不一致/忽略/异常为 39924/53170/1179/2029。3 份同步连接超时或清理写冲突与文件状态重叠。混合口径不是跨领域端到端执行；详见[全量回归](mo-regression.md#2026-11-12-显式事务-ddl-二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 显式事务 DDL 新二进制的 101 份相关及守护文件为 35 通过、66 失败，其余 908 份本阶段未重跑；32 份历史通过项保持。89 条异常均来自一个文件的测试会话身份不匹配，该文件使用其声明的测试身份补跑后仍有 39 条不一致。与旧二进制比较的一条删库匹配因单写者冲突造成后续状态差异而减少；详见[阶段回归](mo-regression.md#2026-11-12-显式事务-ddl-阶段回归)。

**Confirmed（2026-11-12）：** 删除索引后二进制的 72 领域 1009 份文件均有报告：领域口径 20 通过、754 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 32/965/7/4/1，语句 39510/53584/1179/2029。23 份含异常语句，2 份清理写冲突与文件状态重叠。混合口径不是一次跨领域端到端执行；详见[全量回归](mo-regression.md#2026-11-12-删除索引后二进制全量回归)。

该报告的实际未实现错误涉及函数 356 份、表达式 210 份、连接/别名/表函数 247 份、外键 66 份；显式事务 DDL 拒绝有 179 条/37 份。各类别可能重叠或包含连锁错误，不能直接推定修复收益。显式事务中的有限库、表、视图及索引 DDL 已按 [ADR 0095](adr/0095-explicit-transaction-ddl.md) 接入已有 redb 事务；完整并发、授权 DDL 与失败语义仍须继续验证。逐项分类见[机器证据](../compatibility/results/2026-11-12-drop-index-full-suite-clusters-macos-arm64.json)。

**Confirmed（2026-11-12）：** 对已有行创建索引后二进制的 72 领域 1009 份文件均有报告：领域口径 20 通过、754 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 32/965/7/4/1，语句 39470/53624/1179/2029。此前 31 份通过项保持；23 份含异常语句、2 份清理写冲突与文件状态重叠。混合报告不是一次跨领域端到端运行；详见[全量回归](mo-regression.md#2026-11-12-对已有行创建索引后二进制全量回归)。

删除索引阶段先重跑 81 份相关及守护文件，32 通过、49 失败；32 份历史通过项保持。该阶段报告的 928 份未重跑项随后在本节首段的删除索引二进制全量运行中得到记录；详见[阶段回归](mo-regression.md#2026-11-12-删除索引阶段回归)。

此前对已有行建索引的阶段回归另有 101 份相关及守护文件：32 通过、69 失败；89 条异常另用原文件 dump 夹具补跑后进入比较。两条先前匹配因新建成功而 DROP INDEX 当时尚未实现变为不一致；详见[阶段回归](mo-regression.md#2026-11-12-对已有行创建索引阶段回归)。

全量混合报告的未实现错误聚类涉及函数 356 份、表达式 210 份、连接/别名/表函数 247 份，外键 66 份；`SHOW` 的 `ShowVariable` AST 涉及 111 份，包含不同 SHOW 语句而非单一系统变量根因。同一文件可重叠，且可能有前置或连锁错误；进一步分类见[机器证据](../compatibility/results/2026-11-12-create-index-full-suite-clusters-macos-arm64.json)。函数名是 SQL 共现而非已证实的失败函数；实施时须核实实际语义与依赖。建表时有限普通/唯一索引、有限 SHOW INDEX 和对已有行创建索引已落地；优化器、ALTER INDEX、单项 INDEX 权限和完整约束仍缺失，见 [ADR 0091](adr/0091-secondary-indexes.md)、[ADR 0092](adr/0092-show-index.md)、[ADR 0093](adr/0093-create-index.md) 和 [ADR 0094](adr/0094-drop-index.md)。

**Confirmed（2026-11-12）：** JSON 二进制的 72 领域全部 1009 份文件均有报告，领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 31/966/7/4/1，语句 37601/55493/1179/2029。此前 31 份通过项保持；23 份含异常语句、2 份有清理写事务冲突。另以不同的 root/dump 夹具补充回放 11 份，均仍失败，原先完全异常的 `clone_dup.sql` 已进入比较。混合结果不是一次跨领域端到端运行；异常不能等同独立 SQL 缺陷，详见[全量回归](mo-regression.md#2026-11-12-json-二进制全量与隔离复跑)。

JSON 列已有[有限子集](adr/0090-json-columns.md)，比较、排序、函数和完整转换仍缺失。新报告中表约束、ALTER、列选项实际错误分别涉及 158、74、82 份；约束首个被拒项按 AST 分类为普通索引 80、唯一约束 48、外键 64、全文索引 9 份，另有 37 份实际遇到 `CREATE INDEX` 未实现。同一文件可属于多个类别，不能按数量推定通过数。索引须完整维护事务、数据和元数据，不能静默忽略声明；具体根因及逐项证据见[分类报告](../compatibility/results/2026-11-12-json-full-suite-clusters-macos-arm64.json)。

**Confirmed（2026-11-12）：** BIGINT UNSIGNED 阶段 72 领域的 1009 份文件均有报告，领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 31/966/7/4/1，语句 37145/55949/1179/2029。23 份含异常语句，2 份有清理写事务冲突；一次隔离复跑超时，延长时限后取得失败报告。显式 root 夹具的补充回放另行记录，混合结果不是一次跨领域端到端运行。详见[全量回归](mo-regression.md#2026-11-12-bigint-unsigned-子集与全量回归)。

BIGINT UNSIGNED 的 u64 值、单列主键、有限比较和自增、持久化及客户端已有[子集](adr/0089-unsigned-bigint.md)，`LAST_INSERT_ID()` 的 uint64 读回见 [ADR 0141](adr/0141-auto-increment-create-start.md)；完整转换和运算仍有缺口。本次实际建表/加列错误中表约束涉及 158 份、ALTER 操作 74 份、列选项 82 份、JSON 55 份；类别与文件可重叠，约束和 ALTER 各含多种语义，不能把数量当作预计修复数。

**Confirmed（2026-11-12）：** BOOL 阶段 72 领域的 1009 份文件均有报告，领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后混合口径为 31/966/7/4/1，语句 36649/56445/1179/2029。混合口径中 23 份含异常语句，2 份有清理写事务冲突，显式 root 会话的 12 条语句仍未执行；混合结果不是一次跨领域端到端执行。BOOL 仅有[有限子集](adr/0088-boolean-columns.md)，非 0/1 整数赋值仍拒绝，详见[全量回归](mo-regression.md#2026-11-12-bool-列子集及全量回归)。

BOOL 阶段的实际建表/加列错误涉及表约束 158 份、ALTER 操作 74 份、BIGINT UNSIGNED 73 份、JSON 53 份；这是旧二进制统计。同一文件与多类错误可重叠，也可能有后续阻塞。此前表约束的逐语句分类见[机器证据](../compatibility/results/2026-11-12-defaults-table-constraint-clusters-macos-arm64.json)。

**Confirmed（2026-11-12）：** TIMESTAMP 阶段 72 领域的 1009 份文件有报告，领域口径为 18 通过、756 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后混合口径为 30/967/7/4/1，语句 36434/56660/1179/2029。混合结果包含 2 份准备/清理错误和 23 份含异常语句的文件；显式 root 夹具连接失败的 12 条语句仍未执行。混合口径不是一次跨领域端到端执行。TIMESTAMP 和会话时区仅有[有限子集](adr/0087-timestamp-session-time-zone.md)，夏令时边界仍与参考服务不同，详情见[全量回归](mo-regression.md#2026-11-12-timestamp-与会话时区阶段回归)。

**Confirmed（2026-11-12）：** DATETIME 阶段冻结二进制对 1009 份原 case 的 72 领域官方执行均有报告；领域口径为 18 通过、756 失败、7 上游忽略、227 异常、1 未执行。234 份含异常文件独立复跑后混合口径为 30/967/7/4/1，语句 35014/58080/1179/2029；2 份有准备/清理错误，与文件状态重叠。混合结果不是一次跨领域端到端执行，详见[全量回归](mo-regression.md#2026-11-12-datetime-二进制全量及隔离复跑)。

DATETIME 列、精度、单列主键和有限比较已有[子集](adr/0085-datetime-columns.md)。新混合报告的实际错误中，表约束和 ALTER 操作分别涉及 154、74 份，但各自混有多种语义；TIMESTAMP 类型涉及 103 份。列选项错误经 MySQL AST 解析后，首个被拒选项为字面量默认值的涉及 87 份，其他有 UNIQUE、COMMENT、表达式默认值等，见[分类证据](../compatibility/results/2026-11-12-datetime-ddl-option-clusters-macos-arm64.json)。这些文件可重叠，也可能继续被其他缺口阻断，不能当成修复后通过数。DATE 阶段另有影响数据的整数谓词/DELETE 对照差异，见 [ADR 0084](adr/0084-date-columns.md)。

字面量默认值已有[有限子集](adr/0086-literal-column-defaults.md)，动态表达式、完整类型转换和 ALTER 仍是缺口；上述 87 份的统计来自此前 DATETIME 二进制，不代表当前已解除的文件数。新二进制的[全量及隔离报告](mo-regression.md#2026-11-12-字面量默认值阶段回归)中，TIMESTAMP 缺失涉及 107 份；表约束错误经 AST 分类为外键 64、唯一约束 47、普通索引 80、全文索引 9 份，类别可重叠，且存在其他后续阻塞。
已按建表依赖聚类补 TINYINT/SMALLINT 的四种有符号和无符号窄整数，取值范围、持久格式和客户端边界见 [ADR 0079](adr/0079-narrow-integer-types.md)；随后补 INT UNSIGNED、MEDIUMINT 和整数声明宽度及所测元数据，详见 [ADR 0080](adr/0080-integer-32-types.md)。旧二进制混合报告中 403 条建表失败直接报告 CHAR 未实现，涉及 154 份文件；现已补 [CHAR 列子集](adr/0081-char-columns.md)，不能把 154 份当成已修复文件。同一报告中 193 份文件的 618 条错误直接报告 DECIMAL 建表或加列未实现，现已补[精确 DECIMAL 列子集](adr/0082-decimal-columns.md)，这些文件仍可能被完整 DECIMAL 算术、日期、字符语义及约束阻断。函数、语法/表达式和连接/事务是不同根因簇；不能将缺表连锁错误当作独立修复收益。COUNT/MIN/MAX/SUM/AVG、GROUP BY/HAVING 均只有子集；完整聚合、类型/连接依赖、spill 与字段标签仍有缺口，见 [ADR 0078](adr/0078-bounded-grouped-aggregation.md)和 [ADR 0098](adr/0098-numeric-aggregates.md)。

**Confirmed：** 早期 72 领域回归选中 1009 个文件，汇总为 5544 success、24706 failed、
1179 ignored、64873 abnormal，649 个文件没有比较结果；这些数字来自旧二进制，不能当作当前覆盖率，
也不能把 abnormal 或无结果文件逐条算成 SQL 缺陷。`database/config_1.sql:2` 建账号之后即切换身份，
当时建账号失败；官方测试器 `ConnectionManager.getConnection` 在新连接失败后将 `isServerUp`
设为 false，后续连接直接返回空。因此这类后续结果首先标记为**连接/租户阻塞，原因待解除后复测**，
还需逐个区分其余 abnormal 原因，不能宣称上述全部数字都是账号导致。

**Confirmed：** 目前已支持有限的账号创建/删除、初始管理员登录及参数化账号创建，见 [ADR 0020](adr/0020-account-login-slice.md) 至 [ADR 0023](adr/0023-account-prepared-creation.md)。系统及非系统账号的有限普通用户、默认角色登录、建库授权/撤销、库表所有权和单个用户/角色删除见 [ADR 0025](adr/0025-default-role-login.md) 至 [ADR 0027](adr/0027-system-roles-lifecycle.md)。`public` 与直接角色成员、批量用户创建/删除见 [ADR 0029](adr/0029-public-and-role-membership.md) 和 [ADR 0030](adr/0030-batch-user-ddl.md)。租户初始管理员及普通用户的有限改密见 [ADR 0031](adr/0031-alter-user-password.md)；`role6` 改密后的连接阻塞解除，但两个原始改密文件仍失败，系统启动用户持久改密及相同 root 夹具下的连接阻塞修复见 [ADR 0038](adr/0038-system-bootstrap-credentials.md) 与[原始回归](mo-regression.md#系统启动用户改密阶段复测)；显式 public 登录和完整用户选项仍缺失。多个角色对多个用户的直接成员授撤子集见 [ADR 0032](adr/0032-batch-role-membership.md)；多级角色继承和部分权限传播见 [ADR 0033](adr/0033-role-inheritance.md)；普通用户有限主副角色切换见 [ADR 0034](adr/0034-set-role.md) 和 [ADR 0036](adr/0036-secondary-roles.md)；完整用户选项、管理员及事务角色切换、完整副角色和继承、完整对象权限、通用权限和连接关闭仍缺失；连接异常不逐项算独立 SQL 缺陷。
库级建表权限授撤、角色继承和删库清理有有限实现，见 [ADR 0035](adr/0035-database-create-table-grants.md)；表数据权限授撤和对象生命周期有有限实现，见 [ADR 0039](adr/0039-table-data-grants.md)；已支持权限的条件撤权见 [ADR 0040](adr/0040-revoke-if-exists.md)。其他通用权限及完整副角色仍为缺口。账号生命周期、授权、断连/撤销和持久性仍须贯穿真实连接交付，未支持的服务端操作要求明确拒绝，客户端自动回退仍需单独验证。

CREATE/DROP/ALTER USER 和 CREATE/DROP/ALTER ROLE 的账号级授权已有普通角色子集，并在实际操作的写事务内检查权限；角色修改目前只有改名，限制和格式见 [ADR 0041](adr/0041-account-management-grants.md)、[ADR 0046](adr/0046-alter-role.md)。库级 CREATE TABLE 和普通角色转授有有限实现，见 [ADR 0042](adr/0042-create-table-grant-option.md) 和 [ADR 0043](adr/0043-role-grant-option.md)；账号级 DROP DATABASE 与库级 DROP TABLE 的授撤和转授见 [ADR 0044](adr/0044-drop-privileges.md)。权限缓存开关和单表 SELECT 缓存见 [ADR 0045](adr/0045-privilege-cache.md)；`MANAGE GRANTS` 角色成员管理及其转授选项见 [ADR 0047](adr/0047-manage-grants.md)，账号、数据库和表级 `ALL` 的有限转授见 [ADR 0048](adr/0048-account-all.md)、[ADR 0049](adr/0049-database-all.md)、[ADR 0050](adr/0050-table-all.md)。单项表权限和视图 SELECT 已有有限转授选项，见 [ADR 0074](adr/0074-individual-table-grant-option.md)、[ADR 0075](adr/0075-view-select-grant-option.md)；其他权限及内置角色转授、完整 public 自定义授权和完整缓存仍为缺口。

2026-11-11 已补视图 DDL 权限、定义者/调用者视图及有限 SELECT/OWNERSHIP 授撤和转授，见 [ADR 0062](adr/0062-view-privileges.md)、[ADR 0064](adr/0064-definer-view-slice.md)、[ADR 0065](adr/0065-invoker-views.md) 和 [ADR 0076](adr/0076-view-ownership.md)；多表视图、完整权限、视图元数据与依赖重绑定仍缺失。密码强度、认证重试及租户级历史已有有限实现，见 [ADR 0066](adr/0066-password-validation.md)、[ADR 0067](adr/0067-login-retry.md)、[ADR 0069](adr/0069-password-history.md)；完整密码生命周期仍缺失。`mo_user`、`mo_role`、`mo_account`、`mo_database`、`mo_tables`、`mo_indexes` 只有真实状态的有限只读投影；数据库、表和索引已有持久数字 ID，`mo_columns` 仅提供 JOIN/statistics 所需 8 字段并支持三表 JOIN，有界 statistics 复用同一投影。索引 COMMENT 与 USING BTREE 已从同一 `Schema.indexes` 投影到目录和 SHOW，FULLTEXT、其他算法及完整索引选项仍缺失。隐藏行身份、`mo_role_privs`、完整系统表/列及完整 information_schema 仍未实现，旧物理 `mo_catalog` 未迁移或覆盖。会话角色的阶段结果与 `current_role()` 预处理回退差异见[当时回归](mo-regression.md#会话当前角色阶段复测)；全量证据以本页上方链接的独立运行口径为准。

## 领域与依赖

“前置”表示阻断其他领域的真实验证或替换；“可并行”表示可独立开发，不表示可跳过其自身的事务、
安全、恢复门禁。路径前缀 `R1`–`R8` 对应下方真实来源及取舍，均为候选或已有基础，
不是未经实验就决定引入的依赖。

| 能力 / 次序 | 对外影响与现状 | 代表性 MO 原始用例 | 阻塞与借鉴 |
|---|---|---|---|
| 租户、账号、登录 | 已支持账号创建/删除、初始管理员及系统与非系统账号普通用户默认角色登录子集；`ALTER ACCOUNT`、状态、主动断连和完整身份缺失，其他用户连接仍阻断后续用例 | `database/config_1.sql`、`system_variable/lower_case_table_names.sql`、`tenant/privilege/create_account_case_sensitive.sql`、`statement_query_type/prepare.sql` | **前置**：补齐账号生命周期、用户/角色和撤销语义；参考 R1/R2/R3，当前取舍见 ADR 0020/0021/0022/0025/0027。 |
| 用户、角色、权限 | 普通用户支持默认/public 角色登录、有限直接角色成员、建库授权、库级建表授权、表数据授权和所有权，批量用户创建/删除和角色 DDL 子集；完整用户选项、完整角色继承与切换、public 对象授权、其他通用权限、完整对象权限和管理语义缺失 | `tenant/privilege/role.test`、`tenant/privilege/owner.sql`、`tenant/privilege/alter_user_password.sql` | **前置**：按资源、会话与缓存统一验证授权，覆盖跨账号和撤销；R1/R2，有限实现取舍见 ADR 0025/0027/0028/0029/0030/0035/0039。 |
| 协议与客户端 | MySQL 握手、二进制预处理、结果元数据和初始化只有子集；SQL `PREPARE`/用户变量已有会话子集，完整语句、能力协商/TLS 未完成 | `prepare/prepare.test`、`prepare/prepare_transaction.sql`、`dml/show/show.test` | 登录与结果正确性是**前置**；其他客户端能力可并行。认证评估 R2；SQL 子集复用现有解析与参数绑定，取舍见 [ADR 0018](adr/0018-session-sql-prepare.md)。 |
| 类型、转换和 DDL | 字符/数值/时间/JSON/向量等只有部分类型，ALTER、默认值、排序规则等会影响建表和读取 | `dtype/char.test`、`dtype/decimal_256.test`、`ddl/alter_table_change_column.sql` | 类型和目录是查询/迁移**前置**，可分类型并行；R4 的列式类型可复用，但转换/错误须按 MO 验证。 |
| DML、约束、索引 | 基础行写入及有限二级索引的创建、删除存在，复合主键、外键、ALTER INDEX、多表 DML 等缺口影响数据完整性和执行 | `dml/insert/on_duplicate_key_edge.sql`、`dml/update/update_index.test`、`ddl/desc_table_with_foreign_key.sql` | 完整约束、索引事务和恢复是**前置**；有限索引的事务和恢复证据见 [ADR 0091](adr/0091-secondary-indexes.md)、[ADR 0093](adr/0093-create-index.md)、[ADR 0094](adr/0094-drop-index.md)，存储以 R5 为基础，不照搬 MO 物理格式。 |
| 事务与隔离 | 当前单写者及事务子集无法保证 MO 所有并发、savepoint、DDL 和隔离语义 | `optimistic/isolation_1.sql`、`optimistic/isolation_2.sql`、`prepare/prepare_transaction.sql` | **前置**：事务历史、错误原子性、冲突、崩溃恢复；R5 只提供存储事务，不替代 MO 语义验证。 |
| 跨库/跨授权租户统一事务 | 当前会话绑定不可变单租户，只有单写许可；没有共享一致快照并整体提交/回滚的统一事务 | 现有隔离、权限及跨租户负向用例，另需多库/多租户原子性和故障注入 | 后续增强：同一 MO 体系内统一快照和提交事实，跨租户显式授权，授权执行上下文与数据租户身份分离；多连接独立提交或补偿不算完成。单机稳定后专项实施，跨实例 Data Branch 不扩成跨独立实例分布式事务。 |
| IN、连接、聚合、子查询、窗口、优化 | 标量及行值 IN 列表有有限子集；独立单列和行值 IN/NOT IN 子查询已有有界 MARK 执行与复合键探测，相关外层引用支持按行 EXISTS、标量和 IN/NOT IN 子范围；通用 UNION、双重括号标量 IN、完整转换、多表与分析查询和计划选择仍缺失 | `operator/row_constructor.sql`、`optimizer/in_domain.test`、`join/join.sql`、`subquery/subquery-with-in.sql`、`window/window.sql`、`optimizer/joinorder.test` | 可与账号开发**并行**，正式组合查询依赖类型/快照/授权；IN 取舍见 [ADR 0024](adr/0024-in-list.md)，独立/相关子查询执行见 [ADR 0106](adr/0106-independent-predicate-subqueries.md)，连接/聚合仍须实验 R4 的 planner、内存和取消，避免重写成熟算子。 |
| 向量、ANN、全文融合 | 当前是部分 f32/f64 精确距离；FULLTEXT 已有 default/ngram、自然语言/布尔 MATCH、TF-IDF/BM25 与当前事务行集子集，无持久 posting、ANN 或完整融合检索 | `vector/vector_ivf.sql`、`vector/vector_index.sql`、`fulltext/fulltext.sql`、`fulltext/fulltext_bm25.sql` | [第 51 块官方回放](mo-regression.md#2026-11-16-fulltext-defaultngram-分词match-评分与事务行集)仅 index metadata 严格完整通过；JSON/gojieba、JOIN/派生/视图、关联、恢复和大表资源仍未验收。验证过滤召回、更新/删除/回滚和重建，不能只测搜索速度。 |
| JSON 与扩展函数 | JSON 类型/路径/函数、文本/时间及其他扩展函数缺失 | `dtype/json.test`、`function/func_json_length2.test`、`function/func_upper_lower.sql` | 可**并行**；R4/已有 Rust 库只处理通用部分，路径、类型、NULL 和错误须经原始结果验证。 |
| 导入、导出、备份恢复 | CSV/JSONL/Parquet 导入、快照和一致恢复缺失；不能安全搬运或恢复数据 | `load_data/load_data.sql`、`load_data/load_data_parquet.sql`、`snapshot/snapshot_restore_table_level.sql` | **替换前置**；R4 的格式 reader/writer、R8 的一致快照思路可评估，恢复须覆盖目录、索引、权限和版本。 |
| 迁移、校验与回退 | 现有 redb 和自增 sidecar 无 MO 数据迁移或新库写后回传；直接换镜像会丢失原有数据语义 | `load_data/load_data.sql`、`snapshot/snapshot_database_level.sql`；迁移/回退没有单个原始 case 可完全覆盖 | **替换前置**；原 case 验证相关能力，另在隔离数据上演练一致导出、schema/数据/索引/权限校验与写后回退；参考 R8，不假设 MO 支持 MySQL 专属锁语义。 |
| 同负载资源验收 | 只有组件/空服务测量，没有与 MO 同数据、功能和持久性下的 CPU/RSS、吞吐和尾延迟对比 | 使用已通过的上述原始 case 作为正确性门槛；无单一原始 case 能证明资源目标 | **替换前置**；测冷启动、空闲、读写/向量混合及恢复，固定版本、并发、预算和原始数据；不以关闭功能或降低召回换取资源数字。 |
| 快照/PITR、发布订阅、CDC、过程/UDF、集群 | 历史、共享、扩展及分布式能力尚未完整实现或验证；单机子集不代表全功能替代 | `snapshot/snapshot.sql`、`tenant/pub_sub.sql` | 与单机基础可**并行**设计；正式能力依赖事务、权限和恢复；单机不强制启动 MO 的 CN/TN/LogService 拓扑。 |
| 租户级、实例级及跨实例 Data Branch | 当前没有 Data Branch、snapshot 或 PITR 实现；redb COW 不是低成本整体分支，`mors.redb` 与 `sequences.redb` 尚未纳入共同分支点 | `git4data/branch/privilege/branch_privilege.sql`、固定 MO 的 snapshot/clone 层级及 branch protect snapshot 设计，另需整体闭包和恢复验收 | 单机稳定后的重点：统一时间点、源版本保留/GC、元数据/数据/序号/依赖闭包、凭据与外部任务安全、格式兼容、加密传输及恢复验证；源写隔离且源回收不损分支。逐表复制不冒充整体分支，合并另行验收，不对生产数据操作；当前只保留 ADR 0122 边界，不预选技术栈。 |

## 来源、复用与取舍

- **R1 MO：** [`pkg/frontend/authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 的 `GetTenantInfo`、`TenantInfo` 和权限检查，以及 [`pkg/frontend/session.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/session.go) 的身份绑定，是登录输入和权限行为的参考；不复制与原 CN/TN 耦合的前端、系统表和服务拓扑。
- **R2 MySQL 服务认证：** 上游 [go-mysql v1.16.0 `server/authentication_handler.go`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/authentication_handler.go) 的成功钩子已用于修复认证前切库，见 [ADR 0015](adr/0015-authenticated-initial-database.md)；其 `Conn.salt` 不公开、默认 `Credential` 只接受原始密码。现复用原服务端的受维护局部分支，支持摘要和随机挑战，取舍、实验及同步成本见 [ADR 0019](adr/0019-native-hash-protocol.md)；初始管理员目录接入见 [ADR 0020](adr/0020-account-login-slice.md)。候选 [Vitess v0.22.4 `go/mysql/auth_server.go`](https://github.com/vitessio/vitess/blob/v0.22.4/go/mysql/auth_server.go) 的静态摘要认证短响应会 panic、超长有效响应可被接受；[真实握手实验](../experiments/README.md#7-使用密码摘要进行-mysql-认证的最小实验)验证接口边界校验长度可避开此问题，直接更换网关仍须验证预处理、资源和生命周期。
- **R2 接口约束：** 上游 go-mysql 的[初始连接](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/conn.go)和[认证切换](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/resp.go)用 `math/rand` 的 [`RandomBuf`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/mysql/util.go) 生成挑战；当前局部分支已改为 `crypto/rand`，这不能单独证明认证安全。另外，[go-sql-driver/mysql v1.10.1](https://github.com/go-sql-driver/mysql/blob/v1.10.1/auth.go) 拒绝第二次认证插件切换；不能通过无条件再发一次切换包绕过私有 salt，当前路径已验证一次切换。
- **R3 租户键：** [CockroachDB `pkg/keys/sql.go`](https://github.com/cockroachdb/cockroach/blob/master/pkg/keys/sql.go) 的 SQL codec/租户前缀值得借鉴：身份必须进入所有对象访问的存储边界；具体是否使用键前缀、独立存储或其他方式须实验并覆盖已有格式升级。无需引入其分布式集群来支持本地模式。
- **R4 查询：** [Apache DataFusion `datafusion/core/src/physical_planner.rs`](https://github.com/apache/datafusion/blob/main/datafusion/core/src/physical_planner.rs) 与 [`physical-plan/src/windows/window_agg_exec.rs`](https://github.com/apache/datafusion/blob/main/datafusion/physical-plan/src/windows/window_agg_exec.rs) 提供成熟执行计划/窗口算子；优先评估嵌入而非重写。其默认 SQL 方言、资源、授权、事务和取消不自动等同 MO，必须先实验并补齐适配。
- **R5 存储：** [redb](https://github.com/cberner/redb) 是当前已接入的事务组件；[已有 COW/WAL 与进程强杀实验](../experiments/README.md#3-本地事务是否要先自研-wal)支持先复用，不证明完整故障模型、并发语义或在线备份。SQLite 是实验比较，不是拟将 Rust SQL 内核整体替换为 SQLite。
- **R6 向量：** [USearch `rust/lib.rs`](https://github.com/unum-cloud/usearch/blob/main/rust/lib.rs) 的过滤搜索已有[可运行实验](../experiments/README.md#4-向量索引标量过滤与事务可见性)；MO `pkg/vectorindex/hnsw/model.go` 亦使用 USearch。参考 [pgvector `src/ivfbuild.c`](https://github.com/pgvector/pgvector/blob/master/src/ivfbuild.c) 比较 IVF 构建与召回；已有实验不等于生产可见性、恢复或 IVF 已完成。
- **R7 全文：** [Tantivy `src/indexer/index_writer.rs`](https://github.com/quickwit-oss/tantivy/blob/main/src/indexer/index_writer.rs) 是可评估的索引组件，不假定其分词/评分、事务可见性及 MO 行为相同；须对照 MO 原始全文 case 及更新/恢复场景后选型。
- **R8 导出与备份：** [MyDumper 一致快照设计](https://github.com/mydumper/mydumper#how-does-consistent-snapshot-work) 展示并行导出需要共同一致点；不假设其 MySQL 锁协议可原样用于 MO 或本内核。实际工具选型还要验证许可证、类型、权限、错误和双向回退。

外部链接指向查询时的上游源码位置；正式引入依赖前应固定版本、记录许可证和本地实验结果。

## 2026-12-12 首表事务 DDL

Rust 会话在 write::execute 访问已存在目录前按 schema 拒绝 CREATE。VARCHAR、复合主键和普通索引共享此准入根因。修后仍沿既有 SQL/Rocks 写事务发布目录、索引项及行。重复键 SQLSTATE、缺表错误码、隔离变量显示和谓词 EXPLAIN 独立登记，不归到建表根因。新的首差先还原其表定义再归因。[八域盘点、原始双连接输出与缺测条件](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

第二个业务首差为第四张表 resource_tag 的普通复合唯一索引。在参考端与第一批候选分别执行原 DDL 和唯一索引、默认自增、无显式主键的独立形状，可定位到显式事务 CREATE 的同一 schema 准入。第二批复验覆盖语句失败后的剩余行和回滚。官方 pessimistic_transaction/create_table.sql:5 转为匹配，第 6 行 ALTER 私有表报 1235，落在列存生命周期操作的另一处分派边界。变量读取及四个无直接原例的函数已有独立差分。[入口和回放](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

真实 MOI 的第 83 项 workflow_agent_search_index 是默认全文索引在事务内建表的准入差异。第 138 项及第 152 项分别依赖 CHAR 复合键、同事务中新父表的外键绑定。它们可用 226 项原始定义独立重放。固定 MO 的正规配置初始化器已从空库完成，生成 226 表。乐观事务模式的连接间 DDL 并发及显式 DROP 的可见性均为独立 Gap。[逐表复验](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

第四批在 local-dev 完成正规初始化，现役服务启动时调用 existing-install → HandleCreateFrameworkDeps。在同版参考和第四候选的合成库中，该函数尝试添加的九个列已全部存在。固定 MO 的错误均为 1060/HY000，第四候选均为 1235/0A000。MOI 只在识别重复项后复核 information_schema。该差异与官方 ALTER 原件同属事务生命周期分派，真实增列、复合 ALTER 的原子性及回滚仍须单独验收。[固定 MO](../compatibility/results/2026-12-12-moi-bootstrap/ref-framework.tsv) · [第四候选](../compatibility/results/2026-12-12-moi-bootstrap/fourth-framework.tsv)

### MOI 租户与授权依赖

- 租户第 46 张表首次使用事务内联 ngram 索引，已归入私有新表的索引准入。第六候选可初始化 200 张租户表。多词排名、posting 物化、其他分词器和并发恢复另列。[固定 SQL 与业务读回](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)
- 产品权限探测独立于租户建表。固定 MO 可切换 moadmin，第六版角色入口对引导管理员返回 1235。后续需区分系统身份和普通已授权身份，验证授权、拒绝、角色切换及实际行列过滤。[两端对照](../compatibility/results/2026-12-12-moi-bootstrap/ref-iam.txt)
- 现役 profile 的已有 UC 测试账号已完成真实 OIDC 会话及工作区列表读回。隔离候选也已完成正规回调。新合成用户创建工作区后能够从列表读回同一 ID，获取工作区权限判定时返回 503。[认证预检](../compatibility/results/2026-12-12-moi-bootstrap/local-dev-uc-existing.log)

- 工作区权限查询的 503 归入身份与查询两域。产品从 CurrentPrincipalRoles 读取角色绑定和成员事实，再投影角色能力。该 HTTP 码对应多种原因，需用原 DAO、同角色正反例和 4.2.8 独立空库区分。工作流终态、知识库内容和重连后业务读回尚待验。[隔离产品入口](../compatibility/results/2026-12-12-moi-bootstrap/local-dev-sixth-workspace.log)
- 运维域记录一项进程强杀后的差异。4.2.8 对照完成 226 张系统表及 200 张租户表初始化，立即重启 MOI 时进程租约检查报失，候选同场景 HTTP 200。需核对新会话自身的租约时钟、注册时序和旧实例有效期，再判定符合的行为。[4.2.8](../compatibility/results/2026-12-12-moi-bootstrap/local-dev-428-tenant.log)

- 同样的空库及产品入口下，4.2.8 的角色判定返回 46 项，知识库元数据可创建读回，工作流可发布并请求执行。第六候选在这三个入口都出现 1235/0A000 的未实现表达式诊断。独立角色绑定探针七项双边一致。下一步沿实际失败的查询检查 SQL 绑定与求值。[业务对照和时间窗口](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

### 通用正则谓词与产品依赖

第六候选三个业务请求的角色读取经过同一条带正则条件的 JOIN。第七候选已支持固定 MO 的正向和否定谓词，接下来分别核实非法模式诊断、字段元数据和第七候选上的真实授权。租户删除被其他库事务阻塞另归并发准入。第六候选的 Linux 门禁还发现列存对象损坏检测在偏移 184 未报错，需要排查缓存识别同一对象版本的条件。[MOI 问题和依赖](../compatibility/results/2026-12-12-moi-bootstrap/moi-business-status.md) · [SQL 差分](../compatibility/results/2026-12-12-moi-bootstrap/seventh-regexp-delta.tsv)

### 按字符串主键定位写入

会话表更新已映射为表、索引、读写、事务域的通用访问路径。第九候选在列存单列 VARCHAR 主键和字符串等值常量条件下使用现有主键读。已核对剩余条件、并发可见、提交、回滚与重开。复合键、转换比较、其他列类型及大并发吞吐分别待验。[版本、样本及 SQL](../compatibility/results/2026-12-12-moi-bootstrap/point-dml-comparison.md)

第九候选在真实 MOI 上读回新工作区 46 项权限、创建及读取知识库元数据。语义模型创建和工作流发布仍独立开放。通用写入性能的下一处依赖是外键反向目录查找。同一张会话表只有一行时，将同库无外键表总数从 1 增至 226，UPDATE 中位数从 0.464 增至 10.802 ms。采样命中锁分类和写入阶段的 `foreign_keys::dependents`。修复应以事务内创建、回滚、并发父子写入、拒绝与级联为门禁。[目录实验](../compatibility/results/2026-12-12-moi-bootstrap/point-dml-comparison.md) · [业务差异](../compatibility/results/2026-12-12-moi-bootstrap/moi-business-status.md)

本批普通候选 92cdfd1c 在 local-dev 的新首差已定位到两个独立入口。语义模型创建在固定业务样本返回 500，同一请求期间出现 1449/HY000，先登记到身份授权与目录，需分辨建库与该身份的新连接。工作流发布等待 45 秒超时，先登记到事务并发与业务调用，需确定等待发生在何层。数据库恢复 SQL 连接后，产品的重新登录读回仍失败，归到重连和运维。三者与已通过的向量 DAO 分别复验。[同版业务请求](../compatibility/results/2026-12-12-moi-vector-transaction/paired-business.log)

下一轮的并发依赖可用两个互不引用的普通表复现。第一条连接保留事务，第二条插入独立审计表。固定 MO 的 24 组均可完成。向量修复候选中，任一侧为字符串主键时 18 组全超时；双整数时重复键更新也会阻塞。字符串主键的普通单表锁与需要跨表、跨索引维护的语句分开验收。同表互斥、约束、回滚和并发 DDL 都是收窄锁的必要条件。[原始组合](../compatibility/results/2026-12-12-moi-vector-transaction/separate-table-writes.tsv)

真实构件 d22e9198 的模型创建从缺成员 20101 推进到原生身份适配的 1105。已实现非系统租户初始管理员选择受限角色的适配，单列同角色重新选择、remap 会话变量、撤销后现有连接和重连。固定源码与现场 4.2.8 在撤销后已有会话能否继续读表上有实测差异。[业务与驱动对照](../compatibility/results/2026-12-12-moi-vector-transaction/paired-actor.log)
