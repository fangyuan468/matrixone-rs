CREATE TABLE IF NOT EXISTS moi_uc_sessions (
    session_id_hash VARCHAR(128) PRIMARY KEY,
    uc_sub VARCHAR(128) NOT NULL,
    local_principal_id VARCHAR(128) NOT NULL,
    uc_session_handle VARCHAR(128) NOT NULL DEFAULT '',
    id_token TEXT NOT NULL,
    email VARCHAR(255) NOT NULL,
    display_name VARCHAR(255) NOT NULL,
    csrf_token_hash VARCHAR(128) NOT NULL,
    revoked_at TIMESTAMP(6) NULL,
    created_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6),
    INDEX idx_moi_uc_sessions_uc_sub (uc_sub),
    INDEX idx_moi_uc_sessions_principal (local_principal_id)
)
