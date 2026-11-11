import java.sql.*;

public class BoolProbe {
  static void run(Connection c, String label, String sql, boolean prepared) {
    System.out.print(label + " | ");
    NarrowIntegerProbe.run(c, sql, prepared);
  }
  static void setBoolean(Connection c) {
    try (PreparedStatement p=c.prepareStatement("INSERT INTO vals(id,a,b) VALUES(?,?,?)")) {
      if (!p.getClass().getName().endsWith("ServerPreparedStatement")) throw new IllegalStateException("not server prepared");
      p.setInt(1,10); p.setBoolean(2,true); p.setBoolean(3,false); p.executeUpdate();
      System.out.println("bind-bool | ok");
    } catch (SQLException e) { System.out.println("bind-bool | ERR "+e.getErrorCode()+" "+e.getSQLState()+" "+e.getMessage()); }
    try (PreparedStatement p=c.prepareStatement("SELECT a,b FROM vals WHERE id=?")) {
      p.setInt(1,10);
      try (ResultSet r=p.executeQuery()) { if(r.next()) System.out.println("get-bool | "+r.getBoolean(1)+","+r.getBoolean(2)+","+r.getString(1)+","+r.getString(2)+","+r.getMetaData().getColumnType(1)+","+r.getMetaData().getPrecision(1)); }
    } catch (SQLException e) { System.out.println("get-bool | ERR "+e.getErrorCode()+" "+e.getSQLState()+" "+e.getMessage()); }
  }
  public static void main(String[] args) throws Exception {
    try(Connection c=DriverManager.getConnection("jdbc:mysql://127.0.0.1:"+args[0]+"/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true",args[1],System.getenv("PROBE_PASSWORD"))) {
      run(c,"db","CREATE DATABASE boolprobe",false); run(c,"use","USE boolprobe",false);
      run(c,"create","CREATE TABLE vals(id INT PRIMARY KEY,a BOOL,b BOOLEAN)",false);
      run(c,"describe","DESCRIBE vals",false); run(c,"show","SHOW CREATE TABLE vals",false);
      run(c,"zero-one","INSERT INTO vals VALUES(1,0,1)",false);
      run(c,"true-false","INSERT INTO vals VALUES(2,true,false)",false);
      run(c,"two-negative","INSERT INTO vals VALUES(3,2,-1)",false);
      run(c,"negative-two","INSERT INTO vals VALUES(4,-2,42)",false);
      run(c,"string-bool","INSERT INTO vals VALUES(5,'true','false')",false);
      run(c,"string-digits","INSERT INTO vals VALUES(6,'1','0')",false);
      run(c,"string-invalid","INSERT INTO vals VALUES(7,'abc',NULL)",false);
      run(c,"floats","INSERT INTO vals VALUES(8,0.0,0.5)",false);
      run(c,"nulls","INSERT INTO vals VALUES(9,NULL,NULL)",false);
      run(c,"select-text","SELECT id,a,b FROM vals ORDER BY id",false);
      run(c,"select-prepared","SELECT id,a,b FROM vals ORDER BY id",true);
      run(c,"unary-signs","SELECT -a,+a FROM vals WHERE id=2",false);
      run(c,"unary-minus","SELECT -a FROM vals WHERE id=2",false);
      run(c,"unary-plus","SELECT +a FROM vals WHERE id=2",false);
      run(c,"where-column","SELECT id FROM vals WHERE a ORDER BY id",false);
      run(c,"compare-one","SELECT id FROM vals WHERE a=1 ORDER BY id",false);
      run(c,"compare-two","SELECT id FROM vals WHERE a=2 ORDER BY id",false);
      run(c,"compare-true","SELECT id FROM vals WHERE a=true ORDER BY id",false);
      run(c,"group","SELECT a,COUNT(*) FROM vals GROUP BY a ORDER BY a",false);
      run(c,"minmax","SELECT MIN(a),MAX(b) FROM vals",false);
      run(c,"pk","CREATE TABLE pk(a BOOL PRIMARY KEY)",false);
      run(c,"pk-insert","INSERT INTO pk VALUES(0),(1)",false);
      run(c,"pk-duplicate","INSERT INTO pk VALUES(2)",false);
      run(c,"default","ALTER TABLE vals ADD COLUMN x BOOL DEFAULT true",false);
      run(c,"select-default","SELECT id,x FROM vals WHERE id=1",false);
      setBoolean(c);
    }
  }
}
