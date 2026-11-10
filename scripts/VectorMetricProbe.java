import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;

import com.google.gson.Gson;
import com.google.gson.JsonArray;
import com.google.gson.JsonNull;
import com.google.gson.JsonObject;

public class VectorMetricProbe {
  static final JsonArray output = new JsonArray();

  static void query(Connection c, String label, String sql, boolean prepared) {
    JsonObject row = new JsonObject();
    row.addProperty("label", label);
    row.addProperty("sql", sql);
    row.addProperty("prepared", prepared);
    try (Statement st = prepared ? c.prepareStatement(sql) : c.createStatement()) {
      if (prepared ? ((PreparedStatement) st).execute() : st.execute(sql)) {
        try (ResultSet rs = st.getResultSet()) {
          JsonArray cols = new JsonArray();
          JsonArray rows = new JsonArray();
          var md = rs.getMetaData();
          for (int i = 1; i <= md.getColumnCount(); i++) {
            JsonObject col = new JsonObject();
            var field = ((com.mysql.cj.jdbc.result.ResultSetMetaData) md).getFields()[i - 1];
            col.addProperty("name", md.getColumnLabel(i));
            col.addProperty("jdbc", md.getColumnType(i));
            col.addProperty("scale", md.getScale(i));
            col.addProperty("precision", md.getPrecision(i));
            col.addProperty("wire", field.getMysqlTypeId());
            col.addProperty("charset", field.getCollationIndex());
            col.addProperty("length", field.getLength());
            col.addProperty("flags", field.getFlags());
            cols.add(col);
          }
          while (rs.next()) {
            JsonArray values = new JsonArray();
            for (int i = 1; i <= md.getColumnCount(); i++) {
              String value = rs.getString(i);
              if (value == null) {
                values.add(JsonNull.INSTANCE);
              } else {
                values.add(value);
              }
            }
            rows.add(values);
          }
          row.add("columns", cols);
          row.add("rows", rows);
        }
      } else {
        row.addProperty("affected", st.getUpdateCount());
      }
    } catch (SQLException e) {
      JsonObject err = new JsonObject();
      err.addProperty("code", e.getErrorCode());
      err.addProperty("state", e.getSQLState());
      err.addProperty("message", e.getMessage());
      row.add("error", err);
    }
    output.add(row);
    if (label.startsWith("setup") && row.has("error")) {
      throw new IllegalStateException("fixture setup failed: " + row);
    }
  }

  static void query(Connection c, String label, String sql) {
    query(c, label, sql, false);
  }

