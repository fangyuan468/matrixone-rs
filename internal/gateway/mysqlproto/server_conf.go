package server

import (
	"fmt"
	"sync/atomic"

	"github.com/go-mysql-org/go-mysql/mysql"
)

// userConfigurableServerCapabilities lists handshake flags that may be toggled
// via SetCapability. Other flags are fixed by server construction.
const userConfigurableServerCapabilities = mysql.CLIENT_LOCAL_FILES |
	mysql.CLIENT_MULTI_RESULTS |
	mysql.CLIENT_PS_MULTI_RESULTS

// Server is the MySQL handshake configuration for this process.
//
// Only mysql_native_password is implemented. Clients that begin with another
// plugin are asked to switch during the handshake. TLS and the caching_sha2 /
// sha256 full-auth plugins are not offered.
type Server struct {
	serverVersion     string
	capability        uint32
	collationID       uint8
	defaultAuthMethod string
	authProvider      AuthenticationProvider
}

// NewServer builds a handshake config. defaultAuthMethod must be mysql_native_password.
func NewServer(serverVersion string, collationID uint8, defaultAuthMethod string) *Server {
	authProvider := &DefaultAuthenticationProvider{}
	if !authProvider.Validate(defaultAuthMethod) {
		panic(fmt.Sprintf("server authentication method '%s' is not supported", defaultAuthMethod))
	}

	capFlag := mysql.CLIENT_LONG_PASSWORD | mysql.CLIENT_LONG_FLAG | mysql.CLIENT_CONNECT_WITH_DB | mysql.CLIENT_PROTOCOL_41 |
		mysql.CLIENT_TRANSACTIONS | mysql.CLIENT_INTERACTIVE | mysql.CLIENT_SECURE_CONNECTION | mysql.CLIENT_PLUGIN_AUTH | mysql.CLIENT_CONNECT_ATTRS |
		mysql.CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA | mysql.CLIENT_SESSION_TRACK |
		mysql.CLIENT_MULTI_RESULTS | mysql.CLIENT_PS_MULTI_RESULTS
	return &Server{
		serverVersion:     serverVersion,
		capability:        capFlag,
		collationID:       collationID,
		defaultAuthMethod: defaultAuthMethod,
		authProvider:      authProvider,
	}
}

func isAuthMethodSupported(authMethod string) bool {
	return authMethod == mysql.AUTH_NATIVE_PASSWORD
}

// Capability returns the capability flags advertised in the initial handshake.
func (s *Server) Capability() uint32 {
	return atomic.LoadUint32(&s.capability)
}

// SetCapability enables additional server capabilities advertised in the handshake.
// Only CLIENT_LOCAL_FILES, CLIENT_MULTI_RESULTS, and CLIENT_PS_MULTI_RESULTS may
// be set; other flags are managed by server construction.
func (s *Server) SetCapability(capability uint32) error {
	if err := validateUserConfigurableCapability(capability); err != nil {
		return err
	}
	for {
		old := atomic.LoadUint32(&s.capability)
		if atomic.CompareAndSwapUint32(&s.capability, old, old|capability) {
			break
		}
	}
	return nil
}

func validateUserConfigurableCapability(capability uint32) error {
	if capability == 0 {
		return fmt.Errorf("capability must not be zero")
	}
	if invalid := capability &^ userConfigurableServerCapabilities; invalid != 0 {
		return fmt.Errorf("server capability %#x contains non-user-configurable flags %#x; only CLIENT_LOCAL_FILES, CLIENT_MULTI_RESULTS, and CLIENT_PS_MULTI_RESULTS are supported", capability, invalid)
	}
	return nil
}
