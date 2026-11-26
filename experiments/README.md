# 可运行组件实验

2026-11-10，Apple M5 / macOS arm64 / 32 GiB，Go 1.25.7，Rust 1.97.1。
源代码在本仓库，代表性原始输出、源码 SHA-256 和环境保存在 [local-arm64.json](results/local-arm64.json)。
组件运行器仅使用临时合成数据，不连接 MO、不读业务数据。
下方表格与 local-arm64.json 是接入 SQL 服务前的历史组件测量；其中源码 hash 不宣称与当前实现相同。
新增 service_smoke.py 会启动临时 loopback SQL 服务，使用独立 mysql CLI 验证后关闭，结果在 target/service-smoke.json；一份已验证记录见 [service-arm64.json](results/service-arm64.json)。

```sh
make experiments MO_SOURCE=/path/to/matrixone
make check
```

两个命令顺序执行：Go 链接同一个 release 静态库，不能并行覆盖它。
`MO_SOURCE` 可省略，此时仅跳过 MO 依赖图调查。
默认结果在 `target/experiments/results.json`；数据文件测试结束后删除。
默认构建不启用实验：Rust `experiments` feature、Go `experiments` build tag 各自显式开启。
当前实验使用 RocksDB 进行事务和快照验证。SQLite 与 USearch 仍限实验。下方 redb 测量来自早期冻结构建。

## 1. 能否直接搬 MO Go 前端

