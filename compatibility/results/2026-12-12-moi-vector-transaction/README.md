# MOI 工作流向量写入

独立建库和跨表写的首批内核回归已通过。[本批验收记录](lock-scope.md)

语义模型创建和独立发布工作流的跨连接等待均已复现。[产品调用链、锁持有方与固定 MO 对照](model-creation-lock.md)

## 本轮验收状态

MOI 的角色分派和整数主键锁读修正后，普通 amd64 构件 001d0831 在 local-dev 双端均完成 226 张表的初始化。Rust 通过登录、工作区、知识库基本读写与五项检索 DAO；创建语义模型超时，随后工作流连接失败。MO 4.2.8 通过模型、知识条目、工作流终态以及两次独立重启后的读回。该对照的 Rust 构件早于建库目录修复。[逐请求结果](paired-typed.log)

相同资源限制、相同四行检索数据，预热三次后串行测量二十次。MO 4.2.8 与该 Rust 构件的 P50 分别为：单次 L2 1.130 / 1.373 ms，词法匹配 1.821 / 1.632 ms，视觉余弦 1.339 / 2.211 ms，批量 L2 18.952 / 38.511 ms。测试只计成功响应。P95 和身份、工作区读数见[原始统计](paired-typed-latencies.tsv)。

普通 arm64 构件 5b2102a4 的 28 份定向原件共 2,848 条，其中 2,430 匹配、327 差异、79 忽略、12 异常。相对前一构件少两个匹配，分别是悲观事务 insert.test 第 208 行在六秒限时内未返回及第 209 行计数差异。另八份会话与 HNSW 原件共 927 条，两个构件逐条结果一致，483 匹配、281 差异、69 忽略、94 异常。[逐行变化](official-actor-deltas.tsv) · [会话与 HNSW](official-session-hnsw-files.tsv)

最新目录修复另用固定源码、同版 MOI 的数据库组件和双连接取证。[建库目录](database-create.md)

