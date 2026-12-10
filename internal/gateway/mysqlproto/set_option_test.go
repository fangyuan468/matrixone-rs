package server

import (
	"bytes"
	"fmt"
	"testing"

	"github.com/go-mysql-org/go-mysql/mysql"
	"github.com/go-mysql-org/go-mysql/packet"
)

func TestSetOptionAcknowledgesWithoutEnablingMultiStatements(t *testing.T) {
	for _, initial := range []uint32{0, mysql.CLIENT_MULTI_STATEMENTS} {
		for _, tc := range []struct {
			name    string
			data    []byte
			cleared bool
		}{
			{"on", []byte{0, 0}, false},
			{"off", []byte{1, 0}, true},
			{"unknown", []byte{2, 0}, false},
			{"missing", nil, false},
			{"short-off", []byte{1}, false},
			{"off-with-suffix", []byte{1, 0, 9}, true},
			{"nonzero-high-byte", []byte{1, 1}, false},
		} {
			t.Run(fmt.Sprintf("%t/%s", initial != 0, tc.name), func(t *testing.T) {
				const unchanged = mysql.CLIENT_PROTOCOL_41 | mysql.CLIENT_MULTI_RESULTS
				const status = mysql.SERVER_STATUS_IN_TRANS | mysql.SERVER_STATUS_AUTOCOMMIT
				input := []byte{byte(1 + len(tc.data)), 0, 0, 0, mysql.COM_SET_OPTION}
				transport := &commandDeadlineConn{input: bytes.NewReader(append(input, tc.data...))}
				wire := &Conn{Conn: packet.NewTLSConn(transport), h: EmptyHandler{}, capability: unchanged | initial, status: status}
				if err := wire.HandleCommand(); err != nil {
					t.Fatal(err)
				}
				wantPacket := []byte{7, 0, 0, 1, mysql.OK_HEADER, 0, 0, byte(status), 0, 0, 0}
				if got := transport.output.Bytes(); !bytes.Equal(got, wantPacket) {
					t.Fatalf("response = %x, want %x", got, wantPacket)
				}
				wantCapability := unchanged | initial
				if tc.cleared {
					wantCapability &^= mysql.CLIENT_MULTI_STATEMENTS
				}
				if got := wire.Capability(); got != wantCapability {
					t.Fatalf("capability = %#x, want %#x", got, wantCapability)
				}
			})
		}
	}
}
