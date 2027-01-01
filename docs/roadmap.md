# 开发路线与验收

[系统架构](architecture.md)解释当前实现。本页决定开发顺序和验收条件。[开发门禁](development-gates.md)提供可执行步骤。[兼容矩阵](compatibility.md)记录已经验证的能力。计划不代表交付。

## 阶段接续

**当前停在 E-14.13，独立验收未通过，未合入。** 最近通过的是 E-14.12（`84dbe279`）。按[恢复现场](../DEVELOPMENT.md#恢复现场)核对最新指令与原任务树。以下是接续顺序，已叫停的工作须明确恢复。

1. **先消除建表失败后的目录不一致。** 原树 `.claude/worktrees/e14-catalog-shared-lock`，基点 `7bc4fa83`，受测树 `a4a92c42`，详见[实测差异](compatibility.md#e14-catalog-blocked)。续原实施者，先对照固定 MO 核验 `current_role_id()`、角色切换、撤权和表归属。保留同库排他与删库保护。回到原版应用验证一次建表只产生一张表和一条匹配的登记，核对重复请求、失败后的实际状态和重启回读。
2. **独立追查重启后租约丢失。** 对齐数据库时钟、心跳更新、锁等待和资源时间线。用原配置重启，再从页面回读同一工作区、知识库、表和作业，核对实际执行响应。健康检查成功不足以放行。
3. **回到固定版能力清点。** 从下方未验领域及[能力矩阵](compatibility.md)选择共同缺口，按[选题与投入](../DEVELOPMENT.md#选题与投入)决定下一项。正式替代仍未放行。

原任务的验收与失败记录在主仓同级 `matrixone-rs-evidence/e14-catalog-shared-lock-review/acceptance.md`。仅凭工作树的自测报告不能恢复最终结论。

### 最近已验收范围

- [窗口 SUM 累加与溢出](compatibility.md#sum-checks-31a41dd6)已通过三入口和强制溢写复验。整数与浮点溢出返回数值越界错误，原预处理句柄可继续使用。固定窗口原例保留 304 条既有差异。

- [临时表与保存点生命周期](compatibility.md#temp-savepoint-ff95c098)已通过连接池、跨连接删库和回滚复验。删除最后一张临时表并提交后，连接可以继续建立保存点。

- [多窗口 FIRST_VALUE 求值](compatibility.md#first-value-a61d928c)已通过三入口复验。首行出错仍报告错误，其他行不再提前计算。

- [预处理会话命令准入](compatibility.md#prepared-scope-80a2f96c)在基线 `80a2f96c` 上完成独立验收。命名和二进制准备均拒绝切库及删库，普通命令与原句柄的准备库读写保持有效。

- [二进制预处理选库、比较和结果预算](compatibility.md#arch-semantics-9c06078c)在基线 `9c06078c` 上通过定向独立验收。切库后原句柄读写准备库。索引和 JOIN 复用保守的比较及移动判断。Go 物化、网关缓冲和跨连接 JSON 暂存分层计量。六份固定原例仍有 37 条差异。E-14.13 继续暂停。

- [结果续批、Session 与表达式](compatibility.md#arch-foundation-2654e5d2)在基线 `2654e5d2` 上通过定向独立验收。受测文本主键按整数比较不再漏行，JOIN 保留易变和可失败条件的求值位置。四份固定原例保留 37 条差异。该版遗留的二进制预处理切库和结果传输预算见上项。E-14.13 继续暂停。

- [查询求值、索引和原生结果读取](compatibility.md#debt-7ef35da6)在基线 `7ef35da6` 上通过定向独立验收。修复易变条件重复或漏算、二级索引候选预算漏计、损坏的 IVFFlat 索引开库未被拒绝，以及严格列批未取完时阻塞后续查询的问题。四份原例保留 31 条已有差异。主仓同级 `matrixone-rs-evidence/debt-7ef35da6/acceptance.md` 留存复验材料。E-14.13 继续暂停。

- [逻辑计划、表达式与线程池](compatibility.md#execution-core)以 `f742f478` 为基线。普通查询直接生成绑定后的逻辑计划。安全的派生表与 UNION ALL 支持列裁剪和扫描条件下推，工作线程可跨算子复用。复杂表达式、关联子查询和窗口仍保留部分语法树，连接探测、聚合和 ORDER BY 主体仍由生产者执行。E-14.13 继续暂停。

- [扫描和执行器资源](compatibility.md#execution-buffers)已在基线 `64b1bbe9` 上通过定向独立验收。覆盖直接列空值条件、投影切片、文本摘要、外排预算与游标读取。该版本按任务创建工作线程。多窗口仍需容纳完整输入，桥接仍暂存完整结果。主仓同级 `matrixone-rs-evidence/kernel-debt/` 保留复验与性能对照。E-14.13 继续暂停。

- [执行器、存储与视图专项](compatibility.md#executor-stability)修复同键多轮外排顺序、预算漏计、并发许可唤醒和单表视图预处理。清理旧开发库读者，保护当前快照和恢复路径。基于 `397fd2eb` 分批定向验证，原例差异逐项保留，未改变 E-14.13 停止状态及正式替代判定。

- [C-08.3](benchmarks/c083-correlated-exists.md) 已通过独立验收。三入口与 SF1 结果一致，整套 Q18 变慢 2.76%，独立复测未复现，后续同序重复变慢时再查。主仓同级 `matrixone-rs-evidence/c083-review/` 保留冻结版本、复算脚本和独立验收记录。
- D-13a 已通过独立验收。[ADR 0211](adr/0211-scaled-cosine.md) 和[能力矩阵](compatibility.md#d13a-cosine)记录极值余弦修正与有限探测限制。主仓同级 `matrixone-rs-evidence/d13a-review/` 留存复验材料。
- [E-14.1 多列量化比较](compatibility.md#e14-row-any) 已通过独立验收。四份原例的 19 条差异降至 8 条，未增加回归，UPDATE 量化子查询仍不支持。主仓同级 `matrixone-rs-evidence/e14-row-any-review/acceptance.md` 保留定版复验。
- [E-14.2 本地提交可见进度](compatibility.md#e14-logtail)已通过独立验收。MOI 已能采样提交位置并跨连接等待。固定 MO 没有此函数，按增强登记。[空库验收](compatibility.md#e14-moi)仍受阻。主仓同级 `matrixone-rs-evidence/e14-logtail-review/acceptance.md` 保留定版复验。
- [E-14.3 跨表写准入](compatibility.md#e14-upsert-lock)已通过独立验收。原版 MOI 能在持有版本行锁时发布升级状态并完成系统表核对。主仓同级 `matrixone-rs-evidence/e14-upsert-lock-review/acceptance.md` 保留复验材料。
- [E-14.4 工作区列表共享锁定读](compatibility.md#e14-for-share)已通过独立验收。原版 MOI 能在系统升级时列出工作区并提交升级记录。主仓同级 `matrixone-rs-evidence/e14-for-share-review/acceptance.md` 保留复验材料。
- [E-14.5 用户中心建表](compatibility.md#e14-charset)已通过独立验收。47 张表首建和重开均成功，合成账号可登录、修改资料并在重启后回读。主仓同级 `matrixone-rs-evidence/e14-charset-review/acceptance.md` 保留复验材料。
- [E-14.6 工作流恢复短期读点](compatibility.md#e14-recovery)已通过独立验收。原版 MOI 已能启动、登录 Studio 和读取工作区列表，重启后复验通过。主仓同级 `matrixone-rs-evidence/e14-recovery-review/acceptance.md` 保留复验材料。
- [E-14.7 租户显式事务建表的自增起点](compatibility.md#e14-tenant-start)已通过独立验收。原版 MOI 已能创建工作区、保存工作流并在重启后回读。主仓同级 `matrixone-rs-evidence/e14-tenant-start-review/acceptance.md` 保留复验材料。
- [E-14.8 非数字 JSON 列去重](compatibility.md#e14-json-distinct)已通过独立验收。原版 MOI 可以创建空知识库、导入语义规则，重启后能回读知识库、规则及工作流。主仓同级 `matrixone-rs-evidence/e14-json-distinct-review/acceptance.md` 保留三入口、固定原例和实操对照。
- [E-14.9 工作流汇总的全零时间比较](compatibility.md#e14-zero-time)已通过独立验收。原版 MOI 提交作业后，工作流列表和详情可读，重启后核对了同一作业、活跃数及更新时间。主仓同级 `matrixone-rs-evidence/e14-zero-time-review/acceptance.md` 保留两版复验。
- [E-14.10 单目标条件写入](compatibility.md#e14-write-exists)已通过独立验收。原版 MOI 的 JQ 作业从就绪推进到完成，重启后作业结果接口和编辑器作业抽屉均能读回同一输出。主仓同级 `matrixone-rs-evidence/e14-write-exists-review/acceptance.md` 保留复验材料。
- [E-14.11 管理员重选当前主角色](compatibility.md#e14-admin-role)已通过独立验收。原版 MOI 的行列权限校验在重启前后都已启用。三入口查询均执行权限规则。主仓同级 `matrixone-rs-evidence/e14-admin-role-review/acceptance.md` 保留修前与修后证据。
- [E-14.12 关联内连接过滤与系统目录读取](compatibility.md#e14-correlated-join)已通过独立验收。原版 MOI 的表和视图过滤已能执行，角色面板重启前后均可展开两个空库。非空列表和具体表授权未验。主仓同级 `matrixone-rs-evidence/e14-correlated-join-review/acceptance.md` 留存对照。

### 其他待核查项

- 固定 MO 普通租户与系统账号的目录锁并发行为有差异。原始对照见主仓同级 `matrixone-rs-evidence/e14-moi/catalog-lock/acceptance.md`，早期续租记录见 `matrixone-rs-evidence/e14-moi/lease/acceptance.md`。
- 继续核查目录发现的 JSON 转文本、启动死锁、示例数据源、GORM 外键重连、引导文件和资源列表。跟踪 JSON 数值来源、重复键 SQLSTATE、缺表诊断和日期时间剩余差距。
- 固定版 MO 的 775 份 SQL 和 234 份 test 原例仍须分领域清点，含剩余子查询差异、协议、事务、权限、历史和工具。清单起点见主仓同级 `matrixone-rs-evidence/e14-e140d13d/acceptance.md`。正式替代按[放行门禁](development-gates.md#6-从开发通过到替换放行)。

本机归档线索从主工作树根目录定位 `../matrixone-rs-evidence/pre-c083-361e3ec4/`。D-13a 查 `d13a.bundle` 和 `codex/d13a/target/d13a/README.md`。E-15a 查 `e-15a/docs/benchmarks/e15a-single-node.md` 和 `e-15a/target/e15/`。MO 混合三轮失败，该项未验证且无对标倍数。

## 已完成阶段与主线地图

**A-4 已合入。** A-04 查询执行路径审计通过，已清理旧快照目录和 PITR 策略的兼容读取。B-05 已交合成并发基线，B-06 已完成等待归因和持久 ID 号段验证。

**C-08 已合入。** 多核调度的共享 worker 上限、stop 传播、错误优先级、Budget、spill、取消和资源归还已经完成验证。冷块扫描和 ORDER BY 的输入扫描可复用工作线程。C-08.2e 已将大表内存 Hash Join 的建表链反转接入共享调度器。插入、探测、过滤器、输出、spill、ORDER BY 主体和关联子查询主体仍由 producer 执行。[C-08.2e 当时的对照](adr/0204-multicore-morsel-scheduler.md)在 1/2/4 路未测到提速，8 路受容器 CPU 数限制待验。后续的计划生成与工作线程复用见 [ADR 0222](adr/0222-bound-query-and-workers.md)。

**C-09.0、C-09.1a、C-09.1b-1、C-09.1b-2 和 C-09.2 已完成各自范围。** C-09.1a 完成 typed column batch 协议契约、Rust/Go 共享 golden fixture 和非法帧 codec 测试。C-09.1b-1 接入显式 `typed_batch` 的窄 plain SELECT 真实链路，C-09.2 复用同一生命周期接入已用 JSON Prepare 注册的 typed prepared SELECT，覆盖多帧 fetch、Reply 状态恢复、取消、NULL、错误 envelope、格式隔离和无副作用 guard。C-09.1b-2 的最终性能 benchmark 只运行一次，最终报告以源码基线 `f19ffd7dc039cfd58540b278348f992a1eb05cf4` 为起点，所有性能数字统一来自同一 JSON，后续 Go 窄测没有覆盖该 JSON。7 个场景逐字段 hash 一致。p95/p99 只有 10 个正式样本，接近最大样本，只用于方向判断。3.9 MiB 场景不是 8 MiB，14 MiB 双列结果由 JSON 2 帧和 typed 5 帧完成。告警实际出现在 benchmark stdout 第 5 行，数据不能外推到后台列维护持续运行环境。默认 JSON、MySQL 网关协议、ABI 布局和 capability bit 保持不变。C-09.3b 的 plain 和 prepared typed SELECT 支持 Decimal（精度 1–76）、Date、DateTime、Timestamp、Time 和 Binary。保留零 scale、会话时区显示和二进制长度有无，原始字节还原为 JSON 整数数组。C-09.3a 新增boolean（含 NULL）、uint8/16/32/64、无显示精度的 float32/float。C-09.3c 接入 plain 和 prepared 的 1–4096 维 VECF32/VECF64。每批单列 payload 上限 4 MiB，定长和变长列均适用。动态维度、vector_normalized、vector_metric、BLOB、CHAR、FLOAT(M,D)、DOUBLE(M,D)、其他未列出的 Cell 类型及 ERROR typed frame 仍未接入。C-09.2 与 C-09.3 没有性能收益结论。

**当前主线开发地图。** A-4、C-08 调度基础、C-09.4b、M-01、S-01a 和 S-01b 已合入。S-01c 已合入，S-01d 已完成，S-01 收尾。C-08.2a 已完成 [1/2/4/8 worker Release 基线](adr/0204-multicore-morsel-scheduler.md)。扫描与排序耗时接近，C-08.2b 已完成同投影分段计时，C-08.2c 已在相同 10 万行上分离热行与冷块输入。内存排序 compare 占 producer CPU 的比例在热行组为 3.2%–3.4%，冷块组为 26.8%–33.1%。C-08.2d 已复核 2.5 万至 40 万行、INT 与 16/64 字节文本键、0 至 171 个 run。冷块组在大输入或宽键下比较和归并占比上升，热行组仍以输入交付为主。[C-10 排序计划选择](adr/0204-multicore-morsel-scheduler.md#c-10-order-by-成本估算与计划选择2026-12-25)已完成，保留现有生产路径。

主线地基的审查结论、职责 owner 和证据边界见[基础架构审计](architecture-foundation-audit.md)。

| 顺序 | 目标 | 完成后有什么变化 |
|---|---|---|
| [01–04 · A](#stage-a) | 统一执行架构 | 新 SQL 能力只需接入一套执行器 |
| [05–07 · B](#stage-b) | 事务和并发 | 能说明一条写入何时提交、哪些读能看到它 |
| [08–10 · C](#stage-c) | 单机计算与传输 | 按查询和机器资源选择并行度、算法及传输方式 |
| [11–13 · D](#stage-d) | 向量与全文检索 | 精确与近似检索共用查询、事务和授权路径 |
| [14–16 · E](#stage-e) | 单机替代验收 | 给出可复验的业务范围、性能与未达项 |
| [17 · F](#stage-f) | 分布式 | 在稳定单机契约上逐步验证复制、读写扩展 |

A–F 是当前工作顺序。历史 P0–P7 是旧版分类，分布式 P6 对应这里的 F。ADR 文件名中的 p1、p2、p3a 等是执行器迁移批次。旧里程碑和历史性能数字见[归档](archive/README.md)。

<a id="stage-a"></a>
## A　完成单执行器

前置工作已经落地。[统一存储](adr/0192-single-column-engine.md)后，依次迁移了[扫描](adr/0193-unify-vector-executor-p1.md)、[窗口和单表执行](adr/0194-unify-vector-executor-p2.md)、[连接](adr/0195-unify-vector-executor-p3a.md)、[集合与派生来源](adr/0196-unify-vector-executor-p3b.md)、[基础子查询和分组绑定](adr/0197-unify-vector-executor-p3c1.md)。

### 01　A-3c-2 复杂关联查询验收（已完成）

- 比较主线、修前、候选三版。对加减乘的 5 条边界查询和 DISTINCT 排序分页的 4 条查询，走直查、SQL PREPARE/EXECUTE、二进制预处理，共 27 次。检查 BIGINT 列宽、符号、NULL、行值和错误阶段。不能靠放宽 Go 编码检查解决类型错误。
- 验证无匹配的 COUNT、实际匹配的 NULL、显式分组、HAVING、多行标量、每组 LIMIT/OFFSET 和重复外行。用测试计数证明候选构建、前缀探测和旧入口调用量，保留取消、溢写、预算归还和事务回滚证据。
- 比较 18 份原始文件的逐句变化，核对最终 Docker 退出码和提交内容。该专项不能代替完整 MO 回放。独立验收通过后按[本地交付闭环](../DEVELOPMENT.md#验收与收尾)推进主线。

### 02　A-3c-3 接管剩余子查询并删除旧求值

用一对能说明问题的语句开始。在整数键上执行下列语句，再仅把 `i.k = o.k` 换成 `i.k + 0 = o.k`。选择不溢出、包括重复值和 NULL 的测试数据。

```sql
SELECT o.oid,
       (SELECT DISTINCT i.v FROM pi i
        WHERE i.k = o.k ORDER BY i.v LIMIT 1) AS x
FROM po o ORDER BY o.oid;
```

3c-2 补修后，直接等值写法已能执行。表达式写法在合入前主线、修前和补修版的三个入口都报 1149。把它作为迁移前的对照。不能通过专门消除 “+ 0” 关闭问题。

| 迁移对象 | 需要保住的语义与性能 |
|---|---|
| 表达式关联、多层嵌套 | 绑定真实列来源、作用域深度和参数位置，验证别名遮蔽与缺列诊断 |
| 易变函数和短路 | 安全时按完整依赖复用，其他情况保留外行身份和实际求值次数 |
| 多表 EXISTS、CROSS JOIN | 先限制候选，保留前缀访问，防止无界笛卡尔积 |
| 分组、IN、ANY、ALL | 区分空组、NULL 和多行，验证行值比较与重复外行 |
| 锁定读、写入来源和视图 | 同一授权和快照，保住锁范围、事务自读、失败原子性和回滚 |

3c-3 已删除子查询旧物化、分组和关联 IN 求值链及 JOIN 过渡目录。该阶段保留的外层入口由 A-4 处理。详见 [ADR 0199](adr/0199-unify-vector-executor-p3c3.md)。

### 03　A-4 移除 Legacy 入口

A-4 移除 `MORS_EXEC_ENGINE` 及编译后转旧执行器的分流。普通执行、准备列定义和写入的查询来源使用列批编译器，权限检查与读视图由会话提供。验收范围见 [ADR 0200](adr/0200-single-query-executor.md)。

### 04　单轨架构审计

合入版本 `0db3c954` 的查询执行路径审计通过，覆盖三种 MySQL 入口和内部调用者，格式 90 的整库打开已验证会拒绝。[当时的存储审计](benchmarks/a04-b05.md#a-04)列出的旧快照目录与 PITR 策略读取已删除。[专项](compatibility.md#executor-stability)保留命名快照、历史查询和恢复能力，旧开发库须重建。

<a id="stage-b"></a>
## B　先确定提交和读取的语义

**05　合成并发基线已交。** 35 轮覆盖点读、独立键和热点键写入、读写混合、长读与 INSERT 等，并完成固定 MO 双会话对照。128 连接受正常服务上限 64 限制。ID 高水位同步次数已核实，同版 A/A 吞吐波动约 37%–48%。高并发尾延迟的阶段归因见 B-06。 [逐轮结果和双会话证据](benchmarks/a04-b05.md#b-05)

**06　持久 ID 号段已验证。** 32 连接独立 INSERT 的辅助锁等待下降。单连接固定 256 笔 INSERT 的每提交物理 WAL 同步从 3 次降至 1.0625 次，业务每笔仍同步。恢复、私有溢写和提交可见性经验证。更广的写准入公平性、读门范围及提交尾延迟继续按实测处理。 [尾延迟诊断](benchmarks/b06-commit-latency-diagnosis.md) · [专项报告](benchmarks/b06-durable-id-windows.md)

**06　已确认读视图实验暂缓。** 确定性双会话通过同步前后读旧值、成功返回后读新值与未知结果封锁。混跑读 p99 三对方向不一致，混跑写及纯读尾延迟仍有上移，生产沿用同步读门。B-07 以现行读门验证语句刷新与事务读点，写事务刷新和发布锁排队另有阶段证据。 [设计决定](adr/0202-confirmed-read-view.md) · [逐轮结果](benchmarks/b06-confirmed-read-view.md)

历史[分布式前置契约原型](adr/0184-distributed-readiness-prerequisites.md)已经撤下，不直接恢复原型或旧格式升级逻辑。

**07　服务 REPEATABLE READ 部分验收。** 同一服务可选择 RC 和 RR。已验证固定读点、私有写和提交冲突，包括三类 MySQL 入口及冷热块维护。符合暂存准入的普通 INSERT SELECT 使用固定快照和私有写集，实测已覆盖 30,000 行整数及 5,000 行 1 KiB 文本批次。更大的工作集继续受事务和实例预算约束。特殊写法及不符合暂存准入的目标仍受原路径约束。需要独占原生写的形状仅在读点等价时允许提升，其他情况保留明确拒绝与原快照。 [事务契约](adr/0203-service-repeatable-read.md)

<a id="stage-c"></a>
## C　提高单机计算与传输效率

| 顺序 | 实施方向 | 验收证据 |
|---|---|---|
| 08 多核执行基础（已完成） | 统一 worker 上限，沿现有列批路径调度数据块，检查 Budget、spill、ObjectCache 和取消清理 | 已验证冷块扫描与 ORDER BY 输入扫描的 lane 命中、并发取消、资源归还和 cancel-and-drain。当前由常驻线程池执行并行任务。算子主体并行化不属于本项完成证据 |
| 09 二进制批量通道（C-09.4b 已完成） | C-09.0 JSON 基线、C-09.1a codec 契约、C-09.1b-1 显式 plain SELECT typed 链路、C-09.2 typed prepared SELECT 和同输入性能门禁 | 已验证 plain 与 prepared 的多帧 fetch、大结果完整内容、NULL、Reply 状态、fetch 中取消、连接关闭、错误 code/SQLSTATE、无副作用 guard、失败 pending 清理、格式隔离和 session 重用。默认 JSON、MySQL 网关协议、ABI 布局和 capability bit 没有变化。VECF32/VECF64 覆盖 0 行、全 NULL、参数化、高维及跨批精度一致性。动态维度、vector_normalized、vector_metric、BLOB、CHAR、FLOAT(M,D)、DOUBLE(M,D)、其他未列 Cell 类型和 ERROR typed frame 仍未接入。编码与解码均检查每批单列 4 MiB 上限。C-09.2 与 C-09.3 没有性能收益结论 |
| 10 成本优化（ORDER BY 并行计划评估完成） | 盘点已有统计、裁剪、推下、Join 选择和运行时过滤。先修基数估算误差最大的路径，再评估索引和 Top-N 成本 | 同一数据比较估计与实际行数、访问量、内存和耗时。禁止按基准表名、列名或题号特判 |

C-09.0 的基线必须区分 SQL 执行成本和 Go↔Rust 通道成本，覆盖当前 `Cell` 类型、列元数据、NULL、Vector、Vector64、8 MiB 分帧、fetch、慢消费、取消、断连和连接重用。没有同输入前后对照时，只记录基线和设计结论，不宣称优化收益。

### C-09.3c 后四项结构性整治执行路径（计划顺序，不代表已交付）

C-09.3c（`Vector`/`Vector64`）验收合入后，进入 C-10 和阶段 D 前，按以下 4 步顺序集中关闭当前单机架构的 4 项结构债。每步在独立工作树完成，设计前对照固定版 MatrixOne 与 DuckDB 对应实现，单独验收后再推进下一步。

| 顺序 | 编号与目标 | 核心改造落点与成熟参考 | 完成证据与退出条件 |
|---|---|---|---|
| 1 | **M-01 全量 MO 兼容基线摸底（已完成）** | 固定 MO 原例在 `a8e6e977` 的普通 release 上执行域直跑和异常文件隔离重跑 | 1,009 份中域直跑通过 281 份，隔离替换口径通过 283 份，两者均有 42 份未报告。3a 八份核心原例保持已登记计数，第 29 版对照有 13 条新增报差，按后续整治退出条件单独处置。 [M-01 基线报告](benchmarks/m01-mo-baseline.md) |
| 2 | **C-09.4a / C-09.4b 均已完成** | [执行器](../crates/kernel/src/execute/physical/mod.rs)将可见列交给[桥接层](../crates/bridge/src/typed_batch/sink.rs)预编码，Go 直接构造 MySQL 行。 | 真实客户端、帧字节、中途回退及 12 组网关延迟与 Go 分配对照见 [ADR 0206](adr/0206-typed-select-result-bridge.md)。未单测 GC 暂停或 Rust 峰值内存，暂不开启 typed capability bit |
| 3 | **S-01 核心超大 Rust 文件按职责模块化拆分** | **S-01a（[execute/physical/](../crates/kernel/src/execute/physical/)）、S-01b（[sql.rs](../crates/kernel/src/sql.rs) + [sql/](../crates/kernel/src/sql/)）、S-01c（[write.rs](../crates/kernel/src/write.rs) + [write/](../crates/kernel/src/write/)）和 S-01d（[engine.rs](../crates/kernel/src/engine.rs) + [engine/](../crates/kernel/src/engine/)）已完成**。S-01 已收尾。`expr.rs`、`storage.rs`、`rocks.rs`、`snapshots.rs` 留到实际改造对应模块或阶段 E。 | 每刀先做函数级符号图、Tarjan SCC、外部引用和逐段等价核对，再做纯结构搬移。行为零变化、外部调用方零改动、无新增模块级 `allow`，并通过 `make check-docker`、`make inventory` 和对应窄测 |
| 4 | **C-08.2 算子主体多核并行化（实测瓶颈驱动）** | 对照 DuckDB `src/parallel/`（morsel-driven pipeline 与线程本地状态合并）及 MatrixOne `pkg/vm/pipeline/`，先以 1/2/4/8 worker 合成基准量出 Hash Join、分组聚合、ORDER BY 排序与关联子查询的 producer 单核占比，再按瓶颈逐个接入共享 [scheduler.rs](../crates/kernel/src/execute/scheduler.rs)、`Budget` 与 [spill.rs](../crates/kernel/src/execute/spill.rs) | 每个算子单独验证小预算溢写、并发取消、资源归还、重复行与精确结果一致；给出同输入多核加速比实测数据，未实测不宣称收益 |

**C-10 已比较三种 ORDER BY 计划。** 保留冷块并行扫描和 producer 排序。局部并行只覆盖比较，全量并行还需分摊写入和归并成本。10 万行 INT 的内存排序若理想四路均分比较，热、冷组可抵消的新增开销各约 14 ms，分别占 SQL 墙钟的 3.00% 和 20.49%（八路扫描配置）。这是模型估算，尚无并行排序实测。

后续成本优化先按慢查核对估计与实际行数和访问量。若真实负载持续受冷块大排序限制，先验证局部并行，写入或归并仍主导时再评估全量。复评必须包含默认和小预算、并发竞争与取消清场。其他算子仍按各自证据决定，阶段 D 单独验收。

<a id="stage-d"></a>
## D　向量与全文检索

**11　完善 IVFFlat。** 对照精确距离搜索，测空表后写入、已有数据回填、数据漂移、过滤及不同 probe 数。设计有界训练和重建发布，确认并发写入、删除、恢复及事务可见性。不能只调大回填上限。

[D-11](adr/0153-transactional-ivfflat.md) 覆盖 ROUND 包装距离的精确回退，保留直接距离的探测行为。[D-11a 审计](adr/0207-ivfflat-training-publication.md)确认后续写入不触发训练，漂移后单簇可漏掉全部 Top-8。已验证显式事务内替换时的旧快照和写等待，范围见[能力矩阵](compatibility.md#d11a-ivfflat)。

[D-11b](compatibility.md#d11b-ivfflat) 已将初始化、分配和最近质心搜索的连续距离计算限制在 64 次内。已分别验证断连、内核取消和竞争写者重试。[D-11c](compatibility.md#d11c-ivfflat) 已覆盖训练数组和显式回填写集。树节点仍按估值，普通 DML、重排的临时结构和底层存储内存仍需单独核算。保留显式训练，暂缓 DML 自动重训。保持索引身份的重建、在线增量追平及并行写入另行评审。

**12　实现 HNSW。** 先核实固定 MO 的建索引语法、距离、参数和错误。评估图的存储、并发读写、删除、重建和恢复成本。沿用查询规划、事务与授权边界。引入依赖前审查许可证、资源预算、取消及错误。没有实际调用需求时不搭通用索引框架。

D-12c 需求审计后，按 [D-12b 设计门禁](adr/0209-hnsw-correctness-first-design.md)继续暂缓实现。固定 MO 实测有异步空窗及旧快照距离错配。历史 MOI 工作流取证（`0647f48e`）使用余弦 IVFFlat，`2b4fed44` 的 HNSW 召回阈值来自合成实验。未发现可追溯的真实 HNSW 应用调用。取得脱敏 SQL、数据分布、过滤与快照范围、召回基线、时延、新鲜度、资源与恢复目标后，再评审图与基表的一致发布和回收。

**13　优化距离与混合查询。** 评估 SIMD 和并行距离计算，验证租户过滤、普通谓词、全文评分和向量排序的组合。固定语料和过滤范围，对比精确 Top-K，记录 Recall@10/100、延迟分位数、吞吐、建索引时间、内存、磁盘和写入成本。召回率不能抵消权限泄露或事务不可见数据被读出。

<a id="stage-e"></a>
## E　验收单机替代能力

**14　全面核对 MO。** 每一阶段持续回放相关原例，到这里重新盘点固定版本的全量文件及协议、事务、权限、历史能力和工具清单。旧报告的 1,009 份是当时的范围。按[门禁手册](development-gates.md)逐条核对，分别登记匹配、差异、异常、跳过、未执行和新增退化。范围外能力和差异单列，不能计作 MO 匹配。

**15　单机对标与存储定型。** 以相同语义、数据、硬件、持久性和负载对比 MO。按问题选择 DuckDB 等作专项参考。测 MOBJ 压缩、数据跳过、冷热组织、写放大和缓存，报告代价与收益。任何格式调整都先写 ADR，验证损坏、重开、故障注入和强杀恢复。

**16　签收替代范围。** 在同一冻结候选上核对官方回放、驱动、权限、事务、历史能力、性能和恢复。获授权后在隔离环境验证真实应用从空库初始化到关键业务回读，保留可复验记录。已有数据的迁移单独评审并取得授权。缺少关键场景就限定结论，不宣布全面替代。

<a id="stage-f"></a>
## F　单机达标后再评审分布式

**17　分步验证。** 先定义元数据、分片所有权和故障模型，再评审 Raft 复制、S3 不可变对象、读扩展、分布式查询和写扩展。每一步分别验证故障切换、读位点、重复请求、网络分区及恢复。单机验收前不引入空的集群模块，不承诺部署拓扑或交付日期。
