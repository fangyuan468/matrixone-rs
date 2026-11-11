import java.math.BigDecimal;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;

/** Exact decimal comparison against disposable servers and synthetic data. */
public class DecimalProbe {
    static void run(Connection c, String sql, boolean prepared) {
        NarrowIntegerProbe.run(c, sql, prepared);
    }

    public static void main(String[] args) throws Exception {
        try (Connection c = DriverManager.getConnection(
                "jdbc:mysql://127.0.0.1:" + args[0] + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true",
                args[1], System.getenv("PROBE_PASSWORD"))) {
            run(c, "CREATE DATABASE decimalprobe", false);
            run(c, "USE decimalprobe", false);
            run(c, "CREATE TABLE d(id INT PRIMARY KEY,a DECIMAL,b DECIMAL(10,2),c NUMERIC(38,20),d DECIMAL(65,30))", false);
            run(c, "DESCRIBE d", false);
            run(c, "SHOW CREATE TABLE d", false);
            run(c, "INSERT INTO d VALUES(1,12,1.235,123456789012345678.12345678901234567890,12345678901234567890123456789012345.123456789012345678901234567890)", false);
            run(c, "INSERT INTO d VALUES(2,-12,-1.235,-0.00000000000000000005,-0.000000000000000000000000000005)", false);
            run(c, "SELECT a,b,c,d FROM d ORDER BY id", false);
            run(c, "SELECT a,b,c,d FROM d WHERE id=?", true);
            run(c, "SELECT MIN(b),MAX(b) FROM d", false);
            run(c, "SELECT id FROM d WHERE d='12345678901234567890123456789012345.123456789012345678901234567890'", false);
            run(c, "SELECT id FROM d WHERE b>1.23", false);
            run(c, "SELECT b,COUNT(*) FROM d GROUP BY b ORDER BY b", false);
            run(c, "INSERT INTO d(id,b) VALUES(3,99999999.995)", false);
            run(c, "INSERT INTO d(id,b) VALUES(4,'123.456')", false);
            run(c, "SELECT b FROM d WHERE id=4", false);
            run(c, "INSERT INTO d(id,b) VALUES(5,'not-a-number')", false);
            try (PreparedStatement insert = c.prepareStatement("INSERT INTO d(id,d) VALUES(?,?)")) {
                insert.setInt(1, 6);
                insert.setBigDecimal(2, new BigDecimal("12345678901234567890123456789012345.123456789012345678901234567890"));
                System.out.println("prepared decimal parameter\t" + insert.executeUpdate());
            }
            run(c, "SELECT d FROM d WHERE id=6", true);
            run(c, "CREATE TABLE repeated(a DECIMAL(38,20))", false);
            try (PreparedStatement insert = c.prepareStatement("INSERT INTO repeated VALUES(?)")) {
                for (double value : new double[] {0.1, 0.1 + 0.2, 1.2345678901234567, 1e-20, -1.235}) {
                    insert.setDouble(1, value);
                    System.out.println("reused prepared double " + value + "\t" + insert.executeUpdate());
                }
            }
            run(c, "SELECT a FROM repeated", false);
        }
    }
}
