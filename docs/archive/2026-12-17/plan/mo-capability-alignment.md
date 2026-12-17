# matrixone-rs 对齐 MatrixOne 全部对外能力：执行文档

> **历史归档 · 2026-12-17**　来自 `089da878` 的旧版材料。文中的“当前”、操作命令、候选和阶段编号仅限原记录。现行入口见[系统架构](../../../architecture.md)、[开发路线](../../../roadmap.md)和[归档说明](../../../archive/README.md)。

**目标：在声明的固定 MatrixOne（MO）版本、配置与部署模式下，让客户端和运维工具可观察的全部能力逐项通过。** “100%”是发布判据：先证明能力清单完整，再签收每项行为。有限测试的证据只适用于已声明的目标版本和场景。

**执行顺序：** 第 1 节冻结目标、登记能力分母 → 第 2 节从当前缺口开始实施 → 第 3 节分配全量领域和非 SQL 专项 → 第 4 节按共同机制逐批关闭 → 第 5 节在同一交付候选上签收。实施只改 `matrixone-rs`；MO 提供源码、原始用例和参考行为。

## 1. 固定目标和起点

- **改哪里：** 只改 `matrixone-rs`。固定 [MO 源码版本](../../../../upstream/matrixone.toml) `f964de9b…` 的原始 `.sql` / `.test`、`.result`、资源和固定测试器是 SQL 验收依据。针对官方用例未覆盖的边界，用同版本隔离 MO 实例、真实驱动和合成输入取得对照。另列 MO 4.2.9 镜像的摘要和实测配置；镜像与源码对应关系须有证据。
- **什么算能力：** 客户端可观察的结果、类型、错误、事务可见性、授权、管理接口、故障恢复、分布式承诺，以及用户实际依赖的工具与运维行为。内部模块、磁盘格式和服务拓扑按[架构](../architecture.md)设计。商业或云控制面缺公开契约时记录未知项、取证人及准入条件；未知项不能默认为兼容或从分母删除。
- **历史回放（2026-12-10，普通服务内嵌提交 `578cc73b`）：** 冻结产物的全套摘要（历史路径 `../../compatibility/results/2026-12-10-mo-suite-11adf666-summary.json`）：72 域（5 通过、65 失败、2 超时），1,009 文件（192 通过、511 失败、228 异常、7 上游忽略、71 无执行记录）。完成比较 60,157 条：42,915 匹配、17,242 差异；另有 1,078 忽略、29,457 异常计数。304 份文件没有一次有效比较。`metadata` 已 34/34；`dml`、`optimizer` 超出 90 秒域预算。71.34% 仅是已比较断言的匹配率。
- **基线身份：** 普通二进制 SHA-256 `11adf666aed47f95b42e10ca414eec8cc0d283c9d252eb63f24f3d2f62fba57c`；`inventory.json` SHA-256 `1f8a0da8dcec5e0b0d7865d5257bcba8e9177e0e0fca7cb104c58c7f81a4a4ed`。MO/tester 提交、测试器补丁和编译摘要见首批证据（历史路径 `../../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md`）。同一 tester 提交可编出不同测试器；先执行 `make mo-tester` 两项自检，再核对每域 `tester_diff_sha256`、`tester_classes_and_jars_sha256` 和 `metadata_compared`。字节或配置变化时另建基线。
- **产物放哪里：** [全功能缺口账本](../../../full-capability-gaps.md)记缺口、复现和优先级，[兼容矩阵](../../../compatibility.md)记逐项验收状态，`target/mo-regression/<label>/` 保存本轮原始报告。需要长期引用的脱敏摘要存入 `compatibility/results/`，在 [CHANGELOG](../../../../CHANGELOG.md) 链接。已有[开发门禁手册](../../../development-gates.md)管构建与回放，[路线图](../roadmap.md)管 P0–P7 阶段；本表只管执行顺序与交付证据。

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

### 怎样冻结“全部”的分母

由验收负责人在[缺口账本](../../../full-capability-gaps.md)登记本次范围版本：MO 完整提交、构建/镜像来源、启用的配置和特性、部署模式（单机/多节点）、驱动与工具版本。默认和可选模式分别列出；固定对照环境无法运行的模式写明原因和恢复条件。应用访问的云接口如暂无公开规格或获准环境，保留待确认项，阻塞覆盖它的声明。

