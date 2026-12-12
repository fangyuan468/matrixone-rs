// Package kernel is the application's only entry point into the Rust kernel.
package kernel

/*
#cgo CFLAGS: -I${SRCDIR}/../../api/native
#cgo LDFLAGS: ${SRCDIR}/../../target/release/libmors_bridge.a
#cgo darwin LDFLAGS: -framework CoreFoundation -framework Security
#cgo darwin LDFLAGS: -lc++
#cgo linux LDFLAGS: -lstdc++
#cgo linux LDFLAGS: -ldl -lpthread -lm
#include "mors.h"
*/
import "C"

import "fmt"

type BuildInfo struct {
	Version     string `json:"kernel_version"`
	ABIMajor    uint32 `json:"abi_major"`
	ABIMinor    uint32 `json:"abi_minor"`
	FeatureBits uint64 `json:"feature_bits"`
	Stage       string `json:"stage"`
}

func Info() (BuildInfo, error) {
	v := uint32(C.mors_abi_version())
	if v>>16 != 15 {
		return BuildInfo{}, fmt.Errorf("unsupported kernel ABI major: %d", v>>16)
	}
	if v&0xffff < 2 {
		return BuildInfo{}, fmt.Errorf("unsupported kernel ABI minor: %d (requires 15.2)", v&0xffff)
	}
	return BuildInfo{Version: C.GoString(C.mors_kernel_version()), ABIMajor: v >> 16,
		ABIMinor: v & 0xffff, FeatureBits: uint64(C.mors_feature_bits()), Stage: "local-alpha"}, nil
}
