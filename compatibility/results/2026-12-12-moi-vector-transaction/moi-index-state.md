# local-dev 空库业务复验与调度阻塞

## 本轮结果

同一个 MOI 可执行文件 00f61174…，依次使用现场 MO 4.2.8 和 Linux/amd64 普通候选 15f4180d…，完整摘要见[隔离验收日志](paired-index-state.log)。此处的参考服务与源码基准 f964de9b 分开统计。使用专用锁、合成身份和独立实例，初始化后各有 226 张表。业务命令退出 1，专用实例清理完成，现役健康检查返回 200，验收票已结束。

| 场景 | MO 4.2.8 | Rust |
| --- | --- | --- |
| 空库就绪 | HTTP 200，1.671 秒 | HTTP 200，8.819 秒 |
| UC 登录、当前用户、工作区创建和角色 | 成功 | 成功 |
| 知识库、语义模型、条目 | 成功 | 成功，语义模型创建返回 201 |
| 工作流发布、查询和启动 | 成功 | 成功 |
| 等待执行完成 | completed | 未完成，轮询 HTTP 200，后台处理状态失败 |
| 数据库重连及产品重启后读回 | 用户、工作区、模型、知识库、条目、工作流和执行 | 用户、工作区、模型、知识库和条目。未验证完成的工作流和执行 |
| IVFFLAT 提交和回滚、五种检索返回值 | 通过 | 通过。精确结果未证明使用了近似索引路径 |
| 用户变量赋值带来源注释及十六进制 CAST | 成功 | 1064/42000 |

另有启动时的 1235、登录期间三次 20701 和建工作区时一次 1049。相关 HTTP 入口最终成功。缺少这些日志与具体 SQL 的一一对应关系，不将它们并入工作流根因。

## 下一项依赖

调度日志在 runtime.go 第 3614 行记录 35 次不支持子查询。验收所用源码快照的 moi/pkg/components/mowl/runtime.go 与 MatrixFlow a1fd109381 的同名文件内容一致。该行只负责记录错误。调用链为 runScheduledCase → processCase → processClaimedCasePass → runClaimedCaseTransaction → MowlRepository.MarkCaseRunning。实现见 moi/pkg/dao/system/mowl.go 的 MarkCaseRunning。它先锁定 case，再核对重试时间，最后用关联 EXISTS 条件更新状态，要求影响一行。

[最小复现](mowl-mark-running.sql)使用合成表和定值。固定 MO f964de9b 与候选调试服务均以 READ COMMITTED 执行。对每个 case 分别加锁并回滚。已启动且可见的 case 在固定 MO 从 2 变为 3，回滚恢复 2。不可见、尚未启动、缺少关联行的 case 保持 2，已完成的 case 保持 6。Rust 五次均在执行前报 1235/0A000。对照还发现：

- 同一关联条件放进 SELECT，两端都能找到目标。
- 去掉 EXISTS 或改用非关联 IN，两端都更新并回滚。这些只用于隔离原因。
- UPDATE 使用非关联 EXISTS 仍被 Rust 拒绝。relation_bind.rs 的 Source::write_selection 采用 in_subqueries_only 策略，Binder::pre_visit_expr 拒绝 EXISTS。下一批需在授权、锁和事务视图中验证通用写谓词，涵盖未命中、重复命中、语句失败及重开。现场未抓取 SQL 原文，因果关系还需修复后重跑正常业务确认。

## 热读差异

[样本数、P50 与 P95](paired-index-state-latencies.tsv)取自同一轮隔离验收。下表为 P95 毫秒。每个接口和检索各 20 次，目录各 30 次。两端串行运行，结果仅用于定位，不能证明固定版本或并发负载下的性能达标。

| 负载 | MO 4.2.8 | Rust |
| --- | ---: | ---: |
| 当前用户 | 11.018 | 60.254 |
| 工作区列表 | 11.289 | 14.789 |
| 批量 L2 | 20.948 | 39.976 |
| 单次 L2 | 1.488 | 1.581 |
| 模型写入期间锁读目录 ID | 0.500 | 0.694 |
| 目录事务 | 0.626 | 0.838 |