1. **按入口枚举。** 第 3 节每组指定一个负责模块和验收负责人。列出上表源码入口的可达分支，另核对 MO 的 `cmd/` 工具、`pkg/cdc`、`pkg/backup`、`pkg/taskservice`、配置样例、公开运维文档与真实驱动调用。为每个入口记下“产生哪些行为编号”；内部专用或不可达项附源码与配置依据。
2. **按行为拆行。** 一个编号对应一条能单独判错的契约。例如“租户 A 读本租户历史目录”和“租户 B 访问 A 的快照被拒”分别入账。每行列出适用配置、成功/拒绝、空值/边界、并发与故障场景；无关场景写原因。每行指向原文件及行号，或同版本 MO 的真实探针。
3. **反向查漏。** 把官方文件清单、源码入口、公开文档/工具入口分别对账到行为编号，允许多对多。无归属条目、没有参考行为的条目、缺环境项都单列。签收前由复核人从固定源清单反查，核对新增、移除和未映射项；保留清单摘要和复核记录。升级 MO 时另立分母，重验变化及依赖项。
4. **只在分母冻结后报能力比例。** 分母为范围内不同的行为编号；分子为同一发布候选上所有适用场景均 `Verified` 的编号。分母未闭合时分别报已验证数、缺口数和未知数。书面批准缩小范围会产生一份范围更窄的声明，原目标继续保留。官方忽略、缺环境、只有源码或只验一个分支均不能给分子加一。

### 借鉴到哪一层：以 `ANY` 为例

可直接借鉴 MO 的重载表、比较规则、权限判定顺序和提交状态机的**对外约束**。例如 `pkg/sql/plan/flatten_subquery.go` 的 `flattenSubquery` 在 `ANY` 分支用 `generateRowComparison` 生成比较，再用 `insertMarkJoin` 生成标记结果。需要保留的是三值规则：右侧为空返回假；任一比较为真返回真；其余比较中有 NULL 则返回未知，否则为假。

在 Rust 从 `crates/kernel/src/bind.rs` 的 `Expr::AnyOp` 追到 `expr.rs` 的求值分派和 `engine/subquery.rs` 的 `any_subquery`，在共享绑定或求值位置修复。用 MO 原文件 `subquery/subquery-with-any.sql` 和配套 `.result` 回放；用同一个真实驱动在两个隔离实例上做投影，区分“未知”和“假”（`WHERE` 会过滤两者），再测空集、命中、有 NULL 但未命中，以及列数错误。一次修复同时守护 `ANY` 和 `SOME` 调用方；示例本身不提升任何能力状态。

MO 的计划树、向量算子、系统表布局、分布式时间戳、日志复制、对象存储与后台任务各有运行前提。适配时写明依赖以及本地保证同一行为的机制，例如在 RocksDB 提交边界证明基表与索引一起发布。多节点故障转移仍需真实多节点验证。沿既有 `internal/kernel`（唯一 cgo 适配）→ `api/native/mors.h` → `crates/bridge`（唯一 C ABI 导出）传递必要的会话、请求和结果；协议类型留在 Go，SQL、事务和存储逻辑留在 Rust。需要改变边界时按第 3 节先做 ADR。

### 源码、原用例和实测不一致时

源码调用链说明预期规则与前提；固定 `.sql` / `.test`、`.result` 和资源提供官方示例；同版本隔离 MO 的原始输出补足未覆盖的输入；同一驱动连接 `mors` 验证交付行为。发生冲突先核对构建来源、镜像摘要、会话身份、隔离级别、配置及测试器的忽略项，再在相同条件下最小复现。比如 [TIME 的 `HOUR` 差异](../../../adr/0118-temporal-components.md)分别保留了固定源码规则和另一镜像的观测。来源无法对应时分开记录两组证据，保留 `Unverified` 的范围；确认候选偏离固定目标则记 `Gap`。禁止更改原用例、预期、比较器或放宽权限来消除差异。

## 2. 从候选的回放报告领任务

下表记录 12 月 10 日的排查顺序。接手时先用当前候选的报告核对尚能复现的条目。

