# Go / Rust 原生接口契约

> **历史归档 · 2026-12-17**　来自 `089da878` 的旧版材料。文中的“当前”、操作命令、候选和阶段编号仅限原记录。现行入口见[系统架构](../../architecture.md)、[开发路线](../../roadmap.md)和[归档说明](../../archive/README.md)。

当前 ABI **15.2**，权威声明为 [mors.h](../../../api/native/mors.h)。只有 internal/kernel 使用 cgo，只有 crates/bridge 导出 C ABI。
Rust 内核不依赖 C 指针、Go 对象或 MySQL wire 类型。

## 已实现

```c
uint32_t mors_abi_version(void);
uint64_t mors_feature_bits(void);
const char *mors_kernel_version(void);
MorsBuffer mors_call(const uint8_t *request, uint64_t len);
int32_t mors_buffer_free(uint64_t token);
```

前三个只读接口保留 1.0 行为；版本字符串静态、不可释放。
能力位 `31`：bit 0 为已验证本地 SQL 子集，bit 1 为精确 f32 向量查询子集，bit 2 为精确 f64 向量查询子集，bit 3 为 signed INT/BIGINT 自增子集，bit 4 为本地 VARCHAR 子集，**不代表 MO 对齐**。
Go 校验 major=15 和必需能力位 31，不凭版本字符串推断功能；不同主版本的 Go 和内核不可混用。

