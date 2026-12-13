package server

import (
	"fmt"

	"github.com/go-mysql-org/go-mysql/mysql"
)

type AuthenticationProvider interface {
	Authenticate(c *Conn, authPluginName string, clientAuthData []byte) error
	Validate(authPluginName string) bool
}

type DefaultAuthenticationProvider struct{}

func (d *DefaultAuthenticationProvider) Authenticate(c *Conn, authPluginName string, clientAuthData []byte) error {
	if authPluginName != mysql.AUTH_NATIVE_PASSWORD {
		return fmt.Errorf("unknown authentication plugin name '%s'", authPluginName)
	}
	return c.compareNativePasswordAuthData(clientAuthData, c.credential)
}

func (d *DefaultAuthenticationProvider) Validate(authPluginName string) bool {
	return isAuthMethodSupported(authPluginName)
}
