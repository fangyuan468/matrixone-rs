# ADR 0077：会话当前角色函数子集

日期：2026-11-11。状态：普通查询、有限视图与 `current_role_name()` 的已验证子集已实施；完整角色和预处理语义未完成。

固定 MO 源码的 [`builtInCurrentRole`、`builtInCurrentRoleID` 和 `builtInCurrentRoleName`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_builtin.go#L1314-L1370) 分别使用会话角色或上下文角色 ID；[函数注册](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_builtIn.go#L11540-L11623)对两个名称函数的实时属性不同。隔离镜像实验与源码是否同版 **Unverified**。对照 [PostgreSQL 当前身份函数](https://www.postgresql.org/docs/current/functions-info.html) 和 [MySQL 角色](https://dev.mysql.com/doc/refman/8.4/en/roles.html)：前者 `current_role` 与当前用户相关，后者 `CURRENT_ROLE()` 可列出活动角色；都不能代替 MO 的会话主角色行为。沿用现有会话身份、表达式求值和视图安全上下文，不新增认证框架、第三方库、持久化格式或 ABI。

隔离 MO 4.2.8 与 Connector/J 的实验中，普通查询的 `current_role()` 与 `current_role_name()` 返回当前会话主角色；`SET ROLE` 后随主角色变化，定义者视图内仍返回调用会话的角色，角色改名后已连接会话仍显示原名称。`current_role(1)` 被拒。已验证的字符串结果及指定别名的 JDBC 类型、精度和小数位匹配；本实验并未覆盖全部元数据、查询形状或角色生命周期。本实现把会话角色传入表达式上下文，定义者视图只切换授权身份，不替换会话角色；权限仍在现有快照和当前身份下检查。

隔离实验发现，MO 的 `current_role()` 在 SQL 或服务端预处理时冻结准备时的角色；`current_role_name()` 的 SQL 与服务端预处理则随执行时角色变化。当前内核的预处理只保存 SQL/参数或由网关保存原始 SQL，没有保存可求值的准备时角色，因此显式拒绝包含 `current_role()` 的 SQL PREPARE 和服务端 COM_STMT_PREPARE，包括间接引用该函数的有限视图。对于支持回退的 Connector/J 默认配置，驱动在服务端拒绝后会自动改为客户端逐次执行，角色切换后返回新角色，与 MO 冻结结果不同；禁止回退的配置会看到服务端 1235 错误，执行步骤未运行。这是尚未实现的兼容缺口，不能称为完整安全拒绝或已对齐预处理。后续应由拥有预处理状态的内核路径保存准备时上下文，同时继续使用执行时身份判权，而不是在网关文本替换 SQL。

`current_role_id()` 未实现：MO 暴露的角色 ID 与当前内部 ID 分配/宽度不同，不能伪造目录 ID。实测 `SET SECONDARY ROLE ALL` 后 MO 和本实现的主角色选择不同，`NONE` 后延续该差异；固定源码和镜像版本关系、具体选择原因仍未核实，不能据此改写此前通过的角色授权规则。后续要以更多原始 case 和隔离角色顺序实验确认后修复。默认角色、管理员、完整副角色和重命名的其他边界仍需覆盖。

未修改的 MO 原始 case/result 与元数据是主验收；52 步隔离实验仅比较状态、首值、错误码和 SQLSTATE，带 `prepared` 标记的步骤额外比较选定元数据，不能代替完整结果或官方用例。服务端拒绝后的执行分别标为未执行；默认驱动回退是已观测的额外差异。[回归记录](../mo-regression.md#会话当前角色阶段复测)和[机器证据](../../experiments/results/2026-11-11-current-role-macos-arm64.json)列明前后结果。