  public static void main(String[] args) throws Exception {
    String url = "jdbc:mysql://127.0.0.1:" + args[0]
        + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true&useLocalSessionState=true"
        + "&alwaysSendSetIsolation=false&connectTimeout=3000&socketTimeout=8000";
    try (Connection c = DriverManager.getConnection(url, args[1], System.getenv("PROBE_PASSWORD"))) {
      query(c, "setup-db", "CREATE DATABASE mors_metric_fixture");
      query(c, "setup-use", "USE mors_metric_fixture");
      query(c, "setup-table", "CREATE TABLE v (id INT PRIMARY KEY, f32 VECF32(3), f64 VECF64(3))");
      query(c, "setup-data", "INSERT INTO v VALUES (1,'[1,2,3]','[1,2,3]'),(2,'[0,0,0]','[0,0,0]'),(3,NULL,NULL),"
          + "(4,'[0.8166459,0.66616553,0.4886152]','[0.8166459,0.66616553,0.4886152]')");
      String f32 = "SELECT l1_norm(f32),l2_norm(f32),inner_product(f32,'[3,1,2]'),cosine_similarity(f32,"
          + "'[3,1,2]'),cosine_distance(f32,'[3,1,2]') FROM v WHERE id=1";
      String f64 = "SELECT l1_norm(f64),l2_norm(f64),inner_product(f64,'[3,1,2]'),cosine_similarity(f64,"
          + "'[3,1,2]'),cosine_distance(f64,'[3,1,2]') FROM v WHERE id=1";
      query(c, "f32", f32);
      query(c, "f32-prepared", f32, true);
      query(c, "f64", f64);
      query(c, "f64-prepared", f64, true);
      query(c, "mixed", "SELECT inner_product(f32,f64), cosine_similarity(f32,f64), cosine_distance(f32,f64) "
          + "FROM v WHERE id=4");
      query(c, "mixed-reverse", "SELECT inner_product(f64,f32),cosine_similarity(f64,f32),cosine_distance(f64,f32) "
          + "FROM v WHERE id=4");
      query(c, "column-pairs", "SELECT cosine_similarity(f32,f32),cosine_distance(f32,f32),cosine_similarity(f64,"
          + "f64),cosine_distance(f64,f64) FROM v WHERE id=4");
      query(c, "zero-literal", "SELECT cosine_similarity('[0,0,0]','[1,2,3]')");
      query(c, "zero-with-null", "SELECT cosine_similarity(f32,'[1,2,3]') FROM v ORDER BY id");
      query(c, "null-invalid", "SELECT inner_product(NULL,1)");
      query(c, "long-literal", "SELECT inner_product('[1,2,3,4,5,6,7,8,9]','[9,8,7,6,5,4,3,2,1]') AS dot,"
          + "cosine_similarity('[1,2,3,4,5,6,7,8,9]','[9,8,7,6,5,4,3,2,1]') AS sim");
      query(c, "rounding", "SELECT l1_norm(f32),l2_norm(f32),l1_norm(f64),l2_norm(f64),inner_product(f32,f32),"
          + "inner_product(f64,f64) FROM v WHERE id=4");
      query(c, "literal", "SELECT inner_product('[1,2,3]','[3,1,2]'),cosine_similarity('[1,2,3]','[3,1,2]'),"
          + "l1_norm('[1,2,3]'),l2_norm('[1,2,3]')");
      query(c, "null", "SELECT l1_norm(NULL),l2_norm(NULL),inner_product(NULL,'[1,2,3]'),"
          + "cosine_similarity(NULL,'[1,2,3]'),cosine_distance(NULL,'[1,2,3]')");
      query(c, "null-columns", "SELECT l1_norm(f32), l2_norm(f64), inner_product(f32,f64), cosine_similarity(f32,"
          + "f64), cosine_distance(f32,f64) FROM v WHERE id=3");
      query(c, "zero-sim", "SELECT cosine_similarity(f32,'[1,2,3]') FROM v WHERE id=2");
      query(c, "zero-dist", "SELECT cosine_distance(f32,'[1,2,3]') FROM v WHERE id=2");
      query(c, "zero-both", "SELECT cosine_similarity(f64,f64) FROM v WHERE id=2");
      query(c, "bad-dim", "SELECT inner_product(f32,'[1,2]') FROM v WHERE id=1");
      query(c, "bad-literal", "SELECT l2_norm('[1,bad]')");
      query(c, "bad-number", "SELECT inner_product(1,1)");
      query(c, "norm32", "SELECT normalize_l2(f32),normalize_l2(f64) FROM v WHERE id=1");
      query(c, "norm-prepared", "SELECT normalize_l2(f32),normalize_l2(f64) FROM v WHERE id=1", true);
      query(c, "norm-zero", "SELECT normalize_l2(f32),normalize_l2(f64) FROM v WHERE id=2");
      query(c, "norm-null", "SELECT normalize_l2(NULL)");
      query(c, "norm-literal", "SELECT normalize_l2('[1,2,3]')");
      query(c, "norm-nested", "SELECT inner_product(normalize_l2(f32),normalize_l2(f32)) AS score FROM v WHERE id=1");
      query(c, "summation", "SELECT summation(f32),summation(f64) FROM v WHERE id=4");
      query(c, "sort-dot", "SELECT id FROM v WHERE id=1 OR id=4 ORDER BY inner_product(f32,'[1,1,1]') LIMIT 2");
      query(c, "sort-sim", "SELECT id FROM v WHERE id=1 OR id=4 ORDER BY cosine_similarity(f32,'[1,1,1]') DESC LIMIT 2");
    }
    System.out.println(new Gson().toJson(output));
  }
}
