import java.sql.Connection;
import java.sql.DriverManager;

import com.google.gson.Gson;

public class VectorSliceProbe {
  public static void main(String[] args) throws Exception {
    String url = "jdbc:mysql://127.0.0.1:" + args[0]
        + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true&useLocalSessionState=true"
        + "&alwaysSendSetIsolation=false&connectTimeout=3000&socketTimeout=8000";
    try (Connection c = DriverManager.getConnection(url, args[1], System.getenv("PROBE_PASSWORD"))) {
      if (args.length > 2 && args[2].equals("gate-read")) {
        VectorMetricProbe.query(c, "gate-use", "USE mors_slice_fixture");
        VectorMetricProbe.query(c, "gate-short", "SELECT f FROM w WHERE id=4");
        VectorMetricProbe.query(c, "gate-empty", "SELECT f FROM w WHERE id=5");
        System.out.println(new Gson().toJson(VectorMetricProbe.output));
        return;
      }
      VectorMetricProbe.query(c, "setup-db", "CREATE DATABASE mors_slice_fixture");
      VectorMetricProbe.query(c, "setup-use", "USE mors_slice_fixture");
      VectorMetricProbe.query(c, "setup-table", "CREATE TABLE v (id INT PRIMARY KEY, f VECF32(3), d VECF64(3), s VECF32(2))");
      VectorMetricProbe.query(c, "setup-data", "INSERT INTO v VALUES "
          + "(1,'[-1,2.4,3]','[-1,2.4,3]','[1,2]'),(2,NULL,NULL,NULL)");
      for (String col : new String[] {"f", "d"}) {
        for (int start : new int[] {0,1,2,3,4,-1,-2,-3,-4}) {
          VectorMetricProbe.query(c, col + "-start-" + start,
              "SELECT subvector(" + col + "," + start + ") AS result FROM v WHERE id=1");
        }
        for (int length : new int[] {-1,0,1,2,4}) {
          VectorMetricProbe.query(c, col + "-length-" + length,
              "SELECT subvector(" + col + ",-2," + length + ") AS result FROM v WHERE id=1");
        }
      }
      VectorMetricProbe.query(c, "prepared-empty", "SELECT subvector(f,4) AS result FROM v WHERE id=1", true);
      VectorMetricProbe.query(c, "no-rows", "SELECT subvector(f,2) AS result FROM v WHERE id=99");
      VectorMetricProbe.query(c, "null-vector", "SELECT subvector(f,1) AS result FROM v WHERE id=2");
      VectorMetricProbe.query(c, "null-start", "SELECT subvector(f,NULL) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "null-length", "SELECT subvector(f,1,NULL) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "null-literal", "SELECT subvector(NULL,1) AS result");
      VectorMetricProbe.query(c, "text", "SELECT subvector('[1.234567890123,2,3]',1) AS result");
      VectorMetricProbe.query(c, "empty-text", "SELECT subvector('[]',1) AS result");
      VectorMetricProbe.query(c, "bad-text", "SELECT subvector('[1,bad]',1) AS result");
      VectorMetricProbe.query(c, "numeric-start", "SELECT subvector(f,1.5) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "numeric-start-two-half", "SELECT subvector(f,2.5) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "numeric-start-negative-half", "SELECT subvector(f,-1.5) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "string-start", "SELECT subvector(f,'2') AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "named-label", "SELECT subvector(f,-2,1) FROM v WHERE id=1");
      VectorMetricProbe.query(c, "uppercase-label", "SELECT SUBVECTOR('[1,2,3]',2)");
      VectorMetricProbe.query(c, "nested-slice", "SELECT subvector(subvector(f,2),-1) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "nested-empty", "SELECT subvector(subvector(f,4),1) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "dims-empty", "SELECT vector_dims(subvector(f,4)) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "abs-empty", "SELECT abs(subvector(f,4)) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "sqrt-empty", "SELECT sqrt(subvector(f,4)) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "sum-empty", "SELECT summation(subvector(f,4)) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "l1-empty", "SELECT l1_norm(subvector(f,4)) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "l2-empty", "SELECT l2_norm(subvector(f,4)) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "normalize-empty", "SELECT normalize_l2(subvector(f,4)) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "distance-empty", "SELECT l2_distance(subvector(f,4),subvector(f,4)) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "dot-empty", "SELECT inner_product(subvector(f,4),subvector(f,4)) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "cosine-empty", "SELECT cosine_similarity(subvector(f,4),subvector(f,4)) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "cosine-distance-empty", "SELECT cosine_distance(subvector(f,4),subvector(f,4)) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "add-empty", "SELECT subvector(f,4)+subvector(f,4) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "mismatch-empty", "SELECT subvector(f,4)+f AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "comparison-empty", "SELECT subvector(f,4)=subvector(f,4) AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "update-empty", "UPDATE v SET f=subvector(f,4) WHERE id=1");
      VectorMetricProbe.query(c, "after-update-empty", "SELECT f AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "update-short", "UPDATE v SET f=subvector(f,1,2) WHERE id=1");
      VectorMetricProbe.query(c, "update-fitting", "UPDATE v SET s=subvector(f,1,2) WHERE id=1");
      VectorMetricProbe.query(c, "after-update-fitting", "SELECT s AS result FROM v WHERE id=1");
      VectorMetricProbe.query(c, "insert-empty", "INSERT INTO v(id,f) VALUES(3,subvector(CAST('[1,2,3]' AS VECF32(3)),4))");
      VectorMetricProbe.query(c, "after-insert-empty", "SELECT id FROM v ORDER BY id");
      VectorMetricProbe.query(c, "setup-write-table", "CREATE TABLE w(id INT PRIMARY KEY,f VECF32(3),d VECF64(3))");
      VectorMetricProbe.query(c, "write-raw-short", "INSERT INTO w(id,f) VALUES(1,'[1,2]')");
      VectorMetricProbe.query(c, "write-raw-empty", "INSERT INTO w(id,f) VALUES(2,'[]')");
      VectorMetricProbe.query(c, "write-cast-short", "INSERT INTO w(id,f) VALUES(3,CAST('[1,2]' AS VECF32(2)))");
      VectorMetricProbe.query(c, "write-slice-short", "INSERT INTO w(id,f) VALUES(4,subvector(CAST('[1,2,3]' AS VECF32(3)),2))");
      VectorMetricProbe.query(c, "write-slice-empty", "INSERT INTO w(id,f) VALUES(5,subvector(CAST('[1,2,3]' AS VECF32(3)),4))");
      VectorMetricProbe.query(c, "write-wide-short", "INSERT INTO w(id,f) VALUES(6,subvector(CAST('[1,2,3]' AS VECF64(3)),2))");
      VectorMetricProbe.query(c, "write-narrow-to-wide", "INSERT INTO w(id,d) VALUES(7,subvector(CAST('[1,2,3]' AS VECF32(3)),2))");
      VectorMetricProbe.query(c, "write-select", "SELECT f AS result FROM w WHERE id=4");
      VectorMetricProbe.query(c, "write-empty-select", "SELECT f AS result FROM w WHERE id=5");
      VectorMetricProbe.query(c, "write-update-raw", "UPDATE w SET f='[1,2]' WHERE id=4");
      VectorMetricProbe.query(c, "write-update-cast", "UPDATE w SET f=CAST('[2,3]' AS VECF32(2)) WHERE id=4");
      VectorMetricProbe.query(c, "write-update-select", "SELECT f AS result FROM w WHERE id=4");
    }
    System.out.println(new Gson().toJson(VectorMetricProbe.output));
  }
}