| 顺序 / 负责模块 | 从哪个反例入手 | 本批交付与验收 |
| --- | --- | --- |
| 1. 回归编排与测试身份 | 304 个零比较文件；`dml` 49 份、`optimizer` 21 份无执行记录；悲观事务域出现成批取连接失败 | 用下方命令生成逐文件队列，区分耗时、测试身份、零语句和产品错误。按原文件配置一次性测试身份，在固定 MO 上对照。交域内原报告、隔离报告和仍待比较的清单。 |
| 2. Rust 目录、事务与索引：KEY 分区 | `pessimistic_transaction/select_for_update.sql:542`。冻结件隔离回放 579 匹配、26 差异、38 忽略、0 异常。`PARTITION BY KEY` 建表失败，后续访问缺表 | 从 MO `pkg/sql/plan/build_ddl.go` → `pkg/sql/compile/ddl.go` → `pkg/partitionservice/service_key.go` 查定义与路由。对照 `SHOW CREATE TABLE`、分区目录、写入/回滚、索引和重开，再验双连接锁与失败后的数据。涉及持久目录格式、业务表或既有数据，**先交方案获同意，再写相关代码**。 |
| 3. Rust 写入与 DDL | `optimistic/atomicity_1.sql:124` 的重复主键；`prepare/prepare_transaction.sql:64` 的事务内建表；`foreign_key/disable_foreign_key_check.sql:2` 的检查开关 | 按共同机制拆单。固定 MO 的乐观/悲观模式分开测；两会话对比失败后能否提交、基表与索引内容及 SQLSTATE。外键覆盖关闭、恢复、会话间隔离及真实写入。 |
| 4. 查询、协议与检索 | `recursive_cte/recursive_cte.sql:10`；同一真实客户端执行文本多语句；`pessimistic_transaction/snapshot/restore_skip_experimental_index_flag_check.sql:93` | 查询组对照递归终止、类型及错误；Go 网关组对照多结果顺序、中间语句错误和后续连接状态；索引组用原例身份确认 HNSW 开关并验证真实建索引、查询和恢复。三项独立签收。 |

每批完成后根据新候选重排。函数域 3,893 条差异、数据分支域 `git4data` 1,895 条、类型域 1,416 条是查共同根因的线索。先数不同文件的独立首差，再沿调用链定位；一个建表错误可能导致几十个下游断言失败。已关闭的系统库清理保留为守护。

### 复现命令（Bash，同一工作树和会话）

在已登记的独立工作树中，用 Bash 按顺序执行。先完成[手册第 1、3 节](../../../development-gates.md)：核对工具链和磁盘，设置 `MO_SOURCE` 为固定、干净的 MO checkout，准备 tester 和普通构建。使用独立端口和临时数据，保留严格元数据比较及原始输入。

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
assert {d['scope'] for d in domains} == {Path(name).parts[0] for name in names}
no_comparison = sorted(f['file'] for f in files if not any(
    f.get('counts', {}).get(k, 0) for k in ('success', 'failed')))
assert len(no_comparison) == s['files_without_comparison']
print('零比较队列：', len(no_comparison), *no_comparison, sep='\n')
for d in domains:
    if d['scope'] in s['blocked_domains'] or d.get('timed_out'):
        print(d['scope'], d['status'], p.parent / d['evidence'])
for scope in s['timed_out_domains']:
    todo = sorted(f['file'] for f in files if Path(f['file']).parts[0] == scope and f['status'] == 'unexecuted')
    print(scope, '未执行:', len(todo), '首个复跑:', todo[0] if todo else '查看 tester.log 的最后文件')
