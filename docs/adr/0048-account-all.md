# ADR 0048：账号级 ALL 权限

日期：2026-11-11。状态：有限切片已实施。

固定 MO 的[权限检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6045)将账号级 ALL 作为账号操作的独立授权，而非数据库、表权限的替代；[转授检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L8100)要求对应的转授选项。[MySQL GRANT](https://dev.mysql.com/doc/refman/8.4/en/grant.html)也区分权限范围和转授选项，但 MySQL 全局权限范围与 MO 不完全相同，因此不能直接照搬其全局权限语义。

隔离 MO 4.2.8/JDBC 的 69 步实验表明，账号 ALL 覆盖账号管理、角色成员管理及部分目录操作，不授予其他数据库的建表、查看表或读表权限；ALL 和单项权限独立撤销，转授需对应选项及继承链选项，已转授记录不因上游撤销而级联。镜像与固定源码是否同版 Unverified。实验仅比较成功或错误码/SQLSTATE，原始 case/result 仍为主验收。

复用现有按租户、作用域和不可变角色 ID 索引的 redb 授权表，在账号作用域的空闲位保存 ALL 和转授选项；与数据库作用域的同编号位互不重叠。授权和检查在现有事务及角色图中完成，不引入新库或复制 MO 系统表。首次授撤有效目标时升级存储格式至 v26：旧程序必须拒读，旧格式出现新位或孤立转授选项视为损坏。上线前需一致备份，不支持在线降级。

跨租户、重启、损坏目录、批量授撤三个检查点的故障注入与强杀，以及真实 v25 程序拒读 v26 通过；真实断电、满盘未测。ALL 授权的继承和副角色、转授链、与单项权限分别撤销、库表权限隔离均在合成数据上验证。数据库级 ALL 和除已支持项目外的其他权限转授选项仍未实现。两组隔离对照无差异，未改原始 case 仍失败，见[回归记录](../mo-regression.md#账号级-all-阶段复测)。
