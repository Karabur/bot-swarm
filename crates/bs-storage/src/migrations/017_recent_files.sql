-- Files recently opened or referenced from the in-app file navigator (per Project and global).
CREATE TABLE recent_files (
    project_id TEXT NOT NULL,
    mount_id TEXT NOT NULL,
    uri TEXT NOT NULL,
    name TEXT NOT NULL,
    display_path TEXT NOT NULL,
    insert_path TEXT NOT NULL,
    mount_kind TEXT NOT NULL,
    opened_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, mount_id, uri)
);

CREATE INDEX idx_recent_files_project_opened
    ON recent_files (project_id, opened_at_ms DESC);

CREATE INDEX idx_recent_files_global_opened
    ON recent_files (opened_at_ms DESC);
