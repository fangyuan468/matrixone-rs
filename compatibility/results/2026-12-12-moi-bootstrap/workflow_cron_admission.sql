CREATE TABLE IF NOT EXISTS workflow_cron_admission (
    execution_id VARCHAR(64) NOT NULL PRIMARY KEY,
    workspace_id VARCHAR(64) NOT NULL,
    workflow_id VARCHAR(64) NOT NULL,
    INDEX idx_workflow_cron_admission_workflow (workspace_id, workflow_id)
);
