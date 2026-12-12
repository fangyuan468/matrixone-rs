# ADR 0006：目录查询元数据与重复主键错误

- 日期：2026-11-10
- 状态：已实施；范围仅限当前 local-alpha 已支持的表类型及单列整数主键。

隔离运行本机同 digest 的 MO 4.2.8 镜像，使用新建数据库和合成表；分别用
Connector/J 8.0.15 和 MySQL 原始字段读取核对结果。镜像未声明源码 revision，
与固定源码提交是否同版仍未验证。未读取或修改既有 MO 容器的数据。

文本协议的 `DESC`/`SHOW [FULL] COLUMNS` 每列是 STRING、charset 33、length 0；
二进制执行的 SHOW COLUMNS 返回 VAR_STRING、charset 33、length u32::MAX，
FULL 的 Collation 列是 BLOB、charset 33、length 12。SHOW CREATE TABLE 两种
执行模式均是 VAR_STRING、charset 33、length u32::MAX。直接的 COM_STMT_PREPARE
对 DESC、DESCRIBE、EXPLAIN table 返回 1064/42000；Connector/J 遇此错误会回退
到文本查询。内核按参考行为拒绝这些语法的 prepare，错误文本暂不完全相同。
实际 VARCHAR 列也是 VAR_STRING/33/u32::MAX；固定源码的 setCharacter 同样为
文本类型设置 33。限制仅基于上述 fixture，不推断所有字符集/排序规则的行为。

Rust 目录 owner 给描述列标记语义类型 `catalog`、`catalog_collation`，数据仍为
text/null。SHOW CREATE 使用现有 varchar kind；Go 按执行协议及该语义映射字段，
不解析 SQL，也不将 MySQL wire 枚举传入 Rust。现有 varchar 的字段 charset 改为
33；其类型、长度、存储及 Unicode 值不变。初始 COM_STMT_PREPARE 字段仍由协议库
生成占位，不能宣称已修复；这里描述的是实际执行返回的字段。

新增 Column.kind 是跨语言契约，ABI minor 由 1.4 提升至 1.5，能力位保持 31，
新 Go 服务要求 minor>=5；C 布局、参数/值标签、磁盘格式和释放/并发规则不变。
旧 Go 对未知 kind 显式报错；新 Go 拒绝链接旧 ABI，避免错误解释字段。

单列 signed INT/BIGINT 主键冲突返回 1062/23000 和
`Duplicate entry '<值>' for key '<列名>'`，参考镜像中已存在键、批内重复和负数
均如此。继续先校验整个写集合后应用，不改变事务原子性或自增序号规则。
标识符目前规范化为小写；复合主键、其他主键类型及原始大小写不在本次范围。

## 固定版本的重复键 SQLSTATE（2026-12-12）

以固定 MO f964de9b 的实际错误为准。自动提交和 READ COMMITTED 显式事务下，主键已存在、单条语句内重复主键、唯一索引已有键、批内唯一冲突和唯一索引回填冲突都返回 1062/HY000。对应源码为 pkg/common/moerr/error.go 的 ErrDuplicateEntry，采用 MySQLDefaultSqlState。早期参考镜像中的 23000 记录仅用于追溯。

由内核统一构造数据写入和唯一索引回填的重复键错误，现有错误文案、语句回滚与锁释放规则不变。外键约束、损坏快照校验及并发等待后是否触发冲突单独处理。网关继续透传内核代码和状态。
