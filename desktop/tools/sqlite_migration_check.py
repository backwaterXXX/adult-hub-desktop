#!/usr/bin/env python3
"""Replay the Desktop local-store migrations against throwaway SQLite files.

The SQL is extracted from ``desktop/crates/storage/src/schema.rs`` — it is never
rewritten here — so this check exercises the statements the Rust code really runs,
without compiling anything and without touching a user's database.

The two guarded migrations (v2 and v3) are skipped by the same conditions the Rust
code uses (``v2_needed``, ``v3_needed``); every other block runs when the store is
older than its version.

Run ``python3 desktop/tools/sqlite_migration_check.py`` (exit code 0 means every
check passed) or let CI run ``python3 -m unittest`` on this file.
"""

from __future__ import annotations

import re
import sqlite3
import tempfile
import unittest
from pathlib import Path

SCHEMA_RS = Path(__file__).resolve().parents[1] / "crates" / "storage" / "src" / "schema.rs"

# A Rust string literal inside execute_batch("..."): the SQL contains only single
# quotes, so a plain literal matcher is enough and no unescaping is required.
_BATCH = re.compile(r'execute_batch\(\s*"((?:\\.|[^"\\])*)"', re.S)
_VERSION_INSERT = re.compile(r"INSERT INTO schema_version \(version\) VALUES \((\d+)\)")
_BOOTSTRAP = re.compile(r"CREATE TABLE IF NOT EXISTS schema_version")

EXPECTED_MIGRATIONS = 10


def _batches() -> list[str]:
    source = SCHEMA_RS.read_text(encoding="utf-8")
    return [match.group(1).replace('\\"', '"') for match in _BATCH.finditer(source)]


def bootstrap_sql() -> str:
    """The ``schema_version`` table the Rust code creates before reading it."""
    for sql in _batches():
        if _BOOTSTRAP.search(sql):
            return sql
    raise AssertionError("the schema_version bootstrap batch was not found")


def migration_blocks() -> list[tuple[int, str]]:
    """Return (version, sql) pairs in the order the Rust code executes them."""
    blocks: list[tuple[int, str]] = []
    for sql in _batches():
        version_match = _VERSION_INSERT.search(sql)
        if version_match is None:
            # Connection tuning and the bootstrap batch carry no version bump.
            continue
        blocks.append((int(version_match.group(1)), sql))
    return blocks


def open_store(path) -> sqlite3.Connection:
    """Open a store the way the app does: bootstrap, then migrations."""
    conn = sqlite3.connect(path)
    conn.executescript(bootstrap_sql())
    conn.commit()
    return conn


def current_version(conn: sqlite3.Connection) -> int:
    return conn.execute("SELECT COALESCE(MAX(version), 0) FROM schema_version").fetchone()[0]


def table_columns(conn: sqlite3.Connection, table: str) -> dict[str, tuple]:
    return {row[1]: row for row in conn.execute(f"PRAGMA table_info('{table}')")}


def column_names(conn: sqlite3.Connection, table: str) -> set[str]:
    return set(table_columns(conn, table))


def table_names(conn: sqlite3.Connection) -> set[str]:
    return {row[0] for row in conn.execute("SELECT name FROM sqlite_master WHERE type='table'")}


def index_names(conn: sqlite3.Connection, table: str) -> set[str]:
    return {row[1] for row in conn.execute(f"PRAGMA index_list('{table}')")}


def primary_key(conn: sqlite3.Connection, table: str) -> list[str]:
    rows = [row for row in conn.execute(f"PRAGMA table_info('{table}')") if row[5]]
    return [row[1] for row in sorted(rows, key=lambda row: row[5])]


def apply(conn: sqlite3.Connection, sql: str) -> None:
    """Apply one migration block atomically, the way the Rust code wraps it."""
    try:
        conn.executescript("BEGIN IMMEDIATE;\n" + sql.strip() + "\nCOMMIT;")
    except Exception:
        conn.rollback()
        raise


