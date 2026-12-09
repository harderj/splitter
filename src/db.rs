use rusqlite::{Connection, OptionalExtension};

/// `PRAGMA user_version` of the current schema.
///
/// - 0: splitters had a name and password, and you logged into a splitter.
/// - 1: splitters belong to jachar.dk accounts (`members`, by email); no passwords.
const VERSION: i64 = 1;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS splitters (
    id            INTEGER PRIMARY KEY,
    name          TEXT NOT NULL,
    base_currency TEXT NOT NULL,
    created_at    TEXT NOT NULL DEFAULT (datetime('now'))
);

-- Who can open a splitter: jachar.dk accounts, by (lower case) email. Exactly
-- one owner, who can remove others and delete the splitter. A member added by
-- email gets access when they sign in with that address. `name` is the
-- account's name, once we've seen them.
CREATE TABLE IF NOT EXISTS members (
    splitter_id INTEGER NOT NULL REFERENCES splitters(id) ON DELETE CASCADE,
    email       TEXT NOT NULL,
    role        TEXT NOT NULL CHECK (role IN ('owner', 'member')),
    name        TEXT,
    added_at    TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (splitter_id, email)
);
CREATE INDEX IF NOT EXISTS members_email ON members (email);

-- At most one invite link per splitter; a signed-in person opening it becomes a member.
CREATE TABLE IF NOT EXISTS invites (
    token       TEXT PRIMARY KEY,
    splitter_id INTEGER NOT NULL UNIQUE REFERENCES splitters(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS persons (
    id          INTEGER PRIMARY KEY,
    splitter_id INTEGER NOT NULL REFERENCES splitters(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    UNIQUE (splitter_id, name)
);

CREATE TABLE IF NOT EXISTS person_groups (
    id          INTEGER PRIMARY KEY,
    splitter_id INTEGER NOT NULL REFERENCES splitters(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    UNIQUE (splitter_id, name)
);

CREATE TABLE IF NOT EXISTS person_group_members (
    group_id  INTEGER NOT NULL REFERENCES person_groups(id) ON DELETE CASCADE,
    person_id INTEGER NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    PRIMARY KEY (group_id, person_id)
);

CREATE TABLE IF NOT EXISTS payment_methods (
    id          INTEGER PRIMARY KEY,
    splitter_id INTEGER NOT NULL REFERENCES splitters(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    UNIQUE (splitter_id, name)
);

CREATE TABLE IF NOT EXISTS payment_method_members (
    method_id INTEGER NOT NULL REFERENCES payment_methods(id) ON DELETE CASCADE,
    person_id INTEGER NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    PRIMARY KEY (method_id, person_id)
);

-- rate = value of 1 unit of `code` expressed in the splitter's base currency.
CREATE TABLE IF NOT EXISTS rates (
    splitter_id INTEGER NOT NULL REFERENCES splitters(id) ON DELETE CASCADE,
    code        TEXT NOT NULL,
    rate        REAL NOT NULL,
    PRIMARY KEY (splitter_id, code)
);

-- `rev` counts edits, so an edit based on an outdated copy of the bill is refused.
CREATE TABLE IF NOT EXISTS bills (
    id          INTEGER PRIMARY KEY,
    splitter_id INTEGER NOT NULL REFERENCES splitters(id) ON DELETE CASCADE,
    description TEXT NOT NULL,
    currency    TEXT NOT NULL,
    date        TEXT,
    split_mode  TEXT NOT NULL CHECK (split_mode IN ('equal', 'shares', 'exact')),
    created_at  TEXT NOT NULL DEFAULT (datetime('now')),
    rev         INTEGER NOT NULL DEFAULT 0
);

-- Amounts are integer minor units (cents) of the bill's currency.
CREATE TABLE IF NOT EXISTS bill_payers (
    bill_id   INTEGER NOT NULL REFERENCES bills(id) ON DELETE CASCADE,
    person_id INTEGER NOT NULL REFERENCES persons(id),
    amount    INTEGER NOT NULL,
    PRIMARY KEY (bill_id, person_id)
);

-- `weight` is what the user entered (1 for equal, share count, or cents for
-- exact); `owed` is the resulting amount in cents, computed at write time.
CREATE TABLE IF NOT EXISTS bill_shares (
    bill_id   INTEGER NOT NULL REFERENCES bills(id) ON DELETE CASCADE,
    person_id INTEGER NOT NULL REFERENCES persons(id),
    weight    REAL NOT NULL,
    owed      INTEGER NOT NULL,
    PRIMARY KEY (bill_id, person_id)
);
"#;

pub fn open(path: &str) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;")?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 0 && has_column(&conn, "splitters", "password_hash")? {
        migrate_from_passwords(&mut conn)?;
    }
    conn.execute_batch(SCHEMA)?;
    conn.execute_batch(&format!("PRAGMA user_version = {VERSION}"))?;
    Ok(conn)
}

/// A throwaway database in memory, for working on a splitter kept in someone's browser.
pub fn open_memory() -> rusqlite::Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2",
        [table, column],
        |_| Ok(()),
    )
    .optional()
    .map(|o| o.is_some())
}

/// Version 0 → 1: splitters lose their password (and their globally unique
/// name), logins go, bills get `rev`. The splitters have no members afterwards:
/// `splitter adopt <email>` gives them an owner.
fn migrate_from_passwords(conn: &mut Connection) -> rusqlite::Result<()> {
    // SQLite can't drop a column with a UNIQUE constraint: rebuild the table
    // (https://sqlite.org/lang_altertable.html#otheralter).
    conn.execute_batch("PRAGMA foreign_keys = OFF")?;
    let tx = conn.transaction()?;
    tx.execute_batch(
        r#"
        CREATE TABLE splitters_v1 (
            id            INTEGER PRIMARY KEY,
            name          TEXT NOT NULL,
            base_currency TEXT NOT NULL,
            created_at    TEXT NOT NULL DEFAULT (datetime('now'))
        );
        INSERT INTO splitters_v1 (id, name, base_currency, created_at)
            SELECT id, name, base_currency, created_at FROM splitters;
        DROP TABLE splitters;
        ALTER TABLE splitters_v1 RENAME TO splitters;
        DROP TABLE IF EXISTS sessions;
        ALTER TABLE bills ADD COLUMN rev INTEGER NOT NULL DEFAULT 0;
        "#,
    )?;
    let broken: Option<String> = tx.query_row("PRAGMA foreign_key_check", [], |r| r.get(0)).optional()?;
    if let Some(table) = broken {
        panic!("migration left a broken foreign key in {table}; the database is unchanged");
    }
    tx.commit()?;
    conn.execute_batch("PRAGMA foreign_keys = ON")?;
    println!("Migrated the database to accounts. Give the existing splitters an owner with `splitter adopt <email>`.");
    Ok(())
}

/// Make `email` the owner of every splitter that has no members (after the
/// migration from passwords). Returns how many there were.
pub fn adopt(conn: &Connection, email: &str) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO members (splitter_id, email, role)
         SELECT id, ?1, 'owner' FROM splitters WHERE id NOT IN (SELECT splitter_id FROM members)",
        [email.trim().to_lowercase()],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A version 0 database (as deployed before accounts) is migrated, keeping its data.
    #[test]
    fn migrates_password_splitters() {
        let path = std::env::temp_dir().join(format!("splitter-migrate-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            r#"
            PRAGMA foreign_keys = ON;
            CREATE TABLE splitters (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE,
                password_hash TEXT NOT NULL, base_currency TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT (datetime('now')));
            CREATE TABLE sessions (token TEXT PRIMARY KEY, splitter_id INTEGER NOT NULL REFERENCES splitters(id) ON DELETE CASCADE,
                created_at TEXT NOT NULL DEFAULT (datetime('now')));
            CREATE TABLE invites (token TEXT PRIMARY KEY, splitter_id INTEGER NOT NULL UNIQUE REFERENCES splitters(id) ON DELETE CASCADE);
            CREATE TABLE persons (id INTEGER PRIMARY KEY, splitter_id INTEGER NOT NULL REFERENCES splitters(id) ON DELETE CASCADE,
                name TEXT NOT NULL, UNIQUE (splitter_id, name));
            CREATE TABLE bills (id INTEGER PRIMARY KEY, splitter_id INTEGER NOT NULL REFERENCES splitters(id) ON DELETE CASCADE,
                description TEXT NOT NULL, currency TEXT NOT NULL, date TEXT,
                split_mode TEXT NOT NULL CHECK (split_mode IN ('equal', 'shares', 'exact')),
                created_at TEXT NOT NULL DEFAULT (datetime('now')));
            INSERT INTO splitters (id, name, password_hash, base_currency) VALUES (1, 'Lisbon', 'x', 'EUR'), (2, 'Oslo', 'y', 'NOK');
            INSERT INTO sessions (token, splitter_id) VALUES ('t', 1);
            INSERT INTO invites (token, splitter_id) VALUES ('i', 1);
            INSERT INTO persons (id, splitter_id, name) VALUES (1, 1, 'Ann');
            INSERT INTO bills (id, splitter_id, description, currency, split_mode) VALUES (1, 1, 'Dinner', 'EUR', 'equal');
            "#,
        )
        .unwrap();
        drop(old);

        let conn = open(path.to_str().unwrap()).unwrap();
        assert!(!has_column(&conn, "splitters", "password_hash").unwrap());
        assert!(has_column(&conn, "bills", "rev").unwrap());
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM splitters", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        // Names no longer need to be unique.
        conn.execute("INSERT INTO splitters (name, base_currency) VALUES ('Lisbon', 'EUR')", []).unwrap();
        // Foreign keys still point at the rebuilt table: deleting cascades.
        assert_eq!(adopt(&conn, "Owner@Example.com").unwrap(), 3);
        assert_eq!(adopt(&conn, "someone@else.com").unwrap(), 0);
        conn.execute("DELETE FROM splitters WHERE id = 1", []).unwrap();
        let left: i64 = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM persons) + (SELECT COUNT(*) FROM bills) + (SELECT COUNT(*) FROM invites)
                      + (SELECT COUNT(*) FROM members WHERE splitter_id = 1)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
        let owner: String =
            conn.query_row("SELECT email FROM members WHERE splitter_id = 2", [], |r| r.get(0)).unwrap();
        assert_eq!(owner, "owner@example.com");
        drop(conn);
        // Opening again is a no-op.
        open(path.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&path);
    }
}
