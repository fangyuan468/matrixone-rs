# ADR 0119：字符串扩展及共同表达式依赖

## REPEAT 与 INSTR 共用实参绑定

REPEAT 和 INSTR 共用直接列槽与精确字面量绑定，每次调用至少有一个直接槽。文本实参支持文本槽、引号字符串及 NULL。REPEAT 的计数实参支持整数槽、有符号十进制 i64 字面量及 NULL。复合表达式、需要转换的字面量及其他类型继续使用现有标量路径。双常量仍由既有常量折叠或标量路径处理。

两个函数在选中行借用文本槽或常量的原始字节。REPEAT 读取文本后转换计数，即使文本为 NULL，超出 i64 范围的无符号计数仍在执行期报错。INSTR 读取两侧后检查 NULL，再做大小写映射。两者继续受原有谓词移动限制。

固定 MO REPEAT 从文本与 int64 向量读取参数，INSTR 模板支持任一文本参数为常量。DuckDB 的 REPEAT 也在二元向量执行器中读取文本和计数，使用自己的结果长度规则。mors 复用输入绑定方式，沿用现有长度和 NULL 求值契约。[MO REPEAT](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_builtin.go#L1430-L1456) · [MO INSTR 模板](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/baseTemplate.go#L2249-L2334) · [DuckDB REPEAT](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/extension/core_functions/scalar/string/repeat.cpp#L34-L59)

## 双文本列 INSTR

查询绑定 `INSTR(文本列, 文本列)` 为列批表达式。执行器从选中行借用两个列槽的字节，与逐行求值共用字符串搜索函数。文本列的绑定结果为 BIGINT，保留 NULL、非 ASCII 匹配规则和按字符计的位置。小写映射可能超过 4 MiB，因而 INSTR 不属于可安全提前到 JOIN 输入的表达式。

对直接绑定的文本列，搜索词也可绑定为字符串或 NULL 字面量，包括括号包裹的字面量。执行时借用绑定期保存的原始字节，在选中行上调用同一搜索函数。大小写映射和 4 MiB 检查仍发生在实际求值时。复合参数及非文本列沿用标量转换。默认值和写入值仍由标量入口求值。

固定 MO 从两个字符串向量生成 int64 向量，模板在搜索词为常量时复用该输入，搜索使用小写映射和字符位置。DuckDB 同样通过二元向量执行器接收搜索词，默认搜索直接比较字节并将命中位置转为字符位置。mors 沿用现有搜索规则，只复用常量输入的绑定和借用方式。[MO 向量入口](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_binary.go#L6538) · [MO 常量输入](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/baseTemplate.go#L2249) · [MO 搜索规则](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vectorize/instr/instr.go#L57) · [DuckDB INSTR](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/extension/core_functions/scalar/string/instr.cpp)

## 2026-12-12 的 64 位有符号与无符号混合运算

固定 MO 的 `pkg/sql/plan/function/type_check.go` 中 `fixedTypeCastRule1` 将 INT64 与 UINT64 两侧提升到 DECIMAL128。普通表达式对这两类操作数的加、减、乘与取余返回 DECIMAL(38,0)。先按精确整数计算，超出十进制精度时拒绝；取余仍受既有除零设置约束。CHAR_LENGTH 返回的 UINT64 也走同一入口。

## 数值 TEXT/BINARY 默认值精确保留（2026-11-21）

固定 MO `base_binder.go::bindNumVal` 在 `DefaultBinder` 已提供目标类型时，对 `P_decimal` 调用 `makePlan2StringConstExprWithType(astExpr.String())` 后追加目标 CAST；这条路径不经过未绑定字面量的 DECIMAL64/128 类型选择。独立空数据固定 MO 实例验证：39 位小数的 TEXT DEFAULT 插入后为原 41 字节文本，66 位整数保留全部 66 字节，`1e999` 在 parser 阶段拒绝。

Rust schema 默认值绑定对非科学计数法的 TEXT/BINARY 数值字面量直接生成文本 Cell，再由原有 `string_cast::assignment` 校验目标宽度并转换二进制类型。该改动只移除默认值路径中多余的 DECIMAL65 中间转换，普通表达式、科学计数法、字符串函数及其他目标类型不变；SQL/wire 请求和列宽预算保持原边界，不改变存储格式、ABI 或依赖。`string_assignments` 集中目标 7/7 通过，失败门禁、参考 SQL/原始输出和实例关闭证据保留在 `target/stage101-verification/final/`。最终 SHA256 `91a46b46f37a50323cece0d3f01ceeffaa9af1d0a9313615a984d15023765f7d` 的同一冻结候选完成完整 `make check`、focused fresh MOI 和 47 份官方文件串行回放；官方整组仍保留失败，`selected_official_files_accepted=false`。详见[最终机器审计](../../compatibility/results/2026-11-21-fresh-moi-final-audit-macos-arm64.json)。

## Connector/J 初始化与结果字符集会话状态（2026-11-21）

固定 MO `variables.go::SystemVariableStringType.Convert` 将字符串系统变量的 `nil` 转换为空字符串，`SetSessionSysVar` 保存到会话目录。只读 MySQL 协议代理捕获到 Connector/J 8.0.15 建连发送 `SET character_set_results = NULL`；通用 `SET` 分派此前返回 1235，官方 tester 因而没有开始用例。

Rust `Session` 现保存 `character_set_results`，经现有 `EvalContext` 供 `SELECT @@...` 回读。`NULL` 归一为空字符串，`DEFAULT`、`SET NAMES` 和显式 `utf8mb4` 恢复该值；支持 `SET [SESSION]` 与 `@@session` 两种作用域。结果字节继续使用已有 UTF-8 wire 路径，GLOBAL、参数化、数字值及其他转码字符集显式拒绝，不扩张 `character_set_client/connection` 写入或完整 MySQL 转码能力。无新增存储格式、ABI、依赖或资源预算。

新增 Rust 回归先在原实现返回 1235，修复后覆盖 NULL 回读、恢复、作用域及拒绝项；真实 Go MySQL 驱动覆盖 SQL 执行、回读和 Unicode 往返，官方同版 Connector/J 精确 JDBC 参数建连成功。原始协议与真实退出码保留在 `target/stage101-verification/final/jdbc-init/`。最终 SHA256 `91a46b46f37a50323cece0d3f01ceeffaa9af1d0a9313615a984d15023765f7d` 的同一冻结候选完成完整 `make check`、focused fresh MOI 和 47 份官方文件串行回放；官方整组仍保留失败，`selected_official_files_accepted=false`。详见[最终机器审计](../../compatibility/results/2026-11-21-fresh-moi-final-audit-macos-arm64.json)。

## UTF8MB4 声明与 charset errors 原文件（2026-11-14）

表级 `CHARACTER SET <名>` 和无等号 `COLLATE <名>` 在 token 边界规范化到 sqlparser 已有 AST，`supported()` 显式保留 `default_charset` 与 `collation`，避免兼容语法绕过形状校验。schema 只接受 `utf8mb4`、`utf8mb4_bin`、`utf8mb4_general_ci`；查询 `Expr::Collate` 在 bind/eval 使用同一白名单并限定文本表达式。当前 UTF-8 存储与字节比较符合固定 MO 本文件结果，因此无需新增持久排序规则字段。其他名称、列级声明和含新 COLLATE 的持久视图继续明确拒绝。

直接 SELECT 的 1146 在 `engine/view_query.rs` 首次 schema 解析处转换为 MO 的表名诊断；写入和 DROP 保持原路径。官方 `VARCHAR(100) BINARY` 语法错误不改。最终 `3a63a2db…` 上未改 `charset_collation/charset_collation_errors.sql` 为 **158 成功/0 失败/0 官方忽略/0 异常/0 未执行**，属于原 34 新增零忽略严格完整 1 份；另 33 份未执行，字符串整块和通用 collation 未验收。1 项自包含 Rust 守护及 build、严格库 Clippy、fmt、inventory、diff check 通过；未跑 make check、1009、历史长清单或其他 SQL 子块，不跨候选加总，无依赖、ABI、格式或部署变化。[逐文件与审计](../mo-regression.md#2026-11-14-utf8mb4-声明与-charset-errors-原文件)。

## SPACE 原文件 tester 验收（2026-11-14）

当前 `af3e9590…` 已覆盖未改 `function/func_string_space.test` 的全部非忽略语句，复用既有精确数值计数、结果预算、文本转换、列写入和表达式 owner，无需产品或测试源码变更。基线与最终同一候选均为 **55 成功/0 失败/2 官方忽略/0 异常/0 未执行**，tester exit 0；7 项最小 Rust 守护及 build、严格库 Clippy、fmt、inventory、diff check 通过。

两条 `-- @bvt:issue#3743` 超 UINT64 正数字面量保持官方忽略，故 `accepted_space_file=true`、`selected_scope_tester_passed=true`，但 `selected_scope_accepted=false`、`strict_complete=false`。本块只新增原 34 的一份含忽略 tester 通过，新增严格完整为 0；另 33 份原目标未执行，字符串整块仍未验收。未跑 make check、1009、历史长清单或已交付其他 SQL 子块，不跨候选加总，无依赖、ABI、格式或部署变化。[逐文件与审计](../mo-regression.md#2026-11-14-space-原文件-tester-块)。

## JSON 箭头、构造与共同依赖（2026-11-14）

用户可见变化：`->`/`->>` 分别复用 JSON 提取与文本解引用，JSON_OBJECT/ARRAY/EXTRACT/UNQUOTE 支持本官方文件所需值、NULL、嵌套对象和数组路径。`MoDialect::prec_value` 将 `PgOther` 定为 25，使箭头先于比较绑定；固定 MO `mysql_sql.y:10866–10887` 分别将两类箭头改写为 JSON_EXTRACT 和 JSON_UNQUOTE(JSON_EXTRACT)。Rust 在既有 AST、bind/expr owner 中实现，不做 SQL 文本替换。

`json.rs` 统一路径解析、构造、解引用、显示和标量比较转换；路径支持 `$`、`.key`、`."quoted key"`、`[index]` 及嵌套，引号解码处理反斜杠。SQL NULL/缺失路径返回 NULL，JSON null 在 `->` 下保留；`->>` 对字符串去引号，对其他标量及复合值返回 JSON 文本。构造复用 checked 4 MiB 预算，普通 JSON 列不支持的运算继续拒绝。过滤、派生表、标量子查询、连接、分组和已接入箭头排序共用相同求值路径。

必要共同依赖由现有 owner 承担：`schema.rs` 用既有 `ColumnDefault.sql == "current_timestamp"` 标记无参数 TIMESTAMP 动态默认值，`write.rs` 在 INSERT、UPDATE DEFAULT 和 ALTER 回填时按 statement time/会话时区求值；静态占位不进入时间转换。`Command::DropMany` 逐表复用授权及单表清理，全部预检后只检查一次取消，后续用不可取消 context，避免前表已修改后再次观察取消；混合临时/持久多表 DROP 明确拒绝。

结果元数据留在现有 `Column.length/scale` 和 Go wire 映射，不新增 C 字段或 ABI 版本。仅当原始 AST 含本轮 JSON 箭头/函数时，查询 owner 为整个投影附加兼容显示元数据，包括 JSON 只出现在过滤或子查询的情况；聚合重写前保留原始 projection/source 对应关系。`->` 表达式为 JSON/UTF-8/maxuint，`->>` 为文本 BLOB/UTF-8/maxuint，直接 VARCHAR(n) 使用声明宽度，伴随 INT/COUNT/默认 DECIMAL SUM 使用官方结果要求的 11/21/32。直接 JSON 列继续 JSON/二进制字符集，普通查询继续原 INT 32、INT64 64 及默认 VARCHAR 元数据。

Confirmed（JSON 箭头子块，`ae592551…`）：基线 **115/91/0/0**，中间候选 **121/85/0/0** 的 85 处全部仅元数据不同；最终同一冻结二进制未改 `function/func_json_arrow.sql` **206/0/0/0**，严格完整新增原 34 的 **1** 份。最终 17 项 Rust 通过、2 项既有忽略，4 项 Go 普通/预处理真实客户端及编码守护通过，build、库 Clippy、fmt、inventory 和 diff check 通过；400 个代码文件、93214 行，409 份构建输入。

`accepted_json_arrow_file=true`、`selected_scope_accepted=true` 仅指该文件，`string_expansion_stage_accepted=false`。其余 33 份原目标与全部其他 1008 份未在最终候选执行。固定 MO 通用类型元数据与其他官方结果存在 32/64/38 口径，本设计只覆盖新增 JSON 表达式查询，不宣称统一该差异。通配符、多路径、完整 JSON 比较排序、DATETIME/ON UPDATE 和混合临时/持久多表 DROP 未接受。未跑 make check、1009、历史长清单、上一 INSERT 子块、全仓 Go race/vet 或 make experiments。无新增依赖、配置、部署或 ABI 变化，持久格式保持 v64，未触碰容器或数据。

[逐文件与审计](../mo-regression.md#2026-11-14-json-箭头构造与共同依赖)。

## INSERT 函数与固定精度浮点（2026-11-14）

用户可见变化：VALUES 中的常量表达式（非直接字面量）使用固定 MO 常量向量转换诊断，直接字面量、UPDATE 和 INSERT SELECT 路径分别保持既有语义。UNIX_TIMESTAMP 支持无参数、TIMESTAMP、文本和小数文本，复用 statement time、会话时区与微秒舍入；DATE_ADD/DATE_SUB 第二参数 NULL 保留官方语法诊断。FLOAT/DOUBLE(M,D) 支持声明、范围检查、固定 scale 舍入、SHOW/DESCRIBE、视图、ALTER、INSERT SELECT 与普通/预处理结果元数据。

固定 MO `mysql_sql.y` 的 FLOAT/DOUBLE 规则、`eval_expr_util.go::checkOverFlow/floatNumToFixFloat/SetInsertValueString`、`func_cast.go::formatCastError`、UNIX_TIMESTAMP 重载及 timestamp 转换为依据。Rust 沿用 sqlparser AST 和既有表达式、转换、时区、视图及写事务 owner；仅 M/D 浮点声明在 CREATE/ALTER token 解析阶段使用临时 marker，随后恢复真实 AST，不进入持久 SQL。`Field.float_display` 持久化显示宽度/scale，格式版本升至 v64 并带 reader gate；网关在既有 length/scale 字段上设置 MySQL ColumnLength/Decimal，C ABI 与协议包结构不变。

Confirmed（INSERT function 子块，`2da7f4d5…`）：旧二进制基线 **40/9/0/0**，最终同一冻结候选上未改 `dml/insert/insert_with_function.sql` **49/0/0/0**，严格完整新增 **1** 份、属于原 34；其余 33 份原目标及全部其他 1008 份未执行，未附带历史清单或跨候选累计。8 组固定 MO 类型声明和 6 组时间戳源码探针、12 项 Rust、4 项 Go（含普通/预处理真实客户端）、build、库 Clippy、fmt、inventory 和 diff check 通过；399 个代码文件、92263 行，408 份构建输入。编译所有权、UPDATE 诊断回归及 Go 驱动精度测试假设的发现与修正均留在审计。

`accepted_insert_with_function_file=true`、`selected_scope_accepted=true` 仅指该文件，`string_expansion_stage_accepted=false`。固定 MO 探针显示 epoch 前 Decimal128 存在无符号 wrapping，当前实现对 epoch 前小数文本返回 NULL；此异常边界、仅 M 的完整 wire、所有宽松日期语法和全量浮点转换均未接受，`full_wire_metadata_verified=false`。官方 case/result 未改；继承 tester patch 在基线/最终保持一致。无新增依赖、配置、部署或 ABI 变化，持久格式 v63→v64，未触碰容器。

[逐文件、实验与审计](../mo-regression.md#2026-11-14-insert-函数与固定精度浮点)。

## BASE64/SERIAL 与无别名单来源派生表（2026-11-14）

用户可见变化：TO_BASE64/FROM_BASE64 支持既有有界文本转换、NULL 与无效编码；TO_BASE64 也接受向量原始小端字节。保留固定 MO 的标准有 padding 编码、解码忽略 CR/LF、允许非零尾部未用位、无效编码返回 NULL，以及 FROM_BASE64 按原输入 DecodedLen 返回整个缓冲区（padding/换行可能留下尾 NUL）的行为。内核返回类型为 TEXT/BLOB，沿用现有网关映射，不改 wire。SERIAL 任一值 NULL 则返回 NULL，SERIAL_FULL 编码 NULL；来源整数宽度/符号、BOOL、FLOAT32/64、DECIMAL64/128、文本/二进制及 VECF32/64 按固定 MO 元组格式编码，输出 VARCHAR 并保留任意字节。MIN/MAX 复用既有字节比较。SERIAL_EXTRACT(data, index AS type) 用真实 AST 保存目标类型；NULL 传播、负/越界索引诊断、固定类型不匹配诊断，以及 Varlena 按目标字节解释均有验证。小端向量使用安全字节读取，不按声明维度补字节。

单个非 LATERAL 派生来源现在允许省略别名，复用现有事务视图、权限/租户检查、八层深度与 4 MiB 物化预算；无别名来源只能使用非限定列名，重复列名仍拒绝。未新增派生表连接或 LATERAL 能力。SERIAL_EXTRACT 公开语法要求 AS 类型，直接公开内部三个参数的写法仍拒绝。

固定 MO f964de9bf3494da9afed7e001f0b44ba23b6f8eb：func_unary.go 的 ToBase64/FromBase64、list_builtIn.go 的返回类型及 SERIAL 注册，func_builtin.go 的 SerialHelper/serialExtract，types/packer.go 与 tuple.go 的有序编码，mysql_sql.y 的 SERIAL_EXTRACT 与可选派生表别名语法。使用 Rust base64 完成标准编码/解码；新 string_codecs owner 实现安全元组编解码，bind/expr 接入并复用 string_functions 的转换工具，模块无直接依赖环。SQL 类型标签保留 AST，未引入文本 SQL 替换、通用编码框架或 unsafe。

Confirmed（BASE64/SERIAL 与无别名单来源派生表，`46e2ad26…`）：在当前头先复现 `function/func_encode_decode.sql` **46/61/0/0**，实现后该原文件 **107/0/0/0**，新增严格完整 **1** 份，在原 34 外。与已通过的另一份 `func_decode_encode.sql` 不同。最终同一冻结二进制串行回放 **47** 份未改官方原文件，其中 **46** 份严格完整，旧 45 份在本候选直接重跑保持、不计新增；OCT **45/0/1/0** 仍含一条官方忽略、不算严格完整。原 34 在最终范围仍执行 **12** 份、新增 **0** 份，另 **22** 份未在最终范围执行；其余 **962** 份未在最终 47 范围执行，包含那 22 份，不相加。

407 项构建输入冻结。固定 MO 编码方法仅替换分配器为 Go append，431 组编码与 Rust 原型及原型解码往返一致；其中两组 DECIMAL64 原始系数超出 SQL DECIMAL(18) 精度，未冒充可接受 SQL。429 组合法 SERIAL 样本及 274 组 Go 标准 BASE64/MO 缓冲区样本，共 703 组在最终生产 SQL 路径核对一致；未运行完整 MO 引擎。32 项不同 Rust 窄测（含未信任字节前缀、取消、预算、失败写入原子性、聚合、绑定、派生表和预处理），1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory、diff 检查通过；重复回放/测试次数不加总。inventory 为 398 个代码文件、91360 物理行，每个文件行数见 code-size-report.md。

`accepted_encode_decode_file=true` 仅指新原文件；`accepted_oct_file=false`、`selected_scope_accepted=false`（47 合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。SERIAL/提取限已验收的数值、文本/二进制和向量；日期/时间、JSON、DECIMAL256 等仍拒绝，不宣称完整 MO 隐式类型推断、批次错误顺序或完整元组类型。负索引、截断/未知格式和非有限/非整元素向量安全拒绝；目标 DECIMAL 采用声明 scale 解读编码系数。每值输入/输出限 4 MiB，循环分块检查取消，无新的持久化函数视图或存储格式。

本轮另行探索的 `function/func_like.test` **40/8/0/0** 未纳入最终范围、不提升：原行 13 值正确，但正确标签/BOOL 与旧期望标签/VARCHAR 冲突；原行 46–52 的七处 JSON_EXTRACT/JSON_UNQUOTE 仍未实现，不将 JSON 扩成共同前置。其余历史 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE、RTRIM/LTRIM/REPEAT/SPACE/SUBSTRING/LIKE operator/FIELD/TEXT 等未在本轮最终回放，不提升状态。OCT 的官方 issue#3156 忽略保持。

官方 case/result/resources、固定 tester、比较器和 wire 均未改；每份原文件串行独立引擎/JVM，不是跨领域端到端。metadata_compared=true、full_wire_metadata_verified=false。遵从用户要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments。新增 base64 0.22.1（MIT OR Apache-2.0，无新增传递依赖；纯内存转换，不新增 I/O/网络或凭证），复用既有预算与取消；NOTICE 保留 MO/FoundationDB 编码许可。无 ABI、持久格式、配置或部署变更，未触碰现有 MO 容器。编译接入失误、测试假设与更正均留在审计，不改官方 tester 迎合。

[逐文件、来源与审计](../mo-regression.md#2026-11-14-base64serial-与无别名单来源派生表)。

## SPLIT_PART 计数列转换与四文件验收（2026-11-14）

用户可见变化：直接 SPLIT_PART 投影在拆分前先验证整数计数列的 UINT32 范围；后行负数会先于前行零值的拆分错误报出。signed INT8/16/24/32 负数按固定 MO 列转换诊断为 uint，INT64/UINT64 窄化沿用 uint32；NULL 计数跳过。仅限无 WHERE/LIMIT、一个直接 SPLIT_PART 加普通列/常量投影，前两参数为文本列或文本/NULL 常量、第三参数为直接整数列，带括号/别名可用。其他函数/多个 SPLIT_PART、计数表达式、过滤与 LIMIT 保持既有路径；不提前执行跳过分支或 EXISTS 投影。复用既有 scalar 拆分与 numeric_cast，不改变标量/参数负数诊断、输出元数据、预算、取消、失败写入原子性及持久视图 gate。未宣称通用向量执行、MO 批次划分或任意表达式错误顺序完成。

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`：`list_builtIn.go:2779` 固定 VARCHAR/VARCHAR/UINT32 参数；`evalExpression.go:579` 在函数前执行各参数的整个输入批次；`func_cast.go` 的 overflowForNumericToNumeric 定义不同整数宽度的范围诊断；`func_binary.go:7895` 的 SplitPart 在 NULL 传播后拒绝零，SplitSingle 保持拆分。Rust 仅在 query::select_rows 中增加有界的列范围验证，不新增执行框架或复制拆分 owner。

Confirmed（SPLIT_PART 计数列转换与四文件验收，`5ebc737c…`）：当前头十份原文件基线中，另一个 SPLIT_PART 文件 **21/1/0/0**，HEX/INSTR/SUBSTRINGINDEX 三份已完整；后者只补验收、未重做实现。修复后同一冻结二进制串行回放 **46** 份未改官方原文件，其中 **45** 份严格完整，OCT **45/0/1/0** 仍含一条官方忽略、不算严格完整。仅新增四份完整验收，旧 41 份在本候选直接重跑保持，不计新增。原 34 在最终范围仍执行 **12** 份、新增严格完整 **0** 份，另 **22** 份未在最终范围执行；其余 **963** 份未在最终 46 范围执行，包含那 22 份，不相加。

404 项构建输入冻结。840 组十种整数列宽、边界、NULL/零/负数/越界、行顺序与 NULL 文本在固定 MO 摘取 cast/SplitSingle、Rust 原型及生产 SQL 路径逐项一致；源码实验仅以等义 map 替代 NULL bitmap 类型，不改转换和拆分函数体，未运行完整 MO 引擎/优化器。13 项不同 Rust 窄测、1 项普通/预处理真实客户端及 build、库 Clippy、fmt、inventory 通过；重复测试次数不加总。原始 Go 摘取实验两次依赖编译失败与只读路径错误均保留在审计中。

`accepted_split_count_file=true`、`accepted_hex_file=true`、`accepted_string_instr_file=true`、`accepted_string_substringindex_file=true` 仅指四份新原文件；`accepted_oct_file=false`、`selected_scope_accepted=false`（46 合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。十份基线合范围仍未接受。RTRIM/LTRIM **152/2/0/0**、REPEAT **107/1/0/0**、SPACE **55/0/2/0**、SUBSTRING **255/4/0/0**、LIKE operator **156/4/0/0**、encode_decode **46/61/0/0** 均只在实现前已交付二进制复现，未在最终新二进制重跑、不提升。前五份仍是已登记元数据/测试器或跨能力缺口；BASE64/SERIAL 未实施。此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败及其他历史缺口不提升。

官方 case/result/resources、固定 tester、比较器和 wire 均未改；每份文件串行独立引擎/JVM，不是跨领域端到端。metadata_compared=true、full_wire_metadata_verified=false。遵从用户要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments。无新依赖、ABI、持久格式、配置或部署，未触碰现有 MO 容器。

[逐文件、来源与审计](../mo-regression.md#2026-11-14-split_part-计数列转换与四文件验收)。

## 有界 OCT/UNKNOWN 与 LOCATE 验收（2026-11-14）

用户可见变化：OCT 文本按 DATETIME(6)、DATE、signed i64 顺序解析；日期取年份，TIMESTAMP 按执行会话时区取年份。浮点采用与固定 MO printf 后 ParseInt/ParseUint 相同的取整与范围诊断，包含负零拒绝；输出保持 DECIMAL(38,0)。文本输入上限 64 字节，超预算明确拒绝；日期时间词法只扩展现有 parser 与固定 HH:MM:SS[.digits] 回退，未宣称覆盖 MO 全部宽松日期语法。IS UNKNOWN/IS NOT UNKNOWN 分别检查 NULL/非 NULL，返回 BOOL，保留子表达式错误，不做 truth 转换；普通/预处理、条件、聚合及 DML 共用 owner。新持久 OCT 与 UNKNOWN 视图仍拒绝，未改持久格式。

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`：`func_unary.go:5906–5995` 的 OCT helpers、`list_builtIn.go:7403–7565` 重载与 `type_check.go:163` 匹配；`date.go:94`、`datetime.go:106` 日期解析，`func_cast.go:3407` 的会话时区转换；`base_binder.go:163` 将 IS UNKNOWN/NOT UNKNOWN 转为 isnull/isnotnull，`list_operator.go:2775` 与 `operatorSet.go:718/749` 明确 BOOL 与 NULL bitmap 语义。Rust 复用既有类型化值、日期 parser、chrono、表达式 visitor、预算及持久视图 gate，不引入外部组件。

Confirmed（有界 OCT/IS UNKNOWN 与 LOCATE 验收，`e8c0e2dd…`）：当前头先复现 OCT **39/6/1/0**、LOCATE **95/0/0/0** 与 encode_decode **46/61/0/0**。修复后在同一冻结二进制串行回放 **42** 份未改官方原文件，严格完整 **41** 份；OCT 为 **45/0/1/0**，六处真实失败已消除，但保留一条上游忽略，**不算严格完整**。仅新增 LOCATE 一份严格完整验收（基线已通过，未重做实现）；此前 40 份在本候选重跑保持，不计新增、不跨候选加总。原 34 本次仍执行 **12** 份、新增严格完整 **0** 份，另 **22** 份未在最终范围执行；全部其余 **967** 份未在最终 42 范围执行，包含那 22 份，不相加。

402 项构建输入冻结。336 组输入在固定 MO 摘取的 oct/octFloat/OctString、原日期 parser/decimal formatter 与 Rust 原型一致；生产 SQL 中 328 组相同，另 8 组由既有非有限参数或 FLOAT32 越界入口提前拒绝，**不是 336 组全路径一致**。源码实验未运行完整 MO 引擎/优化器。54 项不同 Rust 窄测、1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过；1 项要求 v60 reader 的既有条件测试未运行。

官方 case/result/resources、固定 tester、比较器和 wire 均未改。每份文件串行独立引擎/JVM，不是跨领域端到端；metadata_compared=true，full_wire_metadata_verified=false。按用户本轮要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments；target 内源码实验不启用产品实验 feature。无新依赖、ABI、持久格式、配置或部署变化，未触碰现有 MO 容器。

`accepted_locate_file=true` 仅指 LOCATE；`accepted_oct_file=false`、`selected_scope_accepted=false`（42 文件合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。本轮 encode_decode 基线仍 **46/61/0/0**（BASE64/SERIAL 缺口），未在新二进制重跑，不提升；此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四份失败和更早登记缺口未重跑、不提升。原 34、历史失败合范围和字符串整块继续未验收。

[逐文件、来源与审计](../mo-regression.md#2026-11-14-有界-octunknown-与-locate-验收)。

## DATE LIKE 转换与四文件验收（2026-11-14）

用户可见变化：普通 LIKE/NOT LIKE 的任一参数支持 DATE，复用现有 DATE 规范 YYYY-MM-DD 值和类型化字符串转换；NULL 传播。固定 MO 的 LIKE 使用 fixedTypeMatch，DATE 可隐式转字符串；ILIKE 的 checkFn 不同，DATE ILIKE 仍明确拒绝，DATETIME/TIMESTAMP/TIME 也不扩展。本次只改 Rust 绑定和 LIKE 参数转换，不重做 LEFT、padding、CONCAT_WS、大小写转换；保留匹配器、标签、预算/取消及新增持久 LIKE 视图 gate。

Confirmed（DATE LIKE 与四份原文件，`64826fd3…`）：当前头先复现五份原文件，其中 LPAD/RPAD **110/0/0/0**、CONCAT_WS **53/0/0/0**、UPPER/LOWER **28/0/0/0** 已严格完整，本次只补验收、不重做实现；LEFT 为 **99/1/0/0**，行 98 的 DATE 列 LIKE 被类型检查拒绝。修复后同一冻结二进制串行回放 **40** 份未改官方原文件，全部严格完整，失败/忽略/异常/infra 为 0。新增验收四份（LEFT **100/0/0/0**），其余 36 份在本候选重跑保持，不计新增、不跨候选加总。原 34 本次执行 **12** 份、新增验收 **2** 份（LPAD/RPAD、CONCAT_WS）、另 **22** 份未在最终范围执行；全部其余 **969** 份未在最终 40 范围执行，包含那 22 份，不相加。

400 项构建输入冻结。404 组日期/模式/两侧方向/NULL 在固定 MO 原 Date parser/formatter 与摘取的 regularMatchForLikeOp、Rust 原型和生产 SQL 参数路径逐项一致；这是源码对照实验，未运行完整 MO 引擎/优化器或全部常量优化路径。18 项不同 Rust 窄测通过，另 1 项要求 v50 reader 的既有条件测试未运行；1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过。首次 Rust 命令误写 date 测试目标、冻结后的编排脚本误读不存在的报告路径均已修正留证，后者在官方 SQL 开始前退出；没有重复编译或替换冻结候选来混算。

探索失败保留：`function/func_string_oct.test` 在本轮实现前已交付二进制上为 **39/6/1/0**，含 1 条上游忽略；六失败涉及越界诊断、文本/CHAR 来源和 IS UNKNOWN。未在最终候选重跑，不算严格完整，不提升状态；五份探索合范围仍未接受。encode_decode（BASE64/SERIAL）与此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败本轮未重跑、不提升；更早已登记缺口保持。

官方 case/result/resources、固定 tester、比较器和 wire 均未改。每份文件串行独立引擎/JVM，不是跨领域端到端；metadata_compared=true 不能证明完整 wire 元数据一致，full_wire_metadata_verified=false。按用户本轮要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments；target 内独立源码实验不启用产品实验 feature。无新依赖、ABI、持久格式、配置或部署变化，未触碰现有 MO 容器。

`selected_scope_accepted=true` 仅指 DATE LIKE 与四份新验收、36 份直接回归的 **40 文件子范围**，`accepted_date_like_subscope=true`；`round_exploratory_scope_accepted=false`、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。旧失败合范围与字符串整块仍未通过，不将新四份与旧二进制结果相加。

[逐文件、来源与审计](../mo-regression.md#2026-11-14-date-like-与-padding-拼接大小写四文件验收)。

## POSITION 与有界标量 EXPLAIN（2026-11-14）

用户可见变化：`POSITION(needle IN haystack)` 通过 Rust 方言归一到既有 LOCATE 两参数 owner，复用类型化转换、Unicode 15 简单大写、字符位置、NULL、4 MiB 输入预算及取消边界；保留函数名大小写和普通逗号式结果标签。公共逗号调用拒绝，AST Display 的逗号式仅用于内部 sanitized shape 复验；不通过文本重写/参数拼接执行 SQL。新增持久视图/default/check 沿用原 gate。

EXPLAIN 仅接受无 FROM、无额外查询子句、无子查询/聚合的标量 SELECT。经完整形状校验、真实 SELECT 准备绑定与普通 SELECT 鉴权后，报告实际单行空来源的 Project / Values Scan；不执行投影，不展示未采用的优化。计划标题为 `TP QUERY PLAN`，第二行保留固定 MO formatter 的箭头缩进与尾空格。FROM（含 DUAL）、WHERE/ORDER/LIMIT/DISTINCT/UNION、ANALYZE/VERBOSE/FORMAT 及其他语句明确拒绝；不宣称一般查询优化器或 EXPLAIN 已完成。

Confirmed（POSITION 与有界标量 EXPLAIN，`b7fc8fc2…`）：当前已交付头上先复现 POSITION 原文件 **6/13/0/0**；实现后同一冻结二进制串行回放 **36** 份未改官方原文件，全部严格完整，失败/忽略/异常/infra 为 0。仅新增 `function/func_string_position.test` **19/0/0/0** 一份（原 34 外），此前 35 份在本候选重新回放保持，不计新增、不跨候选加总。原 34 本次执行 **10** 份、新增 **0**、另 **24** 份未在最终范围执行；全部其余 **973** 份未在最终 36 范围执行，包含那 24 份，不相加。

399 项构建输入冻结；403 组字符串/NULL 输入在固定 MO 摘取行逻辑、Rust 原型与生产 SQL 路径逐项一致。固定 MO 原 parser 确认 IN 语法、逗号调用拒绝及大小写表头；explain 格式核对仅为源码摘取 formatter 与源码检查，未运行完整 MO 优化器/引擎。21 项不同 Rust 窄测、1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过；重复运行不加总。首次谓词转字符串测试假设已移除；crate 名误写、继承 Git 环境导致基线版本校验失败、完整 explain 包因缺 usearch.h/xxhash.h 编译失败及 parser 负例的 panic 均保留审计。

官方 case/result/resources、固定 tester、比较器和 wire 均未改。每份文件串行独立引擎/JVM，不是跨领域端到端；完整 wire 元数据未核。按用户本轮要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments；target 内独立实验不启用产品实验 feature。无新依赖、ABI、持久格式、配置或部署变化，未触碰现有 MO 容器。

`selected_scope_accepted=true` 仅指本次 POSITION 与直接回归的 36 文件子范围，`accepted_position_subscope=true`。encode_decode（BASE64/SERIAL）及此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败未在本候选重跑、不提升；更早 FIELD/HEX/REPEAT/RTRIM/LTRIM/SUBSTRING/SPACE/LIKE/insert_with_function/TEXT 状态保持。旧 29 文件、其他历史失败合范围与字符串整块仍未验收（`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`）。

[逐文件、来源与审计](../mo-regression.md#2026-11-14-position-与有界标量-explain-子范围验收)。

## 搜索与切片原文件验收（2026-11-14）

Confirmed（字符串搜索与切片原文件验收，`627e64cd…`）：本轮沿用已交付 CRC32 二进制，产品源码、构建输入和运行语义未改；七份所选原文件在当前头初次回放均已严格完整，无需重做实现。随后在同一冻结二进制上重新串行执行 **35** 份未改官方原文件，全部严格完整通过，失败/忽略/异常/infra 为 0。仅新增 REVERSE、OCTET_LENGTH、INSTR、MID、SPLIT_PART、SUBSTRING_INDEX、SUBSTR **七份原文件验收，均在原 34 内**，其余 28 份保持，不计新增。原 34 本次执行 **10** 份、新增验收 **7**、另 **24** 份未在最终范围执行；全部其余 **974** 份未在最终 35 范围执行，包含那 24 份，也包含本轮另行探索的两个失败文件，不相加。

本轮不改变设计或产品实现；复用已有字符串、绑定、查询、临时表与转换 owner，只扩充当前候选的官方原文件证据。固定 MO 源码核对与两份失败分类另行记录，不将新探索缺口扩成共同前置。

本轮探索另行保留失败：`function/func_encode_decode.sql` **46/61/0/0**（17 处 BASE64 调用未实现、18 处 serial/serial_full 调用未实现、26 处 serial_extract 语法拒绝）；`function/func_string_position.test` **6/13/0/0**（12 处 POSITION 表达式拒绝、1 处 EXPLAIN SELECT 拒绝）。两份不在最终 35 文件子范围内，未修复、不算通过；不把 serial、向量序列化、派生表或 EXPLAIN 扩成共同前置。此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败及更早登记缺口未重跑、不提升；旧 29 文件、其他历史失败合范围和字符串整块仍未通过。

397 项构建输入与 HEAD/已交付 manifest 逐项一致，官方 case/result/resources、固定 tester、比较器与 wire 均未改。每个原文件串行独立引擎/JVM，不是跨领域端到端；完整 wire 元数据未核。`make inventory` 通过且逐文件物理行数报告无变化；本轮只新增验收证据与文档，未重编译、未新增实现实验、未跑 Rust/Go 单测、Clippy、make check、1009、历史守护或旧读取器。无依赖、配置、ABI、权限、存储或部署变化，未触碰现有 MO 容器。[逐文件与审计](../mo-regression.md#2026-11-14-字符串搜索与切片七份原文件验收)。

日期：2026-11-13；2026-11-14 收口十文件子范围。状态：同一候选十份官方原文件已严格完整通过，按当前授权提交该子范围，字符串整块尚未通过验收。


## CRC32 与 TEXT/NULL 用户变量读取（2026-11-14）

固定 MO `func_unary.go::newCrc32ExecContext/builtInCrc32` 使用 IEEE CRC32，匹配器只接受一个 varlen/ANY 参数并返回 UINT32。新增锁定 crc32fast 1.5.3（MIT OR Apache-2.0），复用现有表达式、绑定、会话变量与 JSON owner；库仅进行内存计算，无 I/O 或权限入口，cfg-if 已存在。文本/BLOB 按原字节计算，SQL NULL 传播，输入上限 4 MiB，每 64 KiB 检查取消；数值、BOOL、日期、向量等不静默转字符串。

JSON 的正确输入是固定 MO ByteJSON，而非可见 JSON 文本。现有持久 JSON 文本会丢失整数/浮点来源（例如 1e2 展示成 100），本次仅支持递归不含数字的文档；任何数字明确拒绝。JSON owner 使用单输出缓冲编码 tag、LE entries/offset、排序 key、varint 字符串与 inline null/bool；输入与输出各限 4 MiB，增长前检查、每节点检查取消，解析沿用 serde_json 深度限制。编码临时值不改变持久格式。

`@a` 复用 Session 的已有变量表和 SET/EXECUTE USING owner。未引用单 @ 标识符按大小写不敏感名称读取，固定 TEXT 绑定，未定义或 NULL 为 NULL；其余存储类型在绑定及运行期明确拒绝。按执行时变量表读取，准备后 SET 生效；同批 SET 使用 staged 表，失败不发布。原数值等变量的直接 SET 复制和 EXECUTE USING 保持；不新增存储或事务状态，回滚不撤会话变量。Quoted 标识符仍是列，@@ 系统变量原路径保持；新用户变量表达式仅限 live Query/Insert/Update/Delete 与已有会话 SET 入口，持久视图/default/check 等明确拒绝。新 CRC32 持久视图沿用字符串函数 gate。

实现前 147 组固定 MO Go/Rust 原型的 ByteJSON 原字节和 IEEE checksum 全相同，生产 SQL 路径随后复验同组 checksum 全相同。最终同一 `627e64cd…` 串行 28 份未改官方原文件全部严格完整通过，仅 CRC32 68/0/0/0 新增（原 34 外），27 份保持；22 项不同 Rust、1 项客户端与 Clippy/build/fmt/inventory 通过。初次测试假设和真实客户端发现的 Cell::UInt/UINT32 冲突均已修正留证，wire 未改。只接受该子范围，不提升字符串整块、旧失败文件或完整 wire 的状态。[逐文件与审计](../mo-regression.md#2026-11-14-crc32-子范围验收)。无 ABI、权限策略、持久格式或部署变化，不触碰现有 MO 容器。

## DUAL 单行来源与 RIGHT/前后缀验收（2026-11-14）

五条 `ENDSWITH(... ) FROM dual` 的基线失败均为错误查找真实表。固定 MO `query_builder.go::bindTable` 明确将空来源或未限定库名 `dual` 建为 VALUE_SCAN、hasSingleRow=true；未限定的反引号名称也如此，`db.dual` 保留真实表。`mysql_sql.y::table_name` 经 `GetDbOrTblName`（lower=1）统一名称大小写。使用固定 parser 加该判定，与成熟 Rust sqlparser AST 原型和生产 SQL 的 54 组组合实验一致；不是 live MO 引擎对照，不提升完整字符集/名称设置兼容。

在现有 SQL owner 的 compile 路径中，先以 sanitized shape 完整 classify，再访问各查询 AST，将唯一未限定 DUAL 来源转成既有无 FROM 查询，然后执行原参数绑定、权限、临时来源路由和查询流水线。复用原单行空输入、WHERE、聚合、元数据、取消/预算及 INSERT SELECT 原子性；不在核心引入 wire 类型或新依赖。DUAL JOIN/逗号来源及表修饰、函数参数、列别名列表不静默丢弃。新持久 DUAL 视图拒绝；legacy compile_stored 不归一，保留可能已持久化的真实 unqualified dual 关系，避免无版本地改变旧定义语义。限定库名继续准备/执行鉴权与撤权检查。

20 项相关 Rust（含旧定义编译边界、同名真实表、预处理/子查询、事务回滚、鉴权撤权）和 1 项普通/预处理真实客户端窄测、库 Clippy/build/fmt/inventory 通过。同一 `79f42b71…` 串行 27 份原文件全部严格完整，新增前后缀与 RIGHT 两份原 34 外验收；RIGHT 基线已完整，无函数重做。此前25份只算保持。旧候选 CRC32 基线 39/29/0/0 保留，不扩 JSON/会话变量为共同前置。此前四失败未在本候选重跑，原 29 文件合范围、历史失败与字符串整块不提升；未跑 make check/1009/历史守护，完整 wire 未核。[机器证据](../mo-regression.md#2026-11-14-dual-与-right-前后缀子范围验收)。

## CONV 与新增字符串原文件验收（2026-11-14）

先在已交付 `d7698037…` 复现 `func_other_conv.test` 为 6/21/0/0、`func_conv.sql` 为 7/39/27/0。固定 MO `func_binary.go::Conv/convString/formatSignedToBase/conv*Direct` 和 `list_builtIn.go` 为依据；1,805 组 Go 行逻辑与 Rust 标准库实验一致后实施。进制为 2–36 的常量 INT64，文本完整解析（先有符号、再无符号），负整数按 UINT64 补码输出，小写字母；数值来源忽略 from_base，有限且在 INT64 范围内的 FLOAT/DOUBLE 向零截断。保留 Go ParseUint 拒绝正负号的规则，NULL/非法文本返回 NULL，先检查进制范围再求输入值。

复用 string_functions owner 和现有绑定/求值/DML 原子性，文本与二进制输入限 4 MiB，栈上固定 64 字节结果缓冲，保持语句/扫描行取消边界；无新依赖、ABI、格式、权限或部署变化。支持字面量、CAST、加减乘的常量进制子集，其余函数/变量/列进制、未类型化进制参数、DECIMAL/日期/JSON/BOOL 输入、非有限/越界浮点及新持久函数视图明确拒绝。带显式 INT64 CAST 的 NULL 进制返回 NULL；未类型化 NULL 进制按固定匹配器拒绝。完整协议元数据未核，不把当前函数子范围当字符串整块。

最终同一 `66237924…` 串行 29 份原文件，严格完整 25、失败 4，27 条上游忽略保留；仅 CONV other-file 27/0/0/0 与 EMPTY 11/0/0/0 新增验收（原 34 外，EMPTY 在基线已通过，无函数重做），既有 23 份保持。CONV 大文件 7/39/27/0 保留 precision65 对默认 VARCHAR（固定源码 width65535、既有 wire/JDBC 显示-1）冲突，行193还有 id/hex_value 旧列宽；BIN 33/1/0/0 的行44旧标签尾空格及 VARCHAR 期望与正确标签/INT32 冲突；FIND_IN_SET 29/7/0/0 保留两处命名主键与五处级联，REGEXP_REPLACE 46/2/0/0 保持。40 处反射确认值相同且元数据拒收，不改 tester/expected/wire/忽略状态。29 文件整组、历史失败和字符串整块未验收。1,805 组 Go/原型/最终生产 SQL、60 匹配器、19 Rust、11 客户端、Clippy/build/fmt/inventory 通过；原 34 新增0，另31未跑。只做定向验证，未跑 make check、1009、历史守护或完整 wire。[逐文件与审计](../mo-regression.md#2026-11-14-conv-与-empty-子范围验收)。

## AES_ENCRYPT / AES_DECRYPT（2026-11-14）

已交付 `d16b168a…` 上先复现未改 `function/func_string_aes.test` 为 **6/26/0/0**，该文件在原 34 外。依据固定 MO `func_binary.go::generateAESKey/pkcs7Padding/pkcs7Unpadding/getAESMode/AESEncrypt/AESDecrypt`、`list_builtIn.go`、类型匹配器和 sysvar 定义，提取固定 Go helper 与成熟 RustCrypto ECB/CBC 原型先实验，再接入独立 AES owner。复用现有 AES primitive 和类型化字符串/原字节转换，不改 ENCODE/DECODE 的 CTR 语义。

两函数均为 2–3 参数、返回 BLOB。默认 aes-128-ecb；aes-256-cbc 需要至少 16 字节 IV，只取前 16 字节。模式大小写不敏感，空串使用默认模式，其他模式返回 NULL；第一/二参数 NULL 传播，ECB 忽略第三参数的 NULL/短值，CBC 缺失/NULL/短 IV 返回 NULL。密钥按 16/32 字节 XOR folding，空密钥合法；PKCS7 加密，坏密文/坏 padding 返回 NULL。固定 Go unpadding 只检查 padding 不超过整个明文而非 16，因此保留超过一块的合法尾部重复字节规则。确定性 ECB/CBC 不附带认证标签；不改变认证或凭证处理。

Session 持有独立模式文本，支持 SET 的未限定/SESSION/LOCAL/@@session、字符串字面量及 DEFAULT；普通与 prepared 求值使用执行时模式。支持未限定/@@session 读取；GLOBAL 设置/读取、参数化 SET、复杂表达式/多赋值明确拒绝，不修改共享设置。新增持久 AES 函数视图仍拒绝；JSON、未接入类型转换继续拒绝。两项新增锁定库 cbc 0.1.2（MIT OR Apache-2.0）、ecb 0.1.2（MIT）只使用无默认 feature 的块模式 API，不加 block-padding 传递包；现有 cipher/aes 处理块算法，不自写 AES/CBC 链。依赖没有文件/网络/权限入口。

输入、密钥、IV 及输出各限 4 MiB，加密前校验完整 padding 后长度；原位转换输出，密钥折叠与块操作每 64 KiB 检查取消。没有 ABI、持久格式或部署变化。仅编译、窄测和对应官方原文件/直接回归，不跑 make check、1009 或历史守护；独立子范围不提高历史失败整组或字符串整块状态。最终同一 `d7698037…` 上 AES **32/0/0/0**，新增完整通过 1 份（原 34 外），既有 22 份保持，REGEXP_REPLACE **46/2/0/0** 仍失败。1,410 组固定 Go/原型/生产 SQL 一致、210 匹配器、19 项 Rust、10 项客户端及库 Clippy/build/fmt/inventory 通过；391 份构建输入、官方输入及 tester 不变。仅 AES 子范围通过，24 文件合范围、历史失败整组与字符串整块未通过；完整 wire 未核。[逐文件、失败记录与审计](../mo-regression.md#2026-11-14-aes_encrypt--aes_decrypt-子范围验收)。

## REGEXP_INSTR / REGEXP_REPLACE（2026-11-14）

先在已交付 `2c108c49…` 上复现两份官方原文件为 66/35/0/0、35/13/0/0；两份均在原 34 外。以固定 `func_builtin_regexp.go::regularInstr/regularReplace`、`list_builtIn.go` 重载及 `type_check.go::fixedTypeMatch` 为依据，逐字提取 Go helper 与 Rust regex 原型实验后实施，复用现有 regexp owner、共同语法和类型化转换，不加依赖、ABI 或持久格式。

INSTR 为 2–5 参数、默认 pos/occurrence=1、retOption=0，返回 INT64；位置/次数转 INT64，第五参数受检 INT8，BOOL 数值参数拒绝。按 1-based 字节位置在切片内匹配，option=1 返回匹配末尾后一字节位置，未找到返回 0。空 pattern 是合法正则，不沿用 SUBSTR 的空 pattern NULL 规则。固定源码负 option 会在匹配存在时 panic，本地始终明确拒绝负 option；切开 UTF-8 的 INSTR 位置也明确拒绝，不模拟崩溃或修改字节。

REPLACE 为 3–5 参数、默认 pos=1/occurrence=0，返回默认 VARCHAR；任一 NULL 传播，空 source 按源码先报位置错误。replacement 为字面量，$ 与反斜杠不展开。保留固定源码的区间重匹配：先在完整原串找 start >= pos-1 的匹配；无匹配/指定次数不存在时返回原串；occurrence=0 只要有一个合格匹配即替换完整原串（含 pos 以前匹配）；正次数从选中匹配起点到下一个匹配起点或串末重新运行正则，锚点/词边界上下文随区间变化。REPLACE 的 pos 只筛选起点，因此允许处于 UTF-8 字符中途的字节位置。

沿用每语句四项缓存、4096 字节模式、4 MiB 输入、512 KiB 编译程序/256 KiB DFA 和 16 MiB 加权搜索预算。逐个查找匹配而不分配完整匹配向量，每次搜索扣除整个剩余输入权重、前后检查取消；REPLACE 第二次区间搜索继续累计预算，逐段复制前检查 4 MiB 输出上限。已核准的 * / + / ? 缺操作数错误按本函数包装为固定 invalid argument；其他差异语法/未接入转换仍显式拒绝。新增持久函数视图继续拒绝。按用户要求不跑 make check、1009 或历史守护，独立子范围不提升字符串整块与历史失败范围。

最终同一 `d16b168a…` 上 INSTR **101/0/0/0**，新增严格完整通过 1 份、在原 34 外；既有 21 份直接回归保持，REPLACE **46/2/0/0** 原行 1/4 的正确标签被原 result 尾空格拒绝。固定 parser/heading 路径及 tester 反射确认标签为原因，最初精度归因已被 Refuted；不改 wire/expected/tester 或忽略状态。440 组输入、863 次支持内操作对照一致，546 条匹配器、18 项 Rust、9 项客户端及库 Clippy/build/fmt/inventory 通过；两处新增断言及实验比较器修正，失败证据保留。仅 INSTR 子范围通过，23 文件整组与字符串整块未通过；完整 wire 未核。[逐文件、源码与审计](../mo-regression.md#2026-11-14-regexp_instr--regexp_replace-子范围验收)。

## REGEXP_LIKE / REGEXP_SUBSTR（2026-11-14）

先在已交付 `1183ddc4…` 上复现两份官方原文件，分别为 45/15/0/0、35/17/0/0；两份均在原 34 外。固定 `func_builtin_regexp.go::regularLike/getPureMatchType/regularSubstr`、`list_builtIn.go` 与类型匹配器为依据，提取 Go helper 和 Rust 原型先做对照实验。LIKE 默认大小写敏感，i/c 最后者决定，m/n 幂等；SUBSTR 默认 pos/occurrence=1，位置按字节，空 pattern/NULL/未匹配返回 NULL，空 source 的非空搜索报位置错误。相邻非空匹配后的空匹配跳过，保留 Go 的左优先匹配。返回 BOOL / 默认 VARCHAR；新增持久视图仍拒绝。

复用已锁定 regex 1.13.1，新直接声明现有传递包 regex-syntax 0.8.11，用 AST owner 校验共同语法而非手写正则解析器；未新增包/版本。其 MIT OR Apache-2.0 许可证已核，组件仅处理授权表达式内存，不增加文件/网络/权限入口。Go 的 Perl 字符类和词边界按 ASCII 显式转换（尤其 \s 不含 VT）；Unicode property、Rust 类集合运算/扩展 flags、单个非零八进制转义、前导零次数和未接入语法明确拒绝。非 ASCII 大小写折叠、非法 UTF-8 输入和切开 UTF-8 的字节位置拒绝，不替换原始字节后返回错误结果。其他无效正则尚未全面对齐 Go 文案；缺参数的 * / + / ? 诊断来自固定源码和 std regexp 实验。

独立 regexp owner 持有每语句最多四项缓存，模式及 flags 各限 4096 字节，输入限 4 MiB，编译程序 512 KiB、DFA 256 KiB；AST 深度 64、嵌套计数乘积最多 1000。语句搜索工作预算 16 MiB，以翻译模式长度乘最大嵌套次数作为保守权重；每次 find_iter 推进都扣除整个剩余输入的权重，覆盖其二次最坏成本，前后检查取消；不分配完整匹配结果向量。缓存与累计预算不跨语句/会话共享，不改变既有 LIKE owner。无 ABI、存储格式或部署变化。按本轮指示只编译、窄测和对应原文件/直接回归，不跑 make check、1009 或历史守护。字符串整块与此子范围分别验收。

最终同一 `2c108c49…` 上两份新正则原文件及 19 份直接回归均严格完整通过，无忽略/失败/异常/infra；仅新增 2 份在原 34 外。932 组支持内原型/生产 SQL 对照一致，238 组支持边界，294 匹配器记录，40 项不同 Rust、8 项客户端及库 Clippy/build/fmt/inventory 通过。首次启动中止保留为 blocked，新 label 同二进制复验通过；完整 wire 未核、字符串整块未通过。[逐文件与审计](../mo-regression.md#2026-11-14-regexp_like--regexp_substr-子范围验收)。

## UUID 校验与字节转换（2026-11-14）

当前已交付 `a0215a94…` 上先复现 `function/func_string_uuid2.test` 为 4/57/0/0。固定 `func_builtin.go::parseUUIDString/isMySQLUUIDFormat/uuidToBin/unswapUUIDTimeParts/makeBoolParamGetter`、`list_builtIn.go`、`types/uuid.go` 及 moerr 为依据；730 组 Go/Rust 解析、规范文本与交换往返实验一致，105 条固定匹配器记录完成后实施。沿用 string_functions owner、受预算的类型化字节转换和 Rust 标准库 ASCII/十六进制转换，无需新增 UUID 随机生成器或依赖。

IS_UUID 返回 BOOL，接受严格的 32 位十六进制、36 字节带横线及花括号包围的 36 字节格式，不接受 URN、前后空白或宽松解析。UUID_TO_BIN 返回默认 VARBINARY，BIN_TO_UUID 返回默认 VARCHAR；交换模式将时间段重排并支持逆变换。标志按数值是否非零判断，保留小数及精确 DECIMAL 非零，不先取整；字符串只在本函数按固定 Go TrimSpace/ParseFloat 规则解析并使用源码已核准的错误，不改变普通 CAST/BOOL owner。Go 十六进制浮点及数字分隔符文本尚未接入，明确拒绝；其他支持类型沿用现有转换，JSON 等未实现转换仍拒绝。NULL 输入优先于本函数标志解析，NULL 标志优先于 UUID/字节长度校验。

输出固定为 16 或 36 字节，输入/标志沿用 4 MiB 预算及现有语句/扫描取消边界；无新权限、网络、ABI、格式或部署变化。新增持久函数视图继续拒绝。仅对本子范围编译、窄测和对应未改官方原文件验收，不跑 make check、1009 或历史守护；字符串整块保持未验收。

最终同一 `1183ddc4…` 上 UUID 原文件 61/0/0/0，另外 18 份当前候选直接回归均严格完整通过；新增 1 份在原 34 外，原 34 新增 0。385 份构建输入与官方输入/tester 不变，36 项 Rust、7 项普通/预处理客户端窄测及库 Clippy/build/fmt/inventory 通过；完整 wire 未核。仅本次 19 文件子范围验收通过，历史失败与字符串整块状态不提升。[逐文件与实验](../mo-regression.md#2026-11-14-uuid-校验与字节转换子范围验收)，[机器审计](../../compatibility/results/2026-11-14-string-uuid-codecs-audit-macos-arm64.json)。

## ENCODE / DECODE（2026-11-14）

先在已交付 `b320b9a9…` 实跑 `function/func_decode_encode.sql` 为 0/13/0/0。固定 `func_unary.go::generateSHAKey/generateInitializationVector/encodeByAES/decodeByAES` 提取实验和 RustCrypto 对照 93 组一致，包含 NULL、中文、原始字节、AES 块边界、长度 255/256/257 和 4 MiB 输入/密钥；固定匹配器 84 条记录确认输入及密钥转换，实验通过后实施。

复用 string_functions owner 和类型化字符串/原字节转换，SHA256(key) 为 AES-256 密钥，SHA256(key || 输入字节长度低八位) 的前 16 字节为 IV；RustCrypto aes 0.8.4、ctr 0.9.2 实现大端 128 位 CTR，不另写密码算法。ENCODE 返回 BLOB，DECODE 返回默认 VARCHAR，非法 UTF-8 解码结果保留原字节；NULL 传播，空串/空密钥合法，错误密钥不触发认证错误，保留固定 MO 的确定性、无认证标签语义，不改变认证/凭证功能。

新增两项 MIT OR Apache-2.0 依赖仅处理内存字节，不增加文件/网络/权限入口；输入与密钥各受 4 MiB 限制，输出与输入等长，原位异或避免再复制完整输出，IV 派生不拼接复制密钥。保留现有语句入口/扫描行取消检查和会话权限。JSON、未接入的转换及新增持久函数视图仍拒绝；无 ABI、持久格式或部署变化。按本轮要求只做编译、窄测和对应官方原文件回放，不跑 make check、1009 或历史守护；独立子范围与字符串整块分别验收。

最终同一 `a0215a94…` 上 ENCODE/DECODE 原文件 13/0/0/0，另 17 份直接回归保持严格完整通过；仅新增 1 份，在原 34 外。383 份构建输入与官方输入/tester 不变，最终 44 项 Rust、6 项普通/预处理客户端窄测及库 Clippy/build/fmt/inventory 通过。首次新增边界断言触发既有总结果预算，仅修正断言返回短摘要后通过，保留日志；完整 wire 未核。本次 18 文件子范围通过，历史失败和字符串整块状态不提升。[逐文件与实验](../mo-regression.md#2026-11-14-encode--decode-子范围验收)，[机器审计](../../compatibility/results/2026-11-14-string-encode-decode-audit-macos-arm64.json)。

## SOUNDEX（2026-11-14）

先在已交付 `302c8fb1…` 上复现唯一直接目标 `function/func_string_soundex.test` 为 6/15/0/0。固定 `func_unary.go::SoundexString/Soundex`、`list_builtIn.go` 和匹配器为依据，301 组非 NULL Go/Rust 实验一致、21 来源匹配器记录完成后实施。复用现有 Unicode 15 简单大写和类型化字符串/原字节转换，不使用 full uppercase 展开或通用 Soundex 包，以保留固定 MO 的首字母不初始化去重编码、元音/H/W/标点不重置编码等规则。NULL 传播，非字母忽略，无 ASCII 字母返回 0000，四字符结果仍为默认 VARCHAR。

按字节扫描有效 UTF-8 片段，无效字节在固定 Go 中变为 U+FFFD、不会产生 ASCII 字母，因此可直接跳过。算法不分配完整大写副本，常量大小输出；单次输入限制 4 MiB，保留既有语句/扫描取消边界。JSON、未支持的类型转换及新增持久函数视图仍拒绝。无新依赖、ABI、格式或部署变化；只做窄测、编译和对应原文件验收，不跑全仓门禁或全量。SOUNDEX 子范围与字符串整块分别验收。

最终同一 `b320b9a9…` 上 SOUNDEX 原文件 21/0/0/0，另 16 份直接回归保持严格完整通过，无忽略、异常或 infra；新增 1 份在原 34 外，原 34 新增 0。381 份构建输入及官方输入/tester 不变；40 项 Rust、5 项普通/预处理客户端窄测、库 Clippy/build/fmt/inventory 通过。仅本次 17 文件子范围验收通过，字符串整块及历史失败范围不提升；完整 wire 未核。[逐文件、来源和实验](../mo-regression.md#2026-11-14-soundex-子范围验收)，[机器审计](../../compatibility/results/2026-11-14-string-soundex-audit-macos-arm64.json)。

## 字符串摘要（2026-11-14）

在已交付 `6d71bb82…` 上先复现 MD5、SHA/SHA1、SHA2 三份原文件，再以固定 MO `func_unary.go::Md5/SHA1Func`、`func_binary.go::SHA2Func/isSha2Family` 和 `list_builtIn.go`、`function_id.go` 核准语义。独立 Go/Rust 实验 81 组一致，匹配器 80 条记录确认字符串来源/位数的不同转换边界。摘要沿用 string_functions owner 的类型化字符串/原字节和受检 INT64 转换；保留精确 DECIMAL scale、NULL 和 VARCHAR，小写十六进制。SHA 是 SHA1 别名；SHA2 的 0 等同 256，非法位数返回 NULL，BOOL 位数按固定匹配器拒绝，未接入二进制到数值转换仍拒绝。新增持久函数视图沿用拒绝策略。

复用已锁定 `sha1 0.10.6`，增加同系列 RustCrypto `md-5 0.10.6` / `sha2 0.10.9`，共用现有 digest 依赖；算法不自行实现。两包 MIT OR Apache-2.0，无文件/网络/权限入口，只处理当前表达式合成或已授权行的字节；每次摘要输入上限沿用 4 MiB，以限制单次不可中断计算，状态常量内存、输出最多 128 字节，保留既有语句入口与扫描取消检查。无认证、ABI、持久格式或部署变化；本次不跑全仓门禁或全量，三文件子范围与字符串整块分别验收。

本次同一 `302c8fb1…` 上三份摘要官方原文件及十三份直接回归均严格完整通过；新增三份均在原 34 外，不与旧候选加总。32 项 Rust、4 项普通/预处理真实客户端窄测、库 Clippy/build/fmt/inventory 通过，未跑 make check、1009 或历史守护，完整 wire 未核。仅此子范围已验收，历史整组与字符串整块状态不提升；[逐文件及代码实验](../mo-regression.md#2026-11-14-字符串摘要子范围验收)。

## 字符串选择与位集合（2026-11-14）

固定 MO `func_binary.go::eltCheck/Elt/fieldCheck/FieldString/FieldNumber/makeSetCheck/MakeSet/exportSetCheck/ExportSet`、`list_builtIn.go` 与 `func_cast.go` 为依据，沿用 string_functions owner 和已有转换/预算，不新增依赖、ABI 或持久格式。先在同一已交付 `3b52375a…` 复现四份原文件，再运行固定行逻辑与 Rust std/已有 Unicode 15 简单折叠包实验后实施。

ELT 索引转 INT64（UINT64/位字面量保留无符号，越界 NULL），只有选中的 NULL 候选传播；二进制候选使结果为 BLOB。FIELD 全字符串按 Go EqualFold 的简单折叠（不做扩展映射或规范化），同源整数保持精度，其余支持的数值混合转 DOUBLE；NULL 不匹配，返回第一个索引或 UINT64 的 0。MAKE_SET 跳过 NULL 候选、忽略 64 位外的位置，保留空项间的逗号；二进制候选返回 BLOB。EXPORT_SET 的 NULL on/off/bits 传播，NULL separator/count 分别使用逗号/64 位，位数截到 1–64，返回 VARCHAR。位掩码浮点按源码 getter 截断后取无符号位；DECIMAL fallback 的未类型化读取、非有限/越界浮点及未接入的二进制数值转换不模仿，明确拒绝。新增函数持久视图继续拒绝，不改既有五/六/11 文件阶段或字符串整块状态。

固定 `mysql_sql.y::mo_cast_type` 及真实 `parsers.Parse` 实验核准 INT32 并非合法 CAST 类型；沿用 sql.rs 的 CAST 类型 token owner 和通用位置诊断，在绑定前拒绝，兼顾嵌套/引号类型，不影响同名投影别名、文本或旧格式读取。不是按 MAKE_SET 语句特判。最终同一 `6d71bb82…` 上 ELT、MAKE_SET、EXPORT_SET 三份原文件均新增严格完整通过（原 34 外），既有十份保持；FIELD `61/15/0/0` 保留主键/级联及 tester 读取 CR 为 LF 的失败。三函数子范围通过，14 文件整组与字符串整块仍未通过；不跑全仓门禁或全量，不以历史候选加总。[逐文件、源码实验和边界](../mo-regression.md#2026-11-14-字符串选择与位集合子范围验收)。

## ASCII / ORD / CHAR / UNHEX 字节转换（2026-11-14）

复用 string_functions 的类型化字符串、受检整数转换和结果预算；无新依赖、ABI 或持久格式。固定 MO `func_unary.go::StringSingle/IntSingle/UintSingle/OrdString/unhexToBytes`、`func_builtin.go::builtInChar/Check` 和 `list_builtIn.go` 为依据。ASCII 返回 UINT8 首字节（空串 0），ORD 返回首字符 UTF-8 字节的小端 INT64（非法 UTF-8 只取首字节），CHAR 返回 VARCHAR 字节串，负数为零、非负数取低字节、UINT64 按固定 getter 转 INT64。UNHEX 奇数位左补零、非法十六进制返回 NULL，保持 BLOB 返回类型和原字节，不改 wire 迎合旧 expected。

CHAR 布尔/日期等固定匹配器拒绝的来源继续拒绝，尚未接入的二进制到数值等转换不扩为前置；NULL 传播，新增函数持久视图继续拒绝。先在同一已交付候选复现五份原文件，再以提取源码和 std 对照实验确认后实施，只做窄测与对应原文件。五份均在原 34 之外，独立子范围不提升先前五/六文件阶段或字符串整块。

验收：同一 `3b52375a…` 上 ASCII、ORD、CHAR、UNHEX 四份原文件均新增严格完整通过，上一轮六份直接回归保持。HEX/UNHEX 组合文件 `138/1/0/0` 的第 80 行仍因固定 tester 将表头四空格拆成两列而失败；反射调用原解析器确认正确单列元数据被拒绝，不改工具、expected、wire 或忽略状态。四函数子范围通过，11 文件整组和字符串整块仍不通过；[逐文件、实验及限制](../mo-regression.md#2026-11-14-字符串字节转换子范围验收)。CHAR 校验复用 conditional 的谓词识别，避免部分共享绑定器以整数表示谓词而误接受 BOOL；不改变存量条件表达式行为或持久类型。

## QUOTE / STRCMP / INSERT 有界扩展（2026-11-14）

沿用 string_functions owner 和现有类型化字符串/整数转换、4 MiB 结果预算，不新增依赖、ABI 或持久格式。固定 MO `f964de9…` 的 `func_unary.go::QuoteString`、`func_binary.go::strcmp/Insert` 及 `list_builtIn.go` 是语义依据：QUOTE 双写单引号并转义控制字符，STRCMP 按字节字典序返回 INT8，INSERT 按 Unicode 字符的 1 起始位置替换，非正长度只插入，无效位置原样返回。NULL 传播；无效 UTF-8 按 Go 每个非法字节替换，INSERT 的 replacement 字节原样保留。长度安全截到剩余字符，拒绝复制固定 Go 极端长度溢出 panic。

`mysql_sql.y` 将 `BINARY literal` 构造成同名函数；本地 TypedString Binary(None) 接入既有 BINARY 的 255 字节转换，不放开其他 typed literal。新增函数及该字面量仍禁止持久视图。只做源码提取/标准库对照实验、必要窄测与直接官方文件；本子范围三份文件不在原 34 中，结果单列，不提升既有五/六文件阶段或字符串整块状态。

最终 `4e23b53f…` 上 QUOTE 18/0/0/0、STRCMP 50/0/0/0、INSERT 22/0/0/0 均新增严格完整通过（原 34 外），FORMAT/LENGTH/REPLACE 三份回归保持通过，无忽略、异常或 infra；373 份构建输入一致。三函数子范围通过，原 34 新增 0、另 31 份未在最终候选执行。窄测、最终库 Clippy/build/普通与预处理客户端/inventory 通过；未跑 make check、1009 或历史守护。TEXT 两份只保留起点失败基线，不在最终候选验收。[源码实验、逐文件及限制](../mo-regression.md#2026-11-14-字符串编辑函数子范围验收)。

## 十文件子范围交付边界

2026-11-14 在构建输入未变的 `bbd67008…` 上只串行重跑指定十份原文件，全部严格完整通过，无忽略、异常或基础设施错误；完整清单见[统一验收](../mo-regression.md#2026-11-14-字符串十文件子范围统一验收)。原 34 另 24 份未执行，不以不同候选结果或历史守护加总。按用户本轮明确授权提交推送已验收子范围及累计共同依赖；其它已实现但未验收路径仍保留限制，不将后续能力总清单作为阻挡本子范围交付的前置条件。此前未提交冻结、失败和工程记录保留为历史事实。沿用相同源码已经通过的工程门禁，本轮不再执行 `make check` 或 1009；后续字符串文件先复现、窄测、对应官方原文件验收，不扩展到外键/CTE/窗口/几何。ABI 14 和持久格式最高 v63 继续遵从已记录的拒读和恢复契约，不部署。

## LENGTH、切片语法与 FORMAT 的有界接续

十文件实现已提交推送为 `f9e8c78`。在相同 bbd 二进制上另行串行复现六文件，LENGTH 53/2/0/0、REPEAT 107/1/0/0、RTRIM/LTRIM 152/2/0/0、SPACE 55/0/2/0、FORMAT 68/151/0/0、SUBSTRING 237/22/0/0；不继承旧 FORMAT/SUBSTRING 数字。见[基线证据](../../compatibility/results/2026-11-14-string-next-baseline-regression-macos-arm64.json)。

仅扩展现有 owner：`sql.rs` 的 MySQL 方言钩子复用 sqlparser 0.53 的 SUBSTRING 解析器支持 MID/SUBSTR 的 FROM/FOR，并保留别名拼写；省略 INTO 的 INSERT 复用同一 shape 校验与写入执行器，其他未支持修饰不放行。`validate_from` 与 JOIN executor 同时允许无条件 INNER JOIN，沿用连接基数/字节/取消预算，不扩展其它 JOIN 能力。依据固定 MO `mysql_sql.y::substr_option/join_table`（inner join 的条件可选），以及 `query_builder.go` 的 INNER/CROSS 连接分支。单表聚合将来源表/别名传给已有列诊断接口，对齐 `base_binder.go` 的 `boundCols = table+"."+col` 和 `query_builder.go` 的未分组列错误。嵌套数值 CAST 标签复用已有 numeric_cast owner。

FORMAT 的纯文本算法独立放在 `number_format.rs`，绑定/求值仍归 string_functions；从固定 MO `pkg/vectorize/format/format.go` 移植 locale 分组和前缀、科学计数法、scale、舍入语义，保留 Apache-2.0 来源声明及 NOTICE。复用 Rust 标准库浮点解析/格式化和已有类型化字符串转换，无新包、ABI 或持久格式。两参数任一 NULL 返回 NULL，第三参数 NULL/未知 locale 使用 en_US；首参数日期类按 `func_binary.go::formatCheck` 拒绝。直接调用固定 Go 源码的实验确认 scale=0 截断、负数舍入分支丢负号、非法数字前缀固定小数点等现有语义；不自行套用通常的数据库 FORMAT 舍入规则。输出/scale 受 4 MiB 预算限制，非 ASCII 数字显式拒绝，空串和单个减号不会触发上游越界。新增函数持久视图沿用拒绝策略。

SUBSTRING 的 IN 结果 BOOL 元数据和 BLOB 旧结果冲突不在此补丁改 wire 规避：`list_operator.go::IN` 明确返回 BOOL，但现有存量视图将 IN 列类型保存为 INT，直接改变 binder 会触发 `engine/view_query.rs::same_columns` 拒绝，需单独设计类型/视图升级。`list_builtIn.go::SUBSTRING` 的 BLOB 重载明确返回 BLOB，维持现有正确重载，保留旧 result 期待 VARCHAR 的失败。REPEAT/RTRIM 的固定 tester 拆列失败仍保留 failed，不记 upstream-ignore；SPACE 的两条真实上游忽略不计严格完整通过。本接续只做窄测、构建和对应原文件验收，不再跑全仓门禁或全量。

FORMAT 回放后发现 `schema::coerce` 的文本转换 guard 只覆盖 bounded integer，漏接 BIGINT。按 `func_cast.go::castFromString/strToSigned`，将 BIGINT 接入已有受检 CAST，不扩展其它来源/目标或主键能力；窄测覆盖 NULL、十六进制、上下界、非法文本、参数 UPDATE 和失败批量原子性。最终 `3fa16f8b…` 上 LENGTH 55/0/0/0 新增严格完整通过 1 份；FORMAT 207/12/0/0 仍失败，原 34 另 32 份未执行。前一 7b 上 SUBSTRING 253/6/0/0，最终未重跑。仅 LENGTH 子范围通过，不宣称 FORMAT 或整块完成；工程与逐文件证据见[本次定向接续](../mo-regression.md#2026-11-14-length-子范围及-formatsubstring-定向接续)。

## 搜索、替换及切分共同能力接续（实施中）

接续现有 owner 实现 REPLACE、INSTR、LOCATE、SUBSTRING_INDEX，及原字符串用例共同依赖 FIND_IN_SET/FINDINSET、EMPTY、STARTSWITH、ENDSWITH 和 BIN。依据固定 MO `func_binary.go::Replace/FindInSet/subStrIndex/getCount/StartsWith/EndsWith`、`vectorize/instr.Single`、`func_locate.go`、`func_unary.go::Bin/BinFloat/Empty` 与 `type_check.go::fixedTypeMatch/initFixed3`；不改官方输入或比较器。

REPLACE、分隔符及集合匹配、前后缀保留原始字节，大小写敏感；空搜索串不替换，空集合字符串仍有一个空项。INSTR 的 ASCII 快路径和 Unicode 简单小写规则、LOCATE 的简单大写及字符位置复用固定 Unicode 15 数据；LOCATE 三参数保留源码的字节长度预检查和字符起点规则。SUBSTRING_INDEX 按从左开始的非重叠分隔符选择前/后段，浮点计数向零截断、UINT64 超范围饱和，最小负整数返回整串。BIN 的文本参数复用受检 signed CAST，DECIMAL 按重载转 DOUBLE，浮点在 int64 范围内截断，负整数输出 64 位补码；普通二进制列到数值等未接入转换仍明确拒绝。

字节查找使用锁文件已存在的 `memchr = 2.8.3` 的安全 memmem API（MIT/Unlicense），提升为直接依赖；该库无网络、文件或凭证入口，Finder 仅借用输入且常量额外空间、线性最坏搜索时间。REPLACE 先扫描计算并检查输出预算，切分不构造全部片段数组；Unicode 展开沿用 4 MiB 上限。单次扫描受既有输入预算约束，不增加后台任务或取消机制。绑定、嵌套、写入、聚合及普通/预处理报文复用既有入口，新增函数继续拒绝持久视图，无 ABI 或持久格式变动。工程及官方结果须对新源码单独验证；此前 SHA `35d38860…` 的结果保留为历史，不覆盖本接续。

同组原文件还依赖 `DATE_FORMAT(REPLACE(...),...)`、`SUBSTRING_INDEX(...,ABS(-2))` 和 UINT64 计数取余。复用 chrono、已有日期/时区转换、算术 owner 及 fixedTypeCastRule1 补入 DATE_FORMAT 常用日历/时钟 token、受检标量 ABS 的整数/浮点/文本子集和 UINT64 MOD；不合入保全数学分支。DATE_FORMAT 暂只接受字面量或参数格式，周编号 token 显式拒绝；未知 token 按 MO 输出该字符、尾 `%` 丢弃。ABS 的 DECIMAL 及中间表达式仍拒绝，向量重载保持原行为。UINT64 MOD 的窄整数组合沿用 UINT64 提升；与 BIGINT 的组合按 fixedTypeCastRule1 返回 DECIMAL(38,0)，源值范围完整落在 Rust i128 中，复用标准整数余数实现精确结果，未扩展通用 DECIMAL 中间运算。按原 session/DML 除零策略处理，窄 signed 来源的负数到 unsigned 和 UINT64 除法仍拒绝。新定义同样拒绝持久视图。

## 字面量共同入口接续（实施中）

同块补齐长度结果组合：固定 `type_check.go::fixedTypeCastRule1` 将 UINT64 与 UINT64 或小于 BIGINT 的整数提升至 UINT64。复用原算术 owner 及数值 CAST 的范围检查实现加、减、乘，使用 Rust checked 运算；NULL 传播，越界不截断，语句失败不保留部分写入。UINT64 与 BIGINT 的组合需 DECIMAL128，除法及完整隐式转换仍拒绝；新增 UINT64 算术的持久视图拒绝，保留旧读取器契约。

冻结 SHA `473b4333…` 的 6 文件中 HEX 为 8/1/0/0，唯一失败是 B'...' 表达式入口，不能归因于 tester；BINARY 也存在 DATE/TIMESTAMP 类型化字面量入口缺失。该候选源码与后续改动分开验收，冻结证据保留原样。

固定 MO `mysql_sql.y:12291–12349` 将 DATE/TIME/TIMESTAMP 后的字符串转成同名单参数函数；本实现让 sqlparser 的 TypedString 与这些函数共享既有 calendar、duration 与 session zone owner。支持已实现的字符串、日期和日期时间来源，以及 TIME 的整数/DECIMAL 和 TIMESTAMP 的既有 timestamp 来源；其他类型显式拒绝。字符串在 scale 6 解析，函数结果元数据按 MO 的 scale 0 展示，TIMESTAMP 的日期时间及瞬时来源截断至秒。既有时间类型的日期范围、错误和完整协议限制仍适用。

固定 `base_binder.go:2470–2478` 与 `util/eval_expr_util.go::DecodeBinaryString` 将 B'...' 和 0b... 都保留为左补零的原始字节。候选改为保留 sqlparser 字节字面量 AST，复用标准 Rust 受检运算和现有结果预算，按原位串显示字段标签；字面量在数值 CAST、XOR、整数比较、字符串计数及截取位置、OCT、算术和一元正负号中按数值上下文转换，不将普通二进制列解释成数字。两个字符串的加法仍遵循 MO binder 的 CONCAT 规则，包括字节字面量；字符串输入保留前导零及非 UTF-8。空串及超八字节的数值转换明确拒绝，纯字节结果仍可保留任意预算内长度。新持久视图继续拒绝，不扩展旧读取器必须理解的新表达式 SQL。

整数和浮点列的直接字面量赋值复用数值 CAST；默认值转换后归一为普通数值及对应 SQL，不给旧读取器留下需执行的新语法。INSERT SELECT 在既有授权、准备与物化路径中仅给顶层显式投影的直接字面量保留数值属性，并在空输入及 prepare 时也校验范围；普通二进制列、派生表达式及带通配符投影的字节到数值转换明确拒绝。格式和 ABI 仍沿用此前 v61/14，本接续不新增依赖。

补充小测试实际复现了 REPEAT 的位串计数被绑定拒绝，以及默认值的语法形状检查遗漏；接入共同数值入口和默认形状校验后，35 项相关测试通过、2 项旧读取器条件忽略。一次编译因闭包借用生命周期约束失败，改为沿用求值器的推断生命周期后通过；原日志保留。此前工程检查在补齐这些入口前中止（143），不计作最终门禁。

## 决定

在现有字符串表达式绑定、求值和结果元数据路径实现 `LPAD`、`RPAD`、`REPEAT` 和 `SPACE`。填充长度按 Unicode 码点计数，超出 0–65535 返回 NULL；需要扩展而填充值为空时返回空字符串。重复次数为非正数时返回空字符串，结果字节数超过 65535 返回 NULL；乘法溢出和空串的大次数无需分配大结果。`SPACE` 对负整数返回空串，超过 8000 返回错误。表达式结果仍受现有 4 MiB 上限约束。

字符串位置支持已有整数、BOOL、浮点、DECIMAL、DATE、DATETIME、TIMESTAMP、TIME、字符及 NULL 子集。直接 DECIMAL 字面量在通用浮点求值前保留原文本并复用有界精确转换；填充/重复计数按 MO signed cast 四舍五入，`SPACE` 的 DECIMAL 走 unsigned cast 向零截断，负数返回范围错误；整数负数仍为空串，显式浮点按 signed cast 四舍五入。计数在其他 NULL 参数前执行转换，不能吞掉错误。浮点文本复用 MO `floatToBytes` 的阈值和 FLOAT/DOUBLE 最短精度规则；日期时间按声明小数位展示，TIMESTAMP 使用会话时区。只拦截直接数值字面量及其括号/正负号，不伪装为通用 DECIMAL 表达式求值；纯 DECIMAL 中间计算仍明确拒绝；绑定层按实际子表达式类型允许 FLOAT/DOUBLE 与直接小数字面量的加、减、乘，内部纯 DECIMAL 子表达式不会因外层浮点操作数而放行，字面量最多 65 位、scale 最多 38。完整类型和二进制字符串、错误及字符集仍待对齐。持久视图沿用字符串函数的拒绝策略，以免旧读取器执行不支持的新定义。新函数在可绕过常规绑定的用户变量赋值和 LIMIT 入口也验证参数。

接入相加时的 70 段链测试实际触发调试测试进程栈溢出：parser 的递归上限不限制左结合 AST。SQL owner 因此在 infix 克隆左操作数前及完整 AST 进入绑定前检查表达式深度，上限为 24；宽而浅的表达式仍由 4 MiB 结果预算约束。超过深度会显式返回解析错误；这也限制其他 SQL 及旧持久定义中的过深表达式，是登记的资源兼容差异，不等同 MO 的资源模型。

2026-11-20 接续：Matrixflow `WorkflowRepository.UpsertWorkItemMetadataBatch` 固定每批读取 100 个身份，每项三个等值条件以 AND 组合、项间以 OR 组合，原 24 上限会拒绝真实 worker 注册。完整 statement 的 AST 绝对深度上限调整为 128，sqlparser recursion limit 24 保持不变；129 项生产形状仍返回 1064。只提高上限会在既有 8 MiB 测试栈的执行阶段溢出，因此连续同一运算符的 AND/OR 左结合链改为有界迭代求值。展开时剥离 Nested，只合并与根节点相同的运算符，保持从左到右、双侧求值及 SQL 三值逻辑；混合嵌套和其他表达式仍走原递归路径。该变化不提高 64 列、16 MiB 扫描/写集、4 MiB 表达式结果或其他资源预算。

同块补齐 MO binder 的字符串两侧 `+` → CONCAT 规则，复用现有追加预算和 NULL 规则；不改变数值相加。持久视图按绑定后的类型拒绝字符串相加，已有数值和向量运算视图维持既有契约。现有参数替换把 DECIMAL 值变成字符串，且通用 DECIMAL CAST 不支持；本块不改变该独立参数契约，预处理验证使用 DECIMAL 列，不能将其声明为完整的类型化参数支持。

## 参考与取舍

- 固定 MO 源码 [`doLpad`、`doRpad` 和 `builtInRepeat`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_builtin.go#L1392)、[`FillSpaceNumber`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_unary.go#L4392)、[`list_builtIn.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_builtIn.go) 和 [`MaxVarcharLen`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/types/bytes.go) 给出函数、重载和长度规则；官方原 case/result 是行为回归依据。复用现有的字符截取、受检整数转换和结果预算，并用 Rust 标准库迭代码点及受检乘法实现，不引入新依赖或复制 MO 向量执行器。
- 独立无挂载 MO 4.2.8 / Connector/J 补充探针覆盖普通、预处理、NULL、无效转换及边界。镜像与固定源码是否同版 **Unverified**。镜像中 `SPACE(2.5)` 得到两个空格、`SPACE(CAST(2.5 AS DOUBLE))` 得到三个；固定源码的 [`strToSigned`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_cast.go#L5001) 只识别没有符号前缀的 `0x`，镜像对字符串 `'-0x1'` 却按负数处理。当前沿用固定源码的字符串转换，后续须在同版服务确认差异。

- 浮点提升依据：固定源码 [`fixedTypeCastRule2` 的 float32/decimal → float64 规则](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/type_check.go#L1517)。字符串求值 owner 不依赖 binder；复合表达式检查放在绑定层，非常规求值入口验证整个函数，避免错拒绝 `REPEAT(s,float_column*0.2)` 或放行 `(0.1+0.2)*float_column`。其他含隐式 DECIMAL 的复合函数转换仍受限。

- 接续依据：固定源码 [`decimal64ToSigned/decimal128ToSigned`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_cast.go#L3912)、[`decimalToUnsigned`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_cast.go#L4052)、[`floatToBytes`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_cast.go#L6411)、[`datetimeToStr/timestampToStr`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_cast.go#L3700) 和 [`BaseBinder` 的字符串加法重写](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/base_binder.go#L1680)。复用现有 `bigdecimal` 和数值 CAST owner，不新增依赖。

## 验证

继承候选的 34 份目标原文件均仍失败，候选同夹具新增 195 次匹配、丢失 0 次；45 份既有通过项保持。范围内其他文件仍有异常与一份清理连接错误，526 份未在本阶段运行。精确口径、逐文件及补充差分见[阶段回归](../mo-regression.md#2026-11-13-字符串填充与重复阶段回归)。普通和预处理查询、列及 NULL、失败写入原子性、受限视图、无效参数与非常规求值入口均有真实客户端或内核测试；逐行重绑的性能未测量。


## 接续实现与验收

2026-11-13：同一工作树、单一 writer 接续上述代码；先完成共同转换和表达式接入，再集中运行工程门禁、补充探针及相关官方原文件。继承的 probe/regression JSON 保留原样，本轮结果另存，不能把旧二进制结果算作本轮通过。

最终二进制 `67b74e74bca68dbf3fc0f2ca6ef84261c71762b63c822fb75662fb3155bd06c3` 的 `make check` 返回 0，Rust 362 项通过、43 项条件忽略；旧版读取器条件测试未单独运行。34 份目标原文件仍全部失败，45 份既有通过文件保持，新增完整通过为 0；继承候选中的 FLOAT 乘小数字面量退步已修复，最终对继承候选丢失匹配为 0。未执行 1009 文件全量；完整字符串能力验收尚未完成，继续保留缺口。范围、各类文件状态、原输入不变证明和补充差分见[接续验收](../mo-regression.md#2026-11-13-字符串扩展接续验收)。


## 字符串扩展共同依赖

MO parser 将 TINYTEXT/MEDIUMTEXT/LONGTEXT 与 TEXT 归一到同一类型，故复用现有 Text 的存储、DDL、协议路径，不增加持久表示。整数写入 TEXT 与字符串写入有界整数复用既有数值 CAST 的范围检查。TRIM 按完整子串反复去除，SPLIT_PART 使用 UTF-8 字符与正整数位置，OCT 返回 DECIMAL(38,0)。GROUP_CONCAT 接入原聚合 owner，逐行连接多个参数，任一参数 NULL 则跳过该行，支持 tuple DISTINCT 和字面量 SEPARATOR；聚合内 ORDER BY 等未实现修饰显式拒绝，受 65535 字节单行与既有 4 MiB 分组预算限制。新函数持久视图继续拒绝。参考 MO `func_binary.go` 的 Trim/SplitPart、`func_unary.go` 的 Oct 和 `colexec/aggexec/concat2.go`、`agg_payload.go`，不新增依赖。

历史守护口径为文件状态 passed 45，其中严格完整通过 42、含忽略 3；当前候选的三文件定向结果及剩余验收阻塞见本 ADR 末节，不与历史守护加总。


2026-11-13 共同依赖接续：新增 FROM_UNIXTIME 单数值参数、TO_DATE/STR_TO_DATE 字符串解析，复用 chrono 日历校验、bigdecimal 精确拆秒及会话时区；支持数字年月日、月份名、时分秒、小数秒、12 小时制、复合时间及跳过字符 token，未实现的格式化版 FROM_UNIXTIME 明确拒绝。动态格式按 MO binder 返回 DATE。解析失败返回 NULL；零年不在现有日期类型范围。新增 BINARY 标量及十六进制字节字面量，普通/预处理结果可携带零字节和非 UTF-8；该阶段填充转换只接受有效 UTF-8，二进制列与二进制 GROUP_CONCAT 未实现；后续扩展及验证见末节。IS TRUE/FALSE 族、二进制整数字面量、signed XOR 及整数/文本比较复用检查转换。新增定义继续拒绝持久视图，不变更现有存储格式。Go/Rust JSON ABI 因 binary 值变体升至 14，双向混链门禁已验证；工程门禁结果另行登记，三文件阶段仍未通过。

OCT 的 DECIMAL 参数按固定源码 `type_check.go:2077` 的低成本 DOUBLE 转换，再复用 `func_unary.go:5973` 的偶数舍入；纯 DECIMAL 中间表达式仍拒绝，不能借 OCT 绕过绑定限制。整数/文本字面量比较在空表上也校验常量转换；新混合比较视图拒绝，保留原 UINT64/text 视图契约。

GROUP_CONCAT 的字段标签按 MO `mysql_sql.y:11641` 将显式或默认分隔符追加到函数参数展示，包含嵌套 REPEAT；不修改官方预期。BINARY(NULL) 与空字节串分开，补普通和预处理结果验证。

字段标签由字符串 owner 统一供查询和聚合使用；移入后去除对 binder 的反向依赖，`make inventory` 的模块无环检查通过。首个标签断言暴露聚合仍使用原 AST 展示的问题，修正后字符串及聚合 23 项小测试通过；最终工程与官方阶段结果另行登记。

ABI 14 混链门禁已通过：实际 ABI 13/14 的 Go 源码及 Rust 静态归档组成四组，13/13 与 14/14 成功，两种跨版本组合在版本检查拒绝；仅调整临时测试包名和链接路径，不修改版本判断。见[独立证据](../../compatibility/results/2026-11-13-string-binary-abi-gate-macos-arm64.json)。

## 前一候选三文件定向验收状态

此前候选 SHA `6a29e56a…` 最终 `make check` 返回 0：Rust 366 项通过、43 项条件忽略，Python、格式、Clippy、发布构建、Go race/vet、真实客户端和 native/SQL 强杀恢复检查通过；旧读取器条件测试未单独执行。二进制及 Rust 归档摘要与官方三文件和 ABI 门禁所用产物一致，源码及官方输入也未变。`make inventory` 记录 337 文件、73212 行，边界和无环检查通过；失败及中止的前次检查日志保留，不计通过。

该旧候选三份直接原文件仅 LPAD/RPAD 严格完整通过；SPACE 有 2 条上游忽略，REPEAT 仍有 1 条失败。REPEAT 的原表头连续六空格被固定 tester 误拆为两列；已独立调用实际解析器和严格列宽比较复现，候选原始字段标签及行值与原文件一致。该文件仍记 failed，不修改原 case/result 或比较器。三文件阶段未全部通过，不提交推送；其余 31 份目标、历史守护及全量未重跑。最终工程结果见[定向验收](../mo-regression.md#2026-11-13-字符串扩展共同依赖定向验收)，不将历史候选结果覆盖当前源码。

## 二进制持久列接续设计（工程已验证，官方整块未闭环）

在上述未提交候选上继续复用 `Cell::Binary`，增加 BINARY(n)、VARBINARY(n) 和 BLOB 列；BINARY 未写长度时按固定 MO `build_util.go` 默认为 1，分别保留固定宽度、可变宽度及 BLOB 的目录类型。固定宽度赋值按字节补零，显式 BINARY CAST 按 `func_cast.go::explicitCastToBinary` 截断后补零；不把显式 CAST 的截断规则套入赋值。BINARY 函数按 `func_unary.go::doBinary` 截断到 255 字节。文本/二进制 CAST 共用现有数值与时间展示、精确字面量和长度校验，不引入另一套数值或日期实现。

持久化继续使用现有 redb 目录及带类型 JSON 行。首次有效建列、添加列或保存带二进制字段的普通视图，在同一事务中提升最低读取格式至 v61；失败、回滚及无操作不升级，删除后不降级。复用 v58 二级索引和现有写集预算，BINARY/VARBINARY 唯一键比较保留补零后的原始字节；BLOB 索引及非整数主键仍按未实现路径拒绝。增加新格式恢复、故障注入、进程强杀及真实 v60 读取器拒读验证后才能声明该子能力可持久化。

Go 仅处理二进制参数和结果报文，Rust 实现转换与存储。仍属未发布的 ABI 14 候选，C 布局和缓冲区所有权不变；补充二进制列类型及字节参数契约，保留现有通用 Go `[]byte` 文本参数行为。官方结果与 tester 均不修改；前一候选工程通过及三文件验收不能覆盖本节后续源码。

固定 `func_cast.go::strToStr` 和官方 `dtype/binary.result` 确认普通字符来源按 rune 数校验，之后仅按字节补零，所以“时”可写 BINARY(2) 并保留三个字节；不能按声明宽度截断该赋值。数字和时间来源按渲染字节检查，BOOL 沿源码只补零。宽度零的字符串来源跳过长度检查，数字/时间来源仍受检查。错误码/文案、完整混合比较及字符集还没有全部对齐。

普通字符串函数的字符串参数也共用既有类型化展示：FLOAT、DOUBLE、精确 DECIMAL、日期和各精度的时间类型；SUBSTRING 的位置、长度仍沿用原整数转换，不能将整个函数都按字符串处理。直接 DECIMAL 字面量保留原文本，纯 DECIMAL 中间表达式依旧拒绝。验证只在绑定结果为数值时应用该拒绝，避免把 `LENGTH(SPACE(2.5))` 的字符串结果误当作 DECIMAL 中间计算。逻辑文本结果中的 binary 值可以继续连接与进入条件函数；文本列赋值仍拒绝非 UTF-8。

2026-11-15 的精确 DECIMAL 算术共同计划已使 `(0.1+0.2)*float_column` 等字符串计数表达式可执行，取代本节更早的纯 DECIMAL 中间表达式拒绝边界；2026-11-20 集中回归据此修正遗留断言，并继续检查精确结果和 NULL 传播。

## 二进制表达式及无符号长度共同接入

冻结候选 `ffb34539…` 的工程门禁通过（375 通过、44 条件忽略），真实 v60 读取器拒读 v61 测试单独通过；8 份定向官方原文件中严格通过 OCTET_LENGTH、LPAD/RPAD，SPACE 含 2 条忽略，另外 5 份失败。见[冻结证据](../../compatibility/results/2026-11-13-string-binary-storage-regression-macos-arm64.json)。这份记录不覆盖其后源码。

逐条官方失败确认 CHAR_LENGTH 的 UINT64 结果被整数列赋值边界拒绝；复用 numeric_cast 的整数范围检查接入全部整数目标，保留目标 Cell 表示和批次原子性，不把长度结果改成 signed。固定 MO `func_cast.go::numericToNumeric/overflowForNumericToNumeric` 同样先验证边界再转换；UINT64 算术仍是缺口。

HEX 复用字符串函数 owner，文本及二进制按原始字节输出大写十六进制；整数采用 64 位补码，FLOAT/DOUBLE 及 DECIMAL 到 DOUBLE 的路径按 `func_unary.go::HexFloat32/HexFloat64` 的 math.Round 转换，区别于 OCT 的偶数舍入。超出已有受检整数转换范围明确拒绝；输出分配前检查两倍字节数和 4 MiB 预算，纯 DECIMAL 中间计算及新持久函数视图仍拒绝。使用标准格式化，不增加依赖。

BINARY/VARBINARY/BLOB 的有效 UTF-8（含零字节）可进入已有 LIKE/NOT LIKE 和 ASCII ILIKE 路径；非 UTF-8 输入明确拒绝，不替换字节后比较。固定 MO `func_builtin_regexp.go` 的 `likeFn/regularMatchForLikeOp` 复用正则，但常量优化部分按字节处理 `_` 等模式；本次保留既有正则 owner 的码点规则，完整常量优化、非 UTF-8 和 ILIKE Unicode 语义仍为已登记差异。现有 LIKE 预算、缓存、取消与持久视图拒绝策略保持，后续工程与原文件结果另行登记。

## 最终二进制列与表达式定向结果

最终候选（SHA `473b4333…`）集中执行 6 份直接原文件：严格完整通过 2、失败 4，无忽略、异常或基础设施错误；其余 1003 份（含原 34 目标另 31 份）未执行，历史守护未重跑。整块未通过验收，未提交推送、未启动全量。最终 `make check` 返回 0，Rust 377 通过、44 条件忽略，Go race/vet、真实客户端及恢复检查通过；真实 v60 读取器拒读 v61 单独通过，其余条件项未逐一补跑。 存储故障注入和强杀恢复、格式边界、真实客户端及重启均通过工程检查；341 个代码文件、74780 行，边界及模块无环检查通过。冻结初批 8 份与最终 6 份按各自二进制独立统计，不与历史守护加总。最终二进制 `473b4333280ea16a2e0db0fd3e23d0590cd682c364240f7fc5ea9ad9b2577be1`，原始输入及源码摘要一致；[逐文件、失败日志和剩余缺口](../mo-regression.md#2026-11-13-字符串扩展二进制列与表达式定向验收)。

## 字面量共同入口最终定向结果

本未提交候选 SHA `35d38860…` 仅串行运行 4 份直接相关官方原文件：严格完整通过 2 份、失败 2 份。其余 1005 份未执行，原 34 目标中另 32 份未执行；历史守护未重跑，不与旧候选或重叠范围加总。整块尚未验收通过，未提交推送、未启动 1009 全量。最终 `make check` 返回 0：Rust 381 通过、44 条件忽略，Python 18 项、格式、Clippy、发布构建、Go race/vet、真实客户端及 native/SQL 强杀恢复检查通过。真实 v60 读取器拒读 v61 的建表/ALTER/视图条件测试已单独通过；其余旧读取器条件项未逐一补跑。`make inventory` 为 341 个代码文件、75486 行，逐文件物理行数、跨语言边界及模块无环检查通过。 [原始逐文件、工程及剩余缺口](../mo-regression.md#2026-11-13-字符串扩展字面量共同入口定向验收)。

## 搜索及切分冻结验收与标量表达式接续

冻结候选 `9286ae29…` 的六文件为严格完整通过 1（EMPTY，原 34 之外）、失败 5；原 34 实际执行 3 份、通过 0、另 31 份未执行。工程门禁 Rust 386 通过、44 条件忽略；全量及历史守护未运行，不提交推送。详见[逐文件与根因](../mo-regression.md#2026-11-13-字符串搜索替换及切分共同依赖定向验收)。

继续补齐同组字符串表达式的独立单列标量子查询与 ISNULL 入口。复用 ADR 0106 的事务视图、逐来源授权、作用域、准备/执行分离、查询缓存、取消、深度/个数及物化预算；单列的零行结果为 NULL、一行为该值、多行按固定 MO hashjoin/loopjoin 的 internal error 拒绝。类型保留子查询输出，不把行值转成 SQL 字面量。相关引用、行值、UPDATE/DELETE/VALUES 和 LIMIT 子查询仍明确拒绝；INSERT SELECT 复用已有源查询执行。持久视图继续拒绝，避免旧读取器执行新表达式。ISNULL 共用 IS NULL 的求值及 BOOL 类型，不能绕过子表达式绑定。无新依赖、ABI 或格式变动。本接续的工程及三文件结果见下节，前一搜索冻结结果不覆盖本候选。

依据固定源码的 [`baseBindSubquery`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/base_binder.go#L516)、[`hashjoin` 的单行基数检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/hashjoin/join.go#L463)及 [`ISNULL` 重载](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_operator.go)。子查询字段标签使用现有 sqlparser AST 展示及 GenericDialect tokenizer，避免重复解码反斜杠；关键字小写、字符串去引号，保留字面量及标识符内容。该路径只生成结果标签，SQL 执行继续使用原 AST，不新建解析或执行实现；完整协议元数据仍需单独验收。


## 标量表达式共同依赖冻结结果

冻结候选 `0d5922df…` 三份直接官方原文件为 INSTR 91/0/0/0、SUBSTRING_INDEX 95/2/0/0、LOCATE 80/15/0/0（匹配/失败/忽略/异常）；严格完整通过 1 份、失败 2 份，无忽略、异常或基础设施错误。原 34 只执行两份，新增严格完整通过 INSTR 1 份，另 32 份未执行；LOCATE 在原范围之外。其余 1006 份及历史守护未重跑，不与前一搜索候选或重叠范围加总。三文件阶段及整块未通过，未提交推送、未启动全量。最终 `make check` 返回 0，Rust 389 通过、44 条件忽略，Go race/vet、真实客户端和恢复检查通过；旧读取器条件测试未单独重跑。`make inventory` 为 342 个代码文件、76657 行，逐文件行数、边界与无环检查通过。本候选不新增依赖、ABI 或持久表示，347 份源码/构建输入及原 case/result、resources 摘要在工程与官方验收前后一致。官方旧表头比较不能证明完整 wire 元数据；源码清单、失败及中止日志、最小测试和原文件包装器真实退出码见[完整记录](../mo-regression.md#2026-11-13-字符串标量表达式共同依赖定向验收)与[冻结证据](../../compatibility/results/2026-11-13-string-scalar-dependencies-regression-macos-arm64.json)。


## 类型化字符串赋值接续设计（实施中）

复用 `string_cast` 的既有类型化展示及边界，在 INSERT/UPDATE、INSERT SELECT、默认值与 ALTER 回填中统一 CHAR/VARCHAR/TEXT 的转换入口，保留 FLOAT 精度、DECIMAL scale、时间小数位及 TIMESTAMP 会话时区。文本列继续拒绝非 UTF-8，原 CHAR 超出部分仅 ASCII 空格可裁剪的已登记契约不扩大；二进制赋值长度及显式 BINARY CAST 的不同规则保留。默认值若需要新的转换，先归一为已有文本/字节字面量及 Cell，再持久化，不保存新函数表达式，无新格式或 ABI。

INSERT VALUES 的直接字面量复用固定 MO `sql/util/eval_expr_util.go::SetInsertValueString` 的路径：数值文本保留原值，BOOL 为 1/0，与固定 `func_cast.go::boolToStr` 的一般转换一致。超长直接字符字面量按 `FormatCastErrorForInsertValue` 返回 internal error，按码点判断宽度、消息报告原字节长度、展示最多 100 码点并附省略号；不能把该格式套到 UPDATE 或普通 CAST 的列错误。列数、混合空行及显式列名的空行按 `bind_insert.go::initInsertReplaceStmt` 检查，错误行号从 1 开始；不通过改变错误文本放行非法写入。未执行新的官方文件，此前冻结候选只作为历史。

接续小测试核实固定 `boolToStr` 输出 1/0；错误的 true 预期已修正。原生 FLOAT 参数用透明括号保留既有浮点字面量比较规则，同时不进入直接 VALUES 字面量拼写路径；改用 DOUBLE CAST 的中间候选曾造成 FLOAT 列比较回退，已由原 scalar_float 测试复现并修复。新的文本默认值规范为已有字符串 SQL，拒绝超过既有 65 位/38 位 scale 或非有限浮点的输入，不增加旧读取器所需语法。

类型化赋值最终冻结候选 `9963233b…`：工程门禁通过（Rust 393 通过、44 条件忽略），最小相关测试 43 通过、2 条件忽略；旧读取器未单独补跑。三份官方原文件中 INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0 严格完整通过，LOCATE 82/13/0/0 仍失败。原 34 只执行两份，新增严格完整通过 SUBSTRING_INDEX 1 份，另 32 份未执行；LOCATE 在原范围之外。其余 1006 份及历史守护未重跑，不与历史加总。LOCATE 剩余解析文案、临时表及 11 处级联，通用错误与完整转换、字符集和协议元数据仍有缺口；三文件阶段及字符串整块未通过，未提交推送、未启动全量。[精确记录](../mo-regression.md#2026-11-13-类型化字符串赋值共同依赖定向验收)。


## 会话临时表共同依赖（有界实现）

固定 MO `frontend/session.go` 以会话别名管理临时表并在 Close 时清理；`temporary_table_session.sql` 要求会话隔离、同名遮蔽、DROP 后永久表重现、SHOW TABLES 隐藏临时表，`temporary_table_advanced.sql` 要求临时数据参与事务回滚。Rust Session 使用已有 redb 的 InMemoryBackend，复用 schema、write、query、索引和类型转换；不增加持久格式、ABI 或 Go SQL 路径。临时序列同样使用独立内存 redb，保留已有不随事务回滚的序列语义。

查询 View 增加可选的会话临时目录快照，仅 schema/rows 解析优先命中临时表；数据库目录、身份和权限始终读取原 durable 快照。临时表创建沿用数据库 CREATE TABLE 授权，后续仅创建会话可访问；混合查询和 INSERT SELECT 的永久来源仍分别授权。持久视图创建拒绝引用临时表，执行既有持久视图时移除临时覆盖，防止同名注入。

每个临时写语句单独使用 redb 写事务，错误直接 abort；显式事务开始保存 redb ephemeral savepoint，ROLLBACK 在新写事务中恢复，COMMIT 释放保存点。不能在长期 dirty 写事务中反复创建 savepoint（redb 明确拒绝）。会话销毁释放整个内存数据库，服务强杀或重启无需磁盘清扫。临时数据库提交前检查 allocated_pages × page_size，预算 64 MiB；这不是进程 RSS 上限，历史保存点、redb 缓存及当条语句的候选分配还受各自现有预算约束。TRUNCATE、ALTER 等未核准的临时表 DDL 显式拒绝；不把普通持久 DDL 静默套用。后续验证和更窄的限制按实际结果记录。


数据库 DROP 的提交与会话临时目录快照在具体的数据库代际锁下配对；提交成功后才推进代际，事务回滚不发布。创建会话立即清除已删除数据库的临时对象，其他会话下一次获取快照时清除旧代际，防止 DROP/recreate 后同名临时表复活；锁只覆盖获取快照及 DROP 提交，不覆盖查询执行。现有全局单写事务限制未改变。128 张临时表/会话，临时序列另有 8 MiB 页预算；不支持的临时 DDL（包括 DROP TEMPORARY TABLE、ALTER、TRUNCATE、后建索引）、CTAS、外键和既有未实现查询明确拒绝。普通 DROP TABLE 优先删除同会话临时对象。

解析错误适配引用固定 MO `parsers/dialect/mysql/mysql_lexer.go::Lexer.Error`、`scanner.go::PositionedErr.Error` 和 moerr ErrParseError：复用 sqlparser 的拒绝及 token span，把错误位置换为原 SQL 的 UTF-8 字节列及前一 scanner token 的末尾，返回 1064/HY000 和 MO 语法错误前缀。没有按 LOCATE SQL 或官方期望文本分支；非法语句继续拒绝。未改变词法错误、语义/范围拒绝、递归预算或旧存储 SQL 读取规则。sqlparser 与 MO grammar 的拒绝位置仍可能不同，1024 字节截断保持有效 UTF-8 并报告真实长度，不复现 MO 的 total-length=0 缺陷；不宣称全部 parser 错误对齐。


事务内 DROP/recreate 后新建的临时表使用待提交代际，后续语句可见；COMMIT 后保留，ROLLBACK 恢复旧临时目录且不发布代际。最小测试已覆盖该边界、跨会话未提交 DROP 的旧快照和提交失效、撤权后的旧连接、预算拒绝后的原子性、临时类型不提升 durable v1 读取门禁、不生成磁盘序列侧库。真实 MySQL 普通/预处理和进程强杀路径的开发测试通过；最终冻结候选工程与原文件验收另行记录，不借用开发二进制结果。

首次工程检查复现新错误适配将 MoDialect 的左结合 AST 深度预算错误误判为普通语法错误，原字符串资源测试失败。该预算在 parser 扩展内使用 ParserError::ParserError 携带本地诊断；现以共享常量标识并在 MO 语法适配前保留，sqlparser 自身递归预算及后置 AST 预算继续使用原拒绝路径。保留失败工程日志及原冻结源码，不将这次中止计为工程通过。

修复后的字符串及临时表 22 项小测试通过；第二次工程检查仅在 rustfmt 门禁因该常量调用格式停止，尚未运行 Rust 测试，已按 rustfmt 修正并保留第二次冻结输入与日志。

## 会话临时表共同依赖冻结结果


最终冻结候选 `61d323a6…`：INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0、LOCATE 95/0/0/0 均严格完整通过，无忽略、异常或基础设施错误。LOCATE 新增但在原 34 范围之外；原范围实际只执行两份、新增严格完整通过 0、另 32 份未执行，其余 1006 份及历史守护未重跑，不加总。三文件子阶段通过，字符串整块仍未验收，未提交推送、未启动全量。

最终 `make check` 返回 0（Rust 401 通过、44 条件忽略；Go race/vet、真实客户端及 native/SQL 强杀恢复通过），同归档关闭会话探针通过，确认活动临时保存点释放、永久写回滚及写者许可释放。两次失败门禁和源码归档保留；旧读取器条件测试未补跑，完整 wire 元数据仍未核验。346 个代码文件、78214 行，351 份源码/构建输入与工程及官方运行一致，原 case/result、resources 和 tester 输入未改。本接续无新依赖、ABI 或持久表示，未支持的临时 DDL、完整转换、字符集及原整块缺口继续保留。[完整冻结证据与限制](../mo-regression.md#2026-11-13-会话临时表及解析共同依赖定向验收)。

## REPLACE 目录与时间提取共同依赖（实施中）

接续 `61d323a6…`，不重做已冻结实现。下一子能力以原 REPLACE 文件为验收入口，连续补齐列注释、文本除法与 EXTRACT。固定 MO `build_ddl.go`/`build_alter_add_column.go` 按 1024 个字符限制列注释；在现有 Field 保存注释，由 SHOW COLUMNS/FULL COLUMNS 和 SHOW CREATE 展示，复用原 DDL/ALTER 事务与临时表隔离。空注释归一为空，不新增依赖或 ABI。非空注释首次落目录时同事务提升最低读取版本到 v62，防止真实 v61 读取器反序列化后丢弃元数据；失败、回滚、无操作不升级，删除不降级。读取时同时校验版本与注释长度；格式、故障/强杀恢复与真实旧读取器须验证后才能声明持久化。

CREATE 与 ALTER ADD 的结构校验仅清空克隆 AST 的 COMMENT 字符串，schema owner 校验并保存原 AST 元数据，避免 sqlparser Display 对反斜杠后引号的有损回转。首轮工程检查期间，直接调用已编译内核复现 ALTER ADD 仍拒绝该注释，而 CREATE 成功；主动中止未完成门禁、保留日志和冻结输入，再补齐 ALTER 路径及实际注释、SHOW CREATE、重启回读测试。该中止不记为工程通过，官方验收尚未启动。

除法和整数 DIV 的文本输入按固定 `list_operator.go` 的 fixedTypeCastRule2 提升到 DOUBLE，复用 numeric_cast 与既有除零/DML 原子性策略；不通过识别 REPLACE(NULL) 常量规避绑定。MOD 使用不同规则，DECIMAL 中间运算、二进制列数值转换及其它未实现来源继续拒绝。EXTRACT 复用 sqlparser AST、chrono、既有日期/时长解析和会话时区；按 `list_builtIn.go` 和 `func_binary.go::ExtractFrom*` 区分 DATE 的 UINT32 与其余来源的 VARCHAR，并保留零填充及组合单位格式。新增表达式持久视图继续拒绝。开发期间仅窄测试；实现闭合后再集中工程门禁及少量原文件验收，不沿用旧候选结果。

第二次工程门禁发现旧 scalar_division 测试仍将文本 DIV 放在拒绝列表，返回 2（cargo test 101）；核对固定 MO INTEGER_DIV 的类型提升与 INT64 返回契约后，改成准确值及类型断言，拒绝列表保留文本 MOD 及其它非法输入。未修改官方 case/result；该门禁失败及来源快照单独保留，不计工程通过。

第三次工程门禁由既有 vector_ops 错误码断言发现文本除法入口提前截获向量/文本向量字面量；标量分派须排除向量，保留原 vector_ops owner 的绑定、类型、除零与执行规则。普通及参数化 VECF32/VECF64 与文本标量混合查询补测；不通过更改原错误码断言消除该回归。该失败与输入单独保存，工程及官方验收须在修正后重新冻结。

冻结 `8379a7e3…` 的四文件回放中，REPLACE 为 118/1/0/0，其余 INSTR、SUBSTRING_INDEX、LOCATE 分别为 91/0/0/0、97/0/0/0、95/0/0/0；阶段未通过。唯一 REPLACE 差异为 UPDATE 超长 CHAR 的转换诊断，非法写入仍拒绝。固定 `func_cast.go::strToStr/formatCastError` 与原 result 一致，普通列和常量使用不同诊断，长度判断按码点、错误消息报告字节。接续在 `string_cast` 内复用现有长度检查，为列依赖的字符串赋值增加该诊断，UPDATE 和 INSERT SELECT 共用。调用者用已有无行 schema 的绑定识别标量常量，不重复求值；聚合及子查询作为列来源；wildcard 投影缺少逐表达式来源信息，保持原诊断，避免将混合投影中的常量误称为列。直接 VALUES 保持专用格式；wildcard、普通 CAST、其余常量表达式、二进制目标、数字来源及完整转换错误仍是未闭环范围，不扩大成功转换或持久格式。



REPLACE 共同依赖最终冻结 `e62c97ac…`：四份官方原文件均严格完整通过，REPLACE 新增 1 份（原 34 内），INSTR、SUBSTRING_INDEX、LOCATE 保持通过；原 34 仅执行三份、另 31 份未执行，LOCATE 在范围外。最终工程门禁通过（Rust 409 通过、45 条件忽略），真实 v61 读取器拒读 v62 单独通过，其余条件项未逐一补跑，完整 wire 元数据未核验。四文件子阶段通过、字符串整块未验收；未提交推送、未跑 1009 全量或历史守护。前一 `8379a7e3…` 的 REPLACE 118/1/0/0、前三轮失败/中止及全部旧候选完整保全；不同候选和重叠范围不加总。349 个代码文件、79329 行，354 份源码/构建输入与官方输入在门禁/回放前后一致。详见 [冻结结果](../mo-regression.md#2026-11-13-replace-目录与时间提取共同依赖定向验收)。

## Unicode 名称共同依赖

REVERSE 与 RTRIM/LTRIM 原文件中的全角表、列名称被 `schema::ident` 的 ASCII 限制拒绝，并引发后续级联。沿用 ADR 0083 的目录键及事务 owner，扩展至 Unicode 字母、数字和组合标记；名称上限为 64 个码点，仍拒绝结构分隔符 `.`、`/`、内部标记、空白及其他标点。此范围不代表完整 MO 标识符或字符集兼容。固定 MO `pkg/sql/parsers/tree/cstr.go` 的 `NewCStr` 在 lower 非零时使用 Go `strings.ToLower`，lower 为零时保留原名；本项目扩展既有折叠模式，不宣称实现完整 lower_case_table_names 设置。名称折叠复用现有锁定的 `unicode-case-mapping 0.5.0` Unicode 15 简单映射，字符类别复用已有 `unicode-general-category 1.1.0`，不引入依赖或规范等价归一。SQL 绑定、JOIN、分组及别名解析使用同一折叠规则，结果标签保留原有展示路径。

首次持久化非 ASCII 库、表、列、索引或视图名时，同一事务准备既有格式前置表并升级最低读取版本至 v63；失败、回滚、无操作及会话临时表不得升级 durable 数据。旧 v62 二进制必须拒读，版本不降级，无自动迁移或部署。授权和所有权键仅要求租户数字前缀为 ASCII，名称仍由 schema 校验，不能因允许 UTF-8 而放宽前缀或分隔符。需要验证普通与预处理查询、大小写碰撞、邻接键/跨租户/授权、重启、故障注入和强杀恢复；本段设计不构成验证或官方通过声明。

冻结 `0ea7413d…` 的集中工程门禁通过（Rust 417 通过、46 条件忽略；Go race/vet、真实客户端和恢复通过），Unicode 集成及九类名称变更的 54 个故障/强杀场景通过；真实 v62 拒读 v63 的条件测试单独执行 1 项，覆盖库、表、列、索引四场景，其余旧读取器条件项未逐一补跑。普通/预处理仅验证受影响的 UTF-8 标签、类型名与行值，完整协议元数据未核验。352 个代码文件、80021 行，361 份构建输入在门禁/官方回放前后一致。

只集中回放 REVERSE、RTRIM/LTRIM 两份未改官方原文件：79/0/0/0 严格通过、147/7/0/0 仍失败；无忽略、异常或基础设施错误。原 34 本轮执行两份、新增严格完整通过 REVERSE 1 份，另 32 份及历史守护未执行，不加总旧结果；新增相对历史 `490a4c24…`，未在 e62 冻结上补跑变更前基线。剩余 DECIMAL CAST、位运算、日期诊断与 tester 表头拆列未闭环，全部保留失败。表头拆列复用既有反射探针独立复现，未改列标签、原文件、tester 源码或 classes/jars。两文件阶段和字符串整块仍未通过验收，未提交推送、未启动 1009 全量；此前候选全部保全。开发夹具失败及两次无 raw log 的交互命令如实记录，不把修正夹具计为新增产品能力。[逐文件结果、失败归因与冻结证据](../mo-regression.md#2026-11-13-unicode-名称共同依赖定向验收)。


## 字符串数值转换及位运算共同依赖（接续中）

在现有 DECIMAL owner 共用列声明与 CAST 的精度校验（默认 38,0，precision 1–65，scale 不超过 precision），将文本、整数、BOOL、DECIMAL 列/表达式及直接十进制数值字面量接入显式 DECIMAL/NUMERIC/DEC CAST。直接字面量保留原始拼写，复用 BigDecimal、HalfUp、1024 字节输入及指数绝对值 1024 的既有预算，舍入后再次检查位宽。固定 MO `types.Parse64/Parse128/Parse256` 跳过 ASCII 空格；列赋值和 CAST 共用该入口，资源校验先检查未去空格的原输入。NULL 传播。DECIMAL 到已有整数 CAST 复用精确有符号舍入/无符号截断及目标宽度检查，转 FLOAT/DOUBLE 使用十进制解析及已有有限值/范围检查；转字符串沿用已有类型化展示。

依据固定源码 `function/func_cast.go` 的 strToDecimal、decimalToSigned/Unsigned/Float 与 `types/decimal.go` 的解析/缩放；复用锁定 bigdecimal，不新增依赖。FLOAT/DOUBLE 或科学记数法数值字面量到 DECIMAL 继续明确拒绝：固定 MO 的 Decimal64/128FromFloat64 有独立缩放舍入算法，不能用最短浮点文本声称等价。普通二进制到 DECIMAL、完整 MO 文本语法/诊断、通用 DECIMAL 中间计算和类型化参数仍有缺口。显式 CAST 可给现有文本参数恢复声明的结果类型，不改变 ABI 中 DECIMAL 参数被替换为文本的既有契约。

同组复用原 XOR 入口补入 `&`/`|`，支持有界 INT64 转换与 NULL，以及 BINARY/VARBINARY 的逐字节 AND/OR/XOR。两侧字节长度必须相等，保留零字节与无效 UTF-8；不匹配按固定 MO `func_compare.go::operatorOpBitAnd/Or/XorStrFn` 返回错误；结果仍受 4 MiB 上限。直接字节字面量保持原有数值上下文，在含真实二进制值的表达式中使用字节重载；混合类型和完整隐式提升仍有缺口，位聚合未实现。新增持久 CAST/位运算视图明确拒绝，未改变持久 SQL 表示或存储/ABI 版本，现有 v63/ABI14 候选不变。

DECIMAL CAST 的列标签复用已有字符串 AST 展示，按固定 MO `tree.CastExpr.Format/InternalType.Format` 使用小写 CAST/类型名及 precision/scale 间的逗号空格，函数名依 FuncExpr.Format 保留原拼写；不按旧 result 中不一致的空格切换格式。

DATE 写入解析失败的诊断使用与固定 MO `types.ParseDateCast` 一致的 TrimSpace 后输入；无效日期仍拒绝，批次保持原子性，不放宽日历校验。验证先覆盖精确边界、嵌套函数、列、NULL、失败批次、预处理及受影响结果字段，工程门禁后再集中回放直接相关原文件。冻结结果见下，不继承旧候选通过数。

本组最终冻结 `8ae8fcf6…` 的工程门禁通过（Rust 420 通过、46 条件忽略；Go race/vet、普通/预处理真实客户端及 native/SQL 强杀恢复通过）。仅回放 REVERSE、RTRIM/LTRIM 两份未改官方原文件：79/0/0/0 保持严格完整通过，152/2/0/0 仍失败，无忽略、异常或基础设施错误。本轮新增严格完整通过 0，原 34 另 32 份、全部其余 1007 份及历史守护未执行，不加总旧结果。两文件阶段和字符串整块仍未验收，未提交推送、未启动全量。353 个代码文件、80478 行，362 份最终构建输入及官方输入在门禁和回放前后一致；本轮未单独执行旧读取器条件项，完整 wire 元数据未核验。

RTRIM/LTRIM 剩余第 173、174 行是固定 tester 表头四空格拆列；复核上阶段独立探针和相同输入，未重跑旧探针，保留本轮真实失败。第 12、13 行精确 CAST、第 19、20 行 NULL 位运算和第 164 行日期诊断已可执行并被 tester 记为 success，但旧格式含特殊字符标签不比较文本；旧 `&` 不支持文本还会被当作单列表头、零行数据，接受正确的空 SELECT。新的独立反射探针验证了该比较盲区，不执行数据库、不改比较器或原文件；不得把语句匹配当作完整协议、旧错误行为或整文件通过。产品值、精度/scale、边界和失败原子性由内核及客户端断言另行验证。

开发新增标签断言曾返回 101，核对固定 MO 保留函数拼写后仅修正错误预期；第一轮工程门禁在 Clippy 阶段主动终止（-15），随后将 BINARY 位运算结果类型修正为固定 MO 默认宽度 255，实际字节不补齐，VARBINARY 默认 65535。修正后的窄测试和集中门禁通过，原失败/中止与冻结输入全部保全。本组未增依赖、ABI 或持久表示；完整转换、位聚合、DECIMAL 中间计算、类型化参数、字符集及完整协议元数据等缺口保留。[逐文件、工程和比较盲区证据](../mo-regression.md#2026-11-13-字符串数值转换及位运算共同依赖定向验收)。


## 字符串切片类型及位置转换共同依赖（接续中）

接续冻结 `8ae8fcf6…`，SUBSTRING/SUBSTR/MID 的 CHAR 来源选择固定 MO `list_builtIn.go` 的 CHAR 重载，返回默认 CHAR(255)，不沿用输入宽度或对实际结果补空格；BLOB 与二进制来源按 `fixedTypeMatch` 及隐式转换优先级选择 BLOB 重载。固定 `func_binary.go::SubStringWith2Args/SubStringWith3Args` 使用 Unicode rune 切片，非 UTF-8 字节逐个替换为 U+FFFD，零字节保留；BLOB 结果沿用已有原始字节 Cell/ABI，Go 只编码既有类型，不加入 SQL 逻辑。位置/长度共用 numeric_cast 的受检 INT64 转换及精确 DECIMAL 舍入，直接数值字面量复用 expansion_value，避免超宽整数在一般求值前丢失诊断或精度。LEFT/RIGHT 与 SPLIT_PART 复用该参数入口，不扩大一般 DECIMAL 中间计算。

无新依赖、ABI 或持久格式；持久切片视图继续拒绝。现有 Kind::Text 同时表示文本列和普通字面量，TEXT 三参数返回类型仍有缺口，本轮不以猜测来源替代类型绑定；完整字符集、隐式类型提升、协议元数据及类型化参数仍未闭环。先验证字符/字节、嵌套、列/聚合/派生表、NULL/空结果、精确边界、失败批次和普通/预处理真实客户端，形成子能力后再串行回放对应未改原文件。旧候选结果只保留为历史。


首个切片冻结 `eda52db9…` 的集中工程门禁通过（Rust 423 通过、46 条件忽略），两份原文件为 MID 91/0/0/0 严格通过、SUBSTR 85/4/0/0 失败；两文件阶段仍未通过。完整来源、日志和首次审计在 `target/string-slice-dependencies-final/`，便携记录保留不覆盖。SUBSTR 第 49、50 行为已拒绝的缺列表达式诊断，第 69、70 行为未命名投影的外层括号标签；值和类型相同，不能算文件通过。

继续同一组共同依赖：固定 MO `base_binder.go::bindColRef` 对缺失表达式列返回 InvalidInput，`query_builder.go::appendSelectList` 在没有显式别名时递归剥去投影最外层 ParenExpr，再生成 heading。沿用现有 bind owner，仅将表达式查找失败映射到已有 20301/HY000，底层 schema 的 DDL/DML 目标列查找契约不变。query、聚合、JOIN 投影标签及 relation_bind 合成的原表达式别名共用 bind::unparenthesized 去除最外层括号，保留内部运算括号、表达式求值和显式别名；不按 DISTINCT、函数名、原 case 行号或 expected 文本分支。先补空表/NULL、派生表、普通/预处理及失败写入的窄测试，再集中门禁和同两份原文件验证。无新持久表示、依赖或 ABI。

新增窄测曾因将 UPDATE PREPARE 误认为已完成表达式绑定而返回 101；核对 engine 的 prepare 分支后，改为分别验证普通 UPDATE 与 SQL PREPARE 后 EXECUTE 的拒绝。UPDATE PREPARE 仍延后绑定，不把该行为登记为 MO 已兼容，也不扩大本组为完整 DML 预绑定。原失败日志保留在 target/string-slice-binding-dependencies-dev/rust-narrow-1.log。

首次集中 inventory 返回 2，发现将括号辅助函数放在 sql 高层造成 aggregate -> sql -> aggregate 环；make check 尚未启动。辅助函数移入现有 bind 表达式 owner，四处标签入口只增加对既有绑定层的依赖，不新增模块、不修改依赖检查器。原日志保留在 target/string-slice-dependencies-final-2/inventory.log。

最终未提交冻结 `e202c722…` 的集中工程门禁通过（Rust 424 通过、0 失败、46 条件忽略；Go race/vet、真实客户端及恢复检查通过），364 份构建输入与回放一致。SUBSTR 89/0/0/0、MID 91/0/0/0 两份未改原文件均严格完整通过，无忽略、异常或 infra；相对真实 eda 基线新增 SUBSTR 1 份，MID 保持。原 34 另 32 份和历史守护未执行，未跑全量，不加总旧候选。两文件子阶段通过，字符串整块未验收，不提交推送；TEXT 三参数类型、完整转换、UPDATE PREPARE 预绑定、字符集和完整 wire 元数据等限制保留。首次 eda 失败证据及 inventory 环失败保全；最终来源、逐文件、失败日志和审计见 [定向验收](../mo-regression.md#2026-11-13-字符串切片及绑定共同依赖定向验收)。无新依赖、ABI、持久格式或部署。

## 字符串组合的聚合及精确中间计算（接续中）

接续 e202 冻结，沿用 aggregate 的分组/重写及 4 MiB 状态预算，补入 ANY_VALUE。固定 MO `list_agg.go::ReturnFirstArgType` 和 `aggexec/any2.go::BatchFill` 保留来源类型并选取首个非 NULL 值；空输入/全 NULL 返回 NULL，不承诺无 ORDER BY 的任意值顺序。嵌套字符串投影复用现有聚合重写，不在字符串函数内执行聚合。分组别名与序号解析后，按 `group_binder.go` 拒绝当前查询层内的聚合；子查询独立绑定。未分组列诊断按 `having_binder.go` 生成通用列名错误，不特判官方语句。

DECIMAL64/128 的加、减、乘复用已锁定 BigDecimal/BigInt 与现有 decimal owner。类型与结果 scale 依据固定 `type_check.go::fixedTypeCastRule1`、`list_operator.go`；小数字面量与超宽整数字面量在算术参数绑定/求值时恢复精确类型，不经 f64。普通直接字面量投影仍有既有类型缺口。加减先对齐 scale 并检查物理有符号系数位宽；乘法以宽中间值计算，按固定 `arith_decimal_fast.go` 截断 scale，再检查结果位宽。赋值/显式 CAST 继续按声明 precision 舍入和校验，不能将表达式的物理位宽与列精度混为一谈。DECIMAL256、浮点混合转换、除法/取余及完整类型化参数仍受限，未知语义明确拒绝。

新增聚合与精确算术持久视图继续拒绝，不增加持久表示、依赖或 ABI。先完成列、嵌套字符串、聚合、NULL/空输入、资源边界、失败写入原子性及真实客户端窄测，再集中工程门禁与直接官方原文件；本段不构成新验收，历史结果不迁移到新候选。

UTC_TIMESTAMP 复用现有 temporal_conversion、chrono 和 EvalContext：每条执行语句捕获一次 SystemTime，所有行、派生查询和独立子查询共享该时刻；SET 用户变量的同批赋值同样共享。返回 UTC DATETIME，默认 scale 0，只接受 0–6 的整数精度字面量，按精度截断；不受 session time_zone 影响。负精度与超过 6 的诊断依据固定 MO list_builtIn.go/func_unary.go；动态精度和完整类型化参数仍明确拒绝。持久视图不接受该函数，不引入时钟服务、依赖或格式变化。DECIMAL 分派保留既有向量/标量浮点 owner，不能提前截获原向量重载。

开发失败保留在 target/string-composition-dependencies-dev/：首次聚合接口变动漏了 derived_query 两处调用（101），随后新夹具误用单参数 CONCAT、误将 CONCAT_WS 的全 NULL 输出写为空串（101），对照固定源码修正；旧测试仍期待显式 CAST 后精确算术 DIV 被拒绝，改为正确值断言；三处新 SET 结果读取误用尚不支持的 SELECT @变量，改由已有 SQL PREPARE/EXECUTE USING 验证。上述失败不计验收通过，官方原文件和 tester 未修改。

新增 ANY_VALUE 状态预算夹具曾用超出 REPEAT 既有 65535 字节上限的单次输出，实际正确返回 NULL，故 unwrap_err 失败（rust-narrow-8.log，101）。改由 CONCAT 拼接合法 REPEAT 块形成 4 MiB 标量，验证 group/DISTINCT 状态预算拒绝及后续查询可用；第九次窄测通过。此修正未改变 REPEAT 语义。

首次集中门禁 inventory、Python、格式及 Clippy 通过，Rust 测试编译和已执行的 106 项通过、7 条件忽略；在尚未完成门禁时，核对发现 binary_columns 两组本地断言仍要求拒绝精确中间值的 TEXT/BINARY/HEX 转换，已主动终止自有测试子进程（make check 2，未计通过）。快照、归档和中止日志保留在 target/string-composition-dependencies-final/，该目录未执行官方回放。对照既有转换 owner 与固定 MO HEX 浮点重载，将旧断言补为精确值及 EXECUTE USING 赋值验证，不放宽产品转换或修改官方文件。

第二次集中门禁在 decimal_columns 的旧 `SELECT a+1` 拒绝断言失败（make check 2，cargo test 101），实际返回精确 2.24/-0.24/NULL。部分执行的 175 通过、1 失败、20 条件忽略不算门禁通过，来源及日志保留在 target/string-composition-dependencies-final-2/，未执行官方回放。全面检索本地 DECIMAL 测试后，将该断言及 Go 同类 UPDATE 拒绝改为精确值、precision/scale、事务回滚与重启检查；溢出、未实现转换和格式检查保留。相关内核窄测 6 通过、1 旧读取器条件忽略，最终集中门禁另行记录。

最终冻结 `d5f0c1a7…` 的集中门禁返回 0（Rust 428 通过、0 失败、46 条件忽略；Go race/vet、普通/预处理客户端及恢复通过）。仅对 CONCAT_WS 一份未改原文件实际串行执行 e202 基线 46/7/0/0 与新候选 53/0/0/0，新增严格完整通过 1 份（原 34 内），无忽略、异常或 infra；原 34 另 33 份、全部其余 1008 份及历史守护未执行，不加总旧结果。单文件子阶段通过，字符串整块未验收，未提交推送、未跑全量。357 个代码文件、81843 行，366 份构建输入及官方输入在门禁/回放一致，旧 e202 输入和冻结保全。旧读取器条件项单独执行 0 项，完整 wire 元数据未核验，固定 tester 标签/零行盲区保留。全部来源、失败日志及逐文件结果见[定向验收](../mo-regression.md#2026-11-13-字符串组合共同依赖定向验收)。无新依赖、ABI、格式或部署；动态 UTC 精度、DECIMAL256、除法/取余、完整混合转换、TEXT/预绑定/字符集及类型化参数等限制保留。


## 字符串 DML 准备期绑定共同依赖（接续中）

Confirmed（变更前）：普通 UPDATE/DELETE 已在行扫描前绑定 WHERE，UPDATE 亦绑定赋值；但 Session 的 PREPARE 分支只检查权限、关系限定名和 INSERT 列数，没有检查 UPDATE/DELETE 目标 schema、赋值与谓词，INSERT VALUES 也没有绑定目标字符串转换。这会让非法 DML 在准备期被接受，错误推迟至执行。沿用固定 MO `build_update.go::rewriteUpdateQueryLastNode`、`build_insert.go` 的计划构造及类型绑定边界，不在 Go 侧解析 SQL。

准备期与执行共用 write owner 的目标/schema、谓词、赋值目标/重复检测及字符串转换类型校验。PREPARE 仅绑定，不扫描行、不求值参数或值表达式、不分配自增序号、不修改表或事务；SQL PREPARE 与协议 PREPARE 复用 Session 入口。关系限定名先由现有 relation_bind 归一，权限仍先在原命令上检查；临时表使用当前会话 View，永久表、视图写入和系统表保护规则保持。INSERT SELECT 复用现有源查询绑定和目标转换，准备时跳过仅用于执行的字面量值转换；执行仍重新编译/绑定实际参数和当前 schema/权限。

参数继续遵从既有 NULL 代入的准备契约，尚不新增完整参数类型推导或缓存计划。长度、数值溢出、除零等值错误在执行期校验；准备期不将 NULL 代入当成已验证所有实际参数。复用现有 binder/string_cast，不新增依赖、ABI、格式或持久表达式能力。先补内核和真实客户端的空表/过滤、错误限定名、默认值、参数、撤权/DDL 及事务/临时表隔离窄测，子能力稳定后再集中工程门禁和少量直接相关未改官方文件。整块仍未验收，不提交推送，不跑全量。

实现沿用 [ADR 0018](0018-session-sql-prepare.md) 的成功后登记/失败保留旧语句、执行重绑定契约和 [ADR 0096](0096-single-relation-binding.md) 的限定来源归一。新增 5 项内核测试与真实客户端测试覆盖准备期错误、不求值不写入/不消耗序号、默认值、事务和临时表、撤权及 DDL 后执行。旧切片窄测曾因仍要求非法 UPDATE PREPARE 延迟报错而返回 101；修改该本地断言后 14 项相关窄测通过，失败日志保全，不改官方文件。

最终未提交冻结 `bbd67008…` 的一次集中 `make check` 返回 0（Rust 433 通过、0 失败、46 条件忽略；Go race/vet、真实客户端及恢复通过）。仅串行实际执行 d5f 基线和新候选各两份未改原文件：SPLIT_PART 均为 102/0/0/0，预处理事务均为 101/0/0/0，均严格完整通过，无忽略、异常或 infra。两份是功能/事务回归，不能证明全部非法 PREPARE 或类型转换兼容；原 34 只执行 SPLIT_PART，新增严格完整通过 0、另 33 份未执行，预处理事务在原范围外。全部其余 1007 份及历史守护未跑，不加总历史。两文件子阶段通过，字符串整块未验收，未提交推送、未跑全量。359 个代码文件、82261 行，368 份构建输入及官方输入在门禁/回放一致；旧 d5f 来源、冻结与证据保全，旧读取器条件项单独执行 0 项，完整 wire 元数据未核验。完整参数类型推导、非字符串完整转换、TEXT/字符集/协议及其它整块缺口仍在；无新依赖、ABI、格式或部署。详细来源、失败日志与逐文件结果见[定向验收](../mo-regression.md#2026-11-14-字符串-dml-准备期绑定共同依赖定向验收)。

## FORMAT 数学组合及文本 MOD（2026-11-14，有界接续）

固定 MO `f964de9…` 的 `list_builtIn.go`、`func_builtin.go`、`vectorize/momath/math.go` 和 `func_binary.go` 是本次依据。独立 Go 源码实验与 Rust std 数学实验已完成：SIN/COS/TAN/COT/ATAN/SINH/EXP/POWER 使用 f64；COT 保留 tan(pi/2-x)，零输入拒绝；CEIL/FLOOR/ROUND 仅开放默认 scale，整数原精度保留，浮点 ROUND ties-to-even。CEIL 文本直接 ParseFloat 严格拒绝非法文本，FLOOR/ROUND 文本按 fixedTypeMatch 选择 INT64 并复用 numeric_cast。DECIMAL 舍入、scale 参数、日期单位和非有限结果明确拒绝，不新增包或自研数学算法。新增函数的持久视图拒绝，ABI 和持久格式不变。

文本 MOD 按 `type_check.go::fixedTypeCastRule1` 转换到另一 numeric 参数的类型，保留宽度及 unsigned，不复用文本除法的 DOUBLE 提升。DECIMAL 和两文本 MOD 仍在未实现范围。现有除零、写入失败原子性继续由 arithmetic/write owner 处理。

三个诊断均已核查固定源码：重复建表 `compile/ddl.go` 调用 NewTableAlreadyExists 并携带表名；NULL 写入 `colexec/preinsert/preinsert.go` 调用 `colexec/constraint_util.go::BatchDataNotNullCheck`，moerr 映射为 3819/HY000；溢出科学字面量 `mysql_lexer.go::toFloat` 返回 LEX_ERROR，独立调用固定 parser 已复现原 FORMAT SQL 的列位置和 near 片段。仅新 SQL 的科学字面量溢出在解析边界拒绝，旧持久 SQL 读取保留原规则。开发与验收仅必要窄测、构建及对应官方原文件，不运行 make check 或 1009；结果后续据实补记。

本次冻结 `be039156…`：FORMAT 219/0/0/0、LENGTH 55/0/0/0，两文件严格通过，FORMAT 新增 1 份；另 32 份原目标及历史守护未执行。9 项窄测、库 Clippy、构建、fmt、inventory 通过，不跑 make check/1009。371 份构建输入一致。子范围通过，整块未通过；源码实验和初期失败日志见 [定向验收](../mo-regression.md#2026-11-14-format-数学组合子范围验收)。

## SUBSTRING 中直接 IN 投影的逻辑类型（2026-11-14）

先在已推送 `a5a93f7` 的同一 `be039156…` 候选串行复现四份原文件：REPEAT 107/1/0/0、RTRIM/LTRIM 152/2/0/0、SPACE 55/0/2/0、SUBSTRING 253/6/0/0。无新增完整通过。固定 MO `list_operator.go` 的 IN/NOT_IN 返回 BOOL；`tree/expr.go` 的 ComparisonExpr/Tuple 格式与直接调用固定 parser/tree.String 的五组实验一致。SUBSTRING 其余四处 BLOB 元数据与旧 result 不同，但固定 `list_builtIn.go` 的 SUBSTRING 重载 4/6 明确返回 BLOB，保留值、类型及失败状态。

只纠正 Rust query 投影构造中的直接 IN/NOT IN 逻辑结果类型及复用字符串表达式格式器生成的标签，不在 Go/wire 特判。普通、JOIN、聚合均进入同一投影 owner。绑定及求值继续沿用现有 0/1/NULL 及比较规则；持久视图 schema 由独立 views owner 保持旧 INT 声明，避免改变存量视图目录/重启匹配或新建视图的读取器契约。完整嵌套谓词类型和持久视图 BOOL 元数据不在此有界修正内，仍登记差异；不引入存储格式或迁移。新增窄测覆盖投影、别名、预处理、NULL/行 IN、JOIN/聚合与视图重启。验收仍须保留 tester 拆列、SPACE 忽略及 BLOB 旧预期冲突，不把它们计为完整通过。

最终 `c97b8827…` 的六文件核查：FORMAT 219/0/0/0、LENGTH 55/0/0/0 严格通过；SUBSTRING 255/4/0/0，IN 两处不再失败，四处 BLOB 旧预期冲突保留。REPEAT 107/1、RTRIM/LTRIM 152/2 仍 failed，SPACE 55/0/2/0 含忽略。本修正新增完整通过 0；19 项字符串窄测和库 Clippy/构建/inventory 通过。六文件阶段和字符串整块仍未通过，详见 [当前证据](../mo-regression.md#2026-11-14-in-投影修正及指定六文件定向核查)。


## LIKE 数值操作数、OCT NULL 及 CHAR 写入边界（2026-11-14）

在已交付 `6778115` / `c97b8827…` 上先实跑 LIKE operator、LIKE function、INSERT with function 三份未改原文件，分别为 154/6、40/8、37/12；后二者的级联和旧预期差异不能当独立能力或通过。仅实施这次已复现的字符串参数/赋值缺口，不扩展派生表连接、JSON、日期语法或 FLOAT(M,D)。

固定 MO `f964de9…` 的 `list_operator.go` 为 LIKE 注册 CHAR/VARCHAR/TEXT 重载，`type_check.go::fixedTypeMatch/initFixed3` 会将有符号/无符号整数、FLOAT/DOUBLE、DECIMAL64/128 转入字符串重载。Rust 沿用 regex 匹配器、缓存、取消及预算，只在现有表达式绑定/求值入口复用类型化字符串展示和精确十进制字面量转换；保留 FLOAT 自身精度、UINT64_MAX 和 DECIMAL scale。普通表达式、过滤、写入及预处理使用同一入口。未实现的复合十进制计算继续拒绝，不用 f64 静默近似。BOOL、日期和 JSON 不在本次数值入口中开放；二进制 UTF-8 规则、ESCAPE/非 ASCII ILIKE 的既有限制不变，新 LIKE 持久视图仍拒绝。

`list_builtIn.go::OCT` 为 STRICT 数值函数；固定匹配器将常量 NULL (`T_any`) 绑定到数值重载。只修复 OCT 的 NULL 字面量/参数准备期误拒绝，执行沿用既有 NULL 传播及 DECIMAL128 返回类型，不开放新的 OCT 类型转换。

固定 `func_cast.go::strToStr` 按 Unicode 码点对非零目标宽度检查，超长尾空格同样报错；其中 TEXT 来源、CHAR/VARCHAR 目标宽度≥255 有特殊放行路径，本次未对齐，本地仍保留长度检查。修正此前本 ADR 的“CHAR 超出部分仅 ASCII 空格可裁剪”契约：写入、默认值及 ALTER 回填现在统一拒绝超长尾空格，不静默截断；合法尾空格原样保存。宽度零按固定源码跳过长度检查，CHAR(0) 保存原文，显式 CAST 采用相同零宽边界；仍受既有结果预算及 UTF-8 检查。旧已截断数据不恢复、不迁移，不改变 schema/Cell 表示、ABI 或格式。已有事务/语句原子性由原 write owner 负责。

源码实验：直接导入 MO function 包因本机缺少 usearch.h/xxhash.h 未能构建，未修改 MO checkout；改在 target 提取固定 type_check.go 及 checkResult 定义、同一 LIKE/OCT overload 参数运行匹配实验。首次提取未调用 initFixed1/2/3，结果无效且保留，补上与真实 `function/init.go` 相同初始化后 24 组数值 LIKE 均选择字符串转换，OCT NULL 选择数值转换。独立 Go/Rust 整数与 FLOAT 格式化一致；提取 strToStr 的 RuneCountInString 判定验证中文和空格边界。上述都是源码/转换实验，不冒充整库 MO 执行或官方文件验收。

本次只运行相关窄测、构建、库 Clippy、inventory 和直接原文件，不运行 make check、1009 或历史守护。官方回放结果另记，不以本段实现描述宣称文件或字符串整块通过；原六文件中的 tester/BLOB 冲突和 SPACE 忽略仍保留。

最终 `7986f924…` 串行五文件：FORMAT 219/0/0/0、LENGTH 55/0/0/0、REPLACE 119/0/0/0 严格完整通过；LIKE operator 156/4/0/0、INSERT with function 40/9/0/0 仍失败，新增完整文件 0。34 项相关窄测通过、1 旧读取器条件忽略，库 Clippy/build/fmt/inventory 通过。371 份构建输入一致，原 34 另 29 份未在本候选执行，不与历史加总。五文件及字符串整块未通过，逐处剩余差异与实验见 [定向证据](../mo-regression.md#2026-11-14-数值-likeoct-null-及-char-写入边界定向核查)。

## TEXT 两文件块与行序、集合共同依赖（2026-11-14）

接续已推送 ADR 0122 基点 `4f16a60c…`，只处理 `dtype/text.test` 与 `dtype/text_1.sql` 在同一旧二进制 `c2eea141…` 实际复现的 5+37 处失败及必要共同依赖。固定 MO `fixedTypeCastRule1` 将 TEXT/CHAR/VARCHAR 与数值 `+/-/*` 转为 DOUBLE，两侧均为字符类型的既有拼接保持；`SetInsertValueString` 的直接数字拼写用于 VALUES 和显式 INSERT SELECT 字面量，避免 scale 大于 38 时先经 DECIMAL/DOUBLE 舍入。三参数 SUBSTRING 的 TEXT 重载返回 TEXT，两参数行为不变。

TEXT 计划宽度为 0，复用 `Column.length` 和 Go 既有三倍字符宽度映射，C ABI 不变。最终范围复核按固定 `makePlan2StringConstExprWithType` 将直接非空字符串常量结果暴露为 VARCHAR(字符数)、空串为 CHAR(0)，普通及预处理共用；NULL 保持旧元数据回退。该修正只作用于直接结果列，不改绑定、求值或持久 schema。固定 `func_cast.go::strToStr` 在 TEXT 到 CHAR/VARCHAR 且目标宽度至少 255 时跳过长度检查，窄目标经 `formatCastError` 返回 20101；无宽度显式 CHAR CAST 按 grammar 归一为 VARCHAR，显式 CHAR(n) 保持定宽。TIMESTAMP CAST 复用现有时间 assignment、目标 scale 舍入和会话时区，NULL 直接传播。TEXT 主键和缺表错误按原 case 对齐。

sqlparser 0.53 的 UPDATE AST 没有 LIMIT 字段。方言只在解析/classify 之间将真实 LIMIT 表达式放在带 bracket quote 的临时 RETURNING marker 中，classify 完整形状复核后立即取出并清除；普通 MySQL RETURNING 不能伪造该 marker。执行复用 SELECT LIMIT 的非负 UINT64 求值和 UPDATE staged apply，LIMIT 只限制匹配行数，参数、0、负数失败原子性由原 write owner 保证，不引入另一套事务路径。

GROUP BY 以 Vec 保存首次遇到组序、HashMap 保存键到组索引，保留原聚合与内存计费。RIGHT JOIN 改为右侧外层、当前左侧结果内层，INNER/LEFT/FULL 主序与 FULL 未匹配补行保持，候选对数/字节和结果预算不变。该阶段 TEXT UNION/UNION ALL 仅接受相同列数且全为 TEXT 的 SELECT 分支；每分支仍在调用方事务视图内执行并鉴权，最终复用现有 DISTINCT、全局 ORDER BY/LIMIT/OFFSET。其他类型提升、INSERT SELECT UNION、持久 UNION 视图、CTE 及其他 set 操作明确拒绝，不新增通用执行框架或分布式协议。后续有界共同类型与括号分支接续见 [ADR 0106](0106-independent-predicate-subqueries.md#2026-11-15-union-分支共同类型对齐)，本段保留 TEXT 两文件块的历史边界。

最终同一二进制 `111d5f11c9650d3bf82553d7cd00e78374a28abf7b929865c24f04cb7827e253` 上，TEXT **103 完整/0 忽略/0 失败/0 异常/0 未执行**，TEXT_1 **268/0/0/0/0**，两份均严格完整新增，tester exit 0，无未报告或 infra。44 项 Rust 通过、1 个既有 v53 旧读取器条件忽略，Go 7 项通过；build、严格库 Clippy、fmt、diff check、inventory 通过。首次 Clippy 枚举大小问题和两次 Cargo 过滤器编排均保留审计，0 项目标不计通过。

`accepted_text_block=true` 仅指这两份未改官方原文件，字符串整块仍未验收。最终候选其余 1007 份未执行，未跑 make check、1009、历史通过清单或已交付其他 SQL 子块，不跨候选加总。无新依赖、ABI、持久格式或部署变化；官方输入/tester/comparator、现有 MO 容器与数据未改。[逐文件证据与完整审计](../mo-regression.md#2026-11-14-text-完整两文件块)。

## ABS 精确数值与比较、DISTINCT 共同依赖（2026-11-14）

已转换为有符号 `BIGINT` 的 ABS 由算术模块统一检查最小值，沿用列批的数值越界诊断 `1690/22003`。列批在固定宽度循环中直接读取和写回整数，逐行求值先按原规则绑定和转换。两条路径各自负责 NULL 和求值时点。固定 MO 的 `AbsInt64` 也检查最小值溢出，本条诊断统一以 mors 三入口实测为准。

固定 MO `list_builtIn.go::supportedMathBuiltIns` 的 ABS 重载保留输入整数宽度类别、FLOAT/DOUBLE 及 DECIMAL 精度/scale，`func_unary.go::absDecimal*` 只清除符号。Rust 复用 `decimal::arithmetic_literal` 恢复小数字面量及超宽整数的精确类型，DECIMAL 列和直接字面量经既有 BigDecimal 转换清除符号；整数、FLOAT/DOUBLE、文本与向量重载保持原 owner，未接入的 DECIMAL 混合转换仍由原表达式 owner 拒绝，ABS 内不新增另一套算术求值。BOOL 字面量、比较或其他谓词输入按固定重载匹配返回 20203，不把 BOOL 的 0/1 求值表示伪装成数值入参。

ABS 产生的 DECIMAL 写入整数目标时，复用 `numeric_cast` 已有的精确有符号舍入、无符号截断和宽度检查，保持 staged write 原子性；不新增存储表示或通用浮点转换。普通查询中的比较、AND/OR、IS NULL、IN 等谓词结果按 MO 暴露 BOOL，求值仍使用既有 0/1/NULL，独立 `views` owner 中的持久 schema 保持既有 INT 契约。`<>` 的直接结果标签规范为 `!=`，ABS/SQRT 操作数标签复用既有小写函数名规则。

DISTINCT 的 ORDER BY 括号内别名按 [ADR 0104](0104-select-distinct.md) 在当前查询层展开后再检查投影成员关系，子查询内部标识符不继承外层别名；`ORDER BY ABS(alias)` 展开后的完整表达式若不在选择列表仍报 1149。该接续没有新增依赖、ABI、持久格式、统一事务或 Data Branch 实现。

固定 MO `pkg/defines/type.go::MysqlType.GetLength` 对 DECIMAL 始终返回 `width+2`，包括 scale=0；Go 网关据此统一设置 wire ColumnLength。超宽整数字面量仍保持 DECIMAL(38,0) 内部类型，官方 precision 39 来自 wire 40，不伪造 DECIMAL(39,0)。JSON 专用显示参数由 32 调整为 31，在共享 `+2` 规则下保持已交付 wire 33。

Confirmed（ABS 原文件 tester 块，`12ded7fd…`）：旧二进制基线 **29/11/2/0**，中间候选 **38/2/2/0** 的两处均为 scale=0 precision；最终同一冻结二进制 `12ded7fdacf107d399ba9d546cbef86fcf0426fd2db5a02fa327956b49a884a3` 上未改 `function/func_math_abs.test` 为 **40 成功/0 失败/2 官方忽略/0 异常/0 未执行**，tester exit 0，未报告、解析诊断和基础设施错误均为 0。两条忽略属于 `-- @bvt:issue#3265`，所以 `accepted_abs_file=true`、`selected_scope_tester_passed=true`，但 `selected_scope_accepted=false`、`strict_complete=false`。该文件在原 34 外，其余 1008 份未执行，字符串整块仍未验收。

最终 38 项 Rust、5 项 Go 通过，build、严格库 Clippy、fmt、gofmt、inventory 和 diff check 通过；inventory 404 个代码文件、97627 行。早期默认栈 14-target 命令在既有 depth 21 用例栈溢出，HEAD 对照复现；最终 `string_functions` 以 8 MiB 栈完成 19 项，中止运行不计通过。首次启动 blocked 和中间失败证据保留。未跑 make check、1009、历史长清单或其他 SQL 子块；官方输入/tester/comparator、ABI、v64、现有容器与数据未变。[逐文件与机器审计](../mo-regression.md#2026-11-14-abs-精确数值与共同依赖)。

## FIND_IN_SET 原文件与命名单列主键（2026-11-14）

本块只处理 `function/func_string_findinset.test` 在已交付 ABS 二进制 `12ded7fd…` 上实际复现的两处命名单列主键拒绝及五处级联。固定 MO `build_ddl.go` 的 `tree.PrimaryKeyIndex` 计划路径从 `KeyParts` 绑定主键列；sqlparser 0.53 的表级 `PrimaryKey` 分别保存 `name`、`index_name`、`index_type`、`columns`、`index_options` 和 `characteristics`。原实现用完整约束字符串匹配，误把名称与未支持的索引形状混在一起。

`schema` 现接受带可选约束名和索引名的单列表级主键，名称不新增持久字段，主键列定位、非空/默认值冲突、多主键、TEXT/JSON 和类型拒绝继续复用原路径。`columns.len()!=1`、显式 `index_type`、非空 `index_options` 或存在 `characteristics` 仍明确拒绝，没有放开复合主键、索引选项或通用约束。FIND_IN_SET 的既有逗号字节拆分、精确匹配、1 起始位置及 UINT64 结果不变；无新依赖、ABI、持久格式、统一事务或 Data Branch 实现。

Confirmed：最终同一冻结二进制 `af3e95903bdcd839904cfae212010082ce11e789cd2f34b78db07e6ef8a7bb9e` 上，未改官方原文件 **36 完整/0 忽略/0 失败/0 异常/0 未执行**，tester exit 0，未报告、上游跳过、解析诊断和基础设施错误均为 0。最终 `primary_key_update` 3 项、`string_search` 6 项通过，覆盖两种命名形式、重复键、官方 JOIN 组合和不支持形状；build、严格库 Clippy、fmt、inventory 和 diff check 通过，inventory 404 个代码文件、97682 行。

`accepted_find_in_set_file=true`、`selected_scope_accepted=true`、`strict_complete=true` 仅指这一份原文件。该文件在原 34 外，其余 1008 份未执行，字符串整块仍未验收。未跑 make check、1009、历史长清单或其他 SQL 子块；官方输入/tester/comparator、ABI、v64、现有容器与数据未变。[逐文件与机器审计](../mo-regression.md#2026-11-14-find_in_set-原文件与命名单列主键)。

## 标量数学共同重载与精确 DECIMAL 取整（2026-11-16）

固定 MO `list_builtIn.go`、`func_builtin.go`、`func_unary.go` 与 `func_binary.go::generalMathMulti/CeilStr/FloorStr` 给出三角、双曲、对数、角度、符号、幂和 ROUND/CEIL/FLOOR/TRUNCATE 的重载及返回类型；`vectorize/momath/math.go` 给出定义域、EXP/SINH 溢出和实际输入诊断，`types/decimal.go` 给出固定位宽取整。`function.go::GetFunctionByName` 将重载失败统一格式化为带 MO 参数类型标签的 20203，`base_binder.go` 对直接 INT64 刻度字面量缩减 DECIMAL 结果 scale。Rust 在 `scalar_math.rs` 保留行式 Cell/Kind 求值，在 `decimal.rs` 用 BigDecimal 的 half-up/ceiling/floor/down 模式保持精确刻度；没有移植 MO 向量批次或计划树。

sqlparser 0.53 的专用 CEIL/FLOOR AST 在绑定前限制刻度形状，因此解析出口只把无引号 CEIL/FLOOR 函数调用 token 归一为普通 Function AST，让正数、负数、NULL、占位符及列刻度统一进入 MO 常量刻度检查。标量 SQRT 与向量 SQRT 分开绑定，新增标量数学持久视图继续由旧 reader 防护拒绝。CEIL/FLOOR 的文本直接按 Go ParseFloat 语义解析，数字分隔符及十六进制浮点复用向量路径已有的归一器和锁定 fhex；普通数值 CAST 的错误转零规则不混入。非有限文本仍明确拒绝，本块不扩通用文本 CAST。

EXP/SINH 溢出诊断按 Go `%v` 的最短浮点格式显示转换后的输入；SINH 在 `abs(x)>21` 保留固定 Go 便携实现的 `exp(abs(x))/2` 中间溢出边界。参数错误包含完整实参类型列表和 DECIMAL64/128/256 标签。UINT64 写 FLOAT/FLOAT32 复用 `numeric_cast`，不改变存储表示。没有新增依赖、ABI、wire、spill 或格式变化；最终官方结果与门禁记录见兼容性文档。


## 字符串搜索函数的 NULL 参数

固定 MO 的普通函数执行器按顺序计算参数，首个错误即返回。REPLACE、STARTSWITH、ENDSWITH 和 STRCMP 的函数体随后用实参的 NULL 位确定输出。mors 的标量搜索路径已有同样的顺序。列批路径也在选中行上按此顺序求值，并保留 CASE、过滤和 LIMIT 的行选择。固定 DuckDB 的默认 NULL 处理允许跳过部分参数，不能用于这些调用。[MO 参数执行](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/evalExpression.go#L579-L641) · [DuckDB 函数执行](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/execution/expression_executor/execute_function.cpp#L232-L274)
