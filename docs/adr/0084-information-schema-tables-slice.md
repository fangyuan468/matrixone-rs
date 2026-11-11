# 0084：关系信息视图的只读子集

状态：`cj/full-case-attribution` 的单机有限子集，尚未集成主线。主线同时使用 0083，本协作者使用 0084。

固定 MO 的 [`pkg/util/sysview/predefined.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/util/sysview/predefined.go#L281-L309) 从 `mo_tables` 定义 `information_schema.tables`：使用当前账号过滤、排除内部索引及锁表，并将关系种类映射为表/视图类型。其 [`pkg/frontend/authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5284-L5292) 对信息目录系统视图跳过底表权限检查。[MySQL INFORMATION_SCHEMA](https://dev.mysql.com/doc/refman/8.0/en/information-schema-introduction.html) 和 [PostgreSQL 系统目录](https://www.postgresql.org/docs/16/catalog-pg-class.html)同样提供从数据库已有对象派生的关系元数据，但权限和具体字段以 MO 为依据。

在现有 redb 事务快照上复用 [ADR 0071](0071-relation-catalog.md) 的真实关系目录及扫描预算，不另存可能漂移的对象列表。虚拟 `information_schema.tables` 目前只提供 `table_catalog`、`table_schema`、`table_name`、`table_type`、`engine`；系统租户也只读取自己的对象，普通租户不会看到其他租户或账号 0 的共享目录行。系统视图 `tables` 自身作为当前租户的视图登记于关系目录。表、视图的创建和删除随真实对象变化；与既有目录一致，仅列出此程序实际实现的系统对象。MO 还有大量未实现的系统库表，所以即使查询成功，系统目录行数及涉及这些对象的结果仍可能与 MO 不同。未实现列、`SELECT *` 和完整描述明确拒绝；输出元数据、完整列集、排序规则及跨节点行为尚未完全对齐。

MO 使用的 `NOT LIKE '__mo_index_%'` 中下划线是单字符通配符；当前已允许的标识符为 ASCII，按这个模式过滤，而非仅做字面前缀匹配。内部锁表和分区关系也被排除。扫描保留现有 16 MiB / 10 万行预算和取消检查，先生成再投影，未承诺精确堆上限或谓词下推。已有历史物理 `information_schema` 对该租户优先，不隐藏已有库表，也不授予虚拟视图的免授权读取；该租户不能同时使用同名虚拟库，迁移未实现。

普通会话先检查用户、租户与活动角色有效性，仅对确实为虚拟信息视图的 SELECT 跳过底层目录授权；其他表、DDL 和历史物理库不绕过权限。对虚拟信息库/视图的精确及库范围授撤、所有权授撤明确拒绝：现有启动校验及旧读者无法识别这些新虚拟目标，不能以旧格式悄悄写入重启后损坏的授权。全局通配授权沿用既有规则。启动时拒绝虚拟库下孤儿视图定义和授权，扫描时拒绝虚拟库下孤儿物理关系，避免被损坏的持久元数据遮蔽视图或错误获得免授权访问。没有新增磁盘格式、依赖或 ABI；用户可持久创建以该虚拟视图为源的视图，但旧版本不认识该来源，回退后能否使用该视图未验证，不承诺跨版本降级。

实施前在本机私有临时目录，通过现有引擎运行三租户实验：以不同租户创建同名库和独立表/视图，验证关系类型映射、按账号过滤、对象删除、底层目录普通角色权限与重启；探针源码 SHA-256 `73de86c0b3d3d2afddb6a2fb0662baa9f09672ac5ed30a4fd0697aa15f5d7436`。实验没有连接 MO，也不能替代官方原 case；未对固定源码版本的 MO 做独立运行时差分。
