import java.sql.Connection;
import java.sql.DriverManager;

/** Synthetic text and server-prepared integer comparison. */
public class Integer32Probe {
    private static void run(Connection connection, String sql, boolean prepared) {
        NarrowIntegerProbe.run(connection, sql, prepared, 4294967295L);
    }

    public static void main(String[] args) throws Exception {
        try (Connection connection = DriverManager.getConnection(
                "jdbc:mysql://127.0.0.1:" + args[0] + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true",
                args[1], System.getenv("PROBE_PASSWORD"))) {
            run(connection, "CREATE DATABASE i32probe", false);
            run(connection, "USE i32probe", false);
            run(connection, "CREATE TABLE n(id INT PRIMARY KEY,a INT(11),b INT UNSIGNED,c INTEGER(3) UNSIGNED,d BIGINT(20))", false);
            run(connection, "INSERT INTO n VALUES(1,-2147483648,0,4294967295,-9223372036854775808),(2,2147483647,4294967295,0,9223372036854775807)", false);
            run(connection, "SELECT a,b,c,d FROM n ORDER BY id", false);
            run(connection, "SELECT a,b,c,d FROM n WHERE b=?", true);
            run(connection, "SELECT MIN(b),MAX(b) FROM n", true);
            run(connection, "DESCRIBE n", false);
            run(connection, "SHOW CREATE TABLE n", false);
            run(connection, "INSERT INTO n VALUES(3,0,4294967296,0,0)", false);
            run(connection, "INSERT INTO n VALUES(3,0,-1,0,0)", true);
            run(connection, "CREATE TABLE widths(a INT(0),b INT(255) UNSIGNED,c BIGINT(255))", false);
            run(connection, "DESCRIBE widths", false);
            run(connection, "CREATE TABLE bad(a INT(256))", false);
            run(connection, "CREATE TABLE md(a MEDIUMINT,b MEDIUMINT UNSIGNED)", false);
            run(connection, "DESCRIBE md", false);
            run(connection, "SHOW CREATE TABLE md", false);
            run(connection, "INSERT INTO md VALUES(8388608,16777216),(-2147483648,4294967295)", false);
            run(connection, "SELECT a,b FROM md ORDER BY a", false);
            run(connection, "SELECT a,b FROM md WHERE b=?", true);
            run(connection, "CREATE TABLE x1(a TINYINT(256),b SMALLINT(256))", false);
            run(connection, "CREATE TABLE x2(a INT(2147483647))", false);
            run(connection, "CREATE TABLE x3(a INT(2147483648))", false);
            run(connection, "CREATE TABLE x4(a BIGINT(4294967295))", false);
            run(connection, "INSERT INTO md VALUES(2147483648,0)", false);
            run(connection, "INSERT INTO md VALUES(0,4294967296)", true);
        }
    }
}