[run.py](run.py) 在固定 MO SHA `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 运行
`go list -deps -e -json ./pkg/frontend`，解析真实导入图及错误，再计算到目标包的最短依赖路径。

**Confirmed：** 本机默认构建标签下共 1,295 个包，其中 288 个为 MO 包，包加载错误为零。
`frontend` 直接导入 `sql/parsers`、`sql/compile`、`txn/client`、`vm/engine/disttae`、`container/vector`。
整包迁移会保留 Go 内核依赖，需要抽取协议行为或接入独立协议库。
这是依赖可达性实验，不是 MO 编译、资源归因或完成 Go gateway 的证据。

## 2. Go/Rust 边界要多粗

代码：[Go 适配](../internal/kernel/experiments.go)、[测试与基准](../internal/kernel/experiments_test.go)、
[Rust ABI](../crates/bridge/src/experiments.rs)。同步借用 Go u64 数组，Rust 不持有 Go 指针。
输入已在内存中；只测 wrapping sum，不包含协议、SQL、结果流和磁盘。
每项 200 ms × 3 次，以下为中位数，包含当前适配的输出分配成本。

| 每次调用行数 | Go → C → Rust，ns/行 | Go 循环，ns/行 |
|---|---:|---:|
| 1 | 25.81 | 1.609 |
| 1,024 | 0.08484 | 0.2722 |
| 8,192 | 0.06831 | 0.2397 |

FFI 每次有 8 B / 1 次分配，Go 循环无分配。Rust release 与 Go 编译器的向量化策略不同，不能把此表当作数据库或语言整体速度排名。
**Confirmed：** 逐行跨 ABI 的成本不可忽略；保持批次调用有实测依据。尚未实现 Arrow 或 SQL streaming。

32 次取消均先读取 Rust `started` 标记，确认操作已在原生端运行，再请求取消：
取消到返回中位数 2 µs，最大 136 µs。检查间隔为 1,024 次循环迭代。
Go race 测试覆盖并发取消、重复关闭、关闭后拒绝执行，以及关闭活跃操作时先取消再等待释放。
这仅证明合成操作的协作取消和句柄生命周期，不证明 SQLite/USearch/SQL 算子均能按同样时限取消。

## 3. 本地事务是否要先自研 WAL

代码：[storage_lab.rs](../crates/kernel/src/bin/storage_lab.rs)。两个独立候选：

- [redb 4.5.0](https://github.com/cberner/redb)：纯 Rust COW B-tree，写事务显式 `Durability::Immediate`。
- [rusqlite 0.41.1](https://github.com/rusqlite/rusqlite) + bundled SQLite 3.54.1：C SQL 引擎参照，
  WAL、`synchronous=FULL`、`fullfsync=ON`、`checkpoint_fullfsync=ON`；不是自有 Rust SQL 内核。

两者配置 8 MiB 页缓存预算，不代表整个进程内存硬上限。
10,000 个账户各余额 10,000；每次转账同一事务内从账户 0 扣 1、向账户 1 加 1。
点查使用相同确定性键序列，并在单一读快照中复用查找对象/SQL prepared statement。
3 个独立临时库的中位数：

| 操作 | redb | SQLite WAL |
|---|---:|---:|
| 一次事务装载 10,000 行 | 9.994 ms | 5.942 ms |
| 200 次逐笔持久提交 | 820.189 ms | 839.271 ms |
| 20,000 次热缓存点查 | 3.620 ms | 6.316 ms |
| 读取并收集 10,000 行 | 0.254 ms | 0.880 ms |

这是组件 API 比较；SQL 编译/执行开销与 KV API 不等价，不据此宣布哪种数据库更快。
两者 fsync 的底层实现未做设备级等价认证，也未做断电测试，因此不据此作电源故障下的耐久性排名。

**Confirmed（有限范围）：** 两组件均通过显式回滚、读快照跨提交保持稳定、提交后新读可见。
每组件每个检查点 5 次：只完成扣款、两次更新均完成但尚未调用提交、提交已返回。
父进程等待 stdout flush 的检查点，再发送 SIGKILL，不运行析构/正常关闭。
重开逐项核对全部 10,000 个 id 和余额：前两种必须无转账，最后一种必须转账一次，共 30 次通过。
独立副本的前 32 字节覆盖为 `0xa5` 后，两组件均明确拒绝打开。

静止进程在完成 10,000 行扫描后，`ps` 两次采样相隔约 1 秒：
redb RSS 2.70 MiB，SQLite RSS 3.19 MiB；CPU 时间均无可分辨增量。
这不是完整服务、峰值 RSS、长期后台成本或与 MO 等价负载的对比；采样的 CPU 时间精度也不能证明绝对零 CPU。

**Refuted：** 本地崩溃恢复必须先自研 WAL。可用 WAL 或 COW 成熟组件作为起点。
**Unverified：** fsync 中途崩溃、掉电、短写/磁盘满、文件中部损坏、并发写冲突、长事务、备份升级、列式分析与完整 MO 隔离语义。

## 4. 向量索引、标量过滤与事务可见性

代码：[vector_lab.rs](../crates/kernel/src/bin/vector_lab.rs)。直接接入
[USearch 2.26.6](https://github.com/unum-cloud/USearch) Rust binding，底层为 C++。
MO 参考代码的 `pkg/vectorindex/hnsw/model.go` 也引用 USearch；这条路径优先复用成熟 native 资产，不预设重写 HNSW 的语言收益。

固定 seed 468，10,000 条 128 维 f32，独立均匀合成向量与 40 个 held-out query；平方 L2、top-10、
connectivity=16、expansion_add=128，单线程加入与查询。每个配置完整重建 3 次。
精确基线用 f64 距离计算、全排序，保留确定性 id 顺序；不是优化后的 SIMD 精确扫描上限。
租户为 `id % tenants`，过滤回调不连接网络。下表是 3 次运行相应统计量的中位数。

| expansion_search | 保留比例 | 原生过滤 recall@10 | 全局 top-10 后过滤 recall@10 | 精确扫描 p50 | 过滤 HNSW p50 |
|---:|---:|---:|---:|---:|---:|
| 64 | 100% | 70.00% | 70.00% | 524.875 µs | 81.042 µs |
| 256 | 100% | 95.00% | 95.00% | 552.500 µs | 287.000 µs |
| 64 | 10% | 99.75% | 8.75% | 60.833 µs | 367.250 µs |
| 256 | 10% | 100.00% | 10.50% | 111.333 µs | 804.083 µs |
| 64 | 1% | 100.00% | 2.00% | 13.958 µs | 1,242.958 µs |
| 256 | 1% | 100.00% | 2.25% | 16.708 µs | 1,598.792 µs |

无过滤的 expansion=64 未达到本实验 95% 召回目标，结果中显式记录 `recall_target_met=false`；不能用这组低召回延迟宣称满足目标的提速。
带过滤 HNSW 每次返回 10 条且无跨租户结果，全局 top-10 后过滤在 10%/1% 场景均出现 0 条。
索引 `memory_usage()` 报告 16,859,072 B，保存文件 6,604,040 B；前者为组件估算，不是进程 RSS，也不包含本实验额外保留的 ground-truth 数据。
两参数组均通过保存重载后结果一致、删除后排除、重插后可检索、维度不符拒绝。

历史组合实验使用 redb 读快照和 32 个一维向量，ANN key 携带版本：

- 写事务更新向量、删除另一行，索引保留旧条目；提交前和提交后，旧快照均返回旧视图。
- 新快照返回新版本，排除已删除行与旧版本索引候选。
- 先放入索引但随后回滚的版本在未过滤搜索中可见，经过元数据快照谓词后被排除。

**Partially confirmed：** 版本候选与权威快照组合可行，不能直接以 ANN 中存在条目判定事务可见。
生产还必须处理索引落后时的新写入/精确增量补偿、持久化原子性、恢复重建、版本 GC、租户权限与并发 DDL。
本实验有意保留所有旧版本，没有实现这些协议。

**实现选择：** 向量从 P1 就参与存储/执行选型；按可见候选量比较精确扫描与过滤 ANN，召回预算可配置。
最终计划阈值需用实际 embedding、768/1536 等目标维度、更大数据和并发测量，不能把本次 1% 当作通用阈值。
本实验只有 L2/f32；cosine/IP、IVF、量化、MO SQL 和原生索引的中断/预算仍未验证。

## 验证与边界

本地 `make experiments MO_SOURCE=...`、`make check` 通过；前者覆盖 feature 开启时的 Clippy/单测及实际进程实验；这段历史运行时后者仅验证默认 ABI/零能力位，目前门禁已扩展为 SQL 服务与 ABI 1.1 子集能力。
`cargo tree --locked -e normal` 确认默认依赖仅两个本地 crate。
`actionlint 1.7.12` 与 50 处本地 Markdown 目标检查通过，原始结果中的源码 SHA-256 与该次历史运行代码一致，不要求与后续 SQL 实现相同。
默认库的 C 链接探针按预期报 `mors_lab_sum` 未定义，验证实验入口不进入默认构建。
Go `-race` 不检测 Rust/C++ 内存错误，未运行 native sanitizer 或长期泄漏压力测试。
CI 已增加组件实验与结果归档，远端运行未验证；此前 CI 启动失败原因仍未定位。

开发中 `cargo build --release --features experiments --workspace` 曾因 rusqlite 不支持直接 u64 参数/结果而失败，
已改为显式范围转换；扩展向量实验后的 `make experiments` 曾被 Clippy 未用 import 拦住，已移除并重新通过。
一次 patch 因格式化后的上下文不匹配未应用，读取当前文件后重新应用，未造成部分修改。
附加检查 `nm -g target/release/libmors_bridge.a` 因 Apple LLVM 无法读取 Rust LLVM 22 的部分 bitcode 失败，
因此改用上述 C 链接探针验证默认构建隔离；这不是数据库测试失败。

这些实验支持边界与组件选择，尚未接通 MySQL → Rust SQL → 向量/事务的服务路径，未完成 MO 差分或替代，
也没有证明完整 mo-rust 的 RAM/CPU 已优于 MO。

## 6. 实际 SQL 服务与独立客户端

先 `make build`，再 `python3 experiments/service_smoke.py`（需要 mysql CLI）。
独立临时目录/端口，合成身份；执行建表、插入、BEGIN/UPDATE/ROLLBACK、向量排序，退出释放服务。
2026-11-10 本机 mysql CLI 9.7.1 验证返回距离 0/5；3 秒空库服务静止样本 RSS 13,744 → 10,096 KiB，CPU time 未增长到 ps 采样精度。
这是空服务短样本，不是吞吐、工作集峰值、长时稳定性或与 MO 同功能资源比较，不据此宣称性能收益。
服务实现与正常测试门禁说明见 README 和 ADR 0003。

## 7. 使用密码摘要进行 MySQL 认证的最小实验

代码：[mysql-auth-probe](mysql-auth-probe/main.go) 和[长度边界探针](mysql-auth-probe/length_probe.go)；独立 Go 模块锁定 Vitess v0.22.4 与
go-sql-driver/mysql v1.10.1，仅使用监听在 loopback 随机端口的临时服务及合成身份。
执行 `cd experiments/mysql-auth-probe && go run -mod=readonly .`，也包含在 `make experiments`。
静态账号只保存 `mysql_native_password` 所需的双重 SHA-1 摘要，两个 `account:user` 身份分别完成
真实握手并返回身份，错误密码和不存在的身份被拒绝。使用驱动的 `NewConnector` 保留用户名中的冒号；
首次使用 DSN 格式化时，冒号被解释为凭据分隔符、握手失败，修正后通过。

直接使用 Vitess 静态认证器的真实网络握手发现：1 字节响应在
[`VerifyHashedMysqlNativePassword`](https://github.com/vitessio/vitess/blob/v0.22.4/go/mysql/auth_server.go#L299) 内发生越界 panic，
服务端捕获后关闭该连接；21 字节响应中前 20 字节有效时被接受。后者仍要求有效凭证，不能据此声称无凭证登录。
`go run -mod=readonly . --characterize-static` 可重现这两个行为，会预期输出服务端 panic 日志。
默认实验在 `HashStorage` 入口先校验响应必须为 20 字节：真实握手中 0、1、19、21、255 字节均返回
1045，20 字节有效响应成功，之后正常登录仍成功；`go run -race -mod=readonly .` 通过。
第一次加入 0 字节探针时没有继续回应认证切换包，命令返回 1；补上切换响应后通过。
此长度检查只是实验，生产凭证存储还须验证摘要格式、空密码、并发变更和认证/身份绑定。

**Partially confirmed：** Vitess 的认证接口能覆盖此样例的摘要认证；它不证明 MO 账号/权限语义、持久
账号目录、用户撤销、TLS、预处理及结果元数据兼容，也不证明服务资源更低。探针二进制为 16,500,674 字节，
这是初版探针的结果；加入长度验证后重建为 16,592,258 字节。依赖图含 299 个 Go 包；它不是完整服务，不能与现有二进制直接比较资源。正式切换协议库前必须在真实 gateway
验证现有连接、结果、取消、并发和资源边界；当前生产使用 go-mysql v1.16.0。密码协议行为源代码参见锁定版本的
[`go/mysql/auth_server.go`](https://github.com/vitessio/vitess/blob/v0.22.4/go/mysql/auth_server.go)；
本实验未将 Vitess 添加为生产依赖。

2026-11-11 补充[预处理长参数](mysql-auth-probe/long_data_probe.go)和[声明长度分配](mysql-auth-probe/allocation_probe.go)实验：真实驱动发送 3 个 64 KiB 长参数分片后，Vitess 执行回调一次收到 192 KiB；只发送声明 8 MiB 的包头时，尽管 socket 实际读取限制为 128 KiB，进程堆仍至少增长 4 MiB。两者表明单包读取限制不能约束跨命令缓冲或协议库预分配；此实验不是完整服务的 CPU/RSS 比较。现有 go-mysql 存在同类源码路径，正式网关已校验包头和单语句长参数累计；不同于完整进程内存上限，见 [ADR 0017](../docs/adr/0017-mysql-packet-budget.md)。

## 8. 账号目录启动内存实验

实验入口为 [account-open-lab](../crates/kernel/src/bin/account_open_lab.rs)，直接在**新建**临时目录写入合成 v8 目录，启动时要求合成数据标记；不得对真实数据库使用。`make experiments` 对 1000 个账号做功能 smoke。锁定依赖的独立 release 构建在 macOS arm64 上，按 10 万及 100 万条合成账号分别对同一热缓存文件交替运行旧/新版本各三次；记录 `/usr/bin/time -l` 的峰值 RSS 和 `Engine::open` 耗时。[完整数据与构建摘要](results/2026-11-11-account-open-macos-arm64.json)。

100 万账号的峰值 RSS 中位数从 52,477,952 降到 15,155,200 字节，打开时间中位数从 947 增至 1286 ms；实验文件逻辑大小在交替打开时保持 269,488,128 字节。10 万账号分别为 16,449,536 → 14,336,000 字节、92 → 131 ms。结果不代表其他账号分布、冷缓存、整个进程的严格内存上限或与 MO 的同负载比较。临时表可能需要额外空间和写入；磁盘满和断电未验证。采用和取舍见 [ADR 0016](../docs/adr/0016-internal-account-directory.md)。

在 macOS 从当前代码复现单版本测量（`seed` 的目录必须不存在）：

```sh
cargo build --release --locked -p mors-kernel --features experiments --bin account-open-lab
lab_dir=$(mktemp -d)
target/release/account-open-lab seed "$lab_dir/accounts" 1000000
/usr/bin/time -l target/release/account-open-lab open "$lab_dir/accounts"
```

对比基线时，从 `7cba882` 用 `git archive` 导出普通源代码目录，把相同实验入口和 `[[bin]]` 声明复制进去并使用相同 `Cargo.lock` 构建；旧、新构建使用独立 `--target-dir`，以免两个同名可执行文件被 Cargo 共用输出路径覆盖。用旧版播种后交替打开同一合成数据；本实验未创建 git worktree。构建哈希和具体样本以结果文件为准。

## 9. 初始管理员显式角色与权限边界

使用 [AdminRoleProbe.java](../scripts/AdminRoleProbe.java) 及 [admin_role_probe.py](../scripts/admin_role_probe.py)，复用已有隔离服务/容器生命周期；不挂载真实数据，不连接或修改现有 MO 容器。实验创建合成账号，使用官方测试器锁定的 Connector/J 比较默认角色、`accountadmin`、`public`、大写身份和错误凭据，并尝试 `SELECT 1` 与建库。2026-11-11 在 MO 4.2.8 镜像与 mors 实测，完整结果及镜像/代码/驱动摘要见[记录](results/2026-11-11-admin-role-macos-arm64.json)；参考镜像与固定源码是否同版 **Unverified**。

两端均允许初始管理员默认及显式 `accountadmin`，拒绝未知角色/用户和错误密码。参考镜像允许 `public` 登录和常量查询但拒绝建库；mors 尚无低权限会话，因此拒绝该登录，不能把它当作一致。镜像拒绝大写账号名，而 mors 沿用已有的小写账号查找，两者差异也未解决。详情、源码依据和原始回归见 [ADR 0022](../docs/adr/0022-explicit-account-admin-role.md)；此探针不替代官方用例。

已安装本地参考镜像及 `make mo-tester` 后可复现：

```sh
make build
python3 scripts/admin_role_probe.py --mo-source /path/to/matrixone --reference-image matrixorigin/matrixone:4.2.8 --output target/admin-role-probe-new
```

## 10. 普通用户与动态撤权

[role_probe.py](../scripts/role_probe.py) 使用临时无挂载 MO 4.2.8 容器、临时 mors 和官方测试器 JDBC 驱动，验证默认/显式角色、建库权限、表读取及撤权；还用 Python 内存 SQLite 检查缓存语句是否重新调用编译期 authorizer。逐步数据、未执行项和摘要见[记录](results/2026-11-11-default-role-macos-arm64.json)。MO 镜像与固定源码是否同版 **Unverified**，实验是原始 case 的补充。

隔离 MO 对同一连接的表查询及已准备语句即时执行撤权；SQLite 3.53.3 在语句缓存命中、外部策略改变后未再次调用 authorizer。mors 目前只实现建库权限的事务内检查，其他表授权、用户删除及角色成员关系仍不支持。复现及取舍见 [ADR 0025](../docs/adr/0025-default-role-login.md)。
