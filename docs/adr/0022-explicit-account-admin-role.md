# ADR 0022：初始管理员显式角色登录

日期：2026-11-11。状态：子集已实施；完整角色和授权未实现。

## 依据与取舍

固定 MO 的 [`GetTenantInfo` / `InitGeneralTenant`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 接受 `account:user:role` 和 `account#user#role`，为新账号初始管理员授予 `accountadmin`；[`Session` 登录路径](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/session.go) 在指定角色时检查角色存在且已授予用户。固定原始用例中 15 个文件含显式 `accountadmin` 会话，未逐个运行并不意味着均已解除阻塞。

[PostgreSQL 17 `check_role`](https://github.com/postgres/postgres/blob/REL_17_0/src/backend/commands/variable.c) 也将角色选择与授权成员资格绑定；这里借鉴身份和授权不可分的边界，不引入 PostgreSQL、其角色继承或 SQL 语义。当前 Rust 目录只保存初始管理员：Go 沿用 [ADR 0019](0019-native-hash-protocol.md) 的 go-mysql 摘要认证，角色段只接受 `accountadmin`，且必须查到对应账号的初始管理员；验证摘要后才建立该账号会话。没有新库、ABI、格式或能力位变化。

MO 的 `public` 角色只有初始 `CONNECT` 权限；将其映射到管理员会越权。因此即使初始管理员已拥有 `public`，显式选它也暂时拒绝，待实现真实角色权限后开放。未知角色、普通用户、`sys:root:moadmin` 和额外身份段同样不假装成功。此子集不支持角色创建、授权、撤销、角色切换或对象级权限；账号删除后仍沿用 [ADR 0021](0021-account-deletion.md) 的会话失效边界。

## 实验与验证

使用 [JDBC 探针](../../scripts/AdminRoleProbe.java)、[隔离运行器](../../scripts/admin_role_probe.py) 和一次性 MO 4.2.8 镜像/临时 mors，前者无数据挂载、随机 loopback 端口、仅合成数据，结束自动删除。默认角色和 `:`/`#` 显式 `accountadmin` 在两端均可登录、执行 `SELECT 1` 和建库；错误密码、未知身份/角色均拒绝。MO 的 `public` 能登录和 `SELECT 1`，建库失败；mors 整体拒绝该角色，属于已知差异。MO 镜像中大写角色无法登录，本阶段按精确小写接受；其行为是否与固定源码相同 **Unverified**。参考镜像拒绝大写账号名，mors 已有逻辑会小写账号名后接受，亦是待核实/对齐的既有差异。镜像和固定源码是否同版 **Unverified**，不以该镜像代替原始 case/result。

实验结果与二进制、镜像及驱动摘要见[记录](../../experiments/results/2026-11-11-admin-role-macos-arm64.json)。真实 Go 驱动与 race 测试覆盖显式角色、错误身份/密码、错误角色、跨账号管理拒绝，以及账号删除/重建后旧显式角色会话仍不可用。七组官方原始范围的结果及未执行边界见[回归记录](../mo-regression.md#显式账号管理员角色阶段复测)。`make check` 通过，但完整授权、Linux 和安全审计未完成。
