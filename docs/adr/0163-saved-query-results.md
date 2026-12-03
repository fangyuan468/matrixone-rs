# ADR 0163：独立 sidecar 的保存查询结果

- 日期：2026-11-20
- 状态：Confirmed（设计固定；最终实现与验证范围见 `docs/mo-regression.md` 和机器审计）

## 参考语义与目标

固定 MO revision `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `save_query_result`、`query_result_maxsize` 和 `query_result_timeout` 是动态 GLOBAL/SESSION 变量，默认分别为 OFF、100 MiB 和 24 小时。`save_result` 与 `cloud_user` 首个块注释允许 SELECT 保存，该注释可位于 WITH 子句与主体 SELECT 之间；其他可返回结果的语句不因缺少 SELECT marker 而被同一条件排除。MO 的 `genSqlSourceType` 使用整个输入中的第一个块注释，标签区分大小写；本实现保留此前不区分大小写的标签行为。

每条客户端语句使用新的 UUID。执行中的 `last_query_id()` 读取执行前历史，默认返回上一语句 ID；语句结束后 ID 进入最多 11 项的连接历史。无历史返回 NULL，负偏移从末尾倒数，非负偏移从零开始，越界报错。结果使用当前语句 UUID 保存，事务 ROLLBACK 后仍可读取。

`result_scan` 返回原始 Cell 类型和小写列名，重复列名按 MO 规则增加序号；`meta_scan` 投影 `query_id, statement, account_id, role_id, result_path, create_time, result_size, tables, user_id, expired_time, ColumnMap, savedRowCount, queryRowCount` 13 列。大小限制为 0 时仍保存元数据，但结果路径为空且 result_size 为 0。关闭变量、未知或过期 UUID、空结果路径均显式报错。result_scan 的 prepared 参数拒绝，meta_scan 的 prepared 参数在执行时求值。

MO 的引擎输出算子过滤空 batch，保存元数据时没有结果文件路径，`buildResultScan` 因空路径拒绝；成功的零行 SELECT 因此保存空路径及零行元数据，失败语句则不保存记录。手工生成的 SHOW 等结果沿原处理方式。sidecar 不改格式，也不改写旧记录中已有的路径。

## 决策

### Slice 2B 计划：历史查询的来源凭据

对成功物化的 V2 历史 SELECT，sidecar 在同一原子记录中保存执行期绑定的来源：历史关系包含原租户、规范原库表名、库 ID、表 ID 与快照 ID；普通关系保留实际编译来源，继续由现有普通授权路径复核。去重必须包含快照身份，不能将同名历史版本与实时表合并。来源不完整时拒绝保存；V1 历史绑定没有可靠的原对象身份，继续拒绝保存。读取时对历史来源使用角色 owner 的冻结对象身份检查，不读取快照目录或物理根；对普通来源及结果依赖沿用现有授权。删除快照不改变已保存行的授权，同名替代表的表级授权不能代替旧表授权。

新增来源字段须区分旧记录中字段缺失与字段存在但损坏；只有缺失使用旧记录路径，null、未知变体、无效身份及其他坏值均拒绝。旧记录不迁移，原先的提交原子性与恢复约束不变。此段是设计约束，能力以代码及验证为准。

执行查询及 CTE 预校验使用的重写 AST 是普通来源的采集边界；历史来源由 binder 在实际鉴权时记录。保存历史结果时，持久视图的 DEFINER/INVOKER 授权链尚无法冻结并在读取时完整复核，因此含视图或临时表的混合来源以及无法识别的来源形状明确拒绝保存。普通结果的已有行为不变。

`engine/query_result.rs` 统一负责变量、连接历史、记录编码、读取和生命周期。独立 `query_results.redb` 使用 v1 格式，包含 `query_result_records_v1`、`query_result_settings_v1` 和 `query_result_format`。记录键由固定宽度 tenant ID 与规范 UUID 组成；单条 JSON 记录同时保存原始 Schema fields、Cell 行、原始 SQL、所选数据库、保存者身份、来源表、时间、大小和行列计数。元数据与行在同一个 Immediate redb 事务提交，避免半条记录。

sidecar 与主业务事务分离：已返回的 SELECT/SHOW 结果在用户事务回滚后仍存在，Session 持有主库写事务时也不需要再获取主库写锁。主库最大格式保持 v71，sidecar v1 单独校验。打开时校验 live tenant 的记录和设置，清除 DROP ACCOUNT 已提交后遗留的 orphan；账号 ID 不复用，崩溃留下的 orphan 不会被其他账号读取。DROP ACCOUNT 在主库提交后删除 sidecar 记录与 GLOBAL 设置，后续打开完成崩溃恢复清理。

GLOBAL 值按 tenant 持久化，新连接取得快照；SESSION 修改只影响当前连接。SET GLOBAL 仅允许 moadmin/accountadmin 或内部管理会话。2026-11-20 集成修补沿用固定 MO 首注释分派：词法分派忽略语句主体前的 SQL 注释，`SET` 主体内的注释和未支持选项仍返回 1235；权限检查、参数拒绝和变量写入顺序不变。GLOBAL 写入与 DROP ACCOUNT 清理统一按 globals、writing 顺序加锁；GLOBAL 写入在 globals 锁内复核主库 tenant 存活状态，先提交 sidecar，再发布内存值，避免与账号清理死锁或在删除后重新发布设置。过期记录在打开和后续保存时清理。结果序列化大小超过当前 SESSION maxsize 时仅保存元数据，queryRowCount 保留实际返回行数。

`Reply` 增加不进入 ABI/wire 序列化的内部结果 Schema；SELECT 输出现有 owner 填充它，SHOW 等结果由现有 Column 元数据构造读取 Schema。结果在会话时区显示转换前保存，TIMESTAMP 读取后仍由当前会话时区统一显示。

非管理读取按保存 SQL、保存时数据库和当前角色重新调用 `roles::authorize`。执行 result_scan/meta_scan 时记录实际读取的 UUID 依赖，并随新结果持久化；后续读取沿依赖链递归复核，去重且最多检查 64 条记录，避免嵌套保存结果绕过原始表权限或在新连接中重新解释 last_query_id。result_scan 使用当前角色及继承权限复核；固定官方 `query_result.sql` 要求切换角色后的 meta_scan 仍拒绝，因此 meta_scan 额外要求当前角色与保存角色一致。tenant 键隔离先于记录读取，跨 tenant 使用相同 UUID 返回 not found。

顶层 WITH 保存语句使用现有 live 编译器展开 CTE，再按展开后的真实来源复核；普通旧记录继续使用原 stored 编译路径。未声明完整嵌套 WITH、所有 SQL marker 位置或 MO 内部批次格式兼容。

无新增外部依赖、wire、ABI 或 spill；ABI 14、feature bits 31 不变。

## 保留边界

本块只保存已经成功物化且有客户端列的结果，不为失败语句、无列 DML、internal SQL 或未带允许 marker 的直接 SELECT 创建记录。记录使用 JSON/redb，而不是 MO objectio 文件格式；result_path 是本地逻辑标识，不承诺与 MO 文件服务路径互换。单次结果仍受现有执行器预算限制，过期清理不声称提供跨多个 Engine 进程的协调。

## 验证要求

集中测试覆盖 MOI SQL editor/worker 原形状、显式 UUID、历史偏移、原始类型与列名、分页/JOIN、metadata 13 列、prepared 差异、大小为 0、过期、关闭变量、事务回滚、重连、账号与角色隔离、嵌套结果依赖撤权、DROP ACCOUNT 清理、损坏记录、格式版本、orphan 记录/设置和 sidecar 重开。库内故障与子进程强杀覆盖设置和记录的 commit 前后。

最终运行相邻变量/PREPARE/账号/角色/生成表函数回归、全目标 Clippy、release build、inventory 和静态检查；用同一冻结候选串行回放三份官方保存结果文件，逐语句比较成功 SQL 与完整错误块，保留所有独立失败。
