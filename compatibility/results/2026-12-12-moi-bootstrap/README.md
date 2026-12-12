# 2026-12-12 · MOI 启动失败与 MO 回归台账

## local-dev 首个业务阻塞

状态 **Confirmed**。Linux/amd64，mo-rust `ac1085a79d830926389f6fa41e6b7984c1f580df`，READ COMMITTED。复用现役 MOI 二进制（构建报告提交 `15c90801`，二进制 SHA-256 见日志），以合成身份连接单独创建的空系统库。原版对照使用现役同镜像 MatrixOne 4.2.8 的独立实例。两个数据库使用相同业务入口和表定义。现场临时容器已回收，验收锁已释放。

| 入口或最小条件 | mo-rust 观测 | MO 4.2.8 对照 | 接手时如何验证 |
|---|---|---|---|
| MOI 普通启动 → fresh bootstrap → 第一张表 `workflow_cron_admission` | 两个独立空库均退出 1，报 1235 / 0A000，退出后各 0 张表。上一候选 `0c817fe6` 也两次复现 | 创建 226 张表，随后因系统配置快照为空退出 1 | 用正常发布物跑真实空库启动，记录第一处错误、退出状态、表和索引；继续跑配置初始化与就绪检查 |
| 原始 DDL，显式事务 | 1235；同一 DDL 自动提交成功 | 两种方式都成功 | 原始 DDL 分别走提交、回滚；检查事务内外目录、索引、重开结果 |
| 显式事务，单列 VARCHAR(64) 主键，无二级索引 | 1235 | 成功 | 保留整数主键通过的对照，覆盖字符串键写入、重复键和回滚 |
| 显式事务，整数主键，另加普通二级索引 | 1235 | 成功 | 验证索引定义、读写和回滚；复验业务表的复合二级索引 |
| 已存在的 `moi_version`，在事务中重复执行 `CREATE TABLE IF NOT EXISTS` | 历史候选 `0c817fe6` 返回 1235；表已在事务外创建，含复合主键和自动时间列。当前候选待复验 | 本轮未测此项 | 单独覆盖对象已存在、对象不存在、事务后续语句与提交/回滚；先对照 MO |

根因线索在 Rust 会话执行路径。列存候选在显式事务里对建表 schema 做准入检查，要求单列整数主键、无二级索引；业务表同时触及两项限制。修复要覆盖目录、基表、索引与事务发布的一致性。[内核准入检查](../../../crates/kernel/src/engine.rs) · [原始业务 DDL](workflow_cron_admission.sql)

[当前候选启动及最小 SQL 日志](mo-rust-ac1085a7.txt) · [原版 MO 同入口及 SQL 对照](matrixone-4.2.8.txt) · [上一候选启动](previous-candidate.txt) · [历史已存在表探针](previous-existing-table.txt)

**业务验收尚缺的证据。** 原版 MO 的空配置失败属于本次对照环境的准备缺口。后续完整验收要用该版正规初始化材料。当前 mo-rust 的运行未到达配置加载、租户与工作区创建、关键工作流、知识库读写、重连及重启后业务读回。这些路径登记为待验。226 是这次对照的观测值，后续版本按其实际 schema 核对。

## 固定 MO 官方 SQL 回放

[逐文件与逐语句位置（TSV）](official-replay.tsv) 保存两次独立观测。按 `run` 筛选，以 `official_file` 定位固定 MO 的 `test/distributed/cases/` 下的原件。`report_label` 对应本机回放目录 `target/mo-regression/<label>/`。`error_block_source_lines` 按该文件在 `error.txt` 的出现顺序列出全部错误块的官方 SQL 行号，保留重复；每行可能对应比较差异或异常。状态及数量取自官方报告。无执行报告的计数字段留空。未改原始 SQL、期望或日志。

