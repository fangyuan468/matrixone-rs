package main

import (
	"encoding/json"
	"fmt"
	"os"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
)

func main() {
	if len(os.Args) != 2 || os.Args[1] != "version" {
		fmt.Fprintln(os.Stderr, "usage: mors version (architecture stage; SQL serving is not implemented)")
		os.Exit(2)
	}
	info, err := kernel.Info()
	if err == nil {
		err = json.NewEncoder(os.Stdout).Encode(info)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
