package io.mo.db;

import java.lang.reflect.Proxy;
import java.sql.Connection;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;

class TesterCleanupCheck {
    public static void main(String[] args) throws ReflectiveOperationException {
        List<String> executed = new ArrayList<>();
        Statement statement = (Statement) Proxy.newProxyInstance(Statement.class.getClassLoader(),
                new Class<?>[]{Statement.class}, (proxy, method, arguments) -> switch (method.getName()) {
                    case "execute" -> {
                        executed.add((String) arguments[0]);
                        yield false;
                    }
                    case "getUpdateCount" -> 0;
                    case "close" -> null;
                    default -> throw new AssertionError(method.getName());
                });
        Connection connection = (Connection) Proxy.newProxyInstance(Connection.class.getClassLoader(),
                new Class<?>[]{Connection.class}, (proxy, method, arguments) -> {
                    if (method.getName().equals("createStatement")) {
                        return statement;
                    }
                    throw new AssertionError(method.getName());
                });
        var constructor = Executor.class.getDeclaredConstructor(ConnectionManager.class);
        constructor.setAccessible(true);
        Executor executor = constructor.newInstance((ConnectionManager) null);
        executor.dropTestDB(connection, "information_schema");
        executor.dropTestDB(connection, "INFORMATION_SCHEMA");
        executor.dropTestDB(connection, "information_schema_fixture");
        if (!executed.equals(List.of("drop database IF EXISTS `information_schema_fixture`;"))) {
            throw new AssertionError("unexpected per-file cleanup SQL: " + executed);
        }
        System.out.println("built-in database cleanup regression passed");
    }
}
