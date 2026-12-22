//go:build c09baseline

package kernel

/*
#include "mors.h"
*/
import "C"

import "unsafe"

// This file is compiled only by the opt-in baseline runner. It keeps cgo out
// of the _test.go package files because the repository's Go toolchain rejects
// cgo imports in test files during package builds.
type c09NativeBuffer struct {
	data       unsafe.Pointer
	length     int
	status     int32
	structSize uint32
	token      uint64
}

func c09NativeCall(input []byte) c09NativeBuffer {
	buffer := C.mors_call((*C.uint8_t)(unsafe.Pointer(&input[0])), C.uint64_t(len(input)))
	return c09NativeBuffer{
		data:       unsafe.Pointer(buffer.data),
		length:     int(buffer.len),
		status:     int32(buffer.status),
		structSize: uint32(buffer.struct_size),
		token:      uint64(buffer.token),
	}
}

func c09NativeCopy(buffer c09NativeBuffer) []byte {
	return C.GoBytes(buffer.data, C.int(buffer.length))
}

func c09NativeFree(buffer c09NativeBuffer) {
	C.mors_buffer_free(C.uint64_t(buffer.token))
}

func c09NativeBufferSize() uint32 {
	return uint32(C.sizeof_MorsBuffer)
}
