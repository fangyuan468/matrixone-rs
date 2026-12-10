# ADR 0185：MySQL `COM_SET_OPTION`

- 日期：2026-12-10

固定 MatrixOne `f964de9bf349…` 的 `pkg/frontend/mysql_cmd_executor.go::handleSetOption` 对选项 1 清除当前连接的 `CLIENT_MULTI_STATEMENTS`；选项 0 保持原值。命令分派最终返回 OK，短负载和未知选项也收到 OK，选项前两个字节之后的额外内容不影响处理。已用实际 MySQL C 客户端核对这些响应。

Go MySQL 协议层拥有该连接标志和命令响应。完整的小端 `1` 清除该标志；其他请求保留原值。复用正常 OK 包及当前事务状态，保留现有通用编码和状态位约定。固定 MO 给 OK 包额外设置诊断状态位及添加空消息后缀；mors 保持既有 OK 包编码。此命令不进入 SQL 执行或原生接口，握手仍不声明 `CLIENT_MULTI_STATEMENTS`，文本查询与二进制预处理仍各自限制为单语句。

[真实客户端对照与剩余差异](../../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#com_set_option-命令)。
