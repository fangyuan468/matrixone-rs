# ADR 0040：有限的 REVOKE IF EXISTS

日期：2026-11-11。状态：有限子集已实施。

固定 MO 的 [`doRevokePrivilege`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5010) 在一个事务中先校验目标角色，再校验权限类型和对象；`IF EXISTS` 只跳过缺失目标，不跳过缺失对象或禁止撤权的管理员角色。[`doRevokeRole`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5632) 对缺失的目标用户/角色可跳过，但来源角色仍须存在。[MySQL REVOKE](https://dev.mysql.com/doc/refman/8.0/en/revoke.html) 的 `IF EXISTS`、`IGNORE UNKNOWN USER` 和警告规则与 MO 不同；[TiDB 权限管理](https://docs.pingcap.com/tidb/stable/privilege-management/)强调撤销目标范围的精确匹配。对外以固定 MO 的语义及原始用例为准，不引入单独的授权组件。

隔离 MO 4.2.8/JDBC 基线实验确认：普通撤权的目标混有不存在角色时整体失败且保留原权限；带 `IF EXISTS` 按任意目标顺序撤掉有效目标上的权限；缺失表/库、管理员角色和角色来源仍报错。测试只比较首行和错误码，镜像与固定源码是否同版 Unverified。

在现有 redb 写事务内验证对象和角色后执行撤销，仅扩展现已实现的表数据、库级建表/展示、账号级 CONNECT/展示/建库和角色成员路径；建库授权同时支持原子操作多个普通角色。不用成功占位覆盖其他授权能力。无新存储格式、ABI 或依赖。多角色建库授撤在写入、提交前后分别注入错误和进程强杀，恢复后验证所有角色；真实断电、满盘未验证。

最终隔离 MO/JDBC 43 步无差异、无未执行；过程中发现普通批量建库撤权的错误码不一致，修正后复测通过。原始 `role3.sql` 和 `role.test` 均仍失败，详见[回归记录](../mo-regression.md#revoke-if-exists-阶段复测)。公有角色自定义权限、其他权限和转授等仍未实现；完整错误文案与警告、并发和全部对象层级尚未对齐。
