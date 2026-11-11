import java.sql.Connection;

/** Synthetic delegation experiment against disposable instances. */
public class GrantOptionProbe {
    static void step(String label, Connection connection, String sql) {
        if (connection == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, connection, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account moption_a admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("moption_a:admin", "synthetic-admin", "")) {
                step("create-roles", admin, "create role delegator,inheritor,recipient,leaf,leaf2,special,delegated");
                step("create-actor", admin, "create user actor identified by 'synthetic-actor' default role inheritor");
                step("create-receiver", admin, "create user receiver identified by 'synthetic-receiver' default role recipient");
                step("create-database", admin, "create database d");
                step("grant-inheritance", admin, "grant delegator to inheritor");
                step("grant-plain", admin, "grant create table on database * to delegator");
                try (Connection actor = OwnershipProbe.connect("moption_a:actor:inheritor", "synthetic-actor", "");
                     Connection receiver = OwnershipProbe.connect("moption_a:receiver:recipient", "synthetic-receiver", "")) {
                    step("inherited-create", actor, "create table d.before_wgo(a int)");
                    step("no-option-delegate", actor, "grant create table on database * to recipient");
                    step("grant-scoped-option", admin, "grant create table on database d to inheritor with grant option");
                    step("scoped-cannot-grant-global", actor, "grant create table on database * to recipient");
                    step("scoped-can-grant-local", actor, "grant create table on database d to recipient");
                    step("clear-scoped-recipient", admin, "revoke create table on database d from recipient");
                    step("clear-scoped-option", admin, "revoke create table on database d from inheritor");
                    step("upgrade-option", admin, "grant create table on database * to delegator with grant option");
                    step("delegate-without-option", actor, "grant create table on database * to recipient");
                    step("recipient-create", receiver, "create table d.recipient_table(a int)");
                    step("recipient-cannot-regrant", receiver, "grant create table on database * to leaf");
                    step("delegate-with-option", actor, "grant create table on database * to recipient with grant option");
                    step("recipient-regrants", receiver, "grant create table on database * to leaf");
                    step("revoke-upstream", admin, "revoke create table on database * from delegator");
                    step("actor-cannot-regrant-after-revoke", actor, "grant create table on database * to leaf2");
                    step("actor-cannot-create-after-revoke", actor, "create table d.revoked(a int)");
                    step("recipient-create-after-upstream-revoke", receiver, "create table d.still_allowed(a int)");
                    step("recipient-regrant-after-upstream-revoke", receiver, "grant create table on database * to leaf2");
                    step("downgrade-recipient", admin, "grant create table on database * to recipient");
                    step("recipient-cannot-regrant-after-downgrade", receiver, "grant create table on database * to delegator");
                    step("grant-role-without-option", admin, "grant delegated to inheritor");
                    step("role-cannot-regrant", actor, "grant delegated to recipient");
                    step("upgrade-role-option", admin, "grant delegated to inheritor with grant option");
                    step("role-regrant", actor, "grant delegated to recipient");
                    step("revoke-role-upstream", admin, "revoke delegated from inheritor");
                    step("role-cannot-regrant-after-revoke", actor, "grant delegated to leaf");
                    step("direct-role-option", admin, "grant special to actor with grant option");
                    step("direct-role-none", actor, "grant special to leaf");
                    step("enable-secondary", actor, "set secondary role all");
                    step("direct-role-all", actor, "grant special to leaf");
                }
            }
            step("drop-account", sys, "drop account moption_a");
        }
    }
}
