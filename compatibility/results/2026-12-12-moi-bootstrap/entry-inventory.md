# 固定 MO 入口首查

固定 f964de9b。五个数字是历史 primary-conjunction 的原文件数，各组的分母仅为已分配的文件。逐文件结果和错误行号见 official-replay.tsv。

| 域 | 通过 | 失败 | 异常 | 未执行 | 上游忽略 | 固定源码入口及待查条件 |
|---|---:|---:|---:|---:|---:|---|
| 连接与会话 | 5 | 27 | 0 | 0 | 0 | frontend/mysql_cmd_executor.go 的 handleSetOption。需按握手标志、诊断包和取消清点命令。 |
| 身份、授权和系统目录 | 5 | 15 | 54 | 0 | 0 | frontend/authenticate.go 的 determinePrivilegeSetOfStatement。需按租户、角色和准备后撤权清点。 |
| 类型与表达式 | 112 | 205 | 0 | 1 | 1 | sql/plan/function 内建重载。JSON 提取字符集与 DECIMAL 尾零已有差异，其他重载、NULL 和溢出需逐项登记。 |
| 表、索引、读写、事务 | 8 | 85 | 89 | 49 | 6 | sql/plan/build_ddl.go:729,2363 → sql/compile/ddl.go:1198 → vm/engine/disttae/txn.go:2373。先比私有表与索引，再核序列、外键、索引后建、锁和恢复。 |
| 查询与优化 | 41 | 28 | 8 | 21 | 0 | sql/plan/flatten_subquery.go:74。ANY/SOME 的投影、空集和三值逻辑需按输入细分。 |
| 向量、全文与融合 | 9 | 20 | 0 | 0 | 0 | vectorindex、fulltext 的建索引与查询入口。待查算法、过滤、事务和重启。 |
| 外部数据、扩展与历史 | 10 | 95 | 77 | 0 | 0 | frontend/snapshot.go、pitr.go、data_branch.go。待核对象层级、保留期、失败恢复、外部服务。 |
| 管理、生态和集群 | 2 | 36 | 0 | 0 | 0 | sql/plan/function/ctl/cmd_mo_table_stats.go:38。待核配置生效点、旧主失效、扩缩容、工具和云端入口。 |

**公开入口的证据空白。** SQL 文件不能发送 COM_SET_OPTION 包或在提交边界强杀服务。前者有历史 C 客户端探针，后者要针对当前候选重开验证。function/udf.sql 没有可执行比较，其他 UDF 文件和注册入口的映射待核。完整 MOI 初始化缺固定 MO 同版业务对照。多节点故障和云管理契约尚未逐项清点。

上述文件尚未全部拆到独立断言。源码入口与原例尚未双向穷尽，当前没有全能力覆盖率的分母。

## 双端抽查

本轮固定 MO 服务摘要 a7db832a…，配套动态库与 12 月 10 日参考记录相同。改前普通构建 f7e783f5…，改后 Darwin/arm64 普通构建 1506563c…，基线 ac1085a7。MOI 源码基线 15c90801 的 dao/upgrade/registry.go:423 → components/upgrade/bootstrap.go:40 使用同一个 sql.Tx 执行系统表定义和初始数据。现场 4.2.8 与固定源码的对应关系仍为 Unverified。

下表为抽查条件和可直接比较的结果。DDL 使用 go-sql-driver/mysql v1.10.1 的两个固定物理连接，其余域用 mysql 文本协议。两端均请求 READ COMMITTED，MO 的显示值仍为 REPEATABLE-READ。域级证据见 [参考](ref-domain.log)、[改前](before-domain.log)、[改后](after-domain.log)。事务操作的完整 SQL、结果和诊断见[参考](ref.tsv)、[改前](before.tsv)、[改后](after.tsv)。

| 域与条件 | 固定 MO 观测 | 改前 → 改后 | 对应原例或缺证据 |
|---|---|---|---|
| 会话请求 RC 后读隔离变量 | REPEATABLE-READ | READ-COMMITTED → 同值，Gap | set/set_transaction.sql 及双连接探针；显示与实际隔离分开 |
| 系统管理员读取 current_role() | moadmin | 两版均匹配 | pkg/sql/plan/function/list_builtIn.go:11540；普通租户和切换角色待查 |
| JSON_EXTRACT 单键数字 | 2 | 两版值匹配 | function/func_json_extract.test；字段字符集的既有 Gap 单列 |
| 显式事务创建 VARCHAR 主键，或整数键加普通索引 | 两个形状都成功 | 两项分别由 1235 转成功 | 原始首表同时含两个条件；整数键无索引正例保持成功 |
| 事务内创建首表、插入、按二列等值查询 | e，SHOW INDEX 返回两个索引列及主键 | 1235 → 数据与三行目录匹配 | 解析、目录、索引与发布；pessimistic_transaction/create_table.sql:16 是相邻用例 |
| 第二连接查表、查目录，随后回滚 | 提交前目录无表，回滚后仍无表 | 准入修复后可见性匹配；缺表诊断 1064/HY000 对 1146/42S02 | 双连接探针；错误码 Gap |
| 提交后第二连接看目录、查行 | 表名可见且有一行 e | 改后匹配 | 当前数据目录仅含合成表 |
| 已提交表重复键，随后 SELECT | 1062/HY000，仍读到 e | 改后 1062/23000，仍读到 e | SQLSTATE 为独立 Gap |
| 已有原始 moi_version，事务重复 CREATE IF NOT EXISTS | 成功 | 1235 → 成功 | MOI dao/system/tables.go:943，复合主键与自动时间列原样 |
| ANY 右侧为空 / 仅含 NULL | 分别为 0 和 NULL | 两版分别匹配 | pkg/sql/plan/flatten_subquery.go:74，subquery/subquery-with-any.sql:21 主要测 WHERE；投影用探针 |
| 两个 vecf32(2) 的 L2 距离 | 5 | 两版匹配 | list_builtIn.go:5948，array/array.sql:51；近似索引另验 |
| 数据库快照后再插入，读快照行数 | 1 | 两版匹配 | pkg/frontend/snapshot.go:180，snapshot/snapshot.sql:2 为不同层级，需另测重开和授权 |
| 管理员按名 FLUSH 已提交首表 | 返回 Flush 和 OK | 旧版首表缺失，1146；改后成功 | pkg/sql/plan/function/ctl/cmd_flush.go:48，git4data/clone/clone_appendable_obj.sql:21；现场多节点仍未知 |

