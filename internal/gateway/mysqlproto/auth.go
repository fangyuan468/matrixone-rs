package server

import (
	"crypto/sha1"
	"errors"
	"fmt"

	"github.com/go-mysql-org/go-mysql/mysql"
)

var (
	ErrAccessDenied           = errors.New("access denied")
	ErrAccessDeniedNoPassword = fmt.Errorf("%w without password", ErrAccessDenied)
)

// isEmptyPassword returns true if the auth data represents an empty password.
// Some clients send an empty packet (len == 0), while others (e.g. MySQL's libmysql)
// send a single null byte. This matches MySQL server's own handling:
// if (!pkt_len || (pkt_len == 1 && *pkt == 0))
// https://github.com/mysql/mysql-server/blob/8.0/sql/auth/sql_authentication.cc
func isEmptyPassword(authData []byte) bool {
	return len(authData) == 0 || (len(authData) == 1 && authData[0] == 0)
}

func (c *Conn) compareAuthData(authPluginName string, clientAuthData []byte) error {
	if authPluginName != c.credential.AuthPluginName {
		err := c.writeAuthSwitchRequest(c.credential.AuthPluginName)
		if err != nil {
			return err
		}
		return c.handleAuthSwitchResponse()
	}

	return c.serverConf.authProvider.Authenticate(c, authPluginName, clientAuthData)
}

func (c *Conn) acquireCredential() error {
	if len(c.credential.NativeHashes) > 0 {
		return nil
	}
	credential, found, err := c.authHandler.GetCredential(c.user)
	if err != nil {
		return err
	}
	if !found || len(credential.NativeHashes) == 0 {
		return mysql.NewDefaultError(mysql.ER_NO_SUCH_USER, c.user, c.RemoteAddr().String())
	}
	if credential.AuthPluginName != mysql.AUTH_NATIVE_PASSWORD {
		return errors.New("native password verifier requires mysql_native_password")
	}
	c.credential = credential
	return nil
}

func (c *Conn) compareNativePasswordAuthData(clientAuthData []byte, credential Credential) error {
	// Stored verifiers are double-SHA1 hashes. An empty client token is not a
	// scramble, and this server does not keep a plaintext password to compare.
	if isEmptyPassword(clientAuthData) {
		return ErrAccessDeniedNoPassword
	}

	if len(clientAuthData) != sha1.Size {
		return ErrAccessDenied
	}
	for _, hash := range credential.NativeHashes {
		if mysql.CompareNativePassword(clientAuthData, hash[:], c.salt) {
			return nil
		}
	}
	return ErrAccessDenied
}