mors_call 同步借用最多 8 MiB UTF-8 JSON，不保存 Go 指针；拒绝未知操作与额外字段。SQL 文本自身限 4 MiB，native 传输信封独立为 8 MiB；逐语句 prepared long data 保持 4 MiB，扫描、写集和单个表达式结果预算不变。
MorsBuffer 为 struct_size:u32 / status:i32 / data:pointer / len:u64 / token:u64，由 C 头文件和 repr(C) 保证布局。
status=0 时 data/len 指向 Rust 持有的不可变响应，最多 8 MiB；响应为 value 或 error(code/state/message) 信封。
15.0 起这 8 MiB 只是单帧。`execute` 和 `local_execute` 的 value 在还有后续行时带 `cursor: 1`；同一会话 `fetch` 取下一帧，`cursor` 缺省或 0 表示该语句结果已结束。单行本身放不进一帧仍返回 1037 `serialized result exceeds 8 MiB`。14.x 网关会忽略 `cursor` 并把第一帧当成完整结果，因此主版本升到 15，新旧网关与内核不能混用。C 布局、值标签、能力位和磁盘格式不变。见 [ADR 0183](../../adr/0183-sort-workspace-and-result-frames.md)。
15.1 的 `session_open`、`tenant_session_open` 和 `user_session_open` 接收可选 `interactive`（默认 `false`），返回当前 `wait_timeout` 秒数。成功设置会话 `wait_timeout` 的 `execute` 回包携带新值，其他回包可省略。超时变量的 `SHOW` 返回 `show_variable` 列类型，值仍为 text；Go 用该类型生成 VARCHAR、charset 0、长度 0 的列定义。15.1 Go 要求同主版本且 minor 至少为 1；旧 15.0 网关缺少此列类型，也保留旧连接时限。见 [ADR 0184](../../adr/0184-mysql-session-idle-timeout.md)。
15.2 新增 `has_current_database`。Go 使用现有的会话调用锁和状态锁查询，Rust 在会话序列化和关闭检查下返回当前库是否存在。网关用此结果处理 `COM_FIELD_LIST`；当前 Go 启动要求同主版本且 minor 至少为 2。C 布局、能力位和磁盘格式不变。见 [ADR 0186](../../adr/0186-mysql-field-list.md)。
DIFF 结果列可以带可选 `metadata`（`direct` 或 `direct_text`），表示没有查询计划显示宽度的直接结果列；`direct_text` 用于合成文字列。既有 `kind`、单元格值标签和 C 布局不变；旧网关忽略此字段并保留原有协议列映射。
非零 status 表示无法构造响应，不能解引用 data。Go 验证布局/长度，复制到 Go 后释放 token。
整数保留 i64 或 u64，不经 JSON float64；值显式标记 null/int/uint/float/decimal/date/date_time/timestamp/time/json/text/binary/vector/vector64。
1.2 的 vector64 保存 f64 元素；vector 仍为 f32。参数绑定保留两者类型，不先转换为默认 f32 文本；C 布局与释放协议不变。
1.3 新增 reply.insert_id:u64；非零为本条成功 INSERT 最后一列的最后生成值，Go 写入 OK packet。零不清空 Rust 会话 LAST_INSERT_ID；prepare/失败语句不更新，回滚不恢复。带参数 LAST_INSERT_ID 未实现。
1.4 新增 Column.kind="varchar"，值仍为 text，不增加 C 结构或值标签；长度约束由 Rust schema 负责。1.5 经隔离 MO 4.2.8 实测将其字段 charset 从 46 修正为 33，仍为 VAR_STRING、length=u32::MAX；不把内部长度当成 wire precision。
1.5 新增 `catalog`、`catalog_collation` 两种 Column.kind，值为 text/null；Go 依语义和文本/二进制执行模式输出不同元数据。DESC/DESCRIBE/EXPLAIN table 的直接 prepare 按参考返回 1064/42000；初始 COM_STMT_PREPARE 字段仍为协议库占位。C 布局、值标签、能力位和磁盘格式不变；旧 Go 不识别新 kind，新 Go 拒绝低于 1.5 的内核。决策与范围见 [ADR 0006](../../adr/0006-catalog-metadata-and-duplicate-keys.md)。
1.6 新增 `reply.autocommit` 和直接布尔系统变量投影的 `system_bool` 列类型；Go 使用内核返回的事务和自动提交状态生成协议标志，按列类型编码文本及二进制结果。C 布局、值标签、能力位和磁盘格式不变。旧 Go 不识别新 kind，1.6 起 Go 拒绝低于 1.6 的内核；事务及报文边界见 [ADR 0007](../../adr/0007-session-autocommit.md)。
1.7 为直接投影新增 `vector_metric`（float/null）和 `vector_normalized`（vector/vector64/null）语义列类型，后者附 `dimension`；Go 分别生成 DOUBLE 与 VARCHAR 的参考字段。C 布局、值标签、能力位和磁盘格式不变，Go 拒绝低于 1.7 的内核。精度、NULL 和批处理差异见 [ADR 0008](../../adr/0008-vector-metrics.md)。
1.8 新增 `vector`（vector/vector64/null，带 dimension）和 `boolean`（int 0/1 或 null）列类型；普通向量列、CAST 和运算投影从旧的通用 text 改为类型化字段，直接向量比较使用 boolean。Go 按内核列类型编码文本与二进制结果，拒绝低于 1.8 的内核；旧 Go 不识别新增类型。C 布局、值标签、能力位和磁盘格式不变；决策见 [ADR 0009](../../adr/0009-vector-operators.md)。
2.0 的 vector/vector64 值允许空 JSON 数组，供 `subvector` 和存储结果使用；旧 Go 会拒绝空数组，因此提升主版本并由 Go 版本检查拒绝混用。临时包实际交叉链接验证了 P0 Go/2.0 Rust 与当时 Go/1.2 Rust 均拒绝，1.8 archive 的实际交叉链接未验证。Go 拒绝将 JSON `null` 视为空数组；C 结构、所有权和能力位不变。可变长度值的存储 v5 读取门禁见 [ADR 0011](../../adr/0011-vector-slice.md)。
3.0 新增 `float32` 列类型，值为精确扩展至 f64 的 float/null；Go 按 MySQL FLOAT 字段分别编码文本和四字节二进制。DOUBLE 字段 metadata 修正为参考实例的长度 53、flags 0、scale 0。旧 Go 不认识新列类型，因此升级主版本；隔离临时包实际交叉链接验证了 2.0 Go/3.0 Rust 和 3.0 Go/2.0 Rust 双向拒绝。C 结构、所有权和值标签不变，能力位不宣称完整 FLOAT 兼容。读取门禁和差分范围见 [ADR 0013](../../adr/0013-scalar-float.md)。
3.1 新增 `tenant_session_open`，仅允许受信任的进程内调用为已存在的非零租户 ID 创建会话；Go 使用该操作前检查 minor >= 1。此接口不验证身份或授权，不得直接使用客户端提供的 ID；当前网关在初始管理员认证成功后调用它。既有 `session_open` 仍创建系统空间会话，C 布局、值标签、能力位和磁盘格式不变。实际交叉链接（历史路径 `../compatibility/results/2026-11-11-tenant-abi-macos-arm64.json`）中，3.0 Go/3.1 Rust 与 3.1 Go/3.0 Rust 的系统会话 `SELECT 1` 均成功，后者的新租户接口被 minor 门禁拒绝；不能据此推定其他混用场景均兼容。
3.2 新增仅供受信任进程内认证使用的 `account_admin_lookup`，Go 调用前检查 minor >= 2，校验非零空间 ID 和 20 字节摘要；Rust 查询后重新核验引擎句柄。摘要随拥有所有权的短生命周期 JSON 响应复制和释放，不能暴露给 SQL，也未承诺安全擦除所有内存副本。C 布局、值标签和能力位不变。SQL 首次创建账号使用既有 v8 格式升级。[交叉链接实验](../../adr/0020-account-login-slice.md)中，3.1 Go/3.2 Rust 与 3.2 Go/3.1 Rust 的系统 `SELECT 1` 均通过，后者的账号查询被 minor 门禁拒绝；不推断其他混用行为。
3.3 新增仅供受信任进程内认证使用的 `account_user_lookup` 和 `user_session_open`。查询返回身份与敏感摘要，Go 检查摘要长度和各 ID，并在认证成功后提交内核签发的身份创建受限会话；两操作均检查 minor >= 3。Rust 重新验证身份及引擎句柄，会话每次操作核对身份，建库写事务内重新检查权限。C 布局、值标签和能力位不变，首次角色操作升级到 v10。3.2/3.3 实际交叉链接尚未验证；细节与限制见 [ADR 0025](../../adr/0025-default-role-login.md)。
3.4 扩展上述两个受信任操作，允许系统租户普通用户的 tenant ID 为 0，Go 对系统用户检查 minor >= 4，并验证账号名 `sys` 与 tenant ID 0 互相对应；用户和角色 ID 仍须非零，受限会话不能走启动管理员路径。C 布局、值标签和能力位不变；首次创建系统角色或实际删除角色提升存储格式至 v12。3.3/3.4 实际交叉链接未验证，见 [ADR 0027](../../adr/0027-system-roles-lifecycle.md)。
4.0 新增受信任的 `bootstrap_initialize` 和 `bootstrap_lookup`：前者首次登记启动用户名及摘要，后者供每次握手读取持久摘要。旧 Go 会使用配置摘要而绕过持久改密，因此提升主版本、双方拒绝 3/4 混用；布局与能力位不变，服务首次启动升级格式至 v17，详见 [ADR 0038](../../adr/0038-system-bootstrap-credentials.md)。上文 minor 门禁描述 3.x 的历史行为，4.0 具备那些操作，不再按 3.x minor 判断。
4.1 的三个会话打开操作新增可选 `no_database` 字段，省略时保持原有内部会话行为；网关使用该字段建立无当前库的客户端会话，并对握手携带的库名另行授权、校验。新 Go 拒绝 4.0 内核。实际交叉链接中，4.0 Go/4.1 Rust 的版本查询及系统、租户管理员、普通用户 JDBC 查询成功并保留旧默认库行为；4.1 Go/4.0 Rust 启动拒绝。其他混用路径未验证；C 布局、能力位和磁盘格式不变。详见 [ADR 0059](../../adr/0059-session-default-database.md)。
5.0 引入认证结果的强制 `auth_attempt` 回调；旧网关可能绕过认证重试策略，因此升级主版本，4/5 双向交叉链接拒绝，详见 [ADR 0067](../../adr/0067-login-retry.md)。
6.0 新增 `char` 列类型及可为零的 `length`，值仍为 text/null；旧网关不能识别 CHAR 和最近新增的窄整数列类型。临时包使用实际 ABI 5 和 6 的归档、Go 源码及头文件交叉链接，两方向均在版本检查时拒绝。C 布局、所有权和能力位不变，详见 [ADR 0081](../../adr/0081-char-columns.md)。
7.0 新增 `decimal` 列和值类型，列携带声明精度和 scale，值以精确十进制文本传递；旧网关不能识别该类型。C 布局、所有权和能力位不变，存储及兼容边界见 [ADR 0082](../../adr/0082-decimal-columns.md)。
8.0 新增 `date` 列和值类型，值为规范 `YYYY-MM-DD` 文本或 null；旧网关不能识别该类型。实际 ABI 7 Go/8 Rust 与 8 Go/7 Rust 双向交叉链接均在版本检查时拒绝。C 布局、所有权和能力位不变；客户端编码、存储与行为边界见 [ADR 0084](../../adr/0084-date-columns.md)。
9.0 新增 `datetime` 列类型和 `date_time` 值标签，列携带 scale，非空值为规范 `YYYY-MM-DD HH:MM:SS.ffffff`。实际 ABI 8 Go/9 Rust 与 ABI 9 Go/8 Rust 双向交叉链接均在版本检查时拒绝；C 布局、所有权和能力位不变，见 [ADR 0085](../../adr/0085-datetime-columns.md)。
10.0 新增 `timestamp` 列类型和值标签，列携带 scale；返回值按执行会话时区输出规范 `YYYY-MM-DD HH:MM:SS.ffffff`，持久化值使用 UTC。实际 ABI 9 Go/10 Rust 与 ABI 10 Go/9 Rust 双向交叉链接均在版本检查时拒绝；C 布局、所有权和能力位不变，见 [ADR 0087](../../adr/0087-timestamp-session-time-zone.md)。
11.0 新增 `uint64` 列及 `uint` 值标签，参数和结果保存完整 u64；Go 按无符号类型编码文本及二进制结果。实际 ABI 10 Go/11 Rust 与 ABI 11 Go/10 Rust 双向交叉链接均在版本检查时拒绝。C 布局、所有权和能力位不变，类型及持久化限制见 [ADR 0089](../../adr/0089-unsigned-bigint.md)。
12.0 新增 `json` 列和值标签，非空值为规范 JSON 文本，与 SQL NULL 区分；Go 校验后按 MySQL JSON 类型返回。实际 ABI 11 Go/12 Rust 与 ABI 12 Go/11 Rust 双向交叉链接均在版本检查时拒绝。C 布局、所有权和能力位不变，范围见 [ADR 0090](../../adr/0090-json-columns.md)。
13.0 新增 `time` 列和值标签，列携带 scale，非空值为有符号微秒数。实际 ABI 12 Go/13 Rust 与 ABI 13 Go/12 Rust 双向交叉链接均在版本检查时拒绝。C 布局、所有权和能力位不变，范围及存储门禁见 [ADR 0112](../../adr/0112-time-columns.md)。
14.0 未发布候选新增 `binary` 值标签，非空值为 0–255 整数的 JSON 数组，可包含零字节、非 UTF-8 和空数组，与 SQL NULL 区分。`binary` 列带 length 时表示 BINARY/VARBINARY 声明宽度，无 length 时表示原有 BINARY 标量；新增 `blob` 列。字符函数或显式文本 CAST 的逻辑 text/char/varchar 列也可返回 binary 值，Go 按原始字节编码。Go 的显式 `kernel.Binary` 参数保持字节，nil 为 NULL、空切片为空字节串；普通 `[]byte` 仍沿用 UTF-8 文本契约。BLOB wire 参数保留二进制，字符 wire 参数中非 UTF-8 字节使用 binary，不能据此声明完整参数类型/字符集兼容。C 布局、所有权、能力位不变；二进制持久列使用存储 v61。此前 ABI 13/14 双向混链拒绝、同版本控制组通过只覆盖该次冻结产物；接续验证见 [ADR 0119](../../adr/0119-string-expansion.md)。
账号删除使用现有 SQL 请求，不增加 ABI；实际删除升级存储到 v9。已认证租户会话的后续内核命令会核对租户，读/写事务各自复核；协议空闲连接不主动关闭。并发边界及旧读取器门禁见 [ADR 0021](../../adr/0021-account-deletion.md)。
bridge/kernel 的 serde_json 均启用 float_roundtrip，避免有损 JSON 解析；跨 C 边界测试包含曾出现 ULP 偏移的小数。