私有索引表写入后强杀 SQL 服务，重开检查未提交表缺失、此前成功提交的首表行及三行索引定义保留。[恢复结果](crash.log)。EXPLAIN 此复合谓词在候选返回 1235，查询结果与实际访问路径分开核对。所有抽查状态只适用于表中的具体输入。

## 从注册入口反查原件

[注册清单](source-entries.tsv)逐项列出固定源码函数标识注册表的 529 个函数、运算符或别名，以及 frontend 的 371 个变量注册项。函数注册、重载实现与 SQL 语法可达性是三个条件。表内对 1,009 份原件去除注释和引号内容，再检索独立标识符，记录命中文件数和第一个位置。90 个函数名和 291 个变量名没有直接词例，另有 18 个函数名和 10 个变量名不适用简单标识符匹配。别名、等价语法、动态 SQL 和非 SQL 客户端仍要另查，命中也需要核对断言。

四个有公开入口且没有直接官方 SQL 词例的实例已补客户端探针。合成 root 连接依次执行 SYSTEM_USER()、SESSION_USER()、FOUND_ROWS()、ICU_VERSION()，固定 MO 分别返回 root@localhost、root@localhost、0 和空字符串。改前候选四项均报 1235/0A000。身份切换、多次执行改变行数、版本和返回字段元数据仍缺证据。[固定 MO](ref-names.log) · [改前](before-names.log)

会话变量逐项用同一普通 MySQL 驱动分别执行 SELECT @@global.name 和 SELECT @@session.name。仅比较返回码、SQLSTATE、NULL 与字符串值是否相同。347 个变量产生 694 次双端比较，24 项未读取。改前有 624 项结果类别或诊断不同、22 项均可读但值不同、47 项值相同、1 项诊断相同。配置、端口和运行环境会影响值，读到相同值也不能证明 SET、生效点或权限相同。[改前结果](variables-before.tsv)

## 第一批官方证据

相同 tester 309a0ca6、UTC、REPEATABLE READ、6 秒套接字预算和严格元数据比较。7 份整文件逐项核对成功日志与失败行多重集，改前 f7e783f5 与首批 1506563c 无新增或丢失匹配。[逐文件差分](first-replay.tsv)

同一首批普通构建跑完 72 域调度，退出 1，204 份通过、548 份失败、228 份异常、22 份未执行、7 份上游忽略。实际比较 64,720 项，其中 46,609 项匹配。另有 1,166 项忽略、29,477 项异常；255 份原件没有有效比较。optimizer 超过 180 秒领域预算，缺汇总；上游 function/func_args_length.result 没有对应原件。[全套摘要](first-suite.json)

## 第二批普通唯一索引、自增和隐式行标识

首批 Linux/amd64 843a1daf…，local-dev 两次真实 MOI 退出 1，首差相同。第四张表 resource_tag 的唯一键由 workspace_id、type、name 组成。事务回滚后两个库的表数均为零，现场资源已回收。[业务输出](local-dev-first.log) · [固定 MO 原 DDL](ref-next.log) · [第一批原 DDL](first-next.log)

第二批构建输入 c196674088331b0937bb7c125455d9aa40b9ebae01cf36e685b03a09d4e936e9，Darwin/arm64 8619b372e3154773ecab3b1bf3ed52016c352fe230e7417150a537fa68501ceb，Linux/amd64 09f257a834a6317c4cc5cc453bc58e9d3352e351fbe5a19a6685958fdf781b67。前六张 MOI 表原定义同事务执行成功。分别执行复合唯一冲突、默认自增和无主键重复值，固定 MO 与第二候选均保留先前成功的行，回滚后无表，首次生成 id=1、无主键重复值计数=2。重复键 SQLSTATE 仍不同。[固定 MO](ref-keys.log) · [首批](first-keys.log) · [第二批](second-keys.log) · [原 DDL](second-next.log)

第二候选首表双连接、服务强杀重开与第一批相同。八域抽查和变量读取再次执行。变量比较与改前逐行相同。当前未覆盖原表并发建表同名、自增并发回收、复合唯一 NULL 的全部语义。[双连接](second.tsv) · [恢复](second-crash.log) · [域抽查](second-domain.log) · [无直接词例函数](second-names.log) · [变量读取](variables-second.tsv)

