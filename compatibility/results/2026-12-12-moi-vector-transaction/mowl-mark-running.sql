CREATE TABLE mowl_workflow_cases(id VARCHAR(64) PRIMARY KEY, scheduler_visible BOOL, case_start_state VARCHAR(24));
CREATE TABLE mowl_case_status(case_id VARCHAR(64) PRIMARY KEY, status INT, updated_at DATETIME(6));
INSERT INTO mowl_workflow_cases VALUES ('ready',TRUE,'started'),('hidden',FALSE,'started'),('pending',TRUE,'pending'),('done',TRUE,'started');
INSERT INTO mowl_case_status(case_id,status) VALUES ('ready',2),('hidden',2),('pending',2),('missing',2),('done',6);
BEGIN;
SELECT id FROM mowl_workflow_cases WHERE id='ready' LIMIT 1 FOR UPDATE;
UPDATE mowl_case_status SET status=3, updated_at='2026-01-01 01:02:03.123456'
WHERE case_id='ready' AND status IN (2,3,4)
AND EXISTS (SELECT 1 FROM mowl_workflow_cases
            WHERE mowl_workflow_cases.id = mowl_case_status.case_id
              AND mowl_workflow_cases.scheduler_visible = TRUE
              AND mowl_workflow_cases.case_start_state = 'started');
SELECT case_id,status FROM mowl_case_status ORDER BY case_id;
ROLLBACK;
SELECT case_id,status FROM mowl_case_status ORDER BY case_id;
