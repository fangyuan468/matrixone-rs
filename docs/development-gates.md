# matrixone-rs 开发门禁执行手册

**日常改动从第 1 节开始；要修门禁本身，从第 5 节第一项开始。** 改动对象是 `matrixone-rs`（服务程序为 `mors`）。SQL 对齐的依据是固定版本 MatrixOne（MO）的原始用例、预期结果与官方测试器；Rust/Go 测试用来定位实现问题、保护共同机制。

| 要回答的问题 | 执行入口 | 结论范围 |
| --- | --- | --- |
| 改动能否集成？ | 第 1、2 节按修改范围选反例、相邻用法和专项 | 本候选的开发门禁 |
| 具体 MO 行为是否对齐？ | 第 3 节：冻结 `mors`，逐文件回放，第 4 节判读 | 同一候选、配置、文件内实际比对的行为 |
| 怎样补齐门禁？ | 第 5 节：修编排器、恢复 CI、补 RESTORE 触发、扩大架构检查 | 各项独立验收，进度见第 5 节 |
| 能否替换现役 MO？ | 第 6 节：同机正式对照、隔离空库业务验收、迁移与回退 | 按[兼容矩阵的最终替代判定](compatibility.md#最终替代判定)单独放行 |

## C-08 多 lane 证据门禁

C-08 的永久汇总逻辑位于 `scripts/c08_multilane_summarize.py`，反例回归位于 `scripts/test_c08_multilane_summarize.py`。从干净 checkout 运行同一门禁使用以下命令。

```bash
python3 scripts/c08_multilane_summarize.py --root target/c08-multilane-audit
python3 -m unittest scripts/test_c08_multilane_summarize.py
```

正式汇总输入只允许四个配置各 5 次的 40 组精确编号文件。允许的文件模式为 `scenarios-{default,1,2,4}-r{1..5}.{log,exit}` 和 `fairness-{default,1,2,4}-r{1..5}.{log,exit}`。target 根目录可以保留 wrapper、verification、RSS helper 和辅助日志，旧 scenarios/fairness 无编号文件、首轮失败和 retry 文件必须放在 `target/c08-multilane-audit/history/`，不会作为正式输入。

汇总失败条件包括缺少或非零退出码、正式输入缺失、记录缺失、重复或未知 label、字段缺失或值错误、结果 rows 与 metric 不一致、五次结果或元数据哈希不一致、配置与文件名不一致、effective worker 与 host 和请求上限不一致、fairness 日志不是固定 fixture 下的 simultaneous launch、launch/entered 事件序号缺失、重复或未知、summary 与 query 的 order 和 index 0 时间未绑定、非零 active permit 或 Budget、非零 spill、非空专用目录、取消或预算失败时间顺序错误、错误码不匹配、生产并行边界字段改变，以及 fairness query 与同并发 summary 的配置不一致。

C-08 审计至少需要 2 个 host CPU。配置 1 仍在至少 2 个 host CPU 上验证 1 worker 的串行 fallback。单核主机上的测试会失败并提示 host CPU 要求，不能成功退出而产生空证据。该证据只覆盖固定合成 fixture、default/1/2/4 配置、2/4 并发和每项 5 次重复，用于核对 simultaneous launch、并发取消、资源归还和 cancel-and-drain，不定义通用 scheduler fairness、FIFO 阈值或性能收益。

## 1. 开工与预检

在本次任务的独立工作树内运行以下命令。遵守 [AGENTS.md](../AGENTS.md) 的工作树与授权规则。以下代码块按 Bash 编写；在工作树根目录启动一次 `bash`，同一节的命令使用同一会话。macOS 如已通过 Homebrew 安装 Python 3.14，可先执行 `export PATH="$(brew --prefix python@3.14)/libexec/bin:$PATH"`。任何检查失败都先处理首个错误。

```bash
set -euo pipefail
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR
cd "$(git rev-parse --show-toplevel)"
git status --short --branch
git worktree list
go version
rustc --version
cargo --version
python3 -c 'import sys,tomllib,hashlib; assert sys.version_info >= (3,11) and hasattr(hashlib,"file_digest"); print(sys.version)'
cc --version
c++ --version
make --version
df -h .
```

核对工作树与任务分支、附近已有改动、Go 1.25.7（CI 版本）、Rust [锁定工具链](../rust-toolchain.toml)、Python 3.11+ 及 RocksDB 构建所需的 libclang。`make` 调用 PATH 上的 `python3`；若 macOS 命中旧系统 Python，先将本机已安装的新版 `python3` 目录置于 PATH 首位并重跑预检。冷编译、测试与多个 feature 的中间产物仍然很大。合并内核集成测试后，这次 Linux 容器里的 `/cargo-target` 约 17GiB，其中 debug 约 14GiB。按实际占用预留空间，短缺时换有空间的隔离环境。保留在用产物和证据。

开工前写清三件事：**对外行为**（客户端看到什么，权威依据在哪里）、**负责模块**（调用方与共享实现在哪里）、**完成证据**（哪条反例先失败，哪项集成和官方用例应通过）。职责、公开契约、事务或持久化规则有变化，先更新架构决策记录（ADR）。Go 管协议、会话、认证、权限和入口；唯一 cgo 边界是 `internal/kernel`。Rust 管 SQL、事务与存储；唯一 C ABI 导出是 `crates/bridge`。按[架构](architecture.md)、[代码布局](code-layout.md)和[原生接口契约](native-api.md)定位 owner，在共同机制修复；未实现行为给出明确错误。

## 2. 选择本次开发门禁

**正式替换 MO 前，只有用户明确指定才跑全量。** 日常开发、独立验收和提交合并都按本次修改的影响范围选测试。正式替换后也按风险防回退，共享机制影响全库或无法界定影响时再跑全量。正式替代结论仍按第 6 节单独验收。

先用最小输入复现，再按共享实现的实际调用方选取正常、失败及边界场景。记录受测版本、命中条数、退出码和未覆盖项。复用输入、依赖和行为均未改变的证据。返修仅补原反例和受影响项，遇到回归沿共同原因扩大范围。已失败的相关检查须查明原因并复验。过滤器命中零条不算通过。

| 变更面 | 定向验证 | 需要补的证据 |
| --- | --- | --- |
| SQL、类型、元数据、事务隔离 | 选对应 Rust 测试，以真实客户端核对普通查询、SQL PREPARE 和二进制预处理的值、类型、错误及失败阶段 | 涉及可见性时用双会话。写入须回读并检查失败原子性与回滚。MO 行为有变时只补相关原例 |
| 网关、认证、权限、ABI | 真实客户端验证允许与拒绝，选相关 Go 测试加 `-race` | ABI 改动核对 C 头、Rust 导出、Go 绑定及产物摘要，测生命周期、并发和版本混用 |
| 存储、索引、快照、恢复 | 按受影响格式、写入与恢复路径验证故障注入、回滚、重开及强杀 | 影响 RESTORE 或共享提交、发布阶段时加下方恢复专项，核对实际执行和跳过项 |
| 仅改文档，含代码验收后补文档 | 原作者核对链接、命令和引用事实 | 无需 CJ 复审或构建数据库，保留已有代码验收结论 |
| 结构拆分、工具脚本 | 对照调用方、函数搬移和依赖，运行对应测试及脚本单测 | 涉及跨模块搬移时查依赖环和等价性。新增能力或增删代码文件运行 `make inventory`，审阅清单 |

实际变更同步 [CHANGELOG](../CHANGELOG.md)，兼容变化同步[能力矩阵](compatibility.md)。常规 push 和 PR 由[现有 CI](../.github/workflows/ci.yml)检查显式模块依赖、清单脚本及 Rust 格式，纯 Markdown 变更跳过。行为测试按上表在任务树完成。CI 轻量检查不能代替本单验收。

### 按需运行全量

[根 Makefile](../Makefile) 保留完整检查入口。Linux 使用下列命令，远端仅通过手动触发 `local-kernel-contracts` 运行。

```bash
make check
```

依次检查代码清单和 Python 测试、Rust 格式和 clippy（警告作为错误）、带 `restore-crash-test` 的 bridge 编译、workspace 测试、release 桥接构建、Go 客户端/原生/进程恢复测试（含 `-race`）、`go vet` 和 `mors version`。`make check` 的这次 release 构建关闭单线程 LTO（`CARGO_PROFILE_RELEASE_LTO=false`、`CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`）。单独的 `make build` 不带这些变量，仍按 `Cargo.toml` 的 `[profile.release]` 做 `lto = "thin"` 和 `codegen-units = 1`。两条路径都把 `libmors_bridge.a` 固定到 `target/release/libmors_bridge.a`；设置了 `CARGO_TARGET_DIR` 时，`scripts/stage_bridge_archive.py` 在链接 Go 之前把该路径指到真实产物。检查日志中定向测试名、运行条数与 skip；过滤器命中零条时补选正确目标。Go 链接依赖 Rust 静态库，保留 Makefile 的库与头文件摘要绑定，避免旧缓存造成假通过。

macOS 上按需执行完整检查时使用下列命令。

```bash
make check-docker
```

该目标使用 `deploy/Dockerfile.check` 的锁定工具链，按宿主机绝对路径挂载当前源码和 Git 元数据（链接工作树的 `.git` 文件指向仓库外的目录），并把 `CARGO_TARGET_DIR`、`CARGO_HOME`、`GOCACHE`、`GOMODCACHE` 放在可复用的 Docker 命名卷上。测试临时文件在容器 `/tmp`。容器内的 Rust 链接使用 `lld`（`RUSTFLAGS=-C link-arg=-fuse-ld=lld`），避免在 8GiB 虚拟机里用 GNU ld 同时链接 bridge 测试和合并后的内核集成测试时被杀掉。宿主机若设置了 `http_proxy` / `https_proxy`，构建镜像和容器内拉依赖会沿用它，并把 `127.0.0.1` 改写为 `host.docker.internal`。`NO_PROXY` 仍包含 `localhost`、`127.0.0.1` 和 `::1`，本地对象存储测试不会再被代理带走。Linux 全量检查由 `make check` 执行。

**核对测试的依据。** 计数以父测试和独立用例为准。用 libtest 的 --list --ignored 区分子进程夹具、手工正确性测试和性能采样。故障注入入口依赖父进程准备的临时目录，应运行父测试。不可把全部 ignored 直接当作可单独运行的测试集。SQL 兼容用例优先复用已有的固定版本记录。返回值、错误码、SQLSTATE 或失败后的事务状态缺少依据时，再在固定 MO 上定向核实。

### S-01 结构拆分的额外门禁

`scripts/code_inventory.py` 的顶层依赖检查不能证明嵌套模块和函数级调用图无环。每个 S-01 子任务必须在独立证据目录保存基线 SHA、原始输入、项级搬移清单、跨模块引用清单、Tarjan SCC 结果、依赖 DAG 和逐段等价性结果。发现互递归时，应把相互依赖的项放在同一子模块，或保留明确的薄门面边，不得凭文件名或行号假设职责已经独立。

结构重构按受影响模块核对定向测试、格式与 Clippy、结构等价与依赖图。清单变化时运行 `make inventory` 和对应脚本单测。任何一次编译、测试或脚本失败都要在最终回执中列出真实退出码，后续重跑不能覆盖首次失败证据。

### 恢复专项

涉及 RESTORE 或共享提交、发布阶段时，在独立 Linux 环境依次运行下列命令。

```bash
make restore-wire-crash
make build
```

检查 `TestRocksRestoreWireCrash` 的 table、database、account、cluster、dropped_account、replaced_account、membership 七种范围与 `after_object_sync`/`after_stage_replace`/`before_commit`/`after_commit` 四个阶段共 28 个子测试实际运行并通过。普通 `check` 只编译该插桩路径。这 28 项需要专用插桩库和 `MORS_RUN_RESTORE_CRASH=1`。[测试入口](../internal/gateway/rocks_restore_crash_test.go)由 Make 目标启用。普通、插桩和实验构建会使用同名 `target/release/libmors_bridge.a`；请用各自独立工作树和产物目录，或串行执行。无论专项成功或中途失败，在同一目录再次使用普通 bridge 或冻结候选前，都先成功执行普通 `make build`。

## 3. 用 MO 原始文件验一个候选

默认不构建或启动 MO，不回放整套原例。优先复用同条件的固定源文件、预期、测试器和修前报告。需要新证据时，只选受影响的原例与边界输入。以下示例选择 `set/set_transaction.sql`，演示**一个文件**的完整过程。该文件验证 `SET TRANSACTION` 语法，事务隔离效果需另测。实际开发时替换为受影响的 `.sql` 或 `.test`，同时核对同名 `.result`。每次运行均使用新 label。

**准备输入。** `MO_SOURCE` 指向已有的固定 MO checkout；示例默认取主工作树旁边的 `matrixone`，可提前设置绝对路径覆盖。只读使用 MO 源码；若版本或输入有变动，另备干净的固定 checkout。官方用例和资源保持原样。

```bash
set -euo pipefail
PRIMARY=$(git worktree list --porcelain | sed -n '1s/^worktree //p')
MO_SOURCE=${MO_SOURCE:-"$(dirname "$PRIMARY")/matrixone"}
PIN=$(python3 -c 'import tomllib; print(tomllib.load(open("upstream/matrixone.toml","rb"))["commit"])')
test "$(git -C "$MO_SOURCE" rev-parse HEAD)" = "$PIN"
INPUT_STATUS=$(git -C "$MO_SOURCE" status --porcelain --untracked-files=all -- test/distributed/cases test/distributed/resources)
test -z "$INPUT_STATUS"
SCOPE=set/set_transaction.sql
CASES="$MO_SOURCE/test/distributed/cases"
test -f "$CASES/$SCOPE"
test -f "$CASES/${SCOPE%.*}.result"
test -d "$MO_SOURCE/test/distributed/resources"
java -version
mvn --version
```

**冻结一次。** 已有相同输入和工具版本的可用产物时跳过相应构建。首次准备使用普通构建和独立的 `target/mo-tester`（Java 17+、Maven、Git，首次准备需要获取固定版本依赖）。`make mo-tester` 编译固定官方 tester，应用[严格元数据宽度补丁](../upstream/mo-tester-metadata.patch)和[内置库清理补丁](../upstream/mo-tester-builtin-cleanup.patch)，并运行两项自检。清理补丁保护测试器自动清理所用的内置库；原 SQL 脚本内的语句仍发给服务端。保留这一口径；发现差异时保留原 `.result` 和比较器。

```bash
make mo-tester
make build
mkdir -p target/mo-regression
RUN=$(mktemp -d "$PWD/target/mo-regression/candidate-XXXXXXXX")
BIN="$RUN/mors"
cp bin/mors "$BIN"
chmod a-w "$BIN"
git rev-parse HEAD > "$RUN/revision.txt"
git status --porcelain > "$RUN/worktree-status.txt"
python3 -c 'import sys,hashlib; print(hashlib.file_digest(open(sys.argv[1],"rb"),"sha256").hexdigest())' "$BIN" > "$RUN/binary.sha256"
```

**逐文件回放。** 在同一会话用同一份 `$BIN`；每新增或重跑一个文件，换 `SCOPE`、用新的 `LABEL` 后执行下块。代码把实际退出码写入证据目录，方便非零时继续判读。runner 将 case/resource 复制到临时目录，启动新的 `127.0.0.1:0` 服务、临时数据目录和 tester；无需现有 MO 服务或端口 6001。

```bash
LABEL="$(basename "$RUN")-$(python3 -c 'import uuid; print(uuid.uuid4().hex[:12])')"
RC=0
python3 scripts/mo_regression.py --mo-source "$MO_SOURCE" --binary "$BIN" \
  --scope "$SCOPE" --label "$LABEL" --transaction-isolation REPEATABLE-READ \
  --timeout 180 > "$RUN/$LABEL.log" 2>&1 || RC=$?
printf '%s\n' "$RC" > "$RUN/$LABEL.exit"
OUT="target/mo-regression/$LABEL"
printf 'scope=%s exit=%s log=%s evidence=%s\n' "$SCOPE" "$RC" "$RUN/$LABEL.log" "$OUT"
if test -f "$OUT/summary.json"; then python3 -m json.tool "$OUT/summary.json"; else cat "$RUN/$LABEL.log"; fi
```

默认 `fixture` 用户、`REPEATABLE-READ`。按原用例约定选择 `--transaction-isolation READ-COMMITTED`、`--fixture-user root` 或 `dump`；单文件确需原例会话凭证时用 `--fixture-password-from-session`，确需本地资源上传时在临时服务用 `--allow-local-infile`。正式全套在 `SYSTEM_SESSION_FIXTURES` 明列需要合成系统身份的领域，要求每域选定身份有唯一的显式原例凭证并使用新隔离实例。该映射只用于测试器的系统会话；原例创建、恢复并登录的租户由实际 SQL 验证。记录配置、改变理由和脱敏报告。用 `python3 scripts/mo_regression.py --help` 查看参数。

## 4. 判读证据与停点

1. **先验身份和覆盖。** 检查退出码及 `summary.json`：`binary_sha256` 对上 `$RUN/binary.sha256`；`mo_revision` 对上基线；保留 `tester_revision`、`tester_diff_sha256`、`tester_classes_and_jars_sha256`、`case_result_sha256`、`scope`、用户、隔离级别与 label。逐文件核对 `files` 和计划文件，记录实际比较数 `success + failed`，分别列出 `ignored`、`abnormal`、`unreported_files`、`unexecuted_files`。不同二进制、配置或测试器口径分开报告。
2. **通过。** 要求退出 0、`status=passed`，预定验证的文件和目标行为确实参加比较；无失败、异常、超时、漏报或基础设施错误。上游忽略块单列并扣除；若目标语句被忽略，它仍未验证。非空统计和一次文件通过仅覆盖记录中的语义与配置。
3. **出现差异。** 对照 `first-mismatches.json`、`error.txt` 与原 `.result`，找到第一个偏差的 SQL、预期和实际值，再查 `tester.log`、`server.log`。区分产品语义（值、字段元数据、错误、可见性）和环境问题（服务启动、fixture、清理、超时、结果解析）。后续连锁错误从首差定位；混合失败保留两类证据。先在相同配置的隔离固定 MO 上确认不明确的边界，再给 `matrixone-rs` 的共同机制加最小反例和近邻正例。若 MO 原始库缺该边界，保留参考版本、实际结果及本地用例。
4. **阻塞或未执行。** 没有摘要时读 `$RUN/$LABEL.log`；有摘要但无实质比较、缺 `.result`、漏文件、工具未启动、进程超时或连接失败时，记录首个阻塞和恢复条件。修正输入或环境后用新 label 重跑；只有代码或证据变化才重试。保留旧日志。产品修复后按影响范围补验。声明某一版本的原例成绩时，列明实际受测二进制和文件，不把旧版成绩归给新版本。
5. **登记结论。** 向[兼容矩阵](compatibility.md)按具体行为填写 Planned / Implemented / Verified / Gap / Unverified。附候选 SHA、二进制摘要、配置、计划文件/实跑文件、语句成功/失败/忽略/异常计数、阻塞/未执行文件、首差和证据目录。合入或回收工作树前，把需长期引用的脱敏摘要与日志保存在项目约定的证据位置。历史调查见 [MO 回归记录](mo-regression.md)。

## 5. 门禁整改顺序

第 1、4 项已接入。第 2 项已区分日常与手动全量，第 3 项仍按影响范围手工执行。缺口按 `b6469bd`（2026-12-08）记录，开始每项前复查现状。

| 顺序 | 已观察到的缺口 | 实施与完成条件 |
| --- | --- | --- |
| 1. 修 MO 全套与隔离重跑编排（已修复） | [suite](../scripts/mo_regression_suite.py) 和 [isolate](../scripts/mo_regression_isolate.py) 构造的参数缺 `transaction_isolation`，非空领域在发 SQL 前阻塞；空目录因 `all([])` 返回 `passed` 和退出 0。 | 两个入口共用[单跑参数](../scripts/mo_regression.py)；suite 检查清单、输入摘要、完整报告和实际 SQL 比对数，逐文件保留差异、上游忽略、阻塞和未执行。isolate 继承冻结二进制及隔离级别，续跑核对已保存记录与子报告。验收命令和实测结果见下方。 |
| 2. 按范围运行 CI | [现行工作流](../.github/workflows/ci.yml)的 push 和 PR 只运行轻量检查，手动触发才跑 Linux 全量。历史运行 `47801851373` 曾因计费限制未启动。 | 核对事件、受测 SHA、实际步骤与终态。托管平台未运行时只报告本地证据。 |
| 3. RESTORE 专项 | `make check` 只编译插桩路径，不能证明强杀恢复。 | 按第 2 节对受影响的恢复路径运行 `make restore-wire-crash`，保存 28 个子测试的结果，检查无跳过并恢复普通产物。 |
| 4. 扩大架构检查覆盖（已接入） | [清单脚本](../scripts/code_inventory.py)按 Rust 模块声明、路径和导入归属检查内核的显式依赖与直接 ABI 引用。除顶层外还检查 `engine`、`execute`、`execute/compile`、`execute/physical`、`rocks`、`snapshots`、`sql`、`storage`、`storage/column_engine` 和 `write`。 | [清单测试](../scripts/test_code_inventory.py)通过真实脚本入口检查嵌套合法结构、循环依赖及 ABI 违规，覆盖分组导入、别名和 `#[path]`。失败须报出路径并返回非零。宏生成、方法分派及执行时递归仍须结合调用图和测试核对。 |

**第 1 项的首个反例可以直接跑。** 以下检查只把 suite 的产物根目录指向临时目录，用空的 case 树调用真实 `suite()`；占位二进制不会被执行。修前会看到零文件的 `passed` 和断言失败。修后应拒绝空清单并给出可定位的原因。这个反例只检验空清单判定。

```bash
PYTHONPATH=scripts python3 - <<'PY'
from argparse import Namespace
from pathlib import Path
from tempfile import TemporaryDirectory
import mo_regression_suite as runner

with TemporaryDirectory() as tmp:
    root = Path(tmp).resolve()
    runner.ROOT = root
    (root / 'bin').mkdir()
    (root / 'bin/mors').touch()
    (root / 'mo/test/distributed/cases').mkdir(parents=True)
    rc = runner.suite(Namespace(label='empty', mo_source=root / 'mo',
                                tester_source=root / 'tester', jobs=1, timeout=5))
    assert rc != 0, '空清单被判为通过'
PY
```

**验证第 1 项。** 先执行 `python3 -m unittest discover -s scripts -p 'test_mo_regression*.py'`；再按第 3 节准备输入，在独立工作树执行 `make mo-regression-suite MO_SOURCE="$MO_SOURCE" LABEL="$LABEL"`（为全套另取新 label）。核对 `inventory.json`、`domains.json`、`files.json` 和 `summary.json`。套件非零时，分别追踪 SQL 差异、超时、漏报和工具错误。

有 `abnormal` 文件时执行 `python3 scripts/mo_regression_isolate.py --mo-source "$MO_SOURCE" --suite-label "$LABEL" --label "${LABEL}-isolate"`，核对重跑清单、摘要与冻结二进制。隔离重跑退出 0 表示选中的文件都完成比较；SQL 差异保存在 `records.json`。空选择、超时、漏报、文件仍有异常或基础设施错误返回非零。旧版隔离目录若缺少隔离级别，用新 label 重跑并保留旧报告。套件中未获得报告的文件需另按第 3 节重跑；隔离入口只选择已有报告且 `abnormal > 0` 的文件。

2026-12-09 本机证据（`target/mo-regression/`）：`gates-set-20261209103307` 的 `set/set_transaction.sql` 完成 4/4 比较。`gates-suite-20261209103323` 的 72 个领域均有编排记录，逐文件清单覆盖 1,009 份：实际比对 44,997 条，匹配 30,941 条、差异 14,056 条；套件退出 1。`dml` 和 `function` 达到 90 秒上限，`metadata` 在清理时被拒绝。结果证明编排实际执行并保留阻塞和差异；完整 MO 兼容仍未通过。`gates-isolate-20261209104144` 为 276 份有异常报告的文件全部留下重跑记录；28 份通过、248 份失败，无超时或漏报，74 份仍缺完整比对，10 份含基础设施错误（可与文件状态重叠）。同 label 续跑复用记录并维持退出 1。`mixed.json` 保留原来 280 份未执行文件。

本机完整 `make check` 以 `RUST_TEST_THREADS=4 GOFLAGS=-p=1` 通过；默认并行 Go 测试曾在 `active-delayed-fin` 超过一秒，复验保留该断言。普通构建产物在 `gates-final-set-20261209120007` 以 `READ-COMMITTED` 回放同一原始文件，4/4 匹配。全套与隔离报告均指向其早先冻结的同一普通二进制。

第 4 项可用 `python3 -m unittest discover -s scripts -p 'test_code_inventory.py'` 跑反例，用 `python3 scripts/code_inventory.py > /dev/null` 校验实际树。

每项单独交付：保留修前反例、修后正反例、真实入口的一次运行和剩余限制。若外部账户权限阻塞第 2 项，记录负责人和恢复条件，继续做本地可独立验收的项目。以上步骤不授予修改共享设置、发布或切换现役服务的权限。

## 6. 从开发通过到替换放行

| 阶段 | 执行顺序与证据 | 停点 |
| --- | --- | --- |
| 正式对照 | 冻结同一候选镜像/二进制和 MO 4.2.9 镜像摘要。使用同机 Linux ARM64、各 2 vCPU / 4 GiB、独立空卷，固定隔离级别、持久性、索引、数据和并发。TPC-H SF1 先核验 22 条结果；OLTP 使用 10 表 × 100,000 行。宣称官方负载时分别走 mo-tpch 的 `run.sh`、mo-load 的 `start.sh` 并保留脚本版本及参数。三轮交替顺序（如 AB、BA、AB），逐轮给出耗时/吞吐、错误、延迟 p95/p99、资源及原始结果。 | 结果不一致、负载报错或配置不等价，先报告差异；性能结论限于相同且成功完成的负载。[既有比较](../README.md#与-matrixone-429-对比)供核对条件。 |
| 空库业务验收 | 按[容器入口](container-replacement.md)和[单机验收范围](roadmap.md#stage-e)准备获授权的隔离环境，以真实应用安装、初始化系统和租户、跑驱动/权限/事务及核心业务流程，记录预期、结果和日志。 | 端口、卷和数据独立；保留现役 MO。缺任何关键业务路径，结论限于已验的试用范围。 |
| 迁移与回退 | 先约定业务数据、服务目标和回退条件；获得单独授权后，在隔离副本演练迁移、核对数据与权限、并发与崩溃恢复、回退后读写及恢复时间。逐项对照[最终替代判定](compatibility.md#最终替代判定)。 | 必验项全部通过且负责人确认，才进入切换决策；未演练的能力保持未验证。 |
