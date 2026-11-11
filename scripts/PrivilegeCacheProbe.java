import java.sql.Connection;

/** Session/global variable and revocation experiment on disposable instances. */
public class PrivilegeCacheProbe {
    static void step(String label, Connection connection, String sql) {
        if (connection == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, connection, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("sys-initial-global", sys, "select @@global.enable_privilege_cache");
            step("sys-initial-session", sys, "select @@session.enable_privilege_cache");
            step("create-account", sys, "create account mcache_a admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("mcache_a:admin", "synthetic-admin", "")) {
                step("tenant-initial-global", admin, "select @@global.enable_privilege_cache");
                step("tenant-initial-session", admin, "select @@session.enable_privilege_cache");
                step("sys-global-off", sys, "set global enable_privilege_cache = off");
                step("sys-session-after-global-off", sys, "select @@session.enable_privilege_cache");
                step("sys-global-after-off", sys, "select @@global.enable_privilege_cache");
                step("sys-default-after-global-off", sys, "set session enable_privilege_cache = default");
                step("sys-session-default-after-global-off", sys, "select @@session.enable_privilege_cache");
                try (Connection sysNew = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
                    step("new-sys-session-after-off", sysNew, "select @@session.enable_privilege_cache");
                }
                step("tenant-global-after-sys-off", admin, "select @@global.enable_privilege_cache");
                step("tenant-session-after-sys-off", admin, "select @@session.enable_privilege_cache");
                try (Connection newer = OwnershipProbe.connect("mcache_a:admin", "synthetic-admin", "")) {
                    step("new-tenant-session-after-sys-off", newer, "select @@session.enable_privilege_cache");
                    step("tenant-global-off", newer, "set global enable_privilege_cache = off");
                    step("tenant-global-after-off", newer, "select @@global.enable_privilege_cache");
                    step("sys-global-after-tenant-off", sys, "select @@global.enable_privilege_cache");
                    try (Connection newest = OwnershipProbe.connect("mcache_a:admin", "synthetic-admin", "")) {
                        step("new-tenant-session-after-tenant-off", newest, "select @@session.enable_privilege_cache");
                    }
                }
                step("tenant-global-on", admin, "set global enable_privilege_cache = on");
                step("create-role", admin, "create role reader");
                step("create-user", admin, "create user reader_user identified by 'synthetic-reader' default role reader");
                step("create-db", admin, "create database d");
                step("create-table", admin, "create table d.t(id int)");
                step("insert", admin, "insert into d.t values (7)");
                step("grant-select", admin, "grant select on table d.t to reader");
                try (Connection reader = OwnershipProbe.connect("mcache_a:reader_user:reader", "synthetic-reader", "")) {
                    step("reader-initial-session", reader, "select @@session.enable_privilege_cache");
                    step("reader-warm-1", reader, "select id from d.t");
                    step("reader-warm-2", reader, "select id from d.t");
                    step("reader-begin", reader, "begin");
                    step("reader-off-in-txn", reader, "set session enable_privilege_cache = off");
                    step("reader-rollback", reader, "rollback");
                    step("reader-after-rollback", reader, "select @@session.enable_privilege_cache");
                    step("reader-on-after-rollback", reader, "set session enable_privilege_cache = on");
                    step("revoke-select", admin, "revoke select on table d.t from reader");
                    step("reader-after-revoke", reader, "select id from d.t");
                    step("reader-session-off", reader, "set session enable_privilege_cache = off");
                    step("reader-value-off", reader, "select @@session.enable_privilege_cache");
                    step("reader-after-off", reader, "select id from d.t");
                    step("regrant-select", admin, "grant select on table d.t to reader");
                    step("reader-after-regrant", reader, "select id from d.t");
                    step("reader-session-on", reader, "set session enable_privilege_cache = on");
                    step("reader-invalid-value", reader, "set session enable_privilege_cache = 2");
                    step("reader-value-after-invalid", reader, "select @@session.enable_privilege_cache");
                    step("reader-default", reader, "set session enable_privilege_cache = default");
                    step("reader-value-default", reader, "select @@session.enable_privilege_cache");
                    step("reader-global-off", reader, "set global enable_privilege_cache = off");
                    step("tenant-global-after-reader", admin, "select @@global.enable_privilege_cache");
                }
            }
            step("drop-account", sys, "drop account mcache_a");
        }
    }
}
