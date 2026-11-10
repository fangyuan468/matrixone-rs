# 代码文件行数

由 `make inventory` 生成；物理行数包含注释和空行，不含依赖与构建产物。

行数只作人工检查提示，不设置统一硬上限，不作为质量目标或验收依据；拆分以职责、依赖和生命周期为准。

| 文件 | 物理行数 |
|---|---:|
| [api/native/experiments.h](../api/native/experiments.h) | 14 |
| [api/native/mors.h](../api/native/mors.h) | 43 |
| [cmd/mors/main.go](../cmd/mors/main.go) | 71 |
| [crates/bridge/src/database.rs](../crates/bridge/src/database.rs) | 408 |
| [crates/bridge/src/experiments.rs](../crates/bridge/src/experiments.rs) | 115 |
| [crates/bridge/src/lib.rs](../crates/bridge/src/lib.rs) | 36 |
| [crates/kernel/src/bin/account_open_lab.rs](../crates/kernel/src/bin/account_open_lab.rs) | 72 |
| [crates/kernel/src/bin/storage_lab.rs](../crates/kernel/src/bin/storage_lab.rs) | 299 |
| [crates/kernel/src/bin/vector_lab.rs](../crates/kernel/src/bin/vector_lab.rs) | 247 |
| [crates/kernel/src/bind.rs](../crates/kernel/src/bind.rs) | 218 |
| [crates/kernel/src/catalog_query.rs](../crates/kernel/src/catalog_query.rs) | 164 |
| [crates/kernel/src/engine.rs](../crates/kernel/src/engine.rs) | 571 |
| [crates/kernel/src/engine/accounts.rs](../crates/kernel/src/engine/accounts.rs) | 468 |
| [crates/kernel/src/engine/session_prepare.rs](../crates/kernel/src/engine/session_prepare.rs) | 268 |
| [crates/kernel/src/expr.rs](../crates/kernel/src/expr.rs) | 358 |
| [crates/kernel/src/lib.rs](../crates/kernel/src/lib.rs) | 30 |
| [crates/kernel/src/query.rs](../crates/kernel/src/query.rs) | 290 |
| [crates/kernel/src/schema.rs](../crates/kernel/src/schema.rs) | 304 |
| [crates/kernel/src/sequences.rs](../crates/kernel/src/sequences.rs) | 255 |
| [crates/kernel/src/sql.rs](../crates/kernel/src/sql.rs) | 472 |
| [crates/kernel/src/storage.rs](../crates/kernel/src/storage.rs) | 184 |
| [crates/kernel/src/types.rs](../crates/kernel/src/types.rs) | 137 |
| [crates/kernel/src/variables.rs](../crates/kernel/src/variables.rs) | 74 |
| [crates/kernel/src/vector.rs](../crates/kernel/src/vector.rs) | 355 |
| [crates/kernel/src/vector_metrics.rs](../crates/kernel/src/vector_metrics.rs) | 192 |
| [crates/kernel/src/vector_ops.rs](../crates/kernel/src/vector_ops.rs) | 202 |
| [crates/kernel/src/write.rs](../crates/kernel/src/write.rs) | 384 |
| [crates/kernel/tests/account_directory.rs](../crates/kernel/tests/account_directory.rs) | 400 |
| [crates/kernel/tests/autocommit.rs](../crates/kernel/tests/autocommit.rs) | 249 |
| [crates/kernel/tests/catalog_queries.rs](../crates/kernel/tests/catalog_queries.rs) | 186 |
| [crates/kernel/tests/common/mod.rs](../crates/kernel/tests/common/mod.rs) | 44 |
| [crates/kernel/tests/local_sql.rs](../crates/kernel/tests/local_sql.rs) | 899 |
| [crates/kernel/tests/scalar_float.rs](../crates/kernel/tests/scalar_float.rs) | 208 |
| [crates/kernel/tests/sql_prepare.rs](../crates/kernel/tests/sql_prepare.rs) | 130 |
| [crates/kernel/tests/tenant_namespaces.rs](../crates/kernel/tests/tenant_namespaces.rs) | 290 |
| [crates/kernel/tests/varchar.rs](../crates/kernel/tests/varchar.rs) | 216 |
| [crates/kernel/tests/vector_literal.rs](../crates/kernel/tests/vector_literal.rs) | 187 |
| [crates/kernel/tests/vector_metrics.rs](../crates/kernel/tests/vector_metrics.rs) | 233 |
| [crates/kernel/tests/vector_ops.rs](../crates/kernel/tests/vector_ops.rs) | 157 |
| [crates/kernel/tests/vector_slice.rs](../crates/kernel/tests/vector_slice.rs) | 202 |
| [crates/kernel/tests/vector_unary.rs](../crates/kernel/tests/vector_unary.rs) | 127 |
| [experiments/mysql-auth-probe/allocation_probe.go](../experiments/mysql-auth-probe/allocation_probe.go) | 97 |
| [experiments/mysql-auth-probe/length_probe.go](../experiments/mysql-auth-probe/length_probe.go) | 148 |
| [experiments/mysql-auth-probe/long_data_probe.go](../experiments/mysql-auth-probe/long_data_probe.go) | 81 |
| [experiments/mysql-auth-probe/main.go](../experiments/mysql-auth-probe/main.go) | 141 |
| [experiments/run.py](../experiments/run.py) | 237 |
| [experiments/service_smoke.py](../experiments/service_smoke.py) | 87 |
| [internal/gateway/autocommit_test.go](../internal/gateway/autocommit_test.go) | 131 |
| [internal/gateway/catalog_test.go](../internal/gateway/catalog_test.go) | 199 |
| [internal/gateway/long_data_budget_test.go](../internal/gateway/long_data_budget_test.go) | 213 |
| [internal/gateway/packet_budget.go](../internal/gateway/packet_budget.go) | 143 |
| [internal/gateway/packet_budget_test.go](../internal/gateway/packet_budget_test.go) | 135 |
| [internal/gateway/result.go](../internal/gateway/result.go) | 233 |
| [internal/gateway/scalar_float_test.go](../internal/gateway/scalar_float_test.go) | 77 |
| [internal/gateway/server.go](../internal/gateway/server.go) | 217 |
| [internal/gateway/server_test.go](../internal/gateway/server_test.go) | 348 |
| [internal/gateway/varchar_test.go](../internal/gateway/varchar_test.go) | 93 |
| [internal/gateway/vector_literal_test.go](../internal/gateway/vector_literal_test.go) | 40 |
| [internal/gateway/vector_metrics_test.go](../internal/gateway/vector_metrics_test.go) | 111 |
| [internal/gateway/vector_ops_test.go](../internal/gateway/vector_ops_test.go) | 74 |
| [internal/gateway/vector_slice_test.go](../internal/gateway/vector_slice_test.go) | 53 |
| [internal/gateway/vector_unary_test.go](../internal/gateway/vector_unary_test.go) | 59 |
| [internal/kernel/database.go](../internal/kernel/database.go) | 297 |
| [internal/kernel/database_test.go](../internal/kernel/database_test.go) | 144 |
| [internal/kernel/experiments.go](../internal/kernel/experiments.go) | 74 |
| [internal/kernel/experiments_test.go](../internal/kernel/experiments_test.go) | 129 |
| [internal/kernel/native.go](../internal/kernel/native.go) | 29 |
| [internal/kernel/native_test.go](../internal/kernel/native_test.go) | 16 |
| [internal/kernel/recovery_test.go](../internal/kernel/recovery_test.go) | 209 |
| [internal/kernel/tenant_test.go](../internal/kernel/tenant_test.go) | 127 |
| [scripts/AutocommitProbe.java](../scripts/AutocommitProbe.java) | 181 |
| [scripts/CheckConnect.java](../scripts/CheckConnect.java) | 9 |
| [scripts/ScalarFloatProbe.java](../scripts/ScalarFloatProbe.java) | 97 |
| [scripts/TesterMetadataCheck.java](../scripts/TesterMetadataCheck.java) | 26 |
| [scripts/VectorHexProbe.java](../scripts/VectorHexProbe.java) | 68 |
| [scripts/VectorLiteralProbe.java](../scripts/VectorLiteralProbe.java) | 70 |
| [scripts/VectorMetricProbe.java](../scripts/VectorMetricProbe.java) | 130 |
| [scripts/VectorOpsProbe.java](../scripts/VectorOpsProbe.java) | 72 |
| [scripts/VectorSliceProbe.java](../scripts/VectorSliceProbe.java) | 88 |
| [scripts/VectorUnaryProbe.java](../scripts/VectorUnaryProbe.java) | 70 |
| [scripts/autocommit_probe.py](../scripts/autocommit_probe.py) | 179 |
| [scripts/code_inventory.py](../scripts/code_inventory.py) | 73 |
| [scripts/mo_regression.py](../scripts/mo_regression.py) | 242 |
| [scripts/mo_regression_suite.py](../scripts/mo_regression_suite.py) | 81 |
| [scripts/prepare_mo_tester.py](../scripts/prepare_mo_tester.py) | 35 |
| [scripts/scalar_float_probe.py](../scripts/scalar_float_probe.py) | 155 |
| [scripts/test_mo_regression.py](../scripts/test_mo_regression.py) | 62 |
| [scripts/vector_hex_oracle.go](../scripts/vector_hex_oracle.go) | 91 |
| [scripts/vector_hex_probe.py](../scripts/vector_hex_probe.py) | 94 |
| [scripts/vector_literal_probe.py](../scripts/vector_literal_probe.py) | 103 |
| [scripts/vector_metric_probe.py](../scripts/vector_metric_probe.py) | 85 |
| [scripts/vector_ops_probe.py](../scripts/vector_ops_probe.py) | 102 |
| [scripts/vector_slice_probe.py](../scripts/vector_slice_probe.py) | 157 |
| [scripts/vector_unary_probe.py](../scripts/vector_unary_probe.py) | 105 |

合计 94 个代码文件，16076 行。

边界检查通过：cgo 仅在 internal/kernel；C 导出仅在 bridge；Rust 内核无直接模块依赖环。
