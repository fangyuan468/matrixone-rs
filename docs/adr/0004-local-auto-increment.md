# ADR 0004：本地自增序号

- 日期：2026-11-10
- 状态：本地子集已验证，原始 MO 回归整体仍失败

后续 VARCHAR 将最低读取门禁提升至 v4、ABI 至 1.4，见 [ADR 0005](0005-varchar-and-reader-gates.md)。下文 v3/1.3 为自增增量的版本，当前建表 owner 统一计算最低版本，序号文件本身不降低主库版本。

MO `preinsert.go` 将默认模式的零转换成 NULL，由 incrservice 分配；
`column_cache.go` / `table_cache.go` 返回最后一列的最后生成值，frontend
`status_stmt.go` 仅在非零时更新会话 LAST_INSERT_ID。不能直接套用 MySQL 的首个生成值。

本地 redb 主库的显式事务占用唯一写者，序号不能放入同一业务事务回滚。
采用按需打开的 `sequences.redb`（512 KiB cache、Immediate commit），不引入新组件。
每个自增表获得不重用的对象 ID，每列独立 next；先提交序号再修改业务行。
失败语句、回滚、断连和进程崩溃允许空洞，禁止重发已成功分配的序号。
不做预分配，逐批独立提交；大批量/并发性能另测，不能从语言推断收益。

支持 signed INT/BIGINT，自增值为正数；独立负数不推进序号，默认模式下零/NULL/省略生成，`NO_AUTO_VALUE_ON_ZERO` 的显式零保留规则见 [ADR 0142](0142-session-sql-mode.md)；负数与正数混合时遵循 MO 的 skipped-range 过滤，丢弃批内正数水位以下的候选空洞。
同批正数先排除再按行生成；显式正数推进后续行及未来批次，避免同批碰撞。
MO 缓存范围的空洞复用受预分配边界影响，本实现没有该缓存；大范围混合值的逐行
完全一致性需原始用例验证。初始实现拒绝更新自增列；2026-11-17 起普通 UPDATE 的显式自增赋值与高水位见 [ADR 0134](0134-auto-increment-update.md)，ODKU 自增更新及非常量 NULL 表达式的 UPDATE 自动生成仍有边界。未实现 SQL 模式继续拒绝。
VALUES() 仅在没有显式列清单时表示全部默认值。2026-11-18 起会话 `auto_increment_offset` 与表选项的共同建表起点规则见 [ADR 0138](0138-auto-increment-offset.md)，64 位表选项及建表后按目标列范围校验见 [ADR 0141](0141-auto-increment-create-start.md)；宽值经 token 适配绕过 sqlparser 的 u32 字段，序号仍由原 owner 分配。GLOBAL 赋值、`auto_increment_increment` 和其他完整自增能力仍有边界。

最低读取版本升为 3，仅首次成功创建自增表时更新。v1/v2 保持原格式，无行重写；
VECF64 的版本升级改为单调 max(version,2)。主库记录序号文件的随机身份，打开 v3
必须找到身份匹配且格式已知的序号文件，禁止缺失时重建。对象/计数器先持久化，DDL
失败可留下不可见孤儿；删除表不回收对象 ID。随机身份用于错配检测，不作认证。
两个文件必须作为整体保留；不支持在线复制/备份，身份检测不能识别同身份旧快照回退。
所有序号存储错误沿现有 fatal 路径停用引擎，提交失败结果未知。

ABI 1.3 增加 reply.insert_id 和能力 bit 3；C 布局不变。会话状态留在 Rust，
Go 仅将生成值编码为 OK packet InsertId。LAST_INSERT_ID() 在会话内保持，不随回滚恢复，
失败语句不更新它；不实现带参数形式。旧二进制必须拒绝 format 3。

验收包括原始自增/向量 case/result、真实客户端生成键、回滚/失败语句/重启、
SIGKILL 后序号不重用、缺失/错配/损坏序号文件及未知格式。进程强杀不代表断电验证；
磁盘满、短写、fsync 故障和在线备份仍未验证。

2026-11-14 补充：当前 sidecar 与 MO incrservice、PostgreSQL 非事务序号的语义取舍及候选成本见 [ADR 0122 D3](0122-single-node-transaction-evolution.md#d3sequencesredb-自主提交与-mo-incrservice)。当前保留独立 Immediate 提交，不采用未经测量的区间缓存或服务化；未来必须验证两文件同恢复点、旧 owner fencing、复制/迁移高水位和备份回退。对象 ID 复用或同一对象代际内复用已分配值均为失败；`TRUNCATE` 创建新对象代际，不属于故障回退。
