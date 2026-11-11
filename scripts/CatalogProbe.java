import java.sql.*;
import java.util.*;
public class CatalogProbe {
  static void step(String label,Connection c,String sql) {
    try(Statement s=c.createStatement()) {
      if (!s.execute(sql)) { System.out.println(label+"\tOK"); return; }
      try(ResultSet rs=s.getResultSet()) {
        ResultSetMetaData md=rs.getMetaData();
        List<String> rows=new ArrayList<>();
        while(rs.next() && rows.size()<30) {
          List<String> cols=new ArrayList<>();
          for(int i=1;i<=md.getColumnCount();i++) cols.add(String.valueOf(rs.getString(i)));
          rows.add(String.join("|",cols));
        }
        System.out.println(label+"\t"+(rows.isEmpty()?"EMPTY":String.join(";",rows)));
      }
    } catch(SQLException e) { System.out.println(label+"\tERROR "+e.getErrorCode()+" "+e.getSQLState()); }
  }
  public static void main(String[] args) throws Exception {
    OwnershipProbe.port=args[0];
    try(Connection root=OwnershipProbe.connect(args[1],System.getenv("PROBE_PASSWORD"),"")) {
      step("root-use",root,"use mo_catalog");
      step("root-current",root,"select database()");
      step("root-create-db",root,"create database mo_catalog");
      step("root-create-db-if",root,"create database if not exists mo_catalog");
      step("root-create-table",root,"create table mo_catalog.shadow_probe (id int)");
      step("root-read-user",root,"select user_name,status from mo_catalog.mo_user where user_name='probe_user'");
      step("root-create-role",root,"create role probe_role");
      step("root-create-user",root,"create user probe_user identified by 'synthetic-user' default role probe_role");
      step("root-user-unlocked",root,"select user_name,status from mo_catalog.mo_user where user_name='probe_user'");
      step("root-lock-user",root,"alter user probe_user lock");
      step("root-user-locked",root,"select user_name,status from mo_catalog.mo_user where user_name='probe_user'");
      step("root-unlock-user",root,"alter user probe_user unlock");
      try(Connection user=OwnershipProbe.connect("sys:probe_user:probe_role","synthetic-user","")) {
        step("user-use-no-connect",user,"use mo_catalog");
        step("user-read-no-grant",user,"select user_name,status from mo_catalog.mo_user where user_name='probe_user'");
        step("root-grant-connect",root,"grant connect on account * to probe_role");
        step("user-use-connect",user,"use mo_catalog");
        step("user-read-after-connect",user,"select user_name,status from mo_catalog.mo_user where user_name='probe_user'");
        step("root-grant-select",root,"grant select on table mo_catalog.mo_user to probe_role");
        step("user-read-after-select",user,"select user_name,status from mo_catalog.mo_user where user_name='probe_user'");
        step("root-revoke-select",root,"revoke select on table mo_catalog.mo_user from probe_role");
        step("user-read-revoked",user,"select user_name,status from mo_catalog.mo_user where user_name='probe_user'");
      }
      step("root-update",root,"update mo_catalog.mo_user set status='forbid' where user_name='probe_user'");
      step("root-delete",root,"delete from mo_catalog.mo_user where user_name='probe_user'");
      step("root-drop-table",root,"drop table mo_catalog.mo_user");
      step("root-create-account-a",root,"create account catalog_a admin_name admin identified by 'synthetic-admin'");
      step("root-create-account-b",root,"create account catalog_b admin_name admin identified by 'synthetic-admin'");
      try(Connection a=OwnershipProbe.connect("catalog_a:admin","synthetic-admin","");
          Connection b=OwnershipProbe.connect("catalog_b:admin","synthetic-admin","")) {
        step("a-create-overlap",a,"create user overlap identified by 'synthetic-user'");
        step("b-create-overlap",b,"create user overlap identified by 'synthetic-user'");
        step("a-lock-overlap",a,"alter user overlap lock");
        step("a-read-overlap",a,"select user_name,status from mo_catalog.mo_user where user_name='overlap'");
        step("b-read-overlap",b,"select user_name,status from mo_catalog.mo_user where user_name='overlap'");
        step("root-read-other-tenant",root,"select user_name,status from mo_catalog.mo_user where user_name='overlap'");
        step("a-create-table",a,"create table mo_catalog.tenant_shadow (id int)");
        step("a-update",a,"update mo_catalog.mo_user set status='unlock' where user_name='overlap'");
      }
      step("root-drop-db",root,"drop database mo_catalog");
      step("root-clean-a",root,"drop account catalog_a");
      step("root-clean-b",root,"drop account catalog_b");
      step("root-clean-user",root,"drop user probe_user");
      step("root-clean-role",root,"drop role probe_role");
    }
  }
}
