# Changelog

记录实际交付。日期使用 Asia/Shanghai；未实现能力记录在能力矩阵和路线图中。
每次变更都应补充用户可见变化、验证、已知限制以及格式/接口兼容性影响。

## [Unreleased]

### 2026-11-11 — 普通用户默认角色与建库授权子集

#### Added / Changed

- 非系统账号初始管理员可以创建有限角色及默认角色普通用户，授予/撤销该角色建库权限；普通用户通过真实 MySQL 密码挑战进入受限会话，建库写事务重新验证用户、角色及权限，撤权后已准备语句也不得继续建库。其他表访问与管理操作保守拒绝，未实现库所有权。未新增生产依赖或能力位；ABI 升至 3.3，首次角色操作原子升级存储至 v10，旧读取器不能读取。参考和取舍见 [ADR 0025](docs/adr/0025-default-role-login.md)。

#### Validation / Limitations

- `make check` 通过（含 Rust、Go race、clippy、vet）；真实 Go/MySQL 客户端验证登录、拒绝和撤权；用户/角色写入提交前后进程强杀、损坏元数据拒绝、真实 v9 读取器拒绝 v10 已测。`make check` 默认忽略 v7/v8/v9/v10 旧读取器和 Go 浮点 oracle；本阶段单独运行 v9→v10，未单独重跑其余忽略项。ABI 3.2/3.3 交叉链接、Linux、安全审计、磁盘满及断电未验证。
- 六个 MO 原始范围均失败且回归命令返回 1：配置 12/14/0/27、所有权 12/10/0/15、默认角色 0/5/0/122、角色 9/169/0/0、账号访问 71/79/0/0、PREPARE 323/185/0/0（匹配/不一致/上游忽略/异常）；工具预备/清理错误依次为 4/6/0/0/4/5。配置与所有权各从 1 次匹配增加到 12 次，默认角色文件仍有连接阻塞；文件级未执行为零不代表异常语句均已执行。全套未跑，见[原始回归](docs/mo-regression.md#默认角色连接子集阶段复测)。
- 隔离 MO 4.2.8 和 SQLite 的实验记录了动态撤权行为及未执行分支；参考镜像与固定源码是否同版 Unverified，见[实验记录](experiments/results/2026-11-11-default-role-macos-arm64.json)。系统租户用户、`public`、多角色、对象所有权、表权限、用户删除/改密和初始库连接尚未支持；ANN、完整功能、迁移/回退以及相同数据/持久性/负载 CPU/RSS 验收未完成。没有修改现有 MO 容器或数据，当前不能替换。

### 2026-11-11 — 标量与行值 IN 列表子集

#### Added / Changed

- SQL 表达式支持有限的标量及行值 `IN/NOT IN`，按三值逻辑处理 NULL；查询、过滤、UPDATE/DELETE 和预处理复用相同校验及求值，空表和短路前先检查列表类型与行长度。复用现有解析器、单值比较及 FLOAT 比较规则；无新生产依赖、ABI、能力位或磁盘格式。设计和参考见 [ADR 0024](docs/adr/0024-in-list.md)。

#### Validation / Limitations

- `make inventory`、`make check`（含 Rust、Go race、clippy、vet）通过；默认忽略的 v7/v8/v9 旧读取器及 Go 浮点 oracle 本阶段未单独运行，租户夹具由 Go 集成测试运行。隔离 MO 4.2.8、mors 与 SQLite 的 24 条表达式实验可复现；mors 有 4 条混合类型结果/错误码不同，镜像与固定源码是否同版未确认，见[实验记录](experiments/results/2026-11-11-in-list-macos-arm64.json)。
- 四个 MO 原始范围的回归命令均返回 1：行值 22/145/0/0、IN 优化器 15/25/0/0、运算符 22/98/0/0、PREPARE 320/188/0/0（匹配/不一致/上游忽略/异常），预备/清理错误依次为 0/0/0/5。行值原始文件的 10 条 IN 查询全部匹配；成功 SQL 多重集新增 10/6/0/0、丢失 0/0/0/0 次。优化器用例的数据准备仍因 `INSERT ... SELECT`/`generate_series` 失败，不能将空表匹配当作能力通过；其余范围与全套未重跑，详见[回归记录](docs/mo-regression.md#in-列表阶段复测)。
- 混合数字/字符串的转换及错误码、其他类型与 collation、子查询、索引和大列表性能未完成。普通用户/角色和授权仍阻塞官方连接，向量 ANN、迁移/回退及相同持久性负载的 CPU/内存对照也未完成；现有 MO 容器和数据未改动，当前不能替换。

### 2026-11-11 — 参数化账号创建子集

#### Added / Changed

- 系统启动身份可通过 SQL 和二进制预处理，在有限 `CREATE ACCOUNT` 的账号名、初始管理员和密码位置绑定字符串；参数只按值处理，准备阶段不创建账号，执行沿用现有隔离目录、权限检查及事务。普通租户、无效参数、空密码和注入式账号名被拒绝。未新增依赖、ABI、功能位或磁盘格式；依据和取舍见 [ADR 0023](docs/adr/0023-account-prepared-creation.md)。

#### Validation / Limitations

- `make inventory`、`make check` 及真实 Go 客户端 race 测试通过；隔离的 MO 4.2.8 与 mors JDBC 差分在所测参数化创建、真实登录和拒绝路径上观察一致。镜像与固定源码是否同版未确认，见[实验记录](experiments/results/2026-11-11-account-prepare-macos-arm64.json)。`make check` 默认忽略 v7/v8/v9 旧读取器和 Go 浮点 oracle，本阶段未单独重跑；租户夹具由 Go 集成测试运行。
- 四条 MO 原始范围命令均返回 1：账号访问 71/79/0/0、PREPARE 320/188/0/0、查询类型 PREPARE 16/0/0/0、账号大小写 7/2/0/0（通过/不一致/上游忽略/异常），预备/清理错误依次为 4/5/2/0。账号访问此前为 44/78/0/28，成功 SQL 多重集新增 27 次、丢失 0 次；新增执行也暴露更多不一致。查询类型 PREPARE 虽 SQL 均匹配，因 `mo_ctl` 预备/清理失败仍阻塞。原始输入和预期未改，其他范围、向量及全套未重跑，详见[回归记录](docs/mo-regression.md#参数化账号创建阶段复测)。
- 参数化删除、账号全部选项和其他类型的完整转换与错误契约未实现；普通用户、角色/权限、向量索引和复杂查询仍有缺口。Linux、安全审计、MO 数据迁移/回退及同数据/持久性/负载 CPU 与内存比较未验证，现有 MO 容器和数据未改动，不能替换。

### 2026-11-11 — 初始管理员显式角色登录

#### Added / Changed

- 已创建账号的初始管理员可使用 `account:admin:accountadmin` 和 `account#admin#accountadmin` 登录，仍按账号目录校验身份与密码并绑定租户；错误身份、未知角色、额外身份段和其他角色均拒绝。不能用管理员权限冒充 `public` 等低权限角色。没有新增生产依赖、ABI、格式或能力位；来源与取舍见 [ADR 0022](docs/adr/0022-explicit-account-admin-role.md)。

#### Validation / Limitations

- `make inventory`、`make check`、真实客户端 race 测试和隔离 MO/JDBC 差分通过所测的显式管理员路径；默认忽略的 v7/v8/v9 旧读取器和 Go 浮点 oracle 未在本阶段单独运行，租户夹具由 Go 集成测试运行。隔离参考镜像上的 `public` 可登录但无建库权限，当前实现拒绝；大写账号名在该镜像和当前实现也有差异。镜像与固定源码是否同版未确认，见[实验记录](experiments/results/2026-11-11-admin-role-macos-arm64.json)。
- 七条 MO 原始范围命令均返回 1：系统目录 2/14/0/0、外键列 3/96/4/0、账号访问 44/78/0/28、查询类型 PREPARE 16/0/0/0、数据库配置 1/6/0/46、PREPARE 320/188/0/0、账号大小写 7/2/0/0（通过/不一致/上游忽略/异常）；预备/清理错误依次为 2/2/2/2/1/5/0。查询类型 PREPARE 虽 16 条均匹配且测试器返回 0，因 `mo_ctl` 预备/清理失败仍标记阻塞；其余均失败。账号访问等剩余异常包含连接阻塞，不算独立 SQL 缺陷。全套及其他范围未重跑，详见[原始回归](docs/mo-regression.md#显式账号管理员角色阶段复测)。
- 普通用户、通用角色/授权、`public`、账号完整生命周期、主动断连、TLS、向量索引和复杂查询仍未完成。Linux、安全审计、MO 数据迁移/回退以及同数据/持久性/负载 CPU 与内存比较未验证；未修改现有 MO 容器和数据，不能替换。

### 2026-11-11 — 账号删除与旧会话失效子集

#### Added / Changed

- 系统启动身份支持有限 `DROP ACCOUNT [IF EXISTS]`；以现有 redb 范围删除在一个事务内清理账号、初始管理员、租户、数据库、表目录和行键，其他租户保持隔离。后续租户 SQL 和事务检查身份，删后重建使用新 ID；写事务竞争返回 1205，删除不会主动关闭空闲连接，协议 PING 不检查身份。设计和 MO/redb 源码、已知差异见 [ADR 0021](docs/adr/0021-account-deletion.md)。
- 首次实际删除账号将主库升级至 v9，允许最后一个账号和租户被删后正常重启；v7/v8 旧读取器拒绝 v9，不支持降级。空账号 `IF EXISTS` 不升级。ABI/功能位不变，无新依赖；删除后的自增 sidecar 计数器沿用现有策略不回收，不提供磁盘安全擦除或在线备份。

#### Validation / Limitations

- `make inventory`、`make check` 和真实客户端 race 测试通过；覆盖实际租户键清理、旧会话及重建隔离、其他租户、写者竞争、三个提交前注入失败和四个强杀点。使用上一阶段 v8 二进制实际验证拒绝 v9，当前读取器能打开。默认忽略的 v7/v8 旧读取器和 Go 浮点 oracle 未单独重跑，租户夹具由 Go 集成测试运行。
- 初版 `retain_in` 谓词写反导致目录键残留，物理键检查失败后已修正并重跑官方回归；初版结果不作为最终验收。隔离 redb 实验前两次编译分别缺读取 trait；旧读取器测试首次使用相对路径找不到二进制，改绝对路径后通过。
- 七组 MO 原始范围命令均返回 1：大小写敏感账号 7/2/0/0、大小写不敏感账号 7/2/0/0、配置 1/6/0/46、改密 2/23/0/45、PREPARE 320/188/0/0、密码 0/10/0/140、自动提交 203/79/0/0（通过/不一致/上游忽略/异常），预备/清理错误依次 0/0/1/2/5/0/0。原始账号用例剩余的两项是权限缓存变量，连接阻塞仍包含在后续异常中。其他范围、向量及全套未跑，见[回归记录](docs/mo-regression.md#账号删除子集阶段复测)。
- 普通用户、角色/授权、账号修改/状态、主动断连和完整并发仍未对齐；删除范围较大时内存和延迟未测。Linux、断电/满盘、数据迁移/回退和同负载 CPU/RSS 对照未验证，现有 MO 容器和数据未改动，不能替换。

### 2026-11-11 — 账号创建与初始管理员登录子集

#### Added / Changed

- 系统启动身份可执行有限 `CREATE ACCOUNT [IF NOT EXISTS]`，Rust 在已有 redb 事务中原子创建账号、初始管理员摘要及租户空间；Go 验证真实 MySQL 密码挑战成功后打开对应租户会话。支持 `account:admin` / `account#admin`，`IF NOT EXISTS` 保留原凭证；未知选项、注释、事务及预处理形式明确拒绝。真实驱动验证跨账号数据隔离和重启。启动用户名现不能包含 `:` 或 `#`，以避免和租户身份冲突。完整范围与来源见 [ADR 0020](docs/adr/0020-account-login-slice.md)。
- 新增 RustCrypto `sha1` 0.10.6（MIT OR Apache-2.0）及其锁定的间接依赖，复用协议要求的双 SHA-1；该传统摘要不能防止离线口令猜解。ABI 从 3.1 升至 3.2，增加受信任进程内管理员摘要查询和 minor 门禁，能力位不变；敏感摘要经有所有权的短生命周期响应复制/释放，不保证内存擦除。SQL 首次创建账号会升级到既有 v8 格式，旧读取器无法打开或降级。

#### Validation / Limitations

- `make inventory`、`make check`、Rust 账号目录测试和真实驱动 Go race 测试通过。3.1 Go/3.2 Rust 与 3.2 Go/3.1 Rust 交叉链接的系统 `SELECT 1` 通过，旧 Rust 对新查询被 minor 门禁拒绝；交叉链接实验首次生成的 Go 探针因换行转义错误编译失败，修正后通过。`make check` 默认忽略的 v7/v8 旧读取器和 Go 浮点 oracle 本阶段未单独重跑，租户夹具由 Go 集成测试运行。
- 六组 MO 原始范围命令均返回 1：账号 3/6/0/0、配置 1/6/0/46、改密 1/24/0/45、PREPARE 317/191/0/0、密码 0/10/0/140、自动提交 203/79/0/0（通过/不一致/上游忽略/异常），预备/清理错误依次 1/2/3/6/1/1。PREPARE 前一阶段为 232/151/0/125，本阶段按文件及完整 SQL 的成功多重集新增 85 次、未丢失，连接解除后暴露了更多不一致。连接/租户阻塞包含在后续异常中，不逐条计为独立 SQL 缺陷；其他范围、向量及全套未跑。原始用例和预期未修改，见[回归记录](docs/mo-regression.md#账号创建与初始管理员登录阶段复测)。
- 尚无普通用户、角色/权限、账号状态/删除/改密及撤权；无 TLS，摘要不构成现代安全密码存储。Linux、磁盘满/断电、完整安全审计、MO 数据迁移/回退及同数据/持久性/负载 CPU 和内存对照未验证。现有 MO 容器和数据未改动，当前不能替换。

### 2026-11-11 — 原生密码摘要协议基础

#### Added / Changed

- 本地网关对原有单身份使用固定长度的 `mysql_native_password` 摘要验证；初始握手和认证插件切换使用 `crypto/rand` 生成挑战，畸形响应长度会被拒绝。仍沿用 go-mysql v1.16.0 的命令实现及既有资源限制；为支持验证此前无法从接口取得的认证挑战，在仓库内维护其 server 源码局部分支和 MIT 许可证，没有新增模块依赖。上游安全更新同步的维护负担及选型实验见 [ADR 0019](docs/adr/0019-native-hash-protocol.md)。
- 环境变量和 Go 进程内字符串仍可能包含启动密码；未实现 TLS 或账号目录认证，仍只监听 loopback、只允许已有启动身份。ABI、磁盘格式及功能位不变；代码行数清单现在明确包含仓库内维护的第三方源码。

#### Validation / Limitations

- `make inventory`、`make check` 和针对两个 Go 包的 race 测试通过；覆盖真实驱动、错误密码/未知身份、严格响应长度、一次认证切换及二进制预处理。两个摘要身份仅在隔离组件测试中存在，不表示实际网关支持多身份。首次隔离实验将默认插件设为 `caching_sha2_password` 时因缺少库要求的 RSA/TLS 失败，使用内存生成的合成测试密钥后通过。`make check` 默认忽略的 v7/v8 旧读取器和 Go 浮点 oracle 未单独运行，租户夹具由 Go 集成测试运行。
- 五个 MO 原始范围的回归命令均返回 1：账号 0/9/0/0、连接 0/1/0/52、密码 0/10/0/140、SQL PREPARE 232/151/0/125、自动提交 203/79/0/0（通过/不一致/上游忽略/异常），各有一个预备/清理错误。除密码范围无同阶段基线外，其余成功 SQL 多重集均无新增或丢失；连接/租户阻塞导致的异常不能计作独立 SQL 缺陷。其他范围、向量和全套未运行，见[原始回归](docs/mo-regression.md#原生密码摘要协议阶段复测)。
- 账号生命周期、目录绑定、跨租户授权与撤销、完整 MO 功能、迁移回退及同数据/持久性/负载 CPU 和内存对照仍未完成；Linux、TLS 和安全审计未验证。当前不能替换现有 MO 容器。

### 2026-11-11 — 实现会话 SQL 预处理子集

#### Added

- 支持会话内字符串或 MO 直接 SQL 形式的 `PREPARE`、部分 `SET @var`、`EXECUTE ... USING @var` 和 `DEALLOCATE PREPARE`，复用现有 SQL 解析、编译和参数绑定。语句与变量随连接隔离，执行使用准备时选中的库，事务回滚不清除变量；失败后恢复调用方当前库。同名语句的替换和错误路径、数量及内容预算见 [ADR 0018](docs/adr/0018-session-sql-prepare.md)。没有新增依赖、ABI 或磁盘格式变更。

#### Validation / Limitations

- `cargo test --locked -p mors-kernel --test sql_prepare`、`make inventory` 和 `make check` 通过；覆盖参数数据与 SQL 注入边界、会话隔离、数据库切换/错误恢复、失败赋值及事务回滚。`make check` 默认忽略的 v7/v8 旧读取器和 Go 浮点 oracle 本阶段未单独运行，租户夹具由 Go 集成测试运行。Linux CI 和同负载性能未验证。
- 五个 MO 原始范围的回归命令均返回 1：账号 0/9/0/0、连接 0/1/0/52、SQL PREPARE 232/151/0/125、预处理事务 66/35/0/0、自动提交 203/79/0/0（通过/不一致/上游忽略/异常），各有一个预备/清理错误。PREPARE 之前为 70/313/0/125，新旧成功 SQL 多重集新增 162 次、没有减少；它不等于逐行覆盖或能力全部通过。连接/租户失败导致的后续异常单列，其他范围、向量及全套未跑，详见[原始回归](docs/mo-regression.md#sql-预处理子集阶段复测)。
- 用户变量作为 PREPARE 源或普通查询表达式、完整数据类型/元数据/DDL 重绑定、权限及完整错误契约尚未实现。账号登录与授权仍是大面积原用例的前置阻塞；数据迁移回退和相同持久性/负载的 CPU、内存验收尚未完成，不能替换现有 MO 容器。

### 2026-11-11 — 降低账号目录启动校验的额外内存

#### Changed

- 用 redb 写事务内临时表检查账号租户 ID 唯一性，校验后在同一事务提交前删表；不再为全部账号在应用堆中建立 `HashSet`。已存在的同名临时表直接拒绝，避免覆盖未知数据。没有新增生产依赖、ABI 或持久格式；启动需要额外写入和可用磁盘，耗时增加，redb 缓存及进程整体内存没有严格上限。详见 [ADR 0016](docs/adr/0016-internal-account-directory.md)。
- 增加只使用新建合成目录的启动实验，记录锁定依赖的旧/新版本交替样本：100 万账号的峰值 RSS 中位数为 52,477,952 → 15,155,200 字节，启动耗时中位数为 947 → 1286 ms；不是与 MO 的同负载性能对比。认证选型补充记录 go-mysql 随机挑战来源及客户端认证切换次数限制。

#### Validation / Limitations

- `make inventory`、`make check` 和 `make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 通过。15 类目录损坏、两个校验阶段各一次故障注入和 SIGKILL 后重启通过；旧 v8 内核实验程序与新程序交替打开同一合成库。默认忽略的 Go 浮点 oracle、v7/v8 旧读取器门禁本阶段未单独运行，租户夹具由 Go 集成测试运行。
- 开发期间账号目录测试先因将 redb `Result` 当作普通值、后因测试缺少 `TableHandle` 导入而无法编译，修正后通过。实验初次共享 Cargo 输出目录时发现同名基线产物可能覆盖候选；随后将构建产物分离并按锁定依赖重测，结果记录在[实验报告](experiments/results/2026-11-11-account-open-macos-arm64.json)。
- 四个 MO 原始范围全部返回 1：账号 0/9/0/0、连接 0/1/0/52、SQL PREPARE 70/313/0/125、自动提交 202/80/0/0（通过/不一致/忽略/异常），各有一个预备/清理错误；成功文件与上一阶段逐字节相同。连接/租户失败造成的后续异常不能计为独立 SQL 缺陷；其他范围、向量和全套未跑，见[原始回归](docs/mo-regression.md#账号启动校验阶段复测)。
- 磁盘满、断电、Linux 及实际负载资源比较未验证。账号 SQL、登录与权限、迁移回退和完整 MO 能力仍未完成，不能替换现有 MO 容器。

### 2026-11-11 — 限制预处理长参数的累计数据

#### Fixed / Changed

- 在协议库累计 `COM_STMT_SEND_LONG_DATA` 之前按语句计费：单语句最多 64 KiB，单连接最多 32 个语句；非法语句 ID 也保守计费。成功执行、重置和关闭释放对应预算，执行失败保留预算；超限连接提前关闭。正常分片仍可写入并读回。该限额与现有内核请求上限关联，是暂时的兼容限制，不代表严格的进程内存上限；MO 的包大小配置和错误行为仍须对齐。没有更改 ABI、存储格式或生产依赖。

#### Validation / Limitations

- 真实连接在旧版基线上复现跨命令超额累计；修复后的五个长参数生命周期测试、分片和流水线测试通过 race 检查。开发时测试先后因错误的变量遮蔽和重构后的未声明变量失败，修正后通过。`make inventory` 和 `make check` 通过；完整检查首次误将保留在 `target` 的旧版基线纳入 Go 测试而失败，移出扫描范围后通过。Rust 的旧读取器和 Go 浮点对照本阶段未单独运行，租户夹具由 Go 集成测试运行。
- 四个 MO 原始范围全部返回 1：账号 0/9/0/0、连接 0/1/0/52、SQL PREPARE 70/313/0/125、自动提交 202/80/0/0（通过/不一致/忽略/异常），各有一个预备/清理错误；成功文件与上一阶段逐字节相同。连接/租户阻塞导致的后续异常单列；其他范围、向量及全套未运行，见[原始回归](docs/mo-regression.md#预处理长参数预算阶段复测)。
- 未验证 Linux CI、TLS、压缩、严格进程内存上限及同负载 CPU/RSS；账号登录、权限、迁移与回退和完整 MO 能力仍未完成，不能替换现有 MO 容器。

### 2026-11-11 — 在协议库分配前限制包头

#### Fixed / Changed

- Go 网关先检查未经压缩的 MySQL 帧声明长度，再交给 go-mysql 分配包体，阻止仅发送四字节包头就绕过现有每命令 128 KiB 读取限额。已有正常分片、流水线、握手、查询和预处理仍通过相关测试；超限连接会更早关闭。每连接新增 4 KiB 缓冲，没有引入生产依赖或更改 ABI、存储格式。该固定上限及错误行为尚未对齐 MO 动态 `max_allowed_packet`，见 [ADR 0017](docs/adr/0017-mysql-packet-budget.md)。
- 增加独立 Vitess 长参数和超大声明包头实验：3 个 64 KiB 分片在执行时累计为 192 KiB；声明 8 MiB 而不发送包体时，尽管 socket 读取预算 128 KiB，堆增长至少 4 MiB。现有 go-mysql 源码有同类跨命令参数累计路径，仍待处理；没有切换生产协议库。

#### Validation / Limitations

- 修改前真实网关测试的认证前和认证后超大包头均等待包体而失败；修改后两者立即拒绝。分片、空帧、流水线及真实 MySQL 客户端事务和预处理通过；`make check`、`make inventory` 和 `make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 通过。首次修改后的握手测试错误地假设不会先发送错误包，按实际协议允许错误包后通过。Rust 默认忽略旧读取器和 Go 浮点对照，租户夹具由 Go 集成测试运行；本阶段未单独重跑前两者。
- 四个原始范围全部返回 1：账号为 0/9/0/0、连接为 0/1/0/52、SQL PREPARE 为 70/313/0/125、自动提交为 202/80/0/0（通过/不一致/忽略/异常），均有一个预备/清理错误；各自成功文件与上一轮逐字节一致。账号连接失败阻塞的后续异常不可计作独立缺陷；其他范围及全套未跑，见[原始回归](docs/mo-regression.md#包头资源边界阶段复测)。
- 多次 `COM_STMT_SEND_LONG_DATA` 的累计内存仍未受预算控制；未验证 TLS、压缩、Linux、真实负载 CPU/RSS 和 MO 同等包大小/错误语义。账号登录、权限和全功能迁移均未完成，不能替换现有 MO 容器。

### 2026-11-11 — 原子持久化内部账号目录

#### Added / Changed

- 在 Rust 内部将账号名、初始管理员的 20 字节认证摘要、非零租户标记、初始数据库、单调分配的 ID 和 v8 格式门禁放在一个 redb 立即持久事务中；重名、内部空间 ID 冲突、回滚和重启均有覆盖。账号目录与租户空间一致性在启动时校验，损坏直接拒绝，不静默修补。老版本不会误读 v8，系统单身份使用时不会因本改动升级格式。详见 [ADR 0016](docs/adr/0016-internal-account-directory.md)。
- 摘要只供受信任内部接口读写，不输出或记录；没有新增生产依赖、公开 ABI、SQL 或网络入口。SHA-1 是传统协议兼容格式，不保护离线读取/猜解；内部名称规则不代表已验证 MO 的外部大小写或归一化语义。

#### Validation / Limitations

- `make check` 和 `make inventory` 通过；实际覆盖 4 个提交前故障注入点、5 个强杀点、12 类元数据损坏、并发创建及隔离，单独运行的真实 v7 二进制拒绝 v8 测试通过。默认忽略的租户夹具由 Go 集成测试运行；v8 旧读取器单独运行，v7 旧读取器和 Go 浮点 oracle 本阶段未重跑。启动校验的内存随账号数增长，公开创建前需解决并验证预算。
- 开发中首次 `cargo check --locked -p mors-kernel` 因缺少 redb 的 `ReadableTableMetadata` 导入失败，首次格式检查因新增代码未格式化失败；修复后以上检查均通过。
- 原始账号、连接、密码与自动提交四个范围全部返回 1，依次为 0/9/0/0、0/1/0/52、0/10/0/140、202/80/0/0（通过/不一致/上游忽略/异常），各有 1 个预备/清理错误；成功文件与上一轮相同。连接/租户失败导致的后续异常单列，不能当独立 SQL 缺陷；其余范围和全套未跑。见[原始回归](docs/mo-regression.md#内部账号目录阶段复测)。
- 客户端创建账号、摘要挑战认证、角色/权限、账号修改/删除及撤销仍未实现；没有真实数据迁移/回退或同负载 CPU/RSS 测试。现有 MO 容器和数据未改动，不能替换。

### 2026-11-11 — 认证后选择初始数据库

#### Fixed

- 升级 go-mysql 到 v1.16.0，复用认证成功钩子，把握手请求的初始数据库查找推迟到密码验证之后、成功包之前；错误口令不再通过 1045/1049 区分库是否存在，认证成功后缺库仍返回 1049。`COM_INIT_DB` 保持已认证会话的正常行为。显式保留 `mysql_native_password`，并转换该版本预处理的 `TypedBytes`，避免改变内核参数接口。见 [ADR 0015](docs/adr/0015-authenticated-initial-database.md)。
- 更新 `go.mod`/`go.sum` 的协议库及其间接依赖，新增 Apache-2.0 的 `go-semver`；其他更新项见版本锁文件。该升级不增加持久凭证、TLS、多账号或授权功能；发布包仍需完整传递依赖许可证和 notice。

#### Validation / Limitations

- 隔离实验首次 `go test -race` 因缺少新依赖校验和失败；执行 `go mod tidy` 后，默认认证插件变化导致旧客户端握手 panic，显式指定原插件后又有 8 项预处理测试因 `TypedBytes` 类型变化失败；适配后真实驱动的网关 race 测试通过。正式实现的 `go mod verify` 和网关 `go test -race -count=1 ./internal/gateway` 通过，覆盖错误口令、正确口令、初始库、认证后切库及后续正常连接。先后两个隔离候选可执行文件的大小分别为 18,901,218 和 19,308,706 字节，这不是 CPU/RSS 测量。
- `make check` 和 `make inventory` 通过；Rust 默认忽略旧读取器兼容测试、Go 浮点 oracle 和由 Go 集成测试主动调用的租户夹具。旧读取器在前一阶段单独通过，本阶段没有重跑；Go 浮点 oracle 本阶段未跑。Linux CI 与同负载资源测试未执行。
- 固定 MO 原始测试器的账号、连接、自动提交、向量、密码策略、SQL PREPARE 六个范围均返回 1；依次为 0/9/0/0、0/1/0/52、202/80/0/0、352/620/2/0、0/10/0/140、70/313/0/125（通过/不一致/上游忽略/异常），预备/清理错误依次为 1/1/1/5/1/1。前四组通过文件与上一阶段逐字节相同；后两组上一阶段未单独复跑。连接失败造成的后续异常不能当成独立 SQL 缺陷；未跑其他范围和全套。见[原始回归](docs/mo-regression.md#认证握手阶段复测)。
- 账号/用户创建、持久摘要认证、租户登录及权限仍缺失，未知用户错误码是否对齐 MO 未验证；持久数据迁移/回退和相同负载 CPU/RSS 对照仍未验证。不能替换现有 MO 容器。

### 2026-11-11 — 受信任的跨语言租户会话

#### Added / Changed

- 原生接口增加 `tenant_session_open`，只允许受信任的 Go 内部调用为已存在的非零空间创建绑定会话；客户端仍无法通过 SQL 或网络指定空间。Go 会检查 ABI minor，版本由 3.0 升为 3.1；C 布局、能力位、持久格式和生产依赖不变，不提供单独的空间创建 ABI。账号身份必须在未来的认证和持久目录中可信绑定，不能把客户端输入直接传作 ID。详见 [ADR 0014](docs/adr/0014-tenant-storage-isolation.md) 和[原生契约](docs/native-api.md)。
- bridge 读取租户元数据时不持全局句柄锁，读取后再次确认引擎仍公开；已登记会话保持原有引擎保活、取消和关闭回滚规则。新增 Go→C→Rust 真正的多空间同名表隔离、拒绝其他空间切库、未提交回滚、父子生命周期和重启测试，以及并发创建会话/关闭引擎测试。测试专用 Rust fixture 创建内部空间，不进入发布 ABI。

#### Validation / Limitations

- `make inventory` 和 `make check` 通过，包含 Rust 检查、Go race、现有真实客户端和恢复测试；Go 集成测试实际调用了默认忽略的 Rust 专用 fixture。旧读取器拒绝 v7 的独立测试、Go 数值对照默认忽略，本阶段未重跑；前者上一阶段已单独通过。实际 3.0 Go/3.1 Rust 与 3.1 Go/3.0 Rust 交叉链接时，系统会话 `SELECT 1` 均成功，后一组合的新租户接口按 minor 门禁拒绝；不推定所有混用场景兼容。
- 原始账号大小写用例 0 通过/9 不一致/0 忽略/0 异常，`database/config_1.sql` 为 0/1/0/52，事务用例为 202/80/0/0，向量用例为 352/620/2/0。四条回归命令均返回 1，预备/清理错误依次为 1/1/1/5，成功文件与上一轮逐字节一致。账号创建与新身份连接仍阻塞后续原始用例；其他原始用例及 72 领域全套未复跑。见[原始回归](docs/mo-regression.md#租户会话-abi-阶段复测)。
- 现有网关仍使用单一系统身份；账号持久目录、认证、用户角色与权限、撤销和租户网络隔离均未完成；不能替换现有 MO 容器。Linux CI 和同负载 CPU/内存比较未验证。

### 2026-11-10 — 认证接口长度边界实验

- 真实握手复现 Vitess v0.22.4 静态摘要认证处理 1 字节响应时 panic 后断连、21 字节且前 20 字节有效时接受；后者需要有效凭证。增加[可重现的实验](experiments/README.md#7-使用密码摘要进行-mysql-认证的最小实验)，并在实验 `HashStorage` 边界校验固定长度：0/1/19/21/255 字节均返回 1045、有效 20 字节成功，随后正常登录仍成功。生产网关、依赖及账号能力未改变。
- `go run -race -mod=readonly .`、`make check`、`make inventory` 和 `make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 通过；首次加入空响应时未处理服务端认证切换，实验命令返回 1，修正后通过。静态认证器复现命令会按预期输出捕获的 panic。需要后续验证凭证持久化、权限、会话生命周期、预处理与资源边界，才能决定生产协议接入。

### 2026-11-10 — 租户存储隔离基础与全功能缺口

#### Added / Changed

- 对照现有矩阵、路线图和固定版本 MO 原始 case/result，增加[全功能缺口账本](docs/full-capability-gaps.md)，列出对外影响、阻塞/可并行关系、候选组件、真实源码位置和取舍；连接/租户阻塞单列，不能将未执行结果冒充独立 SQL 缺陷。
- Rust 内核会话绑定内部数字命名空间；数据库、目录、行读写、数据库/表删除与隐式行 ID 都在存储边界隔离，自增复用全局唯一持久对象 ID。系统空间保留已有键；这只是账号功能的前置基础，尚未接入 Go/ABI，客户端仍不能创建账号或切换租户。
- 首次创建非系统空间时，在同一 redb 立即持久事务中写入空间标记、默认数据库和最低读取版本 v7，v1–v6 仍可读取，旧二进制拒绝 v7。启动时拒绝缺失/损坏的 v7 租户元数据；没有自动降级工具。说明见 [ADR 0014](docs/adr/0014-tenant-storage-isolation.md)、[能力矩阵](docs/compatibility.md)及[目录职责](docs/code-layout.md)。生产依赖和 C ABI 未变。
- 增加独立 Go 模块中的 [Vitess 认证握手实验](experiments/README.md#7-使用密码摘要进行-mysql-认证的最小实验)，真实驱动验证双重 SHA-1 摘要与两种身份；它没有接入生产网关，不代表协议库选型已经完成。实验依赖独立锁定，不进入生产构建。

#### Validation / Limitations

- `make check`、`make inventory`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 均通过；默认测试忽略需要旧二进制的 v7 门禁用例和既有 Go 浮点数值对照，前者以保存的上一版真实二进制单独运行并通过，后者本轮未运行。租户测试覆盖同名库表、点查/扫描、无主键、DDL/DML、自增、事务隔离、回滚、重启、冲突、损坏元数据；3 个初始化故障注入点及 4 个提交前后进程强杀点均通过。
- 四条固定 MO 原始 case 回归命令全部返回 1：账号大小写为 0 通过/9 不一致/0 忽略/0 异常；`database/config_1.sql` 为 0/1/0/52，账号创建失败及后续连接错误仍阻断测试；事务用例为 202/80/0/0，向量用例为 352/620/2/0。预备/清理错误依次 1/1/1/5；事务和向量通过文件与上一版逐字节相同。详情及逐项摘要见[原始回归记录](docs/mo-regression.md#租户存储空间阶段复测)。其他领域和 72 领域全套本轮未执行。
- 原生格式 v7 一旦创建其他空间不能被旧版读取；启用自增后主库和 sidecar 必须整体保留。账号目录、认证绑定、权限/撤权及生命周期、多租户资源隔离、ANN、完整 MO 能力、迁移/回退和同负载 CPU/内存对照仍未完成，不能替换现有 MO 容器。

### 2026-11-10 — FLOAT 与向量混合查询子集

#### Added / Changed

- Rust 内核支持 `FLOAT` 列、binary32 存储精度、NULL、负零、比较、加减乘和现有向量标量运算；按已验证参考路径处理数值溢出以及字符串数字前缀和钳位。Go 为文本与预处理结果生成 FLOAT 元数据及不同 wire 编码，修正 DOUBLE 的结果字段。没有新增依赖。
- 创建 FLOAT 表时在同一 redb 事务把最低读取版本提升到 v6，不降级；v1–v5 仍可读取，旧版无法读取 v6。原生接口增加 `float32` 列类型，ABI 主版本由 2 升至 3，Go 与 Rust 必须一起更新；C 布局、值标签和所有权规则不变。
- 新增 Rust/Go、真实 JDBC、格式及 ABI 门禁和 SQL 强杀恢复验证；更新 [ADR](docs/adr/0013-scalar-float.md)、[能力矩阵](docs/compatibility.md)、[原始用例记录](docs/mo-regression.md)、[差分证据](compatibility/results/2026-11-10-scalar-float-macos-arm64.json)和代码清单。

#### Validation / Limitations

- `make check` 通过，包含 Rust fmt/Clippy/测试、Go race/vet、真实驱动及提交前后强杀恢复；旧版二进制拒绝 v6、新版重启保留数据，ABI 2 Go/3 Rust 和 3 Go/2 Rust 实际交叉链接双向拒绝。将临时旧 Go 源文件改为非 `.go` 后重跑，避免其被 `go test ./...` 当作项目包。
- 独立 MO 4.2.8/JDBC 43 步从 3 步完全一致增至 37 步；剩余建库影响行数及 INT 字段 metadata。参考镜像与固定源码是否同版 Unverified。六组 MO 原始用例中 vector 335→352/974，按文件和完整 SQL 多重集新增 17、丢失 0；array 795/1272、auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变。
- 六组既有向量探针的本地 smoke 通过，与已保存参考结果比较时，切片探针因 DOUBLE metadata 修正从 77/83 增至 78/83，其余五组输出不变；本次没有重新启动参考实例执行这些旧探针。
- 六条 `scripts/mo_regression.py` 仍均返回 1，不一致依次为 array 477、vector 620、自增 275、autocommit 80、varchar 78、show 116；忽略 0/2/0/0/0/0，测试器预备/清理错误 1/5/1/1/1/1，未重跑 72 领域。首次窄 Rust 测试误以为显式事务支持 DDL、Go 测试误判驱动的 float32 扫描结果、ABI 探针参数顺序和回归命令 `--quiet` 参数错误，修正后重跑通过相应检查。
- 最终二进制 SHA-256：`1adb6f81f767b2df4f694e968bee9a451430f55b9cf0f8c60c84791557ba6537`。`FLOAT(n)`/`REAL`、NaN/Inf、完整隐式转换及错误、标量除法、ANN、完整 SQL/事务/权限、数据迁移/回退、Linux/远端 CI 和 CPU/内存收益仍未对齐或未验证，不能替换 MO 容器。

### 2026-11-10 — 向量十六进制浮点文本

#### Added / Changed

- Rust 向量文本入口支持有限的十六进制 f32/f64 元素，按目标精度舍入，并校验 MO 使用的 Go 语法、下划线和极大指数。已有 4096 维及有限值限制不变。SQL、向量运算、写入及参数复用同一入口，ABI、磁盘格式和事务协议不变。
- 新增固定版本的纯 Rust `fhex` 2.0.2 运行时依赖（Apache-2.0，无运行时传递依赖），用现有 65,536 字节请求限制约束输入；转换没有额外主动取消点，长输入取消延迟未单测。同步 [ADR](docs/adr/0012-vector-literal-errors.md)、[兼容矩阵](docs/compatibility.md)、代码清单与[差分证据](compatibility/results/2026-11-10-vector-hex-macos-arm64.json)。

#### Validation / Limitations

- `make check` 与 `make inventory` 通过；额外显式运行 Go 数值基准，100,036 个固定种子输入的 f32/f64 位表示或拒绝结果一致，覆盖舍入、次正规数、长尾数、极大指数及非法语法。该抽样不是穷举；数值测试需 Go，默认被日常 Rust 测试忽略。
- 一次性 MO 4.2.8 与 mors 由 Connector/J 8.0.15 执行 67 步，完全一致从 25 增至 65；剩余建库影响行数及预处理错误码。此前 77 步文本探针对已保存 MO 参考从 69 增至 71；算术、指标、abs/sqrt、切片探针结果不变。参考镜像与固定源码是否同版 Unverified。
- 固定原始用例：array 795/1272、vector 335/974、auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189，按文件和完整 SQL 多重集均无新增或丢失。六条 `scripts/mo_regression.py` 均返回 1，分别仍有 477/637/275/80/78/116 条不一致，忽略 0/2/0/0/0/0，测试器预备/清理错误 1/5/1/1/1/1；未重跑全套 72 领域。
- 首次 `cargo fmt --all -- --check` 发现新测试未格式化，格式化后通过；首次 `make check` 在 Clippy 报测试模块之后仍有代码，移动测试模块后通过。排除了临时数值实验目录误入 `go test ./...`，随后重新通过完整检查。实验使用隔离临时服务及合成数据。
- 最终二进制 SHA-256：`cabb4a21acb06997c402a23859c8d7e4928120575e11d0828c359f967e0b13ad`。NaN/Inf、预处理错误码、完整 SQL/事务/权限、ANN、数据迁移/回退、Linux/远端 CI 和 CPU/内存收益仍未对齐或未验证，不能替换 MO 容器。

### 2026-11-10 — 向量文本解析与错误对齐

#### Added / Changed

- Rust 向量文本从 JSON 数组解析改为按目标 f32/f64 精度逐项转换，支持已验证的正号、前导零、小数点、数字间下划线及 ASCII 空格。类型化空向量仍可用，文本空数组仍报错；4096 维与有限值限制不变。
- 按隔离 MO 实测区分格式错误、非法元素和列/CAST 声明维度不符；错误码、SQLSTATE 和消息均有可见变化。L2 距离维度不符也采用单独验证过的错误。失败语句不应修改行或覆盖事务先前写入。
- 新增 Rust、真实 MySQL 驱动和独立 MO/JDBC 差分测试；记录 [ADR](docs/adr/0012-vector-literal-errors.md)、[可移植证据](compatibility/results/2026-11-10-vector-literal-macos-arm64.json)、能力矩阵和代码职责。ABI 仍为 2.0，持久编码、读取版本、C 布局和依赖不变。

#### Validation / Limitations

- `make check` 通过：6 个 Python 测试、Rust fmt/Clippy、3 个单元及 33 个 SQL 集成测试、Go race/vet、真实客户端和 SQL 强杀恢复。新增测试覆盖 f32/f64 转换、异常文本及维度、预处理参数、失败语句和事务回滚。
- 独立 MO 4.2.8 与 mors 的 Connector/J 8.0.15 执行 77 步，完全一致从 14 增至 69；余下 8 步为建库影响行数、f32/f64 的 NaN/Inf/十六进制文本及预处理错误包装。参考镜像与固定源码是否同版 Unverified。此前算术、指标、切片探针分别减少 1、1、5 处差异，abs/sqrt 结果不变。
- 固定原始用例及官方测试器：array 789→795/1272、vector 322→335/974；auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变。完整 SQL 多重集新增 19、丢失 0。六条 `scripts/mo_regression.py` 均返回 1，依次不一致 477/637/275/80/78/116，忽略 0/2/0/0/0/0；测试器预备/清理错误 1/5/1/1/1/1，包含 `DROP ACCOUNT` 和 `mo_ctl`。未重跑全套 72 领域。
- `go-mysql` v1.13.0 的预处理执行路径包装内核错误，协议响应只识别直接的 `*mysql.MyError`，因此已验证样例返回 1105 而非 20301；尚未修复。MO 接受 NaN/Inf 和十六进制浮点文本，该轮实现仍拒绝；完整向量、SQL/事务/权限、ANN、数据迁移/回退、Linux/远端 CI 和 CPU/内存收益未验证，不能替换 MO 容器。实验仅使用随机命名、无挂载的临时参考实例及合成数据。
- 最终二进制 SHA-256：`90535d201a01709c220c2256f6777145606c99c58e1513422f83c9517700ddd0`。

### 2026-11-10 — 向量切片、空值和读取版本门禁

#### Added / Changed

- Rust 增加 `subvector` 已验证子集：1 起始正索引、尾部负索引、可选长度、越界/非正长度空向量、NULL、f32/f64 精度、嵌套与数值参数；空向量可参与现有算术、指标和真实 MySQL 文本/预处理结果。修正空向量求和及 L2 距离的正零。
- 按隔离 MO 实测区分字面量和类型化向量写入：字面量继续校验列维度，类型化结果可写入不同长度或空向量，保留列的 f32/f64 精度。写入长度与列声明不同的值时，在相同 redb 事务将最低读取版本提升到 v5；失败或回滚不升级、提交后不降级。无新增依赖，已有自增 sidecar 身份规则不变。
- 空向量跨 Rust/Go 的行为与旧接口不兼容，原生 ABI 从 1.8 升至 2.0，双方不得混用；C 布局和释放规则不变。旧版无法打开升级为 v5 的数据目录；无自动降级工具。
- 新增 Rust/Go、强杀恢复、独立 MO/JDBC 和新旧二进制读取门禁实验，记录 [ADR](docs/adr/0011-vector-slice.md)、[差分证据](compatibility/results/2026-11-10-vector-slice-macos-arm64.json)、能力矩阵及代码职责。

#### Validation / Limitations

- `make check` 通过：6 个 Python 测试、Rust fmt/Clippy、3 个单元及 31 个 SQL 集成测试、Go race/vet、真实客户端与进程强杀恢复。覆盖不同起点/长度、NULL、精度、空结果、参数、类型化写入、失败批次、回滚、重启及提交前后强杀。隔离临时 Go 包实际交叉链接验证：P0 Go 代码拒绝 Rust ABI 2.0，当前 Go 代码拒绝本地留存的 Rust ABI 1.2；未取得上轮完整 ABI 1.8 archive，故没有验证该版本的实际交叉链接。
- 独立 MO 4.2.8 与 mors 的 Connector/J 8.0.15 运行 83 步，完全一致从 4 增至 72；剩余 11 步包含建库/UPDATE 影响行数、非法字面量错误、INT 和距离字段 metadata。旧二进制实际拒绝 v5，当前二进制重新打开并读出短向量及空向量；此前 83 步算术、58 步 abs/sqrt、34 步指标对照均无变化。镜像与固定源码是否同版 Unverified。
- 固定原始用例及官方测试器：array 773→789/1272、vector 291→322/974；auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变。按完整 SQL 多重集新增 47、丢失 0。六条 `scripts/mo_regression.py` 均返回 1，依次不一致 483/650/275/80/78/116，忽略 0/2/0/0/0/0；测试器预备/清理错误 1/5/1/1/1/1，包含 `DROP ACCOUNT` 和 `mo_ctl`。未重跑全套 72 领域。
- 首次 `make check` 发现旧测试仍要求拒绝长度不同的类型化写入；按 MO 实测改为校验不匹配字面量失败且保留事务先前值后通过。一次回归将 `autocommit` 误写成不存在的 scope，命令返回 1 且未执行用例；改为 `optimistic/autocommit_1.sql` 后已回放。
- 最终二进制 SHA-256：`74116e057a35e81d2fddf252690e69c8069fa285b43fda1d61233ed1af30dfb0`。当前向量上限仍为 4096，非有限数拒绝，部分隐式转换和错误语义未对齐；完整 SQL/事务/权限、ANN、业务迁移/回退、Linux/远端 CI 和资源收益未验证，不能替换 MO 容器。实验仅使用随机命名、无挂载的临时参考实例及合成数据。

### 2026-11-10 — 向量 abs/sqrt 与表达式类型

#### Added / Changed

- Rust 支持类型化 VECF32/VECF64 的逐元素 `abs`、`sqrt` 及嵌套向量表达式；按隔离 MO 实测保留负零，`sqrt` 遇负元素返回整行 NULL、返回 f64 并使用声明维度 65535。字段类型在绑定阶段确定，空结果与 NULL 保持相同元数据。
- 修正 f32/f64 混合向量运算的声明维度：取 f64 操作数的维度；实际元素数仍在运行时校验。直接投影的向量 abs/sqrt 和 CAST 标签按已验证样例输出。
- 新增 Rust 与真实 Go/MySQL 驱动回归、隔离 MO/JDBC 差分、[ADR](docs/adr/0010-vector-unary.md) 和[可移植证据](compatibility/results/2026-11-10-vector-unary-macos-arm64.json)；更新矩阵、回归记录、代码职责及行数清单。ABI 仍为 1.8，无新增依赖、存储格式或 C 布局变化。

#### Validation / Limitations

- `make check` 通过：6 个 Python 测试、Rust fmt/Clippy、3 个单元及 29 个 SQL 集成测试、Go race/vet、真实客户端与既有强杀恢复。覆盖 f32/f64 精度、负零、NULL、空结果、混合精度、参数和嵌套；未单独注入这些函数的 I/O 故障。
- 独立 MO 4.2.8 与 mors 的 Connector/J 8.0.15 运行 58 步，完全一致的步骤从 9 增至 45；余下为 12 个标量重载步骤及建库影响行数。新旧 83 步向量算术探针结果完全相同。参考镜像与固定源码是否同版 Unverified。
- 固定原始用例及官方测试器：array 768→773/1272，vector 291/974、auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变；完整 SQL 多重集新增 5、丢失 0。六条 `scripts/mo_regression.py` 均返回 1，依次不一致 499/681/275/80/78/116，忽略 0/2/0/0/0/0；测试器预备/清理错误 1/5/1/1/1/1，包含 `DROP ACCOUNT` 和 `mo_ctl`。未重跑全套 72 领域。
- 最终二进制 SHA-256：`2d48bec53fe7786bb5ff53f3576d32876ead15ebf9a84c612a07e8765c812f67`。标量 abs/sqrt 未实现；`subvector` 可产生空向量，相关值和存储约束未对齐。完整 SQL/事务/权限、ANN、迁移/回退、真实业务、Linux/远端 CI 与资源收益未验证，当前不能替换 MO 容器。
- 环境只读核对发现 `matrixflow-mo` 在 21:12 至 21:19（Asia/Shanghai）间多次 stop/destroy/create/start，最后一次核对时运行；来源和业务数据状态 Unverified。本次探针使用随机 `mors-auto-probe-*` 容器，代码和执行命令只停止该临时容器，未执行针对 `matrixflow-mo` 的操作。

### 2026-11-10 — 向量算术、比较和客户端类型

#### Added / Changed

- Rust 支持 VECF32/VECF64 逐元素 `+ - * /`、向量与数字的加减乘除、六种比较及向量排序；混合精度、维度检查、NULL、除零、结果溢出和操作数方向按已验证的 MO 行为处理。INSERT 值在求值前进行表达式类型校验，失败不会写入。
- ABI minor 1.7 → 1.8：新增类型化 `vector` 和 `boolean` 列；普通向量列、CAST 和运算结果的 MySQL 字段修正为 VARCHAR，直接向量比较为 TINY，文本与二进制行均按内核 schema 编码；Go 要求 minor≥8，旧 Go 不支持新增类型。C 布局、值标签、能力位、磁盘格式和依赖不变。
- 新增 Rust/Go 真实路径回归、隔离 MO/JDBC 向量算术差分、[ADR](docs/adr/0009-vector-operators.md) 和[可移植证据](compatibility/results/2026-11-10-vector-operators-macos-arm64.json)；参考 pgvector 的向量操作与维度检查设计，但未引入依赖或复制实现。同步能力矩阵、接口契约、目录职责及代码行数清单。

#### Validation / Limitations

- `make check` 通过：6 个 Python 测试、Rust fmt/Clippy、3 个单元及 27 个 SQL 集成测试、Go race/vet、真实客户端与既有强杀恢复。新增测试覆盖参数、空/全 NULL 字段、混合精度、运算方向、失败语句原子性、事务回滚和重启。开发中 `cargo test -p mors-kernel --locked` 因旧测试仍期待向量通用 text 字段失败；按新 ABI 和参考字段更新断言后完整检查通过。
- 隔离的 `matrixorigin/matrixone:4.2.8` 与 mors 的 Connector/J 8.0.15 运行 83 步，81 步结果、错误和字段完全一致；剩余差异为建库影响行数和非法字面量错误。之前的 34 步向量指标探针前后输出完全一致，其 9 个参考差异仍存在；参考镜像与固定源码是否同版 Unverified。
- 固定原始用例与官方测试器：array 707→768/1272，vector 259→291/974，auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变；完整 SQL 多重集新增 93、丢失 0。六条 `scripts/mo_regression.py` 均返回 1，依次不一致 504/681/275/80/78/116，忽略 0/2/0/0/0/0；测试器预备/清理错误 1/5/1/1/1/1，包含 `DROP ACCOUNT` 和 `mo_ctl`。未重跑全套 72 领域。
- 最终二进制 SHA-256：`2224959bf58a69aafc572eaf977a9d43c965ac3b7896fa949d350600ca8e3acd`。非有限向量结果显式拒绝，部分类型组合、错误及预处理初始字段未全面对齐；ANN、完整 SQL/事务/权限、迁移/回退和真实业务未验收，Linux/远端 CI 与 CPU/内存收益未验证。本次实现与探针未主动修改现有 MO 容器或数据，当前不能替换。

### 2026-11-10 — 精确向量指标与归一化

#### Added / Changed

- Rust 内核增加 `summation`、`l1_norm`、`l2_norm`、`inner_product`、`cosine_similarity`、`cosine_distance`、`normalize_l2`；负内积可用于升序检索，支持已实现的过滤、排序、事务和重启。f32/f64 的数值计算及混合类型按已验证的标量路径处理，NULL 传播，坏维度和非有限结果显式报错。
- ABI minor 1.6 → 1.7：新增直接标量指标 `vector_metric` 和归一化 `vector_normalized` 语义字段及维度；Go 按内核类型生成真实 MySQL 字段/文本及二进制结果，Go 现在要求 minor≥7。C 布局、值标签、能力位、磁盘格式和依赖不变；旧 Go 不支持新增 kind。
- 新增复用隔离服务生命周期的 JDBC 向量差分工具、Rust 和 Go 端到端测试、[ADR](docs/adr/0008-vector-metrics.md) 与[完整可移植证据](compatibility/results/2026-11-10-vector-metrics-macos-arm64.json)；同步能力矩阵、原生契约、目录职责及行数清单。

#### Validation / Limitations

- `make check` 通过：Python 回归测试、Rust fmt/Clippy、3 个单元和 24 个 SQL 集成测试、Go race/vet、真实客户端与既有强杀恢复。独立向量探针有 34 步，参考 MO 与本实现 25 步完全一致；归一化的数值及文本/预处理返回字段覆盖 f32/f64、零、NULL、字面量及嵌套。另执行原自动提交探针 99 步 smoke 通过，验证共用隔离实例接口没有退化。
- 固定原始用例和参考工具：array 684→707/1272，vector 205→259/974，auto_increment 332/607、autocommit 202/282、varchar 35/113、show 73/189 不变；完整 SQL 多重集比较新增 77、丢失 0。六条 `scripts/mo_regression.py` 均返回 1，依次不一致 565/713/275/80/78/116，忽略 0/2/0/0/0/0；测试器预备/清理错误 1/5/1/1/1/1，包含 `DROP ACCOUNT` 及 `mo_ctl`。未重跑全套 72 领域。
- 首轮归一化差分发现数值一致但 wire type 误发为 253，修成参考类型 15 后重跑；初次上游路径查询和一次补丁应用因路径/上下文不匹配失败，核实后修正。MO 标量与无 NULL 批处理的余弦舍入、零向量行为不同，本轮实现标量路径；非法字面量错误、建库影响行数和整数字段仍不同，不能声明这些路径完全兼容。
- 最终二进制 SHA-256：`6315047dbb18e101fdbf7aec9db1f64c96d6fd04c0b7a10d92800249cb0a18d3`。镜像 `matrixorigin/matrixone:4.2.8` 与固定源码是否同版 Unverified；完整 SQL/向量与 ANN、权限、多写者、业务迁移、Linux/远端 CI 及 CPU/内存收益仍未验证。现有 MO 容器及数据未修改，当前不能替换。

### 2026-11-10 — 会话自动提交与 JDBC 事务

#### Added / Changed

- Rust 会话持有自动提交状态：关闭后支持隐式事务、提交/回滚和重复 `BEGIN`，重复设置自动提交先提交已有事务；连接关闭回滚。部分建表及删库支持在自动提交关闭的事务中回滚。
- 事务内删库先按总计 16 MiB/10 万记录上限收集全部删除键并检查取消，再应用删除，避免失败后部分修改事务；取消和存储致命错误沿已有路径处理。当前库删除后 `DATABASE()` 为空字符串，回滚不恢复会话选库，按隔离 MO 实例行为实现。
- Go 将 Rust 返回的自动提交与事务状态写入协议标志；对直接查询的自动提交及只读状态变量输出参考实例的文本/预处理结果字段。补齐默认 Connector/J 读取的 `transaction_read_only`/`tx_read_only`；其写入及只读事务未实现。
- ABI minor 1.5 → 1.6：新增 `reply.autocommit` 与 `system_bool` 语义列类型，当前 Go 要求 minor≥6；C 布局、值标签、磁盘格式和能力位不变，无新增依赖。更新 ADR、原生契约、能力矩阵、路线图、代码职责、原始回归及[可移植证据](compatibility/results/2026-11-10-autocommit-macos-arm64.json)。

#### Validation / Limitations

- `make check` 通过：6 个 Python 测试、Rust fmt/Clippy、3 个单元及 21 个 SQL 集成测试、Go race/vet、真实客户端和已有 SQL/native 强杀恢复。新增测试覆盖跨连接隔离、重复设置、失败赋值、事务 DDL、断连、重启以及超过删库预算时先前数据和待提交写入不被部分删除。
- 隔离 `matrixorigin/matrixone:4.2.8` 实例与 mors 使用 Connector/J 8.0.15 运行 99 步；保持默认会话状态选项，另设 UTC 和 `useServerPrepStmts=true`，连接、setAutoCommit/commit/rollback 和事务可见性断言通过。仍有 29 个步骤存在差异，其中 21 个含元数据差异，重复步骤不等于独立问题；完整数据见证据。参考容器无挂载、随机 loopback 端口、2 GiB/1 CPU，使用合成数据并在结束后移除；现有 MO 容器未改动。镜像与固定源码提交是否同版仍 Unverified。
- 六组原始用例前后：autocommit 151→202/282、array 684→684/1272、vector 203→205/974、auto_increment 332→332/607、varchar 35→35/113、show 70→73/189；按文件和完整 SQL 多重集比较新增 56、丢失 0。六条 `scripts/mo_regression.py` 命令均返回 1：仍分别有 80/588/767/275/78/116 条不一致，忽略 0/0/2/0/0/0，测试器预备/清理错误 1/1/5/1/1/1，包含不支持的 `DROP ACCOUNT`。未重跑全套 72 领域。
- 初次参考容器实验在 Docker 映射端口后、SQL 服务就绪前连接，EOF 退出；已改为 SQL 握手就绪后重跑。一次误用 `--scope show` 因路径不存在返回 1、未执行用例，改为 `dml/show/show.test` 后完成回放。
- 关闭自动提交后的 SELECT/USE 也占用唯一写者，其他写者收到 1205；不具备 MO 多写者和完整隔离。多项/全局/预处理 SET 尚不支持，重复 `SET autocommit=0` 的即时 OK 标志仍有差异；自动提交开启时显式事务内 DDL 仍拒绝。删库总预算相比原逐表预算更严格，超过时返回资源错误。建删库影响行数、INT/BIGINT metadata 和部分错误仍不同。
- 最终二进制 SHA-256：`c4bc7d8f23baf8cf722ca5ac9af149a004f8b047ad138a2c9c7c6d5277f79fb2`。本轮未注入删库扫描过程中的取消；完整 SQL/向量及 ANN、租户/权限、业务迁移、Linux/远端 CI、额外 I/O 故障注入和 CPU/内存收益尚未验证，当前不能替换 MO 容器。

### 2026-11-10 — 参考 MO 目录字段与重复键差分

#### Changed / Fixed

- 在无挂载、随机 loopback 端口、合成数据的独立 4.2.8 实例上，使用 Connector/J 8.0.15 和原始 MySQL 字段对照；上限 2 GiB/1 CPU，实例结束后移除，既有容器及数据未改动。
- `DESC`、`SHOW [FULL] COLUMNS/FIELDS`、`SHOW CREATE TABLE` 的指定样例普通/二进制执行字段与参考一致；按参考行为拒绝对 DESC/DESCRIBE/EXPLAIN table 的服务端 prepare，使 JDBC 可回退文本执行。准备失败的错误文本仍有差异。
- 单列整数主键冲突返回具体冲突值与列名；已存在键、批内重复、负数和 i64 边界测试保持 1062/23000 与语句原子性。VARCHAR 字段 charset 由 46 修正为参考的 33，长度和内部 Unicode 值不变；真实 JDBC 验证中文/emoji 字面量、预处理参数及文本/二进制读取。
- ABI minor 1.4 → 1.5，新增目录字段语义 kind，Go 要求 minor≥5，能力位仍为 31。C 布局、值标签、磁盘格式及事务规则不变；旧 Go 会拒绝未知 kind，旧内核不能与新 Go 混用。无新增依赖。
- 同步 ADR 0006、原生接口、能力矩阵、路线图、原始回归与 [可移植差分证据](compatibility/results/2026-11-10-catalog-wire-macos-arm64.json)，更新代码文件行数清单。

#### Validation / Limitations

- `make check` 通过：fmt/Clippy、3 个 Rust 单元和 17 个 SQL 集成测试、6 个 Python 测试、Go race/vet、真实客户端及 SQL/native 强杀恢复。隔离参考实例以真实 wire 比较的 71 个结果字段一致，3 个 prepare 错误码/状态一致；错误文本不完全一致。
- 原始用例回归：auto_increment 323→332/607；array 684→684/1272；vector 203→203/974；varchar 35→35/113；show 68→70/189。按文件和完整 SQL 多重集比较，新增 11、丢失 0。五条命令均返回 1，分别仍有 275/588/769/78/119 条不一致，忽略 0/0/2/0/0；工具预备/清理错误 1/1/5/1/1。未重跑全套 72 领域。
- 最终二进制 SHA-256：`90d9449a8ded0790189d579001aac87ed5be14ec594f36d4e7937548d29d791c`。首次默认 JDBC 探针因 `SET autocommit` 未实现失败；使用测试器相同会话参数重跑差分，但默认 JDBC 连接本身仍未修复。参考 MO 的建库影响行数与 INT precision 也与本地不同。
- 开发中一次直接 prepare 探针因 MO 返回 1064 退出，后改为采集错误并完成对照；一次 `cargo test` / `make build` 因漏引 `bad` 编译失败，修正后重跑通过。
- 镜像没有源码 revision 标签，与固定源码提交是否同版仍 Unverified。初始 COM_STMT_PREPARE metadata 是占位，部分 prepared 执行错误会被协议库包装为 1105；标识符大小写、完整 SQL/目录/权限、向量函数及 ANN、业务迁移和资源收益仍未验证，不能替换 MO。

### 2026-11-10 — 目录查询及本地替换阶段安排

#### Added / Changed

- Rust 目录读取新增 `DESC`/`DESCRIBE`/`EXPLAIN table`、无过滤 `SHOW [FULL] COLUMNS` 与 `SHOW CREATE TABLE` 子集；复用会话当前事务视图，返回已有表类型、主键、自增、NULL 和列顺序；未知库/表显式报错。
- SHOW CREATE 按核对的 MO 源码格式构造已支持的表定义；Rust 回归覆盖生成 DDL 重新建表、事务内读取和重启，真实 MySQL 驱动覆盖普通和预处理查询。不增加依赖、不改变 ABI 或磁盘格式。
- 在现有路线图按本地容器替换安排目标基线、客户端/目录、业务 SQL/事务与权限、向量融合、迁移/回退及资源验收。只读确认目标容器使用 4.2.8、linux/arm64 和 digest `sha256:eec6cee1ab0d1ddaa5c81cbc9d79ef6a59ecf13f2b5835631ef3b03ee6822fc6`；镜像无 OCI 源码 revision 标签，与回归源码提交是否同版未验证。
- 同步 ADR、兼容矩阵、代码职责、README、原始回归记录与可移植证据，刷新每文件行数清单。

#### Validation / Limitations

- `make check` 通过：16 个 Rust SQL 集成测试、3 个 Rust 单元测试、6 个 Python 报告测试、fmt/Clippy、Go race/vet、真实驱动及三个 SQL/native 强杀边界。
- 固定原始用例前后：auto_increment 320→323/607，array 683→684/1272，vector 203→203/974，varchar 35→35/113，dml/show/show.test 68→68/189；按文件与完整 SQL 多重集比较无旧成功项丢失。五组均返回 1，分别有 284/588/769/78/121 条不一致，忽略 0/0/2/0/0，异常均 0；工具预备/清理错误 1/1/5/1/1。未重跑全套 72 个领域。
- auto_increment_columns.sql 的首处差异从 SHOW CREATE 推进至重复键错误文本，array.sql 从 DESC 推进至 `SET save_query_result`。show.test 第 236 行的数据值匹配但字段元数据不同：原始结果要求 JDBC CHAR，而当前返回 VARCHAR；MO 当前源码目录将 attname 定义为 VARCHAR，尚需固定参考实例核实，不能仅依据历史结果推断目标行为。
- 首次尝试回放的 `dml/show/show.sql` 不存在，命令返回 1 且未运行 case；改用真实 `dml/show/show.test` 后分别完成新旧二进制回放并如实报告失败。
- 当前目录保存小写标识符，无法还原 MO 原始大小写；过滤/EXTENDED、指定列的 DESC、非 NULL 默认值、索引、视图、完整 metadata 和权限均未对齐。SHOW CREATE 未输出表级自增起始值/当前水位，不是备份或迁移方案。
- 未启动参考 MO 做实时差分，没有业务迁移、故障注入或资源收益结论；现有 MO 容器和数据未改动，仍不可替换。

### 2026-11-10 — VARCHAR、读取门禁及原始回归增量

#### Added / Fixed

- VARCHAR(1..65535) 及无长度默认 65535；Rust 按 Unicode 标量计数，保留中文/emoji/组合字符、空串、尾空格和 NULL，超长返回 1406/22001，INSERT/UPDATE 批次语义失败保持原子性。
- 值复用 Cell::Text，schema 增加 Varchar(n)，Go 只编码类型；ABI 1.4、能力位 31。沿用源码核对的 MO VAR_STRING/u32::MAX 长度元数据路径，空结果及二进制执行保留类型，C 结构/值标签不变；无新增依赖。
- 首次 VARCHAR DDL 与目录同事务将最低读取版本提升至 v4，既有 v1/v2/v3 可读、不重写行，后续向量/自增建表和删表不降级。无自增 v4 不创建序号文件；已有自增身份及文件仍必须匹配，部分/全部身份丢失拒绝。
- 新增独立 VARCHAR Rust/真实驱动验收文件；仅将两组 SQL 测试实际共用的临时引擎 Fixture 放入 common，保留既有测试用例。三个 SQL/native 强杀边界纳入 VARCHAR 值与恢复后的约束。
- 新增 ADR 0005、可移植回归/读取实验证据；同步能力矩阵、原生契约、架构/代码组织、README/路线图和每文件规模清单。

#### Validation / Limitations

- `make check` 通过：15 个 Rust SQL 集成测试、3 个 Rust 单元测试、6 个 Python 报告测试、fmt/Clippy、跨语言构建、Go race/vet、真实驱动及三个 SQL/native 强杀边界。
- 原始 case/result 和工具摘要不变：varchar 12→35/113（+23）、auto_increment 223→320/607（+97）、array 609→683/1272（+74）、vector 203→203/974；文件＋完整 SQL 多重集比较无旧成功项丢失。
- 四组均 failed、命令返回 1；不一致分别 78/287/589/769，忽略 0/0/0/2，异常均 0。预备/清理工具错误分别 1/1/1/5；无漏文件、未执行文件、超时或报告解析异常。未重跑全套 72 领域，不能用历史全套统计代表当前二进制。
- 最终二进制 SHA-256：`cb3ddebb5bc569f99a7034a000a494c969503af1effebcca0f2d2ff3aa6b344d`。独立旧/新服务＋mysql CLI 验证旧 v3 数据读取、v4 升级、向量/序号保留、回滚/重开、超长拒绝、旧版拒绝和删表不降级；无自增 v4 单文件重开通过。仅使用临时目录/随机端口和合成数据，未改现有 MO 或上游用例。
- 原始 VARCHAR 首处差异是混合类型运算；自增列用例的 VARCHAR 建表已匹配，下一处为 SHOW CREATE。VARCHAR(0)、显式字符集/排序规则、长度单位、字符串主键、隐式数字转换、CAST/LIKE/字符串函数及非 NULL 默认值仍有 Gap。MO 部分 cast 错误为 1105，本地超长错误为 1406/22001，错误契约未对齐；初始 prepare metadata 缺口保留。
- 仍缺完整 SQL/类型、向量函数/ANN、租户/权限、业务迁移及资源收益证据。两个自增文件必须一起保留，不能识别同身份旧序号快照回退；未验证短写/满盘/mid-fsync/断电、Linux/远端 CI 或 native sanitizer。当前不能替换本机 MO 容器。

### 2026-11-10 — 自增序号、生成键及原始回归推进

#### Added / Fixed

- signed INT/BIGINT AUTO_INCREMENT，支持多个自增列、默认起始值/表级起始值、VALUES()、省略列、NULL/零值生成，以及显式正负值。按 MO 返回最后一列的最后生成值，非 MySQL 首个值。
- Rust 会话 LAST_INSERT_ID()、OK packet 生成键，覆盖文本/预处理插入和向量列组合；失败语句不更新会话值，回滚不恢复旧值。主键等值定位也使用当前会话上下文，避免 LAST_INSERT_ID() 被错误折叠成零。
- sequences.rs 独立持久序号：按需打开的 redb sidecar（512 KiB cache），序号先自主提交，业务回滚/断连/失败批次/重启/强杀不重发；表对象 ID 不重用，删除/重建不串号，无新增依赖。
- 最低读取格式 v3 与序号文件身份绑定，缺失、错配、未知序号格式或损坏文件拒绝打开；首次成功自增 DDL 才提升主库版本，VECF64 DDL 改为单调升级，防止 v3 被降回 v2。
- ABI 1.3 增加 reply.insert_id、能力 bit 3，当前能力位 15；Go 校验最低版本及全部必需能力。C 布局与所有权协议不变。
- ADR 0004、兼容矩阵、原生契约、架构/目录/README/路线图、原始回归及可移植证据同步更新；每文件行数清单刷新。

#### Validation / Limitations

- 最终 `make check` 通过：13 个 Rust SQL 集成测试、原生契约、6 个报告测试、Rust fmt/Clippy、Go race/vet；真实驱动验证生成键/会话隔离/预处理向量，三个 SQL/native 强杀边界验证序号不重发。
- 原始 case/result 和测试器摘要保持相同：auto_increment 50→223/607（+173）、vector 149→203/974（+54）、array 599→609/1272（+10），按文件＋完整 SQL 多重集比较无旧成功项丢失。三组仍失败（384/769/663 条不一致，忽略 0/2/0，异常均 0）；预备租户清理仍有 1/5/1 条工具错误。命令均返回 1，未重跑全套 72 领域。
- 最终二进制 SHA-256 为 `32e8fd5f95316bb454a6dcc49ba83e1017681577d57d7dee92aa7fdf73ca8d58`。首轮 `445f87cc…` 结果相同，之后补齐源码确认的“负数过滤批内候选空洞”路径及测试，并重新执行完整门禁和三组回归；最终报告不混用中间二进制。
- 真实旧/新服务＋mysql CLI：旧版创建 v2 → 新版保留向量并启用自增 → 回滚消耗序号 → 旧版拒绝 v3 → 新版重启继续发号 → 删表后旧版仍拒绝，通过。仅使用临时端口/目录和合成数据，未改现有 MO 或上游用例。
- 首次基线命令的 LABEL 与预先冻结二进制目录重名，FileExistsError；改用独立 LABEL 后成功完成基线，失败尝试不计 SQL 统计。
- 序号与主库是两个文件，必须整体保留；没有在线备份/复制能力，身份检查不能发现同身份旧快照回退。失败 DDL 可留孤儿序号对象，当前不回收；每批同步提交的成本尚无吞吐/资源收益证据。
- 其他整数类型、更新自增列、NO_AUTO_VALUE_ON_ZERO、超过 parser u32 的表起始值、MO 预分配边界影响的混合批次、完整错误/metadata 尚有 Gap；VARCHAR/日期、完整向量函数/ANN、多租户/权限等仍缺失。
- 未验证短写/满盘/mid-fsync/断电、Linux/远端 CI/native sanitizer 或真实业务迁移。不能替换本机 MO 容器。

### 2026-11-10 — VECF64、向量类型链路与原始回归增量

#### Added / Fixed

- VECF64(1..4096) 持久列、向量 CAST、vector_dims、l2_distance_sq；f64 列/原生参数不经过 f32，混合向量按较宽类型计算，保留 NULL/维度/有限值和溢出检查。
- 向量 MySQL 输出使用元素位宽、最短 fixed notation 与逗号空格，修正此前直接返回 JSON 的格式差异。编码展开后重新检查 4 MiB wire 预算，错误走协议转换。
- ABI 1.2 新增 vector64 值，能力位为 7；Go 校验最低版本和必需能力。C 结构/释放与原有值类型不变。
- 逐位存储回读实验发现默认 JSON 解析损失 2 ULP；kernel/bridge 启用现有 serde_json 的 float_roundtrip，补充固定种子位模式/极值/次正规数/负零和真实 C 请求回归，无新增依赖包。
- 首次 VECF64 DDL 与目录同事务提升最低读取版本到 v2；v1 数据可继续读取、不改写，失败 DDL 不提升，删表/重开不降级，旧 alpha 拒绝打开。
- 更新 ADR、兼容矩阵、接口、目录、README、路线图、原始回归报告及可移植增量证据，刷新每文件行数清单。

#### Validation / Limitations

- `make check` 通过：10 个 Rust SQL 集成测试、原生契约、6 个报告测试、Rust 格式/Clippy、Go race/vet/真实驱动、f32/f64 三边界 SQL 进程强杀恢复；未改动现有 MO 容器或上游 case/result。
- 相同输入/工具下，array 542→599/1272（+57），vector 147→149/974（+2）；成功 SQL 多重集无减少。两组仍失败，分别 673/823 条不一致，忽略 0/2，异常均为 0，预备租户操作仍有错误；本轮未重跑全套 72 领域。
- 真实旧/新二进制 + mysql CLI：旧版写 v1 → 新版读取/写 f64 → 旧版以 unsupported storage format 拒绝 → 新版重开/删表后旧版仍拒绝，通过；这不是通用迁移工具，也没有验证 MO 磁盘格式。
- 新测试首次 `cargo test --locked -p mors-kernel --test local_sql` 因缺少 ReadableDatabase trait 导入编译失败；补齐后通过。之后定向 `f64_vector_elements_roundtrip_bit_exactly_across_storage` 确实发现精度失败；启用 float_roundtrip 后定向及完整门禁通过，最终二进制重新回放 array/vector 原始用例。
- AUTO_INCREMENT、VARCHAR/日期等类型、DESC、向量算术/其他函数、ANN 与租户/权限仍为 Gap；MO 的完整类型推导/浮点舍入和 65535 维上限未对齐。距离累加溢出显式拒绝；没有新增依赖或性能收益声明。
- 未验证满盘、短写、mid-fsync、断电、Linux/远端 CI 或真实业务切换。v2 自有目录不能回退到旧 alpha；本机 MO 仍不可替换。

### 2026-11-10 — MO 原始用例回归与基础兼容修复

#### Added / Fixed

- 固定官方 mo-tester 版本，直接复用 1009 个原始 SQL/test 及结果文件；保留会话、等待、metadata、排序/正则、预期错误及上游 issue/skip 规则。
- 单范围回放和全套分领域隔离运行器，冻结服务二进制、独立临时端口/数据、超时、输入/工具/产物摘要、原始失败明细、文件级第一处差异及可移植 JSON。
- JDBC 初始化所需的 Rust 只读系统变量，明确当前配置；未知变量及未实现 SET 继续报错。
- 原子 DROP DATABASE，删除行及目录；当前库删除后返回无选库状态；内建 default 暂不能删，显式事务内 DDL 继续拒绝。
- 无主键表采用内部行标识，保留重复行、不增加可见主键；覆盖 CRUD、NULL、批次语义失败原子性、回滚、重启追加与强杀恢复。
- 官方测试器唯一比较补丁：列数不等时返回不相等，防止 metadata 越界中止；Java 独立回归验证，没有削弱比较。
- 6 个 Python 报告回归测试；零执行、漏文件、重复文件、汇总不一致、全忽略、异常和超时均不能误报通过。新增 Make 入口、回归记录、来源说明、能力矩阵和每文件规模清单。

#### Validation / Limitations

- 全套 72 个领域/1009 个文件/96,302 条语句：5,544 通过、24,706 不一致、1,179 上游忽略、64,873 异常或未执行，整体失败；649 个文件没有语句比较，不能宣称全量 SQL 已跑通。
- 固定相同输入和工具的 70 个公共领域：无主键表修复使通过数从 4,079 增至 5,541（+1,462），异常和忽略未减少。新版另补两个仅含 test 的目录，避免混用不同分母。
- 向量原始用例 147/974 通过、825 不一致、2 忽略；AUTO_INCREMENT、VECF64、常用类型、完整向量函数/索引仍有明确缺口。
- dataXtest 原始 SQL 从 5/7 到 7/7；预备 DROP ACCOUNT 仍不支持，整体保留 blocked。认证失败后的连接阻塞单列，不能当成独立 SQL 缺陷或通过项。
- 首轮 JDBC/编码配置、官方结果路径替换、空 outfiles、metadata 越界均有实际失败记录并修正；这些失败没有混入正式能力统计。详见 docs/mo-regression.md。
- `make check`、测试器准备/Java metadata 回归通过；进程强杀覆盖新增无主键行及确认提交后的删库恢复。未测短写/满盘/mid-fsync/断电/升级，不作生产耐久性结论。
- 回归使用固定源码的结果文件，未启动参考 MO 做实时差分；没有修改现有 MO 容器、数据或端口。旧磁盘格式不兼容目标不变，仍不可替代本地 MO。

### 2026-11-10 — 本地 SQL/事务/精确向量服务与文件工程标准

#### Added

- `mors serve`：独立 loopback 端口、必需环境密码、单身份 MySQL 接入、8 连接准入、超时和信号关闭。
- Rust SQL 子集：建库/切库/SHOW、整数主键表、CRUD、WHERE/投影/排序/LIMIT、NULL、参数化执行和精确 i64。
- redb 4.5.0 正式本地事务：8 MiB cache、Immediate durability、目录/行/主键同提交、格式 v1、目录独占。
- VECF32 与精确 L2 查询、维度/有限值检查，向量与行统一提交、回滚和恢复。
- ABI 1.1 有界 JSON 请求/整批响应、整数句柄、显式释放、独立取消、会话关闭回滚和父子生命周期。
- Rust SQL、真实 MySQL 驱动、认证拒绝、prepared 二进制结果、并发关闭、SQL/native 三个边界强杀恢复、损坏头/未知格式拒绝测试。
- 独立 mysql CLI 服务实验与原始结果；仅使用合成数据和临时目录/端口。
- `make inventory` 每代码文件物理行数、职责/依赖图与规模复查标准；语言边界和内核直接模块依赖环纳入 `make check`。
- ADR 0003，更新架构、代码组织、原生接口、替代矩阵、README、依赖来源与路线图。

#### Changed / Fixed

- 正式能力位从 0 到 3（本地 SQL/精确向量子集），stage 从 architecture 到 local-alpha；不代表 MO 完整兼容。
- 主键整数等值谓词直接定位 redb；LIMIT 0 校验后返回，避免全表扫描/表达式求值。
- 先完整校验有界写集合再应用，重复键等语义失败不留半条语句；存储失败停用引擎，commit 错误标记结果未知。
- 真实参数引号/反斜杠测试首次失败：原实现绑定后重新解析 canonical SQL 会误拒绝参数。改为先检查 AST 形状、后绑定，测试通过；文本不作为 SQL 重新执行。
- 修正协议库处理 QUIT/read error 后已清空连接造成的重复关闭 panic；保留畸形协议隔离。
- Clippy 首轮因 6 处可合并分支失败，按诊断修正后通过。
- Rust archive/ABI 头文件摘要纳入 cgo 编译缓存键，防止 Go 缓存复用旧原生内核；测试禁用结果缓存，不清空用户全局构建缓存。
- 按用户更新的工程规则，行数/文件数/diff 仅作人工提示，不设统一硬上限，不作为质量目标或验收依据；共同维护事务/资源生命周期的代码优先放在一起，不机械拆分或压行。

#### Validation / Limitations

- 本地 `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、独立 mysql CLI 实验、每文件清单/边界检查通过；Rust 格式/Clippy/测试、跨语言构建、Go race/vet、真实驱动/恢复测试及版本输出纳入门禁。
- SQL 路径部分修改/提交前/确认提交后进程强杀、正常重启、损坏头和格式版本拒绝通过；不包含 mid-fsync、短写/满盘/fsync 故障或断电，尚不能作生产耐久性验收。
- 独立 mysql CLI 9.7.1 建表、事务回滚、向量排序返回 0/5。3 秒空服务样本 RSS 13,744 → 10,096 KiB、CPU time 未增长到采样精度；不是同功能 MO 对比或资源峰值结论。
- 已确认本机运行镜像为 matrixorigin/matrixone:4.2.8；未改变其服务、端口或数据，参考源码 SHA 保持独立记录。
- 已知 Gap：部分 prepared 执行错误被协议库包装为 1105、prepared 初始 metadata、握手事务标志、完整 SQL/类型/目录、权限/多租户、ANN/全文、Arrow 流/全局预算、复杂查询和集群。
- 仍不能替代 MO；没有业务切换、迁移/回退验收、全量 MO 差分或完整服务性能收益证明。Linux/远端 CI、native sanitizer 尚未验证。

### 2026-11-10 — 可执行组件实验与向量优先验证

#### Added

- `make experiments`：隔离的 Go/Rust 批量调用、原生取消/释放、上游前端依赖图、存储和向量实验运行器。
- redb 4.5.0 COW 与 bundled SQLite 3.54.1 WAL 转账、回滚、读快照、SIGKILL 恢复、损坏文件头拒绝及静止进程资源采样。
- USearch 2.26.6 Rust binding：128 维 L2 精确基线、HNSW 召回/租户过滤、保存重载、删除重插和维度校验。
- redb MVCC 与向量版本候选组合：旧/新快照、更新删除、未提交及回滚索引条目过滤。
- 固定合成负载、源码 SHA-256、3 次重复测量与原始 JSON；实测见 `experiments/README.md`。
- CI 实验步骤与结果 artifact；实验依赖和许可证说明。

#### Changed

- 依据两种组件均通过进程强杀恢复，撤销“本地必须先自研 WAL”，优先复用组件持久提交和恢复。
- 向量选型前移到 P1：强选择性过滤不能仅在全局 top-k 后处理，需比较精确扫描与过滤 ANN 的代价及召回。
- 将目录规划收敛为已有文件与下一条纵向路径的职责，不预先列出几十个自研模块文件。
- 实验仅通过 feature/build tag 启用，正式 `mors version`、ABI major 和能力位不变。

#### Validation / Limitations

- 本地 macOS arm64：`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make check` 通过。
- 每组件 15 次、合计 30 次提交前后 SIGKILL 恢复通过，逐项校验 10,000 个账户；不包含提交 I/O 中途或断电。
- 32 次已进入 Rust 的操作均取消成功，另验证关闭活跃操作时先取消再释放及 Go race 检查。
- 10,000 × 128 维实验中，无过滤 HNSW ef=64 召回 70%，ef=256 召回 95%；1% 租户过滤时全局 top-k 后过滤召回约 2%，结果明确记录未达目标的配置。
- 开发中的 rusqlite u64 编译失败、未用 import 的 Clippy 失败均已修复并重跑通过，详见实验记录。
- actionlint 1.7.12、50 处本地文档链接及源码 hash 校验通过；Apple `nm` 存在 LLVM bitcode 版本不匹配，改用 C 链接探针确认默认库不含实验求和入口。
- 没有 SQL 服务、业务数据库切换、MO SQL 差分、向量持久化原子性/恢复协议、集群实验或完整服务资源收益证明；远端 CI 和 native sanitizer 未验证。

### 2026-11-10 — MO 复用与 CN/TN/LogService 拓扑评估

#### Added

- 源码评估报告：区分客户端切换、源码复用、数据迁移与旧节点混跑，列出可抽取资产及需要 Rust 实现/适配的模块。
- 核对 CN 的事务/锁/Logtail 与快照路径，TN 的 TAE/提交/存储配置，LogService 的 WAL/Raft/租约和 HAKeeper 职责。
- 借鉴 DuckDB、TiKV、Neon、DataFusion 与 raft-rs 的官方设计资料，形成 ADR 0002。

#### Changed

- 本地保持单进程、进程内调用与本地 WAL；集群优先评估分片存储和复制日志共同部署，独立共享日志保留为需测量证明的云端候选。
- 补充跨分片事务协调、集群 placement/epoch 和副本应用位点的规划 owner；不创建空实现或新运行依赖。
- 修正架构图的目录持久化依赖为经过事务；明确客户端协议与 Rust 内部集群传输边界。
- 同步架构、目录规划、路线图、能力矩阵及文档入口。

#### Validation / Limitations

- 已在固定 MO 参考 SHA 核对相关调用方、owner 与配置分支；行业资料于 2026-11-10 查阅，来源链接附在报告中。
- 本地 macOS arm64：`make check` 通过，验证仍仅覆盖原有跨语言构建与版本接口。
- 11 份 Markdown 的 38 处本地链接/锚点、13 处固定 SHA 源码路径/行号及 `git diff --check` 检查通过。
- 本轮仅架构评估；没有源码搬迁、数据库新能力、分布式实现、数据迁移或性能对比。协议/存储/共识库均未定案，原有远端 CI 验证缺口仍保留。

### 2026-11-10 — 架构基线与跨语言构建骨架

#### Added

- 创建 `fangyuan468/matrixone-rs` 私有仓库。
- 明确最终目标：替代 MO 的对外能力；Go 应用层、Rust 完整数据库内核。
- 架构、目录及文件职责、原生接口、能力矩阵、实施阶段与 ADR 文档。
- 固定 MO 参考提交 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`。
- 两个 Rust crate：`mors-kernel`、`mors-bridge`；Go 的唯一原生适配包 `internal/kernel`。
- C ABI 版本、内核版本和能力标识查询；`mors version` 命令。
- Rust 格式、Clippy、测试、Go race/vet 与跨语言链接检查；Linux/macOS CI 配置。
- Apache-2.0 许可证、来源说明和仓库开发规则。

#### Changed

- 设计定位从“兼容 MO 内部实现”收敛为“外部能力对齐、内部独立设计”。
- 按用户要求先交付架构；早期未完成的 SQL/存储草稿不纳入提交。

#### Validation

- 本地 macOS arm64：`make check` 通过，Go 能调用 Rust 静态库并读取 ABI/版本。
- 固定工具链后的首次 `make check` 因并行触发 rustup 安装冲突失败；串行恢复工具链后完整复验通过。
- `rustup toolchain install 1.97.1 --profile minimal --component rustfmt --component clippy` 完成工具链恢复，但附带自更新因缺少 `rustup-init` 返回 1；之后已实际运行 Cargo 与完整构建确认可用，未调整全局配置。
- 9 份 Markdown 文档中的 27 处本地链接/锚点检查通过；仅 `internal/kernel` 使用 cgo。
- 版本输出 `stage=architecture`、`feature_bits=0`，不声明数据库能力。
- `git diff --cached --check` 首次发现末尾空行，修正后通过。
- `actionlint v1.7.12` 检查 CI 工作流通过；仅作为开发验证工具，未加入项目运行依赖。
- [首次远端 CI](https://github.com/fangyuan468/matrixone-rs/actions/runs/42763813532) 对提交 `bf745be` 返回 `startup_failure`，没有 job 或 check-run 日志；GitHub CLI 提示可能是工作流问题，但 API 未给出具体错误，错误页读取超时，根因为 **Unverified**。Linux/macOS 远端构建均未执行，不能声明跨平台验证通过。

#### Limitations / Compatibility

- 尚未实现数据库服务、SQL、认证授权、事务、存储、索引或 MO 迁移工具。
- 当前不能替代 MO，未测量数据库性能、内存或 CPU 收益。
- C ABI v1 当前仅三个只读查询函数；未来查询接口仍是设计草案。
- Arrow、SQL parser、执行器、存储引擎和共识组件均未引入运行时依赖。
