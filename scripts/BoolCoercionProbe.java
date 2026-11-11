import java.sql.*;
public class BoolCoercionProbe {
  static void run(Connection c,String label,String sql) {System.out.print(label+" | ");NarrowIntegerProbe.run(c,sql,false);}
  public static void main(String[] args)throws Exception {
    try(Connection c=DriverManager.getConnection("jdbc:mysql://127.0.0.1:"+args[0]+"/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true",args[1],System.getenv("PROBE_PASSWORD"))) {
      run(c,"db","CREATE DATABASE boolcoercion");run(c,"use","USE boolcoercion");run(c,"create","CREATE TABLE vals(id INT PRIMARY KEY,a BOOL)");
      for(int i=-5;i<=6;i++) run(c,"literal-"+i,"INSERT INTO vals VALUES("+(i+10)+","+i+")");
      try(PreparedStatement p=c.prepareStatement("INSERT INTO vals VALUES(?,?)")) {
       if(!p.getClass().getName().endsWith("ServerPreparedStatement"))throw new IllegalStateException("not server prepared");
       for(int i=-5;i<=6;i++)try {p.setInt(1,i+30);p.setLong(2,i);p.executeUpdate();System.out.println("prepared-"+i+" | ok");}catch(SQLException e){System.out.println("prepared-"+i+" | ERR "+e.getErrorCode()+" "+e.getSQLState()+" "+e.getMessage());}
      }
      run(c,"values","SELECT id,a FROM vals ORDER BY id");
      for(String v:new String[]{"-2","-1","0","1","2","3","0.5","-0.5","'true'","'false'","'2'"}) {
       run(c,"cast-"+v,"SELECT CAST("+v+" AS BOOL)");
       run(c,"compare-"+v,"SELECT id FROM vals WHERE a="+v+" AND id<30 ORDER BY id");
      }
      run(c,"arithmetic","SELECT a,a+1 FROM vals WHERE id=11");
      run(c,"auto","CREATE TABLE autov(v BOOL AUTO_INCREMENT PRIMARY KEY)");
      run(c,"default-false","CREATE TABLE de(v BOOL DEFAULT false)");run(c,"show-default","SHOW CREATE TABLE de");
    }
  }
}