基线为 mo-rust `07d88825`。参考使用本机从仓库锁定的 MatrixOne `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 构建的普通服务，独立目录、合成库。业务代码取 Matrixflow `15c90801753a3e628ece9b2e8d02dc2ca180fe64`。

| 可独立判定的行为 | 固定 MO | mo-rust 改前 | 调用及复验证据 |
| --- | --- | --- | --- |
| 在一次租户事务中创建含普通、复合和全文索引的向量表，再创建余弦 IVFFLAT | 目录初查 0，建索引成功 | 表和初查成功，独立 CREATE INDEX 返回 1235/0A000 | workflow_index.go 的 RunTenant → knowledge_vector_index.go 的 EnsureWorkflowIndexTable；原始 DDL 另以 1024 维回放 |
| 对新索引按表、列和 INDEX_TYPE 查询 STATISTICS | 同名、同列、同序号三行，EXPRESSION 均 NULL | 投影只取 metadata 行，EXPRESSION 填入索引参数 | 固定源码 pkg/util/sysview/predefined.go 的 InformationSchemaStatisticsDDL 直接连接三个 mo_indexes 条目 |
| 已写 1 条非 NULL 向量，在同事务创建 LISTS=256 的索引 | 成功，目录三行 | 初始准入修正后返回 20101，聚类数大于样本数 | pkg/sql/compile/ddl_index_algo.go 的 handleIndexColCount、handleIvfIndexCentroidsTable；检查写入、回填及后续检索 |
| DAO 在同事务确认索引、写两条向量、再次确认；在另一连接观察回滚或提交，提交后检索 | 回滚前外部目录 0，回滚后 0；提交后目录 3，最近邻 near，得分 1 | 建索引失败，后续未执行 | 同版 KnowledgeRepository.WriteWorkflowIndexRows、Go MySQL 驱动和 GORM 驱动，复用业务事务协调器 |

[探针源码](workflow_probe.go.txt)需从所述 Matrixflow 提交按正常构建流程生成 workspace_assets.zip，并在 moi 模块内以 Go 源文件构建。参数为隔离实例回环端口和合成用户名，口令由 PROBE_PASSWORD 提供。每次使用新数据库，建向量表、建索引、写行和重复确认均调用原产品 DAO。向量维度使用 2，便于手工核对分数。三张用于位置解析的表只包含本调用需要的列。此探针不覆盖系统空库安装、HTTP 路由、UC 登录或已有数据迁移。

真实业务另见[最近一次 local-dev 同版对照](../2026-12-12-moi-bootstrap/moi-business-status.md)。普通发布候选的语义模型创建和工作流发布结果见下方同版现场对照。公开向量检索、全文、融合、恢复与性能的其他入口继续沿[能力清单](../../../docs/plan/mo-capability-alignment.md)验收。

## 完整固定 SQL 套件

普通 arm64 构件 5b2102a4 的整套回放已归档。每域使用独立空库，72 域均有记录，覆盖 1,009 份原件。118 份通过，414 份有普通差异，335 份异常，134 份未执行，7 份为上游忽略，1 份无语句。域汇总可比较的 82,350 条中，35,513 匹配、14,135 差异、599 忽略、32,103 异常。dml、optimistic、optimizer、pessimistic_transaction 四域未取得完整域汇总，其中两个触及 240 秒的域限时。477 份文件缺少完整可比较结果，不能用来推断功能通过率。该构件早于建库目录修复。[原始摘要](official-full-5b2102a4.json) · [逐域条件](official-full-5b2102a4-domains.tsv) · [逐文件状态及输入摘要](official-full-5b2102a4-files.tsv)

## 向量标量函数补查

从固定源码的 `list_builtIn.go` 3029–3071 行补查出两个先前漏列的公开函数 `vecf32_from_base64` 与 `vecf64_from_base64`。分类型字节序、维数、编码往返和 NULL 共八个真实 SQL 对照，固定 MO 均成功，普通候选 a4de82fd 全部返回 1235/0A000。两个函数有上游 Go 原始测试 `func_unary_test.go::TestVecFromBase64`，在 1,009 份官方 SQL/test 文件中未找到直接调用。已有 35 项清单须加上这两项，继续追查其他类型重载。

两种精度各用相同两维输入核对四则运算、左右标量乘、NULL、维数不符、比较、ABS 和范数。逐项对照见[向量算术与编解码](vector-arithmetic-codec.tsv)。公开聚合 `CLUSTER_CENTERS` 另测了三种输入条件；固定服务在该夹具中返回 20102/HY000，Rust 报 1235 或 1064，固定服务诊断为该函数尚未实现。另用两个不同的非 NULL 向量和显式 KMEANS 参数复核，结果一致。此处的差异是报错契约。

## 修后候选和恢复

在普通 Linux/arm64 候选、固定 MO 上分别运行相同产品 DAO。两端均能在事务内重复确认索引、写入两行并取得余弦最近邻 near，得分 1。观察连接在写事务提交前看见 0 个目录条目，回滚后仍为 0，提交后为 3。另以真实 MySQL 客户端在已提交数据上开启第二笔事务，新建向量表、先写 1 行再建 256 簇索引；收到事务内回读确认后向服务发送 SIGKILL。在同卷重启的候选上，未提交表消失，已提交索引仍有 3 条目录记录，两条向量排序为 near、far。[双端输出和强杀后断言](probes.log)

| 实测构件 | SHA-256 |
| --- | --- |
| 固定源码的本机 MO 服务 | b7b6590f46ad2a4038a178732bfa792e4709b03e9db8a4ed2eb67ef0416bad21 |
| Linux/arm64 mo-rust 基线，普通 debug | 72287070dd426db6e4ef8d9de8e354e27967723ebff753be752cdd35a89c9032 |
| Linux/arm64 mo-rust 候选，普通 debug | b89b6d621407ece98971001e80fa99312b749de2320ca9f18d6440dbe0cc2b69 |
| 本机产品 DAO 探针 | ac114a0844941e41cba82e05486608f1eeef5b5de57fbd8014e0b85c72032940 |
| 基于 07d88825 的五个 Rust 实现文件的 git diff --binary HEAD 摘要 | 76b5f482f74a7e5f054474be72e958e0c35c159901d1858718ccda83794d7020 |

对 VECF32 与 VECF64 各取 0、1、2、3 条非 NULL 向量，再各加 1 条 NULL，设 LISTS=2。在同一显式事务中建立 L2 索引、追加 1 行后提交。固定 MO 和修后候选的八组输出逐组一致，目录均为 3 行，最近邻主键相同。用例跨过“样本数等于簇数”的训练边界。[逐组对照](threshold.log)

## 固定官方回放

固定 tester 为 309a0ca650e0c55e90292767fd61e4976818d66d，比较元数据，UTC、REPEATABLE-READ，套接字超时 6 秒。改前和改后各用独立的合成库，重放 array、vector 全域以及统计目录、悲观事务建表和 DDL 原子性三个整文件，共 23 份、2,398 条。基线的建表文件第一次在服务就绪前启动，有效对照使用就绪检查后重跑的整文件。逐文件清单最后一列是对应回放范围的 SQL 和期望合并摘要。[逐文件实测](official-files.tsv) · [按原文件原行比较的变化](official-changes.tsv)

| 构件 | 匹配 | 差异 | 忽略 | 异常 |
| --- | ---: | ---: | ---: | ---: |
| 改前 | 2,098 | 296 | 2 | 2 |
| 改后 | 2,101 | 292 | 2 | 3 |

四条小样本建索引从差异转为匹配，覆盖 L2 与余弦两个度量。新增异常是 vector_ivfflat_inmem_search.sql 第 26 行，12,000 行事务的 COMMIT 在整域中超过 6 秒。相同两个二进制分别使用新库单跑整文件，均为 9/9；首次异常保留。调换先后顺序后，两端各重放完整 vector 域的 16 文件、974 条，均为 812 匹配、160 差异、2 忽略、0 异常。整域的另外两条异常均在 ddl_atomicity.sql，两端相同。向量域的 160 条普通差异仍在。23 份原件以外的 986 份尚无此候选的回放结论。

现有原件覆盖建索引、目录与检索的多个分支。本轮逐行比对中，产品的同事务懒建索引、重复确认、并行观察连接和强杀恢复组合使用原 DAO 和差分探针取证。仍需逐个映射 HNSW、向量维数与错误、检索开关、召回、FULLTEXT 和融合检索的公共入口及对应原件，以及并发写入和运维恢复保证。业务的端到端延迟需在同一发布物和资源配额下分别核对成功的响应与数据。

## local-dev 对照

在独立网络命名空间的空库启动现场 MO 4.2.8。现役 MOI 二进制为 00f6117414bd955c4fe885f68a6cb7fb5bbde6ae8fb8fdf7a21a022c08c02989。使用原产品初始化器、合成配置和同提交的发行样例，初始化后有 226 张表，真实 MOI 返回 HTTP 200。同版 Linux/amd64 DAO 回滚与提交均成功，清场后现场健康为 200。该轮覆盖空库启动和向量 DAO。语义模型、工作流 HTTP 及其耗时另行验收。[现场参考摘要](local-dev-reference.log)

双连接 Rust 专项通过。IVFFLAT 集成测试 16 项通过，两个读旧格式的反向检验需要历史二进制，本次未执行。[门禁输出](gates.log)

用独立的 UC、Keycloak 和合成管理员走产品登录与回调。4.2.8 上成功创建、列出工作区，读取有效角色，创建并读回知识库，创建语义模型、写入并按原 ID 和内容读回 business_rule。工作流的发布、读回、启动、按执行 ID 轮询到 completed 均通过。另在本地磁盘上的独立数据库重启后重新登录，复核工作区、知识库、条目和终态。随后再重启 MOI 并重复同一组断言，清场后现场健康为 200。[真实请求](reference-business.log) · [重连和重启读回](reference-reopen.log)

## 向量公开入口与原件查漏

从固定版本的 function_id.go 取 13 个向量标量函数，从 frontend/variables.go 取 22 个 IVF、HNSW、CAGRA、IVFPQ 相关配置。按名称扫描 1,009 份原始 SQL/test 文件，排除注释和字符串。逐项记录固定声明行号、直接引用的文件数和首例位置。此法不覆盖动态拼接、字符串内的预处理 SQL、别名、Go 单测和间接调用。源码覆盖面还需继续检查聚合、向量运算符、索引选项、驱动元数据和外部后端。[逐入口结果](vector-public-entries.tsv)

11 个标量函数在 VECF64(2) 的样本 [3,4] 上两端结果相同。两个 XC 重载未取得后端运行证据。22 个会话变量分别在新连接中读取默认值、执行 SET SESSION 为 1 并读回。固定 MO 与候选在 probe_limit 和 ivf_preload_entries 两项上输出一致，其余 20 项有差异。即使固定库能读取某个开关，开关对查询、训练、并发或 CPU/GPU 执行的实际作用仍须另验。固定 MO 的 ddl_index_algo.go 检查 HNSW 建索引开关，iscp_util.go 将 IVF 构建参数传给异步索引任务。只登记变量值无法签收这些行为。

未找到原件中直接引用的 18 个入口包括两项 XC 距离函数、IVF 构建与检索线程数、kmeans 两项训练设置、HNSW 的容量和两个线程数、CAGRA 的开关和四个参数、IVFPQ 的四个参数。公开聚合 cluster_centers、类型和算术重载、NULL/越界、索引选择、并发回填、删除和重训后的召回需要继续逐项登记。


### 同一发布物的两端业务复验

Linux/amd64 普通候选的 SHA-256 为 92cdfd1cc36863abffb560d78ee7d95d8e6c35e71614466a5b6b2fdca58024fb。同一台 local-dev 上先后使用 MO 4.2.8 和候选，分别从空业务库初始化 226 张表。数据库均限制 3 核、3 GiB，MOI 均限制 2 核、1 GiB。两端都用本地磁盘，MO 使用 Docker 卷，候选使用绑定目录。UC 在参考端使用独立库、在候选端使用独立的 MO 4.2.8 进程。两个业务数据库均通过同一产品 DAO 的向量回滚、提交和最近邻检验。

| 真实入口 | MO 4.2.8 | 候选 92cdfd1c |
| --- | --- | --- |
| 正规登录、创建及列出工作区、读取有效角色 | 通过 | 通过 |
| 创建知识库并按原 ID 读回描述 | 201、200，内容匹配 | 201、200，内容匹配 |
| 创建语义模型，新增条目并核对内容 | 201、201、200，内容匹配 | 首次请求 500，同期两次 1449/HY000 |
| 工作流发布、读回、执行并按 ID 读取终态 | 200，执行到 completed | 发布请求 45 秒超时 |
| 数据库重启、MOI 再次重启，每次重新登录读历史内容 | 两次均通过 | 数据库可重新建立 SQL 连接；两次业务读回分别遇到连接错误和超时 |

两侧都在专用实例清场后核验现场身份和健康 200。工作流等待期间的另一轮诊断使用独立构件，捕获 INSERT、SELECT FOR UPDATE 在超时后收到 1317/70100。后台任务也在同期执行，这不足以确定谁持有哪些锁。语义模型的 Catalog.CreateDatabase 使用独立的 RunTenantAsAutocommit，ActorSessionProvider 对缺成员登录的判断精确到 MySQL 错误码和正文。固定源码登录实测区分缺租户、用户与角色，各为 20101/HY000。候选对三种情况都返回 1449/HY000。[业务原始结果](paired-business.log) · [固定源码与候选的真实握手](handshake-before.log)

### 延迟与向量结果

在热连接上交替读取当前用户和列工作区，每项预热 3 次后测 20 次，每次核对用户或工作区身份。P50 分别为 MO 的 9.163、9.794 ms 和候选的 40.311、14.091 ms。P95 取 nearest rank。另在相同两种数据库的独立空库写入 512 条 VECF64(8)，设置 probe_limit=8，对分别沿第一、第二坐标轴的两条查询分别核对精确的前五个主键及顺序。无索引及建立 LISTS=8 的余弦索引后各测一轮。该样本的索引存在性由真实 DDL 保证，实际访问路径及大规模召回仍需 EXPLAIN 和专项验证。每次查询只用一个客户端。测试顺序固定，启动和一次建索引耗时没有重复采样。[分位数](latencies.tsv) · [向量原始样本](vector-perf.log) · [可复跑探针](vector_bench.go.txt)

### 发布超时的并发条件

在 READ COMMITTED 普通服务中，第一条连接对工作区或工作流表执行 SELECT FOR UPDATE、UPDATE、INSERT 或重复键 UPDATE，暂缓提交。第二条连接向另一张带普通索引的审计表插入一行。全部使用合成库，对两条连接实际访问的主键独立更换 BIGINT、VARCHAR。固定源码的 24 组全部能在第一笔事务结束前写入。候选 92cdfd1c 对应源码的 Linux/arm64 构件，在两边均为整数主键时 5 组通过、重复键 UPDATE 组超过 1.5 秒，其余 18 组均超时。生产请求和这个最小探针的表数、锁与事务调用顺序仍须逐项相互确认。工作流发布期间看到的多行审计 INSERT，与 audit_log.go 的 auditLogRecord 列序相同。需核对业务事务持有者和等待者，再确定可以安全缩小的锁范围。[全部组合](separate-table-writes.tsv) · [探针源码](separate_table_probe.go.txt)

缺成员登录修后，Linux/arm64 普通驱动候选 727fb9bb 的两组有效登录、五组缺失身份诊断与固定服务一致。错误口令拒绝的错误码与 SQLSTATE 相同，消息措辞仍有差异。两个 Go 网关专项通过，含初始库认证顺序和权限收回。[修后握手](handshake-after.log)

修后普通 Linux/arm64 构件 4a194a83 在同一双连接探针通过 20/24。两表主键的四种组合中，等值锁读、命中及未命中的带过滤锁读、更新和插入均允许另一连接写入审计表。四组重复键更新仍超过 1.5 秒；该命令在 row_lock_sql.rs 中保留独占锁路径。修前同条件为 5/24，固定 MO 为 24/24。[逐项耗时](separate-table-writes.tsv)

普通 Linux/amd64 构件 980d5d90 回放同一真实 MOI。语义模型仍返回 500，同期两个错误均已从 1449 变为 20101，工作流发布仍超时，重启读回未通过。固定服务和候选的隔离实例都已清场，现场健康 200。[修后业务记录](paired-auth.log)

进一步通过真实客户端创建新租户，将自定义角色 reader 同时授予初始管理员和普通成员。使用 MOI 同样的 %3A 用户名分隔符登录，固定 MO 的初始管理员可用 reader、public 和默认角色；候选 4a194a83 在两种显式角色下均报告用户不存在，普通成员 reader 及管理员默认角色均通过。[四组握手](explicit-admin-role.log)

### 跨表并发修复的交付构件

普通 Linux/amd64 构件 da956543b66b6ac48f584ebfbafdacf8a512261d335765332ed3f98b67d6f465 在隔离 local-dev 空库初始化、登录、工作区和知识库基础读写通过，真实语义模型创建仍返回 500，工作流发布超时。模型失败期间产品报告 initialize actor database role、connect tenant database 和 there is no user。数据库重启可重连，数据库及应用重启后仍未通过业务读回。对照 MO 4.2.8 两次均按 ID 和内容读回。队列已结束，现场健康为 200。[逐请求结果](paired-scope.log) · [同负载分位数](paired-scope-latencies.tsv)

固定 tester 用同一输入和元数据比较器回放对应 Linux/arm64 构件 4a194a83 的 28 份原件，2,848 条含 2,432 匹配、326 差异、79 忽略、11 异常。与向量修后、登录修前构件 b89b6d62 逐文件对照，此次新增 5 条匹配。insert.test 第 206–209 行从异常变为成功；vector_ivfflat_inmem_search.sql 第 26 行在历史上已有成功和超时两种结果。本次该行成功。按原文件、原 SQL 和出现次数比较，未发现先前成功项丢失。[原件清单](official-scope-files.tsv) · [逐条变动](official-scope-deltas.tsv)

固定源码上以 512 条 VECF64(8)、8 个簇和 probe_limit=8 查询第二坐标轴最近邻。相似度降序在建索引前后均显示基表扫描和排序；距离升序建索引后显示 ivf_search。两端、两种排序与有无索引的八组 Top-5 主键相同。候选对四个相应 EXPLAIN 请求均报 1235，尚缺候选物理计划的公开证据。此前相似度降序的耗时仅代表这种查询形态。[计划与结果](cosine-plans.log)

在固定 MO 上，用已授权的初始管理员显式角色建立长连接。表授权前读取被拒，GRANT SELECT 后读回 42。撤销该角色的成员资格后，已连接会话仍能读取同一行，新连接被拒。默认设置和关闭全局 privilege cache 的两轮结果相同。项目当前按语句校验撤销，此项单列差异。[固定端复验](fixed-role-revocation.log)

同一 Linux/amd64 构件 da956543 和现场 4.2.8 在各自独立空库、相同 CPU 和内存限制下分别跑两种余弦排序。有索引时，距离升序两个查询轴的 P50，MO 为 1.538、1.464 ms，候选为 0.754、0.803 ms；相似度降序对应 MO 为 0.379、0.452 ms，候选为 3.789、3.652 ms。每个查询轴独立预热 3 次、测 20 次，均按主键顺序核对前五。范围仅为 512 条、八维、单客户端、8 个探测簇；尚待扩大维度、数据量及并发。[全部分位数](cosine-metric-latencies.tsv) · [原始样本](cosine-metric-samples.log) · [探针](metric_bench.go.txt)

诊断构件在现场工作流发布期间记录到租户 roles 的按 ID 锁读等了 44.97 秒；同时另一个连接的事务已经对工作区和 workflow_app 加过锁。独立使用产品的四张原始表定义测试，持有工作区、工作流、租约的锁时，其他租户 roles 的锁读在两端十种组合均能完成。增加第三连接排队对工作区同一行做重复键更新后，固定 MO 仍允许租户角色锁读，候选超过 1.5 秒。将第三连接改为普通更新时双方均允许角色锁读。DDL 对照中，候选的 ALTER 在 250 ms 窗口内已返回，此组无法比较排队期间行为。现场后台还有其他事务；这组差分仍需与实际锁服务的持有者和排队者对应。[业务等待](workflow-lock-waits.log) · [原表锁读](dao-locking-reads.log) · [三连接差分](queue-probe.log)

普通构件 d22e9198 凭原租户目录识别初始管理员的受限角色。真实业务仍未通过。创建语义模型仍为 500，两次内部数据库错误变为 1105/HY000，工作流发布与重启读回仍超时或断连。Go 的原生身份适配曾将 user_id 为 0 的结果全部判为无效，而 Rust 的成员目录用 0 表示非系统租户的初始管理员。适配修订只在显式请求的用户和角色都与该非系统租户的内核响应相符时接受保留 ID，继续走受限角色会话。同期在现场 MO 4.2.8 的驱动试验中，撤销成员资格后的现有会话立即被拒；该项现场行为与固定源码构建的对照不同。[产品与驱动记录](paired-actor.log) · [相同发布物的两端耗时](paired-actor-latencies.tsv)

### MOI 受限角色、工作流锁等待和检索 DAO

普通 Linux/amd64 956f0bda617b46993b07a25afaf5cdd77d27524b3b11bcb1d3dce044338858b9 的原生身份适配可接受非系统租户初始管理员的显式角色。应用与现场 4.2.8 均从独立空库建成 226 张表。真实驱动核对授权前拒绝、授权后读取 42、收回后当前与新会话拒绝以及 public 角色限制。Rust 创建语义模型时的首次错误已变为带标记的 SQL 不受支持，HTTP 500。工作流仍等到 45 秒，数据库和 MOI 重启后的业务读回尚未通过。同机热读 20 次，当前用户 P50/P95 为 4.2.8 的 9.097/10.042 ms、候选的 51.689/80.373 ms，工作区列表分别为 10.172/11.578 ms 和 14.226/15.449 ms。[业务与授权](paired-adapter.log) · [分位数](paired-adapter-latencies.tsv)

MOI sqlsource 添加来源注释，iam/database_connection_role.go:170 组装角色、remap 和可选用户属性。固定源码接受已授权用户执行带注释的 SET ROLE 与 SET enable_remap_hint。旧候选能执行裸命令，在来源注释存在时报 1235。可选属性的反引号变量名在旧候选另报 1064。在固定原件中暂未查到直接使用这一变量名赋值形式的 SQL。[驱动差分](tagged-session-before.log)

运行相同发布流程时，诊断构件在 Rust 锁服务中记录 46 条等待事件、33 组不同的持有或排队关系。角色表按主键的锁读申请全局独占锁，等待已对工作区及工作流加范围锁的事务，随后多条无关语句排在角色查询之后。同一持有者曾申请两把范围锁，记录无法区分具体哪把。MOI lockIAMRoleWriteRecord 的 Go 参数是 string，roles.id 为 BIGINT。固定源码用四种有无标记和参数类型的组合都可立即锁读，旧候选仅整数绑定可完成。用工作区、工作流与租约表改变外层持锁，并分别开关 remap，固定源码对文本绑定通过 10/10，旧候选 0/10。重复键排队是另一个独立可复现的条件。[原生等待关系](workflow-lock-owners.log) · [四种参数](typed-lock-before.log) · [十组外层事务](text-key-before.log) · [驱动源码](typed_lock_probe.go.txt)

固定 MOI 源码 15c90801 的 KnowledgeRepository.ListRetrievalRows 使用 L2_distance 取文本向量候选，视觉向量使用 cosine_similarity，关键词使用 MATCH。相同的产品 DAO 在固定 MO 与普通 arm64 4a194a83 上对四行合成数据通过全部五项断言，覆盖单路 L2、词法、视觉余弦、两路 L2 和省略 embedding，也核对文件范围与禁用行。尚缺分值与类型的逐项对照、真实 embedding 生成、并发和规模化召回。[逐项结果](retrieval-dao.log) · [可复跑探针](retrieval_probe.go.txt)

追加读取完整内容、文件归属、chunk 层级及图像元数据，在每条路由预热三次后重复二十次。两端五种路由均通过。首次结果的 L2 距离为 0、视觉余弦相似度为 1、词法得分为 0.015609688。批量检索依分支检查成员集合，路由内部排序和跨分支排序应分别验收。[得分与断言](retrieval-scores.log) · [测量入口](retrieval_timing_probe.go.txt)

固定源码在独立会话上默认关闭 HNSW，关闭时建索引返回 20101/HY000。分别为 VECF32(3) 与 VECF64(3) 开启实验参数、对已有三行建立索引后，各有两条 HNSW 目录行，最近 ID 为 2，EXPLAIN 出现 hnsw_search，重建成功。普通 arm64 4a194a83 的变量读取报 1193，设置及建索引报 1235，目录为零，普通扫描的最近 ID 仍为 2。HNSW 的控制、目录、搜索计划、重建和异步维护均为独立条目。当前固定 MOI 检索表使用 IVFFLAT。[公开入口差分](hnsw-public.log)
