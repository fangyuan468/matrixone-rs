package gateway

import (
	"database/sql"
	"testing"
)

func TestUnicodeIdentifiersOrdinaryPreparedAndUTF8Labels(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE DATABASE `ＤＢ`")
	execSQL(t, db, "CREATE TABLE `ｄｂ`.`Ｔ１`(`Ｃ１` INT PRIMARY KEY, `姓名` VARCHAR(30), INDEX `索引`(`姓名`))")
	if _, err := db.Exec("INSERT INTO `ＤＢ`.`ｔ１` VALUES(?,?)", 1, "你好"); err != nil {
		t.Fatal(err)
	}
	query := "SELECT `Ｃ１` AS `原值`, REVERSE(`姓名`) AS `逆序` FROM `ＤＢ`.`Ｔ１` WHERE `ｃ１`=1"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			stmt, e := db.Prepare(query)
			if e != nil {
				t.Fatal(e)
			}
			defer stmt.Close()
			rows, err = stmt.Query()
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.Columns()
		if err != nil || len(columns) != 2 || columns[0] != "原值" || columns[1] != "逆序" {
			t.Fatalf("prepared=%v labels=%v err=%v", prepared, columns, err)
		}
		types, err := rows.ColumnTypes()
		if err != nil || types[0].DatabaseTypeName() != "INT" || types[1].DatabaseTypeName() != "VARCHAR" {
			t.Fatalf("prepared=%v metadata=%v err=%v", prepared, types, err)
		}
		var id int
		var value string
		if !rows.Next() {
			t.Fatalf("missing row: %v", rows.Err())
		}
		if err = rows.Scan(&id, &value); err != nil || id != 1 || value != "好你" {
			t.Fatalf("prepared=%v row=%d,%q err=%v", prepared, id, value, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatalf("extra row or read error: %v", rows.Err())
		}
		rows.Close()
	}
}
