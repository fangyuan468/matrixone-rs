package gateway

import (
	"errors"
	"testing"
	"time"

	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestJSONSpillBudgetCountsFileAndReleasesWorkRow(t *testing.T) {
	c := longDataClient(t, longDataServer(t))
	c.SetDeadline(time.Now().Add(45 * time.Second))
	for _, query := range []string{jsonFixtureCreate, jsonFixtureInsert} {
		if _, err := c.Execute(query); err != nil {
			t.Fatal(err)
		}
	}
	const held = jsonResultSpillLimit - 25*1024*1024
	jsonResultSpillBytes.Add(held)
	defer jsonResultSpillBytes.Add(-held)
	result, err := c.Execute(jsonContinuationSQL)
	if err != nil {
		t.Fatalf("25 MiB remains for the staged file: %v", err)
	}
	if result.RowNumber() != 300 {
		t.Fatalf("rows=%d want=300", result.RowNumber())
	}
	result.Close()
	if got := jsonResultSpillBytes.Load(); got != held {
		t.Fatalf("file budget retained %d bytes after close", got-held)
	}
	if _, err := c.Execute("SELECT 9"); err != nil {
		t.Fatal(err)
	}
}

func TestJSONSpillBudgetRejectsFileBeforeFirstRow(t *testing.T) {
	c := longDataClient(t, longDataServer(t))
	c.SetDeadline(time.Now().Add(45 * time.Second))
	for _, query := range []string{jsonFixtureCreate, jsonFixtureInsert} {
		if _, err := c.Execute(query); err != nil {
			t.Fatal(err)
		}
	}
	const held = jsonResultSpillLimit - 1
	jsonResultSpillBytes.Add(held)
	defer jsonResultSpillBytes.Add(-held)
	_, err := c.Execute(jsonContinuationSQL)
	var native *mysql.MyError
	if !errors.As(err, &native) || native.Code != 1037 || native.State != "HY001" {
		t.Fatalf("want pre-frame 1037/HY001, got %v", err)
	}
	if got := jsonResultSpillBytes.Load(); got != held {
		t.Fatalf("failed result leaked %d bytes", got-held)
	}
	if _, err := c.Execute("SELECT 9"); err != nil {
		t.Fatal(err)
	}
}
