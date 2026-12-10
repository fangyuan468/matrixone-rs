# matrixone-rs 对齐 MatrixOne 全部对外能力：执行文档

**以固定版本 MatrixOne（MO）的源码为能力清单和实现规则的首要参考。** 每批先沿调用链写出客户端能观察到的规则，再把规则落到 `matrixone-rs` 的负责模块，用原始用例和真实连接验证。首批从 `metadata` 的清理阻塞以及 `dml`、`function` 首个未完成比较的文件入手。最终分别判定 SQL 回归、全部对外能力和指定业务替换。

## 1. 固定目标和起点

- **改哪里：** 只改 `matrixone-rs`。固定 [MO 源码版本](../../upstream/matrixone.toml) `f964de9b…` 的原始 `.sql` / `.test`、`.result`、资源和固定测试器是 SQL 验收依据。针对官方用例未覆盖的边界，用同版本隔离 MO 实例、真实驱动和合成输入取得对照。另列 MO 4.2.9 镜像的摘要和实测配置；镜像与源码对应关系须有证据。
- **什么算能力：** 客户端可观察的结果、类型、错误、事务可见性、授权、管理接口、故障恢复、分布式承诺，以及用户实际依赖的工具与运维行为。内部模块、磁盘格式和服务拓扑按[架构](../architecture.md)设计。商业或云控制面缺公开契约时记录未知项、取证人及准入条件；未知项不能默认为兼容或从分母删除。
- **本计划的起点：** `4d90b9fd` 已含全套编排修复、同机性能报告和相关子查询预筛选修复。最近一次已登记的[全套回放](../development-gates.md#5-门禁整改顺序)用的是先前冻结的二进制：72 个领域，1,009 个文件，实际比较 44,997 条，匹配 30,941 条、差异 14,056 条；280 个文件未执行。三个阻塞领域是 `dml`、`function`（达到 90 秒）和 `metadata`（清理被拒绝）。这些是排查线索；新候选以自己的实测为准。不能把语句匹配率换算为功能完成率。
- **产物放哪里：** [全功能缺口账本](../full-capability-gaps.md)记缺口、复现和优先级，[兼容矩阵](../compatibility.md)记逐项验收状态，`target/mo-regression/<label>/` 保存本轮原始报告。需要长期引用的脱敏摘要存入 `compatibility/results/`，在 [CHANGELOG](../../CHANGELOG.md) 链接。已有[开发门禁手册](../development-gates.md)管构建与回放，[路线图](../roadmap.md)管 P0–P7 阶段；本表只管执行顺序与交付证据。

### 实施优先级

- **优先对齐：** SQL 和写入；事务；客户端和权限；向量和全文。四类内先处理数据正确性、隔离与授权，再处理阻塞多项用例的共同根因。
- **随后对齐：** 历史与数据工具、集群和运维，以及其他扩展能力。若某项是高优先级行为的必要前置，先完成并验证所需的子范围。全部对外能力的验收范围保持不变。

### 从 MO 源码建能力清单

核对 `git -C "$MO_SOURCE" rev-parse HEAD` 与版本锁一致；引用源码时用 `git -C "$MO_SOURCE" show HEAD:<路径>` 读取固定提交的内容。回放前按开发门禁手册检查用例和资源目录（含未跟踪文件）。按下表扫描固定版本；路径相对 MO 仓库根。对每个公开入口，追到**当前配置实际调用**的实现和返回路径，将可区分的对外行为逐行登记到缺口账本（字段见第 4 节）。例如一个函数的不同重载若返回类型或错误不同，就分别记录。仅有语法产生式、注册名或测试辅助函数的条目，先查运行前提及可达性。

| 要枚举什么 | 从哪些 MO 源码入口追 | 在 `matrixone-rs` 哪里实现、核对什么 |
| --- | --- | --- |
| SQL 语法、名称绑定、查询和函数 | 从 `pkg/sql/parsers/dialect/mysql/mysql_sql.y` 的产生式追到 `pkg/sql/plan` 的 binder、计划改写，再到 `pkg/sql/compile` 和 `pkg/sql/colexec`；从 `pkg/sql/plan/function` 的 `list_builtIn.go`、`list_agg.go`、`list_window.go`、`list_operator.go` 逐个追重载，再查 `pkg/container/types` 的值表示。 | Rust `crates/kernel` 的绑定、类型和执行：记录可用语句位置、参数与返回类型、隐式转换、NULL、空集、溢出和错误。Go 网关复核客户端收到的列类型及标志。 |
| 协议、会话与管理变量 | 从 `pkg/frontend/mysql_protocol.go` 的编码及 `pkg/frontend/mysql_cmd_executor.go` 的命令分派追握手、文本和预处理；从 `pkg/frontend/variables.go` 的 `gSysVarsDefs` 追默认值、作用域、设置与读取，再追实际使用者。 | Go `internal/gateway` 负责连接、协商和结果编码，Rust 负责会影响 SQL 执行的会话状态。例如隔离级别同时验证 `SHOW` 的值和两连接实际可见性。 |
| 租户、授权与目录 | 从 `pkg/frontend/authenticate.go` 的 `determinePrivilegeSetOfStatement` 追权限检查、拒绝分支和租户身份；结合 `pkg/frontend/system_initialize.go`、`pkg/catalog` 查目录字段和可见范围。 | Go 负责身份及访问策略，Rust 负责目录、授权数据和带租户上下文的数据访问；用授权、撤权、跨租户读取和准备语句核对检查时机及失败后状态。 |
| 事务、索引、恢复与历史 | 从 `pkg/txn`、`pkg/lockservice` 追提交、冲突及取消；从 `pkg/vm/engine/disttae`、`pkg/vm/engine/tae` 追可见性与恢复；从 `pkg/vectorindex`、`pkg/fulltext` 追索引，从 `pkg/frontend/snapshot.go`、`pkg/frontend/pitr.go`、`pkg/frontend/data_branch.go` 追历史对象的权限、依赖和保留。 | Rust 事务、目录、索引与 RocksDB 存储负责状态变化。记录哪些变更必须同时可见、失败后保留哪些对象，再设计提交/回滚、重开和故障历史。 |
| 服务、配置及集群管理 | 从 `pkg/config` 和 `pkg/cnservice`（计算节点）、`pkg/tnservice`（事务节点）、`pkg/logservice`（日志服务）追配置生效点、服务请求和故障响应；补查客户端、运维工具与公开接口。 | Go 承接对外管理入口，Rust 承接内核状态和集群边界。单独登记依赖多节点、外部服务或云控制面的行为和验收环境。 |

把这些条目与第 3 节的 72 个领域**双向核对**：每个原文件指向它覆盖的行为，每个源码条目标出原文件和具体语句，或列出缺失的差分探针。多个领域命中同一机制时共用一条实现任务。发布前列出仍未映射的入口、文件和公开运维契约；升级参考版本时对清单做增删改差分。

### 借鉴到哪一层：以 `ANY` 为例

可直接借鉴 MO 的重载表、比较规则、权限判定顺序和提交状态机的**对外约束**。例如 `pkg/sql/plan/flatten_subquery.go` 的 `flattenSubquery` 在 `ANY` 分支用 `generateRowComparison` 生成比较，再用 `insertMarkJoin` 生成标记结果。需要保留的是三值规则：右侧为空返回假；任一比较为真返回真；其余比较中有 NULL 则返回未知，否则为假。

在 Rust 从 `crates/kernel/src/bind.rs` 的 `Expr::AnyOp` 追到 `expr.rs` 的求值分派和 `engine/subquery.rs` 的 `any_subquery`，在共享绑定或求值位置修复。用 MO 原文件 `subquery/subquery-with-any.sql` 和配套 `.result` 回放；用同一个真实驱动在两个隔离实例上做投影，区分“未知”和“假”（`WHERE` 会过滤两者），再测空集、命中、有 NULL 但未命中，以及列数错误。一次修复同时守护 `ANY` 和 `SOME` 调用方；示例本身不提升任何能力状态。

MO 的计划树、向量算子、系统表布局、分布式时间戳、日志复制、对象存储与后台任务各有运行前提。适配时写明依赖以及本地保证同一行为的机制，例如在 RocksDB 提交边界证明基表与索引一起发布。多节点故障转移仍需真实多节点验证。沿既有 `internal/kernel`（唯一 cgo 适配）→ `api/native/mors.h` → `crates/bridge`（唯一 C ABI 导出）传递必要的会话、请求和结果；协议类型留在 Go，SQL、事务和存储逻辑留在 Rust。需要改变边界时按第 3 节先做 ADR。

### 源码、原用例和实测不一致时

源码调用链说明预期规则与前提；固定 `.sql` / `.test`、`.result` 和资源提供官方示例；同版本隔离 MO 的原始输出补足未覆盖的输入；同一驱动连接 `mors` 验证交付行为。发生冲突先核对构建来源、镜像摘要、会话身份、隔离级别、配置及测试器的忽略项，再在相同条件下最小复现。比如 [TIME 的 `HOUR` 差异](../adr/0118-temporal-components.md)分别保留了固定源码规则和另一镜像的观测。来源无法对应时分开记录两组证据，保留 `Unverified` 的范围；确认候选偏离固定目标则记 `Gap`。禁止更改原用例、预期、比较器或放宽权限来消除差异。

## 2. 第一批：从现有阻塞生成可修的任务单

在已登记的独立工作树中，用 Bash 按顺序执行。先完成[手册第 1、3 节](../development-gates.md)：核对工具链和磁盘，设置 `MO_SOURCE` 为固定、干净的 MO checkout，准备 tester 和普通构建。使用独立端口和临时数据，保留严格元数据比较及原始输入。

**① 建立本候选全套基线。** 若已有报告的候选二进制、MO/tester、输入摘要、隔离和配置完全相同，直接核对并复用原 label；否则运行下块。将完整报告与每个领域的子报告一起保留。套件退出非零仍应读报告；启动前失败、无摘要时先读 `suite.log`。

```bash
set -euo pipefail
: "${MO_SOURCE:?先按开发门禁手册设置 MO_SOURCE}"
mkdir -p target/mo-regression
AUDIT=$(mktemp -d "$PWD/target/mo-regression/alignment-XXXXXXXX")
SUITE="$(basename "$AUDIT")-suite"
git rev-parse HEAD > "$AUDIT/revision.txt"
git status --porcelain > "$AUDIT/worktree-status.txt"
RC=0
python3 scripts/mo_regression_suite.py --mo-source "$MO_SOURCE" --label "$SUITE" \
  --jobs 2 --timeout 90 --transaction-isolation REPEATABLE-READ > "$AUDIT/suite.log" 2>&1 || RC=$?
printf '%s\n' "$RC" > "$AUDIT/suite.exit"
SUITE_DIR="$PWD/target/mo-regression/$SUITE"
printf 'exit=%s log=%s evidence=%s\n' "$RC" "$AUDIT/suite.log" "$SUITE_DIR"
test -s "$SUITE_DIR/summary.json"
python3 -m json.tool "$SUITE_DIR/summary.json"
```

**② 从报告选文件。** 复用旧报告时把 `SUITE_DIR` 设置为其绝对路径。以下只读步骤核对覆盖、显示阻塞领域的证据位置，并为每个超时领域按文件名稳定选一个未执行文件；文件名顺序只决定复跑顺序，故障先后以日志为准。

```bash
python3 - "$SUITE_DIR" <<'PY'
import json, sys
from pathlib import Path
p = Path(sys.argv[1])
def read(name):
    return json.loads((p / name).read_text())
s, cases, files, domains = map(read, ('summary.json', 'inventory.json', 'files.json', 'domains.json'))
names = {c['file'] for c in cases}
assert len(names) == len(cases) == s['selected_case_files'] == len(files) > 0
assert {f['file'] for f in files} == names
for d in domains:
    if d['scope'] in s['blocked_domains'] or d.get('timed_out'):
        print(d['scope'], d['status'], p.parent / d['evidence'])
for scope in s['timed_out_domains']:
    todo = sorted(f['file'] for f in files if Path(f['file']).parts[0] == scope and f['status'] == 'unexecuted')
    print(scope, '未执行:', len(todo), '首个复跑:', todo[0] if todo else '查看 tester.log 的最后文件')
PY
```

**③ 做三次定向复跑。** 先看 `metadata` 子报告的 `tester.log`、`server.log` 与 `file_infrastructure_errors`，选中实际触发清理错误的原文件；`metadata/information_schema.sql` 可作目录对照。再回放上一步选出的两个文件。每次将 `SCOPE` 设为一个相对 `test/distributed/cases/` 的路径，使用同一 `$SUITE_DIR/mors`、套件隔离级别和新 label。每次先设置 `ALIGN_FILE` 为从报告选出的原文件路径，清理故障优先复跑实际触发文件。扩大单文件计时预算只用于判断超时原因，另记该配置。

```bash
SCOPE=${ALIGN_FILE:?先设置 ALIGN_FILE 为本次报告选中的原文件（相对 cases/）}
unset ALIGN_FILE
test -f "$MO_SOURCE/test/distributed/cases/$SCOPE"
ISO=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["transaction_isolation"])' "$SUITE_DIR/summary.json")
LABEL="align-file-$(python3 -c 'import uuid; print(uuid.uuid4().hex)')"
RC=0
python3 scripts/mo_regression.py --mo-source "$MO_SOURCE" --binary "$SUITE_DIR/mors" \
  --scope "$SCOPE" --transaction-isolation "$ISO" --label "$LABEL" --timeout 180 || RC=$?
printf 'scope=%s exit=%s evidence=target/mo-regression/%s\n' "$SCOPE" "$RC" "$LABEL"
```

**④ 第一批交付。** 每个文件分别写明：能否在新库完成、首个偏差/阻塞的 SQL 与身份、预期/实际、关联日志、受到连锁影响的文件、负责模块、下一条可证伪的测试。对缺报告文件逐文件复跑；对已有 `abnormal > 0` 的文件按[隔离重跑流程](../development-gates.md#5-门禁整改顺序)处理。保留全套原貌、隔离结果和未执行清单。若本候选已无上述阻塞，选当前报告影响范围最大的首差，跳过已经关闭的任务。

**进入实现的条件：** 能区分产品语义差异、测试准备/清理错、超时及上游忽略，且在相同输入上复现。清理被拒时先验证固定 MO 下相同身份的允许/拒绝行为；领域超时时先区分整个领域的预算和单文件阻塞。保持权限检查、比较器与结果文件原样。先处理数据错误、跨租户可见或已确认提交丢失的风险，其次处理遮住其他用例的共同根因，再按影响的独立文件和业务路径排序。

## 3. 能力清单：谁负责，什么算覆盖

下表把固定版本的 **72 个顶层用例领域**各分配一个首查位置。每个文件可关联多项能力。领域通过只记该次回放；还要从 MO 的解析器、函数/变量注册表、协议与运维接口、公开文档和应用调用清单反向查漏。为每个没有官方用例的公开行为补一个参考实例差分、并发历史或故障演练；取不到证据的标 `Unverified`。升级 MO 时重新生成清单并审阅新增、变更和移除项。

| 首查顺序 / 依赖 | 官方顶层领域（每项一次） | 交付与通过条件 |
| --- | --- | --- |
| 1. 连接与会话（P1/P2） | `prepare` `set` `system_variable` `statement_query_type` `zz_statement_query_type` `sql_source_type` `result_count` | Go 网关与 Rust 会话分别核对握手、协商、参数、文本/二进制结果、类型、错误码、取消与重连。用真实驱动验证允许/拒绝及失败后的会话状态。 |
| 2. 身份、授权和系统目录（P2；依赖连接） | `tenant` `security` `zz_accesscontrol` `sql_inject` `metadata` `database` `system` | 用两个租户、多个角色验证授权、继承、撤销、目录字段和可见行；覆盖连接、重连、角色切换、索引和历史读取。拒绝路径也要与参考一致。 |
| 3. 类型与表达式（P2；依赖 wire 类型） | `dtype` `expression` `operator` `pg_cast` `charset_collation` `function` `geo` `keyword` | 按类型、函数签名与重载枚举；覆盖 NULL、精度、溢出、时区、排序规则、JSON/地理与诊断。用同一表达式对照赋值、谓词、预处理投影。 |
| 4. 表、索引、读写、事务（P1/P2；依赖类型和权限） | `ddl` `table` `temporary` `comment` `view` `dml` `replace_statement` `foreign_key` `auto_increment` `sequence` `fake_pk` `optimistic` `pessimistic_transaction` | 核对表定义、约束、二级索引、序号和目录的原子性。用双连接历史验证真实隔离、锁后重读、死锁、取消、回滚与 DDL 提交语义；用重开、强杀和格式测试验证持久性。 |
| 5. 查询与优化（P3；依赖类型、快照、鉴权） | `join` `subquery` `cte` `recursive_cte` `union` `distinct` `window` `time_window` `analyze` `hint` `optimizer` `plan_cache` `qexec` `sample` `benchmark` | 对齐连接、分组聚合、窗口、相关子查询及 EXPLAIN/统计；对照空集、重复、NULL、参数重绑定、低内存溢写与取消。保留相关谓词中 AND/OR 分组的回归。 |
| 6. 向量、全文与融合（P4；依赖事务可见性） | `array` `vector` `fulltext` | 精确函数比值、类型与错误；近似检索固定数据、索引参数与召回目标。验证过滤后结果、提交/回滚、删除、重建、重启和租户隔离。 |
| 7. 外部数据、扩展与历史（P5；依赖目录与提交） | `load_data` `stage` `query_result` `save_query_result` `dataXtest` `snapshot` `pitr` `git4data` `publication_subscription` `udf` `procedure` `plugin` | 验证导入导出、外部格式、用户函数/过程、快照与时间点恢复、分支合并、订阅及变更流。比对一致点上的数据、序号、索引、权限；演练失败中断、位点重放和依赖对象保留。 |
| 8. 管理、生态和集群（贯穿 P1–P6；多节点依赖单机提交契约） | `disttae` `log` `task` `feature_limit` `util` `mo_cloud` `tenxcloud_xx` | 核对公开配置、诊断、资源限制、工具和控制接口。逐项查明生态用例前提。多节点另验副本、跨片提交、分区、旧主失效、扩缩容和恢复后的客户端可见性；留存故障时间线与每次提交结果。 |

各组先沿 [代码布局](../code-layout.md) 找到已有实现和调用方。**Go** 负责协议、认证/权限策略、管理入口；**Rust** 负责 SQL、执行、事务、目录和存储；Go/Rust 只通过既有原生接口交互。跨组行为只设一个修复位置并关联所有受影响行。改变职责、公开契约或持久化规则时先做 ADR；涉及持久业务表或既有数据，先提交方案获授权。空库隔离验收不触碰现役 MO、端口 6001 或业务卷。

## 4. 每个实现批次怎么关闭

1. **登记可观察行为。** 在现有缺口账本添加或更新一行：`能力/配置 | MO 参考 SHA、文件:行或公开契约 | mors 候选 | 原始 case/补测 | 首差与前置 | 负责模块 | 状态 | 证据 label | 下一步`。每个官方文件须关联至少一行；每个能力须有证据入口或明确的取证任务。按[矩阵状态定义](../compatibility.md#状态定义)登记 Planned / Implemented / Verified / Gap / Unverified。
2. **固定反例。** 从首差提取最小输入，在隔离固定 MO 和改前 `mors` 对照，记录返回值、列元数据、错误、事务和权限前提。设计一个近邻正例和一个负例。把多处由同一目录、绑定、类型或提交机制触发的错误合并为一批；为后续连锁错误保留原始记录。
3. **在已有模块修复并复验。** 运行定向 Rust/Go 测试、真实客户端，再冻结普通构建逐份回放直接受影响的 MO 原文件和已通过的近邻守护。前后比较同文件、同语句、同配置，检查成功项丢失及首差是否只是移到后续步骤。出现新增差异先定位，保留双方证据。
4. **登记通过的粒度。** 目标语句被忽略、只有语法通过、清理失败或丢报告，均保留限制。仅在冻结候选通过正反例、真实客户端、相关原文件及适用专项后，将测试覆盖的具体行为提升为 `Verified`。无对应原文件时，注明覆盖空白，附同版本隔离 MO 差分或可复核的故障演练。只读到源码或只有本地单测时保留原状态；云或闭源行为缺目标契约、权限或可用环境时记 `Unverified` 并写明恢复取证条件。能力新增更新矩阵、`make inventory` 及 CHANGELOG；集成执行 `make check`。按[开发门禁手册](../development-gates.md)追加事务/恢复、ABI、实验等专项。
5. **阶段复盘。** 集成候选用同一冻结二进制重新生成全套和缺口清单，保存各文件的通过/失败/忽略/异常/未执行、首差、基础设施错误以及无官方用例的能力。与上一候选按文件比对。保留不同隔离级别、镜像和候选的独立结果；单文件替换后的混合报告单列。

## 5. 最终如何判定

| 可以发布的结论 | 必须交出的证据 | 停止条件 |
| --- | --- | --- |
| 固定 MO 的 SQL 回归通过 | 最终候选、固定原始输入与 tester、72 领域清单和报告逐项吻合；套件退出 0，`summary.json` 的 `status` 为 `passed`，SQL 比对失败数为零，无异常、超时、漏报或未执行；逐项列出上游忽略并另验其涵盖的目标行为。 | 文件数为零、缺 `.result`、只有忽略或身份/摘要不符时停止签收。 |
| 固定 MO 全部对外能力对齐 | 在 SQL 门禁上逐项清点全部公开契约；矩阵中范围内每项均有同一交付版本可追溯的 `Verified` 证据。真实协议、多会话事务、权限、集群故障、恢复、运维及没有原用例的能力分别验收。 | 存在 Gap、Planned、Implemented 或 Unverified，只发布已验证的子范围；获批缩小范围时明确列出排除项。 |
| 指定业务可以替换 MO（P7） | 按[空库业务达标线](dev-replacement-roadmap.md)跑真实驱动、建库/建租户、初始化和关键读写；按[最终替代判定](../compatibility.md#最终替代判定)在隔离副本演练逻辑迁移、写后回退和崩溃恢复。功能通过后按[同机比较记录](../../compatibility/results/2026-12-08-mo-performance-baseline-linux-arm64.md)复测约定资源目标，固定真实隔离、持久性、数据和负载。 | 数据/权限校验、业务流程、回退或资源目标任一未通过，保留现役服务；实际迁移、切换和发布另行授权。 |

已有 MO 4.2.9 同机三轮测量属于 `b6469bde`，报告包含失败轮及显示隔离与执行隔离的差异。复用这些数据定位问题；在新候选上用双连接验证实际隔离，再做同语义比较。每次交付先写清“哪个版本、哪些行为、用什么证据通过”，再决定能否扩大兼容声明。
