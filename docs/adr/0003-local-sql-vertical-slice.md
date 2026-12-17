# ADR 0003：本地 SQL、事务与精确向量纵向实现

> 早期实现快照。服务端隔离、存储格式、索引和执行路径已演进，当前边界见[系统架构](../architecture.md)。

- 日期：2026-11-10
- 状态：本地 alpha 已实现，完整 MO 替代门禁未完成
- 基线：源码仍固定于 upstream/matrixone.toml；只读观察本机容器为 matrixorigin/matrixone:4.2.8，不宣称二者同版

自增能力对事务/格式/ABI 的后续调整见 [ADR 0004](0004-local-auto-increment.md)：最低读取 v3、独立序号文件及 ABI 1.3。下文 v1/v2 与 ABI 1.2 说明该轮向量增量，不代表当前版本上限。
VARCHAR 的后续调整见 [ADR 0005](0005-varchar-and-reader-gates.md)：最低读取 v4、无自增目录不要求序号文件。目录元数据将 ABI 提升至 1.5，见 [ADR 0006](0006-catalog-metadata-and-duplicate-keys.md)。
事务自动提交、隐式事务内 DDL 与 `DATABASE()` 的后续调整见 [ADR 0007](0007-session-autocommit.md)，显式事务内有限 DDL 的后续调整见 [ADR 0095](0095-explicit-transaction-ddl.md)；下文相关限制为本 ADR 初始实现时的历史描述。

2026-11-10 目录查询增量：在 Rust 使用当前会话的事务视图读取已持久的 schema，提供
`DESC`/`DESCRIBE`/`EXPLAIN table`、无过滤的 `SHOW [FULL] COLUMNS` 与 `SHOW CREATE TABLE`
的现有表类型子集。按 MO 源码和原始结果构造列顺序、NULL、主键、自增及类型文本；不修改磁盘格式或 ABI。
仅返回 schema 确有的事实，未支持的过滤和选项显式拒绝。现有目录已把标识符转为小写且不保存原始大小写，
因此大小写展示与 MO 仍有差异，不能用于宣称完整元数据兼容；非 NULL 默认值、索引及更多类型还须随其真正实现后扩展。
`SHOW CREATE` 为显示格式，MO 路径也未输出表级自增起始值，不作为自增水位备份承诺。

## 证据与选择

组件实验通过 redb/SQLite 转账、回滚、快照和 30 次提交前后 SIGKILL 校验；不是断电或 mid-fsync 证据。
选择纯 Rust redb 4.5.0 承担本地持久事务，SQLite 仅实验参照，不进入正式 SQL 执行。
redb 使用 Immediate durability，cache 8 MiB；目录、行和主键定位同事务，不另建 WAL/manifest。
Rust sqlparser 0.53.0 解析，bind/expr/query/write 实现明确子集；检查 AST 额外字段，不静默忽略 GROUP、锁或冲突策略。
整数主键等值谓词直接定位，其他路径按预算扫描；没有成本优化器、列式分析或 spill。
Go 复用 go-mysql 1.13.0 协议；结果依据 Rust schema，真实 go-sql-driver/mysql 与 mysql CLI 验证。
该协议依赖间接带入 TiDB parser，但本项目 Go 请求路径不调用它解释 SQL；瘦身按实际二进制/资源测量决定。
已核对该版本 server/stmt.go 的 errors.Trace 与 resp.go 的直接类型判断：部分 prepared 错误会变为 1105，列为 Gap，不修改错误文本伪造兼容。
支持范围检查先在字面值内容归一化的 AST 副本上完成，再直接绑定参数，不将文本参数重新解析为 SQL。

## 事务与格式

