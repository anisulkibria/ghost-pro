-- How somebody proves it is them, after the password. For both populations.
CREATE TABLE second_steps (
    -- 'staff' | 'account', as in sessions.
    subject_type  TEXT NOT NULL,
    subject_id    TEXT NOT NULL,
    -- The authenticator app's secret, sealed.
    secret        TEXT NOT NULL,
    -- NULL until the first correct code.
    confirmed_at  TEXT NULL,
    -- The last half minute a code was used for, so that none works twice.
    last_step     INTEGER NOT NULL DEFAULT 0,
    -- SHA-256 of the recovery codes that are left, as JSON.
    recovery      TEXT NOT NULL DEFAULT '[]',
    created_at    TEXT NOT NULL,
    PRIMARY KEY (subject_type, subject_id)
);

CREATE TABLE passkeys (
    id             TEXT PRIMARY KEY,
    subject_type   TEXT NOT NULL,
    subject_id     TEXT NOT NULL,
    -- base64url, and its SHA-256 to find it by.
    credential_id    TEXT NOT NULL,
    credential_hash  TEXT NOT NULL,
    -- SubjectPublicKeyInfo, base64.
    public_key     TEXT NOT NULL,
    alg            INTEGER NOT NULL,
    counter        INTEGER NOT NULL DEFAULT 0,
    name           TEXT NOT NULL DEFAULT '',
    created_at     TEXT NOT NULL,
    last_used_at   TEXT NULL
);
CREATE UNIQUE INDEX passkeys_credential ON passkeys (credential_hash);
CREATE INDEX passkeys_subject ON passkeys (subject_type, subject_id);

-- 1 for a session that began with more than a password.
ALTER TABLE sessions ADD COLUMN strong INTEGER NOT NULL DEFAULT 0;

-- What somebody on the staff may do less than their role: {"money": "look"}.
ALTER TABLE staff ADD COLUMN areas TEXT NULL;

-- 0 for a customer who does not want advice by email.
ALTER TABLE accounts ADD COLUMN tips INTEGER NOT NULL DEFAULT 1;

-- Who else may work in an account, or on one site of it.
CREATE TABLE team (
    id           TEXT PRIMARY KEY,
    account_id   TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    -- NULL is every site and the account itself.
    tenant_id    TEXT NULL,
    email        TEXT NOT NULL,
    -- Their own account, once they said yes.
    member_id    TEXT NULL,
    -- owner | billing | developer | viewer
    role         TEXT NOT NULL,
    invited_by   TEXT NOT NULL DEFAULT '',
    created_at   TEXT NOT NULL,
    accepted_at  TEXT NULL
);
CREATE INDEX team_account ON team (account_id);
CREATE INDEX team_member ON team (member_id);

CREATE TABLE help_requests (
    id           TEXT PRIMARY KEY,
    number       INTEGER NOT NULL,
    account_id   TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    tenant_id    TEXT NULL,
    opened_by    TEXT NOT NULL,
    subject      TEXT NOT NULL,
    -- open: ours to answer | waiting: theirs | closed
    state        TEXT NOT NULL DEFAULT 'open',
    assigned_to  TEXT NULL,
    -- What the site was like when they asked, as JSON.
    facts        TEXT NOT NULL DEFAULT '{}',
    -- 1 while there is an answer the customer has not seen.
    unread       INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);
CREATE UNIQUE INDEX help_requests_number ON help_requests (number);
CREATE INDEX help_requests_state ON help_requests (state, updated_at);
CREATE INDEX help_requests_account ON help_requests (account_id, updated_at);

CREATE TABLE help_messages (
    id          TEXT PRIMARY KEY,
    request_id  TEXT NOT NULL REFERENCES help_requests(id) ON DELETE CASCADE,
    -- 'staff:<id>' | 'account:<id>'
    author      TEXT NOT NULL,
    name        TEXT NOT NULL DEFAULT '',
    body        TEXT NOT NULL,
    -- 1 for a note only staff see.
    internal    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL
);
CREATE INDEX help_messages_request ON help_messages (request_id, created_at);

