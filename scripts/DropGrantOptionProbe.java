import java.sql.Connection;

/** Delete privilege and delegation experiment against disposable instances. */
public class DropGrantOptionProbe {
    static void step(String label, Connection connection, String sql) {
        if (connection == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, connection, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account mdrop_a admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("mdrop_a:admin", "synthetic-admin", "")) {
                step("create-roles", admin, "create role delegator,inheritor,recipient,leaf,brancher");
                step("create-actor", admin, "create user actor identified by 'synthetic-actor' default role inheritor");
                step("create-receiver", admin, "create user receiver identified by 'synthetic-receiver' default role recipient");
                step("grant-inheritance", admin, "grant delegator to inheritor");
                step("create-d", admin, "create database d");
                step("create-d2", admin, "create database d2");
                step("create-d3", admin, "create database d3");
                step("create-d4", admin, "create database d4");
                step("create-d5", admin, "create database d5");
                step("create-d-t1", admin, "create table d.t1(a int)");
                step("create-d-t2", admin, "create table d.t2(a int)");
                step("create-d-t3", admin, "create table d.t3(a int)");
                step("create-d2-t1", admin, "create table d2.t1(a int)");
                step("invalid-drop-db-scope", admin, "grant drop database on database * to delegator");
                step("invalid-drop-table-scope", admin, "grant drop table on account * to delegator");
                try (Connection actor = OwnershipProbe.connect("mdrop_a:actor:inheritor", "synthetic-actor", "");
                     Connection receiver = OwnershipProbe.connect("mdrop_a:receiver:recipient", "synthetic-receiver", "")) {
                    step("drop-db-denied", actor, "drop database d5");
                    step("drop-db-if-exists-denied", actor, "drop database if exists missing_db");
                    step("drop-table-denied", actor, "drop table d.t1");
                    step("grant-db-plain", admin, "grant drop database on account * to delegator");
                    step("inherited-drop-db", actor, "drop database d3");
                    step("db-plain-cannot-delegate", actor, "grant drop database on account * to recipient");
                    step("grant-db-option", admin, "grant drop database on account * to delegator with grant option");
                    step("db-inherited-delegate-option", actor, "grant drop database on account * to recipient with grant option");
                    step("grant-inheritance-option", admin, "grant delegator to inheritor with grant option");
                    step("db-option-path-delegate", actor, "grant drop database on account * to recipient with grant option");
                    step("clear-db-recipient", admin, "revoke drop database on account * from recipient");
                    step("downgrade-inheritance", admin, "grant delegator to inheritor");
                    step("remove-direct-path", admin, "revoke delegator from inheritor");
                    step("grant-first-path-option", admin, "grant brancher to inheritor with grant option");
                    step("grant-second-path-plain", admin, "grant delegator to brancher");
                    step("db-chain-plain-denied", actor, "grant drop database on account * to recipient");
                    step("grant-second-path-option", admin, "grant delegator to brancher with grant option");
                    step("db-chain-option-delegate", actor, "grant drop database on account * to recipient");
                    step("clear-db-chain-recipient", admin, "revoke drop database on account * from recipient");
                    step("remove-first-path", admin, "revoke brancher from inheritor");
                    step("restore-plain-inheritance", admin, "grant delegator to inheritor");
                    step("grant-db-secondary-role", admin, "grant delegator to actor");
                    step("enable-secondary", actor, "set secondary role all");
                    step("db-secondary-delegate-option", actor, "grant drop database on account * to leaf");
                    step("disable-secondary", actor, "set secondary role none");
                    step("grant-db-direct-option", admin, "grant drop database on account * to inheritor with grant option");
                    step("db-direct-delegate-option", actor, "grant drop database on account * to recipient with grant option");
                    step("receiver-drop-db", receiver, "drop database d4");
                    step("receiver-regrant-db", receiver, "grant drop database on account * to leaf");
                    step("revoke-db-upstream", admin, "revoke drop database on account * from delegator");
                    step("revoke-db-direct", admin, "revoke drop database on account * from inheritor");
                    step("actor-db-after-revoke", actor, "drop database d5");
                    step("receiver-db-after-upstream", receiver, "drop database d5");
                    step("receiver-db-regrant-after-upstream", receiver, "grant drop database on account * to leaf");
                    step("revoke-db-recipient", admin, "revoke drop database on account * from recipient");
                    step("receiver-db-after-revoke", receiver, "drop database if exists missing_db");
                    step("grant-table-plain", admin, "grant drop table on database d to delegator");
                    step("inherited-drop-table", actor, "drop table d.t1");
                    step("wrong-db-drop-table", actor, "drop table d2.t1");
                    step("table-plain-cannot-delegate", actor, "grant drop table on database d to recipient");
                    step("grant-table-option", admin, "grant drop table on database d to delegator with grant option");
                    step("table-scoped-cannot-grant-wildcard", actor, "grant drop table on database * to recipient");
                    step("table-delegate-option", actor, "grant drop table on database d to recipient with grant option");
                    step("receiver-drop-table", receiver, "drop table d.t2");
                    step("receiver-regrant-table", receiver, "grant drop table on database d to leaf");
                    step("revoke-table-upstream", admin, "revoke drop table on database d from delegator");
                    step("actor-table-after-revoke", actor, "drop table d.t3");
                    step("receiver-table-after-upstream", receiver, "drop table d.t3");
                    step("receiver-table-regrant-after-upstream", receiver, "grant drop table on database d to leaf");
                    step("revoke-table-recipient", admin, "revoke drop table on database d from recipient");
                    step("receiver-table-after-revoke", receiver, "drop table if exists d.missing_table");
                }
            }
            step("drop-account", sys, "drop account mdrop_a");
        }
    }
}
