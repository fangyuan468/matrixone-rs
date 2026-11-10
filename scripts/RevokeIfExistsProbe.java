import java.sql.Connection;

public class RevokeIfExistsProbe {
    static void step(String label, Connection c, String sql) {
        if (c == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, c, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("account", sys, "create account revokeprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("revokeprobe:admin", "synthetic-admin", "")) {
                step("roles", admin, "create role worker,base");
                step("user", admin, "create user work identified by 'synthetic-user' default role worker");
                step("database", admin, "create database d");
                step("table", admin, "create table d.t (a int)");
                step("seed", admin, "insert into d.t values (1)");
                try (Connection user = OwnershipProbe.connect("revokeprobe:work:worker", "synthetic-user", "")) {
                    step("grant-select", admin, "grant select on table d.t to worker");
                    step("select-before", user, "select a from d.t");
                    step("plain-mixed", admin, "revoke select on table d.t from worker,missing");
                    step("select-after-plain-mixed", user, "select a from d.t");
                    step("if-exists-mixed", admin, "revoke if exists select on table d.t from worker,missing");
                    step("select-after-if-exists", user, "select a from d.t");
                    step("grant-reversed", admin, "grant select on table d.t to worker");
                    step("if-exists-mixed-reversed", admin, "revoke if exists select on table d.t from missing,worker");
                    step("select-after-reversed", user, "select a from d.t");
                    step("if-exists-missing-table", admin, "revoke if exists select on table d.missing from worker,missing");
                    step("if-exists-missing-db", admin, "revoke if exists select on table missing.* from worker,missing");
                    step("if-exists-admin-role", admin, "revoke if exists select on table d.t from worker,accountadmin");
                    step("grant-multiple", admin, "grant select on table d.t to worker");
                    step("if-exists-multiple-privileges", admin, "revoke if exists select,insert on table d.t from missing,worker");
                    step("select-after-multiple", user, "select a from d.t");
                    step("grant-create-table", admin, "grant create table on database d to worker");
                    step("if-exists-create-table", admin, "revoke if exists create table on database d from worker,missing");
                    step("create-table-after", user, "create table d.after_revoke (a int)");
                    step("grant-show", admin, "grant show databases on account * to worker");
                    step("if-exists-show", admin, "revoke if exists show databases on account * from missing,worker");
                    step("grant-create-database", admin, "grant create database on account * to worker,base");
                    step("plain-create-database-mixed", admin, "revoke create database on account * from worker,missing");
                    step("create-database-after-plain", user, "create database retained");
                    step("if-exists-create-database", admin, "revoke if exists create database on account * from worker,missing");
                    step("create-database-after-if-exists", user, "create database denied");
                    step("grant-base-select", admin, "grant select on table d.t to base");
                    step("grant-base", admin, "grant base to worker");
                    step("inherited-before", user, "select a from d.t");
                    step("revoke-if-exists-role", admin, "revoke if exists base from worker,missing");
                    step("inherited-after", user, "select a from d.t");
                    step("revoke-if-exists-missing-source", admin, "revoke if exists missing from worker");
                    step("grant-base-to-user", admin, "grant base to work");
                    step("set-base-before", user, "set role base");
                    step("set-worker", user, "set role worker");
                    step("revoke-if-exists-user", admin, "revoke if exists base from work,missing");
                    step("set-base-after", user, "set role base");
                }
            }
            step("drop-account", sys, "drop account revokeprobe");
        }
    }
}
