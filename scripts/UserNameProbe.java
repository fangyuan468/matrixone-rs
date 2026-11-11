import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;

public class UserNameProbe {
    static final List<Connection> opened = new ArrayList<>();

    static void step(String label, Connection c, String sql) {
        if (c == null) {
            System.out.println(label + "\tNOT_EXECUTED");
            return;
        }
        try (Statement s = c.createStatement()) {
            s.execute(sql);
            System.out.println(label + "\tOK");
        } catch (SQLException e) {
            System.out.println(label + "\tERROR " + e.getErrorCode() + " " + e.getSQLState() + " " + e.getMessage());
        }
    }

    static void login(String label, String user) {
        try {
            Connection c = OwnershipProbe.connect(user, "synthetic-user", "");
            opened.add(c);
            System.out.println(label + "\tOK");
        } catch (SQLException e) {
            System.out.println(label + "\tERROR " + e.getErrorCode() + " " + e.getSQLState());
        }
    }

    static String ident(String value) {
        return "`" + value.replace("`", "``") + "`";
    }

    static void create(String label, Connection c, String value) {
        step(label, c, "create user " + ident(value) + " identified by 'synthetic-user'");
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "");
        step("create-account", sys, "create account names_a admin_name admin identified by 'synthetic-admin'");
        Connection admin = OwnershipProbe.connect("names_a:admin", "synthetic-admin", "");
        step("role", admin, "create role names_role");
        create("mixed-create", admin, "MiX$Tag");
        login("mixed-login-lower", "names_a:mix$tag");
        login("mixed-login-original", "names_a:MiX$Tag");
        login("mixed-login-upper", "names_a:MIX$TAG");
        create("mixed-duplicate", admin, "MIX$TAG");
        step("mixed-grant", admin, "grant names_role to `MIX$Tag`");
        login("mixed-role-lower", "names_a:mix$tag:names_role");
        step("mixed-lock", admin, "alter user `mIx$TaG` lock");
        login("mixed-locked-lower", "names_a:mix$tag");
        login("mixed-locked-original", "names_a:MiX$Tag");
        step("mixed-unlock", admin, "alter user `MIX$TAG` unlock");
        login("mixed-unlocked", "names_a:mix$tag");
        step("mixed-drop", admin, "drop user `mIx$TaG`");
        login("mixed-after-drop", "names_a:mix$tag");

        step("single-quoted-create", admin, "create user 'Quoted$Name' identified by 'synthetic-user'");
        login("single-quoted-lower", "names_a:quoted$name");
        login("single-quoted-original", "names_a:Quoted$Name");
        step("single-quoted-lock", admin, "alter user 'Quoted$Name' lock");
        login("single-quoted-locked", "names_a:Quoted$Name");
        step("single-quoted-unlock", admin, "alter user 'Quoted$Name' unlock");
        step("single-quoted-drop", admin, "drop user 'Quoted$Name'");
        step("bare-dollar-create", admin, "create user bare$tag identified by 'synthetic-user'");
        login("bare-dollar-login", "names_a:bare$tag");
        step("bare-dollar-drop", admin, "drop user bare$tag");

        String[][] names = {
            {"leading-digit", "9abc"}, {"dollar", "_De4$6Rj"}, {"dash", "dash-name"},
            {"dot", "dot.name"}, {"plus", "plus+name"}, {"slash", "slash/name"},
            {"at", "at@name"}, {"unicode", "用户甲"}, {"unicode-case", "ÄName"},
            {"emoji", "😀name"}, {"unicode-expansion", "İName"}, {"unicode-sigma", "ΟΣ"},
            {"inside-space", "space name"}, {"trim-space", "  trimname  "},
            {"colon", "colon:name"}, {"hash", "hash#name"}, {"backtick", "back`tick"},
            {"apostrophe", "single'quote"}, {"doublequote", "double\"quote"}, {"empty", ""}
        };
        for (String[] item : names) create("create-" + item[0], admin, item[1]);
        for (String[] item : names) login("login-" + item[0], "names_a:" + item[1]);
        login("login-dollar-lower", "names_a:_de4$6rj");
        login("login-trim-normalized", "names_a:trimname");
        login("login-unicode-lower", "names_a:äname");
        login("login-expansion-simple", "names_a:iname");
        login("login-expansion-full", "names_a:i\u0307name");
        login("login-sigma-simple", "names_a:οσ");
        login("login-sigma-final", "names_a:ος");
        create("length-128", admin, "x".repeat(128));
        create("length-129", admin, "y".repeat(129));
        create("length-300", admin, "z".repeat(300));
        create("length-301", admin, "w".repeat(301));
        create("length-cjk-300", admin, "界".repeat(300));
        create("length-cjk-301", admin, "界".repeat(301));
        create("length-cjk-301-distinct", admin, "国".repeat(301));
        create("length-emoji-300", admin, "😀".repeat(300));
        create("length-emoji-301", admin, "😀".repeat(301));
        create("length-emoji-301-distinct", admin, "🚀".repeat(301));
        String upperBoot = args[1].toUpperCase(java.util.Locale.ROOT);
        step("bootstrap-case-create", sys, "create user '" + upperBoot + "' identified by 'synthetic-user'");
        login("bootstrap-case-login", "sys:" + upperBoot);
        step("bootstrap-case-drop", sys, "drop user '" + upperBoot + "'");
        step("system-dollar-create", sys, "create user `Sys$Name` identified by 'synthetic-user'");
        login("system-dollar-login-lower", "sys:sys$name");
        login("system-dollar-login-original", "sys:Sys$Name");
        step("system-dollar-drop", sys, "drop user `sys$name`");
        for (Connection c : opened) c.close();
        admin.close();
        step("drop-account", sys, "drop account names_a");
        sys.close();
    }
}
