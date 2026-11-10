import java.sql.Connection;
import java.sql.DriverManager;

import com.google.gson.Gson;

// Keep the fixture independent of a user's database or running MO instance.
public class VectorOpsProbe {
  public static void main(String[] args) throws Exception {
    String url = "jdbc:mysql://127.0.0.1:" + args[0]
        + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true&useLocalSessionState=true"
        + "&alwaysSendSetIsolation=false&connectTimeout=3000&socketTimeout=8000";
    try (Connection c = DriverManager.getConnection(url, args[1], System.getenv("PROBE_PASSWORD"))) {
      VectorMetricProbe.query(c, "setup-db", "CREATE DATABASE mors_ops_fixture");
      VectorMetricProbe.query(c, "setup-use", "USE mors_ops_fixture");
      VectorMetricProbe.query(c, "setup-table",
          "CREATE TABLE v (id INT PRIMARY KEY, f VECF32(3), d VECF64(3), s VECF32(2))");
      VectorMetricProbe.query(c, "setup-data",
          "INSERT INTO v VALUES (1,'[1,2,3]','[1,2,3]','[1,2]'),"
          + "(2,'[0,0,0]','[0,0,0]','[0,0]'),(3,NULL,NULL,NULL),"
          + "(4,'[16777217,0.1,-2]','[16777217,0.1,-2]','[1,2]')");
      String[] ops = {"+", "-", "*", "/"};
      String[] names = {"add", "sub", "mul", "div"};
      for (int i = 0; i < ops.length; i++) {
        String op = ops[i];
        String name = names[i];
        String base = "SELECT f " + op + " f AS result FROM v WHERE id=1";
        VectorMetricProbe.query(c, name + "-f32", base);
        VectorMetricProbe.query(c, name + "-prepared", base, true);
        VectorMetricProbe.query(c, name + "-f64", "SELECT d " + op + " d AS result FROM v WHERE id=1");
        VectorMetricProbe.query(c, name + "-mixed", "SELECT f " + op + " d AS result FROM v WHERE id=4");
        VectorMetricProbe.query(c, name + "-mixed-reverse", "SELECT d " + op + " f AS result FROM v WHERE id=4");
        VectorMetricProbe.query(c, name + "-literal", "SELECT f " + op + " '[3,2,1]' AS result FROM v WHERE id=1");
        VectorMetricProbe.query(c, name + "-literal-left", "SELECT '[3,2,1]' " + op + " f AS result FROM v WHERE id=1");
        VectorMetricProbe.query(c, name + "-integer", "SELECT f " + op + " 2 AS result FROM v WHERE id=1");
        VectorMetricProbe.query(c, name + "-integer-left", "SELECT 2 " + op + " f AS result FROM v WHERE id=1");
        VectorMetricProbe.query(c, name + "-decimal", "SELECT f " + op + " 2.5 AS result FROM v WHERE id=1");
        VectorMetricProbe.query(c, name + "-decimal-left", "SELECT 2.5 " + op + " f AS result FROM v WHERE id=1");
      }
      VectorMetricProbe.query(c, "no-alias", "SELECT f+f FROM v WHERE id=1");
      VectorMetricProbe.query(c, "no-alias-literal", "SELECT f+'[3,2,1]' FROM v WHERE id=1");
      VectorMetricProbe.query(c, "no-alias-compare", "SELECT f='[1,2,3]' FROM v WHERE id=1");
      VectorMetricProbe.query(c, "round-add-scalar", "SELECT f+0.1 AS result FROM v WHERE id=4");
      VectorMetricProbe.query(c, "round-mul-scalar", "SELECT f*0.1 AS result FROM v WHERE id=4");
      VectorMetricProbe.query(c, "round-div-scalar", "SELECT f/3 AS result FROM v WHERE id=4");
      VectorMetricProbe.query(c, "wide-scalar", "SELECT d+0.1 AS result FROM v WHERE id=4");
      VectorMetricProbe.query(c, "nested", "SELECT (f+f)*2 AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "nulls", "SELECT f+f AS result FROM v WHERE id=3");
      VectorMetricProbe.query(c, "no-rows", "SELECT f+f AS result FROM v WHERE id=99");
      VectorMetricProbe.query(c, "dim-column", "SELECT f+s AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "dim-literal", "SELECT f+'[1,2]' AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "invalid-literal", "SELECT f+'[1,bad]' AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "div-zero-vector", "SELECT f/'[1,0,1]' AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "div-zero-scalar", "SELECT f/0 AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "div-zero-left", "SELECT 2/f AS result FROM v WHERE id=2");
      VectorMetricProbe.query(c, "overflow", "SELECT CAST('[3e38,1,1]' AS VECF32(3))*2 AS result");
      String[] comparisons = {"=", "!=", "<", "<=", ">", ">="};
      for (int i = 0; i < comparisons.length; i++) {
        VectorMetricProbe.query(c, "compare-" + i,
            "SELECT f " + comparisons[i] + " '[1,2,3]' AS result FROM v WHERE id=1");
        VectorMetricProbe.query(c, "where-" + i,
            "SELECT f FROM v WHERE id=1 AND f " + comparisons[i] + " '[1,2,3]'");
      }
      VectorMetricProbe.query(c, "compare-mixed", "SELECT f=d AS result FROM v WHERE id=4");
      VectorMetricProbe.query(c, "compare-dim", "SELECT f>s AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "compare-dim-literal", "SELECT f>'[1,2]' AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "compare-literal-left", "SELECT '[1,2,3]'=f AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "compare-null", "SELECT f='[1,2,3]' AS result FROM v WHERE id=3");
      VectorMetricProbe.query(c, "order", "SELECT f FROM v WHERE id=1 OR id=2 ORDER BY f");
    }
    System.out.println(new Gson().toJson(VectorMetricProbe.output));
  }
}
