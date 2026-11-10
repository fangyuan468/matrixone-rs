import java.sql.Connection;

public class DatabaseGrantProbe {
    static void step(String label, Connection c, String sql) {
        if (c == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, c, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account grant_a admin_name admin identified by 'synthetic-admin'");
            step("create-other-account", sys, "create account grant_b admin_name admin identified by 'synthetic-admin'");
            Connection admin = OwnershipProbe.connect("grant_a:admin", "synthetic-admin", "");
            Connection other = OwnershipProbe.connect("grant_b:admin", "synthetic-admin", "");
            step("create-roles", admin, "create role owner,worker,base");
            step("create-users", admin, "create user own identified by 'synthetic-user', work identified by 'synthetic-user'");
            step("grant-owner", admin, "grant owner to own");
            step("grant-worker", admin, "grant worker to work");
            step("grant-create-database", admin, "grant create database on account * to owner");
            Connection own = OwnershipProbe.connect("grant_a:own:owner", "synthetic-user", "");
            Connection work = OwnershipProbe.connect("grant_a:work:worker", "synthetic-user", "");
            step("owner-create-db", own, "create database grant_db");
            step("owner-create-second-db", own, "create database another_db");
            step("before-grant", work, "create table grant_db.before_t (a int)");
            step("grant-missing-db", admin, "grant create table on database missing_db to worker");
            step("grant-scoped", admin, "grant create table on database grant_db to worker");
            step("use-granted-db", work, "use grant_db");
            step("create-granted", work, "create table grant_db.worker_t (a int)");
            step("insert-owned-table", work, "insert into grant_db.worker_t values (1)");
            step("select-owned-table", work, "select * from grant_db.worker_t");
            step("create-other-db", work, "create table another_db.denied (a int)");
            step("revoke-scoped", admin, "revoke create table on database grant_db from worker");
            step("create-after-revoke", work, "create table grant_db.denied (a int)");
            step("select-after-revoke", work, "select * from grant_db.worker_t");
            step("drop-owned-after-revoke", work, "drop table grant_db.worker_t");
            step("grant-scoped-again", admin, "grant create table on database grant_db to worker");
            step("create-for-owner-drop", work, "create table grant_db.worker_t (a int)");
            step("owner-drop-table", own, "drop table grant_db.worker_t");
            step("owner-drop-database", own, "drop database grant_db");
            step("owner-recreate-database", own, "create database grant_db");
            step("create-after-recreate", work, "create table grant_db.recreated (a int)");
            step("grant-wildcard", admin, "grant create table on database * to worker");
            step("create-wildcard", work, "create table another_db.wildcard_t (a int)");
            step("revoke-wildcard", admin, "revoke create table on database * from worker");
            step("grant-star-dot-star", admin, "grant create table on database *.* to worker");
            step("create-star-dot-star", work, "create table another_db.wildcard2_t (a int)");
            step("revoke-star-dot-star", admin, "revoke create table on database *.* from worker");
            step("create-after-star-dot-star-revoke", work, "create table another_db.denied2 (a int)");
            step("cross-grant-star", admin, "grant create table on database * to worker");
            step("cross-grant-star-dot-star", admin, "grant create table on database *.* to worker");
            step("cross-revoke-other", admin, "revoke create table on database *.* from worker");
            step("create-after-cross-revoke-other", work, "create table another_db.cross_keep1 (a int)");
            step("cross-revoke-star", admin, "revoke create table on database * from worker");
            step("create-after-cross-revoke-star", work, "create table another_db.cross1 (a int)");
            step("cross-clean-star-dot-star", admin, "revoke create table on database *.* from worker");
            step("reverse-grant-star-dot-star", admin, "grant create table on database *.* to worker");
            step("reverse-grant-star", admin, "grant create table on database * to worker");
            step("reverse-revoke-other", admin, "revoke create table on database * from worker");
            step("create-after-reverse-revoke-other", work, "create table another_db.cross_keep2 (a int)");
            step("reverse-revoke-star-dot-star", admin, "revoke create table on database *.* from worker");
            step("create-after-reverse-revoke", work, "create table another_db.cross2 (a int)");
            step("reverse-clean-star", admin, "revoke create table on database * from worker");
            step("grant-base-scoped", admin, "grant create table on database another_db to base");
            step("grant-base-inherited", admin, "grant base to worker");
            step("create-inherited", work, "create table another_db.inherited_t (a int)");
            step("other-create-role", other, "create role worker");
            step("other-create-user", other, "create user work identified by 'synthetic-user'");
            step("other-grant-role", other, "grant worker to work");
            step("other-create-db", other, "create database another_db");
            Connection otherUser = OwnershipProbe.connect("grant_b:work:worker", "synthetic-user", "");
            step("cross-tenant", otherUser, "create table another_db.denied (a int)");
            for (Connection c : new Connection[]{otherUser, work, own, admin, other}) c.close();
            step("drop-account", sys, "drop account grant_a");
            step("drop-other-account", sys, "drop account grant_b");
        }
    }
}
