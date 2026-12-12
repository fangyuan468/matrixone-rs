# ADR 0152：参数化 FULLTEXT MATCH 的共同字面量绑定

- 日期：2026-11-19
- 状态：Confirmed（有界参数绑定机制；集中验收见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/dialect/mysql/mysql_sql.y:11051-11068` 将 MATCH search pattern 限定为 STRING，`pkg/sql/parsers/tree/expr.go:1901-1917` 拒绝空 pattern。`pkg/sql/plan/base_binder.go:1156-1171` 将已经形成的 pattern、mode 和 columns 绑定为 `fulltext_match`，执行继续由既有 FULLTEXT owner 负责。Matrixflow 的 GORM 参数插值在 SELECT 投影和 WHERE 中各提供一个关键词参数。

Rust 的统一 `Bind` 访客在执行前把普通 `Expr::Value(Value::Placeholder)` 替换为真实参数，但 sqlparser 0.53 的 `Expr::MatchAgainst` 把 search string 直接保存为 `Value`。该位置不会经过普通表达式占位符分支：准备期原先把它推定为 NULL 后被 FULLTEXT 校验拒绝，执行期则漏计并漏绑定该参数。

## 持久倒排的实施决策（2026-11-25）

2026-11-26 第二轮评分设计（待验证）：有完成标记的 default 索引从同一事务视图的 v80 posting 重建文档词项并计算文档数、平均长度及各查询项文档频率，不再无条件扫描和分词基础表。posting 仍按既有事务入口维护；无标记、临时表或索引重建超出既有内存预算时回退原扫描，保持旧库及不可优化形状的语义。不新增全局格式版本或表；索引统计仍需扫描词项，不宣称已实现 MO 的统计索引或性能等价。评分行仍由原 evaluator 复验，事务可见性与旧路径相同。参考固定 MO `pkg/fulltext/sql.go` 和 `pkg/sql/plan/apply_indices_fulltext.go`，其词频及文档长度来自索引表；来源 Matrix Origin Apache-2.0，未复制源码。

固定 MO 的具体统计路径：`pkg/sql/colexec/table_function/fulltext_tokenize.go:270-271` 为有词文档保存 `__DocLen`；`fulltext.go:42-43,724-731` 查询时对索引项计算文档数及平均长度；`fulltext.go:611-615,696-712` 对匹配结果按文档归并词频；`pkg/fulltext/sql.go:242-245` 为 json_value 查询生成索引表过滤。与 MO 查询期从索引聚合的口径一致，本实现不另建写时持久计数；其全 posting 归并策略与 MO 查询计划和预算并不相同。

第二轮 json_value 设计（待验证）：固定 MO `bytejson/fttokenizer.go::TokenizeValue` 和 `fulltext_tokenize.go` 对 JSON 叶值保留整词（包括数字和空字符串），布尔文本匹配使用整个词。支持 JSON 或文本 JSON 列，持久索引键额外携带叶值序号以区分同一位置的多个空词；现有 default 键不变。多列仅接受不依赖位置的布尔查询，自然语言和短语明确拒绝：MO 的跨列位置依赖其 JSON 二进制编码长度，当前未实现。旧 reader 不认识 json_value 目录项，应拒绝打开。截断恰好拆分 UTF-8 时沿既有 JSON parser 显式拒绝，不能宣称完全 MO 等价。使用同一事务的 backfill、DML、回滚和完成标记；老式未标记路径保留扫描。新能力和持久性只在实际回放与恢复验证通过后接受。

第二轮内联索引候选（待验证）：普通持久 `CREATE TABLE` 对内联 json_value 索引在目录写入的同一事务内建立空 posting 完成标记，之后 INSERT/CTAS 经原写入 owner 维护。暂不对 CLONE 的原始行复制或会话临时表创建标记，避免完成标记与复制数据不一致；它们继续扫描。事务模块首个提交已落地，该 CREATE 分支的共同入口仍需合流和故障注入验证。

2026-11-26 JSON 分词候选（Unverified）：依据固定 MO `pkg/container/bytejson/fttokenizer.go::TokenizeValue`、`pkg/sql/colexec/table_function/fulltext_tokenize.go`，只接受一个 JSON 类型列的 `WITH PARSER json`，递归取值而不取对象键，跳过 JSON boolean/null，按有限字节位置送入既有全文分词与评分。沿当前事务视图扫描并复验，不标记持久 posting；SQL NULL 不产生词项。文本型 JSON、多列、`json_value`、截断恰逢 UTF-8 字符边界内部等形状明确不支持。输入与结果受预算限制并检查取消；固定版本源为 Matrix Origin Apache-2.0，未复制 Go 实现。双后端及真实客户端验证完成前不得宣称兼容或持久性已验。

该候选允许目录中出现 `json` parser，重启校验须同步识别单 JSON 列；不改变行数据及 posting 布局。旧 reader 的原校验不接受该 parser，按源码会拒绝打开含该索引的库；新旧 reader 实际重启、回滚及故障行为尚未验证。此目录契约与 storage owner 合流时须一并核对，不能仅合并 DDL 入口。

2026-11-26 单表评分作用域：单表 WHERE 将裸 MATCH 及 AND/OR/NOT 的布尔位置按是否命中求值，标量操作数按同事务语料的实际分数求值，未命中为 NULL；完整谓词仍在原执行位置复验，posting 只提取可证明必要的裸 MATCH。固定源码的 `bindFullTextMatchExpr` 绑定 `fulltext_match`，内建签名为 float32；隔离 MO 4.2.8 镜像对部分嵌套标量形状报不支持，不能认定镜像等价于固定源码。本树修正已接受形状的内部一致性，不将它声明为上游运行时兼容。JOIN WHERE/ON 标量 guard 仍保留，未改事务、存储格式和权限 owner。验收证据及未测边界见检索模块 RESULT。

2026-11-26 JOIN 来源增量：对照固定 MO `pkg/sql/plan/base_binder.go::bindFullTextMatchExpr`、`pkg/sql/plan/apply_indices_fulltext.go::applyJoinFullTextIndices/findMatchFullTextIndex` 及 `pkg/sql/colexec/table_function/fulltext.go::evaluate`，逐来源绑定 MATCH，使用同事务视图在 JOIN 扫描之前为原表建立语料统计，避免 JOIN 重复行改变分数。必要 MATCH 的 posting 在有界条件下筛选对应存储叶；OR 须每支均对同一来源提供必要条件，完整谓词仍在原作用域复验。根 ON 的外连接只允许筛非保留侧；嵌套 ON MATCH、聚合及 UPDATE JOIN 明确拒绝；WHERE/ON 中数值比较等需要标量分数的 MATCH 也明确拒绝，避免布尔命中被当作分数。权限沿每来源既有 owner，未改存储格式或事务契约。sqlparser MATCH 列仅支持 Ident，限定列经内部标记跨形状往返，公开标记被拒绝；单表限定 MATCH 尚未支持。参考 Matrix Origin Apache-2.0，未复制源码。实际验收与限制见检索模块 RESULT。

2026-11-26 布尔候选增量：参考固定 MO `pkg/fulltext/sql.go::SqlBoolean/SqlPhrase`、`pkg/sql/plan/apply_indices_fulltext.go::applyJoinFullTextIndices` 的候选与评分分离。复用已有布尔解析树，以首个必需项的词项并集或所有正向可选词并集读取有界 posting；排除词不用于裁剪，短语位置与分数由原 MATCH 复验。SQL OR 仅在所有分支均能得到完整候选时取并集，否则回退；AND 中的完整 OR 可作为必要条件。NULL 行、重复命中和同事务更新仍由已有索引生命周期及 SQL 执行器处理。此增量不改变持久格式；来源 Matrix Origin，Apache-2.0，未复制代码。JOIN 全文绑定和评分不包含在此增量。

2026-11-26 会话过滤增量：对照固定 MO `pkg/frontend/variables.go::fulltext_bloom_filter_pushdown`、`pkg/sql/plan/apply_indices_fulltext.go::applyJoinFullTextIndices` 和 `pkg/sql/colexec/table_function/fulltext.go::waitFulltextMembershipFilter`，默认关闭的会话布尔值开启时，从同一事务视图的安全列与字面量比较生成有界行身份集合，筛选首词 posting；完整谓词、短语和全语料评分仍由原 owner 复验。复杂表达式、无持久完成标记、预算不足或预计算错误回退。集合是精确的，不引入 Bloom 假阳性；此阶段不覆盖 MO 的所有过滤形状，不改变持久格式、事务或权限契约。上游参考为 Matrix Origin Apache-2.0 源码，未复制代码。

2026-11-26 增量：自然语言多词短语和 AND 关系谓词可选取必需 MATCH 的首词 posting 作为候选，由原 owner 复验完整短语、关系条件和分数；不穿过 OR。固定 MO `pkg/fulltext/sql.go::patternToSql` 将自然语言模式映射到 `SqlPhrase`，其 `pkg/sql/plan/apply_indices_fulltext.go::applyJoinFullTextIndices` 将全文候选与关系数据连接。该增量不改变存储格式、索引构建或事务持久化规则；候选达到既有预算后放弃下推，回退原查询路径，仍扫描语料统计。

上游参考源码版权归 Matrix Origin，使用 Apache License 2.0；本增量据其短语和候选连接语义实现，没有复制 Go 源码。

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/build_ddl.go::buildFullTextIndexTable` 定义以 word 聚簇的 `(doc_id, word, pos)` 隐藏表；`pkg/sql/plan/fulltext.go` 绑定分词和扫描表函数，`pkg/sql/plan/apply_indices_fulltext.go` 把 MATCH 转为索引扫描并按 doc_id 连接原表，`pkg/fulltext` 负责解析和评分。

