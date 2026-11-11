# ADR 0075：视图 SELECT 的有限转授

日期：2026-11-11。状态：普通角色的视图 SELECT 转授子集已实施；显式视图 OWNERSHIP、视图 ALL 和完整授权仍未完成。

固定 MO 的 [`authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L1315-L1336) 按对象类型、对象、权限和作用域查询转授权限，[权限映射](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L8136-L8148)同时考虑授权选项、ALL 和所有权。原始 `tenant/privilege/role_inherited_table_view_wgo.sql` 覆盖表和视图的角色继承及转授；`zz_accesscontrol/grant_view.sql` 另覆盖视图授权与权限链。参考 [PostgreSQL GRANT](https://www.postgresql.org/docs/18/sql-grant.html) 对具体权限附加转授选项和 [MySQL GRANT](https://dev.mysql.com/doc/refman/8.4/en/grant.html) 的对象作用域设计；两者对所有者及撤权的细节不能直接代替 MO 实测。

隔离 MO 4.2.8/JDBC 的 34 步覆盖精确视图、库通配范围、继承、再次转授、作用域扩大拒绝、重复普通授权移除选项及上游撤权不级联；表 SELECT 通配权限不传播到视图，精确 `ON TABLE db.view` 可指向已有视图。相同实验在旧实现有 13 处差异，本阶段为 0。另一个 21 步实验发现视图创建角色即使有底表 SELECT 转授选项，仍不能因此转授视图；管理员显式授予视图 OWNERSHIP 后才能转授。当时显式视图 OWNERSHIP 尚未实现，该实验仍有 4 处差异，因此不能把内部记录的创建者身份当成已验证的视图转授凭据；后续实现及边界见 [ADR 0076](0076-view-ownership.md)。两组无未执行，只比较状态、首值、错误码及 SQLSTATE，未比较完整结果、字段元数据或错误文案；镜像与固定源码是否同版 Unverified，补充实验不能替代原始 case。

复用视图 SELECT 授权记录、redb 事务和现有角色继承/副角色判权，扩展选项位，分别检查对象类型、授权作用域及实际授权；批量目标全部在单事务内提交，删除对象、角色和租户沿用现有清理。无选项重授按实测清除该授权的选项，已转授的独立记录不随上游撤权级联删除。选项位只在 v44 及以后可用，启动校验非法标记、旧格式中的新选项和孤儿记录并拒绝打开；首次有效写入视图选项时同事务升级格式。无新增库和 ABI；升级前须保存一致备份，旧程序拒读新格式，不支持在线降级。

多目标提交前后错误注入和进程强杀、重启、跨租户和对象清理、损坏标记拒读，以及真实旧版数据升级和旧读取器拒读见[回归记录](../mo-regression.md#视图-select-转授阶段复测)及[机器证据](../../experiments/results/2026-11-11-view-select-grant-option-macos-arm64.json)。真实断电、满盘、大规模权限图、完整迁移回退和同负载资源对比未执行。非管理员撤权、显式视图 OWNERSHIP/ALL、public 自定义授权和完整视图安全语义仍是缺口。
