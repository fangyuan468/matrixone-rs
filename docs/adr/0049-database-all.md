# ADR 0049：数据库级 ALL 权限

日期：2026-11-11。状态：有限切片已实施。

固定 MO 的[语句权限映射](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6129)将库级 ALL 用于库级建表、删表、查看表等，表数据操作使用[表级权限](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6256)；[转授检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L8115)同样区分库和表。[MySQL 数据库权限](https://dev.mysql.com/doc/refman/8.4/en/grant.html)可以覆盖库内表数据，作用范围与 MO 不同，因此不能直接套用其数据库 ALL 语义。

隔离 MO 4.2.8/JDBC 的 62 步实验确认：库级 ALL 可建表、删表和查看表，不替代 CONNECT、删库或其他角色创建的表的数据读写；具体库授权不能扩大到其他库或通配范围转授。转授需要 ALL 的转授选项，继承链本身不需转授选项；重新不带选项授权会清除选项，源角色撤权不级联收回已有转授。通配符两种拼法授予后，另一拼法撤权不删除原记录。镜像与固定源码是否同版 Unverified；实验仅比较状态和错误码/SQLSTATE，原始 case/result 为主验收。

复用现有按租户、库作用域及不可变角色 ID 索引的 redb 表，在库作用域的空闲位保存 ALL 和其选项，复用现有目录事务和继承图；不复制 MO 系统表或引入新库。首次授撤有效目标升级到 v27；旧程序必须拒读，旧格式中的新位或孤立选项必须拒读。升级前需一致备份，无在线降级。

跨租户、重启、删库并同名重建、坏格式、批量授撤三个检查点的故障注入与强杀，以及真实 v26 程序拒读 v27 通过；真实断电和满盘未测。62 步库级 ALL 和 69 步账号 ALL 隔离对照均无差异，未改原始文件仍失败，见[回归记录](../mo-regression.md#数据库级-all-阶段复测)。本阶段的视图、完整库级操作、SHOW TABLES 单项转授选项、表级 ALL 和其他权限均未实现；后续表级 ALL 子集见 [ADR 0050](0050-table-all.md)。
