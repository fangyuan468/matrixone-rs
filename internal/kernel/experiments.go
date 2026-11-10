//go:build experiments

package kernel

/*
#include "experiments.h"
*/
import "C"

import (
	"errors"
	"runtime"
	"sync"
	"unsafe"
)

func labSum(values []uint64) uint64 {
	var ptr *C.uint64_t
	if len(values) != 0 {
		ptr = (*C.uint64_t)(unsafe.Pointer(&values[0]))
	}
	var out C.uint64_t
	if C.mors_lab_sum(ptr, C.size_t(len(values)), &out) != 0 {
		panic("invalid sum arguments")
	}
	runtime.KeepAlive(values)
	return uint64(out)
}

// The RWMutex permits concurrent Run/Cancel but excludes Free until both finish.
type labOperation struct {
	mu  sync.RWMutex
	ptr unsafe.Pointer
}

func newLabOperation() *labOperation { return &labOperation{ptr: C.mors_lab_cancel_new()} }

func (op *labOperation) run(rounds uint64) (bool, error) {
	op.mu.RLock()
	defer op.mu.RUnlock()
	if op.ptr == nil {
		return false, errors.New("closed operation")
	}
	code := C.mors_lab_run(op.ptr, C.uint64_t(rounds))
	if code < 0 {
		return false, errors.New("invalid handle")
	}
	return code == 1, nil
}

func (op *labOperation) cancel() {
	op.mu.RLock()
	defer op.mu.RUnlock()
	if op.ptr != nil {
		C.mors_lab_cancel(op.ptr)
	}
}

func (op *labOperation) started() bool {
	op.mu.RLock()
	defer op.mu.RUnlock()
	return op.ptr != nil && bool(C.mors_lab_started(op.ptr))
}

func (op *labOperation) close() {
	// Signal before waiting for the write lock: an active run holds a read lock.
	op.cancel()
	op.mu.Lock()
	defer op.mu.Unlock()
	if op.ptr != nil {
		C.mors_lab_cancel_free(op.ptr)
		op.ptr = nil
	}
}