Rust 首次以独立 `CREATE FULLTEXT INDEX` 或相同的 ALTER ADD 入口创建 default parser 索引时，在同一写事务回填 `fulltext_postings_v1`；键包含租户表键、索引 ID、词项、行身份及字节位置。目录、行、完成标记和 posting 随事务一起发布；DML 先校验和暂存差量，再与原行写入同事务应用。格式提升为 v80，旧 reader 的最大版本为 v79，不能继续打开并写入新格式；v80 缺少 posting 表则拒绝打开。

仅完成标记可见时选择 posting；旧库、内联 CREATE TABLE FULLTEXT、CLONE/快照复制及 ngram 没有标记，继续使用原事务行扫描。重塑行的 ALTER 和 TRUNCATE 会删除完成标记及 posting，随后回退扫描；DROP 清理对应范围。不自动重建旧索引，可删除后通过独立 CREATE 重新建立。初版只对 WHERE 顶层直接 MATCH、自然语言模式且解析为一个词项的形状从 posting 取候选，其余形状走扫描；匹配、语料统计、残差和排序继续交给原 owner。语料统计目前仍扫描完整原表，此设计不声明查询性能收益。回填、写差量和候选均受既有 16 MiB 本地预算约束。

`sqlparser` 的 MATCH 列不是普通表达式节点，投影裁剪必须显式保留这些列，常量判定必须将 MATCH 视作逐行表达式；否则原扫描也会错误返回空结果或重复首行结果。此实现不覆盖倒排布尔组合计划、ngram 持久 posting、在线重建、硬断电、满盘或跨版本二进制实测。

