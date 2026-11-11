import java.sql.*;
import java.math.BigDecimal;
public class Unsigned64Discovery {
    static void run(Connection c, String sql, boolean prep) {
        NarrowIntegerProbe.run(c,sql,prep);
    }
    static void param(Connection c, String sql, Object val, String label) {
        try (PreparedStatement p=c.prepareStatement(sql)) {
            p.setObject(1,val);
            boolean rows=p.execute();
            System.out.print("param "+label+" "+sql+"\t");
            if(!rows) { System.out.println("ok"); return; }
            try(ResultSet r=p.getResultSet()) {
                ResultSetMetaData m=r.getMetaData();
                System.out.print("["+m.getColumnType(1)+","+m.getPrecision(1)+","+m.isSigned(1)+"]");
                while(r.next()) System.out.print("{"+r.getString(1)+"}");
                System.out.println();
            }
        } catch(SQLException e) {
            System.out.println("param "+label+" "+sql+"\tERR "+e.getErrorCode()+" "+e.getSQLState()+" "+e.getMessage().replace('\n',' '));
        }
    }
    public static void main(String[] args) throws Exception {
        try(Connection c=DriverManager.getConnection("jdbc:mysql://127.0.0.1:"+args[0]+"/?useSSL=false&serverTimezone=UTC&useServerPrepStmts=true",args[1],System.getenv("PROBE_PASSWORD"))) {
            run(c,"CREATE DATABASE u64probe",false); run(c,"USE u64probe",false);
            run(c,"CREATE TABLE u(id BIGINT UNSIGNED PRIMARY KEY, n BIGINT UNSIGNED DEFAULT 18446744073709551615)",false);
            run(c,"DESCRIBE u",false); run(c,"SHOW CREATE TABLE u",false);
            run(c,"INSERT INTO u(id) VALUES (0),(1),(9223372036854775807),(9223372036854775808),(18446744073709551615)",false);
            run(c,"SELECT id,n FROM u ORDER BY id",false); run(c,"SELECT id,n FROM u ORDER BY id",true);
            run(c,"SELECT id FROM u WHERE id=18446744073709551615",false);
            run(c,"SELECT id FROM u WHERE id='18446744073709551615'",false);
            run(c,"SELECT MIN(id),MAX(id),COUNT(*) FROM u",false);
            run(c,"SELECT id,COUNT(*) FROM u GROUP BY id ORDER BY id",false);
            run(c,"INSERT INTO u VALUES (18446744073709551616,0)",false);
            run(c,"INSERT INTO u VALUES (-1,0)",false);
            run(c,"INSERT INTO u VALUES (18446744073709551615,0)",false);
            run(c,"UPDATE u SET n=18446744073709551614 WHERE id=18446744073709551615",false);
            run(c,"SELECT n FROM u WHERE id=18446744073709551615",false);
            param(c,"SELECT id FROM u WHERE id=?",new BigDecimal("18446744073709551615"),"decimalmax");
            param(c,"SELECT id FROM u WHERE id=?","18446744073709551615","stringmax");
            param(c,"INSERT INTO u VALUES (?,0)",new BigDecimal("18446744073709551614"),"decimalmaxminus1");
            param(c,"INSERT INTO u VALUES (?,0)","9223372036854775809","stringi64plus2");
            run(c,"SELECT id FROM u ORDER BY id",false);
            run(c,"DELETE FROM u WHERE id=18446744073709551615",false);
            run(c,"SELECT id FROM u ORDER BY id",false);
            run(c,"CREATE TABLE ai(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY)",false);
            run(c,"INSERT INTO ai VALUES(18446744073709551614)",false);
            run(c,"INSERT INTO ai VALUES(NULL)",false);
            run(c,"INSERT INTO ai VALUES(NULL)",false);
            run(c,"SELECT * FROM ai ORDER BY id",false);
            run(c,"SELECT 9223372036854775808,18446744073709551615",false);
            run(c,"SELECT CAST(18446744073709551615 AS UNSIGNED)",false);
        }
    }
}
