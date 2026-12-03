-- One executor at a time per workflow run (review-3 P2). The holder renews the lease while it
-- runs; an executor that died stops renewing and another one can take the run after expiry.
ALTER TABLE workflow_runs ADD COLUMN lease_owner TEXT;
ALTER TABLE workflow_runs ADD COLUMN lease_expires_at_ms INTEGER;
