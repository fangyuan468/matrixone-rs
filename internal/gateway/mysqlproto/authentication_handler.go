package server

// AuthenticationHandler provides user credentials and authentication lifecycle hooks.
type AuthenticationHandler interface {
	// GetCredential returns the mysql_native_password verifiers for a user.
	// Implementations must be safe for concurrent use.
	GetCredential(username string) (credential Credential, found bool, err error)

	// OnAuthSuccess is called after successful authentication, before the OK packet.
	// Return an error to reject the connection (error will be sent to client instead of OK).
	// Return nil to proceed with sending the OK packet.
	OnAuthSuccess(conn *Conn) error

	// OnAuthFailure is called after authentication fails, before the error packet.
	// Return an error to report a failed authentication-state update instead.
	OnAuthFailure(conn *Conn, err error) error
}

// Credential holds mysql_native_password verifiers for one user.
// NativeHashes are already double-SHA1 hashed. Empty client auth data is rejected;
// this server does not accept a plaintext password list.
type Credential struct {
	// NativeHashes must only be used with mysql_native_password.
	NativeHashes   [][20]byte
	AuthPluginName string
}
