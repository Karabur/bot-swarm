-- Results of the Core LLM security review of external packages. A package installed from a
-- `.zip` or Git runs as trusted code only while its file tree hash has a passing review here.
CREATE TABLE package_reviews (
    package_id TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    verdict TEXT NOT NULL CHECK (verdict IN ('pass', 'fail')),
    model TEXT NOT NULL,
    report_json TEXT NOT NULL,
    reviewed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (package_id, content_sha256)
);

CREATE INDEX idx_package_reviews_reviewed ON package_reviews (package_id, reviewed_at_ms);
