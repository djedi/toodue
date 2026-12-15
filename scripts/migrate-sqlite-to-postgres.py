#!/usr/bin/env python3
"""Generate PostgreSQL SQL that migrates a TooDue SQLite database.

Usage:
  python3 scripts/migrate-sqlite-to-postgres.py /path/to/toodue.db | \
    docker exec -i toodue-db psql -U toodue -d toodue -v ON_ERROR_STOP=1

The script writes SQL to stdout and never prints secrets. It preserves primary
keys so existing sessions, shared-project memberships, API keys, Google Calendar
mappings, comments, and attachments continue to line up after migration.
"""

from __future__ import annotations

import sqlite3
import sys
from pathlib import Path

TABLES: list[tuple[str, list[str]]] = [
    ("users", ["id", "email", "name", "password_hash", "ics_token", "created_at"]),
    ("sessions", ["token", "user_id", "expires_at", "created_at"]),
    ("projects", ["id", "name", "color", "parent_id", "owner_id", "is_inbox", "sort_order", "created_at"]),
    ("project_templates", ["id", "owner_id", "name", "description", "color", "tasks_json", "created_at"]),
    ("project_members", ["project_id", "user_id", "role"]),
    ("api_keys", ["id", "user_id", "name", "prefix", "token_hash", "last_used_at", "created_at"]),
    ("tasks", ["id", "project_id", "parent_id", "creator_id", "name", "description", "due_date", "due_time", "deadline", "repeat_rule", "repeat_anchor", "repeat_source_id", "priority", "completed_at", "sort_order", "created_at", "updated_at"]),
    ("comments", ["id", "task_id", "user_id", "body", "created_at"]),
    ("attachments", ["id", "task_id", "user_id", "filename", "stored_name", "mime", "size", "created_at"]),
    ("google_accounts", ["user_id", "access_token", "refresh_token", "token_expires_at", "calendar_id", "time_zone", "channel_id", "resource_id", "channel_expires_at", "sync_token", "created_at"]),
    ("gcal_events", ["user_id", "task_id", "event_id"]),
    ("oauth_clients", ["id", "name", "client_uri", "redirect_uris", "created_at", "authorized"]),
    ("oauth_grants", ["id", "user_id", "client_id", "scope", "last_used_at", "created_at"]),
    ("oauth_tokens", ["token_hash", "grant_id", "kind", "scope", "expires_at"]),
    ("oauth_sowahabit_families", ["revocation_hash", "grant_id", "expires_at"]),
    ("oauth_sowahabit_tokens", ["token_hash", "revocation_hash", "kind", "expires_at"]),
    ("user_blocks", ["blocker_id", "blocked_id", "created_at"]),
    ("content_reports", ["id", "reporter_id", "reporter_email", "reported_user_id", "kind", "target_id", "reason", "details", "snapshot", "status", "created_at"]),
]

# Short-lived rows that are fine to drop in a migration (users re-authorize).
SKIPPED_TABLES = {"oauth_codes", "oauth_requests"}

# Values for columns an older source database doesn't have yet (default: NULL). Clients from
# before approval tracking count as approved, as in the app's own upgrade.
MISSING_COLUMN_DEFAULTS = {("oauth_clients", "authorized"): "1"}

SEQUENCE_TABLES = [
    "users", "projects", "project_templates", "api_keys", "tasks", "comments", "attachments",
    "oauth_grants", "content_reports",
]


def check_covers_schema() -> None:
    """Refuse to run if the app's schema has a table this script doesn't know about, so a new
    table can't be silently left behind."""
    schema = Path(__file__).resolve().parent.parent / "backend" / "src" / "schema.sql"
    if not schema.exists():
        raise SystemExit(f"can't find the app schema at {schema}; run this from a TooDue checkout")
    # Let SQLite itself read the schema, so every way of declaring a table is counted.
    probe = sqlite3.connect(":memory:")
    probe.executescript(schema.read_text())
    tables = {
        row[0]
        for row in probe.execute(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT GLOB 'sqlite_*'"
        )
    }
    probe.close()
    unknown = tables - {t for t, _ in TABLES} - SKIPPED_TABLES
    if unknown:
        raise SystemExit(f"schema has tables this script doesn't migrate: {', '.join(sorted(unknown))}")


def q_ident(name: str) -> str:
    return '"' + name.replace('"', '""') + '"'


def q_value(value: object) -> str:
    if value is None:
        return "NULL"
    if isinstance(value, bytes):
        return "decode('" + value.hex() + "', 'hex')"
    text = str(value)
    return "'" + text.replace("'", "''") + "'"


