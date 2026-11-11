import java.sql.Connection;
import java.sql.DriverManager;

/** Synthetic Connector/J comparison of CHAR columns on disposable servers. */
public class CharProbe {
    private static void run(Connection connection, String sql, boolean prepared) {
        NarrowIntegerProbe.run(connection, sql, prepared);
    }

    public static void main(String[] args) throws Exception {
        try (Connection connection = DriverManager.getConnection(
                "jdbc:mysql://127.0.0.1:" + args[0] + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true",
                args[1], System.getenv("PROBE_PASSWORD"))) {
            run(connection, "CREATE DATABASE charprobe", false);
            run(connection, "USE charprobe", false);
            run(connection, "CREATE TABLE t(id INT PRIMARY KEY,a CHAR(3),b CHAR,c CHAR(0))", false);
            run(connection, "INSERT INTO t VALUES(1,'a  ','x',''),(2,'a','y',' '),(3,'中🙂文','z',NULL),(4,'abc  ','q','')", false);
            run(connection, "SELECT a,b,c FROM t ORDER BY id", false);
            run(connection, "SELECT a,b,c FROM t WHERE id=?", true);
            run(connection, "SELECT id FROM t WHERE a='a' ORDER BY id", false);
            run(connection, "SELECT id FROM t WHERE a='a  ' ORDER BY id", false);
            run(connection, "SELECT MIN(a),MAX(a) FROM t", true);
            run(connection, "SELECT a,COUNT(*) FROM t GROUP BY a ORDER BY a", false);
            run(connection, "DESCRIBE t", false);
            run(connection, "SHOW CREATE TABLE t", false);
            run(connection, "INSERT INTO t VALUES(5,'abcd','x','')", false);
            run(connection, "UPDATE t SET a='ab c' WHERE id=1", true);
            run(connection, "SELECT a FROM t WHERE id=1", false);
            run(connection, "ALTER TABLE t ADD COLUMN d CHAR(3)", false);
            run(connection, "UPDATE t SET d='abc ' WHERE id=1", false);
            run(connection, "SELECT d FROM t WHERE id=?", true);
            run(connection, "CREATE TABLE maxlen(a CHAR(255))", false);
            run(connection, "CREATE TABLE invalid(a CHAR(256))", false);
        }
    }
}