第二次真实业务复验，两个空库均通过 resource_tag；接下来在 workflow_agent_search_index 失败，退出 1，剩余 0 表，owner 已清场放锁。此表同时含 VECF64(1024)、复合 VARCHAR 主键、普通索引和默认 FULLTEXT。固定 MO 和第二候选都接受原定义自动提交；显式事务中只有第二候选返回 1235。固定 MO 中私有表 MATCH 单词 quartz 返回 a，更新第二行后返回 a、b，ROLLBACK 后目录无表。对应 MOI dao/system/tables.go:1579、固定 MO 的 fulltext/fulltext.sql 与候选 fulltext/postings.rs。按全文索引在新表上的事务语义另立任务。[业务复验](local-dev-second.log) · [固定 MO 原定义](ref-ft.log) · [第二候选原定义](second-ft.log) · [固定 MO 检索](ref-ft-dml.log)

第二批定向 Linux 测试 9/9，包括对复合唯一查找使用二级索引的计数断言。[测试输出](second-kernel.txt)。7 份官方文件中，pessimistic_transaction/create_table.sql:5 和 isolation_2.sql:81、82、86 转为匹配；prepare_transaction 的事务建表转为匹配，先前建表失败掩盖了显式事务 DROP 的既有 1235，第 76、146 行 SHOW TABLES 因而保留了该表。optimistic/isolation_2.sql 的成功日志丢失了 4 次匹配并增加 4 次匹配。85、262、263 行涉及第二连接等待同名 CREATE 或 DROP DATABASE，90、91 受前次 DROP 超时影响。新取的固定 MO 和候选普通服务对照中，整数主键及无主键两种情况下，第二连接的同名 CREATE 和 DROP DATABASE 都等待超过 1.5 秒，第一连接回滚后立即成功。保留官方 optimistic 原预期和 6 秒预算的差异，普通服务上的等价等待仅解释该配置的根因；独立乐观事务模式仍待核实。[原始文件及差异行](second-replay.tsv) · [参考并发](ref-writers.log) · [候选并发](second-writers.log)

随后在独立数据目录用同一固定 MO 二进制，把 CN 和 TN 的事务 mode 均设为 Optimistic 并重新运行两连接探针。四种组合在第一连接回滚前就已成功。默认 Pessimistic 的固定 MO 和候选均需第一连接释放；普通候选的隔离级别设置没有选择事务执行模式的入口。这解释了 optimistic 文件的新增超时并将其归入事务模式 Gap。官方预期保留。[独立乐观配置实测](ref-optimistic-writers.log)

第二候选的完整套件把每域预算提高到 480 秒。全部 72 域有汇总，原件 206 通过、567 失败、228 异常、1 未执行、7 上游忽略。47,200 / 65,635 项实际比较匹配，另有 1,179 忽略、29,488 异常；234 份原件没有有效比较。[全套摘要](second-suite.json)

从固定 MOI 的 system.Tables() 生成 226 项有序定义，在独立事务中逐表执行原 SQL 后回滚，每行保存名称、原 SQL 摘要和错误码。固定 MO 有 225 项成功；第 152 项的父表不在该独立事务内，返回 1146/HY000。第二候选有 223 项成功。第 83 项为内联全文索引，第 138 项 agent_resource_skill_files 的复合键含 CHAR(64)，第 152 项 system_default_ai_backend_endpoint 含外键。后两项先在固定 MO 和第二候选分别验证 CHAR 空格、大小写和父子表同事务约束，再按根因处理。此项探针独立于完整 fresh 流程，序号以运行期数组为准。[固定 MO 逐表结果](ref-shapes.tsv) · [第二候选逐表结果](second-shapes.tsv)

## 第三、四批及正规空库初始化

第三批 Linux 候选 `8d2101fd…` 的现役 MOI 两次越过第 83 张全文索引表，均在第 138 张表的 CHAR 复合主键上返回 1235，回滚后均为空库。[现场启动](local-dev-third.log) · [逐表形状](third-shapes.tsv)

第四批输入 `292399fe9c2067a1b7398ee4145e13661fc2b9df77cebbbf38f90d62970209eb`，Linux/amd64 `2b1ff07138483281e9c2126c7871a8e439a5fe0f62fae01b8b2cbe793fbd6493`，Darwin/arm64 `52cb60e3dd199be722f9bc74155f801deaf3c36b07e28a466e2f515074208a58`。独立事务逐表执行的 226 项中，双方各成功 225 项，第 152 项的父表未随该项创建，双方均报缺表。按 MOI 顺序运行正规初始化器，固定 MO 和候选均建成 226 张表、写入 290 行配置。对仍有未提交建表和插入的普通候选进程执行 SIGKILL 后，用原目录重新打开，未提交表不可见，已提交表的索引三行、首表数据及初始化数据均保留。Linux 的显式建表专项 11/11。[固定参考](fixed-mo-seed.txt) · [候选初始化](fourth-seed.txt) · [恢复](fourth-crash.log) · [专项](fourth-kernel.txt) · [逐表](fourth-shapes.tsv)

