# MOI 建库后按创建标记认领数据库

固定 MO 为 f964de9bf3494da9afed7e001f0b44ba23b6f8eb。MOI 来自 Matrixflow 15c90801753a3e628ece9b2e8d02dc2ca180fe64。其 catalog 服务通过独立的 actor 连接创建库，由管理连接按库名与 `/*moi-create:…*/` 查询库 ID，注册事务再通过 `NativeDatabaseID(..., true)` 锁读并复核身份。数据库存在，但无法按标记认领，足以令这个产品调用失败。

| 可独立判断的行为 | 固定 MO | Rust 实施和已有验证 |
| --- | --- | --- |
| 普通建库 | 保留大小写、标识符引号、标记和内部空白；去掉语句外空白、结束分号和 MO 来源标记 | 来源字段随新库身份写入。改前普通构件对带标记库返回 NULL |
| SQL PREPARE 和驱动 Prepare | 两种协议读取的创建原文都是空串 | 执行入口区分预处理，内核测试覆盖 SQL PREPARE |
| 长文本与可执行注释 | 5,142 字节原文逐字相同；可执行注释保留外壳 | 记录原始提交文本，沿用 SQL 请求上限 |
| 私有目录和回滚 | 同事务能读，旁路连接看不见；回滚后消失 | 双会话内核回归通过 |
| 提交、IF NOT EXISTS、同名重建 | 提交后他人可读；幂等创建保留原文；同名重建分配新 ID，旧标记失效 | 同一回归覆盖私有重建、回滚及重开；数据库级快照还原保留原文 |
| 按本次标记认领 | 产品组件在固定服务上得到非零 ID，与加锁读回相同；错误标记和被替换的旧标记均查不到 | 改前建库和查询的 SQL 均成功，但产品得到零 ID，与加锁读回不符 |

固定版本的调用链为 frontend 的 mysql_cmd_executor → parsers.HandleSqlForRecord → plan 的建库节点 → compile 的建库逻辑。产品入口为 `moi/pkg/service/catalog/database.go` 与 `moi/pkg/components/database/transaction_engine.go`。Rust 对应 `Session::execute_statement`、`object_ids::record_database_sql` 和关系目录的 `database_rows`。[格式、事务和回退契约](../../../docs/adr/0071-relation-catalog.md)

原件 inner_object.sql 第 24 行读取 dat_createsql，clone.sql 第 93 行起查询复制后的目录。原件缺少产品标记、错误标记、双连接重建以及强杀组合的直接断言，另用固定服务和产品组件取证。存量库不回填，升级前副本用来验证回退。[固定 MO 及修前输出](database-create-reference.log)

代码基线为 07d88825。远端 main 于本轮验收中更新到 40c69e21，两条新增提交仅涉及两份内核测试和 CHANGELOG，产品实现相同。下列构件均按实际摘要辨识。

普通 Linux/arm64 候选 a4de82fd 与修前 5b2102a4 分别取自同一工作树的两个冻结构件。固定 MO 的五种来源输入和七组双连接目录观察逐行与新候选相同。相同产品组件的十二行输出全部匹配，包括认领和加锁读回。二进制 Prepare 经 Go 网关和 Linux 内核测试通过。

带未提交新库强杀后重启，已提交库的第二代标记仍可读，未提交库不存在。旧格式库由新程序打开返回 NULL；首次提交新来源后，原程序在监听前拒绝打开；原程序可打开升级前的独立副本。这三项均使用相同的实际二进制和隔离数据卷。[候选摘要和恢复断言](database-create-recovery.log)

同源固定原件在改前 5b2102a4 和改后 a4de82fd 上分别回放 45 份、4,713 条。前者为 3,553 匹配、888 差异、166 忽略、106 异常，后者为 3,543 匹配、890 差异、166 忽略、114 异常。数据库目录等 44 份原件的成功与失败记录完全相同。变化集中在悲观事务 insert.test，先前的第 208、209 行重新匹配，第 232–254 行区段出现新失败或超时。该次回放有其他构建并行，保留现场结果并按整文件换序复测。[逐文件清单](official-catalog-files.tsv) · [逐 SQL 变化](official-catalog-deltas.tsv)

首个 local-dev amd64 构件 0028afae 的 Go 入口要求 ABI 15.3，嵌入的 Rust 内核仍返回 15.2。该构件在空库 SQL 就绪检查之前失败，不能用于判断建库认领、业务结果或延迟。对照端完成全部业务和重开。[首次构件记录](paired-catalog-final.log)

重新链接的普通 amd64 构件 3d10c176 已在 local-dev 启动。真实 MOI 登录成功，创建和列出工作区、创建和读取知识库均成功。产品按创建标记读回的库 ID 与加锁读回相同。创建语义模型的 45 秒请求超时，接着工作流发布遇到连接错误；业务替换仍未通过。[现场业务阶段](catalog-release-business-checkpoint.log)