| run | 冻结范围 | 已登记结果 |
|---|---|---|
| `primary-conjunction` | 固定 MO `f964de9b`，tester `309a0ca6`，候选二进制 `aaf5dfa7…`，REPEATABLE READ，严格元数据比较；72 域、1,009 份原件 | 192 通过、511 失败、228 异常、71 未执行、7 上游忽略。42,917 匹配、17,240 差异、1,078 忽略、29,457 异常。304 份没有有效比较；`dml` 和 `optimizer` 达到 90 秒领域预算 |
| `json-role-after` | 已合入 `ac1085a7` 的 JSON/角色定向候选，二进制 `f7e783f5…`，8 份原件 | 6 份仍失败、2 份通过；236 匹配、136 差异、零忽略及异常。相对其同配置修前结果，65 处原失败转为匹配 |

首轮 46,697 个错误块、定向 136 个错误块均在 TSV 中有行号。两轮逐文件统计独立，旧套件记录须在当前代码上复现后才可归因为当前缺陷。历史原始子报告分别在本机 `test/mo-alignment-batch-1` 和 `fix/mo-compat-isolated` 工作树的 `target/mo-regression/` 中。缺本机产物时按固定输入和用例位置重放。[历史全套身份和异常分析](../2026-12-10-mo-alignment-first-batch-macos-arm64.md) · [定向修前修后与未关闭的协议差异](../2026-12-11-json-role-compat-macos-arm64.md)

优先调查已有报告中差异数最多的函数（3,893）、Git4Data（1,894）、类型（1,416）和 DDL（1,273），并独立恢复超时领域的有效比较。定向候选的 JSON_EXTRACT 字段字符集、DECIMAL 转 JSON 的尾零、角色语句内部和可执行注释、密码策略仍有差异。官方忽略和没有输入的条目保留覆盖缺口。其他历史候选及无官方 SQL 覆盖的协议、权限、恢复、集群能力继续沿用[全功能缺口账本](../../../docs/full-capability-gaps.md)与[对齐计划](../../../docs/plan/mo-capability-alignment.md)。

## 本次实施结果

固定 MOI 的正规初始化器与 38 组合成配置在固定 MO、第四候选及 local-dev 隔离候选都建成 226 表、写入 290 行配置。现役 MOI 的启动检查接着在事务内重复添加已有列，第四候选报 1235，进程退出。工作区、工作流、知识库和重启读回待验。[入口、行为与各批结果](entry-inventory.md) · [部署验证输出](local-dev-fourth.log) · [固定 MO 的九条重复列诊断](ref-framework.tsv) · [第四候选](fourth-framework.tsv)

固定 MO 的 11 个协议命令分派已与网关入口核对。MySQL C 客户端完成选库、PING、关闭多语句、分两次传送预处理参数、写入与读回。在同一客户端上，FIELD_LIST 返回错误，两端的诊断不同。QUIT 仅记录客户端关闭。SQL 文件无法直接发送这些命令。[入口与范围](wire-entries.tsv) · [固定 MO](ref-commands.tsv) · [第四候选](fourth-commands.tsv) · [C 客户端](client-commands.c)

## 第六候选的签收进度

固定 MO 全能力仍在清点。固定 SQL 套件有 206/1,009 份原件通过。业务在隔离空库完成 226 张系统表、290 行配置、200 张租户表、正规登录和工作区创建。新工作区的权限接口返回 503，后续业务读写仍待验。[各域状态与未测范围](entry-inventory.md) · [逐文件结果](sixth-files.tsv) · [真实工作区](local-dev-sixth-workspace.log)

[MOI 替换现状与性能对照](moi-business-status.md)汇总同版产品的空库、权限、工作流、知识库、租户删除及恢复结果。固定源码的正则谓词差分另见[第七批官方原例回放](seventh-regexp-delta.tsv)。

[第九候选 Rust 代码改动与三方性能对照](point-dml-comparison.md)记录相同 SQL、数据和事务边界下的固定 MO、改前候选与改后候选，另列真实驱动的正确性证据。[能力归属与剩余范围](ninth-behaviors.tsv)
