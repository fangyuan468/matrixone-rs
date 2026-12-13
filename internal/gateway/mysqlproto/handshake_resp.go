package server

import (
	"bytes"
	"encoding/binary"
	"fmt"

	"github.com/go-mysql-org/go-mysql/mysql"
)

func (c *Conn) readHandshakeResponse() error {
	data, pos, err := c.readFirstPart()
	if err != nil {
		return err
	}
	if pos, err = c.readUserName(data, pos); err != nil {
		return err
	}
	authData, authLen, pos, err := c.readAuthData(data, pos)
	if err != nil {
		return err
	}

	pos += authLen

	if pos, err = c.readDb(data, pos); err != nil {
		return err
	}

	if _, err = c.readPluginName(data, pos); err != nil {
		return err
	}

	cont, err := c.handleAuthMatch()
	if err != nil {
		return err
	}
	if !cont {
		return nil
	}

	// Connection attributes are not consulted. They remain in this packet.
	return c.compareAuthData(c.authPluginName, authData)
}

func (c *Conn) readFirstPart() ([]byte, int, error) {
	data, err := c.ReadPacket()
	if err != nil {
		return nil, 0, err
	}

	return c.decodeFirstPart(data)
}

func (c *Conn) decodeFirstPart(data []byte) (newData []byte, pos int, err error) {
	// prevent 'panic: runtime error: index out of range' error
	defer func() {
		if recover() != nil {
			err = mysql.NewDefaultError(mysql.ER_HANDSHAKE_ERROR)
		}
	}()

	// check CLIENT_PROTOCOL_41
	if uint32(binary.LittleEndian.Uint16(data[:2]))&mysql.CLIENT_PROTOCOL_41 == 0 {
		return nil, 0, fmt.Errorf("CLIENT_PROTOCOL_41 compatible client is required")
	}

	// capability
	c.capability = binary.LittleEndian.Uint32(data[:4])
	if c.capability&mysql.CLIENT_SECURE_CONNECTION == 0 {
		return nil, 0, fmt.Errorf("CLIENT_SECURE_CONNECTION compatible client is required")
	}
	pos += 4

	// skip max packet size
	pos += 4

	// skip the connection's default character set
	pos++

	// skip reserved 23[00]
	pos += 23

	// SSLRequest is the capability header alone. This server does not upgrade to TLS.
	if len(data) == (4 + 4 + 1 + 23) {
		return nil, 0, fmt.Errorf("The host '%s' does not support SSL connections", c.RemoteAddr().String())
	}
	return data, pos, nil
}

func (c *Conn) readUserName(data []byte, pos int) (int, error) {
	if pos > len(data) {
		return 0, mysql.NewDefaultError(mysql.ER_HANDSHAKE_ERROR)
	}
	idx := bytes.IndexByte(data[pos:], 0x00)
	if idx < 0 {
		return 0, mysql.NewDefaultError(mysql.ER_HANDSHAKE_ERROR)
	}
	// user name
	user := string(data[pos : pos+idx])
	pos += idx + 1
	c.user = user
	return pos, nil
}

func (c *Conn) readDb(data []byte, pos int) (int, error) {
	if c.capability&mysql.CLIENT_CONNECT_WITH_DB != 0 {
		if len(data[pos:]) == 0 {
			return pos, nil
		}

		idx := bytes.IndexByte(data[pos:], 0x00)
		if idx < 0 {
			return 0, mysql.NewDefaultError(mysql.ER_HANDSHAKE_ERROR)
		}
		db := string(data[pos : pos+idx])
		pos += idx + 1

		if err := c.h.UseDB(db); err != nil {
			return 0, err
		}
	}
	return pos, nil
}

func (c *Conn) readPluginName(data []byte, pos int) (int, error) {
	if c.capability&mysql.CLIENT_PLUGIN_AUTH != 0 {
		if pos > len(data) {
			return 0, mysql.NewDefaultError(mysql.ER_HANDSHAKE_ERROR)
		}
		idx := bytes.IndexByte(data[pos:], 0x00)
		if idx < 0 {
			// malformed: CLIENT_PLUGIN_AUTH set but auth plugin name
			// is not NUL-terminated
			return 0, mysql.NewDefaultError(mysql.ER_HANDSHAKE_ERROR)
		}
		c.authPluginName = string(data[pos : pos+idx])
		pos += idx + 1
	} else {
		// The method used is Native Authentication if both CLIENT_PROTOCOL_41 and CLIENT_SECURE_CONNECTION are set,
		// but CLIENT_PLUGIN_AUTH is not set, so we fallback to 'mysql_native_password'
		c.authPluginName = mysql.AUTH_NATIVE_PASSWORD
	}
	return pos, nil
}

func (c *Conn) readAuthData(data []byte, pos int) (auth []byte, authLen int, newPos int, err error) {
	// prevent 'panic: runtime error: index out of range' error
	defer func() {
		if recover() != nil {
			err = mysql.NewDefaultError(mysql.ER_HANDSHAKE_ERROR)
		}
	}()

	// length encoded data
	if c.capability&mysql.CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA != 0 {
		authData, isNULL, readBytes, err := mysql.LengthEncodedString(data[pos:])
		if err != nil {
			return nil, 0, 0, err
		}
		if isNULL {
			// no auth length and no auth data, just \NUL, considered invalid auth data, and reject connection as MySQL does
			return nil, 0, 0, mysql.NewDefaultError(mysql.ER_ACCESS_DENIED_ERROR,
				c.user, c.RemoteAddr().String(), mysql.MySQLErrName[mysql.ER_NO])
		}
		auth = authData
		authLen = readBytes
	} else {
		// CLIENT_SECURE_CONNECTION is required by decodeFirstPart, so the
		// NUL-terminated legacy auth tail is unreachable.
		authLen = int(data[pos])
		pos++
		auth = data[pos : pos+authLen]
	}
	return auth, authLen, pos, nil
}

func (c *Conn) handleAuthMatch() (bool, error) {
	// if the client responds the handshake with a different auth method, the server will send the AuthSwitchRequest packet
	// to the client to ask the client to switch.
	if err := c.acquireCredential(); err != nil {
		return false, err
	}

	if c.authPluginName != c.credential.AuthPluginName {
		if err := c.writeAuthSwitchRequest(c.credential.AuthPluginName); err != nil {
			return false, err
		}
		// handle AuthSwitchResponse
		return false, c.handleAuthSwitchResponse()
	}
	return true, nil
}
