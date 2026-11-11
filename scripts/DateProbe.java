import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.Date;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Types;
import java.util.TimeZone;

public class DateProbe {
    static void run(Connection c, String sql, boolean prepared) { NarrowIntegerProbe.run(c, sql, prepared); }
    static void boundDates(Connection c) {
        try (PreparedStatement insert = c.prepareStatement("INSERT INTO d(id,a,b) VALUES(?,?,?)")) {
            if (!insert.getClass().getName().endsWith("ServerPreparedStatement")) {
                throw new IllegalStateException("server-side preparation was not used");
            }
            insert.setInt(1, 9);
            insert.setDate(2, Date.valueOf("2024-02-29"));
            insert.setDate(3, Date.valueOf("0001-01-01"));
            insert.executeUpdate();
            insert.setInt(1, 10);
            insert.setNull(2, Types.DATE);
            insert.setDate(3, Date.valueOf("9999-12-31"));
            insert.executeUpdate();
            System.out.println("setDate insert\tok");
        } catch (SQLException e) {
            System.out.println("setDate insert ERR " + e.getErrorCode() + " " + e.getSQLState() + " " + e.getMessage());
        }
        try (PreparedStatement select = c.prepareStatement("SELECT a,b FROM d WHERE id=?")) {
            for (int id : new int[]{9, 10}) {
                select.setInt(1, id);
                try (ResultSet rows = select.executeQuery()) {
                    if (rows.next()) {
                        System.out.println("getDate " + id + "\t" + rows.getDate(1) + "," + rows.getDate(2));
                    } else {
                        System.out.println("getDate " + id + "\tmissing");
                    }
                }
            }
        } catch (SQLException e) {
            System.out.println("getDate ERR " + e.getErrorCode() + " " + e.getSQLState() + " " + e.getMessage());
        }
    }
    public static void main(String[] args) throws Exception {
        TimeZone.setDefault(TimeZone.getTimeZone("UTC"));
        try (Connection c = DriverManager.getConnection(
                "jdbc:mysql://127.0.0.1:" + args[0] + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true",
                args[1], System.getenv("PROBE_PASSWORD"))) {
            run(c, "CREATE DATABASE dateprobe", false);
            run(c, "USE dateprobe", false);
            run(c, "CREATE TABLE d(id INT PRIMARY KEY,a DATE,b DATE NOT NULL)", false);
            run(c, "DESCRIBE d", false);
            run(c, "SHOW CREATE TABLE d", false);
            run(c, "INSERT INTO d VALUES(1,'2022-01-01','20220102')", false);
            run(c, "INSERT INTO d VALUES(2,'200-1-1','2000-02-29')", false);
            run(c, "INSERT INTO d VALUES(3,'2022-03-04 23:59:59','2022-03-05')", false);
            run(c, "INSERT INTO d VALUES(4,'2023-02-29','2022-01-01')", false);
            run(c, "INSERT INTO d VALUES(5,'0000-00-00','2022-01-01')", false);
            run(c, "INSERT INTO d VALUES(6,NULL,NULL)", false);
            run(c, "INSERT INTO d VALUES(7,20220101,'2022-01-01')", false);
            run(c, "INSERT INTO d VALUES(8,'20220102','20220103')", true);
            run(c, "SELECT a,b FROM d ORDER BY id", false);
            run(c, "SELECT a,b FROM d WHERE id=?", true);
            run(c, "SELECT id FROM d WHERE a='20220101'", false);
            run(c, "SELECT id FROM d WHERE a=20220101", false);
            run(c, "SELECT id FROM d WHERE a<'2022-01-02' ORDER BY id", false);
            run(c, "SELECT a,COUNT(*) FROM d GROUP BY a ORDER BY a", false);
            run(c, "SELECT MIN(a),MAX(a) FROM d", false);
            run(c, "UPDATE d SET a='2024-02-29' WHERE id=1", false);
            run(c, "SELECT a FROM d WHERE id=1", false);
            run(c, "SELECT CAST('2020-02-29' AS DATE),CAST('2023-02-29' AS DATE)", false);
            run(c, "SELECT CAST(20220102 AS DATE)", false);
            run(c, "SELECT CAST('2022-01-01 23:11:' AS DATE)", false);
            run(c, "SELECT CAST('2022-01-01 25:00:00' AS DATE)", false);
            run(c, "CREATE TABLE dpk(a DATE PRIMARY KEY)", false);
            run(c, "ALTER TABLE d ADD COLUMN c DATE", false);
            run(c, "SELECT c FROM d WHERE id=1", false);
            boundDates(c);
            // The pinned official result expects numeric predicates not to
            // match these dates.  Exercise DELETE as well as SELECT because
            // a difference here changes persistent data.
            run(c, "CREATE TABLE numeric_dates(a DATE PRIMARY KEY)", false);
            run(c, "INSERT INTO numeric_dates VALUES('2022-01-01'),('20220102'),('2022-01-03'),('20220104')", false);
            run(c, "SELECT a FROM numeric_dates WHERE a=20220102 ORDER BY a", false);
            run(c, "DELETE FROM numeric_dates WHERE a=20220102", false);
            run(c, "SELECT a FROM numeric_dates ORDER BY a", false);
        }
    }
}