- 单写者，BEGIN 即取得写许可；其他写返回 1205，不在 native 中不可取消地排队。
- 显式事务读己之写，其他 autocommit reader 读已提交快照；不是已对齐的 MO 隔离实现。
- DML 先完整校验有界写集合再应用，语义失败保持语句原子性。
- 显式事务中拒绝 DDL；不伪装隐式提交。I/O 失败停用引擎，commit 失败标记结果未知。
- format 表记录最低读取版本（1 或 2），未知版本拒绝。catalog/rows/databases 保留 v1 命名表；新建不含 VECF64 的数据库仍为 v1。
- 首次成功创建 VECF64 表时，同一 DDL 事务把最低读取版本提升到 2，新增 Vector64 schema/行值；失败 DDL 不提升。已有 v1 数据不改写，v2 不因删除表或重启而降级，旧 alpha 必须拒绝打开。测试覆盖真实旧二进制创建 → 新二进制读取/写入 f64 → 旧二进制拒绝 → 新二进制重开；这不是 MO 数据迁移或通用格式升级工具。
- schema/行按条 JSON 序列化，整数主键映射有序 B-tree 键，不是整库 JSON 快照。
- kernel 与 bridge 显式启用现有 serde_json 的 float_roundtrip：默认解析在实际逐位写入/重启回读测试中产生 2 ULP 差异；该开关保护存储及 ABI 的 f64 精度，不新增运行组件。固定种子的 1024 个位模式候选加最大值/最小正规数/次正规数/负零/相邻小数，经原生参数及存储重开验证；这不保证算术结果与 MO 的舍入路径一致。
- 无显式主键表使用存储键中的内部整数行标识，schema 的 primary 为 null；旧 schema 的整数 primary 仍可读取。内部标识不成为可见列或用户唯一约束，重复行保留；删除尾行后允许重用内部标识，因为尚无外部行引用或二级索引。新增二级索引前必须重审此条件。
- DROP DATABASE 在自有 autocommit redb 事务中删除所属行、表目录和数据库目录；取消/预算/存储错误会中止整笔 DDL。显式事务内仍拒绝 DDL；内建 default 数据库暂不允许删除。删除当前数据库后 DATABASE() 返回 NULL，未切库的非限定表操作返回 1046。
- alpha 暂无格式迁移工具，不承诺跨版本磁盘兼容，不能打开旧 MO 目录。

## 向量与边界

2026-12-12 增量：INSERT 中 BLOB 对 VECF32/VECF64 赋值按目标宽度解码小端 IEEE 元素。空 BLOB 得到 NULL，元素个数与目标维度不同返回 20301/HY000。HEX 对类型化向量输出小写小端字节。已验证的入口和余缺见兼容矩阵。

正式路径实现 VECF32/VECF64(1..4096)、向量 CAST、vector_dims、L2 平方根/平方距离、标量过滤后的精确排序。
f32 在类型边界舍入，f64 列/CAST/原生参数不经过 f32；两个已类型化向量按较宽类型计算，文本采用另一操作数精度，两侧文本仍沿用初版 f32 默认。累加为 f64，非有限元素、维度不符及距离累加溢出显式报错；MO 的完整推导/累加舍入、65535 维上限、算术/其他函数仍是 Gap。
Go 仅负责 wire 格式：向量按元素位宽使用最短 fixed notation 与逗号空格，遵循参考 ArrayToString；内部 JSON 不变。编码展开后重新检查 4 MiB 结果预算，资源错误走现有协议错误转换；预处理错误包装缺口仍保留。
向量随行提交、回滚、恢复，没有旁路向量数据库。
USearch ANN 仍为组件实验，持久索引原子发布、版本回收与恢复完成前不宣称正式索引能力。
强选择性过滤实验证明精确扫描在该负载更合适，不推论所有负载都应精确扫描。

ABI 1.2 新增 vector64 类型值及能力 bit 2；C 布局/生命周期不变，Go 要求 minor>=2 和能力位 7，防止链接旧内核。
暂用有界 JSON 整批结果：64 KiB 请求、4 MiB 响应、16 MiB 扫描，没有 Arrow 流。
局部预算不是全局 RSS 硬限额，协议库可能先分配包缓冲；后续按实际负载完善计费。
服务仅 loopback，最多 8 连接、32 prepared/连接、SQL 超时 5 秒；无 TLS、多租户/RBAC 或生产凭证存储。

## 验收与限制

测试覆盖 Rust SQL、真实 MySQL 驱动、认证拒绝、NULL/int64/binary metadata、事务子集、失败语句原子性、重启、关闭和取消。
JDBC 初始化所需的只读系统变量由 Rust 校验和求值；报告当前 alpha 的实际限制和配置。结果不转码返回 character_set_results=NULL；严格写入类型校验对应 STRICT_TRANS_TABLES；不支持的 SET 和未知变量显式拒绝，不据此宣称 MO 系统变量兼容。
SQL/native 子进程在部分修改、提交前、确认提交后三个边界强杀，恢复后验证目录、余额和向量一致性；拒绝损坏头与未知格式。
短写、磁盘满、fsync 故障/提交中途、断电、native sanitizer 未完成，不作生产耐久性验收结论。
差异见 [兼容矩阵](../compatibility.md)。P1 子集不删减最终 MO 能力对齐目标。
原样上游 case/result 的执行入口、测试器修补与实际失败见 [MO 回归记录](../mo-regression.md)。
