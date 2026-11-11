import java.sql.*;
import java.util.*;

public class DefaultProbe {
    static void step(Connection c, String label, String sql) {
        try (Statement s = c.createStatement()) {
            if (!s.execute(sql)) { System.out.println(label + "\tOK"); return; }
            try (ResultSet r = s.getResultSet()) {
                int cols = r.getMetaData().getColumnCount();
                List<String> rows = new ArrayList<>();
                while (r.next()) {
                    List<String> cells = new ArrayList<>();
                    for (int i = 1; i <= cols; i++) {
                        String value = r.getString(i);
                        cells.add(value == null ? "<NULL>" : value.replace("\n", "\\n"));
                    }
                    rows.add(String.join("|", cells));
                }
                System.out.println(label + "\t" + String.join(";", rows));
            }
        } catch (SQLException e) {
            System.out.println(label + "\tERROR " + e.getErrorCode() + " " + e.getSQLState() + " " + e.getMessage());
        }
    }
    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection c = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step(c,"database", "create database defaults_lab");
            step(c,"use", "use defaults_lab");
            step(c,"create", "create table t (id int primary key, a int not null default 7, b varchar(20) default 'abc', c decimal(8,2) default -1.25, d date default '2020-02-29', e datetime(3) default '2020-02-29 23:59:59.9995')");
            step(c,"omitted", "insert into t(id) values (1)");
            step(c,"show-row", "select * from t");
            step(c,"explicit-null-required", "insert into t(id,a) values (2,null)");
            step(c,"explicit-null-optional", "insert into t(id,b) values (2,null)");
            step(c,"explicit-default", "insert into t values(3,default,default,default,default,default)");
            step(c,"rows", "select * from t order by id");
            step(c,"update-default", "update t set a=default,b=default where id=2");
            step(c,"add-not-null-default", "alter table t add column g int not null default 9");
            step(c,"add-nullable-default", "alter table t add column h varchar(10) default 'xyz' after a");
            step(c,"altered-rows", "select * from t order by id");
            step(c,"show-columns", "show columns from t");
            step(c,"show-create", "show create table t");
            step(c,"bad-default-null", "create table bad_null(a int not null default null)");
            step(c,"bad-default-type", "create table bad_type(a int default 'abc')");
            step(c,"duplicate-default", "create table bad_duplicate(a int default 1 default 2)");
            step(c,"default-missing-not-null", "create table required_value(id int primary key, a int not null, b int)");
            step(c,"update-missing-not-null-empty", "update required_value set a=default where id=1");
            step(c,"update-missing-nullable-empty", "update required_value set b=default where id=1");
            step(c,"insert-missing-not-null", "insert into required_value(id) values (1)");
            step(c,"insert-explicit-default-not-null", "insert into required_value(id,a) values (1,default)");
            step(c,"insert-explicit-null-not-null", "insert into required_value(id,a) values (1,null)");
            step(c,"auto-default", "create table auto_default(id int primary key auto_increment default 10)");
            try (PreparedStatement p = c.prepareStatement("insert into t(id) values (?)")) {
                p.setInt(1, 4);
                p.executeUpdate();
                System.out.println("prepared-insert\tOK");
            } catch (SQLException e) {
                System.out.println("prepared-insert\tERROR " + e.getErrorCode() + " " + e.getSQLState() + " " + e.getMessage());
            }
            step(c,"prepared-row", "select * from t where id=4");
        }
    }
}
