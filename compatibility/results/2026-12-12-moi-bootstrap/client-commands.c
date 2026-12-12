#include <mysql.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void report(const char *cmd, int failed, MYSQL *db) {
    printf("%s\t%s\t%u\t%s\n", cmd, failed ? "error" : "ok",
           failed ? mysql_errno(db) : 0, failed ? mysql_sqlstate(db) : "00000");
}

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    MYSQL *db = mysql_init(NULL);
    if (!mysql_real_connect(db, "127.0.0.1", "root", getenv("PROBE_PASSWORD"),
                            NULL, atoi(argv[1]), NULL, 0)) return 3;
    puts("command\tresult\tcode_or_count\tstate_or_value");
    if (mysql_query(db,"CREATE DATABASE IF NOT EXISTS protocol_parity_fixture")) return 4;
    report("COM_INIT_DB", mysql_select_db(db,"protocol_parity_fixture"), db);
    if (mysql_query(db,"CREATE TABLE IF NOT EXISTS chunks(id INT PRIMARY KEY, v VARCHAR(64))")) return 5;
    if (mysql_query(db,"DELETE FROM chunks")) return 6;
    report("COM_PING",mysql_ping(db),db);
    report("COM_SET_OPTION off",mysql_set_server_option(db,MYSQL_OPTION_MULTI_STATEMENTS_OFF),db);
    MYSQL_RES *fields=mysql_list_fields(db,"chunks",NULL);
    if (fields) {
        printf("COM_FIELD_LIST\tok\t%u\tfields\n",mysql_num_fields(fields));
        mysql_free_result(fields);
    } else report("COM_FIELD_LIST",1,db);
    MYSQL_STMT *stmt=mysql_stmt_init(db);
    const char *sql="INSERT INTO chunks(id,v) VALUES (1,?)";
    int failed=mysql_stmt_prepare(stmt,sql,strlen(sql));
    report("COM_STMT_PREPARE",failed,db);
    if (!failed) {
        MYSQL_BIND bind={0};
        bind.buffer_type=MYSQL_TYPE_STRING;
        char empty=0;
        bind.buffer=&empty;
        if (mysql_stmt_bind_param(stmt,&bind)) return 7;
        report("COM_STMT_SEND_LONG_DATA part1",mysql_stmt_send_long_data(stmt,0,"first",5),db);
        report("COM_STMT_SEND_LONG_DATA part2",mysql_stmt_send_long_data(stmt,0,"second",6),db);
        report("COM_STMT_EXECUTE",mysql_stmt_execute(stmt),db);
        report("COM_STMT_RESET",mysql_stmt_reset(stmt),db);
    }
    report("COM_STMT_CLOSE",mysql_stmt_close(stmt),db);
    if (mysql_query(db,"SELECT v FROM chunks ORDER BY id")) return 8;
    MYSQL_RES *result=mysql_store_result(db);
    if (!result) return 9;
    MYSQL_ROW row=mysql_fetch_row(result);
    printf("COM_QUERY persisted chunk\tok\t%llu\t%s\n",mysql_num_rows(result),
           row && row[0] ? row[0] : "(empty)");
    mysql_free_result(result);
    mysql_close(db);
    puts("COM_QUIT\tclient closed\t0\tserver cleanup unobserved");
    return 0;
}