| 操作 | 输入 | 结果 / 生命周期 |
|---|---|---|
| engine_open / engine_close | 独立目录、可选 `READ-COMMITTED`/`REPEATABLE-READ` 默认隔离 / 句柄 | RocksDB 独占目录；缺省隔离保持 Snapshot；关闭公开句柄后拒绝新会话 |
| session_open / session_close | 引擎及可选 `no_database` / 会话句柄 | Arc 保活引擎；关闭取消并等待，未提交事务回滚 |
| tenant_session_open | 引擎句柄、受信任的非零租户 ID、可选 `no_database` | 空间必须存在；读取后重新核验引擎句柄，绑定不可变空间；不是认证或账号创建接口 |
| account_admin_lookup | 引擎句柄、账号和管理员名称 | 仅受信任进程内；返回非零空间 ID 和敏感摘要或空，读取后重新核验引擎句柄；不是授权接口 |
| account_user_lookup / user_session_open | 引擎句柄、账号/用户名/可选角色；内核签发的用户身份、可选 `no_database` | 仅受信任进程内；返回敏感摘要或空；会话建立再核验身份及引擎，绑定默认角色；不是任意客户端可调用的身份授予接口 |
| bootstrap_initialize / bootstrap_lookup | 引擎句柄、启动用户名和初始摘要 / 引擎句柄 | 仅受信任进程内；首次原子持久化，后续初始化核对用户名但不覆盖摘要；每次查找返回敏感摘要并重查句柄 |
| execute | 会话、SQL、类型化参数、prepare | 有界结果/schema、affected rows、insert_id、事务状态或错误 |
| use_database | 会话、名称 | Rust 校验切库并返回会话事务状态，Go 不解释 SQL |
| has_current_database | 会话句柄 | 返回布尔值；关闭或无效句柄报错 |
| cancel / reset_cancel | 会话句柄 | 独立原子标志，不等待执行锁 |