local-dev 持锁用正规初始化器、38 组合成配置和现役 MOI 在同一隔离库复验，初始化退出 0，226 表和 290 行配置可读。MOI 随后走 existing-install 检查，退出 1。固定产品 `components/upgrade/bootstrap.go:79` → `dao/upgrade/v1_0_0/upgrade.go:8402` 在事务中向已有列 workspaces.create_version 再执行 ADD COLUMN，按重复列错误号进入目录核对。相同初始化库和相同原 SQL 在固定 MO 得到 1060/HY000，在候选得到 1235/0A000，之后目录查询双方都返回 1。它属于已登记的显式事务 ALTER，需细分重复列诊断与真实结构变更。租户、工作区、工作流、知识库及重启后业务读回仍待验。[现场](local-dev-fourth.log) · [固定参考原句](ref-existing-ddl.log) · [候选原句](fourth-existing-ddl.log)

逐行为清单记录前置条件、固定源码、双侧实测、负责模块和待验条件。本轮已抽取的契约按域统计如下，统计不包含尚未拆解的公开入口。[逐项账本](behavior-ledger.tsv) · [公开名称及原件词例](source-entries.tsv) · [变量两个作用域的逐项比较](variables-fourth.tsv)

| 域 | Implemented | Gap | Unverified | 尚未清点或展开的条件 |
|---|---:|---:|---:|---|
| 连接与会话 | 0 | 1 | 1 | 协商能力组合、取消及断流 |
| 身份、授权和系统目录 | 1 | 0 | 1 | 租户继承、预处理后撤权 |
| 类型与表达式 | 1 | 5 | 0 | 各重载、隐式转换和协议字段 |
| 表、索引、读写、事务 | 14 | 5 | 0 | 生命周期 DDL、乐观并发、分区和跨节点提交 |
| 查询与优化 | 2 | 0 | 0 | 谓词关联、计划与内存上限 |
| 向量、全文与融合 | 2 | 0 | 0 | 多分词器、排名、过滤和恢复 |
| 外部数据、扩展与历史 | 1 | 0 | 1 | 对象存储断连、UDF 装载、恢复层级 |
| 管理、生态和集群 | 1 | 0 | 1 | 故障转移、扩缩容和运维工具 |

第四批严格回放 72 域都有汇总，1,009 份原件中 206 通过、567 失败、228 异常、1 未执行、7 上游忽略。实际比较 65,635 条，其中 47,196 条匹配。与第二批文件状态总数相同，逐域成功日志多重集仍有 16 次丢失、12 次新增；明细覆盖全部 72 域。全文用例的 30,001 行检索在 6 秒预算下波动，独立重新运行两个原文件时，第二候选 BM25 第 411 行超时、第四候选该行无错误块。其余新差异按原行保留。尚无全能力 Verified 分母，三项签收均未达标。[逐文件](fourth-files.tsv) · [汇总](fourth-suite.json) · [逐域差异](fourth-suite-delta.tsv) · [定向七份原件](fourth-replay.tsv) · [全文独立重放](fourth-fulltext-repeat.tsv)

第四批新增错误行的首差包括 `delete.test:186` 自表插入、`insert_ignore.sql:70` 的 INSERT SELECT、`clone_can_rollback.sql:9` 的 generate_series 插入和 `group.test:6` 的大输入写入，均达到原 6 秒预算。随后两条 INSERT IGNORE 查询的内容不同，group 的后续语句报缺表。语句级数据不足以确定是哪种负载引起超时；表和事务实现的兼容声明保留此限制。[完整行差异](fourth-suite-delta.tsv)

固定 MySQL 方言从 stmt 可沿文法达到 170 个语句规则，从规则首部抽取的 141 个不同两至三词终结符组合可用于查原件。嵌套产生式、单词规则、词例所在行的真实执行路径和语义仍需人工核对。[文法入口、路径和原件线索](grammar-entries.tsv) · [11 个客户端命令](wire-entries.tsv)

## 第五批 · 显式事务对已存在列的诊断

输入 `106a29f6db7de5eddda9316cb8903f4ef9ad1a2677946ccd6f6fa75a1c42e37c`，普通 Darwin/arm64 `b43d7b2266e20d5417bdf57e7ee3f7dd9233360f6324c0d327d9294dd9355ce8`，普通 Linux/amd64 `57d3b5b9e97915b0eb759e123a9a80a90a7c9d5d42d625dcd8ecbb563fe5923f`。九个均已存在的业务列按原 SQL 逐项走真实连接，固定 MO 和第五候选全部返回 1060/HY000，失败后事务内目录列与版本行仍可查。测试同时覆盖原有写入、整笔回滚、无 ALTER 权限及缺列仍拒绝。Linux 事务专项 12/12，七份定向官方原件的逐行结果与第四候选完全相同。第二连接、索引数据、强杀恢复和 226 表 290 行初始化均已在第五候选重跑。[九条原句的结果](fifth-framework.tsv) · [第五批行为及命令](fifth-behaviors.tsv) · [内核](fifth-kernel.txt) · [强杀](fifth-crash.log) · [双连接](fifth.tsv) · [定向原件](fifth-replay.tsv)

local-dev 的现役 MOI 已通过上述数据库核对，下一处退出来自应用组装时缺少 Sandbox Catalog URL。当前探针数据库专用，运行模式为 local。固定产品 `pkg/composition/application.go:625` 在创建 sandbox 子进程环境前要求 Catalog origin，`generate-native-config.py:433` 提供对应的正规配置字段。将此项登记为业务环境依赖。[现场输出](local-dev-fifth.log)

