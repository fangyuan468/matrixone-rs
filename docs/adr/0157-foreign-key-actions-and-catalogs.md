# ADR 0157：外键动作、统一写入计划与动态目录

- 日期：2026-11-20
- 状态：Confirmed（有界共同机制；最终验证范围见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与目标

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 在 `pkg/sql/plan/build_ddl.go` 绑定外键及 referenced key，在 `pkg/sql/plan/build_dml_util.go:614-779` 将父表动作递归展开为子表写入。`getSqlForAddFk` 将每个 child/parent 列对写入 `mo_foreign_keys`，RESTRICT、NO ACTION 和 SET DEFAULT 在父行失去匹配时走同一拒绝分支。Matrixflow canonical `volume`、`volume_files`、`file` DDL 使用同库自引用和多父表引用；其升级代码先查询 `information_schema.referential_constraints`，再执行 `ALTER TABLE ... DROP FOREIGN KEY`。

第 87 块已在存储格式 v70 持久化受限外键，但父表 DML 只校验拒绝，尚无级联最终行集、ALTER ADD/DROP 或动态目录。只接受约束文本会让无效行、部分级联或陈旧目录被误报为兼容。

## 决策

CREATE 和 ALTER ADD 共用 `foreign_keys::bind_constraint`。外键限同库持久表，拒绝跨库、临时表和 constraint characteristics；child 与 parent 对应列使用相同 `Kind` 类型族，CHAR/VARCHAR 等声明宽度可以不同。referenced 列可引用同一 primary/unique key 的非空子集，顺序以 REFERENCES 为准。缺省动作和显式 RESTRICT 保存为 RESTRICT；NO ACTION、CASCADE、SET NULL、SET DEFAULT 持久化到现有 v70 `Schema.foreign_keys`，不新增格式、ABI、wire 或依赖。

单表 INSERT/UPDATE/DELETE 与多表 UPDATE 统一进入 `write::apply_referential_writes`。写计划先载入同一授权事务快照中的相关表，应用所有用户 root changes，再沿依赖边计算 CASCADE 和 SET NULL 的最终行集。每行 lineage 跟踪主键重写，使连续级联引用更新后的父值；范围 DELETE 只处理实际删除的父行。RESTRICT、NO ACTION 和 SET DEFAULT 在引用失去父行时返回 1451，child 最终行缺父返回 1452，SET NULL 继续执行目标列的 NOT NULL 校验。所有 root 与级联校验通过后，才生成物理 diff 并统一维护行、主键和普通/UNIQUE/IVFFLAT 索引。affected rows 只统计用户 root，不计级联写入。

写计划是有界实现：最多处理 64 个级联事件，沿用扫描、取消和 16 MiB 写集预算。目录、行和索引在同一 redb 事务提交；故障注入仍位于索引 entries/ROWS 检查点，覆盖自动与显式事务中的可恢复错误和子进程强杀。

`mo_catalog.mo_foreign_keys`、`information_schema.key_column_usage` 与 `information_schema.referential_constraints` 从当前事务快照的 Schema 动态投影，不再使用静态 EMPTY。`mo_foreign_keys` 的数值 ID 按固定 MO 的 `getSqlForAddFk` 投影为 0，动作使用 `SET_NULL` 等目录形式。KEY_COLUMN_USAGE 同时列出 PRIMARY、UNIQUE 和外键列；非外键行的 referenced 字段为 NULL。SHOW CREATE 继续使用同一份 Schema 外键事实。

ALTER ADD 在发布 Schema 前校验已有行；DROP FOREIGN KEY 通过现有 MO ALTER 预解析边界识别并移除命名约束，目录随事务提交或回滚。LIKE/CLONE/MODIFY、DROP TABLE/TRUNCATE 和 referenced key 防护继续沿用第 87 块 owner。

## 保留边界

跨库或临时表外键、constraint characteristics 和完整 MO 外键语法未接受。SET DEFAULT 不计算默认值，按固定 MO 当前 DML 分支与 RESTRICT 一样拒绝失去父行的操作。级联采用有界全行集计算，不宣称大表在线外键、无限递归或分布式执行。目录只覆盖当前租户快照可见的持久表。

## 验证要求

集中测试覆盖 CREATE/ALTER/DROP、类型族、key 子集、VARCHAR 宽度、五种动作、1451/1452、语句及事务原子性、多层与自引用 CASCADE/SET NULL、多表 UPDATE、动态三目录、SHOW CREATE、Matrixflow 查名到 DROP 流程和 canonical volume/file 重启。恢复矩阵覆盖 UPDATE/DELETE × 自动/显式事务 × 两个索引/行检查点 × 可恢复错误/强杀，恢复后检查所有行、唯一索引项及无注入重放。

最终还需复测 primary-key UPDATE、多表 UPDATE 和二级索引，运行扩大 Clippy、构建、inventory 和静态检查。使用同一冻结 `bin/mors` 串行回放未修改的 `foreign_key/fk_base.sql`、`foreign_key/foreign_key.sql` 和 `foreign_key/foreign_key_multilayer.sql`，以第 87 块冻结程序的同输入基线逐语句比较成功和完整错误块；命令、退出状态、哈希及保留失败登记到交付文档和机器审计。

## 最终验证记录

冻结程序 SHA256 为 `850b31e7bb1fdec4b58ab117bafaf8b2b4f1a226468615f892680e0283fb9f9f`。17 个 Rust 目标共 70 通过、0 失败、5 忽略，另有一个既有文本除法差异显式排除；外键行为 6/6，恢复矩阵 16/16。全目标 Clippy、release build、18 项脚本单测、fmt/gofmt、inventory 和 diff check 均通过。三份官方文件分别从 126、149、74 条成功提升到 162、261、122 条成功，丢失成功、原始新增错误行和无法配对新增错误行均为 0；53 处共同错误块变化及全部保留失败已留档，三份均未严格完整通过。完整命令、状态和限制见 `docs/mo-regression.md` 与 `compatibility/results/2026-11-20-foreign-key-actions-final-audit-macos-arm64.json`。
