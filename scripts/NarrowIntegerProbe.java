import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Statement;

/** Synthetic Connector/J comparison; no production data or credentials. */
public class NarrowIntegerProbe {
    private static void schemaChange(Connection connection) throws SQLException {
        try (Statement statement = connection.createStatement()) {
            statement.execute("CREATE TABLE changed(v TINYINT UNSIGNED)");
            statement.execute("INSERT INTO changed VALUES(255)");
            try (PreparedStatement prepared = connection.prepareStatement("SELECT v FROM changed")) {
                if (!prepared.getClass().getName().endsWith("ServerPreparedStatement")) {
                    throw new IllegalStateException("server-side preparation was not used");
                }
                try (ResultSet rows = prepared.executeQuery()) {
                    if (!rows.next() || !"255".equals(rows.getString(1))) {
                        throw new IllegalStateException("initial prepared value differed");
                    }
                }
                statement.execute("DROP TABLE changed");
                statement.execute("CREATE TABLE changed(v TINYINT)");
                statement.execute("INSERT INTO changed VALUES(-1)");
                try (ResultSet rows = prepared.executeQuery()) {
                    if (!rows.next()) {
                        throw new IllegalStateException("changed table returned no row");
                    }
                    System.out.println("schema_changed\t" + rows.getString(1));
                } catch (SQLException error) {
                    System.out.println("schema_changed\tERR " + error.getErrorCode() + " " + error.getSQLState());
                }
            }
        }
    }

    static void run(Connection connection, String sql, boolean prepared) {
        run(connection, sql, prepared, 1);
    }

    static void run(Connection connection, String sql, boolean prepared, long parameter) {
        try (Statement statement = prepared ? connection.prepareStatement(sql) : connection.createStatement()) {
            if (sql.contains("?")) {
                ((PreparedStatement) statement).setLong(1, parameter);
            }
            boolean hasRows = prepared ? ((PreparedStatement) statement).execute() : statement.execute(sql);
            System.out.print((prepared ? "prepared " : "text ") + sql + "\t");
            if (prepared && !statement.getClass().getName().endsWith("ServerPreparedStatement")) {
                throw new IllegalStateException("server-side preparation was not used");
            }
            if (!hasRows) {
                System.out.println("ok");
                return;
            }
            try (ResultSet rows = statement.getResultSet()) {
                ResultSetMetaData metadata = rows.getMetaData();
                for (int i = 1; i <= metadata.getColumnCount(); i++) {
                    System.out.print("[" + metadata.getColumnLabel(i) + "," + metadata.getColumnType(i)
                            + "," + metadata.getPrecision(i) + "," + metadata.isSigned(i) + "]");
                }
                while (rows.next()) {
                    System.out.print("{");
                    for (int i = 1; i <= metadata.getColumnCount(); i++) {
                        System.out.print((i > 1 ? "," : "") + rows.getString(i));
                    }
                    System.out.print("}");
                }
                System.out.println();
            }
        } catch (SQLException error) {
            System.out.println("ERR " + error.getErrorCode() + " " + error.getSQLState() + " "
                    + error.getMessage().replace('\n', ' '));
        }
    }

    public static void main(String[] args) throws Exception {
        try (Connection connection = DriverManager.getConnection(
                "jdbc:mysql://127.0.0.1:" + args[0] + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true",
                args[1], System.getenv("PROBE_PASSWORD"))) {
            run(connection, "CREATE DATABASE IF NOT EXISTS narrowprobe", false);
            run(connection, "USE narrowprobe", false);
            run(connection, "CREATE TABLE nums(id INT PRIMARY KEY, a TINYINT,b TINYINT UNSIGNED,c SMALLINT,d SMALLINT UNSIGNED)", false);
            run(connection, "INSERT INTO nums VALUES(1,-128,255,-32768,65535),(2,127,0,32767,0)", false);
            run(connection, "SELECT a,b,c,d FROM nums WHERE id=1", false);
            run(connection, "SELECT a,b,c,d FROM nums WHERE id=1", true);
            run(connection, "SELECT a,b,c,d FROM nums WHERE id=?", true);
            run(connection, "SELECT MIN(a),MAX(b),MIN(c),MAX(d) FROM nums", true);
            run(connection, "DESCRIBE nums", false);
            run(connection, "SHOW CREATE TABLE nums", false);
            run(connection, "INSERT INTO nums VALUES(3,-129,0,0,0)", false);
            run(connection, "INSERT INTO nums VALUES(3,-129,0,0,0)", true);
            run(connection, "INSERT INTO nums VALUES(3,0,256,0,0)", true);
            run(connection, "INSERT INTO nums VALUES(3,0,-1,0,0)", true);
            run(connection, "INSERT INTO nums VALUES(3,0,0,-32769,0)", true);
            run(connection, "INSERT INTO nums VALUES(3,0,0,0,65536)", true);
            run(connection, "CREATE TABLE widths(a TINYINT(3),b SMALLINT(6) UNSIGNED)", false);
            run(connection, "DESCRIBE widths", false);
            run(connection, "SHOW CREATE TABLE widths", false);
            schemaChange(connection);
        }
    }
}
