# ADR 0156：ALTER TABLE MODIFY COLUMN 的统一 Schema／行转换

- 日期：2026-11-20
- 状态：Confirmed（有界共同机制；集中验收见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与目标

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/build_alter_modify_column.go` 将 MODIFY 归为 COPY reshape，并以新列定义替换旧定义；主键、索引和约束在 `build_ddl.go` 及相关 ALTER owner 中重新校验。固定 MO 独立空实例确认了省略属性的重置、既有数据转换、失败回滚、自增高水位、向量精度和 IVFFLAT 维度规则。Matrixflow 的 `offset178...go`、`knowledge_embedding_update.go` 还要求先 DROP IVFFLAT 再修改向量列声明。

Rust 已有有序多操作 ALTER、最终 Schema 行键/索引/视图重塑和共享赋值转换。此前 MODIFY 没有分类及执行入口；单纯改写目录会遗留旧行值、索引编码和视图列形状。官方 MODIFY 文件同时包含真实外键依赖，若只接受 CREATE FOREIGN KEY 文本而不保护 DML/DDL，会把无效数据及无效依赖伪报为兼容。

## 决策

MODIFY 复用 CREATE 的列绑定，保留列名及原主键身份，支持显式 PRIMARY、列级索引、FIRST/AFTER、NULL、DEFAULT、COMMENT、AUTO_INCREMENT 和自动时间属性。省略的列属性按固定 MO 重置。操作继续按声明顺序应用到同一个最终 Schema；既有行在主键、索引和视图发布前完成转换，任一 NULL、宽度、数值、时间、JSON 或向量转换错误使整条 ALTER 回滚。

标量转换复用会话赋值边界及数值、布尔、DECIMAL、时间、JSON 和字符串 owner。固定 MO 的 cast matrix 允许 BLOB 等二进制来源转整数和浮点，因此 MODIFY 先经既有字符串边界取得文本，再进入数值转换；JSON 只接受文本、BLOB 和 JSON 来源，INT、VARBINARY 等来源以固定 MO 的 20105 拒绝。VECF32/VECF64 同维转换复用向量 coercion；保留 IVFFLAT 时由索引 reshape 拒绝维度变化，先 DROP IVFFLAT 后只改变列声明，既有向量值保持实际维度。保留 AUTO_INCREMENT 时延续 sequence slot 和高水位；首次添加时从现有最大正值加一创建独立序号状态，移除后停止自动生成。

`Schema.foreign_keys` 成为本块所需的受限外键事实源，保存本表列号、父表、父列名及 RESTRICT 动作。当前只接受同库、同类型本父列、父 primary/unique、非临时表的 CREATE FOREIGN KEY；CASCADE/SET NULL/SET DEFAULT、跨库、临时表和 constraint characteristics 明确拒绝。ADD/DROP FOREIGN KEY、完整动作和动态外键目录留到第 88 块。LIKE 不复制依赖，带外键 CLONE 明确拒绝。

DML 在实际行/索引写入前校验写后行集：child 缺父行返回 1452，parent 更新/删除导致失配返回 1451，自引用使用本语句写后行集。DROP 被引用父表返回 1217，删除父表被引用唯一索引及破坏依赖的 ALTER 同样失败。MODIFY 对双方相关列执行固定 MO 的 1832/1833 防护；同类型、同声明宽度、同 AUTO_INCREMENT 的属性/位置调整保持可用，本表外键列允许与父列同类型且不缩窄的扩宽。依赖校验采用有界扫描，不宣称完整外键或大表在线检查。

非空外键元数据要求存储格式 v70；旧 Schema 缺省为空并继续可读，带外键的 v69 降版或损坏元数据在打开时明确拒绝。无新增依赖、wire、ABI 或 spill，ABI 14、feature bits 31 不变。

## 验证要求

集中测试覆盖属性重置、既有值转换、多操作顺序和回滚、主键/普通及唯一索引/多层视图、AUTO_INCREMENT、自增重开、DECIMAL/BOOL/时间/JSON、VECF32/VECF64、DROP IVFFLAT 后 MODIFY、真实外键写入、双方相关列防护、自引用、多父表、LIKE/CLONE、DROP INDEX、重启及 v70 降版拒绝。既有 ALTER 故障矩阵覆盖可恢复错误和子进程强杀后的目录、行、索引、视图及序号原子恢复。

最终使用同一冻结 `bin/mors` 串行回放未修改的 `ddl/alter_table_modify_column.sql` 和 `ddl/alter_table.sql`，以第 86 块冻结程序的同输入基线逐语句比较成功和完整错误块。真实 MySQL 候选探针执行 Matrixflow 原形状，固定 MO 使用独立空数据目录和非 6001 端口核对参考语义。命令、退出状态、哈希和保留边界登记到 `CHANGELOG.md`、`docs/compatibility.md`、`docs/mo-regression.md` 与机器审计。

## 最终验证

最终冻结程序 SHA256 为 `4321f37c5aa1b0acf42f31339fe8d99d6c24b69a28a018246c63454f0590e95c`。两份官方文件分别为 **715/49/0/0** 和 **142/82/4/0**，相对第 86 块基线新增成功 **241、3**，丢失成功和无法配对的新增错误行均为 **0**；两份仍各有独立失败，不作整份通过声明。11 个 Rust 目标 **46/0**，另有 6 个条件忽略和 1 个显式排除的既有文本除法差异，ALTER 恢复测试 **1/1**。真实 MySQL 探针、make build、扩大全目标 Clippy、inventory、18 项脚本单测及格式/diff 检查通过。完整计数、16 个共同错误块变化、固定 MO 补充实测和 DESC ON UPDATE 保留差异见[机器审计](../../compatibility/results/2026-11-20-alter-modify-column-final-audit-macos-arm64.json)。
