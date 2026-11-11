# Changelog

### 2026-11-12 — DATETIME 二进制全量原始回归与可续跑隔离

- 官方原 case/result 未改，启用元数据比较。冻结二进制的 1009 份领域报告为 18 通过、756 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 30/967/7/4/1、语句 35014/58080/1179/2029。2 份有准备或清理错误，与文件状态重叠；混合结果不是一次跨领域端到端运行。此前 30 份通过项均保持。逐文件证据及限制见[全量回归](docs/mo-regression.md#2026-11-12-datetime-二进制全量及隔离复跑)。
- Changed：对真实列选项错误使用现有 sqlparser MySQL AST 分类，区分字面量默认值、唯一约束、注释和其他选项；214 条/87 份首个被拒选项为字面量默认值，不能推断修复后的通过数。[机器证据](compatibility/results/2026-11-12-datetime-ddl-option-clusters-macos-arm64.json)保留逐语句和分类器源码。
- Added：隔离复跑编排基于领域报告和冻结二进制，增量原子保存、支持续跑，拒绝输入变化并暴露超时和基础设施错误。此前一次性编排和完整目录复制的实际开销及保留副本的原因见回归记录，不声称未测量的加速。
- 验证：领域及隔离运行均有报告、无超时，1009 对原始输入的前后摘要一致；续跑核对正确因一份清理冲突返回 1。Python 脚本测试覆盖续跑、输入变化、超时和选择；`make check`、`make inventory` 通过，代码物理行数见[清单](docs/code-size-report.md)。未部署替换，也未修改现有 MO 容器和数据。

### 2026-11-12 — DATETIME 列、精度和客户端子集

- Added：DATETIME 默认精度 0 和 0–6 位小数精度、有限日历输入和舍入、单列主键、字符串/跨精度比较、分组及 MIN/MAX；普通和预处理结果提供对应字段及文本/二进制编码，预处理接受有限日历二进制参数。复用已有 `chrono`、sqlparser、redb 和 Go 协议路径；依据、适配及边界见 [ADR 0085](docs/adr/0085-datetime-columns.md)。完整输入、日期时间函数及运算、整数比较、TIMESTAMP 和主键更新仍未实现。
- Changed：首次有效持久化 DATETIME 表、加列或 DATETIME 字段视图时同事务升级 redb 至 v52，真实 v51 读取器分别拒读；跨语言 JSON 值新增类型，ABI 升至 9.0，实际 8/9 双向交叉链接均拒绝。升级前需一致备份，格式不降级；真实断电、满盘及完整迁移回退未测。准备后结果 DATETIME 类型或精度变化时要求重新准备。
- 官方回归：66 份原文件中 30 通过、36 失败，语句匹配/不一致/上游忽略/异常为 1676/693/28/0；无未执行、超时或基础设施错误。30 份历史通过项全部按原上下文守护，其中 7 份 TPC-H 随 benchmark 领域执行；其他 943 份未在新二进制上执行。两个 DATETIME 原文件分别从 17/131/0/0、15/75/0/0 改善为 74/74/0/0、74/16/0/0，仍失败。逐文件输入、报告摘要及参考差分见[机器证据](compatibility/results/2026-11-12-datetime-columns-macos-arm64.json)与[回归记录](docs/mo-regression.md#2026-11-12-datetime-列子集阶段回归)。
- 验证：`make check`、`make inventory` 通过；Go race/vet、真实客户端和恢复检查通过，建表、加列、视图的故障注入与强杀通过，失败/空 DDL 不升级。真实 v51 读取器和 ABI 交叉链接分别单独验证；默认忽略的其他历史读取器与数值 oracle 未逐项重跑。隔离 MO 4.2.8/Connector-J 所测日期时间输出一致，精度超限错误文本不同；镜像与固定源码是否同版 Unverified。最终构建与回归二进制 SHA-256 均为 `716da219362a98c4b8e8ca93b51e574f32be3a73b4f44235bbdacd19ed37805c`；264 个代码文件的物理行数见[清单](docs/code-size-report.md)。

### 2026-11-12 — DATE 二进制全量原始回归与结果合并

- 官方原 case/result 未改，启用元数据比较。冻结 DATE 二进制对 72 领域 1009 文件的报告为 18 通过、756 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 30/967/7/4/1，语句 34287/58807/1179/2029。3 份有准备或清理错误，与状态重叠；混合结果不是一次跨领域端到端运行。上一混合口径 28 份通过项均保持，TPC-H 两份新增通过项保留领域前置状态。具体错误、未执行及逐文件证据见[全量回归](docs/mo-regression.md#2026-11-12-date-二进制全量及隔离复跑)。
- Added：可复用的领域/隔离报告合并工具，核对每个运行范围的 case/result 摘要、测试二进制和测试器版本，保留未完成复跑、异常及基础设施错误；失败路径和跨报告聚类有 Python 测试。此前多次阶段各有独立的一次性汇总脚本，这次固化相同统计流程；未测量由此节省的时间。
- 验证：领域及 234 份隔离运行均有报告、无超时，1009 对原 case/result 执行前后摘要一致；Python 13 项通过，`make check`、`make inventory` 通过；代码文件物理行数见[清单](docs/code-size-report.md)。该证据不代表全量 MO 能力通过或允许部署替换。

### 2026-11-12 — 隔离 Go 检查与实验产物

- Fixed：`make check` 的 Go race 测试和 vet 限定到主模块维护的 `cmd/`、`internal/` 包；实验模块仍由 `make experiments` 单独检查。此前 `go list ./...` 实际还发现 `target/` 下三份临时 ABI/密码探针包，导致常规检查意外遍历构建产物；现有四个维护包均保留检查。该修改隔离检查范围，不宣称数据库性能改善。
- 验证：对比 `go list ./...` 与 `go list ./cmd/... ./internal/...`，确认四个主模块维护包均保留、三个生成目录不再列入；修改后 `make check` 全部通过。以后主模块如增加其他 Go 源码目录，需同步扩展 Makefile 检查范围。

### 2026-11-12 — DATE 列与客户端编码子集

- Added：DATE 列、NULL、单列主键、有限赋值和比较、分组及 MIN/MAX，普通和服务端预处理返回 DATE 元数据与文本/二进制行；服务端预处理接收有限 DATE 二进制参数，并在结果类型进入或离开 DATE 时要求重新准备。使用 `chrono` 0.4.45 的公历校验，MO 适配与依赖取舍见 [ADR 0084](docs/adr/0084-date-columns.md)。完整日期函数、运算、默认值、主键更新、DATETIME/TIMESTAMP 和转换仍缺失。
- Changed：首次有效持久化 DATE 表、加列或 DATE 字段视图时同事务升级 redb 至 v51，实际 v50 读取器分别拒读；ABI 升至 8.0，实际 7/8 双向交叉链接均拒绝。升级前需一致备份，格式不降级；真实断电、满盘和完整迁移回退未测。DATE 预处理参数在绑定时转换为文本，不能据此声明独立参数投影类型兼容。
- 官方回归：64 份原文件中 30 通过、34 失败，语句匹配/不一致/上游忽略/异常为 1528/603/28/0；无未执行、超时或基础设施错误。28 份历史通过文件按原上下文全部守住；benchmark 领域从 94 条匹配增至 849 条，仍有 482 条不一致。`dtype/date.test` 从 16/113/0/0 到 57/72/0/0，仍失败。[机器证据](compatibility/results/2026-11-12-date-columns-macos-arm64.json)及[回归记录](docs/mo-regression.md#2026-11-12-date-列子集阶段回归)保留逐文件、夹具和输入摘要；本阶段不是新二进制全量回归。
- 对外差异：固定官方 result 预期整数 DATE 谓词不匹配、对应 DELETE 不删除；当前实现及隔离 MO 4.2.8 均会匹配并删除。隔离镜像与固定源码是否同版、固定源码实际运行行为均 Unverified。UTC 下 Connector/J 日期绑定与取值等所测路径一致；NULL 约束错误码和 CAST 列标签仍不同，对照脚本因此返回 1。
- 验证：`make check`、`make inventory` 通过；Rust 默认 254 项通过、35 项忽略，真实 v50 reader 拒读另行运行，其余历史 reader/数值 oracle 未逐项补跑；Python 10 项、Go race、vet、真实客户端及进程恢复检查通过。建表、加列及视图的故障注入和强杀测试通过。最终构建与回归二进制 SHA-256 均为 `ca17221cf533540e80acf94c9e8af065d85f67a86d12331e07f7f973806a71b5`；258 个代码文件的物理行数见[清单](docs/code-size-report.md)。未修改实验 feature，未运行 `make experiments`。

### 2026-11-12 — 带连字符的标识符子集

- Added：库、表、列和视图支持带连字符的反引号名称，复用现有目录与授权路径；普通及分组查询修正引用列的结果标签。首次有效持久化此类名称时同事务升至 redb v50，真实 v49 读取器拒读；无需修改 ABI 或新增依赖。带点、空格、Unicode 和转义反引号等仍未完成；升级前需一致备份，格式不降级，真实断电、满盘及完整迁移回退未测。[ADR 0083](docs/adr/0083-hyphen-identifiers.md)记录参考和取舍。
- 官方原始回归：94 份独立文件为 23 通过、70 失败、1 异常，语句匹配/不一致/上游忽略/异常为 5880/5702/240/70；无文件未执行、超时及准备/清理错误。先前 9 份自动建库阻塞解除但仍失败；28 份通过守护项按原上下文均保持通过，其中 5 份 TPC-H 加载文件必须随 benchmark 领域运行。输入、夹具、前后结果及日志摘要见[机器证据](compatibility/results/2026-11-12-hyphen-identifiers-macos-arm64.json)和[回归记录](docs/mo-regression.md#2026-11-12-连字符标识符阶段回归)。这不是新二进制的全量回归。
- 验证：`make check`、`make inventory` 通过；Rust 默认 252 项通过、34 项忽略，单独运行真实 v49 拒读 v50 测试，其余历史 reader/数值 oracle 未逐项补跑；Python 10 项、Go race、vet、真实客户端及进程恢复检查通过。隔离 MO 4.2.8/JDBC 的 21 步有 3 步差异：重复建库错误文本，以及带点库名创建/删除；镜像与固定源码是否同版 Unverified。原 case/result 未改，未操作现有 MO 容器和数据，未部署替换。

### 2026-11-12 — DECIMAL 二进制全量原始回归

- 官方原 case/result 未改，启用元数据比较。冻结二进制对 72 领域 1009 文件的报告为 16 通过、758 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 28/969/7/4/1、语句 31177/61917/1179/2029。11 份有准备或清理错误，与状态重叠；混合结果不是单次端到端运行。上一混合口径的 21 份通过项保持通过，完整口径与逐文件证据见[全量回归](docs/mo-regression.md#2026-11-12-decimal-二进制全量及隔离复跑)。
- 验证：领域及隔离运行均有报告、无超时，逐文件及语句总数与原报告核对；1009 份 case/result 的前后哈希一致。仅更新证据与文档，未修改代码或部署；该二进制的 `make check` 和 `make inventory` 结果见下文。

### 2026-11-12 — 精确 DECIMAL 列及预处理参数复用

- Added：DECIMAL/NUMERIC 列的有限精确赋值、比较、分组和 MIN/MAX；保留声明精度及 scale 到普通与预处理结果，使用 `bigdecimal` 0.4.11 和显式 HalfUp，并限制输入与指数。源码参考、依赖取舍、行为对照和尚未实现的算术、CAST、主键及隐式转换见 [ADR 0082](docs/adr/0082-decimal-columns.md)。超过 38 位的数值字面量及科学记数法数值字面量与 DECIMAL 列比较明确拒绝。
- Fixed：服务端预处理语句缓存自己的参数类型，每次按新的 NULL 位图和参数值解码；此前客户端复用类型时后续值被静默写成 NULL。长数据优先、执行失败后保留及 reset/预算行为有协议和网关测试；真实 Connector/J 同一语句连续写入五个不同 double 与隔离 MO 输出一致。
- Changed：首次有效建表或加列使用 DECIMAL 时与目录、数据同事务升级至 v49；实际 v48 旧读取器拒读，建表与加列故障注入及进程强杀恢复测试通过。升级前需一致备份，格式不降级；真实断电、满盘和完整迁移回退未验证。新增精确值和精度/scale 原生响应将 ABI 升至 7.0，实际 6/7 双向交叉链接均拒绝；C 布局、释放协议和能力位不变。
- 官方回归：65 份原文件分别独立执行，22 通过、43 失败，匹配/不一致/上游忽略/异常为 3534/2889/88/0，21 份先前通过项全部守住；同夹具成功日志行新增 288、丢失 0。额外 4 份预处理文件仍失败，成功日志新增 38、丢失 0；无未执行、超时、准备或清理错误。[逐文件证据](compatibility/results/2026-11-12-decimal-columns-macos-arm64.json)及[回归记录](docs/mo-regression.md#2026-11-12-decimal-列子集阶段回归)给出输入与输出摘要。这不是新二进制的全量结果。
- 验证：`make check`、`make inventory` 通过；Rust 默认 248 项通过、33 项默认忽略，其中实际 v48 reader 拒读已单独运行，其余历史 reader/数值 oracle 未逐项补跑；Python 10 项、Go race、vet、真实客户端和进程恢复检查通过。冻结二进制与最终构建 SHA-256 均为 `fae6ab67921b1463469f4172c25d5af3a151fbf7e2f91e313c9956ef933f2aab`。隔离 MO 镜像与固定源码是否同版 Unverified；未修改实验 feature，未运行 `make experiments`。
- 检查过程：首轮 `make check` 在代码清单阶段发现 DECIMAL 对表达式求值器的循环依赖；将赋值求值移回写入模块后消除。第二轮在两条仍假定 DECIMAL 列全部不支持的旧测试失败；改为验证 DECIMAL 主键拒绝和非法混合 DDL 不升级格式后，定向测试及最终检查通过。

### 2026-11-12 — CHAR 列子集

- Added：CHAR(0..255)、默认长度 1、Unicode 字符数限制、长度外 ASCII 空格截断及长度内尾空格保留；复用现有事务、过滤、分组、MIN/MAX 和 text 单元值，普通和服务端预处理返回 CHAR 类型及声明精度。MO 源码、对照及边界见 [ADR 0081](docs/adr/0081-char-columns.md)；数字隐式转换、字符串主键、CAST/LIKE/函数和完整 collation/约束仍缺失，没有新依赖。
- Changed：首次有效建表或加列使用 CHAR 时同事务升级存储读取门禁至 v48，真实 v47 reader 拒读；建表、加列的故障注入和强杀验证格式、目录、行和视图恢复。升级前需一致备份，格式不降级；真实断电、磁盘满及完整迁移回退仍未验证。原生响应增加 CHAR 类型与允许为零的长度，ABI 提升至 6.0；实际 ABI 5/6 双向交叉链接均拒绝，C 结构和所有权不变。
- 官方回归：61 份相关及守护原文件为 21 通过、40 失败，匹配/不一致/上游忽略/异常为 3178/2619/80/0，21 份先前通过项守住；同夹具成功日志行新增 103、丢失 0。`dtype/char.test` 从 12/92/8/0 到 34/70/8/0，仍失败。[逐文件证据](compatibility/results/2026-11-12-char-columns-macos-arm64.json)保留首轮错误夹具导致的 45 条异常及五份重跑；无文件未执行、超时或准备/清理错误。该阶段未全量复跑。
- 隔离 MO 4.2.8/Connector-J 的 20 步普通/服务端预处理对照在所测值、字段和错误上输出一致；镜像与固定源码是否同版 Unverified。首次 ABI 探针调用因 Python 模块路径未设置而未启动，修正调用后双向测试通过。
- 验证：`make check`、`make inventory` 通过；Rust 默认 245 项通过、32 项默认忽略，其中单独运行实际 v47 reader 拒读，其余历史 reader/数值 oracle 未逐项补跑；Python 10 项、Go race、vet、真实客户端和进程恢复检查通过。最终构建与官方回归二进制 SHA-256 均为 `71c400e548b260096af418b801813232ec902d4a76b9727495c65467260b9ee6`；代码文件实际物理行数见[清单](docs/code-size-report.md)。未修改实验 feature，未运行 `make experiments`。

### 2026-11-12 — 32 位整数阶段全量原始回归

- 官方原 case/result 未改，启用元数据比较。冻结二进制对 72 领域 1009 文件的报告为 9 通过、765 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 21/976/7/4/1、语句 28260/64834/1179/2029。11 文件有准备或清理错误，与状态重叠；混合结果不是单次端到端运行。上一混合口径的 19 份通过项保持通过。详细口径、局限和逐文件证据见[全量回归](docs/mo-regression.md#2026-11-12-32-位整数二进制全量及隔离复跑)。
- 验证：领域及隔离运行均有报告、无超时，逐文件和语句总数与原报告核对；未修改代码或部署。此前该二进制的 `make check` 和 `make inventory` 结果见下文。

### 2026-11-12 — 32 位无符号与 MEDIUMINT 基础

- Added：INT/INTEGER UNSIGNED、MEDIUMINT 有符号和无符号子集，复用现有整数值、主键、自增、过滤、聚合及协议路径；MEDIUMINT 按隔离 MO 实测保存完整 i32/u32 范围，目录保留 24 位声明。已支持整数声明接受更大显示宽度，修正此前误将源码注释 255 当实际上限的实现；INT/BIGINT 结果字段精度改为 32/64，整型越界保留 `1690/22001`。参考、边界和取舍见 [ADR 0080](docs/adr/0080-integer-32-types.md)。
- Changed：首次有效持久化新类型时，建表/加列与读取门禁同事务升至 v47；实际 v46 旧 reader 拒读，建表及加列的故障注入、进程强杀、目录/行/视图和格式边界测试通过。需升级前一致备份、不能在线降级；真实断电、磁盘满和完整迁移回退未测。没有新依赖或 ABI 变化。
- 官方回归：53 份相关及守护文件各在独立临时服务/JVM 执行，20 通过、33 失败，匹配/不一致/上游忽略/异常为 2930/1917/72/0；无文件未执行、超时或准备/清理错误。此前 19 份通过文件均守住，嵌套视图权限文件新增通过；成功 SQL 多重集新增 155、丢失 0。`dtype/int.test` 从 63/156/3/0 到 113/106/3/0，仍失败；[逐文件证据](compatibility/results/2026-11-12-integer-32-macos-arm64.json)与[回归记录](docs/mo-regression.md#2026-11-12-32-位整数阶段回归)保留同夹具结果，未用此前旧二进制全量结果冒充本次全量。
- 隔离 MO 4.2.8/Connector-J 的 26 步普通/服务端预处理对照在已测值、字段和错误上输出一致；镜像与固定源码是否同版 Unverified。完整 BIGINT UNSIGNED、默认值、整数 CAST/隐式转换、十六进制字面量及其他完整能力仍缺失；声明宽度超过 i64 最大值明确拒绝，而隔离 MO 在该边界返回内部 panic 错误。
- 验证：`make check`、`make inventory` 通过；Python 10 项、Rust 默认 243 项通过，31 项默认忽略中单独运行了实际 v46 reader 拒读 v47 的测试，其余历史 reader/浮点 oracle 未逐项补跑。Go race、vet、真实客户端和进程恢复检查通过；最终构建与原始回归二进制 SHA-256 均为 `03dbcf1edcc8a9fdd32468c1a13f3b89f12c616d7798b3a2696cd70eab43a98e`。首次完整检查因旧 INT 越界断言仍要求 SQLSTATE `22003` 而失败，按隔离 MO 所测 `1690/22001` 更新断言后重跑通过。

### 2026-11-12 — 全量原始回归与窄整数基础

- Added：TINYINT/SMALLINT 有符号及无符号子集覆盖范围检查、单列主键/自增、过滤和既有聚合；服务端预处理返回真实列定义，包装的 MySQL 错误保留错误码。列数或 signedness 在准备后变化时返回 `1615/HY000` 要求重新准备，避免 Connector/J 使用旧 signedness 静默读错。具体边界、MO 源码和 sqlparser 参考及取舍见 [ADR 0079](docs/adr/0079-narrow-integer-types.md)；无新依赖或 ABI 变化。
- Changed：首次有效建表或加列使用窄整数时，在同一 redb 写事务准备旧格式依赖目录并升至 v46；实际 v45 reader 拒读，创建和加列的故障注入与进程强杀测试通过。升级前需一致备份、格式不降级；真实断电、磁盘满及完整迁移回退未验证。
- Fixed：官方回归统计区分整文件上游 skip，并把官方测试器准备/清理错误归属到实际文件；新增测试覆盖，避免将一个文件的错误标给整个领域。先前已实测修复的启动就绪判断减少了 72 次无效 JVM 和累计 736.249955 秒等待；该数字仅适用于当时受限环境，不代表一般性能收益。
- 原始全量：聚合阶段二进制对 72 领域 1009 文件的报告为 9 通过、765 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 19/978/7/4/1、语句 27251/65843/1179/2029，另有 11 文件准备或清理错误，与状态重叠。混合结果不是单次端到端运行；[逐文件证据](compatibility/results/2026-11-12-full-suite-macos-arm64.json)和[回归记录](docs/mo-regression.md#2026-11-12-官方全量执行与隔离复跑)保留原始口径、超时重跑及基础设施细节。
- 窄整数新二进制单独重跑 48 份受影响或已通过原文件：19 通过、29 失败，语句 2434/1651/69/0；无未报告、未执行、超时或准备/清理错误。此前 19 份通过项全部保持通过；TINYINT/SMALLINT 原文件仍分别为 130/111/3/0、111/99/12/0。具体结果、前后夹具和哈希见[逐文件证据](compatibility/results/2026-11-12-narrow-integer-macos-arm64.json)。新二进制没有全量复跑。
- 验证：`make check`、`make inventory` 通过；Python 10 项、Rust 默认 241 项通过，30 项默认忽略中单独运行了真实 v45 旧 reader 拒读，其他历史 reader/浮点 oracle 未逐项补跑；Go race、vet、真实客户端和进程恢复检查通过。最终构建与官方回归二进制 SHA-256 均为 `469dbeecce08b12c98f7444dffb61f3a83d14117845fe3d09411818ef764269d`。20 步隔离 MO 4.2.8/JDBC 对照前 19 步一致，重建表改变 signedness 时 MO/Connector-J 返回错误值 `255`、本实现报重准备；镜像与固定源码是否同版 Unverified。
- 局限：完整类型转换、日期/DECIMAL、约束、元数据、连接和聚合等仍有大量原 case 失败，不能替代 MO。未修改原 case/result，未操作现有 MO 容器和数据，未做部署替换。

### 2026-11-12 — 聚合阶段恢复验证

- Fixed：官方回归的临时用例、资源和数据改放系统私有临时目录，避免并行 `go vet ./...` 在仓库内遍历时遇到删除中的目录；本次首次 `make check` 因该竞争在 vet 阶段报 `no such file or directory`，Go race 已通过。修改后官方 `owner.sql` 以 37/37 通过，完整 `make check` 重跑通过。
- 原始回归：同一夹具的 30 份历史守护文件为 8 通过、22 失败，匹配/不一致/上游忽略/异常=1884/862/24/0，无文件级未执行、超时或预备/清理错误；此前 8 份通过项保持通过，成功 SQL 多重集新增一条 COUNT 查询且无丢失。COUNT/MIN/MAX 三份聚合原文件分别为 28/160/0/0、11/53/7/0、20/206/2/0，均失败；存在 COUNT 字段标签/precision 不同及混合类型建表失败等前置缺口。详见[回归记录](docs/mo-regression.md#2026-11-12-聚合阶段恢复执行)与[逐文件证据](compatibility/results/2026-11-12-aggregation-verified-macos-arm64.json)。
- 验证：`make check`、`make inventory` 通过；Rust 默认测试 238 通过、29 项忽略，Python 9 项通过，Go race、vet 及真实 MySQL 客户端/进程恢复检查通过。测试二进制与最终构建 SHA-256 均为 `bcdaf8c9dbb36a495cc8ff8030cb10135bcb871e8dc276ad42c2c49b7f9e3153`。29 项历史读取器/浮点 oracle 等默认忽略未逐项补跑；本阶段未修改实验 feature，未运行 `make experiments`。原始全量仍须重新执行，不能据这 33 份推算；未接触现有 MO 容器或部署。

### 2026-11-12 — 接续全量证据与有界分组聚合基础

- Added：统一 COUNT(*)/COUNT(expr)/单参数 COUNT DISTINCT、MIN/MAX、有限 GROUP BY/HAVING 与别名/位置排序，复用现有快照、授权、标量投影及结果路径；状态超过 4 MiB 明确拒绝，空表/NULL、参数、回滚重启、授权撤销、正负零、取消和预算有内核测试。[ADR 0078](docs/adr/0078-bounded-grouped-aggregation.md)记录实际 MO、SQLite/sqlparser 参考、取舍与边界。没有新增依赖、ABI、磁盘格式或凭证；持久分组/聚合视图明确拒绝，SUM/AVG、spill、完整类型/排序规则及 COUNT JDBC precision=64 仍缺失。
- Fixed：回归工具只接受活进程的正式就绪日志，避免把 bind 失败里的端口 0 当作就绪；全部未报告文件计入未执行，单范围和套件均保留真实原因，全量执行前记录逐文件 case/result 哈希。1009 份 case/1010 份 result（含一份无 case 的孤立 result）、72 领域全部重新清点并尝试启动；本轮全部受沙箱 `bind: operation not permitted` 阻塞，匹配/不一致/上游忽略/异常=0/0/0/0、未执行=1009，不声称原 case 已跑或先前八份通过文件已守护。
- Fixed：Go 测试夹具在监听失败时关闭此前打开的内核，避免耗尽 bridge 的 8 个引擎槽位。实际前后 Go race 都有 37 个失败，原为 10 个 bind 拒绝及 27 个连锁引擎耗尽，修正后均保留真实 bind 原因、引擎耗尽为 0。执行器同条件下从 72 次无效 JVM/736.249955 秒累计等待降到 0 次；不作为 SQL 吞吐或一般资源收益。[机器证据](compatibility/results/2026-11-12-grouped-aggregation-macos-arm64.json)包含全量逐文件输入、状态及实验口径。
- 验证：Python 9 项通过；Rust fmt、Clippy 和 workspace 默认测试通过（238 passed、29 ignored），其中新增聚合 7 项、原有 local_sql 14 项通过；release/Go 构建、Go native/race 包、`go vet ./...`、版本及 `make inventory` 通过。每个代码文件实际物理行数见[自动清单](docs/code-size-report.md)。`make check` 未通过：37 个真实网络测试因沙箱端口限制失败；修正夹具后的 Go race 重跑仍有上述环境失败，不能提升为完整门禁通过。29 项原有忽略（旧读取器/浮点 oracle 等）没有另行补跑，实验 feature 未修改，未额外运行 make experiments。
- 首次 `cargo check` 因分组键 Clone 要求失败，改为 BTreeMap entry 后解决；后续 normalize visitor 使用了只读接口，改用 VisitMut。首轮新增排序断言放错合成表、以及既有测试仍要求 GROUP BY 拒绝导致定向测试/首轮 make check 失败，已分别修正夹具和将拒绝边界改为 ROLLUP，最终受影响测试全部通过。新二进制单独尝试官方 `func_aggr_count.test`，同样在启动时阻塞，没有用旧二进制全量尝试冒充新功能回归。
- 交付限制：`git add` 被沙箱拒绝创建共享 Git 目录 `index.lock`，未 commit/push，HEAD 保持 `524ecee`；改动留在指定 `codex/rust-kernel` 工作树。没有新建开发线、操作现有 MO 容器/数据或部署替换；完整 MO 回归、迁移回退和同负载资源比较仍未完成。

### 2026-11-11 — 会话当前角色函数子集

- 普通查询和有限视图支持 `current_role()` / `current_role_name()`；视图在授权身份切换时仍返回调用会话的角色，主角色变化即时生效。`current_role()` 的 SQL/服务端预处理暂时拒绝：默认 Connector/J 可能回退为客户端执行并返回与 MO 不同的结果；`current_role_id()` 和副角色后主角色选择仍有差异。[ADR 0077](docs/adr/0077-current-role.md)记录参考、实验和取舍；无新增依赖、存储格式或 ABI。
- 未修改 `grant_view.sql` 从 48/8/0/0 到 49/7/0/0、`grant_view_complex.sql` 从 26/11/0/0 到 27/10/0/0，均仍失败。30 文件共 8 通过、22 失败，1883/863/24/0；24 条为上游忽略，异常、文件级未执行、预备/清理错误和超时为 0。五份既有通过文件继续通过，见[原始回归](docs/mo-regression.md#会话当前角色阶段复测)和[机器证据](experiments/results/2026-11-11-current-role-macos-arm64.json)。
- 补充隔离 MO/JDBC 52 步，前后分别为 15/33/4 和 37/14/1（相同/不同/未执行），未执行因预处理被拒；仅比较状态、首值、错误码、SQLSTATE 和指定步骤的部分元数据，镜像与固定源码是否同版 Unverified。首次 `cargo test --locked -p mors-kernel --test session_roles --test sql_prepare` 发现预处理视图时把不支持误当存储故障；修复后保留损坏视图的存储故障边界并重测。同时区分严格服务端预处理和驱动自动回退。定向测试修订期间还遇到测试代码访问私有字段及误用尚不支持的多对象授权、`SELECT @var`；已改为现有接口与可观察行为，最终定向测试通过。
- 最终 `make check` 和 `make inventory` 通过，回归与最终构建二进制的 SHA-256 一致；默认忽略的历史读取器及 Go 浮点 oracle 未逐项重跑。真实 v44 读取器拒绝 v45 的独立验证见上一阶段。

### 2026-11-11 — 视图所有权与底表权限子集

- 支持视图 OWNERSHIP 的具体对象、库通配及全局授撤，继承、副角色和有限转授；分别检查 `ON VIEW` 与指向视图的精确 `ON TABLE` 别名。底表 OWNERSHIP/ALL 可支持有限单来源视图链读取，但不会由此授予转授能力；普通底表 SELECT 不自动授予视图读取。[ADR 0076](docs/adr/0076-view-ownership.md)记录 MO、PostgreSQL、MySQL 参考、实验和取舍。完整视图 SQL、视图 ALL、非管理员撤权及 ALTER VIEW 尚未完成。
- 首次有效视图所有权或精确 TABLE 别名授撤在同一事务升级 redb 至 v45。真实 v44 数据升级、授权保留、重启、旧 reader 拒读，以及提交边界故障注入和进程强杀通过；对创建者的旧 TABLE 别名授权因与隐式记录不可区分，需要管理员重新显式授予。升级前需一致备份，暂不支持在线降级；真实断电、满盘及完整迁移回退未测，无新增依赖或 ABI。
- 未修改 `grant_view_complex.sql` 从 25/12/0/0 到 26/11/0/0，仍失败；`role.test` 为 158/20/0/0、`role3.sql` 为 112/88/0/0，均仍失败。30 份原始文件中 8 份通过、22 份失败，合计 1881/865/24/0；24 条忽略为上游标记，异常、文件级未执行、预备/清理错误和超时为 0。五份既有通过文件继续通过，详见[原始回归](docs/mo-regression.md#视图所有权阶段复测)及[机器证据](experiments/results/2026-11-11-view-ownership-macos-arm64.json)。
- 补充隔离 MO/JDBC 的 23 步目标类型和转授边界无差异；最初候选错误允许 VIEW 所有权转换为 TABLE 授权，修正后重跑。66 步范围实验保留 7 处目录及函数差异；只比较状态、首值、错误码和 SQLSTATE，镜像与固定源码是否同版 Unverified。一次回归脚本复用了已有目录并读取旧摘要，已改用新标签重跑，并校验二进制哈希、夹具、测试器退出码和元数据。
- 最终 `make check` 和 `make inventory` 通过；默认忽略的其他历史读取器和 Go 浮点 oracle 未逐项重跑，v44 旧 reader 的拒读已另行验证。

### 2026-11-11 — 视图 SELECT 转授子集

- 普通角色可对具体视图、库通配或全局范围的 SELECT 凭 `WITH GRANT OPTION` 在相同或更窄范围转授，支持继承和副角色；表通配授权不混入视图，撤权及重复授权的选项变化按隔离 MO 实测生效。视图创建者身份不能替代显式转授权；显式视图 OWNERSHIP/ALL、非管理员撤权及完整视图仍缺失，见 [ADR 0075](docs/adr/0075-view-select-grant-option.md)。
- 选项与视图授权在同一事务中持久化并校验；首次有效写入升级 redb v44。真实 v43 数据升级、原有授权保留、重启和旧 reader 拒读，以及提交边界故障注入和进程强杀通过。升级前需一致备份，暂不支持在线降级；真实断电、满盘和完整迁移回退未测，无新增依赖或 ABI。
- 未改 `role_inherited_table_view_wgo.sql` 从 24/2/0/0 到 26/0/0/0，测试器返回 0。29 文件共 8 通过、21 失败、24 条上游忽略、0 异常、0 文件级未执行；五份既有通过的权限及用户名文件继续通过，详见[原始回归](docs/mo-regression.md#视图-select-转授阶段复测)和[机器证据](experiments/results/2026-11-11-view-select-grant-option-macos-arm64.json)。
- 34 步隔离 MO/JDBC 对照差异从 13 降至 0；21 步所有权实验仍有 4 处差异。只比较状态、首值、错误码及 SQLSTATE；镜像与固定源码是否同版 Unverified。初次编译需补闭包参数生命周期，首次 `make check` 因 Clippy 的条件嵌套失败，均已修正并重跑。
- 最终 `make check` 与 `make inventory` 通过；默认忽略的其他历史读取器和 Go 浮点 oracle 未逐项重跑。首次候选版本与最终构建哈希不同，已以最终产物重新执行升级、官方回归和隔离对照。

### 2026-11-11 — 单项表权限转授子集

- 普通角色可在具体表、当前库/指定库及全局范围，基于单项 SELECT/INSERT/UPDATE/DELETE/TRUNCATE 的 `WITH GRANT OPTION` 转授；支持角色继承、副角色和混合权限，作用域不足或缺少任何一项时拒绝。重新无选项授权会去掉选项，上游撤权不级联已转授权限。视图自身转授、非管理员撤权及完整权限仍缺失，见 [ADR 0074](docs/adr/0074-individual-table-grant-option.md)。
- 新增的选项记录与实际授权在同一事务提交，启动拒绝损坏或孤儿选项；首次有效单项转授选项升级 redb v43，真实 v42 数据升级、重启及旧 reader 拒读通过。升级前需一致备份，暂不支持在线降级；故障注入、进程强杀、跨租户和对象清理已覆盖，真实断电、满盘及完整迁移回退未测；无新增依赖或 ABI。
- 未修改 `grant_privs_role.sql` 从 156/70/0/0 到 160/66/0/0，`role_inherited_table_view_wgo.sql` 从 21/5/0/0 到 24/2/0/0，均仍失败。29 文件共 7 通过、22 失败、24 条上游忽略、0 异常、0 文件级未执行；五份既有通过的权限及用户名文件继续通过，详见[原始回归](docs/mo-regression.md#单项表权限转授阶段复测)和[机器证据](experiments/results/2026-11-11-individual-grant-options-macos-arm64.json)。
- 隔离 MO/JDBC 40 步差异从 17 降至 0，另 26 步边界无差异，均无未执行；仅比较执行状态、首值、错误码及 SQLSTATE，镜像和固定源码是否同版 Unverified。首次定向测试因测试辅助函数接收 `&Engine` 而编译失败，改为 `&Arc<Engine>` 后通过；边界实验脚本把步骤数误写为 27，修正为 26 后重跑。
- `make check`（含 Rust 格式、clippy、默认测试及 Go race/vet）和 `make inventory` 通过；默认忽略的其他历史读取器与 Go 浮点 oracle 未全部单独运行。

### 2026-11-11 — 单项截表权限授撤子集

- 普通角色可按具体表、当前库/指定库或全局范围授撤 `TRUNCATE`，与现有表数据权限混合授权；真实截表判权检查当前及继承角色，撤权生效，对象或角色删除清理对应记录。单项转授选项、视图权限和完整授权仍未实现。[ADR 0073](docs/adr/0073-truncate-privilege.md)记录 MO、PostgreSQL/MySQL 参考与取舍。
- 对存在的角色首次执行支持的单项授撤会升级至 redb v42，撤权即使原无记录也可能升级；真实 v41 数据升级、重启及旧 v41 程序拒读通过。升级前需一致备份，不支持在线降级；无新增依赖或 ABI。混合授撤/批量角色的提交前后故障注入和进程强杀、跨租户及对象清理测试通过；真实断电、满盘和完整迁移回退未测。
- 未修改 `role3.sql` 从 107/93/0/0 变为 112/88/0/0，`grant_privs_role.sql` 从 154/72/0/0 变为 156/70/0/0，均仍失败；五份既有通过的权限及用户名文件继续通过。28 份文件合计 7 份通过、21 份失败，24 条上游忽略、0 异常、0 文件级未执行，完整结果见[回归记录](docs/mo-regression.md#单项截表授权阶段复测)和[机器证据](experiments/results/2026-11-11-truncate-privilege-macos-arm64.json)。
- 隔离 MO/JDBC 31 步差异从 18 降至 1，未执行为 0；仅比较状态、首值、错误码及 SQLSTATE，镜像与固定源码是否同版 Unverified。首版遗漏单项语法分支导致撤权失败，修复后重测；首条定向命令因 `--exact` 未使用全名匹配到 0 条，已改用正确筛选重跑。`make check`、`make inventory` 通过；默认忽略的其他历史读取器及 Go 浮点 oracle 未全部单独运行。

### 2026-11-11 — 列目录隔离实验

- 使用隔离的 MO 4.2.8 与当前二进制、合成数据和 JDBC 比较列目录：25 步中 11 处不同，无未执行；MO 暴露隐藏行身份列，系统表的真实列序也不同于当前部分投影。[实验记录](experiments/results/2026-11-11-column-catalog-probe-macos-arm64.json)和 [ADR 0071](docs/adr/0071-relation-catalog.md#列目录后续实验)列明语句、参考、比较范围和后续约束。镜像与固定源码是否同版 Unverified。
- 当前行身份仅用于存储，未注册 `mo_columns`，避免伪造或静默遗漏列；未改变实现、存储格式、ABI 或原始回归结果。上阶段 `make check` 和 `make inventory` 已通过，本次仅记录实验，未重复构建。

### 2026-11-11 — 带引号角色名子集

- 在创建、删除、改名、角色及权限授撤和会话切换中支持带引号的现有 ASCII 角色名；角色来源折叠大小写，用户接收方保留现有大小写规则，并复用实际授权、成员和租户边界。`$`、点、Unicode 等角色名及完整错误和管理员角色切换仍缺失。无新增依赖、磁盘格式或 ABI；参考与取舍见 [ADR 0072](docs/adr/0072-quoted-roles.md)。
- 未改 `inner_object.sql` 从 40/72/16/52 变为 72/92/16/0，仍失败：原 52 条连接阻塞中 22 条匹配、30 条不一致，另有 10 条原失败转为匹配。`create_role.sql` 从 48/57/0/0 变为 54/51/0/0，仍失败；五份既有通过的权限和用户名文件继续通过。26 份文件共 7 份通过、19 份失败，24 条上游忽略，异常、文件未执行和预备/清理错误均为 0。完整摘要和逐行转换见[回归记录](docs/mo-regression.md#带引号角色阶段复测)与[机器证据](experiments/results/2026-11-11-quoted-roles-macos-arm64.json)。
- 隔离 MO/JDBC 37 个参考步骤差异由 32 降至 10；初次扩展实验因旧版连接失败未捕获而中断，补充记录后重跑。首次原始回归中两个文件误用了 fixture 夹具，核对后均以基线 root 夹具另起标签重跑。镜像与固定源码是否同版 Unverified，完整 MO 套件、迁移回退及同负载资源比较未执行。
- `make check`、`make inventory` 和角色授权、撤销、跨租户、重启定向测试通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行。

### 2026-11-11 — 数据库和关系系统目录只读子集

- 从实际数据库、表和视图状态投影 `mo_database.account_id/datname` 与 `mo_tables.account_id/reldatabase/relname/relkind`；系统租户在获得授权后可查询各租户，普通租户仅可查看自身及共享系统目录。其余列、`SELECT *` 和完整结果元数据明确拒绝，`mo_columns` 等尚未实现的表不会伪造；扫描设有预算，超限明确失败。[ADR 0071](docs/adr/0071-relation-catalog.md)记录 MO、PostgreSQL 和 MySQL 的参考与取舍。
- 系统租户对两张目录表的具体授权或撤权首次生效时升级至 redb v41；真实 v40 数据升级、重启与旧版拒读，以及提交边界故障注入和进程强杀通过。升级前需一致备份，不支持在线降级；历史物理同名库继续优先，不自动覆盖。无新增依赖或 ABI；真实断电、满盘、完整迁移和回退未验证。
- 26 份未改原始文件中 7 份通过、19 份失败；24 条上游标记忽略，`inner_object.sql` 因角色连接阻塞有 52 条未执行并由测试器计为异常；未执行文件、预备/清理错误和超时均为 0。`inner_object.sql` 从 39/73/16/52 变为 40/72/16/52，五份既有通过文件继续通过。详情见[回归记录](docs/mo-regression.md#库表目录阶段复测)及[机器证据](experiments/results/2026-11-11-relation-catalog-macos-arm64.json)。
- 隔离 MO/JDBC 42 步差分从 18 降至 2，剩余均为 `mo_columns` 未实现；比较状态、错误码、SQLSTATE、列名和小结果集全部行，不比较完整字段元数据，镜像与固定源码是否同版 Unverified。初次实验确认现有内核不支持显式事务内 DDL，测试改为验证其拒绝及目录不变，未声称支持 DDL 回滚。
- `make check` 和 `make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行，v40 旧程序拒读 v41 已另行验证。

### 2026-11-11 — ALTER TABLE 授权与可空列子集

- 支持数据库级 ALTER TABLE 权限授撤、继承与有限转授，以及单个可空列的 ADD、FIRST/AFTER；旧行、主键列序和依赖的嵌套通配视图在同一事务更新。非空、非 NULL 默认、多列、DROP/MODIFY 和在线大表变更仍缺失，冲突和预算超限明确拒绝。[ADR 0070](docs/adr/0070-alter-table-add-column.md)记录 MO、SQLite 和 PostgreSQL 的参考与取舍。
- 对已有角色执行该权限授撤升级至 redb v40；真实 v39 数据升级、新版重启和旧版拒读通过。升级前需一致备份，不支持在线降级；授权和表结构/旧行/嵌套视图的提交边界注入错误与进程强杀通过。真实断电、满盘、完整迁移和回退未验证；无新增依赖或 ABI。
- 未修改原始 `role.test` 从 152/26/0/0 变为 158/20/0/0，`role3.sql` 从 104/96/0/0 变为 107/93/0/0，均仍失败；原始 DDL 文件从 179/287/6/0 变为 185/281/6/0，复合主键是首个建表阻塞。24 份文件中 7 份通过、17 份失败，8 项为上游标记忽略；异常、未执行文件及预备/清理错误为 0。完整摘要见[回归记录](docs/mo-regression.md#alter-table-阶段复测)和[机器证据](experiments/results/2026-11-11-alter-table-macos-arm64.json)。
- 隔离 MO/JDBC 21 步授权和加列差分为 0；19 步位置、嵌套视图及错误实验保留 1 处差异（非空列），镜像与固定源码是否同版 Unverified。初次视图差分发现底表加列使通配视图失效，补充事务维护后重测；初次编译错误已修复。完整 MO 能力及替换门禁未完成。
- `make check` 和 `make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行，v39 旧程序拒读 v40 已另行验证。

### 2026-11-11 — 密码历史策略和用户 host

- 支持租户级密码历史次数与重用间隔、真实创建/改密校验、重启保留与用户/租户删除清理；拒绝操作不改变当前凭据。`CREATE USER name@host` 持久化实际 host，并从 `mo_user.user_host` 只读投影；重用历史验证器不对 SQL 公开。参考和差异见 [ADR 0069](docs/adr/0069-password-history.md)。
- 未改的 `password_reuse.sql` 从 5/102/0/0 变为 83/24/0/0，24 项均为敏感历史列未实现；`alter_user_password.sql` 从 64/6/0/0 变为 65/5/0/0。23 份原始文件中 7 份通过、16 份失败；`operate_catalog.sql` 有 2 条上游标记忽略，其余忽略、异常、文件级未执行及预备/清理错误均为 0，详见[原始回归](docs/mo-regression.md#密码历史与-host-阶段复测)及[机器证据](experiments/results/2026-11-11-password-reuse-macos-arm64.json)。
- 密码历史使用现有无盐双 SHA-1 验证器而非现代抗离线猜测哈希；数据库文件和备份需按敏感凭据保护。每用户历史超过 4096 条或 1 MiB 显式失败。完整密码管理和目录列仍缺失；并未更改原始预期或伪造列值。
- 首次设置历史变量或创建非默认 host 用户升级至 redb v39；两条真实 v38→v39 路径的重启及旧版拒读、提交前后注入失败及进程强杀通过。升级前需一致备份，不支持在线降级；无 ABI 或依赖变更，真实断电、满盘及完整迁移回退未测。
- 隔离 MO/JDBC 密码历史 26 步差异从 16 降至 0，host 19 步为 0，只比较状态、错误码、SQLSTATE 和首值；镜像与固定源码是否同版 Unverified。最终 `make check`、`make inventory` 通过；其他默认忽略的历史读取器及 Go 浮点 oracle 未全部单独运行。
- 首次全量检查因旧版升级实验共享 `target` 而链接了旧归档，已隔离历史构建并重建，最终二进制 SHA 与全部原始用例及探针一致。初次汇总脚本误读旧目录，另一次升级实验输出文件重名；修正后分别重跑并核验摘要。


### 2026-11-11 — 账号和角色系统目录只读子集

- 从真实身份状态按租户投影 `mo_role.role_name`，系统租户投影 `mo_account.account_name`，沿用授权及撤权检查；完整系统表、其他字段、`SELECT *` 和结果元数据仍未完成。没有新增依赖或 ABI；参考与取舍见 [ADR 0068](docs/adr/0068-account-role-catalog.md)。
- 修复 v37 持久授权虚拟 `mo_user` 后无法重启；首次有效虚拟系统库/表授撤升级至 v38，真实旧数据恢复、新版重启和旧版拒读通过。升级前须一致备份，不支持在线降级；旧物理同名库仍优先，不自动覆盖或迁移。
- 未改 `tenant/role.test` 从 10/1/0/0 变为 11/0/0/0，账号创建、删除及角色创建、删除用例匹配数增加但仍失败。22 份文件中七份通过、十五份失败；`operate_catalog.sql` 两条上游标记忽略，异常、文件级未执行和预备/清理错误均为 0，详见[原始回归](docs/mo-regression.md#账号与角色目录阶段复测)与[机器证据](experiments/results/2026-11-11-account-role-catalog-macos-arm64.json)。
- 隔离 MO 28 步目录探针差异由 18 降至 0，仅比较状态、错误码、SQLSTATE 和首值；镜像与固定源码是否同版 Unverified。重启、角色授权撤销故障注入和进程强杀通过；旧物理库无格式升级路径的前后读写通过，真实断电、满盘、完整迁移及回退未验证。
- 首次重启回归重现旧版虚拟授权校验失败；首版修复又触发 redb 重复打开表，复用现有句柄后通过。首次强杀测试使用未实现的批量默认角色语法，拆成支持的两条建用户语句后通过。
- 最终 `make check`、`make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行，v37→v38 的真实旧程序拒读已另行验证。

### 2026-11-11 — 认证重试和临时锁子集

- 实现租户级失败阈值、临时锁及解锁、真实握手计数和 `mo_user.login_attempts` 只读投影；未知用户和无效角色不计数，现有会话不主动断开。启用策略时认证受单写者约束，长写事务可能令新连接返回 1205；完整密码历史、有效期和分布式认证仍未实现。[ADR 0067](docs/adr/0067-login-retry.md)记录 MO 与 MySQL 参考、已验证语义和限制。
- 首次有效设置重试变量升级 redb 至 v37；真实 v36→v37 升级、重启及旧版拒读通过。Go/Rust ABI 提升至 5.0，4/5 双向交叉链接拒绝；升级前须一致备份，不支持在线降级，无新增依赖。
- 未改 `password_retry.sql` 从 29/7/0/0 改为 35/1/0/0，仍失败；其余 15 份原始文件结果不变，六份通过，忽略、异常、未执行及预备/清理错误均为 0。[回归记录](docs/mo-regression.md#认证重试阶段复测)和[机器证据](experiments/results/2026-11-11-login-retry-macos-arm64.json)保留完整摘要。
- 隔离 MO 49 步重试对照保留 1 处角色错误码差异，另 30 步密码探针无差异；重启、租户隔离、用户重建、认证并发和写竞争、损坏拒读、提交前后故障注入及进程强杀通过。首次网关测试因未选择数据库失败，补充真实 `USE default` 后通过；真实断电、满盘和完整迁移回退未测。
- 最终 `make check`、`make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行，针对 v37 的真实 v36 旧读者拒读已另行验证。

### 2026-11-11 — 租户密码强度策略子集

- 创建用户及改密按租户持久化的 `validate_password` 策略在授权写事务中执行实际校验；支持 LOW/MEDIUM、长度、用户名和字符条件，真实文本与预处理协议返回变量元数据。未持久化密码明文，拒绝消息不回显密码；这与部分 MO 错误文案有明确差异。[ADR 0066](docs/adr/0066-password-validation.md)记录参考、取舍和限制。
- 首次有效设置升级 redb 至 v36；真实 v35 数据读取、升级、重启及旧版拒读已验证，升级前须一致备份，不支持在线降级。新增 Apache-2.0 `unicode-general-category` 1.1.0；未改变 ABI，真实断电、满盘及完整迁移回退未测。
- 未改原始 `password_management_system_variable.sql` 从 0/48/0/0 变为 48/0/0/0，测试器与包装命令均返回 0；创建和改密策略文件从 29/30、8/23 分别变为 47/12、18/13，仍失败。16 份守护用例及失败/忽略/异常等见[原始回归](docs/mo-regression.md#密码强度策略阶段复测)。登录重试和历史策略尚未实现。
- 初次完整门禁发现模块依赖环，修复后通过；追加变量名支持后 Clippy 检出重复分支，已合并并重测。提交前后注入失败及进程强杀测试通过；默认忽略的历史读取器和 Go 浮点 oracle 未全部单独运行。

### 2026-11-11 — 调用者视图子集

- 增加会话级视图安全模式，持久化 INVOKER；嵌套调用按同一活跃角色检查整条权限链，定义者节点切换至定义角色，撤权即时生效。[ADR 0065](docs/adr/0065-invoker-views.md)记录 MO 与竞品参考、角色拼接实验及剩余安全差异。
- 首次有效创建调用者视图升级 redb v35；真实 v34 数据的回滚、升级、重启和旧版拒读通过，升级前需一致备份，不支持在线降级。未引入新依赖；实际断电、满盘和通用迁移回退未测。
- 未修改 `grant_view.sql` 从 45/11/0/0 改为 48/8/0/0，`grant_view_nested_security.sql` 从 62/5/0/0 改为 65/2/0/0，仍失败；`view.test` 仍为 62/39/0/0。五份原本通过的权限文件继续通过，十份文件忽略、异常、未执行及预备/清理错误均为 0；详见[原始回归](docs/mo-regression.md#调用者视图阶段复测)。

### 2026-11-11 — 定义者视图对象及读取子集

- 支持单个有限 SELECT 视图的创建、删除、动态读取，以及视图 SELECT 的具体和通配授撤；对嵌套视图逐层在相同快照检查定义角色权限。表与视图的通配授权隔离，删除角色、库、租户和回滚均清理或保留相应事务状态。依赖列名/类型变化明确拒绝；完整 SQL、INVOKER、视图转授、ALTER VIEW、完整元数据和重绑定仍未实现。参考与取舍见 [ADR 0064](docs/adr/0064-definer-view-slice.md)。
- 首次有效创建视图或视图 SELECT 授权升级至 redb v34；真实 v33 数据升级、重启和旧版拒读通过，升级前需一致备份，不支持在线降级。无新增依赖或 ABI；提交前后故障注入及进程强杀通过，真实断电、满盘和完整迁移回退未验证。
- 三份未修改视图原 case 仍失败：`view.test` 47/54/0/0 → 62/39/0/0，`grant_view.sql` 37/19/0/0 → 45/11/0/0，`grant_view_nested_security.sql` 55/12/0/0 → 62/5/0/0。`grant_view.sql` 还有 1 次先前匹配变为失败，源于 `SET INVOKER` 未实现后继续创建默认定义者视图；五份原本通过的权限文件仍通过。十份文件忽略、异常、未执行及预备/清理错误均为 0，其他失败和对照见[原始回归](docs/mo-regression.md#定义者视图对象阶段复测)。
- `make check` 通过。初次门禁的模块依赖环、初次 clippy 优先级告警以及初次故障恢复校验重复打开表均已修复并复测；常规测试默认忽略的历史读取器和 Go 浮点 oracle 未全部重跑，v33 旧程序拒读 v34 已另行验证。

### 2026-11-11 — 无前缀系统用户名连接子集

- 普通系统用户可按用户名连接，复用 `sys:user` 的认证、锁定和角色会话，不搜索其他租户；启动用户名仍走原有入口。密码错误、锁定、重启、同名租户隔离及普通用户拒绝启动用户权限经过真实网关验证；删除用户后的连接错误码仍与 MO 不同。[ADR 0063](docs/adr/0063-unqualified-system-user.md)说明参考和边界。
- 未改原始 `grant_view.sql` 从 12/3/0/41 变为 37/19/0/0，`grant_view_nested_security.sql` 从 28/0/0/39 变为 55/12/0/0，均仍失败；先前异常包括连接阻塞及其后未执行语句，不是逐条 SQL 缺陷。`view.test` 仍为 47/54/0/0。五份原先通过的权限文件继续通过，两份角色文件仍分别为 152/26/0/0、104/96/0/0；见[原始回归](docs/mo-regression.md#无前缀系统用户连接阶段复测)。
- `make check` 通过；补充隔离 MO/JDBC 实验及范围见 ADR。

### 2026-11-11 — 视图数据库权限授撤子集

- 支持按数据库或通配范围授撤 CREATE、DROP、ALTER VIEW 权限及 grant option，复用角色继承、副角色和事务授权；撤权生效，删库、角色和租户清理记录。视图对象与 SELECT/依赖授权尚未实现，不能据此声称视图可用。[ADR 0062](docs/adr/0062-view-privileges.md)记录 MO 与竞品参考、实验和取舍。
- 首次有效授撤升级 redb 目录至 v33；真实 v32 程序创建的数据可由新版读取并授撤，新版重启保留数据与转授，旧版拒读 v33。升级前需一致备份，不支持在线降级；无新增依赖或 ABI。
- 未修改的 `role.test` 从 134/44/0/0 改为 152/26/0/0，`role3.sql` 从 95/105/0/0 改为 104/96/0/0，均仍失败；五份已通过文件继续通过。十一份的忽略、异常、文件级未执行及预备/清理错误均为 0；其余失败及首个差异见[原始回归](docs/mo-regression.md#视图数据库权限阶段复测)。
- 隔离 MO/JDBC 32 步授权实验无差异、无未执行；镜像与固定源码是否同版 Unverified。跨租户、删库重建、角色/租户删除、损坏拒读以及批量提交前后故障注入和强杀已验证；断电、满盘及完整迁移回退未测。实验中的编码、夹具和构建失败及修正见 ADR；完整 MO 能力未完成。
- `make check` 和 `make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 通过。常规套件中的旧版本读者用例默认忽略；针对 v33 的真实 v32 旧读者用例已单独运行并通过。

### 2026-11-11 — 租户用户目录只读子集

- 新增受授权的 `mo_catalog.mo_user` 用户名和锁定状态查询，读取同一租户、同一事务快照中的真实身份与锁定记录；授权撤销后立即拒绝，系统库直接写入受限。其他列、`SELECT *` 和完整元数据明确拒绝，其他系统表尚未实现。未新增依赖、存储格式或 ABI；参考、权限边界和取舍见 [ADR 0061](docs/adr/0061-user-catalog-slice.md)。
- 既有用户自建的物理 `mo_catalog` 保持优先，避免升级隐藏数据；其租户不能同时使用虚拟系统目录，仍需显式迁移。独立实验中旧版创建的物理数据经新版读写后旧版仍可重新打开，另一个无冲突租户可查询虚拟目录；这不是通用迁移或降级保证。
- 未修改的 `alter_user_password.sql` 从 57/13/0/0 改为 64/6/0/0、`create_user_default_role.sql` 从 110/17/0/0 改为 111/16/0/0，均仍失败；五份权限及用户名文件连同预备/清理通过，另六份仍失败。十一份文件的忽略、异常、文件级未执行及预备/清理错误均为 0，见[原始回归](docs/mo-regression.md#租户用户目录阶段复测)。
- 补充的隔离 MO/JDBC 39 步从 19 处差异降为 0，无未执行；仅比较状态、错误码、SQLSTATE 及最多两列数据，镜像与固定源码是否同版 Unverified。初次 `cargo check` 缺少导入、初次 `make check` 本地租户测试未包含新系统库，均修正后复测；未修改 MO 原始预期。
- 初次原始回归的清理尝试删除 `mo_catalog` 并各报错一次，包装器漏记了这些错误；已改为读取固定官方测试器的内置库列表，并将删除库失败单列为基础设施错误。重跑 11 份文件后清理错误为 0，SQL 匹配摘要不变；首次错误保留在机器记录中。
- 最终 `make check`、`make inventory` 通过；`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 在包装器修正前通过，之后内核未改动。默认忽略的历史读取器及 Go 浮点 oracle 未逐项重跑，上述隔离旧版→新版→旧版目录实验另行通过。

### 2026-11-11 — 单机提交可见性屏障子集

- 系统启动用户可在独立常量查询中调用 `mo_ctl(...,'synccommit',...)`；单机实现创建 redb 已提交快照作为可见性屏障，不提交或刷新现有事务，其他身份和未支持的命令受限。无新增依赖、磁盘格式或 ABI；参考 MO 和 redb 的取舍见 [ADR 0060](docs/adr/0060-single-node-synccommit.md)。
- 未修改的 `owner.sql`、`owner1.sql`、`role5_inherit.sql`、`role6_createuser.sql` 及其预备/清理均已通过，`create_user_case_sensitive.sql` 继续通过；六份复测文件仍失败。十一份文件的预备/清理错误、忽略、异常和文件级未执行均为 0，详见[原始回归](docs/mo-regression.md#单机提交可见性屏障阶段复测)。
- 补充的隔离 MO/JDBC 28 步差异从 12 降为 7，均为返回值：MO 返回真实 CN 提交时间戳，本实现返回单机快照屏障状态。官方预备/清理没有比较该结果，不能据此声称完整兼容；多 CN 同步及其他 `mo_ctl` 命令仍缺失，镜像与固定源码是否同版 Unverified。`make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 本阶段未单独重跑。
- 初次 JDBC 临时实验因 MO 的多行 JSON 导致输出解析失败，修正转义后通过；首次 `cargo check` 因返回引用的闭包生命周期推导失败，改为具名函数后通过。

### 2026-11-11 — 客户端会话初始数据库子集

- 未指定库的客户端连接从无当前库开始；握手显式选库和 `USE` 仍经原有权限及存在性校验。无当前库的 `SHOW TABLES` 在权限检查后返回 1046，删除当前库后同样生效；`DATABASE()` 保留 MO 实测的空字符串。[ADR 0059](docs/adr/0059-session-default-database.md)记录 MO/MySQL 参考与取舍。
- Go/Rust ABI 提升至 4.1，无磁盘格式或依赖变化。新 Go 拒绝 4.0 内核；4.0 Go/4.1 Rust 的版本及三类身份 JDBC 查询、4.1 Go/4.0 Rust 的启动拒绝已实际交叉链接验证，其他混用路径未验证。
- 未改官方 `create_user_default_role.sql` 从 109/18/0/0 改为 110/17/0/0，仍失败，首处剩余差异为 `mo_catalog` 缺失；四份 SQL 全匹配的权限文件仍被 `mo_ctl` 预备/清理阻塞。大小写用例完整通过，其他文件及失败/忽略/异常见[原始回归](docs/mo-regression.md#客户端会话缺省库阶段复测)。隔离 JDBC 33 步差异从 9 降至 0，无未执行；`make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过，默认忽略的其他历史读取器和 Go 浮点 oracle 未单独重跑。
- 初次临时 JDBC 实验因遗漏 `CheckConnect` 辅助类超时，补齐后复测通过；初次租户连接测试因驱动 DSN 将用户名中的冒号当作分隔符而失败，改用结构化连接配置后通过。

### 2026-11-11 — 用户名标识符子集

- 用户名创建、删除、角色授撤、锁定和登录支持经验证的 `$`、点、斜杠、Unicode 等名称；普通/反引号名称折叠，单引号名称保留大小写，登录按目录名称精确匹配。系统启动用户与仅大小写不同的单引号用户可共存。
- 固定使用 Apache-2.0 的 `unicode-case-mapping` 0.5.0 / Unicode 15；1,112,064 个 Unicode 标量与本机 Go 1.25.7 逐个比较一致。首次存储旧格式不支持的用户名升级至 redb v32，真实 v31 程序拒读；升级前需一致备份，不支持在线降级，无新增 ABI。
- 未改官方 `create_user_case_sensitive.sql` 从 5/12/0/0 改为 17/0/0/0，测试器及包装命令返回 0；其他 10 份原始文件仍失败或因 `mo_ctl` 预备/清理阻塞，详见[原始回归](docs/mo-regression.md#用户名标识符阶段复测)。
- 77 步 MO/JDBC 同标签差异从 71 减为 17；扩展后的 91 步余 23 处，均无未执行。已验证跨租户、重启、v31 升级/旧读取器拒读以及提交前后故障注入和强杀；未知用户错误码、空反引号、超长名称冲突错误、控制字符和全部 MO 能力仍有缺口，镜像和源码版本等价 Unverified。[ADR 0058](docs/adr/0058-user-identifiers.md)记录取舍。

记录实际交付。日期使用 Asia/Shanghai；未实现能力记录在能力矩阵和路线图中。
每次变更都应补充用户可见变化、验证、已知限制以及格式/接口兼容性影响。

## [Unreleased]

### 2026-11-11 — 用户永久锁定子集

#### Added / Changed

- 支持普通用户、租户初始管理员及系统启动用户的 `ALTER USER ... LOCK/UNLOCK`，锁定拒绝新连接而保留已有连接；授权检查、密码组合、身份删除及租户隔离见 [ADR 0057](docs/adr/0057-user-lock.md)。非空密码与 LOCK 组合拒绝，UNLOCK 组合仅解锁。
- 首次永久锁定升级 redb 目录到 v31，真实 v30 程序拒读；升级前需一致备份，不支持在线降级。无新增依赖或 ABI。

#### Validation / Limitations

- 未改的 `alter_user_password.sql` 从 52/18/0/0 改为 57/13/0/0，仍失败；两份新增密码策略原始文件为 29/7/0/0 与 8/23/0/0，均失败。四份原始文件 SQL 全匹配但被 `mo_ctl` 预备/清理阻塞；详见[原始回归](docs/mo-regression.md#用户锁定阶段复测)。
- 隔离 MO/JDBC 60 步差异从 28 降为 2，剩余系统用户目录；镜像与固定源码是否同版 Unverified。三种身份锁定/解锁的故障注入、提交前后强杀、重启和跨租户隔离，损坏/孤儿拒读及真实 v30 数据升级/旧程序拒读 v31 已验证；真实断电、满盘及跨进程握手并发未测。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 已执行；除单独执行的 v30 旧读取器外，默认忽略的其他历史读取器和 Go 浮点 oracle 本阶段未单独重跑。临时锁、重试计数、用户系统目录和其他 ALTER USER 选项仍缺失。

### 2026-11-11 — 库表 OWNERSHIP 授撤子集

#### Added / Changed

- 支持对具体库表和通配范围向普通角色或 public 授撤 OWNERSHIP，参与实际操作、继承、副角色和有限转授；数据库所有权不再错误地赋予 CONNECT，也不包含他人表的数据权限。账户和函数对象按 MO 拒绝；视图仍明确不支持。[ADR 0056](docs/adr/0056-ownership-grants.md)记录源码参考、竞品取舍与范围。
- 有效授撤升级 redb 目录到 v30，旧 v29 程序拒读；升级前需一致备份，不支持在线降级。无新增依赖或 ABI。

#### Validation / Limitations

- 未改的 `role.test` 从 131/47/0/0 改为 134/44/0/0，`role3.sql` 从 73/127/0/0 改为 95/105/0/0，均仍失败；其余七份原始文件和 `mo_ctl` 阻塞见[原始回归](docs/mo-regression.md#ownership-授撤阶段复测)。忽略、异常、文件级未执行均为 0。
- 隔离 MO/JDBC 113 步实验差异从 63 降为 4，均涉及尚不支持的视图；镜像与固定源码是否同版 Unverified。真实 v29 数据升级、旧程序拒读、损坏目录、跨租户、删库重建及授撤多角色故障注入/强杀通过；实际断电和满盘未测。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 已执行；除单独执行的 v29 旧读取器外，默认忽略的其他历史读取器和 Go 浮点 oracle 本阶段未单独重跑。初次故障测试发现启动时重复打开元数据表，首次 Clippy 发现表达式优先级及参数数目问题，均已修复并复测。

### 2026-11-11 — 用户 DDL 拒绝边界

#### Changed

- 对已支持的多用户改密列表先检查 ALTER USER 权限，再按 MO 拒绝，不修改任何用户凭据；密码中的逗号仍按字符串处理。补齐不存在用户的改密错误，以及系统与普通租户各自管理员默认角色对普通用户的拒绝，跨租户管理员角色报不存在。[ADR 0055](docs/adr/0055-user-ddl-boundaries.md)记录参考和取舍；无新增依赖、存储格式或 ABI。

#### Validation / Limitations

- 未修改的 `alter_user_password.sql` 从 48/22/0/0 改善到 52/18/0/0，仍失败；`role6_createuser.sql` 从 22/1/0/0 改善到 23/0/0/0，测试器返回 0，但 3 个 `mo_ctl` 预备/清理错误使包装器仍返回 1。其余七份原始权限文件、忽略/异常和阻塞见[原始回归](docs/mo-regression.md#用户-ddl-拒绝边界阶段复测)。
- 隔离 MO/JDBC 21 步对照从 8 处差异降为 0，比较状态、错误码、SQLSTATE、文案及重连；镜像与固定源码是否同版 Unverified。账号锁定/解锁、用户系统目录、密码策略和复杂用户选项仍未实现。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过；默认忽略的历史读取器与 Go 浮点 oracle 本阶段未单独重跑。

### 2026-11-11 — 权限拒绝错误对齐

#### Changed

- 将已实现权限检查的通用拒绝消息对齐 MO，保留 20101/HY000 及原有鉴权范围；具体错误仍按各自路径返回。参考 MO 与竞品错误约定及实验边界见 [ADR 0054](docs/adr/0054-privilege-denial.md)。无新增依赖、存储格式或 ABI。

#### Validation / Limitations

- 未改的 `owner.sql`、`owner1.sql`、`role5_inherit.sql` 原始 SQL 对照分别为 37/0/0/0、21/0/0/0、118/0/0/0，官方测试器返回 0；但预备/清理有 11、6、2 个 `mo_ctl` 错误，包装命令返回 1 并标记阻塞，不能算完整通过。其余六个原始权限文件仍失败，详见[原始回归](docs/mo-regression.md#权限拒绝错误阶段复测)。
- 隔离 MO/JDBC 实验由 10 处差异降为 1 处，剩余 `SET ROLE` 的专用错误；比较首列及错误码、SQLSTATE 和文案，镜像与固定源码是否同版 Unverified。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过；默认忽略的历史读取器和 Go 浮点 oracle 本阶段未单独重跑。

### 2026-11-11 — 账号管理权限转授子集

#### Added / Changed

- 普通角色支持账号级 `CREATE/DROP/ALTER USER/ROLE` 单项及混合 `WITH GRANT OPTION`；按发起者实际启用角色与带选项的继承路径检查，重复普通授权清除相应转授选项，来源撤权不级联已转出的独立授权。权限与选项在同一事务内修改，删除角色或租户时清理。范围、MO 与竞品参考和取舍见 [ADR 0053](docs/adr/0053-account-management-grant-option.md)。
- 首次使用该转授选项升级 redb 存储至 v29，旧 v28 程序拒绝打开；升级前需一致备份，不支持在线降级。无新增依赖或 ABI。

#### Validation / Limitations

- 九个未修改 MO 原始权限文件仍全部失败，匹配数与上一阶段相同；忽略、异常、文件级未执行及预备/清理 `mo_ctl` 错误见[原始回归](docs/mo-regression.md#账号管理权限转授阶段复测)。
- 40 步账号转授实验差异从 19 降为 0，34 步混合授权实验差异从 6 降为 0；仅比较执行状态及错误码/SQLSTATE，参考镜像与固定源码是否同版 Unverified。v28 数据升级、真实旧程序拒读、损坏目录拒读、故障注入和强杀通过；实际断电、满盘及完整测试集未测。
- 包含 CONNECT/SHOW DATABASES 的混合授权仍拒绝 `WITH GRANT OPTION`，其他权限转授、内置角色和完整权限语义仍未完成。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过；除单独执行的 v28 旧读取器外，默认忽略的历史读取器和 Go 浮点 oracle 未重跑。

### 2026-11-11 — 账号混合权限授撤子集

#### Added / Changed

- 支持在一条账号级语句中组合 `CONNECT`、`SHOW DATABASES`、`CREATE/DROP/ALTER USER/ROLE`，向多个普通角色授予或撤销，`REVOKE IF EXISTS` 跳过缺失角色。权限、角色及操作者在同一写事务中检查；错误或取消不留下部分授权。[ADR 0052](docs/adr/0052-mixed-account-privileges.md)记录 MO 和竞品参考、隔离实验及范围。
- 无新增依赖、存储编码或 ABI；操作按已有权限所需的版本门槛升级目录。既有 v28 数据不能由 v27 读取，升级前仍需一致备份。

#### Validation / Limitations

- 九个未修改原始权限文件均失败；`alter_user_password.sql` 从 40/30/0/0 变为 45/25/0/0，`create_user_default_role.sql` 从 98/29/0/0 变为 99/28/0/0，其余汇总不变。预备/清理 `mo_ctl` 错误、忽略、异常和文件级未执行分别见[回归记录](docs/mo-regression.md#账号混合权限阶段复测)。
- 34 步隔离 MO/JDBC 对照从 22 处差异降为 6 处，均涉及账号管理权限转授；只比较执行状态和错误码/SQLSTATE，镜像与固定源码是否同版 Unverified。多权限多角色注入故障/强杀和真实 v27 旧数据的授撤往返通过；实际断电、满盘、v28 降级及完整测试集未测。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 和 `make inventory` 通过；常规测试中要求单独指定旧版二进制的历史格式测试仍标记为忽略。
- 账号管理单项 `WITH GRANT OPTION` 和其他混合权限仍未实现；带选项的混合授权明确拒绝。初次故障测试的 `--exact` 过滤器未匹配任何测试，已改用目标过滤器实际运行。

### 2026-11-11 — 事务截表子集

#### Added / Changed

- 支持普通表的 `TRUNCATE [TABLE]`，按表所有权或表级 ALL 检查权限，保留表定义及其他角色授权；事务可回滚，自增列重置至 1。参考 MO、PostgreSQL 和 MySQL 的语义及取舍见 [ADR 0051](docs/adr/0051-truncate-table.md)。
- 通过已有 redb 主事务和独立序列对象实现原子切换，不新增依赖、存储格式或 ABI；两个持久化文件仍须一起备份，v28 授权数据无法由 v27 读取。

#### Validation / Limitations

- 16 个未修改官方原始文件均失败：`owner.sql` 从 32/5/0/0 变为 34/3/0/0，截表权限文件从 27/9/0/0 变为 29/7/0/0，事务截表文件从 14/24/0/0 变为 19/19/0/0。`truncate_table_2.sql` 有 3 条上游 issue 忽略，其余文件忽略为 0；预备/清理 `mo_ctl` 错误、异常及文件级未执行分别记录，详见[原始回归](docs/mo-regression.md#事务截表阶段复测)。
- 45 步隔离 MO/JDBC 对照无差异、无未执行，只比较首行首列、状态及错误码/SQLSTATE；镜像与固定源码是否同版 Unverified。主事务/序列切换检查点故障注入和进程强杀、真实 v27 数据往返、权限撤销、回滚及重启通过；真实断电、满盘及大表未测。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过；完整 MO 测试集未运行。截表受 16 MiB/10 万行扫描预算限制，单独 `GRANT TRUNCATE`、视图/外键/索引及完整 DDL 尚未实现。

### 2026-11-11 — 表级 ALL 授权子集

#### Added / Changed

- 支持向普通角色按具体表、当前库和全局通配符授撤 `ALL ON TABLE`；表所有者或持该范围转授选项的角色可在范围内转授 ALL 及已支持的单项表数据权限，支持继承和启用的副角色。ALL 与单项权限分开撤销，删除对象清理相关记录；[ADR 0050](docs/adr/0050-table-all.md)记录参考、权限边界和取舍。
- 首次对有效目标授撤将 redb 目录提升至 v28；真实 v27 程序拒绝打开，缺表、非法标记和旧格式意外出现新表均拒读。无新增依赖或 ABI；升级前需一致备份，不支持在线降级。

#### Validation / Limitations

- 九个未改官方原始权限文件仍全部失败；`role.test` 从 121/57/0/0 变为 131/47/0/0，`role3.sql` 从 68/132/0/0 变为 73/127/0/0，`owner.sql` 从 30/7/0/0 变为 32/5/0/0，其余汇总不变。预备/清理的 `mo_ctl` 错误、异常、忽略及文件级未执行分别记录，见[回归记录](docs/mo-regression.md#表级-all-阶段复测)。
- 表级 ALL 86 步隔离 MO/JDBC 对照从 45 处差异降至 0，单项表权限 64 步复测无差异，均无未执行；前者只比较状态及错误码/SQLSTATE，后者比较首行及错误码/SQLSTATE，镜像与固定源码是否同版 Unverified。跨租户、重启、删表重建、损坏目录、批量授撤故障注入和强杀、真实旧程序拒读通过；实际断电、满盘未测。单项表权限的转授选项、TRUNCATE、关联查询权限和完整权限仍缺失。
- 首次 `make check` 因 Clippy 要求明确表达式优先级而失败，已补括号；`make check` 重跑、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 和 `make inventory` 通过。门禁后补充了 v27 数据库 ALL 升级至 v28 仍保留授权的目标测试并通过；除单独执行的 v27 reader 外，默认忽略的历史读取器和 Go 浮点 oracle 未重跑。

### 2026-11-11 — 数据库级 ALL 授权子集

#### Added / Changed

- 支持普通角色按具体库、`*` 和 `*.*` 授予、撤销及条件撤销 `ALL ON DATABASE`，并支持继承、副角色与范围内有限转授。覆盖已实现的建表、删表和查看表；不授予连接、删库或其他角色持有的表数据权限。参考与作用域取舍见 [ADR 0049](docs/adr/0049-database-all.md)。
- 首次对有效目标授撤将 redb 目录提升至 v27；真实 v26 程序拒绝打开，旧格式的新权限位及孤立选项拒读。无新增依赖或 ABI；升级前需一致备份，不支持在线降级。

#### Validation / Limitations

- 九个未改 MO 原始权限文件仍全部失败；`role.test` 从 115/63/0/0 变为 121/57/0/0，`role3.sql` 从 65/135/0/0 变为 68/132/0/0，其余汇总不变。预备/清理的 `mo_ctl` 错误、异常、忽略及文件级未执行分别记录，详见[回归记录](docs/mo-regression.md#数据库级-all-阶段复测)。
- 库级 ALL 62 步和账号级 ALL 69 步隔离 MO/JDBC 对照均无差异、无未执行；仅比较状态及错误码/SQLSTATE，镜像与固定源码是否同版 Unverified。跨租户、重启、删库并同名重建、损坏目录、批量授撤故障注入和强杀、真实旧程序拒读通过；真实断电、满盘未测。表级 ALL、视图、其他权限转授及完整库权限仍未完成。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 和 `make inventory` 通过；补充的删库重建断言在独立目标测试中通过。除单独执行的 v26 reader 外，默认忽略的历史读取器和 Go 浮点 oracle 未重跑。

### 2026-11-11 — 账号级 ALL 授权子集

#### Added / Changed

- 支持普通角色的 `GRANT/REVOKE [IF EXISTS] ALL ON ACCOUNT *`，并检查账号管理、角色成员、建库/删库和目录访问；支持继承、副角色和账号 ALL 的有限转授。账号级 ALL 不自动授予库表权限，单项权限和 ALL 可独立撤销，具体范围和参考见 [ADR 0048](docs/adr/0048-account-all.md)。
- 首次对有效目标授撤将 redb 目录提升至 v26；真实 v25 程序拒绝打开，旧格式的新权限位及孤立选项拒读。无新增依赖或 ABI；升级前需一致备份，不支持在线降级。

#### Validation / Limitations

- 九个未改 MO 原始权限文件仍全部失败；`role.test` 从 113/65/0/0 变为 115/63/0/0，`role3.sql` 从 64/136/0/0 变为 65/135/0/0，其余汇总不变。预备/清理的 `mo_ctl` 错误、异常、忽略及文件级未执行分别记录，详见[回归记录](docs/mo-regression.md#账号级-all-阶段复测)。
- 隔离 MO/JDBC 的账号 ALL 69 步和角色管理 57 步对照均无差异、无未执行；仅比较执行状态或首行及错误码/状态，镜像与固定源码是否同版 Unverified。跨租户、重启、损坏目录、批量授撤故障注入和强杀、真实旧程序拒读通过；真实断电、满盘未测。数据库级 ALL、public 自定义授权、其他权限的转授选项和完整权限语义仍未完成。
- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 和 `make inventory` 通过；补充的去除转授权断言在独立目标测试中通过。
- 初次 `make check` 因旧测试仍预期账号 ALL 不受支持而失败，改为检查仍未实现的数据库 ALL 后重跑。除单独执行的 v25 reader 外，默认忽略的历史读取器和 Go 浮点 oracle 未重跑。

### 2026-11-11 — MANAGE GRANTS 角色管理子集

#### Added / Changed

- 支持账号级 `MANAGE GRANTS` 的普通角色授撤、条件撤权和转授选项，实际角色成员授撤在同一写事务中校验主角色、启用的副角色和继承。该权限不能绕过对其他具体权限的授撤检查；继承链转授要求各边带选项。[ADR 0047](docs/adr/0047-manage-grants.md)记录 MO 源码、竞品和隔离实验取舍。
- 首次授撤该权限升级目录至 v25；旧格式中的新位及没有权限的转授选项拒读，真实 v24 程序拒绝打开 v25。无新增依赖或 ABI，升级前需要一致备份，不支持在线降级。

#### Validation / Limitations

- `make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone` 和 `make inventory` 通过；跨租户、重启、坏目录、授撤前后故障注入和进程强杀、真实旧程序拒读通过。真实断电、满盘未测；除真实 v24 拒读外，默认忽略的其他旧读取器及 Go 浮点 oracle 本阶段未单独运行。
- 九个未改官方原始文件全部仍失败；`role3.sql` 从 62/138/0/0 变为 64/136/0/0，其余八个汇总不变。预备/清理 `mo_ctl` 错误与异常、忽略和文件级未执行分别记录，详见[回归记录](docs/mo-regression.md#角色管理权限阶段复测)。隔离 MO/JDBC 扩展 57 步无未执行，7 步不同与尚未实现的账号级 `ALL` 有关；只比较首行及错误码/状态，镜像与固定源码是否同版 Unverified。
- 账号级 `ALL`、public 自定义授权、其他账号权限转授和完整角色管理仍缺失。首次编译因权限枚举的类型定义报错，修正后通过；初次测试过滤器未匹配到测试，已改用准确过滤器执行。

### 2026-11-11 — ALTER ROLE 权限与改名子集

#### Added / Changed

- 实现账号级 `ALTER ROLE` 授权、撤权及继承，并在同一个写事务内检查后执行 `ALTER ROLE [IF EXISTS] ... RENAME TO ...`。改名保留角色 ID、已有权限和成员关系，同事务更新默认角色与继承引用；旧会话按 ID 识别改名后的角色，旧名称复用不会继承原会话权限。[ADR 0046](docs/adr/0046-alter-role.md)记录参考和取舍。
- 首次授撤该权限升级目录至 v24；新权限位在旧格式中拒读，真实 v23 程序拒绝打开 v24。无新依赖或 ABI，无在线降级；升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；跨租户、并发读与改名、旧名复用、260 个用户的默认角色更新、重启、改名与批量授撤的事务前后故障和进程强杀通过。旧会话查找新角色会扫描其租户角色目录，未做生产规模性能测试；真实断电、满盘未测。除真实 v23 拒读外，默认忽略的其他旧读取器及 Go 浮点 oracle 本阶段未单独重跑。
- 九个未改官方原始文件全部仍失败，`role.test` 从 111/67/0/0 到 113/65/0/0、`role3.sql` 从 60/140/0/0 到 62/138/0/0，其余七个汇总不变。`mo_ctl` 预备/清理错误单列；详见[回归记录](docs/mo-regression.md#角色改名与授权阶段复测)。隔离 MO/JDBC 扩展 47 步无未执行，旧角色名重连被拒绝的错误码有一处差异；仅比较首行及错误码/状态，镜像与固定源码是否同版 Unverified。
- 角色规则、`ALTER ROLE` 权限转授和完整改名语义尚未实现；现有 MO 容器及其数据未动。首次编译遇到模块可见性错误，修正后目标测试又发现旧格式初始化重复，已修复并重测。

### 2026-11-11 — 权限缓存变量与有限缓存

#### Added / Changed

- 实现 `enable_privilege_cache` 的租户全局值、会话值、新连接继承和真实的单表 SELECT 正向授权缓存；关闭时清空并绕过，任何写事务使缓存代数失效，查询身份仍在同一快照复核。会话缓存键有限长且最多一个，其他语句维持实时鉴权；详见 [ADR 0045](docs/adr/0045-privilege-cache.md)。
- 首次修改全局值将 redb 格式提升至 v23，全局值重启恢复，删除租户同事务清理；真实 v22 程序拒绝打开。无新依赖或 ABI，无在线降级，升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；缓存命中/关闭、角色切换、并发写入、撤权、跨租户、重启、坏记录、提交前后故障与进程强杀、真实 v22 读取器拒读通过。真实断电、满盘、跨进程共享写入和性能收益未验证；其他历史旧读取器和 Go 浮点 oracle 的默认忽略项未重跑。
- 九个未改原始权限文件仍全部失败，每个文件仅增加两条与同一缓存开关相关的匹配；异常、未执行和 `mo_ctl` 预备/清理错误见[回归记录](docs/mo-regression.md#权限缓存阶段复测)。48 步隔离对照零差异，仅比较首行及错误码/状态；镜像与源码版本是否一致 Unverified。事务内全局设置、其他权限缓存及 `clear_privilege_cache` 未实现。
- 首次完整门禁被 Clippy 奇偶判断风格阻止，修正后重跑；一次旧版本归档构建覆盖了共享静态库，错误对照已作废，当前程序强制重建后重新执行原始用例和实验。

### 2026-11-11 — 删除权限与转授子集

#### Added / Changed

- 支持普通角色的账号级 `DROP DATABASE` 和数据库级 `DROP TABLE` 授撤、条件撤权、实际删除及有限转授；检查作用域、当前/继承/已启用副角色，账号级转授通过的继承链每条边须带选项。授权与写入在同一事务内检查，删除库或租户时清理相关记录；具体语义和参考见 [ADR 0044](docs/adr/0044-drop-privileges.md)。
- 首次相关授撤将 redb 格式提升至 v22，v21 读取器实测拒绝打开；无新依赖或 ABI，无在线降级，升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；跨租户、删除并重建、重启、坏记录、批量授撤故障注入/强杀恢复及真实 v21 读取器拒读通过；真实断电和满盘未测。默认忽略的其他历史读取器和 Go 浮点 oracle 未重跑。
- 九个未改原始权限用例仍全部失败；`role5_inherit.sql` 从 65/53/0/0 变为 81/37/0/0，`role.test` 从 101/77 变为 109/69，`role3.sql` 从 54/146 变为 58/142，默认角色文件从 90/37 变为 96/31；其他范围和 `mo_ctl` 预备/清理情况见[回归记录](docs/mo-regression.md#删除权限与转授阶段复测)。初版 55 步对照未发现差异，但原始 `role5` 暴露角色链遗漏；扩展实验出现 2 项差异后修复，最终 68 步零差异，仅比较首行与错误码/状态，镜像与固定源码是否同版 Unverified。

### 2026-11-11 — 普通角色转授子集

#### Added / Changed

- 管理员和具有转授资格的普通用户可向普通角色或用户授予角色并携带 `WITH GRANT OPTION`；当前启用角色到目标角色的每条继承边均须带选项，直接成员须启用且自身带选项。上游撤销不回收已转出的成员，再次不带选项授予会取消选项；普通用户不能仅凭转授权撤销成员。原子检查、角色/用户/租户删除清理及取舍见 [ADR 0043](docs/adr/0043-role-grant-option.md)。
- 首次写入角色转授权将 redb 升至 v21；实际 v20 程序拒绝打开，旧格式里意外出现的选项表也拒绝。无新依赖或 ABI，无在线降级，升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；角色链、副角色、批量操作、跨租户、重启、损坏目录、实际 v20 读取器拒读，以及故障注入和进程强杀恢复通过。真实断电和满盘未测；除单独执行的 v20 reader 外，默认忽略的历史读取器和 Go 浮点 oracle 未重跑。首次完整门禁因新增函数参数触发 Clippy 失败，按同文件既有授权方法修正后重跑。
- 九个未改原始权限用例均失败，`role5_inherit.sql` 从 40/78/0/0 变为 65/53/0/0，其他汇总不变；异常、未执行和 `mo_ctl` 预备/清理错误见[回归记录](docs/mo-regression.md#角色转授阶段复测)。31 步角色转授与 38 步建表/角色转授隔离 MO/JDBC 对照均无差异，只比较首行和错误码；镜像与固定源码是否同版 Unverified。其他权限转授、完整功能、迁移回退和同负载资源验收仍未完成。

### 2026-11-11 — 库级建表权限转授子集

#### Added / Changed

- 普通用户可用已启用角色及其继承角色持有的 `WITH GRANT OPTION`，在相同或更窄的库范围授予 `CREATE TABLE`；上游撤权后既有下游授权保留，同一授权再次不带选项授予会去掉转授权。身份、角色、范围与实际写入在同一事务内检查。角色转授和其他权限转授尚未实现，见 [ADR 0042](docs/adr/0042-create-table-grant-option.md)。
- 首次写入选项将 redb 升级至 v20，之后 v18/v19 操作不会降级；实际 v19 程序拒绝打开。无新依赖或 ABI，无法在线降级，升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；作用范围、继承/副角色、撤权、重启、损坏目录、实际 v19 读取器拒读，以及批量授权的故障注入和进程强杀恢复通过。真实断电、满盘未测，除单独执行的 v19 reader 外，默认忽略的历史读取器及 Go 浮点 oracle 未重跑。
- 九个未改原始权限用例仍全部失败，`role5_inherit.sql` 从 32/86/0/0 变为 40/78/0/0，其余汇总不变；预备/清理错误、异常和未执行分别记录在[原始回归](docs/mo-regression.md#库级建表转授阶段复测)。隔离 MO/JDBC 对照 38 步无未执行，其中 4 项角色转授差异；只比较首行和错误码，镜像与固定源码是否同版 Unverified。完整功能、迁移回退和同负载资源验收均未完成。

### 2026-11-11 — 账号管理授权子集

#### Added / Changed

- 管理员可向普通角色授予或撤销账号级 `CREATE/DROP/ALTER USER`、`CREATE/DROP ROLE`，持权用户在相同写事务中检查当前及继承/副角色权限后执行相应操作；撤权立即影响现有连接，保护内置管理员。禁止授予账号创建、删除和修改权限，并支持经角色校验后的对应撤权。对象类型错误按 MO 返回，详情见 [ADR 0041](docs/adr/0041-account-management-grants.md)。
- 首次相关授撤将 redb 目录升级至 v19，修复其后的表授权可能覆盖更高格式版本；实际 v18 程序拒绝打开 v19。无新依赖或 ABI；无在线降级，升级前需一致备份。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；41 步隔离 MO/JDBC 对照无差异。跨租户、继承/副角色、撤权、坏目录、旧 reader 拒读及批量授撤故障注入和进程强杀恢复通过；真实断电、满盘未测。除单独执行的 v18 reader 测试外，其他默认忽略的历史读取器和 Go 浮点 oracle 未重跑。
- 九个未改原始权限用例均失败，`role.test` 从 84/94/0/0 变为 101/77/0/0，`role3.sql` 从 38/162/0/0 变为 54/146/0/0，其余汇总不变；错误、异常、未执行和 `mo_ctl` 预备/清理错误见[回归记录](docs/mo-regression.md#账号管理授权阶段复测)。镜像与固定 MO 源码是否同版 Unverified。public 自定义授权、ALTER ROLE、转授、多权限列表和其他通用权限仍缺失；不具备替换条件。

### 2026-11-11 — 条件撤权子集

#### Added / Changed

- `REVOKE IF EXISTS` 支持已实现的表数据、库级建表/展示、账号级连接/展示/建库权限及角色成员：不存在的目标被跳过，存在目标的权限在原有写事务内撤销；缺失对象、管理员目标和缺失来源角色仍拒绝。建库授权/撤权支持一次操作多个普通角色。无新依赖、存储格式或 ABI，见 [ADR 0040](docs/adr/0040-revoke-if-exists.md)。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；多角色建库授撤的写入和提交边界故障注入、进程强杀及恢复通过。真实断电和满盘未测；默认忽略的旧读取器与 Go 浮点 oracle 未单独重跑。
- 未改原始 `role3.sql` 从 8/192/0/0 变为 38/162/0/0（匹配/不一致/忽略/异常），其他七项权限范围汇总不变；八项均失败且命令返回 1，预备/清理错误和未执行情况另列，见[回归记录](docs/mo-regression.md#revoke-if-exists-阶段复测)。
- 隔离 MO/JDBC 对照 43 步无差异、无未执行；查询只比较首行，镜像与固定源码是否同版 Unverified。初次对照发现普通批量建库撤权错误码不一致，修正后复测通过。初次格式检查因未格式化失败、结果汇总因步数断言错误失败，修正后重跑通过。其他通用权限、public 自定义授权、转授和完整错误仍缺失；迁移回退及同负载资源验收未完成，不能替换现有容器。

### 2026-11-11 — 表数据权限子集

#### Added / Changed

- 管理员可将 `SELECT`、`INSERT`、`UPDATE`、`DELETE` 单项或组合，对具体表、当前库/指定库全部表或全库授予/撤销多个普通角色；执行时在事务快照中检查主角色、继承和已启用的副角色。等价范围保留首次授权的级别；删表、库、角色或租户时在同一事务清理相关授权。无新依赖、ABI 或能力位，见 [ADR 0039](docs/adr/0039-table-data-grants.md)。
- 首次表数据授权或撤权将 redb 升至 v18，旧 v17 读取器拒绝打开。无启动身份的独立内核升级时记录未初始化状态，首次网关启动原子登记身份，名称冲突则拒绝。升级前须一致备份，尚无在线降级。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；跨租户隔离、回滚、重启、损坏记录拒绝、批量授撤及删表/库/角色/租户的故障注入与强杀恢复均通过，实际 v17 读取器拒绝 v18。旧读取器测试首次因相对路径失败，改为绝对路径后通过。真实断电、满盘和大目录压力未测；其他默认忽略的历史读取器与 Go 浮点 oracle 未单独重跑。
- 未改原始 `role.test` 从 42/136/0/0 变为 84/94/0/0，默认角色用例从 77/50/0/0 变为 90/37/0/0；`role3.sql` 首次为 8/192/0/0（匹配/不一致/忽略/异常）。八个原始范围均失败并返回 1，预备/清理错误与未执行情况另列，见[回归记录](docs/mo-regression.md#表数据权限阶段复测)。
- 隔离 MO/JDBC 实验 64 步无差异、无未执行；查询只比较首行，镜像与固定源码是否同版 Unverified。public 自定义授权、转授、`REVOKE IF EXISTS`、列/视图及关联查询授权等仍缺失；迁移回退及同负载资源验收未完成，不能替换现有容器。

### 2026-11-11 — 系统启动用户改密

#### Added / Changed

- 系统启动用户支持 `ALTER USER ... IDENTIFIED BY ...`；持久摘要在每次新握手时读取，支持原有无前缀用户名、`sys:用户名` 与显式 `moadmin`，改密后既有会话继续有效。禁止同名系统用户/角色和删除启动用户；旧目录存在身份冲突时拒绝升级。
- 首次服务启动将目录升级至 v17 并登记用户名与初始摘要；之后 `MORS_PASSWORD` 不覆盖持久密码，`--user` 必须与目录匹配。旧读取器不能打开 v17；Go/Rust ABI 从 3.4 升至 4.0 以阻止旧网关绕过持久改密，部署前应备份并配套升级，详见 [ADR 0038](docs/adr/0038-system-bootstrap-credentials.md)。无新依赖。
- 原始回归脚本新增 `--fixture-user root` 选项，使原样写死 `sys:root` 的用例可以用匹配的系统身份运行；默认仍是 `fixture`，原始 case/result 和测试器预期未修改。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；认证真实重连、重启、并发提交后登录、初始化和改密故障注入与进程强杀、损坏记录拒绝、旧 v16 读取器拒绝 v17，以及 ABI 3.4/4.0 双向交叉链接拒绝通过。真实断电、满盘和已进行握手与改密的并发边界未验证；其他默认忽略的历史读取器和 Go 浮点 oracle 未单独重跑。
- 未改原始 `alter_user_password.sql` 相同 root 夹具前后为 11/14/0/45 → 38/32/0/0（匹配/不一致/忽略/异常），仍失败，预备/清理有 14 次 `mo_ctl` 错误。`role6_createuser.sql` 20/3/0/0、`role.test` 42/136/0/0，其他四项权限原用例同样失败，详情和机器记录见[回归记录](docs/mo-regression.md#系统启动用户改密阶段复测)。
- 隔离 MO/JDBC 16 步有两项显式 `public` 登录差异、1 项依赖该登录的操作未执行；查询只比较首行，镜像与固定源码是否同版 Unverified。完整改密选项与授权、初始库握手、角色和目录等仍有缺口；迁移回退及同负载资源验收未完成，不能替换现有 MO。

### 2026-11-11 — CONNECT 与目录展示授权子集

#### Added / Changed

- 支持管理员对多个普通角色原子授撤账号级 `CONNECT`、`SHOW DATABASES` 和库级 `SHOW TABLES`，支持继承与副角色；`public` 主角色或全部副角色具备内建 CONNECT，`SHOW TABLES` 返回 MO 风格列名。角色/库/租户删除清理相关授权。首次上述授撤升级 redb 格式至 v16，旧读取器拒绝；无新依赖或 ABI，参考与限制见 [ADR 0037](docs/adr/0037-connect-and-show-grants.md)。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；实际 v15 二进制拒绝 v16、损坏记录拒绝、重启、跨租户删除、批量 CONNECT 授撤写入及提交边界的错误注入和进程强杀通过。真实断电、满盘、大规模压力未测；默认忽略的其他历史读取器及 Go 浮点 oracle 未单独重跑。首次编译缺少闭包类型标注、启动校验重复打开 format 表和 Clippy 可折叠分支均已修正并复测。
- 未改原始 `role.test` 42/136/0/0、默认角色 77/50/0/0、`owner.sql` 28/9/0/0、`owner1.sql` 18/3/0/0、`role5_inherit.sql` 32/86/0/0、`role6_createuser.sql` 20/3/0/0、`alter_user_password.sql` 11/14/0/45（匹配/不一致/忽略/异常），均失败且命令返回 1；预备/清理错误依次 0/45/11/6/2/3/2。末项异常含系统启动用户改密后的连接阻塞，见[回归记录](docs/mo-regression.md#连接与目录展示授权阶段复测)。
- 隔离 MO/JDBC 65 步无未执行、1 项初始数据库连接差异；查询只比较首行，镜像与固定源码是否同版 Unverified。完整目录、public 自定义授权、转授、多权限列表、系统启动用户改密和其他权限仍缺失；迁移回退及同负载资源验收未完成，不能替换现有 MO。

### 2026-11-11 — 会话副角色子集

#### Added / Changed

- 普通用户支持非事务 `SET SECONDARY ROLE ALL/NONE`：ALL 激活直接成员及其继承权限，并选择主角色；NONE 保留主角色、关闭副角色；成功执行 `SET ROLE` 关闭副角色。对象由当前主角色持有，角色授撤在新的事务快照中生效，会话之间独立。无新依赖、存储格式或 ABI；参考、固定源码与镜像差异及创建次序近似见 [ADR 0036](docs/adr/0036-secondary-roles.md)。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory` 通过；定向测试覆盖副角色选择、授权撤销、会话隔离、切换关闭副角色及对象所有权。
- 未改原始 `owner.sql` 28/9/0/0、`owner1.sql` 18/3/0/0、`role.test` 30/148/0/0、默认角色 74/53/0/0、`role5_inherit.sql` 29/89/0/0、`role6_createuser.sql` 18/5/0/0、`alter_user_password.sql` 11/14/0/45（匹配/不一致/忽略/异常），均失败且命令返回 1；预备/清理错误依次 11/6/0/45/2/3/2。最后一项异常含系统启动用户改密后的连接阻塞，见[回归记录](docs/mo-regression.md#会话副角色阶段复测)。
- 隔离 MO/JDBC 67 步无未执行、14 项差异；镜像与固定源码的主角色选择行为不一致，同版性 Unverified。默认忽略的旧读取器、Go 浮点 oracle 未单独重跑；管理员/事务/预处理角色切换及通用授权仍有缺口。迁移回退、同负载资源验收未完成，不能替换现有 MO。

### 2026-11-11 — 库级建表授权子集

#### Added / Changed

- 管理员可按具体库或 `*`/`*.*` 将 `CREATE TABLE` 原子授予/撤销多个普通角色；当前角色及继承角色在执行快照检查，表所有者可在撤权后操作自有表，删库/角色/账号同事务清理授权。首次授撤将 redb 格式提升至 v15，旧读取器拒绝；无新依赖或 ABI。参考与边界见 [ADR 0035](docs/adr/0035-database-create-table-grants.md)。

#### Validation / Limitations

- `make check`、`make experiments`、`make inventory`、实际 v14 二进制拒绝 v15、目录损坏拒绝、跨租户删除、回滚和重启验证通过。批量授撤、角色及库删除在写入/提交边界分别注入失败和强杀，重启后验证授权与对象一致；真实断电、磁盘满和大规模压力未测。最初误用显式 `BEGIN` 测 DDL 回滚（当前路径明确拒绝），改用已支持的 `autocommit=0` 后通过；旧读取器首次运行将环境赋值误传给 `rtk`，改用 `env` 后通过。
- 未改原始 `owner.sql` 26/11/0/0、`owner1.sql` 16/5/0/0、`role.test` 30/148/0/0、默认角色 74/53/0/0、`role5_inherit.sql` 24/94/0/0、`role6_createuser.sql` 18/5/0/0、`alter_user_password.sql` 11/14/0/45（匹配/不一致/忽略/异常），均失败且命令返回 1；预备/清理错误依次为 11/6/0/45/2/3/2，见[回归记录](docs/mo-regression.md#库级建表授权阶段复测)。末项异常包含系统启动用户改密后的连接阻塞。
- 隔离 MO/JDBC 最终 58 步无差异、无未执行，交叉通配授撤曾有两处差异后已修正；镜像与固定源码是否同版 Unverified。public 授权、其他通用权限、副角色及系统启动用户改密仍缺失；迁移回退与同负载资源对比未完成，不能替换现有 MO。

### 2026-11-11 — 会话主角色切换子集

#### Added / Changed

- 普通用户可在非事务会话执行 `SET ROLE <直接授予角色或 public>`；失败保持原角色，角色已被撤销时仍可切回其他有效角色，每条后续语句继续按快照核验身份和授权。会话之间独立；无新增依赖、存储格式或 ABI，参考与取舍见 [ADR 0034](docs/adr/0034-set-role.md)。

#### Validation / Limitations

- `make check`、`make inventory`、权限撤销后切换、未授权/仅继承角色、会话隔离及已删除用户的定向测试通过；初次编译缺失 redb trait 引用，补充后通过。真实 JDBC 对照 31 步无未执行，4 处副角色相关差异；镜像与固定源码是否同版 Unverified。
- 未改 `owner.sql` 21/16/0/0、`owner1.sql` 12/9/0/0、`role.test` 23/155/0/0、默认角色 73/54/0/0、`role5_inherit.sql` 24/94/0/0（匹配/不一致/忽略/异常），均失败并返回 1，预备/清理错误依次 11/6/0/45/2；`role5` 本阶段首次运行，见[回归记录](docs/mo-regression.md#会话主角色切换阶段复测)。
- 管理员及事务中切换、预处理、`SET SECONDARY ROLE ALL/NONE` 和通用授权未实现；迁移回退与同负载资源对比未验收，不能替换现有 MO。


### 2026-11-11 — 角色继承子集

#### Added / Changed

- 多个角色可原子授予/撤销多个用户和角色，支持多级继承、环拒绝及删除时清理；继承权限参与现有建库、表读写、建表/删表判断，撤权在后续新快照中生效。切库与删库按已测 MO 行为仍检查当前角色；仅继承不能显式登录。首次角色对角色授撤提升存储格式到 v14，旧读取器拒绝；无新增依赖或 ABI，取舍见 [ADR 0033](docs/adr/0033-role-inheritance.md)。

#### Validation / Limitations

- `make check`、`make inventory`、实际 v13 二进制拒绝 v14、损坏/孤儿/环目录拒绝、跨租户账号删除和图边预算测试通过。角色图授撤、角色删除的写入/提交三个边界注入错误及强杀，账号删除多边界注入与强杀，重启后验证图和用户成员一致；真实断电、磁盘满、大规模并发未测。旧读取器首次测试相对路径错误，改用绝对路径后通过。
- 未改原始 `role.test` 从 18/160/0/0 变为 23/155/0/0；`role6_createuser.sql` 18/5/0/0、默认角色 73/54/0/0、`owner.sql` 19/18/0/0、`owner1.sql` 10/11/0/0（匹配/不一致/忽略/异常），全部失败且命令返回 1；预备/清理错误依次 0/3/45/11/6，见[回归记录](docs/mo-regression.md#角色继承阶段复测)。
- 隔离 MO/JDBC 53 步无差异、无未执行，镜像与固定源码是否同版 Unverified；每租户角色边上限 4096，角色切换、通用授权、内建角色、完整对象权限等仍缺失；迁移回退及同负载资源验收未完成，不能替换现有 MO。


### 2026-11-11 — 批量用户角色授撤子集

#### Added / Changed

- 支持一条 GRANT/REVOKE 将多个角色原子授予或撤销多个用户，目标和来源均预先验证；重复成员幂等，取消或出错整体回滚。复用 v13 redb 事务，无新增依赖、ABI 或存储格式；单语句笛卡尔积上限 4096。源码参考及取舍见 [ADR 0032](docs/adr/0032-batch-role-membership.md)。

#### Validation / Limitations

- `make check`、`make inventory` 通过；授权/撤权三个写入和提交边界分别注入错误、强杀进程并验证重启后的整批一致性；真实断电、磁盘满和大目录未测。默认忽略的旧读取器与 Go 浮点 oracle 本阶段未单独重跑。
- 未改原始 `role.test` 从 17/161/0/0 变为 18/160/0/0；`role6_createuser.sql` 18/5/0/0、默认角色 73/54/0/0、`owner.sql` 19/18/0/0、`owner1.sql` 10/11/0/0（匹配/不一致/忽略/异常）。五条命令均返回 1、整体失败；预备/清理错误依次 0/3/45/11/6，详见[回归记录](docs/mo-regression.md#批量用户角色授撤阶段复测)。
- 隔离 MO/JDBC 39 步中继承仍有 8 项差异，镜像与固定源码是否同版 Unverified。角色继承、切换和通用授权仍未完成；迁移回退及同负载资源验收未完成，不能替换现有 MO。


### 2026-11-11 — 用户改密子集

#### Added / Changed

- 支持管理员对租户初始管理员及系统/非系统普通用户执行单用户 `ALTER USER [IF EXISTS] ... IDENTIFIED BY ...`；重连校验新摘要，已建立的连接继续有效。更新凭据和租户校验在现有 redb 写事务内完成，不新增依赖、ABI 或存储格式。固定 MO 与 MySQL/PostgreSQL 参考、实验及取舍见 [ADR 0031](docs/adr/0031-alter-user-password.md)。

#### Validation / Limitations

- `make check`、`make inventory`、真实客户端 race、重启恢复，以及两类凭据各 3 个写入/提交边界的故障注入与进程强杀通过；真实断电、满盘和改密与握手并发未测。默认忽略的旧读取器和 Go 浮点 oracle 未单独重跑。
- 未改 MO 原始 `role6_createuser.sql` 从 14/4/0/5 变为 18/5/0/0；`alter_user_password.sql` 本轮基线 7/18/0/45，复测 11/14/0/45（匹配/不一致/忽略/异常）；两条命令均返回 1、整体失败，`mo_ctl` 预备/清理错误分别为 3/2。系统启动用户改密仍未支持，后续 45 条异常包含连接阻塞，详见[回归记录](docs/mo-regression.md#用户改密子集阶段复测)。
- 隔离 MO/JDBC 34 步中 1 个锁定错误码不同，参考镜像与固定源码是否同版 Unverified。改密授权、系统启动用户、密码策略/锁定、完整错误及预处理仍未完成；角色继承/切换与通用授权仍缺失。迁移回退及同负载 CPU/内存验收未完成，不能替换现有 MO。

### 2026-11-11 — 批量用户 DDL 子集

#### Added / Changed

- 支持单条 `CREATE USER [IF NOT EXISTS]` 创建多个带密码用户和语句级默认角色，以及批量 `DROP USER [IF EXISTS]`。角色检查、用户/ID 写入、必要的 v13 升级和成员清理复用现有事务，任一条目失败整批回滚；未新增依赖、ABI、能力位或格式。MO、MySQL 参考与取舍见 [ADR 0030](docs/adr/0030-batch-user-ddl.md)。

#### Validation / Limitations

- `make check`、`make inventory` 通过；首轮 `make check` 因 Clippy 重复分支告警失败，消除告警后重新通过。批量创建及删除第一条、提交前后共 6 个边界分别注入错误和强杀，重启验证用户与成员关系。默认忽略的旧读取器和 Go 浮点 oracle 本阶段未单独重跑；断电、满盘和大目录未验证。
- 未改原始 `role.test` 17/161/0/0、`role6_createuser.sql` 14/4/0/5、大小写敏感用户 3/14/0/0、默认角色 73/54/0/0、`owner.sql` 19/18/0/0、`owner1.sql` 10/11/0/0（匹配/不一致/忽略/异常），均失败并返回 1；预备/清理错误依次 0/1/0/45/11/6。`role6` 的 5 个异常是改密未实现后的连接阻塞；其他范围与全套未重跑，见[回归记录](docs/mo-regression.md#批量用户-ddl-阶段复测)。
- 隔离 MO/JDBC 22 步状态与错误码匹配，镜像与固定源码是否同版 Unverified；内建角色同名、完整用户选项、改密、角色继承/切换和通用授权仍不兼容或未验证。迁移回退与同负载 CPU/内存验收未完成，不能替换现有 MO。

### 2026-11-11 — public 与直接角色成员子集

#### Added / Changed

- 支持无显式默认角色的普通用户，以及普通用户选择 `public`；管理员可对一个用户原子授予/撤销一个或多个直接角色。查询和写入重查用户、角色及成员关系，撤权立即生效，同名重建不继承旧授权。基于现有 redb 事务和固定 MO 语义实现，未新增依赖、ABI 或能力位；首次需要写入此类数据时升级到 v13，旧读取器拒绝，详见 [ADR 0029](docs/adr/0029-public-and-role-membership.md)。
- 网关启动参数 `--max-connections` 默认 32、范围 1–64；原硬编码 8 会阻断官方多会话用例。64 受全进程原生会话上限约束，超限仍直接断连，尚无 MySQL 1040 或 SQL 动态配置。

#### Validation / Limitations

- `make check`、`make inventory`、Go 真实客户端与 race 测试、v12 读取器拒绝 v13、public/成员写入及删除故障注入和提交前后进程强杀通过。初轮故障测试发现系统租户授权清理范围错误，修复后复测通过；真实断电、满盘和生产并发未验证。默认忽略的其他旧读取器及 Go 浮点 oracle 本阶段未单独重跑。
- 未改原始 `role.test` 14/164/0/0、默认角色 73/54/0/0、`owner.sql` 19/18/0/0、`owner1.sql` 10/11/0/0（匹配/不一致/忽略/异常），全部失败且命令返回 1；预备/清理错误依次 0/45/11/6。三个文件原先的连接异常已解除，继续执行暴露更多不一致；见[回归记录](docs/mo-regression.md#public-与直接角色成员阶段复测)。
- 隔离 MO/JDBC 41 步中有 1 个实际差异、2 步未执行：默认角色撤销后，MO 省略角色名可登录，本实现会在客户端初始化时报权限错误；镜像与固定源码是否同版 Unverified。批量用户 DDL、角色继承/切换、完整 public 和通用授权仍缺失；迁移回退与同负载 CPU/内存验收未完成，不能替换现有 MO。

### 2026-11-11 — 批量角色 DDL 子集

#### Added / Changed

- 支持 `CREATE ROLE [IF NOT EXISTS] a,b` 与 `DROP ROLE [IF EXISTS] a,b`；单个语句的角色、所有权清理及退役 ID 同事务提交，重复、缺失和保留角色等错误回滚整批。新建角色检查已有用户/初始管理员同名，新建用户检查已有角色同名；系统启动管理员名称尚不在内核目录中，不能检查该冲突。无新依赖、ABI、能力位或存储格式；系统角色的 `IF NOT EXISTS` 即使全部跳过也会初始化 v12，详见 [ADR 0028](docs/adr/0028-batch-role-ddl.md)。

#### Validation / Limitations

- `make check`、`make inventory`、真实客户端及隔离 MO/JDBC 28 步对照通过所测结果；含批量创建逐条写入/提交前后进程强杀、3 个注入失败点，批量删除及所有权回滚提交前后故障和强杀。默认忽略的旧读取器与 Go 浮点 oracle 本阶段未重跑；参考镜像是否与固定源码同版 Unverified，真实断电/满盘未测。
- 未改原始 `role.test` 14/164/0/0、默认角色 70/53/0/4、`owner.sql` 16/6/0/15、`owner1.sql` 6/4/0/11（匹配/不一致/忽略/异常），均失败并返回 1；预备/清理错误依次 0/43/6/3，连接阻塞不拆成独立缺陷。详见[回归记录](docs/mo-regression.md#批量角色-ddl-阶段复测)。
- 多用户批量 DDL、public 用户、角色成员关系与切换、通用授权和完整用户管理仍缺失；多角色删除逐角色扫描所有权，大目录性能未测。迁移/回退及同负载 CPU/RSS 验收未完成，不能替换现有 MO。

### 2026-11-11 — 系统默认角色与用户/角色删除子集

#### Added / Changed

- 系统租户可创建有限角色和显式默认角色用户，用户经过真实密码挑战登录并使用已授权的自有库表；非系统账号同样支持单个 `DROP USER/ROLE [IF EXISTS]`。受限系统用户不能沿租户 ID 0 冒充启动管理员；删除角色、所有权清理和退役 ID 在一个 redb 事务内完成，同名重建不复活旧用户、权限或会话。删除用户后的旧会话也失效，这与实测 MO 不同。无新增生产依赖或能力位；ABI 3.4 支持受限系统用户，首次系统角色或实际删除角色升级存储为 v12，旧读取器拒绝。参考及取舍见 [ADR 0027](docs/adr/0027-system-roles-lifecycle.md)。

#### Validation / Limitations

- `make check`（含 Rust、Go race、clippy、vet）、`make inventory`、真实 Go/MySQL 客户端、系统与非系统角色创建提交前后强杀及用户/角色删除 12 组故障注入/强杀通过；单独验证实际 v11 读取器拒绝 v12。默认忽略的更早旧读取器和 Go 浮点 oracle 未在本阶段单独重跑，ABI 3.3/3.4 交叉链接、Linux、断电和满盘未验证。
- 原始默认角色用例从 0/5/0/122 变为 69/54/0/4；`role.test` 9/169/0/0、`owner.sql` 16/6/0/15、`owner1.sql` 6/4/0/11、配置用例 14/12/0/27（匹配/不一致/上游忽略/异常），全部失败且命令返回 1；预备/清理错误依次 43/0/6/3/4。连接阻塞不拆成独立 SQL 缺陷，原始 case/result 未更改，见[回归记录](docs/mo-regression.md#系统角色与删除生命周期阶段复测)。
- 隔离参考 MO/JDBC 29 步仍有 5 处差异，包括旧会话和认证错误码；参考镜像是否与固定源码同版 Unverified。`public`、批量 DDL、角色继承、通用授权、CONNECT 和系统目录等未完成；角色删除扫描所有所有权记录，大目录延迟未测。数据迁移/回退与同负载 CPU/RSS 仍未验收，现有 MO 不可替换。

### 2026-11-11 — 库与表所有权子集

#### Added / Changed

- 非系统租户普通用户可切换自建库、建表、写入和读取；同角色共享对象权限。库与表分别授权，撤销建库不影响已有对象；表/库删除、账号删除与权限清理使用同一事务。准备和执行时重新按实际快照验证权限。首次建立所有权提升存储格式到 v11，旧读取器拒绝；v10 既有对象因没有可信 owner 仍只能由管理员访问。无新增生产依赖、ABI 或能力位。设计、参考项目和刻意保留的对外差异见 [ADR 0026](docs/adr/0026-object-ownership.md)。

#### Validation / Limitations

- `make check` 和 `make inventory`；独立执行 v10 读取器拒绝 v11 测试；所有权创建包含 16 组故障注入/提交前后进程强杀、重启及损坏引用检查。默认忽略的其他旧格式读取器及 Go 浮点 oracle 未单独重跑；未验证磁盘满、断电和生产故障。
- 原始 `owner.sql` 从 12/10/0/15 改为 16/6/0/15，`owner1.sql` 仍为 6/4/0/11（匹配/不一致/忽略/异常）；两个命令均返回 1，分别有 6/3 个 `mo_ctl` 准备/清理错误，异常含未执行的连接阻塞。未改变原始测试或预期，详见[回归记录](docs/mo-regression.md#对象所有权子集阶段复测)。
- 隔离 MO 4.2.8 的 34 步 JDBC 对照剩余 3 个差异；镜像与固定源码是否同版 Unverified。`TRUNCATE`、系统角色、public、多角色、通用 GRANT 和用户/角色生命周期仍缺失；完整功能、迁移/回退和同负载资源对比未完成，不可替换现有 MO。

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
