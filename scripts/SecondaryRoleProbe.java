import java.sql.Connection;

public class SecondaryRoleProbe {
    static void step(String label, Connection connection, String sql) {
        if (connection == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, connection, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account secondary_a admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("secondary_a:admin", "synthetic-admin", "")) {
                step("create-early", admin, "create role early");
                Thread.sleep(1300); // MO orders by role creation time, which has second precision.
                step("create-late", admin, "create role late");
                step("create-inherited", admin, "create role inherited");
                step("early-created", admin, "select created_time from mo_catalog.mo_role where role_name='early'");
                step("late-created", admin, "select created_time from mo_catalog.mo_role where role_name='late'");
                step("grant-inherited", admin, "grant inherited to late");
                step("grant-create", admin, "grant create database on account * to inherited");
                step("create-user", admin, "create user u identified by 'synthetic-user'");
                step("create-default-user", admin, "create user d identified by 'synthetic-user' default role early");
                step("grant-reverse-order", admin, "grant late,early to u");
                try (Connection user = OwnershipProbe.connect("secondary_a:u", "synthetic-user", "");
                     Connection peer = OwnershipProbe.connect("secondary_a:u", "synthetic-user", "");
                     Connection defaultUser = OwnershipProbe.connect("secondary_a:d", "synthetic-user", "")) {
                    step("public-create-before", user, "create database before_all");
                    step("peer-create-before", peer, "create database peer_before");
                    step("set-late", user, "set role late");
                    step("role-before-all", user, "select current_role()");
                    step("create-late-existing", user, "create database late_existing");
                    step("secondary-all", user, "set secondary role all");
                    step("role-after-all", user, "select current_role()");
                    step("all-use-secondary-owned", user, "use late_existing");
                    step("all-drop-secondary-owned", user, "drop database late_existing");
                    step("create-inherited-database", user, "create database all_owned");
                    step("create-owned-table", user, "create table all_owned.t (a int)");
                    step("insert-owned-table", user, "insert into all_owned.t values (1)");
                    step("peer-still-isolated", peer, "create database peer_during");
                    step("revoke-late", admin, "revoke late from u");
                    step("all-after-revoke", user, "create database revoked");
                    step("grant-late-again", admin, "grant late to u");
                    step("all-after-grant", user, "create database granted_again");
                    step("secondary-none", user, "set secondary role none");
                    step("role-after-none", user, "select current_role()");
                    step("none-create", user, "create database none_denied");
                    step("none-read-early-owned", user, "select * from all_owned.t");
                    step("switch-late", user, "set role late");
                    step("late-read-early-owned", user, "select * from all_owned.t");
                    step("late-drop-early-owned", user, "drop table all_owned.t");
                    step("late-create", user, "create database late_owned");
                    step("switch-early", user, "set role early");
                    step("early-drop-own-table", user, "drop table all_owned.t");
                    step("early-drop-own-database", user, "drop database all_owned");
                    step("early-drop-late-database", user, "drop database late_owned");
                    step("default-secondary-all", defaultUser, "set secondary role all");
                    step("default-secondary-none", defaultUser, "set secondary role none");
                    step("default-still-denied", defaultUser, "create database default_denied");
                    step("grant-early-create", admin, "grant create database on account * to early");
                    step("create-ordered-user", admin, "create user ordered identified by 'synthetic-user'");
                    step("grant-forward-order", admin, "grant early,late to ordered");
                    try (Connection ordered = OwnershipProbe.connect("secondary_a:ordered", "synthetic-user", "")) {
                        step("access-set-late", ordered, "set role late");
                        step("access-create-late-db", ordered, "create database late_for_all");
                        step("access-set-early", ordered, "set role early");
                        step("access-secondary-all", ordered, "set secondary role all");
                        step("access-current-role", ordered, "select current_role()");
                        step("access-use-late-db", ordered, "use late_for_all");
                        step("access-drop-late-db", ordered, "drop database late_for_all");
                        step("ordered-set-early", ordered, "set role early");
                        step("ordered-create-db", ordered, "create database ordered_db");
                        step("ordered-grant-create-table", admin, "grant create table on database ordered_db to late");
                        step("ordered-set-late", ordered, "set role late");
                        step("ordered-create-before-all", ordered, "create table ordered_db.t2 (a int)");
                        step("ordered-secondary-all", ordered, "set secondary role all");
                        step("ordered-role-after-all", ordered, "select current_role()");
                        step("ordered-create-after-all", ordered, "create table ordered_db.t3 (a int)");
                        step("ordered-switch-late", ordered, "set role late");
                        step("ordered-late-drop-after-all", ordered, "drop table ordered_db.t3");
                        step("ordered-late-drop-before-all", ordered, "drop table ordered_db.t2");
                        step("ordered-switch-early", ordered, "set role early");
                        step("ordered-early-drop-after-all", ordered, "drop table ordered_db.t3");
                    }
                }
            }
            step("drop-account", sys, "drop account secondary_a");
        }
    }
}