PY
```

**③ 逐文件诊断。** 每个超时域先选一份无记录文件；对已有报告的领域，从 `first-mismatches.json` 选首个独立差异。把 `ALIGN_FILE` 设为选中的原文件路径，先在同二进制、新库和相同配置下复现。若取连接失败，查看首次失败原 SQL 和身份，按[手册第 3 节](../../../development-gates.md#3-用-mo-原始文件验一个候选)配置单文件合成测试身份后另起 label 对照。保留原始结果；扩大单文件预算只用于诊断。`metadata` 34/34 是测试器准备的守护，复现清理拒绝时先核补丁与编译摘要。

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

**④ 第一批交付。** 每个文件分别写明：能否在新库完成、首个偏差/阻塞的 SQL 与身份、预期/实际、关联日志、受到连锁影响的文件、负责模块、下一条可证伪的测试。对缺报告文件逐文件复跑；对已有 `abnormal > 0` 的文件按[隔离重跑流程](../../../development-gates.md#5-门禁整改顺序)处理。保留全套原貌、隔离结果和未执行清单。若本候选已无上述阻塞，选当前报告影响范围最大的首差，跳过已经关闭的任务。

**把诊断修回正式全套。** 当前 `scripts/mo_regression_suite.py` 按顶层域开新实例，固定 `fixture` 身份。若同一原文件在正确合成身份下能执行、整域仍因取连接失败，先验证固定 MO 的前置，再给本仓库编排补受测的文件分组/身份选择和逐文件报告。对耗时域，检查计时终止前最后一份原文件；按依赖拆分并保证原有跨文件状态，或修复确实超出客户端约束的执行路径。验收要求是同一普通制品的一次正式全套能追溯所有原文件；重复、漏跑、丢超时报告、错误身份应使门禁失败。单文件补跑的匹配数不得填回原套件。

`function/udf.sql` 在固定版本只有注释/空行，原 tester 回报零语句；另有 `function/func_args_length.result` 无同名输入。两项保留原文件与哈希，逐项登记。现行 `scripts/mo_regression.py` 的 `assess` 把非显式跳过的零语句文件判为未执行，这也会阻止最终 SQL 放行。回归负责人须先在隔离固定 MO 复核两端输出，单独评审区分“已读取且确无语句”和“漏跑”的编排规则；用有语句但漏跑、报告截断、全库为空作反例，保留非空比较门槛。新规则落地并重跑前维持阻塞。UDF 能力本身仍需独立行为证据。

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

### SQL 全套以外，怎样验收

这些专项从第 1 节清单生成，在获准的隔离环境各跑一份固定 MO、一份候选。先记录参考行为与适用配置，再固定验收预期。下表是每组的必做场景，发现其他公开入口时继续补行。

| 专项 / 环境 | 最小演练 | 交什么证据 |
| --- | --- | --- |
| 客户端、权限 / 真实驱动、两个临时租户 | 文本与服务端预处理、协商开关和 TLS、失败后复用连接；在准备与执行之间撤权，再查普通表、索引、目录与快照 | 同驱动逐次记录结果集、元数据、状态位、错误码及 SQLSTATE；拒绝后验证无副作用、另一租户无可见数据。 |
| 事务、索引与恢复 / 多会话、独立存储 | 记录每次读写/提交/取消的先后；在提交确认前后强杀进程，重开对账基表、普通与检索索引、序号和目录 | 保存客户端是否收到提交确认、允许的不确定结果、恢复后的不变量。涉及断电或介质故障的承诺另做相应故障注入；进程重启只签进程级恢复。 |
| 运维与数据交换 / 真实工具、独立备份目标和订阅端 | 用支持的工具导入导出；备份期间并发写，恢复到新实例；中断 CDC（变更数据捕获），从持久位点续读。核对配置生效/重启、可服务探针、指标、管理权限与失败诊断 | 记录参数、工具退出码、恢复一致点及数据/权限校验；按参考契约核对位点、顺序、重复和丢失。备份命令成功后必须真实恢复。 |
| 分布式 / 两套隔离多节点部署 | 记录节点、分片与副本配置；跨片事务提交时隔离当前主节点，验证旧主写入被隔离、客户端超时/重试、切主及恢复；扩缩容期间持续读写并对账 | 保留故障注入时间线、每笔事务结果、各节点恢复后的读回。逐项验证已确认提交的保留、跨片原子性和恢复服务条件；单机 `disttae` 回放不能签此行。 |
| 业务迁移与回退 / 授权的隔离副本 | 按真实驱动与 SQL 清单初始化、逻辑迁移、写入新数据；模拟切换失败，实际回退并从旧端读回切换后的写入 | 保留行与对象校验、角色/权限、回退后写入去向及约定资源指标。只在获批的数据范围演练，生产切换另行授权。 |

## 4. 每个实现批次怎么关闭

1. **登记可观察行为。** 在现有缺口账本添加或更新一行：`行为编号与契约 | 配置/场景 | MO 参考 SHA、文件:行或公开契约 | mors 提交/制品摘要 | 原始 case:行/补测 | 期望与实际 | 负责人 | 状态 | 证据 label | 下一步与阻塞条件`。每个官方文件须关联至少一行；每个能力须有证据入口或明确的取证任务。按[矩阵状态定义](../../../compatibility.md#状态定义)登记 Planned / Implemented / Verified / Gap / Unverified。
2. **固定反例。** 从首差提取最小输入，在隔离固定 MO 和改前 `mors` 对照，记录返回值、列元数据、错误、事务和权限前提。设计一个近邻正例和一个负例。把多处由同一目录、绑定、类型或提交机制触发的错误合并为一批；为后续连锁错误保留原始记录。
3. **在已有模块修复并复验。** 运行定向 Rust/Go 测试、真实客户端，再冻结普通构建逐份回放直接受影响的 MO 原文件和已通过的近邻守护。前后比较同文件、同语句、同配置，检查成功项丢失及首差是否只是移到后续步骤。出现新增差异先定位，保留双方证据。
4. **登记通过的粒度。** 目标语句被忽略、只有语法通过、清理失败或丢报告，均保留限制。仅在冻结候选通过正反例、真实客户端、相关原文件及适用专项后，将测试覆盖的具体行为提升为 `Verified`。无对应原文件时，注明覆盖空白，附同版本隔离 MO 差分或可复核的故障演练。只读到源码或只有本地单测时保留原状态；云或闭源行为缺目标契约、权限或可用环境时记 `Unverified` 并写明恢复取证条件。能力新增更新矩阵、`make inventory` 及 CHANGELOG；集成执行 `make check`。按[开发门禁手册](../../../development-gates.md)追加事务/恢复、ABI、实验等专项。
5. **阶段复盘。** 集成候选用同一冻结二进制重新生成全套和缺口清单，保存各文件的通过/失败/忽略/异常/未执行、首差、基础设施错误以及无官方用例的能力。与上一候选按文件比对。保留不同隔离级别、镜像和候选的独立结果；单文件替换后的混合报告单列。

## 5. 最终如何判定

| 可以发布的结论 | 必须交出的证据 | 停止条件 |
| --- | --- | --- |
| 固定 MO 的 SQL 回归通过 | 最终候选、固定原始输入与 tester、72 领域清单和报告逐项吻合；套件退出 0，`summary.json` 的 `status` 为 `passed`，SQL 比对失败数为零，无异常、超时、漏报或未执行；逐项列出上游忽略并另验其涵盖的目标行为。 | 文件数为零、缺 `.result`、只有忽略或身份/摘要不符时停止签收。 |
| 固定 MO 全部对外能力对齐 | 在 SQL 门禁上逐项清点全部公开契约；矩阵中范围内每项均有同一交付版本可追溯的 `Verified` 证据。真实协议、多会话事务、权限、集群故障、恢复、运维及没有原用例的能力分别验收。 | 存在 Gap、Planned、Implemented 或 Unverified，只发布已验证的子范围；获批缩小范围时明确列出排除项。 |
| 指定业务可以替换 MO（P7） | 按[空库业务达标线](dev-replacement-roadmap.md)跑真实驱动、建库/建租户、初始化和关键读写；按[最终替代判定](../../../compatibility.md#最终替代判定)在隔离副本演练逻辑迁移、写后回退和崩溃恢复。功能通过后按[同机比较记录](https://github.com/fangyuan468/matrixone-rs/blob/b762c685f4fffaf2f541ae9be98669cf5c29dad8/README.md#与-matrixone-429-对比)复测约定资源目标，固定真实隔离、持久性、数据和负载。 | 数据/权限校验、业务流程、回退或资源目标任一未通过，保留现役服务；实际迁移、切换和发布另行授权。 |

**签收单（每个发布候选填写一份）：**

| 签收项 | 填写方式与拒收条件 |
| --- | --- |
| 范围与候选 | 填 MO SHA、配置/模式清单及摘要、mors 提交、各平台普通制品摘要、tester/驱动版本。不同平台分别测试所交付的制品；调试或故障注入构建须能追溯到同一源码并补普通制品复验。 |
| SQL 证据 | 附原始全套 `summary.json`、`domains.json`、`files.json`、`inventory.json` 和真实退出码；核对原文件与资源、每域输入、测试器和产物身份。附每个官方忽略/无可执行语句/孤立预期的来源与处置；所涉能力另验。隔离补跑用于定位，正式全套仍须通过。 |
| 能力证据 | 填源码/文档/工具/用例未映射项数，范围内行为总数、各状态计数及证据失效数；逐行链接本候选专项与非 SQL 演练。要求清单非空、未映射和失效均为零、`Verified` 数等于总数；未知配置、缺环境或任何非 Verified 状态阻止全量签收。 |
| 回归与签字 | 附 `make check`、风险专项和强制 CI 状态；列出相对上一候选丢失的已验证项及复验。实施负责人交证据，验收负责人复核形成日期、版本和逐门结论。任一必验项未通过或缺有效复核，登记负责人和恢复条件，只报告已通过子范围。业务替换另签。 |

已有 MO 4.2.9 同机三轮测量属于 `b6469bde`，报告包含失败轮及显示隔离与执行隔离的差异。复用这些数据定位问题；在新候选上用双连接验证实际隔离，再做同语义比较。每次交付先写清“哪个版本、哪些行为、用什么证据通过”，再决定能否扩大兼容声明。
