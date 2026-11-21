package main

import (
	"bytes"
	"log"
	"os"
	"strings"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
)

func TestNonLoopbackServeRequiresExplicitOptIn(t *testing.T) {
	oldArgs := os.Args
	t.Cleanup(func() { os.Args = oldArgs })
	os.Args = []string{"mors", "serve", "--data", t.TempDir(), "--listen", "0.0.0.0:0", "--user", "root"}
	t.Setenv("MORS_PASSWORD", "synthetic")
	if err := run(); err == nil || !strings.Contains(err.Error(), "--allow-non-loopback") {
		t.Fatalf("non-loopback listen without opt-in: %v", err)
	}
}

func TestBootstrapMismatchDoesNotAnnounceReadiness(t *testing.T) {
	path := t.TempDir()
	engine, err := kernel.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := engine.InitializeBootstrap("root", [20]byte{1}); err != nil {
		t.Fatal(err)
	}
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}
	oldArgs, oldOutput := os.Args, log.Writer()
	t.Cleanup(func() { os.Args = oldArgs; log.SetOutput(oldOutput) })
	os.Args = []string{"mors", "serve", "--data", path, "--listen", "127.0.0.1:0", "--user", "other"}
	t.Setenv("MORS_PASSWORD", "synthetic")
	var output bytes.Buffer
	log.SetOutput(&output)
	if err := run(); err == nil {
		t.Fatal("mismatched bootstrap name accepted")
	}
	if strings.Contains(output.String(), "listening on") {
		t.Fatal("server announced readiness before bootstrap initialization")
	}
}
