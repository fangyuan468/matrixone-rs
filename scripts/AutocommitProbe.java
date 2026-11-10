import com.google.gson.*;
import com.mysql.cj.jdbc.JdbcConnection;
import java.sql.*;

public class AutocommitProbe {
  private static final JsonArray output = new JsonArray();
  private static void run(Connection c, String session, String label, String sql) {
    run(c, session, label, sql, false);
  }
  private static void run(Connection c, String session, String label, String sql, boolean prepared) {
    JsonObject entry = new JsonObject();
    entry.addProperty("session", session);
    entry.addProperty("label", label);
    entry.addProperty("sql", sql);
    if (prepared) entry.addProperty("prepared", true);
    try (Statement st = prepared ? c.prepareStatement(sql) : c.createStatement()) {
      if (prepared ? ((PreparedStatement)st).execute() : st.execute(sql)) {
        try (ResultSet rs = st.getResultSet()) {
          JsonArray columns = new JsonArray();
          ResultSetMetaData metadata = rs.getMetaData();
          for (int i = 1; i <= metadata.getColumnCount(); i++) {
            JsonObject col = new JsonObject();
            col.addProperty("name", metadata.getColumnLabel(i));
            col.addProperty("jdbc_type", metadata.getColumnType(i));
            col.addProperty("precision", metadata.getPrecision(i));
            col.addProperty("scale", metadata.getScale(i));
            com.mysql.cj.result.Field field = ((com.mysql.cj.jdbc.result.ResultSetMetaData) metadata).getFields()[i-1];
            col.addProperty("wire_type", field.getMysqlTypeId());
            col.addProperty("wire_charset", field.getCollationIndex());
            col.addProperty("wire_length", field.getLength());
            col.addProperty("wire_flags", field.getFlags());
            columns.add(col);
          }
          entry.add("columns", columns);
          JsonArray rows = new JsonArray();
          while (rs.next()) {
            JsonArray row = new JsonArray();
            for (int i = 1; i <= rs.getMetaData().getColumnCount(); i++) {
              String v = rs.getString(i);
              if (v == null) row.add(JsonNull.INSTANCE); else row.add(v);
            }
            rows.add(row);
          }
          entry.add("rows", rows);
        }
      } else entry.addProperty("affected", st.getUpdateCount());
    } catch (SQLException error) {
      JsonObject e = new JsonObject();
      e.addProperty("code", error.getErrorCode());
      e.addProperty("state", error.getSQLState());
      e.addProperty("message", error.getMessage());
      entry.add("error", e);
    }
    entry.addProperty("status", ((JdbcConnection)c).getSession().getServerSession().getStatusFlags());
    output.add(entry);
    if ((label.equals("setup-db") || label.equals("setup-table") || label.equals("use")) && entry.has("error"))
      throw new IllegalStateException("disposable fixture setup failed: " + entry);
  }
  private interface JdbcCall { void run() throws SQLException; }
  private static void method(Connection c, String label, JdbcCall call) {
    JsonObject entry = new JsonObject(); entry.addProperty("label", label); entry.addProperty("session", "jdbc");
    try { call.run(); entry.addProperty("ok", true); }
    catch (SQLException error) { JsonObject e = new JsonObject(); e.addProperty("code", error.getErrorCode()); e.addProperty("state", error.getSQLState()); e.addProperty("message", error.getMessage()); entry.add("error", e); }
    entry.addProperty("status", ((JdbcConnection)c).getSession().getServerSession().getStatusFlags());
    output.add(entry);
  }
  public static void main(String[] args) throws Exception {
    String base = "jdbc:mysql://127.0.0.1:" + args[0] + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true&connectTimeout=3000&socketTimeout=8000";
    String user = args[1], password = System.getenv("PROBE_PASSWORD");
    try (Connection ignored = DriverManager.getConnection(base, user, password)) {
      JsonObject ok = new JsonObject(); ok.addProperty("label", "jdbc-default-connect"); ok.addProperty("connected", true); output.add(ok);
    }
    String url = base + "&useLocalSessionState=true&alwaysSendSetIsolation=false";
    try (Connection a = DriverManager.getConnection(url, user, password); Connection b = DriverManager.getConnection(url, user, password)) {
      run(a,"a","setup-db","CREATE DATABASE mors_autocommit_probe");
      run(a,"a","use","USE mors_autocommit_probe");
      run(b,"b","use","USE mors_autocommit_probe");
      run(a,"a","setup-table","CREATE TABLE t (id INT PRIMARY KEY, v INT)");
      run(a,"a","initial","SELECT @@autocommit, @@session.autocommit, @@global.autocommit");
      run(a,"a","set-1","SET autocommit=1");
      run(a,"a","begin","BEGIN");
      run(a,"a","insert-explicit","INSERT INTO t VALUES(1,10)");
      run(b,"b","outside-before","SELECT * FROM t ORDER BY id");
      run(a,"a","set-1-explicit","SET autocommit=1");
      run(b,"b","outside-after-set-1","SELECT * FROM t ORDER BY id");
      run(a,"a","rollback-explicit","ROLLBACK");
      run(b,"b","outside-after-rollback","SELECT * FROM t ORDER BY id");
      run(a,"a","explicit-again-begin-1","BEGIN");
      run(a,"a","explicit-again-insert","INSERT INTO t VALUES(9,90)");
      run(a,"a","explicit-again-begin-2","BEGIN");
      run(b,"b","explicit-again-outside","SELECT * FROM t ORDER BY id");
      run(a,"a","explicit-again-rollback","ROLLBACK");
      run(a,"a","set-0","SET autocommit=0");
      run(a,"a","off-use","USE mors_autocommit_probe");
      run(a,"a","variables-off","SELECT @@autocommit, @@session.autocommit, @@global.autocommit");
      run(a,"a","insert-2","INSERT INTO t VALUES(2,20)");
      run(b,"b","outside-uncommitted-2","SELECT * FROM t ORDER BY id");
      run(a,"a","set-0-again","SET autocommit=0");
      run(b,"b","outside-after-set-0","SELECT * FROM t ORDER BY id");
      run(a,"a","off-after-repeat","SELECT @@autocommit");
      run(a,"a","commit-2","COMMIT");
      run(b,"b","outside-after-commit-2","SELECT * FROM t ORDER BY id");
      run(a,"a","variables-after-commit","SELECT @@autocommit");
      run(a,"a","insert-3","INSERT INTO t VALUES(3,30)");
      run(a,"a","rollback-3","ROLLBACK");
      run(b,"b","outside-after-rollback-3","SELECT * FROM t ORDER BY id");
      run(a,"a","insert-4","INSERT INTO t VALUES(4,40)");
      run(a,"a","set-1-commit","SET autocommit=1");
      run(b,"b","outside-after-set-1-commit","SELECT * FROM t ORDER BY id");
      run(a,"a","set-off-ddl","SET autocommit=0");
      run(a,"a","insert-5","INSERT INTO t VALUES(5,50)");
      run(a,"a","ddl-while-open","CREATE TABLE t2 (id INT)");
      run(b,"b","outside-after-ddl","SELECT * FROM t ORDER BY id");
      run(a,"a","rollback-after-ddl","ROLLBACK");
      run(b,"b","outside-after-ddl-rollback","SELECT * FROM t ORDER BY id");
      run(b,"b","ddl-rollback-table","SELECT * FROM t2");
      run(a,"a","implicit-before-begin","SELECT 1");
      run(a,"a","insert-before-begin","INSERT INTO t VALUES(8,80)");
      run(a,"a","begin-while-implicit","BEGIN");
      run(b,"b","outside-after-implicit-begin","SELECT * FROM t ORDER BY id");
      run(a,"a","begin-implicit-insert","INSERT INTO t VALUES(7,70)");
      run(a,"a","begin-implicit-rollback","ROLLBACK");
      run(b,"b","begin-implicit-check","SELECT * FROM t ORDER BY id");
      run(a,"a","set-on","SET autocommit=ON");
      run(a,"a","set-off","SET @@session.autocommit=OFF");
      run(a,"a","set-true","SET SESSION autocommit=TRUE");
      run(a,"a","set-false","SET SESSION autocommit=FALSE");
      run(a,"a","set-default","SET autocommit=DEFAULT");
      run(a,"a","set-string-on","SET autocommit='ON'");
      run(a,"a","set-string-1","SET autocommit='1'");
      run(a,"a","set-invalid-2","SET autocommit=2");
      run(a,"a","set-invalid-null","SET autocommit=NULL");
      run(a,"a","null-variable","SELECT @@autocommit");
      run(a,"a","set-invalid-foo","SET autocommit=foo");
      run(a,"a","set-multi","SET autocommit=0, sql_mode=''");
      run(a,"a","set-on-for-metadata","SET autocommit=1");
      run(a,"a","variable-metadata","SELECT @@autocommit, @@session.autocommit, @@global.autocommit, @@session.autocommit AS alias_value, @@autocommit+1");
      run(a,"a","variable-prepared","SELECT @@autocommit, @@session.autocommit, @@global.autocommit, @@session.autocommit AS alias_value, @@autocommit+1", true);
      run(a,"a","readonly-metadata","SELECT @@session.transaction_read_only, @@global.transaction_read_only, @@tx_read_only");
      run(a,"a","set-on-before-disconnect","SET autocommit=ON");
      run(a,"a","set-off-before-disconnect","SET autocommit=OFF");
      run(a,"a","set-null-when-off","SET autocommit=NULL");
      run(a,"a","null-variable-when-off","SELECT @@autocommit");
      run(a,"a","set-off-for-disconnect","SET autocommit=0");
      run(a,"a","insert-disconnect","INSERT INTO t VALUES(6,60)");
      a.close();
      run(b,"b","outside-after-disconnect","SELECT * FROM t ORDER BY id");
      try (Connection jdbc = DriverManager.getConnection(base, user, password)) {
        run(jdbc,"jdbc","jdbc-use","USE mors_autocommit_probe");
        method(jdbc,"jdbc-set-false",() -> jdbc.setAutoCommit(false));
        run(jdbc,"jdbc","jdbc-insert-rollback","INSERT INTO t VALUES(11,110)");
        run(b,"b","jdbc-outside-before-rollback","SELECT * FROM t ORDER BY id");
        method(jdbc,"jdbc-rollback",() -> jdbc.rollback());
        run(b,"b","jdbc-outside-after-rollback","SELECT * FROM t ORDER BY id");
        run(jdbc,"jdbc","jdbc-insert-commit","INSERT INTO t VALUES(12,120)");
        method(jdbc,"jdbc-commit",() -> jdbc.commit());
        run(b,"b","jdbc-outside-after-commit","SELECT * FROM t ORDER BY id");
        method(jdbc,"jdbc-set-true",() -> jdbc.setAutoCommit(true));
      }
      try (Connection d = DriverManager.getConnection(url, user, password)) {
        run(d,"d","drop-setup-db","CREATE DATABASE mors_drop_probe");
        run(d,"d","drop-use","USE mors_drop_probe");
        run(d,"d","drop-setup-table","CREATE TABLE t(id INT PRIMARY KEY)");
        run(d,"d","drop-setup-row","INSERT INTO t VALUES(42)");
        run(d,"d","drop-disable","SET autocommit=0");
        run(d,"d","drop-database","DROP DATABASE mors_drop_probe");
        run(d,"d","drop-current","SELECT DATABASE()");
        run(d,"d","drop-rollback","ROLLBACK");
        run(d,"d","drop-current-after-rollback","SELECT DATABASE()");
        run(d,"d","drop-use-after-rollback","USE mors_drop_probe");
        run(d,"d","drop-check-row","SELECT * FROM t");
        run(d,"d","drop-commit","COMMIT");
        run(d,"d","drop-database-commit","DROP DATABASE mors_drop_probe");
        run(d,"d","drop-commit-end","COMMIT");
        run(d,"d","drop-use-after-commit","USE mors_drop_probe");
        run(d,"d","drop-rollback-end","ROLLBACK");
      }
    }
    System.out.println(new Gson().toJson(output));
  }
}
