# 历史设计与交接归档

[系统架构](../architecture.md)和[开发路线](../roadmap.md)是当前入口。这里保存设计依据、旧候选的测量条件与当时的取舍，不能据此启动任务、迁移数据或认定功能已通过。

## 2026-12-17　单机架构与执行统一

来源为主线 `089da878`。旧文件保留原文，增加归档提示并调整相对链接。已移除的实验和本机证据仅保留路径，精确原件可从该提交的原路径读取。

| 归档材料 | 为什么归档 | 现行入口 |
|---|---|---|
| [旧架构](2026-12-17/architecture.md) · [旧目录说明](2026-12-17/code-layout.md) | 包含已移除的行存、过渡模块和早期选型 | [架构](../architecture.md) · [代码导览](../code-layout.md) |
| [P0–P7 计划](2026-12-17/roadmap.md) | 多条并行的旧工作线已被 A–F 顺序替代 | [开发路线](../roadmap.md) |
| [原生接口演进](2026-12-17/native-api.md) | 保留旧 ABI 的历史布局、交叉链接实验与限制 | [ABI 15.3](../native-api.md) |
| [MO 复用与拓扑评估](2026-12-17/mo-reuse-and-topology-assessment.md) | 当时的进程拆分建议尚未经分布式验收 | [分布式准入](../roadmap.md#stage-f) |
| [混合读写优化计划](2026-12-17/plan/mixed-workload-optimization.md) | 特定候选的等待分析和实验步骤 | [并发基线](../roadmap.md#stage-b) |
| [空库替换计划](2026-12-17/plan/dev-replacement-roadmap.md) · [旧修复任务](2026-12-17/plan/moi-parity-repair-prompt.md) | 对应特定应用、版本和实施轮次 | [业务验收](../development-gates.md) |
| [全能力对齐旧计划](2026-12-17/plan/mo-capability-alignment.md) · [回放交接](2026-12-17/mo-regression-handoff.md) | 当时的用例分母、冻结制品与续跑现场 | [回放方法](../development-gates.md) · [缺口账本](../full-capability-gaps.md) |

[ADR](../adr/README.md) 保持原编号和文件位置，便于从旧提交追溯决策。兼容矩阵、缺口账本、回放报告保留原位置和版本证据。查当前支持范围时，先核对对应版本和入口。
