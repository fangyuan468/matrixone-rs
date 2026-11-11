# ADR 0058：用户名标识符与目录编码

日期：2026-11-11。状态：用户名子集已实施。

固定 MO 源码的 [`normalizeName` 和输入检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L2855)裁掉首尾空白，拒绝空名、冒号、井号以及内部空格、制表符和引号；[`mo_user`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/predefined.go#L27)的用户名列为 `varchar(300)`，认证查询按保存的用户名查找。隔离 MO 4.2.8/JDBC 实验确认：普通和反引号名称折叠大小写，单引号名称保留大小写；登录使用保存的精确名称。`$`、短横线、点、斜杠、Unicode 等可以出现在适当引号包围的名称中；单引号的 `ROOT` 与启动用户 `root` 可共存。ASCII 300 字符可创建、301 不可创建。实验镜像与固定源码是否同版 Unverified。

[MySQL 8.4 账号名称](https://dev.mysql.com/doc/refman/8.4/en/account-names.html)将身份名称及其引号解释置于 SQL 和认证边界，[PostgreSQL 18 标识符](https://www.postgresql.org/docs/18/sql-syntax-lexical.html#SQL-SYNTAX-IDENTIFIERS)也区分不带引号和带引号的大小写行为。采用此边界，而不照搬两者的具体引号规则或新增名称映射服务：SQL 解析一次，目录保存规范化结果，身份校验、角色成员和锁均精确匹配目录名称；角色名既有支持范围不因此扩大。

此前持久化目录把用户名限制为小写 ASCII，并以租户前缀加原始用户名作为键。扩展后键仍为有界 UTF-8，租户前缀独立解析，名字中的斜杠不会跨租户。首次写入旧版本不支持的用户名时，同一事务初始化现有格式前置表并升级到 v32；旧读取器必须拒绝 v32，升级前须备份且不支持在线降级。故障不得留下只升级版本或只写用户名的部分状态。登录失败错误码、参考镜像使用的 Unicode 版本和控制字符等未覆盖场景不能由本次实验推断。

固定源码的 [`go.mod`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/go.mod#L4) 使用 Go 1.25；其 Unicode 15 简单小写映射与 Rust 整串转换不同，尤其是 `İ` 和希腊文词尾。复用 [unicode-case-mapping 0.5.0](https://github.com/yeslogic/unicode-case-mapping/tree/v0.5.0) 的 Unicode 15 数据，取单字符映射并固定版本，避免自维护 Unicode 表或 Rust 工具链升级改变目录键。`scripts/user_name_case_lab.py` 对 1,112,064 个 Unicode 标量逐个比较该库与本机 Go 1.25.7 的映射，差异为零；Rust 1.97 标准库简单映射与该 Go 版本有 55 个不同。实验不能证明参考 MO 镜像的编译工具链或后续 MO 版本相同，未来升级需重新对照。

主验收仍为未修改的 MO 原始 case/result；隔离实验及存储重启、故障、旧读取器验证只作补充。

`create_user_case_sensitive.sql` 为 17/0/0/0，测试器和包装器均返回 0。77 步同标签差分从 71 处降为 17；新增 Unicode 和长度例子的最终 91 步差分有 23 处：20 处不存在用户名的登录错误码、1 处空反引号解析错误、2 处 301 字符用户名与既存 300 字符前缀冲突的错误码，均无未执行；只比较状态和错误信息，不比较完整结果。v31 数据升级、旧 v31 二进制拒读 v32、跨租户和重启、损坏旧格式、用户批量创建提交前后故障注入及进程强杀均已验证；实际断电、满盘、所有 Unicode 输入和跨版本迁移仍未完成。完整记录见[回归](../mo-regression.md#用户名标识符阶段复测)。
