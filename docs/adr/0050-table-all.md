# ADR 0050：表级 ALL 与转授

日期：2026-11-11。状态：有限切片已实施。

固定 MO [授权映射](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6256)将 `TableAll` 单独作为表数据访问的替代权限，[转授检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L8136)也区分转授选项与所有权。[MySQL GRANT](https://dev.mysql.com/doc/refman/8.4/en/grant.html) 和 [PostgreSQL 对象权限](https://www.postgresql.org/docs/current/ddl-priv.html)提供按对象范围和授权链限制转授的成熟参考，但各自的 ALL 展开、撤权和继承行为不可直接替代 MO，权限决策按 MO 实测；复用 redb 和现有角色、表权限事务，不新增授权服务或第三方框架。

隔离 MO 4.2.8/JDBC 86 步实验确认：表 ALL 覆盖已支持的 SELECT/INSERT/UPDATE/DELETE；撤销单项并不撤销 ALL；特定表所有者能向其他角色授予该表 ALL；带选项的 ALL 可在其范围内转授 ALL 或单项数据权限，普通继承边和已启用的副角色可传播，不能向更宽或不同范围转授；重新无选项授予会去掉转授选项，上游撤权不级联已转授；同一对象不同写法的撤权保留首次授权级别，删表重建不继承具体表授权。旧二进制有 45 处差异，新二进制 0 处，均无未执行；单项表权限 64 步复测无差异。前者只比较状态及错误码/SQLSTATE，后者比较首行及错误码/SQLSTATE，均不比较完整结果集；镜像与固定源码是否同版 Unverified，不替代原始 case。

表 ALL 单独持久化标记（存在、原始写法、转授选项），与现有单项授权分离，权限授撤、对象删除及租户/角色清理均在既有写事务内进行；首次对有效目标授撤升级存储格式 v28，真实 v27 reader 拒读，新 reader 检查授权记录的角色、对象、作用域和标记。特定表所有权与可转授范围均在同一写事务校验；未实现的单项权限转授选项继续拒绝。跨租户、重启、删表重建、损坏目录、批量授撤三个检查点的故障注入和强杀均已测试；实际断电、满盘、大目录和完整 MO 特性未覆盖。升级前须保留一致备份，不支持在线降级；原始回归仍全部失败，见[记录](../mo-regression.md#表级-all-阶段复测)。
