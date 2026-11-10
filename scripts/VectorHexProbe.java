import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.SQLException;

import com.google.gson.Gson;
import com.google.gson.JsonObject;

public class VectorHexProbe {
  private static void parameterUpdate(Connection c, String label, String value) {
    String sql = "UPDATE v SET f=? WHERE id=1";
    JsonObject row = new JsonObject();
    row.addProperty("label", label);
    row.addProperty("sql", sql);
    row.addProperty("prepared", true);
    try (PreparedStatement stmt = c.prepareStatement(sql)) {
      stmt.setString(1, value);
      row.addProperty("affected", stmt.executeUpdate());
    } catch (SQLException e) {
      JsonObject error = new JsonObject();
      error.addProperty("code", e.getErrorCode());
      error.addProperty("state", e.getSQLState());
      error.addProperty("message", e.getMessage());
      row.add("error", error);
    }
    VectorMetricProbe.output.add(row);
  }

  public static void main(String[] args) throws Exception {
    String url = "jdbc:mysql://127.0.0.1:" + args[0]
        + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true&useLocalSessionState=true"
        + "&alwaysSendSetIsolation=false&connectTimeout=3000&socketTimeout=8000";
    try (Connection c = DriverManager.getConnection(url, args[1], System.getenv("PROBE_PASSWORD"))) {
      VectorMetricProbe.query(c, "setup-db", "CREATE DATABASE mors_hex_fixture");
      VectorMetricProbe.query(c, "setup-use", "USE mors_hex_fixture");
      VectorMetricProbe.query(c, "setup-table", "CREATE TABLE v (id INT PRIMARY KEY, f VECF32(2), d VECF64(2))");
      VectorMetricProbe.query(c, "setup-data", "INSERT INTO v VALUES(1,'[1,2]','[1,2]')");
      String[] names = {"basic", "negative-zero", "prefix-underscore", "mantissa-underscore", "exponent-underscore",
          "upper", "fraction", "f32-tie-even", "f32-tie-up", "f32-above-tie", "f64-tie-even", "f64-above-tie",
          "f32-min-subnormal", "f32-half-subnormal", "f64-min-subnormal", "huge-negative-exponent", "huge-zero",
          "huge-positive-exponent", "missing-exponent", "missing-mantissa", "double-underscore", "underscore-before-p",
          "underscore-after-p", "trailing-underscore", "dot-underscore", "double-sign"};
      String[] values = {"0x1p2", "-0x0p0", "0x_1p1", "0x1.2_0p1", "0x1p1_0", "0X1.AP+2", "0x.8p1",
          "0x1.000001p0", "0x1.000003p0", "0x1.00000100000001p0", "0x1.00000000000008p0",
          "0x1.000000000000080001p0", "0x1p-149", "0x1p-150", "0x1p-1074", "0x1p-99999999999999999999",
          "-0x0p99999999999999999999", "0x1p99999999999999999999", "0x1", "0x.p1", "0x__1p0", "0x1_p0",
          "0x1p_1", "0x1p1_", "0x1._0p0", "--0x1p0"};
      for (String kind : new String[] {"VECF32", "VECF64"}) {
        for (int i = 0; i < names.length; i++) {
          VectorMetricProbe.query(c, kind + "-" + names[i],
              "SELECT CAST('[" + values[i] + ",2]' AS " + kind + "(2)) AS result");
        }
      }
      VectorMetricProbe.query(c, "begin", "BEGIN");
      VectorMetricProbe.query(c, "update-valid", "UPDATE v SET f='[0x1p2,0x1p1]',d='[0x1p2,0x1p1]' WHERE id=1");
      VectorMetricProbe.query(c, "select-valid", "SELECT f,d FROM v WHERE id=1");
      VectorMetricProbe.query(c, "update-invalid", "UPDATE v SET f='[0x1p_2,0x1p1]' WHERE id=1");
      VectorMetricProbe.query(c, "select-after-invalid", "SELECT f,d FROM v WHERE id=1");
      VectorMetricProbe.query(c, "rollback", "ROLLBACK");
      VectorMetricProbe.query(c, "select-after-rollback", "SELECT f,d FROM v WHERE id=1");
      parameterUpdate(c, "prepared-valid", "[0x1p2,0x1p1]");
      VectorMetricProbe.query(c, "select-after-prepared", "SELECT f FROM v WHERE id=1");
      parameterUpdate(c, "prepared-invalid", "[0x1p_2,0x1p1]");
      VectorMetricProbe.query(c, "select-after-prepared-invalid", "SELECT f FROM v WHERE id=1");
    }
    System.out.println(new Gson().toJson(VectorMetricProbe.output));
  }
}
