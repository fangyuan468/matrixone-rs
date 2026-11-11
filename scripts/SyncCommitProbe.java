import java.sql.Connection;
public class SyncCommitProbe {
  static void s(String name, Connection c, String sql) {
    try (java.sql.Statement statement = c.createStatement()) {
      String value = "OK";
      if (statement.execute(sql)) try (java.sql.ResultSet rows = statement.getResultSet()) {
        value = rows.next() ? String.valueOf(rows.getString(1)) : "EMPTY";
      }
      System.out.println(name + "\t" + value.replace("\n", "\\n").replace("\t", "\\t"));
    } catch (java.sql.SQLException e) {
      System.out.println(name + "\tERROR " + e.getErrorCode() + " " + e.getSQLState());
    }
  }
  public static void main(String[] args) throws Exception {
    OwnershipProbe.port=args[0];
    try(Connection root=OwnershipProbe.connect(args[1],System.getenv("PROBE_PASSWORD"),"");
        Connection observer=OwnershipProbe.connect(args[1],System.getenv("PROBE_PASSWORD"),"")) {
      s("initial",root,"select mo_ctl('cn','synccommit','')");
      s("upper-case",root,"select mo_ctl('CN','SYNCCOMMIT','')");
      s("dn-service",root,"select mo_ctl('dn','synccommit','')");
      s("parameter",root,"select mo_ctl('cn','synccommit','abc')");
      s("bad-service",root,"select mo_ctl('nope','synccommit','')");
      s("bad-command",root,"select mo_ctl('cn','unknown','')");
      s("null-service",root,"select mo_ctl(null,'synccommit','')");
      s("create-db",root,"create database sync_probe");
      s("create-table",root,"create table sync_probe.t (id int)");
      s("first-write",root,"insert into sync_probe.t values (42)");
      s("observer-barrier",observer,"select mo_ctl('cn','synccommit','')");
      s("observer-visible",observer,"select id from sync_probe.t");
      s("begin",root,"begin");
      s("uncommitted-write",root,"insert into sync_probe.t values (99)");
      s("own-barrier-in-tx",root,"select mo_ctl('cn','synccommit','')");
      s("own-uncommitted",root,"select id from sync_probe.t where id=99");
      s("observer-barrier-in-tx",observer,"select mo_ctl('cn','synccommit','')");
      s("observer-uncommitted",observer,"select id from sync_probe.t where id=99");
      s("rollback",root,"rollback");
      s("create-role",root,"create role sr");
      s("create-user",root,"create user su identified by 'synthetic-user' default role sr");
      try(Connection user=OwnershipProbe.connect("sys:su:sr","synthetic-user","")) {
        s("ordinary-user",user,"select mo_ctl('cn','synccommit','')");
      }
      s("create-account",root,"create account sa admin_name admin identified by 'synthetic-admin'");
      try(Connection admin=OwnershipProbe.connect("sa:admin","synthetic-admin","")) {
        s("tenant-admin",admin,"select mo_ctl('cn','synccommit','')");
      }
      s("drop-account",root,"drop account sa");
      s("drop-user",root,"drop user su");
      s("drop-role",root,"drop role sr");
      s("drop-db",root,"drop database sync_probe");
    }
  }
}