-- Something to tell customers, at the top of their dashboard and by email.
CREATE TABLE notices (
    id          TEXT PRIMARY KEY,
    title       TEXT NOT NULL,
    body        TEXT NOT NULL DEFAULT '',
    -- info | warning
    kind        TEXT NOT NULL DEFAULT 'info',
    -- '' for everybody, or a search of the Subscribers screen.
    audience    TEXT NOT NULL DEFAULT '',
    -- '' | asked | sent
    email       TEXT NOT NULL DEFAULT '',
    emailed     INTEGER NOT NULL DEFAULT 0,
    starts_at   TEXT NOT NULL,
    ends_at     TEXT NULL,
    created_by  TEXT NOT NULL DEFAULT '',
    created_at  TEXT NOT NULL
);
-- Who a notice for a part of the customers is for.
CREATE TABLE notice_people (
    notice_id   TEXT NOT NULL,
    account_id  TEXT NOT NULL,
    PRIMARY KEY (notice_id, account_id)
);
CREATE TABLE notice_reads (
    notice_id   TEXT NOT NULL,
    account_id  TEXT NOT NULL,
    PRIMARY KEY (notice_id, account_id)
);

-- The public status page.
CREATE TABLE incidents (
    id          TEXT PRIMARY KEY,
    title       TEXT NOT NULL,
    -- problem | planned
    kind        TEXT NOT NULL DEFAULT 'problem',
    -- looking | found | watching | solved, or planned | working | solved
    state       TEXT NOT NULL,
    -- slow | partly | down
    impact      TEXT NOT NULL DEFAULT 'partly',
    -- The parts of the service, as JSON.
    parts       TEXT NOT NULL DEFAULT '[]',
    starts_at   TEXT NOT NULL,
    ends_at     TEXT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
CREATE INDEX incidents_starts ON incidents (starts_at);
CREATE TABLE incident_updates (
    id           TEXT PRIMARY KEY,
    incident_id  TEXT NOT NULL REFERENCES incidents(id) ON DELETE CASCADE,
    state        TEXT NOT NULL,
    body         TEXT NOT NULL,
    created_at   TEXT NOT NULL
);
CREATE INDEX incident_updates_incident ON incident_updates (incident_id, created_at);

CREATE TABLE api_keys (
    id            TEXT PRIMARY KEY,
    -- Whose sites it reaches. NULL is the platform's: every site.
    account_id    TEXT NULL,
    -- Only this one.
    tenant_id     TEXT NULL,
    -- 'staff:<id>' | 'account:<id>'
    made_by       TEXT NOT NULL,
    name          TEXT NOT NULL,
    -- read,sites,backups,domains,delete
    rights        TEXT NOT NULL,
    token_hash    TEXT NOT NULL,
    -- Its last four characters, to tell one from another.
    hint          TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    expires_at    TEXT NULL,
    last_used_at  TEXT NULL
);
CREATE UNIQUE INDEX api_keys_hash ON api_keys (token_hash);
CREATE INDEX api_keys_account ON api_keys (account_id);

-- Addresses told about what happens to a site.
CREATE TABLE hooks (
    id          TEXT PRIMARY KEY,
    -- NULL is the platform's: every site.
    account_id  TEXT NULL,
    url         TEXT NOT NULL,
    -- Sealed; signs every message.
    secret      TEXT NOT NULL,
    -- Names of events with commas, or '*'.
    events      TEXT NOT NULL,
    is_on       INTEGER NOT NULL DEFAULT 1,
    -- Messages in a row that did not arrive.
    failures    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL
);
CREATE INDEX hooks_account ON hooks (account_id);
CREATE TABLE hook_messages (
    id          TEXT PRIMARY KEY,
    hook_id     TEXT NOT NULL REFERENCES hooks(id) ON DELETE CASCADE,
    event       TEXT NOT NULL,
    body        TEXT NOT NULL,
    -- waiting | sent | failed
    state       TEXT NOT NULL DEFAULT 'waiting',
    attempts    INTEGER NOT NULL DEFAULT 0,
    answer      TEXT NOT NULL DEFAULT '',
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
CREATE INDEX hook_messages_hook ON hook_messages (hook_id, created_at);

-- Which automatic emails went out, so that none goes twice.
CREATE TABLE told (
    -- The account or site it was about.
    subject_id  TEXT NOT NULL,
    what        TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    PRIMARY KEY (subject_id, what)
);
