# ADR 0105：数据库和表目录查询的过滤与库范围

## 决定

在现有 `SHOW DATABASES` 和 `SHOW TABLES` 路径上支持 `LIKE` 和已有标量表达式子集的 `WHERE`，以及 `SHOW TABLES FROM/IN` 指定数据库。过滤绑定到命令实际输出的列，复用现有表达式绑定、LIKE 预算和取消检查；先检查对应目录权限，再从同一事务视图读取并过滤，指定库不改变会话当前库。不存在的指定库报错。准备时仍检查权限、库及过滤表达式。

仅接受不带其他修饰的数据库或表目录查询；`SHOW FULL TABLES`、快照、发布订阅、完整系统目录、其他 SHOW 命令及参数化过滤仍不属于本阶段。数据库/表的现有可见性、授权和元数据仍为子集，不将这些目录声明为完整 MO 兼容。无新外部依赖、ABI 或存储格式。

## 依据

- 固定 MO 源码 [`pkg/sql/plan/build_show.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_show.go#L212) 将 SHOW 数据库和表改写为按租户过滤的目录查询，再应用 LIKE 或 WHERE；本项目直接复用已有事务目录，不复制 MO 目录实现。指定库的授权必须使用指定库而非当前库。
- 本项目已有 `View::databases`、`View::tables`、角色授权与带预算的 `like.rs`、表达式绑定和求值；复用这些边界，不引入第二套模式匹配器或通用查询框架。`sqlparser` 0.53.0 已提供 `ShowDatabases`、`ShowTables` 和 `ShowStatementFilter`，但解析器对其他 SHOW 语法可能丢弃修饰词，接受范围必须额外检查，不静默忽略修饰词。
- DISTINCT 二进制的全量混合报告中，`SHOW DATABASES LIKE` 直接报“SQL statement is not implemented”105 次、涉及 12 份文件；其他语句或前置失败可能重叠，不能把这一数量当作可恢复通过数。`ShowVariable` AST 同时用于快照、发布、订阅等，不能把该整个类别误判为系统变量。
- 使用独立无挂载 MO 4.2.8 容器和 Connector/J 的合成探针，参考端确认指定库不会切换当前库、未知库报错，LIKE/WHERE 分别过滤数据库和表；镜像与固定源码是否同版 **Unverified**。官方原 case/result 和之前通过项仍为主要回归门禁。
