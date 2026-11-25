package gateway

import (
	"reflect"
	"testing"
)

func TestCorrelatedExistsFilterThroughMySQL(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	for _, statement := range []string{
		"CREATE TABLE semi_outer(seq INT, k INT)",
		"CREATE TABLE semi_inner(k INT, flag INT)",
		"INSERT INTO semi_outer VALUES(1,1),(2,1),(3,2),(4,3),(5,NULL)",
		"INSERT INTO semi_inner VALUES(1,1),(1,1),(2,0),(NULL,1)",
	} {
		execSQL(t, db, statement)
	}
	for _, test := range []struct {
		query string
		want  []int
	}{
		{"SELECT o.seq FROM semi_outer o WHERE EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq", []int{1, 2}},
		{"SELECT o.seq FROM semi_outer o WHERE NOT EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq", []int{3, 4, 5}},
	} {
		rows, err := db.Query(test.query)
		if err != nil {
			t.Fatal(err)
		}
		var got []int
		for rows.Next() {
			var value int
			if err := rows.Scan(&value); err != nil {
				t.Fatal(err)
			}
			got = append(got, value)
		}
		if err := rows.Err(); err != nil {
			t.Fatal(err)
		}
		if err := rows.Close(); err != nil {
			t.Fatal(err)
		}
		if !reflect.DeepEqual(got, test.want) {
			t.Fatalf("%s: got %v, want %v", test.query, got, test.want)
		}
	}
}