第五候选在 local-dev 已用固定产品的 38 组合成 seed 建出 226 张系统表、290 行配置。补齐 Catalog origin 并按发行布局挂载 session-tools 后，现役 MOI 首次就绪返回 200。数据库强杀、原目录重开且 MOI 重启后，健康、表数和配置数均已读回。现场 MOI 和 MO 的容器身份、启动时间与验收前一致。[现场回执](local-dev-fifth-ready.log)

固定官方第五轮为 205 份通过、568 份失败、228 份异常、1 份未执行、7 份上游忽略，实际匹配 47,146/65,624 条。与第四轮相比，成功日志多重集少 51 条、多 1 条。将涉及的 8 个原文件在两个冻结件上独立重放，5 份逐行一致，包括原先整文件退步的 `operator/in_range_operator.sql`，两版单跑均为 368/368。其余 3 份仍有成功记录变动，其中分区读取文件第 7 行百万行导入先达到原有 6 秒超时，后续查询缺表。独立重放保留不同首差，不能据此排除回归。[完整套件](fifth-suite.json) · [按域和原行](fifth-suite-delta.tsv) · [两版独立重放](fifth-isolated-replay.tsv)

## 第六批 · 租户事务建表的 ngram 全文索引

输入 `f06fc4d63e33336471a043d9f1dd00d100d7fd7daa8334cca44bb76af2d554b6`，普通 Darwin/arm64 `4a0c07e155507146be5804dcfdc3b49d74de21968f5e75b7295e5e52b5f654d7`。固定产品 AccountProvider 依次创建租户、取得连接、在租户事务内初始化。第五候选在第 46 个定义 catalog_file_content_index 的内联 WITH PARSER ngram 返回 1235。它与系统第 83 张默认全文表走同一目录准入，分词标记不同。第六版复用原生 ngram 检索，更新后读回、回滚和提交与固定 MO 同输入的 112 行记录一致。Linux 内核专项 13/13，Go race 五个有测试包及 vet 通过。第六版真实驱动读回 200 张租户表，独立重放的 200 个定义中 195 个成功，五个需要先建父表；孤立建表时两侧缺表 SQLSTATE 有差异。[同版 MO](ref-ngram.log) · [候选](sixth-ngram.log) · [Linux 专项](sixth-kernel.txt) · [租户调用](sixth-tenant.txt) · [租户逐表](sixth-tenant-shapes.tsv) · [系统事务恢复](sixth-crash.log)

固定 MO 在同一产品租户初始化入口未提供 protected_databases，固定 MO 的 SQL 契约与 local-dev 4.2.8 的业务适配应分别计数。产品行列权限探测在固定 MO 可用，第六候选返回 1235；系统管理员 SET ROLE、常规用户的授予/拒绝、行列约束和恢复还需分别验证。[固定租户入口](ref-tenant.txt) · [固定权限](ref-iam.txt) · [候选权限](sixth-iam.txt)

local-dev 身份预检已复用现有测试账号。启动 profile 的回环 UC 地址登录返回 200，但产品 /auth/me 返回 401。改用该 profile 登记的同源 Account 与产品入口后，标准 login_product_session 正常完成 PKCE 回调，/auth/me 和工作区列表均返回 200，列表含一个工作区。两个入口均由同一台 local-dev 的产品网关处理，现役读回独立于候选工作区、工作流和知识库验收。[回环入口](local-dev-uc-loopback.log) · [同源登录](local-dev-uc-existing.log)

Linux/amd64 普通构建 `21f32bc9133deacfa2d31b023ee392dc607ec77618f08ed7b04ad5e0515c1f3e` 在 local-dev 用现役 MOI、隔离空库、真实 seed 和发行工具启动。首次及杀库重开两次 HTTP 200，各读到 226 张系统表和 290 行配置。真实账户组件首次建成 200 张租户表，重开后通过租户身份再次读到 200 表。[现场](local-dev-sixth.log)

- **租户删除仍开放。** 原脚本只检查表数和初始化标志，放过了删除失败。补验要求删除成功并读回账号不存在。MOI 运行时达到辅助程序的 15 秒期限，读回账号仍在。只停止本单隔离 MOI 再删同规模租户，24 毫秒完成并确认账号不存在。本地普通候选杀库重开后的独立删除为 16 毫秒。[真实并行业务](local-dev-sixth-drop.log) · [停止隔离 MOI 的对照](local-dev-sixth-drop-control.log) · [本地重开](sixth-drop-reopen.log)
- **相邻事务的影响已实测。** 无关数据库显式事务只读时，两侧都允许删另一个测试租户。持有普通 UPDATE 未提交时，固定 MO 在事务结束前完成删除，候选等到回滚后才完成。`account_sql.rs` 调用 `accounts.rs::drop_account`，再到 `Engine::write_with_policy` 的排他写锁。这能复现无关事务影响准入；现场具体由哪条后台事务持锁尚未取证，缩小锁域之前须验证同租户读写、名称重用、取消、恢复及并发清理。[固定 MO](ref-drop-overlap.txt) · [候选](sixth-drop-overlap.txt)
- **公开检索契约。** 中英文 16 种输入分别在布尔和自然语言模式、相同事务内更新后比对命中的行 ID，32/32 一致，包含短于分词窗口的输入、连续和不连续中文、英文前缀、布尔包含与排除。未比较相关性分值或资源上限。[逐项结果](sixth-ngram-terms.tsv)
- **身份。** 现役只读的工作区角色接口确认有效角色并返回 46 项能力判定。本单在私有网络及独立 Keycloak 中启动真实 UC 时，普通服务角色尝试创建 UC 升级框架表，返回 20101/HY000。独立的真实 UC Store 初始化用同一角色授权流程，在固定 MO 与候选都得到同一拒绝、目录 0 表。这是隔离身份服务的初始化依赖。[现役登录](local-dev-uc-existing.log) · [隔离 UC](local-dev-sixth-uc.log) · [固定角色](ref-uc-role.txt) · [候选角色](sixth-uc-role.txt)