def apply_versions(conn: sqlite3.Connection, upto: int = EXPECTED_MIGRATIONS) -> None:
    """Apply migrations up to ``upto``, honouring the same guards as the Rust code."""
    original = current_version(conn)
    for version, sql in migration_blocks():
        if version > upto or original >= version:
            continue
        if version == 2 and "is_played" in column_names(conn, "local_progress"):
            continue  # v2_needed == false
        if version == 3 and "phash_jobs" in table_names(conn):
            continue  # v3_needed == false
        apply(conn, sql)


class ExtractionTests(unittest.TestCase):
    def test_every_migration_block_is_discovered_in_order(self):
        versions = [version for version, _sql in migration_blocks()]
        self.assertEqual(versions, list(range(1, EXPECTED_MIGRATIONS + 1)))

    def test_the_v9_block_only_adds_the_observation_budget(self):
        sql = dict(migration_blocks())[9]
        self.assertIn("poll_count INTEGER NOT NULL DEFAULT 0", sql)
        self.assertIn("observing_since_ms INTEGER NOT NULL DEFAULT 0", sql)

    def test_the_v10_block_keeps_the_scoped_tables_and_indexes(self):
        sql = dict(migration_blocks())[10]
        for fragment in (
            "ALTER TABLE local_progress RENAME TO local_progress_v9",
            "PRIMARY KEY (account_scope, channel_id, video_id)",
            "ALTER TABLE watch_history RENAME TO watch_history_v9",
            "PRIMARY KEY (account_scope, item_id)",
            "DROP TABLE local_progress_v9",
            "DROP TABLE watch_history_v9",
            "idx_local_progress_scope",
            "idx_watch_history_scope",
        ):
            self.assertIn(fragment, sql)


class FreshInstallTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.path = Path(self._tmp.name) / "fresh.sqlite"

    def tearDown(self):
        self._tmp.cleanup()

    def test_a_fresh_install_reaches_version_10_without_legacy_tables(self):
        conn = open_store(self.path)
        try:
            apply_versions(conn)
            self.assertEqual(current_version(conn), 10)
            tables = table_names(conn)
            self.assertNotIn("local_progress_v9", tables)
            self.assertNotIn("watch_history_v9", tables)
            self.assertEqual(
                primary_key(conn, "local_progress"), ["account_scope", "channel_id", "video_id"],
            )
            self.assertEqual(primary_key(conn, "watch_history"), ["account_scope", "item_id"])
            self.assertEqual(table_columns(conn, "local_progress")["account_scope"][3], 1,
                             "account_scope must be NOT NULL")
        finally:
            conn.close()

    def test_reopening_the_file_keeps_the_schema_and_writes_nothing(self):
        conn = open_store(self.path)
        apply_versions(conn)
        conn.close()

        again = open_store(self.path)
        try:
            self.assertEqual(current_version(again), 10)
            # v2 is skipped on a fresh store (v1 already creates those columns), so
            # one version row is legitimately absent while MAX(version) is 10.
            rows = again.execute("SELECT COUNT(*) FROM schema_version").fetchone()[0]
            self.assertEqual(rows, EXPECTED_MIGRATIONS - 1)
            apply_versions(again)  # a second start must be a no-op
            self.assertEqual(
                again.execute("SELECT COUNT(*) FROM schema_version").fetchone()[0],
                EXPECTED_MIGRATIONS - 1,
            )
        finally:
            again.close()


