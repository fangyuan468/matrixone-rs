package main

import (
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"os/signal"
	"path/filepath"
	"syscall"

	"github.com/fangyuan468/matrixone-rs/internal/compare"
)

func main() {
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, "mors-compare:", err)
		os.Exit(1)
	}
}

func run() error {
	workload := flag.String("workload", "", "stage-103 workload JSON")
	moSource := flag.String("mo-source", "", "pinned MatrixOne source checkout")
	configuration := flag.String("config", "", "two-target run configuration JSON")
	output := flag.String("output", "", "new raw report JSON path")
	validateOnly := flag.Bool("validate-only", false, "validate inputs and print the workload digest without connecting")
	readinessOnly := flag.Bool("readiness-only", false, "wait for both configured targets without running the workload")
	flag.Parse()
	if *workload == "" || *moSource == "" || (*validateOnly && *readinessOnly) ||
		(!*validateOnly && (*configuration == "" || (!*readinessOnly && *output == ""))) {
		return errorsNewUsage()
	}
	plan, err := compare.LoadPlan(*workload, *moSource)
	if err != nil {
		return err
	}
	if *validateOnly {
		return json.NewEncoder(os.Stdout).Encode(map[string]any{
			"workload_sha256": plan.Digest, "inputs": len(plan.Inputs),
			"capability_scenarios": len(plan.Capabilities), "performance_queries": len(plan.Performance),
		})
	}
	content, err := os.ReadFile(*configuration)
	if err != nil {
		return err
	}
	var config compare.Config
	if err := json.Unmarshal(content, &config); err != nil {
		return fmt.Errorf("decode run configuration: %w", err)
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	if *readinessOnly {
		return compare.WaitReady(ctx, config)
	}
	report, err := compare.Run(ctx, plan, config)
	if err != nil {
		return err
	}
	encoded, err := json.MarshalIndent(report, "", "  ")
	if err != nil {
		return err
	}
	encoded = append(encoded, '\n')
	if err := os.MkdirAll(filepath.Dir(*output), 0o755); err != nil {
		return err
	}
	file, err := os.OpenFile(*output, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o644)
	if err != nil {
		return err
	}
	if _, err := file.Write(encoded); err != nil {
		_ = file.Close()
		return err
	}
	return file.Close()
}

func errorsNewUsage() error {
	return fmt.Errorf("usage: mors-compare -workload stage103.json -mo-source /path/to/matrixone -config targets.json [-readiness-only | -output new-report.json]")
}
