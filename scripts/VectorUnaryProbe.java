import java.sql.Connection;
import java.sql.DriverManager;

import com.google.gson.Gson;

public class VectorUnaryProbe {
  public static void main(String[] args) throws Exception {
    String url = "jdbc:mysql://127.0.0.1:" + args[0]
        + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true&useLocalSessionState=true"
        + "&alwaysSendSetIsolation=false&connectTimeout=3000&socketTimeout=8000";
    try (Connection c = DriverManager.getConnection(url, args[1], System.getenv("PROBE_PASSWORD"))) {
      VectorMetricProbe.query(c, "setup-db", "CREATE DATABASE mors_unary_fixture");
      VectorMetricProbe.query(c, "setup-use", "USE mors_unary_fixture");
      VectorMetricProbe.query(c, "setup-table", "CREATE TABLE v (id INT PRIMARY KEY, f VECF32(3), d VECF64(3))");
      VectorMetricProbe.query(c, "setup-data", "INSERT INTO v VALUES "
          + "(1,'[1,2,3]','[1,2,3]'),(2,'[-1,-2,3]','[-1,-2,3]'),(3,NULL,NULL),"
          + "(4,'[2,3,0.0000000000000001]','[2,3,0.0000000000000001]'),"
          + "(5,'[-0.0,0,-0.0]','[-0.0,0,-0.0]')");
      for (String name : new String[] {"abs", "sqrt"}) {
        for (String col : new String[] {"f", "d"}) {
          String query = "SELECT " + name + "(" + col + ") AS result FROM v WHERE id=1";
          VectorMetricProbe.query(c, name + "-" + col, query);
          VectorMetricProbe.query(c, name + "-" + col + "-prepared", query, true);
          VectorMetricProbe.query(c, name + "-" + col + "-negative",
              "SELECT " + name + "(" + col + ") AS result FROM v WHERE id=2");
          VectorMetricProbe.query(c, name + "-" + col + "-precision",
              "SELECT " + name + "(" + col + ") AS result FROM v WHERE id=4");
          VectorMetricProbe.query(c, name + "-" + col + "-zero",
              "SELECT " + name + "(" + col + ") AS result FROM v WHERE id=5");
        }
        VectorMetricProbe.query(c, name + "-null", "SELECT " + name + "(f) AS result FROM v WHERE id=3");
        VectorMetricProbe.query(c, name + "-empty", "SELECT " + name + "(f) AS result FROM v WHERE id=99");
        VectorMetricProbe.query(c, name + "-literal", "SELECT " + name + "('[1,2,3]') AS result");
        VectorMetricProbe.query(c, name + "-integer", "SELECT " + name + "(-4) AS result");
        VectorMetricProbe.query(c, name + "-decimal", "SELECT " + name + "(-2.5) AS result");
        VectorMetricProbe.query(c, name + "-null-literal", "SELECT " + name + "(NULL) AS result");
        VectorMetricProbe.query(c, name + "-label", "SELECT " + name + "(f) FROM v WHERE id=1");
      }
      VectorMetricProbe.query(c, "nested-sqrt-abs", "SELECT sqrt(abs(f)) AS result FROM v WHERE id=2");
      VectorMetricProbe.query(c, "nested-arithmetic", "SELECT f+sqrt(f) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "nested-arithmetic-reverse", "SELECT sqrt(f)+f AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "nested-arithmetic-empty", "SELECT f+sqrt(f) AS result FROM v WHERE id=99");
      VectorMetricProbe.query(c, "f32-f64-short-empty",
          "SELECT f+CAST('[1,2]' AS VECF64(2)) AS result FROM v WHERE id=99");
      VectorMetricProbe.query(c, "f64-short-f32-empty",
          "SELECT CAST('[1,2]' AS VECF64(2))+f AS result FROM v WHERE id=99");
      VectorMetricProbe.query(c, "f32-long-f64-empty",
          "SELECT CAST('[1,2,3,4]' AS VECF32(4))+d AS result FROM v WHERE id=99");
      VectorMetricProbe.query(c, "f64-f32-long-empty",
          "SELECT d+CAST('[1,2,3,4]' AS VECF32(4)) AS result FROM v WHERE id=99");
      VectorMetricProbe.query(c, "f32-short-f32-empty",
          "SELECT CAST('[1,2]' AS VECF32(2))+f AS result FROM v WHERE id=99");
      VectorMetricProbe.query(c, "f32-f32-short-empty",
          "SELECT f+CAST('[1,2]' AS VECF32(2)) AS result FROM v WHERE id=99");
      VectorMetricProbe.query(c, "f64-short-f64-empty",
          "SELECT CAST('[1,2]' AS VECF64(2))+d AS result FROM v WHERE id=99");
      VectorMetricProbe.query(c, "f64-f64-short-empty",
          "SELECT d+CAST('[1,2]' AS VECF64(2)) AS result FROM v WHERE id=99");
      VectorMetricProbe.query(c, "sqrt-negative-cast", "SELECT sqrt(CAST('[1,2,-3]' AS VECF32(3))) AS result");
      VectorMetricProbe.query(c, "abs-cast-label", "SELECT abs(CAST('[-1,-2,3]' AS VECF32(3)))");
      VectorMetricProbe.query(c, "sqrt-cast-label", "SELECT sqrt(CAST('[1,2,3]' AS VECF32(3)))");
      VectorMetricProbe.query(c, "sqrt-mixed-rows", "SELECT sqrt(f) AS result FROM v ORDER BY id");
      VectorMetricProbe.query(c, "abs-overflow", "SELECT abs(-9223372036854775808) AS result");
      VectorMetricProbe.query(c, "sqrt-positive-integer", "SELECT sqrt(4) AS result");
      VectorMetricProbe.query(c, "abs-double", "SELECT abs(-2.5e0) AS result");
      VectorMetricProbe.query(c, "abs-metric", "SELECT abs(inner_product(f,f)) AS result FROM v WHERE id=1");
    }
    System.out.println(new Gson().toJson(VectorMetricProbe.output));
  }
}