第六版固定 SQL 套件 72/72 域产生汇总，1,009 份原件中 206 通过、567 失败、228 异常、1 未执行、7 上游忽略。匹配 47,200/65,631 条实际比较，另 29,492 条异常、1,179 条忽略，234 份文件没有实际比较。与第五轮相比，原成功日志多重集有 4 条丢失、58 条新增。全文第 414 行等仍需单独归因。SQL 套件状态为失败。全能力分母仍待清点，业务全流程也未签收。[逐文件](sixth-files.tsv) · [全套汇总](sixth-suite.json) · [逐域与原行](sixth-suite-delta.tsv)

第五与第六候选独立双边重放全部新增或消失错误行关联的 10 份原件。8 份成功日志与错误行一致，`optimizer/explain_index.sql` 第六版多 7 条成功，`fulltext/fulltext.sql:414` 再次丢失一条成功。该原句作用于事务外建立的默认全文索引，比较 30,001 行时在原 JDBC 6 秒预算内未返回。测试覆盖的 ngram 私有新表语义、原文件的吞吐差异分别登记。按条件拆出的第六批行为、状态和下次验证入口见清单。[独立重放](sixth-isolated-replay.tsv) · [行为清单](sixth-behaviors.tsv)

## 第六候选八域实测范围

官方原件按计划第 3 节映射。文件数依次为通过、失败、异常、未执行、上游忽略。三个行为列各自列出该批账本的 Implemented / Gap / Unverified 行数，各批有重复条件。各域本次新增 Verified 均为 0，公开行为总数仍待逐项盘完。

| 能力域 | 第六版官方文件数 | 第四批行为 | 第五批行为 | 第六批行为 |
|---|---|---|---|---|
| 连接与会话 | 5 / 27 / 0 / 0 / 0 | 0 / 1 / 1 | 9 / 1 / 1 | 0 / 0 / 0 |
| 身份、授权和系统目录 | 5 / 15 / 54 / 0 / 0 | 1 / 0 / 1 | 0 / 0 / 0 | 3 / 2 / 1 |
| 类型与表达式 | 112 / 205 / 0 / 1 / 1 | 1 / 5 / 0 | 0 / 0 / 0 | 0 / 0 / 0 |
| 表、索引、读写、事务 | 21 / 121 / 89 / 0 / 6 | 14 / 5 / 0 | 9 / 0 / 0 | 1 / 0 / 0 |
| 查询与优化 | 42 / 48 / 8 / 0 / 0 | 2 / 0 / 0 | 0 / 0 / 0 | 0 / 0 / 0 |
| 向量、全文与融合 | 9 / 20 / 0 / 0 / 0 | 2 / 0 / 0 | 0 / 0 / 0 | 5 / 0 / 0 |
| 外部数据、扩展与历史 | 10 / 95 / 77 / 0 / 0 | 1 / 0 / 1 | 0 / 0 / 0 | 0 / 0 / 0 |
| 管理、生态和集群 | 2 / 36 / 0 / 0 / 0 | 1 / 0 / 1 | 0 / 0 / 0 | 1 / 0 / 0 |

各域的未清点条件见本文首表。身份域新增工作区角色投影，运维域新增强杀后的 Mowl 进程租约注册。独立 UC 使用标准初始数据库账号后，合成用户同源登录 200、回调 302，产品身份与初始空列表均返回 200。新建工作区后，相同账号可以列出刚返回的 ID，权限端点返回 503 / ErrCoreAuthorizeUnavailable。产品源码在 iam/management.go 读取角色绑定，在 workspacemember/current_principal.go 校验有效角色和成员事实后投影能力。[登录](local-dev-sixth-private-login.log) · [工作区](local-dev-sixth-workspace.log)

4.2.8 隔离对照完成系统种子、HTTP 就绪及租户 200 表。杀库后立即重启 MOI 时 register Mowl runtime instance 报 process lease lost。该诊断可由新进程自身 CheckSession 失败产生，需要同身份生命周期、实际数据库时钟和租约到期前后结果判定。[4.2.8 对照](local-dev-428-tenant.log)

### 正规工作区业务对照

两次 local-dev 均从专用空库开始，使用同一份 MOI 发布物、本次新建用户和正规登录。UC 使用 4.2.8 保存身份。下表比较 MOI 自身的数据库。每次结束都核对现场启动身份与健康状态并归还锁。[候选](local-dev-sixth-business.log) · [现场版 4.2.8 隔离对照](local-dev-428-business.log)

