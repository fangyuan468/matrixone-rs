import java.sql.*;
import java.util.TimeZone;

public class DatetimeProbe {
 static void run(Connection c,String sql,boolean prepared) { NarrowIntegerProbe.run(c,sql,prepared); }
 static void insertTimestamp(Connection c) throws SQLException {
  try (PreparedStatement p=c.prepareStatement("INSERT INTO dt(id,d0,d3,d6) VALUES(?,?,?,?)")) {
   if (!p.getClass().getName().endsWith("ServerPreparedStatement")) throw new IllegalStateException("not server prepared");
   Timestamp t=Timestamp.valueOf("2024-02-29 23:59:59.123456");
   p.setInt(1,9); p.setTimestamp(2,t); p.setTimestamp(3,t); p.setTimestamp(4,t); p.executeUpdate();
   System.out.println("setTimestamp\tok");
  } catch (SQLException e) { System.out.println("setTimestamp ERR "+e.getErrorCode()+" "+e.getSQLState()+" "+e.getMessage()); }
  try (PreparedStatement p=c.prepareStatement("SELECT d0,d3,d6 FROM dt WHERE id=?")) {
   p.setInt(1,9);
   try(ResultSet r=p.executeQuery()) { if(r.next()) System.out.println("getTimestamp\t"+r.getTimestamp(1)+","+r.getTimestamp(2)+","+r.getTimestamp(3)); }
  } catch (SQLException e) { System.out.println("getTimestamp ERR "+e.getErrorCode()+" "+e.getSQLState()+" "+e.getMessage()); }
 }
 public static void main(String[] args) throws Exception {
  TimeZone.setDefault(TimeZone.getTimeZone("UTC"));
  try(Connection c=DriverManager.getConnection("jdbc:mysql://127.0.0.1:"+args[0]+"/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true",args[1],System.getenv("PROBE_PASSWORD"))) {
   run(c,"CREATE DATABASE datetimeprobe",false); run(c,"USE datetimeprobe",false);
   run(c,"CREATE TABLE dt(id INT PRIMARY KEY,d0 DATETIME,d3 DATETIME(3),d6 DATETIME(6))",false);
   run(c,"DESCRIBE dt",false); run(c,"SHOW CREATE TABLE dt",false);
   run(c,"INSERT INTO dt VALUES(1,'2024-02-29 23:59:59.9999','2024-02-29 23:59:59.9995','2024-02-29 23:59:59.1234567')",false);
   run(c,"INSERT INTO dt VALUES(2,'2024-01-15','2024-01-15 12:34','20240115123456')",false);
   run(c,"INSERT INTO dt VALUES(3,'2023-02-29 01:02:03',NULL,NULL)",false);
   run(c,"INSERT INTO dt VALUES(4,20240115123456,NULL,NULL)",false);
   run(c,"INSERT INTO dt VALUES(5,NULL,NULL,NULL)",true);
   run(c,"SELECT d0,d3,d6 FROM dt ORDER BY id",false);
   run(c,"SELECT d0,d3,d6 FROM dt WHERE id=?",true);
   run(c,"SELECT MIN(d3),MAX(d6) FROM dt",false);
   run(c,"SELECT d3,COUNT(*) FROM dt GROUP BY d3 ORDER BY d3",false);
   run(c,"SELECT id FROM dt WHERE d3='2024-03-01 00:00:00.000'",false);
   run(c,"SELECT CAST('2024-01-15 12:34:56.999999' AS DATETIME(0)) AS x",false);
   run(c,"CREATE TABLE dtbad(d DATETIME(7))",false);
   run(c,"CREATE TABLE dtpk(d DATETIME(3) PRIMARY KEY)",false);
   run(c,"ALTER TABLE dt ADD d2 DATETIME(2)",false);
   insertTimestamp(c);
   run(c,"SELECT d0,d3,d6 FROM dt WHERE id=9",false);
   run(c,"SELECT d0,d3,d6 FROM dt WHERE id=9",true);
   run(c,"SELECT id FROM dt WHERE d3='2024-02-29 23:59:59.123456'",false);
   run(c,"SELECT id FROM dt WHERE d3='2024-02-29 23:59:59.123000'",false);
   run(c,"SELECT id FROM dt WHERE d3='2024-02-29 23:59:59.123500'",false);
   run(c,"SELECT id FROM dt WHERE d3='2024-02-29 23:59:59.122500'",false);
   run(c,"SELECT id FROM dt WHERE d3=d6",false);
   run(c,"SELECT CAST('2024-01-15 12:34:56.1235' AS DATETIME(3)) AS x",false);
  }
 }
}