## 参数绑定决策（2026-11-19）

在现有 `Bind::pre_visit_expr` 中显式识别 MATCH 的 `Value::Placeholder`。真实执行复用普通占位符绑定，再把得到的字面量写回 MATCH；准备期保留参数计数并使用非空字符串进行元数据推定，SQL PREPARE 的 EXECUTE 仍重新编译原 SQL。自动列名保留访客同样识别这个 Value 位置，使未命名投影的准备期标题继续显示 `?`。SELECT 投影、WHERE、布尔/自然语言修饰符、语句级统计缓存和 default/ngram 分词继续复用原 FULLTEXT 路径。

共用 `fulltext::search_string` 继续只接受单双引号字符串；NULL、数字及其他非字符串参数与对应字面量一样明确报错。空串按固定 MO 的 `FullTextMatchExpr::Valid` 返回 1064 `SQL syntax error: AGAINST('pattern') pattern is empty.`。非空但分词后没有有效 pattern 的输入仍走原有 empty-pattern 错误，不改变评分或三值行过滤。

该历史参数绑定交付没有第二套 FULLTEXT 执行器、按语句特例、依赖、存储字段、格式、ABI、wire 或 spill 变化；当时最大格式 v68，ABI 14，feature bits 31。预编译计划缓存、query expansion 和其他表达式位置的 search string 不在范围内。

## 聚焦验证

`fulltext.rs` 的集中测试使用 `semantic_model_source_document.go` 的 SELECT score + WHERE 双参数原形状，比较普通参数执行、SQL PREPARE/EXECUTE 与纯字面量语句的完整结果，并覆盖重复用户变量绑定、LIMIT 等相邻普通参数、空串、NULL 和非字符串错误。修复前测试在准备期得到 `MATCH AGAINST requires a string literal`；补充真实执行后继续暴露 `parameter count mismatch`，最终同一测试覆盖两处根因并通过。相邻 FULLTEXT、SQL PREPARE、表达式标签及 CREATE TABLE LIKE 测试保持串行回归。

