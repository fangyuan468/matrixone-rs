// Characterize the existing official tester comparator without changing it.
import io.mo.result.RSCell;
import java.sql.Types;
import org.apache.log4j.BasicConfigurator;
import org.apache.log4j.Level;
import org.apache.log4j.Logger;

public final class ComparatorProbe {
    private static void compare(String type, int jdbcType, String expected, String actual) {
        RSCell expectedCell = new RSCell();
        RSCell actualCell = new RSCell();
        expectedCell.setValue(expected);
        actualCell.setValue(actual);
        actualCell.setType(jdbcType);
        System.out.printf("%s\t%s\t%s\t%s%n", type, expected, actual,
                expectedCell.equals(actualCell));
    }

    public static void main(String[] args) {
        BasicConfigurator.configure();
        Logger.getRootLogger().setLevel(Level.OFF);
        int[] types = {Types.FLOAT, Types.REAL, Types.DOUBLE, Types.DECIMAL,
                Types.BIGINT, Types.VARCHAR, Types.INTEGER};
        String[] names = {"FLOAT", "REAL", "DOUBLE", "DECIMAL", "BIGINT", "VARCHAR", "INTEGER"};
        for (int i = 0; i < types.length; i++) {
            compare(names[i], types[i], "-1", "-999");
            compare(names[i], types[i], "-1", "999");
            compare(names[i], types[i], "1", "999");
        }
        compare("DOUBLE", Types.DOUBLE, "1e100", "1.0000000000000002e100");
        compare("DOUBLE", Types.DOUBLE, "null", "999");
    }
}