class UpgradeFromV9Tests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.path = Path(self._tmp.name) / "upgrade.sqlite"
        self.conn = open_store(self.path)
        apply_versions(self.conn, 9)
        self.conn.execute(
            "INSERT INTO local_progress (channel_id, video_id, position_ms, duration_ms, "
            "updated_at, is_played, title, thumbnail_url) "
            "VALUES ('ch1', 'vid1', 42000, 900000, 1700000000, 1, 'Old film', 'http://art/1')",
        )
        self.conn.execute(
            "INSERT INTO watch_history (item_id, watched_at, item_json) "
            "VALUES ('vid1', 1700000000, '{\"id\": \"vid1\"}')",
        )
        self.conn.execute(
            "INSERT INTO phash_jobs (resolver_scope, video_id, job_id, state, error_code, "
            "duration_us, updated_at) VALUES ('scope', 'vid1', 'job1', 'queued', NULL, 10, 5)",
        )
        self.conn.commit()

    def tearDown(self):
        self.conn.close()
        self._tmp.cleanup()

    def test_upgrade_preserves_rows_and_parks_them_outside_every_account(self):
        apply_versions(self.conn)
        self.assertEqual(current_version(self.conn), 10)

        row = self.conn.execute(
            "SELECT account_scope, channel_id, video_id, position_ms, duration_ms, updated_at, "
            "is_played, title, thumbnail_url FROM local_progress",
        ).fetchone()
        self.assertEqual(row, ("", "ch1", "vid1", 42000, 900000, 1700000000, 1,
                               "Old film", "http://art/1"))

        history = self.conn.execute(
            "SELECT account_scope, item_id, watched_at, item_json FROM watch_history",
        ).fetchone()
        self.assertEqual(history, ("", "vid1", 1700000000, '{"id": "vid1"}'))

        job = self.conn.execute(
            "SELECT poll_count, observing_since_ms, job_id, state FROM phash_jobs",
        ).fetchone()
        self.assertEqual(job, (0, 0, "job1", "queued"))

    def test_legacy_rows_are_invisible_to_any_signed_in_account(self):
        apply_versions(self.conn)
        scope_a = "http://resolver.local:8080|account_a"
        self.assertEqual(
            self.conn.execute(
                "SELECT COUNT(*) FROM local_progress WHERE account_scope=?", (scope_a,),
            ).fetchone()[0],
            0,
        )
        self.assertEqual(
            self.conn.execute(
                "SELECT COUNT(*) FROM local_progress WHERE account_scope=''",
            ).fetchone()[0],
            1,
        )

    def test_scoped_rows_are_isolated_between_accounts(self):
        apply_versions(self.conn)
        scope_a = "http://resolver.local:8080|account_a"
        scope_b = "http://resolver.local:8080|account_b"
        for scope, position in ((scope_a, 1000), (scope_b, 2000)):
            self.conn.execute(
                "INSERT INTO local_progress (account_scope, channel_id, video_id, position_ms, "
                "duration_ms, updated_at, is_played, title, thumbnail_url) "
                "VALUES (?, 'ch1', 'vid1', ?, 900000, 1700000000, 0, 'New film', NULL)",
                (scope, position),
            )
        self.conn.commit()

        positions = dict(self.conn.execute(
            "SELECT account_scope, position_ms FROM local_progress "
            "WHERE video_id='vid1' AND account_scope != ''",
        ).fetchall())
        self.assertEqual(positions, {scope_a: 1000, scope_b: 2000})

        # Same film on the same channel: only the scope tells the rows apart.
        with self.assertRaises(sqlite3.IntegrityError):
            self.conn.execute(
                "INSERT INTO local_progress (account_scope, channel_id, video_id, position_ms, "
                "duration_ms, updated_at, is_played, title, thumbnail_url) "
                "VALUES (?, 'ch1', 'vid1', 3000, 900000, 1700000000, 0, 'New film', NULL)",
                (scope_a,),
            )

    def test_a_row_written_without_a_scope_stays_anonymous(self):
        """An unscoped write cannot leak into an account: it lands in the '' scope."""
        apply_versions(self.conn)
        self.conn.execute(
            "INSERT INTO local_progress (channel_id, video_id, position_ms, duration_ms, "
            "updated_at) VALUES ('ch1', 'vid2', 1, 2, 3)",
        )
        self.conn.commit()
        self.assertEqual(
            self.conn.execute(
                "SELECT account_scope FROM local_progress WHERE video_id='vid2'",
            ).fetchone()[0],
            "",
        )

    def test_the_scoped_indexes_exist_on_the_new_tables(self):
        apply_versions(self.conn)
        self.assertLessEqual(
            {"idx_local_progress_scope", "idx_local_progress_updated_at",
             "idx_local_progress_video_id"},
            index_names(self.conn, "local_progress"),
        )
        self.assertLessEqual(
            {"idx_watch_history_scope", "idx_watch_history_watched_at"},
            index_names(self.conn, "watch_history"),
        )
        leftovers = {
            row[0] for row in self.conn.execute(
                "SELECT name FROM sqlite_master WHERE type='index' AND tbl_name LIKE '%_v9'",
            )
        }
        self.assertEqual(leftovers, set())

    def test_an_interrupted_v10_leaves_the_v9_schema_untouched(self):
        """A crash before COMMIT must not leave a half-renamed store behind."""
        self.conn.isolation_level = None
        self.conn.execute("BEGIN")
        version_10_sql = dict(migration_blocks())[10]
        try:
            for statement in version_10_sql.split(";"):
                if statement.strip():
                    self.conn.execute(statement)
        finally:
            # What a crash before COMMIT leaves behind: the whole batch undone.
            self.conn.execute("ROLLBACK")

        self.assertEqual(current_version(self.conn), 9)
        self.assertNotIn("account_scope", column_names(self.conn, "local_progress"))
        self.assertEqual(
            self.conn.execute("SELECT COUNT(*) FROM local_progress").fetchone()[0], 1,
        )
        self.assertNotIn("local_progress_v9", table_names(self.conn))

    def test_v9_budget_columns_survive_a_restart(self):
        apply_versions(self.conn, 9)
        self.conn.execute(
            "UPDATE phash_jobs SET poll_count=7, observing_since_ms=1700000000 "
            "WHERE video_id='vid1'",
        )
        self.conn.commit()
        self.conn.close()

        reopened = open_store(self.path)
        try:
            row = reopened.execute(
                "SELECT poll_count, observing_since_ms FROM phash_jobs WHERE video_id='vid1'",
            ).fetchone()
            self.assertEqual(row, (7, 1700000000))
        finally:
            reopened.close()
        self.conn = open_store(self.path)


