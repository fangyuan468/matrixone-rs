# ADR 0184：MySQL 会话空闲超时

- 日期：2026-12-10
- 状态：会话子范围已验证；全局持久设置和其他变量仍有缺口

## 契约

固定 MatrixOne `f964de9bf349…` 的 `pkg/frontend/server.go` 每次读命令前应用会话 `wait_timeout`；协商 `CLIENT_INTERACTIVE` 时从会话 `interactive_timeout` 初始化 `wait_timeout`。两者默认 86400 秒。在已建立的会话设置 `interactive_timeout` 只修改其变量值。`pkg/frontend/variables.go` 给出类型范围：`wait_timeout` 为 1–2147483，`interactive_timeout` 为 1–31536000。`pkg/frontend/types.go::validateTimeoutLimits` 再按部署配置校验，`pkg/config/configuration.go` 两项缺省上限均为 86400 秒。真实客户端确认单变量表达式赋值、整数文本、`DEFAULT`、`SHOW VARIABLES LIKE`、越界诊断和拒绝预处理 SET，也在独立合成实例实证交互位把 `wait_timeout` 从 86400 初始化为 7 秒。

## 决策

- Rust `Session` 拥有两项变量；同一值供 `@@`、按名 `SHOW VARIABLES LIKE` 及 Go 的命令循环使用。会话赋值从下一次命令读取生效；连接之间隔离，事务回滚不还原会话变量。
- Go 在认证成功后把握手交互位传入会话打开请求，以打开回包中的有效 `wait_timeout` 为初值。成功改变时限的语句回包携带新值。Go 缓存该连接的读时限，避免每次命令再调用原生接口。
- 握手仍限 5 秒。命令首字节使用会话空闲截止；收到首字节后，现有 4 MiB 命令收包预算和 30 秒收包截止继续约束半包。完整命令到达后清除空闲读截止，执行保留断连取消，响应开始时单独设置 30 秒写截止。`LOAD DATA LOCAL` 传输保留自己的 30 秒期限。
- Native JSON 合约增加可选交互位和时限字段。新网关要求匹配的小版本；C 结构、值标签、能力位和磁盘格式保持原样。

## 边界与验收

`SET GLOBAL` 及 MatrixOne 持久变量表另行验收；当前全局查询返回静态默认值。部署使用 MatrixOne 的缺省上限，自定义上下限仍待对齐。`net_write_timeout`、任意变量组合赋值、任意 `SHOW VARIABLES` 过滤、SET 中的子查询和多语句回包保持各自边界。MatrixOne 每次底层读取使用空闲周期；本地服务从首字节起为已开始的命令帧计固定收包期限。

冻结候选已通过完整门禁。同一候选的真实 MySQL 客户端验证了短空闲断开、另一连接空闲 33 秒仍可用、交互握手位，以及活跃锁等待跨空闲阈值后成功提交。Go race 回归覆盖断开回滚、半包与响应期限；两份官方变量文件的会话时限断言通过，函数域的 `func_mo.sql` 清理断连没有再出现。二进制 PREPARE 的错误码和 SQLSTATE 一致，错误消息仍有差异。见[冻结证据](../../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#mysql-会话空闲时限)。
