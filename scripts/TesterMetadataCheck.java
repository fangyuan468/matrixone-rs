import io.mo.result.RSMetaData;

// A result with the wrong width must fail comparison, not abort the entire suite.
class TesterMetadataCheck {
    static RSMetaData metadata(int columns) {
        RSMetaData result = new RSMetaData(columns);
        for (int i = 0; i < columns; i++) {
            result.addMetaInfo("c" + i, "c" + i, java.sql.Types.INTEGER, 10, 0);
        }
        return result;
    }
    public static void main(String[] args) {
        RSMetaData one = metadata(1), two = metadata(2);
        if (one.equals(two) || two.equals(one) || one.equals((RSMetaData) null)) {
            throw new AssertionError("width mismatch accepted");
        }
        if (!one.equals(metadata(1))) {
            throw new AssertionError("equal metadata rejected");
        }
        one.setFullMetaInfo(true);
        if (one.equals(two) || !one.equals(metadata(1))) {
            throw new AssertionError("full metadata comparison changed");
        }
        System.out.println("metadata width regression passed");
    }
}
