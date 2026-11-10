import java.sql.*;
public class CheckConnect {
  public static void main(String[] args) throws Exception {
    String url = "jdbc:mysql://127.0.0.1:" + args[0] + "/?useSSL=false&serverTimezone=UTC&useLocalSessionState=true&connectTimeout=1000&socketTimeout=1000";
    try (Connection c = DriverManager.getConnection(url, "root", System.getenv("PROBE_PASSWORD"))) {
      try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT 1")) { if (!rs.next()) throw new SQLException("not ready"); }
    }
  }
}