最终四个集中目标共 **17 通过、0 失败、0 忽略**。同一冻结程序 SHA256 `ef99857222ef3a948617287fc9bebd39d016b1c8085faac4adbd821348a14053` 串行回放三份未改官方文件，丢失成功和新增错误行均为 **0**。`fulltext.sql` 新增第 **379** 行大插入成功，其依赖的第 **381** 行从空表计数变为既有 `query interrupted`；`fulltext1.sql` 与 `fulltext2.sql` 的成功和错误产物均与基线逐字一致。首份文件首轮因 6 秒客户端超时产生写事务级联，该轮未用于验收；空载复跑仍使用同一冻结程序，失败证据和选择理由均保留在[机器审计](../../compatibility/results/2026-11-19-parameterized-fulltext-match-final-audit-macos-arm64.json)。完整结果、构建和静态检查见 [MO 回归记录](../mo-regression.md#2026-11-19-参数化-fulltext-match-的共同字面量绑定)。

### 2026-12-12  全文索引错误

固定 MO 的 build_ddl.go 与 func_fulltext.go 对列集合重复的全文索引以及无法绑定全文索引的 MATCH 走 moerr.NewNotSupported。按 error.go、frontend/util.go 的 RewriteError，外部错误码 20105、状态 HY000、消息带 `not supported: ` 前缀。建表与独立索引声明共用同一重复列集合错误，单表和连接共用 MATCH 错误。已识别但本内核尚缺的解析器不能伪装成 MO 不支持，继续明确拒绝。不变更授权、数据与索引格式。回退只影响对应错误响应。

### 2026-12-12  多列原生 JSON 全文检索

按固定 MO 的 fulltext_tokenize.go 和 bytejson/fttokenizer.go，WITH PARSER json 接受一个或多个原生 JSON 列。任一 SQL NULL 跳过整行。按索引声明顺序分词，各列内部以叶值截断后的字节数定位，列间按 ByteJSON 编码长度定位，包含根类型、容器目录和内联字面量规则。沿用事务视图扫描及原有取消、输入和词元预算。json_value 已有的持久倒排位置与查询限制保持不变。文本列的非法 JSON 写入校验尚未覆盖，继续明确拒绝。

目录仅放宽列数校验，不新增物理对象或编码。重开仍逐列核对类型，DDL 原子性和崩溃恢复沿用原路径。旧读者会拒绝含此类索引的目录，回退前用新版本移除新增索引或恢复变更前的隔离目录。

### 2026-12-12  文本列的 JSON 解析

固定 MO fulltext_tokenize.go 第 201–236 行对文本以 json.Unmarshal 解析 ByteJson，跨列按原始字节数定位。对原生 JSON 和文本混排逐列选择长度；任一 SQL NULL 跳过整份文档。沿用 json 的事务视图扫描，不创建 json_value 的完成标记。DDL 发布前逐行检查现存文本，行存及列存写入在索引准备阶段检查新值，重塑时重新验证类型和文档。解析失败或超出既有预算时拒绝整条语句。目录重开同步放宽到 JSON 或文本，字段和对象格式不变。旧读者拒绝此类新索引，回退前删掉新增索引或恢复变更前的隔离目录。崩溃恢复沿用原子目录与行写入。

### 2026-12-12  连续文档的倒排压缩

固定 MO pkg/sql/compile/util.go 的 insertIntoFullTextIndexTableFormat 用 fulltext_index_tokenize 为文档生成词项与位置。参考 Lucene 的连续文档区间表示，对独立新建的默认单文本列全文索引，在同一事务视图分批投影整数主键和文本。仅当所有可见行文本逐字节相同且非 NULL，主键唯一且最小到最大值的闭区间长度等于可见行数时，才将相同词项位置表存一次。块统计只作成本提示。其他输入保留逐行倒排，均受现有预算和取消限制。

以新的目录算法对象 fulltextrun 记录有符号整数首尾，外部仍为 fulltext。旧程序拒绝该对象。完成标记、词项及位置与目录原子写入，w/ 下保留非十六进制行号 - 表示整段。更新或删除区间内首次变动的主键时，按键记录 x/ 例外，不写共享计数器。替换文档与区间外新行仍用普通行级倒排。回滚与崩溃依赖同一写事务，不单独发布。查询在相同快照扣除例外，按剩余文档数累积词频与长度，沿用逐词评分与匹配，不能把行级增量单独当候选全集。缺少完成标记时仍按原规则扫描。清除、重塑和删除索引沿用同一索引前缀清理。回退前用新版本删除新索引或恢复旧隔离目录。
