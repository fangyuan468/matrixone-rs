import java.sql.*;
import com.google.gson.Gson;
import com.google.gson.JsonArray;
import com.google.gson.JsonObject;

public class ScalarFloatProbe {
  private static void parameter(Connection c, String label, Object value) {
    String sql = "UPDATE f SET x=? WHERE id=1";
    JsonObject row = new JsonObject();
    row.addProperty("label", label); row.addProperty("sql", sql); row.addProperty("prepared", true);
    try (PreparedStatement stmt = c.prepareStatement(sql)) {
      if (value instanceof Double) stmt.setDouble(1, (Double) value); else stmt.setString(1, (String) value);
      row.addProperty("affected", stmt.executeUpdate());
    } catch (SQLException e) {
      JsonObject error = new JsonObject();
      error.addProperty("code", e.getErrorCode()); error.addProperty("state", e.getSQLState());
      error.addProperty("message", e.getMessage()); row.add("error", error);
    }
    VectorMetricProbe.output.add(row);
  }
  private static void parameterComparison(Connection c, String label, double value) {
    String sql = "SELECT x FROM f WHERE x=? ORDER BY id";
    JsonObject row = new JsonObject();
    row.addProperty("label", label); row.addProperty("sql", sql); row.addProperty("prepared", true);
    try (PreparedStatement stmt = c.prepareStatement(sql)) {
      stmt.setDouble(1, value);
      try (ResultSet rs = stmt.executeQuery()) {
        JsonArray rows = new JsonArray();
        while (rs.next()) { JsonArray values = new JsonArray(); values.add(rs.getString(1)); rows.add(values); }
        row.add("rows", rows);
      }
    } catch (SQLException e) {
      JsonObject error = new JsonObject();
      error.addProperty("code", e.getErrorCode()); error.addProperty("state", e.getSQLState());
      error.addProperty("message", e.getMessage()); row.add("error", error);
    }
    VectorMetricProbe.output.add(row);
  }
  public static void main(String[] args) throws Exception {
    String url = "jdbc:mysql://127.0.0.1:" + args[0]
      + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true&useLocalSessionState=true"
      + "&alwaysSendSetIsolation=false&connectTimeout=3000&socketTimeout=8000";
    try (Connection c = DriverManager.getConnection(url, args[1], System.getenv("PROBE_PASSWORD"))) {
      if (args.length > 2 && args[2].equals("gate-read")) {
        VectorMetricProbe.query(c, "gate-use", "USE mors_float_fixture");
        VectorMetricProbe.query(c, "gate-select", "SELECT x FROM f WHERE id=2");
        System.out.println(new Gson().toJson(VectorMetricProbe.output));
        return;
      }
      VectorMetricProbe.query(c, "setup-db", "CREATE DATABASE mors_float_fixture");
      VectorMetricProbe.query(c, "setup-use", "USE mors_float_fixture");
      VectorMetricProbe.query(c, "create-float", "CREATE TABLE f(id INT PRIMARY KEY, x FLOAT, d DOUBLE, v VECF32(2))");
      VectorMetricProbe.query(c, "describe", "DESC f");
      VectorMetricProbe.query(c, "show-create", "SHOW CREATE TABLE f");
      VectorMetricProbe.query(c, "insert-basic", "INSERT INTO f VALUES(1,0.1,0.1,'[1,2]'),(2,16777217,16777217,'[2,3]'),(3,-0.0,-0.0,NULL),(4,NULL,NULL,NULL)");
      String select = "SELECT x,d FROM f ORDER BY id";
      VectorMetricProbe.query(c, "select", select);
      VectorMetricProbe.query(c, "select-prepared", select, true);
      VectorMetricProbe.query(c, "select-empty", "SELECT x,d FROM f WHERE id=999");
      VectorMetricProbe.query(c, "float-eq", "SELECT id FROM f WHERE x=0.1 ORDER BY id");
      VectorMetricProbe.query(c, "float-double-column", "SELECT x FROM f WHERE x=d ORDER BY id");
      VectorMetricProbe.query(c, "float-int-precision", "SELECT x FROM f WHERE x=16777217 ORDER BY id");
      parameterComparison(c, "float-prepared-precision", 16777217.0);
      VectorMetricProbe.query(c, "float-ge-int", "SELECT id FROM f WHERE x>=1 ORDER BY id");
      VectorMetricProbe.query(c, "float-ge-decimal", "SELECT id FROM f WHERE x>=1.0 ORDER BY id");
      VectorMetricProbe.query(c, "float-order", "SELECT id FROM f ORDER BY x");
      VectorMetricProbe.query(c, "float-plus", "SELECT x+1.0 AS result FROM f WHERE id=1");
      VectorMetricProbe.query(c, "float-plus-int", "SELECT x+1 AS result FROM f WHERE id=1");
      VectorMetricProbe.query(c, "float-plus-float", "SELECT x+x AS result FROM f WHERE id=1");
      VectorMetricProbe.query(c, "float-plus-double", "SELECT x+d AS result FROM f WHERE id=1");
      VectorMetricProbe.query(c, "float-vector", "SELECT v*x AS result FROM f WHERE id=1");
      VectorMetricProbe.query(c, "float-zero", "SELECT id FROM f WHERE x=0.0 ORDER BY id");
      VectorMetricProbe.query(c, "begin", "BEGIN");
      VectorMetricProbe.query(c, "update-precise", "UPDATE f SET x=1.00000006 WHERE id=1");
      VectorMetricProbe.query(c, "select-precise", "SELECT x FROM f WHERE id=1");
      VectorMetricProbe.query(c, "update-overflow", "UPDATE f SET x=3.5e38 WHERE id=1");
      VectorMetricProbe.query(c, "after-overflow", "SELECT x FROM f WHERE id=1");
      VectorMetricProbe.query(c, "update-invalid", "UPDATE f SET x='bad' WHERE id=1");
      VectorMetricProbe.query(c, "after-invalid", "SELECT x FROM f WHERE id=1");
      VectorMetricProbe.query(c, "rollback", "ROLLBACK");
      VectorMetricProbe.query(c, "after-rollback", "SELECT x FROM f WHERE id=1");
      parameter(c,"prepared-double",1.00000006);
      VectorMetricProbe.query(c, "after-prepared-double", "SELECT x FROM f WHERE id=1");
      parameter(c,"prepared-string","1.25");
      VectorMetricProbe.query(c, "after-prepared-string", "SELECT x FROM f WHERE id=1");
      parameter(c,"prepared-invalid","bad");
      VectorMetricProbe.query(c, "after-prepared-invalid", "SELECT x FROM f WHERE id=1");
      parameter(c,"prepared-prefix","12.5junk");
      VectorMetricProbe.query(c, "after-prepared-prefix", "SELECT x FROM f WHERE id=1");
      parameter(c,"prepared-overflow-string","3.5e38");
      VectorMetricProbe.query(c, "after-prepared-overflow-string", "SELECT x FROM f WHERE id=1");
      VectorMetricProbe.query(c, "small", "UPDATE f SET x=1e-50 WHERE id=1");
      VectorMetricProbe.query(c, "after-small", "SELECT x FROM f WHERE id=1");
    }
    System.out.println(new Gson().toJson(VectorMetricProbe.output));
  }
}