class PreV2UpgradeTests(unittest.TestCase):
    """A store that predates the v2 columns still upgrades (the guard exists for it)."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.path = Path(self._tmp.name) / "old.sqlite"

    def tearDown(self):
        self._tmp.cleanup()

    def test_a_store_without_the_v2_columns_gains_them_and_reaches_version_10(self):
        conn = open_store(self.path)
        try:
            apply_versions(conn, 1)
            conn.execute(
                "INSERT INTO local_progress (channel_id, video_id, position_ms, duration_ms, "
                "updated_at) VALUES ('ch1', 'vid1', 100, 200, 300)",
            )
            conn.commit()
            try:
                for column in ("is_played", "title", "thumbnail_url"):
                    conn.execute(f"ALTER TABLE local_progress DROP COLUMN {column}")
                conn.commit()
            except sqlite3.OperationalError as exc:  # SQLite older than 3.35
                raise unittest.SkipTest(f"DROP COLUMN unsupported: {exc}") from exc
            self.assertNotIn("is_played", column_names(conn, "local_progress"))

            apply_versions(conn)
            self.assertEqual(current_version(conn), 10)
            self.assertLessEqual(
                {"is_played", "title", "thumbnail_url", "account_scope"},
                column_names(conn, "local_progress"),
            )
            self.assertEqual(
                conn.execute("SELECT position_ms FROM local_progress").fetchone()[0], 100,
            )
        finally:
            conn.close()


def main() -> int:
    program = unittest.main(exit=False)
    return 0 if program.result.wasSuccessful() else 1


if __name__ == "__main__":
    raise SystemExit(main())