| 产品操作 | 4.2.8 | 第六候选 | 判定 |
|---|---|---|---|
| 登录并查看初始工作区列表 | 200，0 个 | 200，0 个 | 两边已实测 |
| 创建工作区并按返回 ID 列出 | 200，ID 匹配 | 200，ID 匹配 | 两边已实测 |
| 获取当前用户的角色列表 | 200，有有效角色 | 200，有有效角色 | 两边已实测 |
| 获取工作区权限判定 | 200，46 项 | 503，ErrCoreAuthorizeUnavailable | Gap |
| 创建知识库并按 ID 读回名称与描述 | 201、200，元数据匹配 | 创建返回 503，ErrServiceUnavailable | Gap；内容读写尚未验收 |
| 发布、读回工作流并请求执行 | 均返回 200 | 发布返回 503，ErrServiceUnavailable | Gap；原版在后续独立复验中到达 completed |
| 重启后用同一用户读回这些资源 | 未验 | 未验 | Unverified |

固定 MO 与候选上分别按角色 DAO 的参数表、空侧保留、默认角色连接、所有者角色、有效绑定和未绑定者七步执行准备语句，得到相同结果。当前用户的角色列表也在两端返回有效角色。现有证据不足以把 503 归到这些 JOIN；下一项为定位权限判定及资源写入的实际错误。[固定 MO](ref-owner-binding.txt) · [候选](sixth-owner-binding.txt)

权限判定、知识库创建与工作流发布三个独立请求各自出现 1235/0A000，诊断为 expression is not implemented。Rust 类型绑定和行表达式求值均可返回该错误，首次失败的 SQL 形状还需独立重放。工作区创建过程另有 subqueries are not implemented，产品仍成功返回并可读回。各窗口的后台错误单列。[按请求窗口取证](local-dev-sixth-business-diagnostics.log)

4.2.8 专用库中实际进程租约为 30 秒。恢复数据库时仍有 1 条有效租约，等待 23 秒后确认有效数为 0，再启动应用返回 200，读回 200 张租户表，运行中删除合成租户耗时 5,019 毫秒并确认账号不存在。候选运行中达到 15 秒上限仍未删除；其旧进程租约仍有效时的竞争及释放顺序需补证。[对照复验](local-dev-428-lease-expired.log)

4.2.8 复验使用实际返回的 workflow_run.execution_id 查询执行，按同一 ID 观察到 ready → completed。候选尚未越过发布入口。[执行终态](local-dev-428-workflow-terminal.log)

工作区与运维补验新增单独的[产品行为账本](business-behaviors.tsv)。身份域 3 项 Implemented、2 项 Gap，运维域 1 项 Implemented、2 项 Gap、3 项 Unverified。各域新增 Verified 仍为 0。旧租约失效后，两端都能重启并读回 200 张租户表；同条件运行中的删除仍是原版成功、候选超时。[4.2.8](local-dev-428-lease-expired.log) · [第六候选](local-dev-sixth-lease-expired.log)

按知识库产品矩阵 M8 的 business_rule 载荷，4.2.8 独立空库通过语义模型与条目创建（各 201），条目列表（200）返回原 ID、键及完整规则内容。同一轮发布的工作流到达 completed。文档上传、检索与引用另需对应服务及验收。[业务内容读回](local-dev-428-knowledge-entries.log)

## 第七批从通用正则运算符入口对齐

固定 MO 的 `REG_MATCH`、`NOT_REG_MATCH` 对应 SQL 运算符及别名。第六候选拒绝语法节点，第七候选在绑定和求值两处接入现有有界正则实现。普通 Darwin/arm64 构建 SHA-256 为 `c9b1925783080ecd60911e268d8e5e77fbe5418b7c00166b1a03eb15e0d1ba08`，冻结源码清单摘要为 `2931b921ffdb8e884f82c769d778ce513fd35e497d1d647f8914b6d72e894ec1`。10 条真实客户端 SQL 有 9 条输出逐字一致，剩余一条为非法模式诊断。Linux 正则专项 9/9。按成功 SQL 及出现次数逐条比较七份原件，原有 317 条通过全部保留，新增 130 条；另有 3 条字段差异。盘点新增类型与表达式 3 项 Implemented、2 项 Gap，查询与优化 1 项 Implemented，管理生态 1 项 Unverified。其余五域本批无新增契约。第六候选业务账本含身份授权 3 项 Implemented、2 项 Gap，管理生态 1 项 Implemented、3 项 Gap、4 项 Unverified。不同冻结版本的证据分开计算。[第七批行为](seventh-behaviors.tsv) · [原件逐行变化](seventh-regexp-delta.tsv) · [MOI 使用证据和性能](moi-business-status.md)

第六候选 Linux 全门禁内核单测 931 通过、1 失败、5 忽略。列存对象损坏检查在字节 184 接受了损坏对象，随后用同一测试程序逐次隔离重跑 20 次，14 次返回相同失败。该文件在本轮工作树中无修改。尚需区分文件系统时间戳分辨率、缓存有效性和实际读到的对象版本，保留正确性风险。[独立重验](object-corruption-repeats.log)

否定原件第 32 行另外对固定服务和第七候选执行原 SQL，同一真实客户端报告字段均为 Tweeet、TINY、长度 1、值 0。官方预期文件写的是 Tweet，保留套件原判。[固定服务](fixed-row32.log) · [第七候选](candidate-row32.log)

第七候选固定官方套件退出 1。72 个域均有报告，1,009 份原件中 207 通过、566 失败、228 异常、1 未执行、7 上游忽略。有效比较中 47,335/65,637 匹配，另有 29,486 条异常和 1,179 条忽略。对第六候选全套成功 SQL 的多重集比较，新增 137 条、少 2 条。定向七份原件保留全部旧通过；全套少的两条在 DELETE 与克隆回滚，分别列在域差分中。[第七套件](seventh-suite.json) · [逐文件与错误原行](seventh-files.tsv) · [完整差分](seventh-suite-delta.tsv)

