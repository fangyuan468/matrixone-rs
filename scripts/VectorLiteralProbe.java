import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.SQLException;

import com.google.gson.Gson;
import com.google.gson.JsonObject;

public class VectorLiteralProbe {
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
      VectorMetricProbe.query(c, "setup-db", "CREATE DATABASE mors_literal_fixture");
      VectorMetricProbe.query(c, "setup-use", "USE mors_literal_fixture");
      VectorMetricProbe.query(c, "setup-table", "CREATE TABLE v (id INT PRIMARY KEY, f VECF32(3), d VECF64(3))");
      VectorMetricProbe.query(c, "setup-data", "INSERT INTO v VALUES(1,'[1,2,3]','[1,2,3]')");
      String[] names = {"normal", "empty", "spaces-empty", "missing-brackets", "missing-close", "text",
          "missing-middle", "missing-first", "missing-last", "bad-element", "null-element", "spaces",
          "internal-spaces", "sign-zero-dot", "leading-dot", "exponents", "tab", "trailing-text", "nested",
          "long", "short", "negative-zero", "f64-overflow", "f32-overflow", "nan", "inf", "underscores",
          "hex", "extra-bracket", "space-sign"};
      String[] values = {"[1,2,3]", "[]", "[   ]", "1,2,3", "[1,2,3", "abc", "[1,,3]", "[,2,3]", "[1,2,]",
          "[1,bad,3]", "[1,NULL,3]", "[ 1, 2, 3 ]", "[ 1 0, 2, 3 ]", "[+1,02,3.]", "[.5,2,3]",
          "[1e0,2E+0,-3e-0]", "[1,\t2,3]", "[1,2,3]junk", "[[1],2,3]", "[1,2,3,4]", "[1,2]",
          "[-0,2,3]", "[1e1000,2,3]", "[3.5e38,2,3]", "[NaN,2,3]", "[Inf,2,3]", "[1_0,2,3]",
          "[0x1p2,2,3]", "[1,2,3]]", "[- 1,2,3]"};
      for (String kind : new String[] {"VECF32", "VECF64"}) {
        for (int i = 0; i < names.length; i++) {
          VectorMetricProbe.query(c, kind + "-" + names[i],
              "SELECT CAST('" + values[i] + "' AS " + kind + "(3)) AS result");
        }
      }
      VectorMetricProbe.query(c, "insert-short", "INSERT INTO v(id,f) VALUES(2,'[1,2]')");
      VectorMetricProbe.query(c, "insert-wide-long", "INSERT INTO v(id,d) VALUES(2,'[1,2,3,4]')");
      VectorMetricProbe.query(c, "update-bad", "UPDATE v SET f='[1,bad,3]' WHERE id=1");
      VectorMetricProbe.query(c, "update-short", "UPDATE v SET d='[1,2]' WHERE id=1");
      parameterUpdate(c, "prepared-update-short", "[1,2]");
      VectorMetricProbe.query(c, "after-errors", "SELECT f,d FROM v WHERE id=1");
      VectorMetricProbe.query(c, "arithmetic-bad", "SELECT f+'[1,bad,3]' FROM v WHERE id=1");
      VectorMetricProbe.query(c, "arithmetic-short", "SELECT f+'[1,2]' FROM v WHERE id=1");
      VectorMetricProbe.query(c, "distance-bad", "SELECT l2_distance(d,'[1,bad,3]') FROM v WHERE id=1");
      VectorMetricProbe.query(c, "distance-short", "SELECT l2_distance(f,'[1,2]') FROM v WHERE id=1");
      VectorMetricProbe.query(c, "metric-bad", "SELECT l2_norm('[1,bad,3]')");
      VectorMetricProbe.query(c, "slice-empty", "SELECT subvector('[]',1)");
      VectorMetricProbe.query(c, "slice-short", "SELECT subvector('[+1,02,3.]',2)");
    }
    System.out.println(new Gson().toJson(VectorMetricProbe.output));
  }
}
