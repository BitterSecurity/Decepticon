CREATE TABLE IF NOT EXISTS decepticon_artifact_workspace (
    installation_id text NOT NULL,
    engagement_id text NOT NULL,
    workspace_path text NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    registry text NOT NULL,
    migration_sources text NOT NULL,
    PRIMARY KEY (installation_id, engagement_id, workspace_path)
);

CREATE TABLE IF NOT EXISTS decepticon_artifact_operation (
    installation_id text NOT NULL,
    engagement_id text NOT NULL,
    workspace_path text NOT NULL,
    operation_key text NOT NULL,
    payload_sha256 text NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    registry text NOT NULL,
    PRIMARY KEY (installation_id, engagement_id, workspace_path, operation_key),
    FOREIGN KEY (installation_id, engagement_id, workspace_path)
        REFERENCES decepticon_artifact_workspace
        (installation_id, engagement_id, workspace_path)
        ON DELETE RESTRICT
);

ALTER TABLE decepticon_artifact_workspace
    ADD COLUMN IF NOT EXISTS ready_revision bigint NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS decepticon_artifact_publication (
    installation_id text NOT NULL,
    engagement_id text NOT NULL,
    workspace_path text NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    registry text NOT NULL,
    manifest text NOT NULL,
    manifest_sha256 text NOT NULL,
    status text NOT NULL CHECK (status IN ('pending', 'ready')),
    PRIMARY KEY (installation_id, engagement_id, workspace_path, revision),
    FOREIGN KEY (installation_id, engagement_id, workspace_path)
        REFERENCES decepticon_artifact_workspace
        (installation_id, engagement_id, workspace_path)
        ON DELETE RESTRICT
);

CREATE UNIQUE INDEX IF NOT EXISTS decepticon_artifact_operation_revision_idx
    ON decepticon_artifact_operation
    (installation_id, engagement_id, workspace_path, revision);
