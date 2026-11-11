# ADR 0045：权限缓存变量与快照

日期：2026-11-11。状态：已实施有限切片；验证结果以回归记录为准。

固定 MO 的 [`variables.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/variables.go#L1426)、[`authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L7261)、[`mysql_cmd_executor.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go#L920) 和 [`types.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/types.go#L1328) 分别定义双作用域默认开启、检查缓存、关闭时清空会话缓存、全局值先落库。隔离 MO 4.2.8 实验显示各租户的全局值互不影响，新连接继承全局值，已有连接保留原会话值，普通用户不能修改全局值，另一个会话撤销表查询权限后查询被拒绝。镜像与固定源码是否同版 Unverified。

参考 [MySQL 对变量作用域](https://dev.mysql.com/doc/refman/8.0/en/set-variable.html)及[权限更新可见性](https://dev.mysql.com/doc/refman/8.0/en/privilege-changes.html)的定义，但不复制 MySQL 不同级别授权的生效时机；对外按 MO 实验结果。复用现有 redb 事务和账号身份，不引入外部缓存服务。

实现范围仅是单表 SELECT 正向授权缓存：每个会话最多缓存一个查询及其角色状态，查询键最多 4096 字节。读事务开始前后检查单调写代数，只有同一个空闲代数下的快照可命中；任何写事务开始即使代数失效，写事务自身不命中缓存，代数耗尽后永久绕过。角色、启用副角色、当前库及查询均为缓存键，权限身份仍在同一快照重新检查。关闭会话开关即清空并绕过缓存；其他语句继续直接鉴权，不声称完整 MO 缓存覆盖或性能收益。

租户全局值持久化至格式目录，首次全局修改将格式升级到 v23，旧读取器须拒绝；升级需准备全部低版本要求的目录，账号删除同事务清理设置，重启恢复并拒绝异常记录。新会话从已提交的租户设置初始化；原会话保留会话值。隔离实测 `SET SESSION ... = DEFAULT` 使用变量定义的默认值 1，即使租户全局值为 0；会话修改在事务回滚后保留。限定切片中的撤权、切角色、重启、租户删除、真实旧读取器拒读及提交前后故障/进程强杀已验证；未测真实断电、满盘和跨进程共享写入，事务内 `SET GLOBAL`、其他变量和完整缓存语义仍未实现。