def table_exists(conn: sqlite3.Connection, table: str) -> bool:
    row = conn.execute(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", (table,)
    ).fetchone()
    return row is not None


def table_columns(conn: sqlite3.Connection, table: str) -> set[str]:
    return {str(row[1]) for row in conn.execute(f"PRAGMA table_info({q_ident(table)})")}


def main() -> int:
    check_covers_schema()
    if len(sys.argv) != 2:
        print("usage: migrate-sqlite-to-postgres.py /path/to/toodue.db", file=sys.stderr)
        return 2
    db_path = Path(sys.argv[1])
    if not db_path.exists():
        print(f"SQLite database not found: {db_path}", file=sys.stderr)
        return 2

    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row

    # The database may come from a newer build than this checkout: never silently leave its
    # tables behind.
    source_tables = {
        r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT GLOB 'sqlite_*'")
    }
    unknown = source_tables - {t for t, _ in TABLES} - SKIPPED_TABLES
    if unknown:
        print(f"the database has tables this script doesn't migrate: {', '.join(sorted(unknown))}", file=sys.stderr)
        return 1

    # Postgres text can't hold NUL characters; find them before writing anything.
    bad = []
    for table, columns in TABLES:
        if not table_exists(conn, table):
            continue
        available = [c for c in columns if c in table_columns(conn, table)]
        for row in conn.execute(f"SELECT rowid AS __rowid, * FROM {q_ident(table)}"):
            for c in available:
                if isinstance(row[c], str) and "\x00" in row[c]:
                    bad.append(f"{table} rowid {row['__rowid']} column {c}")
    if bad:
        print("NUL characters can't be stored in Postgres; fix these rows first:", file=sys.stderr)
        for b in bad:
            print(f"  {b}", file=sys.stderr)
        return 1

    print("BEGIN;")
    # The schema's foreign keys are not DEFERRABLE, and projects/tasks are
    # self-referencing, so row order alone can violate parent_id constraints.
    # Disabling FK triggers for the session is safe here: the source data
    # already satisfied the same constraints in SQLite. Requires a superuser
    # connection (the bootstrap user of the official postgres image is one).
    print("SET session_replication_role = replica;")
    print(
        "TRUNCATE TABLE oauth_tokens, oauth_codes, oauth_grants, oauth_requests, oauth_clients, "
        "gcal_events, google_accounts, attachments, comments, tasks, api_keys, project_members, "
        "project_templates, user_blocks, content_reports, oauth_sowahabit_tokens, oauth_sowahabit_families, "
        "projects, sessions, users RESTART IDENTITY CASCADE;"
    )

    for table, columns in TABLES:
        if not table_exists(conn, table):
            continue
        available = table_columns(conn, table)
        col_sql = ", ".join(q_ident(c) for c in columns)
        select_columns = [
            q_ident(c) if c in available
            else f"{MISSING_COLUMN_DEFAULTS.get((table, c), 'NULL')} AS {q_ident(c)}"
            for c in columns
        ]
        select_sql = f"SELECT {', '.join(select_columns)} FROM {q_ident(table)}"
        for row in conn.execute(select_sql):
            values = ", ".join(q_value(row[c]) for c in columns)
            print(f"INSERT INTO {q_ident(table)} ({col_sql}) VALUES ({values});")

    print(
        "INSERT INTO oauth_clients (id, name, client_uri, redirect_uris) "
        "VALUES ('sowahabit', 'SowaHabit', 'https://app.sowahabit.com', '[]') "
        "ON CONFLICT (id) DO UPDATE SET redirect_uris = '[]';"
    )

    # Continue ids after SQLite's high-water mark, not just the largest surviving id: ids of
    # deleted rows (say, a deleted user still named in a report) must never be handed out again.
    high_water = {}
    if table_exists(conn, "sqlite_sequence"):
        high_water = {r["name"]: int(r["seq"]) for r in conn.execute("SELECT name, seq FROM sqlite_sequence")}
    for table in SEQUENCE_TABLES:
        seq = high_water.get(table, 0)
        print(
            "SELECT setval(pg_get_serial_sequence('"
            + table
            + f"', 'id'), GREATEST(COALESCE((SELECT MAX(id) FROM {q_ident(table)}), 0), {seq}, 1), "
            + f"GREATEST(COALESCE((SELECT MAX(id) FROM {q_ident(table)}), 0), {seq}) > 0);"
        )

    print("COMMIT;")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
