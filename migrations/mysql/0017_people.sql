-- How somebody proves it is them, after the password. For both populations.
CREATE TABLE second_steps (
    -- 'staff' | 'account', as in sessions.
    subject_type  VARCHAR(16) NOT NULL,
    subject_id    VARCHAR(24) NOT NULL,
    -- The authenticator app's secret, sealed.
    secret        VARCHAR(1000) NOT NULL,
    -- NULL until the first correct code.
    confirmed_at  VARCHAR(32) NULL,
    -- The last half minute a code was used for, so that none works twice.
    last_step     BIGINT NOT NULL DEFAULT 0,
    -- SHA-256 of the recovery codes that are left, as JSON.
    recovery      VARCHAR(2000) NOT NULL DEFAULT '[]',
    created_at    VARCHAR(32) NOT NULL,
    PRIMARY KEY (subject_type, subject_id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE passkeys (
    id             VARCHAR(24) PRIMARY KEY,
    subject_type   VARCHAR(16) NOT NULL,
    subject_id     VARCHAR(24) NOT NULL,
    -- base64url, and its SHA-256 to find it by.
    credential_id    VARCHAR(2000) NOT NULL,
    credential_hash  VARCHAR(64) NOT NULL,
    -- SubjectPublicKeyInfo, base64.
    public_key     VARCHAR(2000) NOT NULL,
    alg            BIGINT NOT NULL,
    counter        BIGINT NOT NULL DEFAULT 0,
    name           VARCHAR(255) NOT NULL DEFAULT '',
    created_at     VARCHAR(32) NOT NULL,
    last_used_at   VARCHAR(32) NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE UNIQUE INDEX passkeys_credential ON passkeys (credential_hash);
CREATE INDEX passkeys_subject ON passkeys (subject_type, subject_id);

-- 1 for a session that began with more than a password.
ALTER TABLE sessions ADD COLUMN strong BIGINT NOT NULL DEFAULT 0;

-- What somebody on the staff may do less than their role: {"money": "look"}.
ALTER TABLE staff ADD COLUMN areas VARCHAR(1000) NULL;

-- 0 for a customer who does not want advice by email.
ALTER TABLE accounts ADD COLUMN tips BIGINT NOT NULL DEFAULT 1;

-- Who else may work in an account, or on one site of it.
CREATE TABLE team (
    id           VARCHAR(24) PRIMARY KEY,
    account_id   VARCHAR(24) NOT NULL,
    -- NULL is every site and the account itself.
    tenant_id    VARCHAR(24) NULL,
    email        VARCHAR(255) NOT NULL,
    -- Their own account, once they said yes.
    member_id    VARCHAR(24) NULL,
    -- owner | billing | developer | viewer
    role         VARCHAR(32) NOT NULL,
    invited_by   VARCHAR(64) NOT NULL DEFAULT '',
    created_at   VARCHAR(32) NOT NULL,
    accepted_at  VARCHAR(32) NULL,
    FOREIGN KEY (account_id) REFERENCES accounts(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX team_account ON team (account_id);
CREATE INDEX team_member ON team (member_id);

CREATE TABLE help_requests (
    id           VARCHAR(24) PRIMARY KEY,
    number       BIGINT NOT NULL,
    account_id   VARCHAR(24) NOT NULL,
    tenant_id    VARCHAR(24) NULL,
    opened_by    VARCHAR(32) NOT NULL,
    subject      VARCHAR(255) NOT NULL,
    -- open: ours to answer | waiting: theirs | closed
    state        VARCHAR(32) NOT NULL DEFAULT 'open',
    assigned_to  VARCHAR(32) NULL,
    -- What the site was like when they asked, as JSON.
    facts        VARCHAR(8000) NOT NULL DEFAULT '{}',
    -- 1 while there is an answer the customer has not seen.
    unread       BIGINT NOT NULL DEFAULT 0,
    created_at   VARCHAR(32) NOT NULL,
    updated_at   VARCHAR(32) NOT NULL,
    FOREIGN KEY (account_id) REFERENCES accounts(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE UNIQUE INDEX help_requests_number ON help_requests (number);
CREATE INDEX help_requests_state ON help_requests (state, updated_at);
CREATE INDEX help_requests_account ON help_requests (account_id, updated_at);

CREATE TABLE help_messages (
    id          VARCHAR(24) PRIMARY KEY,
    request_id  VARCHAR(24) NOT NULL,
    -- 'staff:<id>' | 'account:<id>'
    author      VARCHAR(64) NOT NULL,
    name        VARCHAR(255) NOT NULL DEFAULT '',
    body        VARCHAR(12000) NOT NULL,
    -- 1 for a note only staff see.
    internal    BIGINT NOT NULL DEFAULT 0,
    created_at  VARCHAR(32) NOT NULL,
    FOREIGN KEY (request_id) REFERENCES help_requests(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX help_messages_request ON help_messages (request_id, created_at);

-- Something to tell customers, at the top of their dashboard and by email.
CREATE TABLE notices (
    id          VARCHAR(24) PRIMARY KEY,
    title       VARCHAR(255) NOT NULL,
    body        VARCHAR(12000) NOT NULL DEFAULT '',
    -- info | warning
    kind        VARCHAR(32) NOT NULL DEFAULT 'info',
    -- '' for everybody, or a search of the Subscribers screen.
    audience    VARCHAR(1000) NOT NULL DEFAULT '',
    -- '' | asked | sent
    email       VARCHAR(16) NOT NULL DEFAULT '',
    emailed     BIGINT NOT NULL DEFAULT 0,
    starts_at   VARCHAR(32) NOT NULL,
    ends_at     VARCHAR(32) NULL,
    created_by  VARCHAR(64) NOT NULL DEFAULT '',
    created_at  VARCHAR(32) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
-- Who a notice for a part of the customers is for.
CREATE TABLE notice_people (
    notice_id   VARCHAR(24) NOT NULL,
    account_id  VARCHAR(24) NOT NULL,
    PRIMARY KEY (notice_id, account_id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE notice_reads (
    notice_id   VARCHAR(24) NOT NULL,
    account_id  VARCHAR(24) NOT NULL,
    PRIMARY KEY (notice_id, account_id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- The public status page.
CREATE TABLE incidents (
    id          VARCHAR(24) PRIMARY KEY,
    title       VARCHAR(255) NOT NULL,
    -- problem | planned
    kind        VARCHAR(32) NOT NULL DEFAULT 'problem',
    -- looking | found | watching | solved, or planned | working | solved
    state       VARCHAR(32) NOT NULL,
    -- slow | partly | down
    impact      VARCHAR(32) NOT NULL DEFAULT 'partly',
    -- The parts of the service, as JSON.
    parts       VARCHAR(500) NOT NULL DEFAULT '[]',
    starts_at   VARCHAR(32) NOT NULL,
    ends_at     VARCHAR(32) NULL,
    created_at  VARCHAR(32) NOT NULL,
    updated_at  VARCHAR(32) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX incidents_starts ON incidents (starts_at);
CREATE TABLE incident_updates (
    id           VARCHAR(24) PRIMARY KEY,
    incident_id  VARCHAR(24) NOT NULL,
    state        VARCHAR(32) NOT NULL,
    body         VARCHAR(12000) NOT NULL,
    created_at   VARCHAR(32) NOT NULL,
    FOREIGN KEY (incident_id) REFERENCES incidents(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX incident_updates_incident ON incident_updates (incident_id, created_at);

CREATE TABLE api_keys (
    id            VARCHAR(24) PRIMARY KEY,
    -- Whose sites it reaches. NULL is the platform's: every site.
    account_id    VARCHAR(24) NULL,
    -- Only this one.
    tenant_id     VARCHAR(24) NULL,
    -- 'staff:<id>' | 'account:<id>'
    made_by       VARCHAR(64) NOT NULL,
    name          VARCHAR(255) NOT NULL,
    -- read,sites,backups,domains,delete
    rights        VARCHAR(255) NOT NULL,
    token_hash    VARCHAR(64) NOT NULL,
    -- Its last four characters, to tell one from another.
    hint          VARCHAR(16) NOT NULL,
    created_at    VARCHAR(32) NOT NULL,
    expires_at    VARCHAR(32) NULL,
    last_used_at  VARCHAR(32) NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE UNIQUE INDEX api_keys_hash ON api_keys (token_hash);
CREATE INDEX api_keys_account ON api_keys (account_id);

-- Addresses told about what happens to a site.
CREATE TABLE hooks (
    id          VARCHAR(24) PRIMARY KEY,
    -- NULL is the platform's: every site.
    account_id  VARCHAR(24) NULL,
    url         VARCHAR(1000) NOT NULL,
    -- Sealed; signs every message.
    secret      VARCHAR(1000) NOT NULL,
    -- Names of events with commas, or '*'.
    events      VARCHAR(1000) NOT NULL,
    is_on       BIGINT NOT NULL DEFAULT 1,
    -- Messages in a row that did not arrive.
    failures    BIGINT NOT NULL DEFAULT 0,
    created_at  VARCHAR(32) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX hooks_account ON hooks (account_id);
CREATE TABLE hook_messages (
    id          VARCHAR(24) PRIMARY KEY,
    hook_id     VARCHAR(24) NOT NULL,
    event       VARCHAR(64) NOT NULL,
    body        VARCHAR(12000) NOT NULL,
    -- waiting | sent | failed
    state       VARCHAR(32) NOT NULL DEFAULT 'waiting',
    attempts    BIGINT NOT NULL DEFAULT 0,
    answer      VARCHAR(500) NOT NULL DEFAULT '',
    created_at  VARCHAR(32) NOT NULL,
    updated_at  VARCHAR(32) NOT NULL,
    FOREIGN KEY (hook_id) REFERENCES hooks(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX hook_messages_hook ON hook_messages (hook_id, created_at);

-- Which automatic emails went out, so that none goes twice.
CREATE TABLE told (
    -- The account or site it was about.
    subject_id  VARCHAR(24) NOT NULL,
    what        VARCHAR(64) NOT NULL,
    created_at  VARCHAR(32) NOT NULL,
    PRIMARY KEY (subject_id, what)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
