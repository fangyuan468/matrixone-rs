import java.sql.*;
import java.util.TimeZone;
public class TimestampProbe {
  static void step(Connection c, String label, String sql) { DefaultProbe.step(c,label,sql); }
  static void metadata(Connection c, String label, String sql, boolean prepared) {
    try {
      ResultSet r;
      Statement s;
      if (prepared) { PreparedStatement p = c.prepareStatement(sql); s=p; r=p.executeQuery(); }
      else { s=c.createStatement(); r=s.executeQuery(sql); }
      try (s; r) {
        ResultSetMetaData m=r.getMetaData(); StringBuilder b=new StringBuilder();
        for(int i=1;i<=m.getColumnCount();i++) { if(i>1)b.append("|"); b.append(m.getColumnTypeName(i)).append(":").append(m.getColumnType(i)).append(":").append(m.getPrecision(i)).append(":").append(m.getScale(i)); }
        System.out.println(label+"\t"+b);
      }
    } catch(SQLException e) { System.out.println(label+"\tERROR "+e.getErrorCode()+" "+e.getSQLState()+" "+e.getMessage()); }
  }
  public static void main(String[] args) throws Exception {
    TimeZone.setDefault(TimeZone.getTimeZone("UTC"));
    OwnershipProbe.port=args[0]; String password=System.getenv("PROBE_PASSWORD");
    try(Connection c=OwnershipProbe.connect(args[1],password,""); Connection peer=OwnershipProbe.connect(args[1],password,"")) {
      step(c,"database","create database tstz_lab"); step(c,"use","use tstz_lab");
      step(c,"utc","set time_zone = 'UTC'"); step(peer,"peer-utc","set time_zone = 'UTC'");
      step(c,"create","create table t (id int primary key, ts timestamp(3), dt datetime(3), d timestamp(3) default '2024-01-01 12:00:00.123')");
      step(c,"columns","show columns from t"); step(c,"create-output","show create table t");
      step(c,"insert-utc","insert into t(id,ts,dt) values(1,'2024-01-01 12:00:00.1234','2024-01-01 12:00:00.1234')");
      step(c,"select-utc","select * from t order by id");
      metadata(c,"meta-text","select ts,dt,d from t",false); metadata(c,"meta-prepared","select ts,dt,d from t",true);
      step(c,"zone-plus-eight","set time_zone = '+8:00'"); step(c,"zone-value","select @@time_zone");
      step(c,"select-plus-eight","select * from t order by id");
      step(c,"insert-plus-eight","insert into t(id,ts,dt) values(2,'2024-01-01 12:00:00.1234','2024-01-01 12:00:00.1234')");
      step(c,"rows-plus-eight","select * from t order by id");
      step(c,"predicate-plus-eight","select id from t where ts='2024-01-01 12:00:00.123' order by id");
      step(peer,"peer-rows-utc","select * from tstz_lab.t order by id");
      step(peer,"peer-predicate-utc","select id from tstz_lab.t where ts='2024-01-01 12:00:00.123' order by id");
      step(c,"zone-minus-five","set time_zone = '-05:00'"); step(c,"select-minus-five","select * from t order by id");
      step(c,"zone-invalid-neg14","set time_zone = '-14:00'"); step(c,"zone-after-invalid","select @@time_zone");
      step(c,"zone-plus14","set time_zone = '+14:00'"); step(c,"zone-plus14-value","select @@time_zone");
      step(c,"zone-shanghai","set time_zone = 'Asia/Shanghai'"); step(c,"zone-shanghai-rows","select * from t order by id");
      step(c,"zone-new-york","set time_zone = 'America/New_York'"); step(c,"zone-new-york-rows","select * from t order by id");
      step(c,"summer-insert","insert into t(id,ts) values(3,'2024-07-01 12:00:00.123')");
      step(peer,"summer-utc","select ts from tstz_lab.t where id=3");
      step(c,"spring-gap","insert into t(id,ts) values(4,'2024-03-10 02:30:00')");
      step(c,"autumn-fold","insert into t(id,ts) values(5,'2024-11-03 01:30:00')");
      step(c,"pre-epoch","insert into t(id,ts) values(6,'1960-01-01')");
      step(c,"alter-default","alter table t add column added timestamp(3) default '2024-01-01 12:00:00'");
      step(peer,"alter-default-utc","select added from tstz_lab.t where id=1");
      try (PreparedStatement insert = c.prepareStatement("insert into t(id,ts) values(?,?)")) {
        insert.setInt(1,7); insert.setString(2,"2024-07-01 12:00:00.123"); insert.executeUpdate();
        System.out.println("prepared-insert\tOK");
      } catch(SQLException e) { System.out.println("prepared-insert\tERROR "+e.getErrorCode()+" "+e.getSQLState()+" "+e.getMessage()); }
      try (PreparedStatement query = peer.prepareStatement("select ts from tstz_lab.t where id=?")) {
        query.setInt(1,7); try(ResultSet r=query.executeQuery()) {
          System.out.println("prepared-utc\t"+(r.next()?r.getString(1):"EMPTY"));
        }
      } catch(SQLException e) { System.out.println("prepared-utc\tERROR "+e.getErrorCode()+" "+e.getSQLState()+" "+e.getMessage()); }
      try (PreparedStatement insert = c.prepareStatement("insert into t(id,ts) values(?,?)")) {
        insert.setInt(1,8); insert.setTimestamp(2,Timestamp.valueOf("2024-07-01 12:00:00.123")); insert.executeUpdate();
        System.out.println("jdbc-timestamp-insert\tOK");
      } catch(SQLException e) { System.out.println("jdbc-timestamp-insert\tERROR "+e.getErrorCode()+" "+e.getSQLState()+" "+e.getMessage()); }
      step(peer,"jdbc-timestamp-utc","select ts from tstz_lab.t where id=8");
      step(c,"zone-system","set time_zone = 'SYSTEM'"); step(c,"zone-system-value","select @@time_zone");
      step(c,"default-zone","set time_zone = '+08:00'");
      step(c,"default-create","create table bound(id int primary key, ts timestamp(3) default '2024-01-01 12:00:00.123')");
      step(peer,"default-peer-insert","insert into tstz_lab.bound(id) values(1)");
      step(peer,"default-peer-read","select ts from tstz_lab.bound where id=1");
      step(c,"default-self-update","update bound set ts=ts where id=1");
      step(peer,"default-peer-after-update","select ts from tstz_lab.bound where id=1");
      step(c,"comparison-zone","set time_zone = 'UTC'");
      step(c,"comparison-create","create table cmp(id int primary key, low timestamp, high timestamp(6))");
      step(c,"comparison-insert","insert into cmp values(1,'2024-01-01 12:00:00','2024-01-01 12:00:00.499999')");
      step(c,"comparison-fraction-low","select id from cmp where low='2024-01-01 12:00:00.499999'");
      step(c,"comparison-fraction-high","select id from cmp where low='2024-01-01 12:00:00.500000'");
      step(c,"comparison-columns","select id from cmp where low<high");
    }
  }
}