| 域 | 文件通过 | 失败 | 异常 | 未执行 | 上游忽略 |
|---|---:|---:|---:|---:|---:|
| 连接与会话 | 5 | 27 | 0 | 0 | 0 |
| 身份、授权和系统目录 | 5 | 15 | 54 | 0 | 0 |
| 类型与表达式 | 113 | 204 | 0 | 1 | 1 |
| 表、索引、读写、事务 | 21 | 121 | 89 | 0 | 6 |
| 查询与优化 | 42 | 48 | 8 | 0 | 0 |
| 向量、全文与融合 | 9 | 20 | 0 | 0 | 0 |
| 外部数据、扩展与历史 | 10 | 95 | 77 | 0 | 0 |
| 管理、生态和集群 | 2 | 36 | 0 | 0 | 0 |

全能力覆盖仍未达标，公开入口未拆完，多节点、故障和外部服务契约仍缺同版实测。固定官方套件未通过。指定 MOI 替换尚未达标，第六候选实际失败入口和已测延迟在同一份业务记录中，第七候选的产品回归仍开放。

逐项回放第六到第七候选原先成功数或错误行发生变化的 11 个原文件。单文件、同一 6 秒客户端设置下，涉及 DELETE、克隆回滚等 9 个旁域文件两端成功 SQL 和错误行均一致；正向和否定正则两份原件分别多匹配 67、63 条。全套两条旧成功的波动保留原始记录。[隔离原件回放](seventh-isolated-replay.tsv)

## 第九候选的三项签收

固定 MO 全能力仍没有已验证的完整分母。第九批新增两项表与事务行为及一项列存损坏检测门禁，其他入口沿用逐域账本的开放范围。[逐行为归属](ninth-behaviors.tsv)

固定官方 72 域、1,009 份全部登记，206 通过、567 失败、228 异常、1 未执行、7 上游忽略。47,324/65,632 条有效比较匹配；另有 29,491 异常、1,179 忽略。第七至第九候选全套少 11 条旧成功、少一个整文件通过。将涉及的 5 个文件在两个冻结件上独立逐条重跑，两版成功 SQL、错误原行和异常计数均一致。百万行导入、范围删除及批量插入等仍有 6 秒超时。定向结果保留全量运行的波动，不关闭整套门禁。[全套统计](ninth-suite.json) · [全量原行差异](ninth-suite-delta.tsv) · [五份独立双版回放](ninth-isolated-replay.tsv)

| 域 | 文件通过 | 失败 | 异常 | 未执行 | 上游忽略 |
|---|---:|---:|---:|---:|---:|
| 连接与会话 | 5 | 27 | 0 | 0 | 0 |
| 身份、授权和系统目录 | 5 | 15 | 54 | 0 | 0 |
| 类型与表达式 | 112 | 205 | 0 | 1 | 1 |
| 表、索引、读写、事务 | 21 | 121 | 89 | 0 | 6 |
| 查询与优化 | 42 | 48 | 8 | 0 | 0 |
| 向量、全文与融合 | 9 | 20 | 0 | 0 | 0 |
| 外部数据、扩展与历史 | 10 | 95 | 77 | 0 | 0 |
| 管理、生态和集群 | 2 | 36 | 0 | 0 | 0 |

指定 MOI 替换的功能和性能结果独立保存在[产品对照](moi-business-status.md)。

第九候选在真实业务恢复新工作区 46 项权限和知识库基础记录读写。语义模型创建返回 500，工作流发布未达标。当前用户接口在两轮独立空库复测均出现约 6 秒的长尾，第六候选对应两轮均低于 60 ms。目录规模对 UPDATE 的影响另有固定 MO 和第九候选同驱动探针。[真实业务与计时](moi-business-status.md) · [目录规模对照](point-dml-comparison.md)

### 第九批逐行为状态及剩余范围

下表只数本批逐行为账本中新登记的观测条件。零表示本批没有给该域新增条目。历史条目和各域尚未拆分的行为仍保留在前文，全集分母开放。工作流与语义模型均在第二轮实际返回 500。[逐行为及复验入口](ninth-behaviors.tsv)

| 域 | Implemented | Gap | Unverified | Verified | 尚待覆盖 |
|---|---:|---:|---:|---:|---|
| 连接与会话 | 0 | 0 | 0 | 0 | 握手标志组合、取消和诊断包 |
| 身份、授权和系统目录 | 1 | 0 | 0 | 0 | 多角色切换、准备后撤权、已有租户 |
| 类型与表达式 | 0 | 0 | 0 | 0 | 各重载的隐式转换、返回字段、非法正则 |
| 表、索引、读写、事务 | 4 | 3 | 0 | 0 | 并发父子写、事务内级联建表、复合键、重启后业务读回 |
| 查询与优化 | 0 | 0 | 0 | 0 | 其他规模的计划、临时资源不足后的正确性 |
| 向量、全文与融合 | 0 | 0 | 0 | 0 | 大规模近似召回、并发索引维护 |
| 外部数据、扩展与历史 | 0 | 0 | 0 | 0 | 外部服务、跨版本快照与备份恢复 |
| 管理、生态和集群 | 1 | 1 | 0 | 0 | 多节点和真实故障切换、工作流发布与执行、活跃租户删除 |