最多 8 个公开引擎、64 个原生会话、64 个未释放响应，响应合计最多 16 MiB。
单调整数句柄不复用；跨类型、失效、关闭后访问报错，不暴露 Rust 地址。
EngineClose 移除公开句柄，已有子会话继续有效；最后一个引用关闭后释放数据库。
正常服务关闭：停接入、取消/断连、等待会话释放、关闭引擎。
底层二次释放 token 返回 -1；Go Close 幂等；不能使用 C.free 释放 Rust 缓冲区。

## 并发、取消与提交

每会话串行，不同会话并发；registry 锁只管理所有权，不持锁执行 SQL。
Go state 锁不跨长 SQL，Close 先取消再等 call 锁；旧取消 goroutine 完成后才能 reset 下一请求。
取消点在校验/扫描阶段；写集合开始应用后完成该有界语句，不以晚到取消声称数据已回滚。
成功持久提交保持成功；commit I/O 失败标记结果未知并停用引擎，要求重启核对。
取消不能中断 RocksDB 正在执行的磁盘 I/O，尚无该阶段最坏时延承诺。

Rust panic 不穿越 ABI；SQL panic 停用该引擎。catch_unwind 不能恢复 abort、OOM 或内存不安全。
Go race 不证明 native 无数据竞争；任意非空指针的可读性仍是 C 调用方义务。

## 性能边界与后续接口

当前一次请求/一次完整有界 JSON 结果，避免逐行跨 FFI，但有序列化和复制；**没有 Arrow、游标、流式背压**。
依据见 [ADR 0003](../../adr/0003-local-sql-vertical-slice.md)。局部预算不等于 RSS 全局硬限额：schema/listing、序列化临时对象和协议库缓冲仍需完善计费。
后续 Prepare/Authorize/Execute/Fetch 使用同一 Rust 语义 owner，绑定目录/权限版本并显式释放，不增加 Go SQL 快速路径。

## 验证

make check 覆盖 C 布局/调用、无效请求、重复释放、句柄关闭、并发取消/关闭、父子生命周期、真实客户端 SQL 与恢复。
Go 集成测试通过仅在 Rust 测试构建中存在的 fixture 创建两个内部空间，验证经过 C ABI 的对象隔离、事务回滚、父子生命周期及重启；Rust 测试并发打开租户会话和关闭引擎。这个 fixture 不进入发布 ABI。
组件实验另外测量已开始 native 循环的取消时延，不可将其数值代入 SQL/磁盘 I/O。
完整 MO 差分、慢消费/全局预算压力、native sanitizer 和提交 I/O 故障注入尚未完成。
