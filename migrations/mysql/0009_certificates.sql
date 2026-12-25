-- See the SQLite file for what each column is for.
--
-- ASCII, because everything here is PEM, base64 or a hostname, and 16,000
-- characters because the `Any` driver reads anything wider back as a blob.
CREATE TABLE certificates (
    id            VARCHAR(24) NOT NULL PRIMARY KEY,
    hostname      VARCHAR(255) NOT NULL,
    source        VARCHAR(16) NOT NULL,
    status        VARCHAR(16) NOT NULL DEFAULT 'pending',
    chain_pem     VARCHAR(16000) NOT NULL DEFAULT '',
    key_sealed    VARCHAR(8000) NOT NULL DEFAULT '',
    names         VARCHAR(4000) NOT NULL DEFAULT '',
    issuer        VARCHAR(255) CHARACTER SET utf8mb4 NOT NULL DEFAULT '',
    not_before    VARCHAR(32) NULL,
    not_after     VARCHAR(32) NULL,
    attempts      BIGINT NOT NULL DEFAULT 0,
    next_try_at   VARCHAR(32) NULL,
    last_error    VARCHAR(1000) CHARACTER SET utf8mb4 NULL,
    warned_at     VARCHAR(32) NULL,
    created_at    VARCHAR(32) NOT NULL,
    updated_at    VARCHAR(32) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=ascii COLLATE=ascii_general_ci;
CREATE UNIQUE INDEX certificates_hostname ON certificates (hostname, source);
