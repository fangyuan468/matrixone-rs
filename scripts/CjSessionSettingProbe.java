import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;

// Supplemental wire check against the disposable mors instance, not an MO case.
public final class CjSessionSettingProbe {
    private static void require(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }

    private static String value(Statement statement, String sql) throws SQLException {
        try (ResultSet result = statement.executeQuery(sql)) {
            require(result.next(), "missing row for " + sql);
            String value = result.getString(1);
            require(!result.next(), "extra row for " + sql);
            return value;
        }
    }

    public static void main(String[] args) throws Exception {
        require(args.length == 1, "expected fixed port");
        int port = Integer.parseInt(args[0]);
        require(port >= 55200 && port <= 55299, "port out of range");
        String password = System.getenv("MORS_PASSWORD");
        require(password != null, "synthetic password is required");
        String url = "jdbc:mysql://127.0.0.1:" + port
                + "/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true"
                + "&emulateUnsupportedPstmts=false&connectTimeout=2000&socketTimeout=6000";
        try (Connection first = DriverManager.getConnection(url, "fixture", password);
             Connection second = DriverManager.getConnection(url, "fixture", password);
             Statement a = first.createStatement(); Statement b = second.createStatement()) {
            require(value(a, "SELECT @@probe_limit").equals("5"), "default probe limit");
            a.execute("SET probe_limit=3");
            a.execute("SET ft_relevancy_algorithm='a''b\\\\tail; DROP TABLE t; --'");
            a.execute("SET foreign_key_checks=0");
            require(value(a, "SELECT @@probe_limit + 1").equals("4"), "arithmetic read");
            require(value(a, "SELECT @@ft_relevancy_algorithm").equals("a'b\\tail; DROP TABLE t; --"), "string read");
            require(value(a, "SELECT @@foreign_key_checks").equals("0"), "boolean read");
            require(value(b, "SELECT @@probe_limit").equals("5"), "session isolation");
            a.execute("BEGIN");
            a.execute("SET probe_limit=7");
            a.execute("ROLLBACK");
            require(value(a, "SELECT @@probe_limit").equals("7"), "setting changed by rollback");
            a.execute("SET probe_limit=DEFAULT");
            require(value(a, "SELECT @@probe_limit").equals("5"), "default assignment");
            a.execute("SET experimental_ivf_index='TRUE'");
            require(value(a, "SELECT @@experimental_ivf_index").equals("1"), "quoted boolean conversion");
            a.execute("SET experimental_ivf_index=TRUE");
            require(value(a, "SELECT @@experimental_ivf_index").equals("0"), "boolean TRUE default");
            try {
                a.execute("SET GLOBAL probe_limit=2");
                throw new AssertionError("global setting accepted");
            } catch (SQLException expected) {
                require(expected.getErrorCode() == 1235, "unexpected global error " + expected.getErrorCode());
            }
            try {
                first.prepareStatement("SELECT @@probe_limit").close();
                throw new AssertionError("server prepare unexpectedly accepted");
            } catch (SQLException expected) {
                require(expected.getErrorCode() == 1235, "unexpected prepare error " + expected.getErrorCode());
            }
            System.out.println("PASS: two connections, settings/rollback/default, TRUE conversion, string preservation, global and server prepare rejection");
        }
    }
}
