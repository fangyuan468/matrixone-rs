# ADR 0054：权限检查的通用拒绝错误

日期：2026-11-11。状态：前置实验后实施，范围有限。

固定 MO 的 [`authenticateCanExecuteStatement`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go#L2549) 和 [`authenticateCanExecuteStatementAndPlan`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go#L2575) 在账号/数据库、表计划权限不足时返回相同的通用错误。MO 对具体操作也存在单独错误，例如 [`SET ROLE` 的无成员关系](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L3637)。[MySQL 错误参考](https://dev.mysql.com/doc/mysql-errors/8.4/en/server-error-reference.html)为表访问拒绝使用 1142/42000，[PostgreSQL 错误码](https://www.postgresql.org/docs/current/errcodes-appendix.html)使用 42501；它们提示错误码属于客户端契约。本项目选择遵守目标 MO 的现有 20101/HY000 而不改成竞品错误码，不引入额外错误库。

隔离 MO 4.2.8/JDBC 前置实验共 21 步、无未执行，10 步不同；其中 SELECT、INSERT、CREATE/DROP TABLE、CREATE DATABASE/USER、角色及账号管理转授权不足、撤权后查询这 9 步有相同通用错误。`SET ROLE` 未被授予有另一具体错误，非法授予 CREATE ACCOUNT 也有具体错误；授予 SELECT 后查询成功，撤销后再次拒绝。实验比较首列、执行状态、错误码、SQLSTATE 和错误文案，不覆盖完整结果集；镜像和固定源码是否同版 Unverified。

本阶段沿用现有鉴权路径及错误码，只更正通用拒绝消息，不调整授权范围、凭证、存储或 ABI，不把具体错误改成通用成功。`SET ROLE` 无成员关系的专用错误等仍待补齐。原始 case/result 仍是主验收，隔离实验仅作补充。

实施后同一实验余 1 处角色切换错误差异；未改原始 case 的状态、忽略、异常和 `mo_ctl` 阻塞见[原始回归](../mo-regression.md#权限拒绝错误阶段复测)及[机器记录](../../experiments/results/2026-11-11-privilege-denial-macos-arm64.json)。
