package server

// handleAuthSwitchResponse reads the client reply after the server asks it to
// switch to mysql_native_password. MySQL 8 clients start with
// caching_sha2_password and must be able to complete this switch.
func (c *Conn) handleAuthSwitchResponse() error {
	authData, err := c.readAuthSwitchRequestResponse()
	if err != nil {
		return err
	}

	return c.compareAuthData(c.authPluginName, authData)
}
