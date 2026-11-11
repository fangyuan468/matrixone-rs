# ADR 0047：角色管理权限和转授选项

日期：2026-11-11。状态：有限切片已实施。

固定 MO 的[权限分类](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6090)区分角色成员授撤与具体权限授撤；[后者的鉴权](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L8904)要求管理员或对应转授选项，撤销具体权限则限管理员。[TiDB 权限管理](https://docs.pingcap.com/tidb/stable/privilege-management/)也分别控制角色管理与具体权限的转授/撤销，但其权限组合不同；本项目对外行为以 MO 原始用例和隔离 MO 实验为准，复用现有角色图及 redb，不复制 MO 系统表或引入新鉴权库。

隔离 MO 4.2.8/JDBC 基线实验显示：`MANAGE GRANTS` 允许角色成员授撤，但不允许任意授撤具体权限；该权限有转授选项才可授予其他角色。`ALL ON ACCOUNT` 是独立权限，不能等同于此项，本切片不实现。镜像与固定源码是否同版 Unverified；差分只比较结果首行及错误码/状态，不替代原始 case。

将该权限和选项保存在现有按租户、不可变角色 ID 索引的账号管理权限位图中，角色成员管理在同一写事务内鉴权。此权限的授予需要对应转授选项，具体权限撤销仍拒绝；成员授撤支持继承和启用的副角色，复用现有环检测和预算限制。授撤操作只清理目标角色对应标记，不追溯已授出的其他记录。格式升级到 v25；旧版本必须拒读，旧格式含新位及孤立转授选项按损坏拒读。上线前需要一致备份，不支持在线降级。实验中同时具有 CREATE USER 和 MANAGE GRANTS 的普通用户指定默认角色仍被拒绝，暂不改变此路径。

跨租户、重启和坏目录拒读、批量授权/撤销三个检查点的故障注入与强杀，以及真实 v24 程序拒读 v25 均通过；真实断电、满盘未测。`make check`、`make experiments MO_SOURCE=/Users/fangyuan/code/matrixone`、`make inventory` 通过。57 步隔离差分无未执行，7 处仍因账号级 `ALL` 不支持而不同，细节和未改原始 case 的失败见[回归记录](../mo-regression.md#角色管理权限阶段复测)。
