package server

import (
	"fmt"

	"github.com/go-mysql-org/go-mysql/mysql"
)

// EmptyHandler satisfies Handler for protocol tests that override one method.
type EmptyHandler struct{}

func (EmptyHandler) UseDB(string) error { return nil }

func (EmptyHandler) HandleQuery(string) (*mysql.Result, error) {
	return nil, fmt.Errorf("not supported now")
}

func (EmptyHandler) HandleFieldList(string, string) ([]*mysql.Field, error) {
	return nil, fmt.Errorf("not supported now")
}

func (EmptyHandler) HandleStmtPrepare(string) (int, int, any, error) {
	return 0, 0, nil, fmt.Errorf("not supported now")
}

func (EmptyHandler) HandleStmtExecute(any, string, []any) (*mysql.Result, error) {
	return nil, fmt.Errorf("not supported now")
}

func (EmptyHandler) HandleStmtClose(any) error { return nil }

func (EmptyHandler) HandleOtherCommand(byte, []byte) error {
	return mysql.NewError(mysql.ER_UNKNOWN_ERROR, "command is not supported now")
}
