import java.sql.Connection;
import java.sql.SQLException;
public class DefaultDatabaseProbe {
  static void s(String name, Connection c, String sql) { OwnershipProbe.step(name,c,sql); }
  public static void main(String[] args) throws Exception {
    OwnershipProbe.port=args[0];
    try (Connection sys=OwnershipProbe.connect(args[1],System.getenv("PROBE_PASSWORD"),"")) {
      s("sys-initial",sys,"select database()");
      s("sys-initial-show",sys,"show tables");
      s("create-db",sys,"create database session_probe");
      s("after-create-db",sys,"select database()");
      s("missing-before-use",sys,"use absent_db");
      s("after-missing-before-use",sys,"select database()");
      s("select-existing",sys,"use session_probe");
      s("after-use",sys,"select database()");
      s("create-table",sys,"create table t (id int)");
      s("show-after-use",sys,"show tables");
      s("missing-after-use",sys,"use absent_db");
      s("after-missing-after-use",sys,"select database()");
      try (Connection initial=OwnershipProbe.connect(args[1],System.getenv("PROBE_PASSWORD"),"session_probe")) {
        s("handshake-db",initial,"select database()");
        s("handshake-show",initial,"show tables");
      }
      try (Connection fresh=OwnershipProbe.connect(args[1],System.getenv("PROBE_PASSWORD"),"")) {
        s("fresh-session",fresh,"select database()");
      }
      s("create-role",sys,"create role dbr");
      s("create-user",sys,"create user dbu identified by 'synthetic-user' default role dbr");
      try (Connection user=OwnershipProbe.connect("sys:dbu:dbr","synthetic-user","")) {
        s("user-initial",user,"select database()");
        s("user-show-before-grant",user,"show tables");
        s("grant-show",sys,"grant show tables on database * to dbr");
        s("user-denied-use",user,"use session_probe");
        s("user-after-denied",user,"select database()");
        s("user-show-after-grant",user,"show tables");
        s("grant-connect",sys,"grant connect on account * to dbr");
        s("user-use-after-connect",user,"use session_probe");
        s("user-after-use",user,"select database()");
        s("user-show-after-use",user,"show tables");
      }
      s("drop-selected",sys,"drop database session_probe");
      s("after-drop",sys,"select database()");
      s("show-after-drop",sys,"show tables");
      s("unqualified-after-drop",sys,"select * from t");
      s("cleanup-user",sys,"drop user dbu");
      s("cleanup-role",sys,"drop role dbr");
    }
  }
}
