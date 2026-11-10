# ADR 0023：参数化账号创建

日期：2026-11-11。状态：有限 `CREATE ACCOUNT` 子集已实施；完整账号生命周期和授权未实现。

## 依据与取舍

固定 MO 的 [`mysql_sql.y`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/mysql_sql.y#L7298) 将账号名、初始管理员名、密码都允许写为参数；`zz_accesscontrol/create_account.sql` 原始用例随后以创建的管理员建立连接。这是 MO 对外语义，不能仅按 [MySQL PREPARE 对标识符参数的限制](https://dev.mysql.com/doc/refman/8.4/en/prepare.html)拒绝账号名参数。

[SQLite `sqlite3_bind_*`](https://www.sqlite.org/c3ref/bind_blob.html) 将参数作为值而非 SQL 文本绑定；借鉴其边界，不引入 SQLite 引擎或更改事务/存储语义。本仓库已锁定的 `sqlparser` tokenizer 在隔离实验中能区分未引用的 `?` 与字符串中的 `?`；这里复用该 tokenizer、已有 `Cell` 参数、账号目录和事务，既不插值拼接 SQL，也不将参数重新解析为 SQL。仅在现有允许的系统启动身份和自动提交范围内准备、执行，准备不创建账号；执行时检查参数数目、字符串类型、原有账号名及密码约束。普通租户不得准备或执行系统账号创建，重复账号和 `IF NOT EXISTS` 沿用已有语义。没有新依赖、ABI、功能位或磁盘格式变更。

这只覆盖现有 `CREATE ACCOUNT [IF NOT EXISTS] ... ADMIN_NAME ... IDENTIFIED BY ... [OPEN]` 的参数占位；参数化 `DROP ACCOUNT`、其他账号选项、数字类型或 NULL 的完整转换/错误契约尚未实现。SQL 文本 PREPARE 的原始语句仍按既有会话预处理生命周期保存，含密码字面量时同样会暂存该文本；这不是新的凭证存储机制，也不能替代更完整的安全设计。

## 实验与验证

使用 [JDBC 探针](../../scripts/AccountPrepareProbe.java)，先在无挂载、随机端口、自动清理的一次性 MO 4.2.8 容器验证，再在临时 mors 验证。Connector/J 强制服务端预处理且禁用客户端模拟：SQL 和二进制预处理创建后均可真实登录；重复账号、错误参数数目、NULL 密码、注入式账号名均被拒绝，原账号仍可登录；普通租户准备及执行均失败。两端在这些观察结果上一致，镜像与固定源码是否同版 **Unverified**。二进制、镜像、探针和 JDBC 驱动摘要及逐项结果见[实验记录](../../experiments/results/2026-11-11-account-prepare-macos-arm64.json)。

探针可使用 `javac -cp target/mo-tester/lib/mysql-connector-java-8.0.15.jar -d target/account-prepare-probe scripts/AccountPrepareProbe.java scripts/CheckConnect.java` 编译；通过已有 `scripts/autocommit_probe.py` 的 `run_reference` / `run_mors` 启动隔离服务，客户端调用 `java(classpath, "AccountPrepareProbe", [port, user], password)`。参考实验只作补充，主验收是[未修改的 MO 原始 case/result](../mo-regression.md#参数化账号创建阶段复测)。`make check` 及 Go race 测试通过，但完整账号/授权、其他输入类型、Linux 和安全审计未完成。
