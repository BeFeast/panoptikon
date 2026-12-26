use anyhow::Result;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;
use std::str::FromStr;
use tracing::info;

/// The initial migration SQL, embedded at compile time.
const INIT_MIGRATION: &str = include_str!("migrations/001_init.sql");

/// Migration 002: persistent sessions table.
const SESSIONS_MIGRATION: &str = include_str!("migrations/002_sessions.sql");

/// Migration 003: clean up leftover test/dev agents.
const CLEANUP_TEST_AGENTS_MIGRATION: &str = include_str!("migrations/003_cleanup_test_agents.sql");

/// Migration 004: device events table for online/offline history tracking.
const DEVICE_EVENTS_MIGRATION: &str = include_str!("migrations/004_device_events.sql");

/// Migration 005: port_scans table for caching nmap scan results.
const PORT_SCANS_MIGRATION: &str = include_str!("migrations/005_port_scans.sql");

/// Migration 006: add mdns_services column to devices table.
const MDNS_SERVICES_MIGRATION: &str = include_str!("migrations/006_mdns_services.sql");

/// Migration 007: alert management — acknowledge, mute, severity levels.
const ALERT_MANAGEMENT_MIGRATION: &str = include_str!("migrations/007_alert_management.sql");

/// Migration 008: topology positions — persist node positions after drag.
const TOPOLOGY_POSITIONS_MIGRATION: &str = include_str!("migrations/008_topology_positions.sql");

/// Migration 009: audit log for router write operations.
const AUDIT_LOG_MIGRATION: &str = include_str!("migrations/009_audit_log.sql");

/// Migration 010: device enrichment — OS fingerprinting, device type, model.
const DEVICE_ENRICHMENT_MIGRATION: &str = include_str!("migrations/010_device_enrichment.sql");

/// Migration 011: config backups table.
const CONFIG_BACKUPS_MIGRATION: &str = include_str!("migrations/011_config_backups.sql");

/// Migration 012: device fingerprinting — sysinfo table + randomized MAC flag.
const DEVICE_FINGERPRINTING_MIGRATION: &str =
    include_str!("migrations/012_device_fingerprinting.sql");

/// Migration 013: speedtest history table.
const SPEEDTEST_HISTORY_MIGRATION: &str = include_str!("migrations/013_speedtest_history.sql");

/// Migration 014: manual device editing — custom override fields.
const DEVICE_CUSTOM_FIELDS_MIGRATION: &str =
    include_str!("migrations/014_device_custom_fields.sql");

/// Migration 015: SSH agentless monitoring — targets and reports tables.
const SSH_TARGETS_MIGRATION: &str = include_str!("migrations/015_ssh_targets.sql");

/// Migration 016: manual asset inventory fields for non-discoverable devices.
const MANUAL_ASSETS_MIGRATION: &str = include_str!("migrations/016_manual_assets.sql");

/// Migration 017: IT asset inventory table.
const ASSETS_MIGRATION: &str = include_str!("migrations/017_assets.sql");

/// Migration 018: unique indexes on traffic_hourly and traffic_daily for rollup upserts.
const TRAFFIC_ROLLUP_INDEXES_MIGRATION: &str =
    include_str!("migrations/018_traffic_rollup_indexes.sql");

/// Migration 019: alert rules table for configurable alert conditions.
const ALERT_RULES_MIGRATION: &str = include_str!("migrations/019_alert_rules.sql");

/// Migration 020: Caddy reverse proxy host definitions.
const CADDY_PROXY_HOSTS_MIGRATION: &str = include_str!("migrations/020_caddy_proxy_hosts.sql");

/// Migration 021: Asset status column for inventory management.
const ASSET_STATUS_MIGRATION: &str = include_str!("migrations/021_asset_status.sql");

/// Migration 022: Unbound local DNS A records.
const UNBOUND_DNS_RECORDS_MIGRATION: &str = include_str!("migrations/022_unbound_dns_records.sql");

/// Migration 023: DNS query log table for per-device query history.
const DNS_QUERY_LOG_MIGRATION: &str = include_str!("migrations/023_dns_query_log.sql");

/// Migration 024: DNS blocklist manager tables.
const DNS_BLOCKLISTS_MIGRATION: &str = include_str!("migrations/022_dns_blocklists.sql");

/// Migration 025: Dynamic DNS client entries.
const DDNS_ENTRIES_MIGRATION: &str = include_str!("migrations/025_ddns_entries.sql");

/// Migration 026: Remove VyOS settings (VyOS integration fully removed).
const REMOVE_VYOS_SETTINGS_MIGRATION: &str =
    include_str!("migrations/026_remove_vyos_settings.sql");

/// Migration 027: Add is_critical flag for infrastructure health tracking.
const DEVICE_CRITICAL_MIGRATION: &str = include_str!("migrations/027_device_critical.sql");

/// Migration 028: Rename VyOS artifacts (table + column) now that VyOS is fully removed.
const RENAME_VYOS_ARTIFACTS_MIGRATION: &str =
    include_str!("migrations/028_rename_vyos_artifacts.sql");

/// Migration 029: Extend device sysinfo with extra fastfetch-derived fields.
const FASTFETCH_FIELDS_MIGRATION: &str = include_str!("migrations/029_fastfetch_fields.sql");

/// Migration 030: External hostname source seed + pfSense ARP hotfix application.
const PFSENSE_HOSTNAME_HOTFIX_MIGRATION: &str =
    include_str!("migrations/030_pfsense_hostname_hotfix.sql");

/// Migration 031: Store raw fastfetch payload.
const FASTFETCH_DATA_MIGRATION: &str = include_str!("migrations/031_fastfetch_data.sql");

/// Migration 032: RBAC multi-user, SMTP email notifications, SNMP management.
const RBAC_SMTP_SNMP_MIGRATION: &str = include_str!("migrations/032_rbac_smtp_snmp.sql");
const CADDY_CERTIFICATES_MIGRATION: &str = include_str!("migrations/035_caddy_certificates.sql");
const CADDY_PROXY_HOSTS_V2_MIGRATION: &str =
    include_str!("migrations/034_caddy_proxy_hosts_v2.sql");
const CADDY_UPSTREAM_TIMEOUTS_MIGRATION: &str =
    include_str!("migrations/037_caddy_upstream_timeouts.sql");
/// Migration 038: change workflow (pending change, confirm, auto-rollback).
const CHANGES_MIGRATION: &str = include_str!("migrations/038_changes.sql");
const CATALOG_INTEGRITY_MIGRATION: &str = include_str!("migrations/039_catalog_integrity.sql");
/// Migration 040: place labels of Xiaomi mesh nodes.
const MESH_NODE_LABELS_MIGRATION: &str = include_str!("migrations/040_mesh_node_labels.sql");

/// Migration 041: retry state of a failed change rollback.
const CHANGE_RESTORE_RETRY_MIGRATION: &str =
    include_str!("migrations/041_change_restore_retry.sql");

/// Migration 043: restore login reservations and the login method per node.
/// (Number 042 is skipped on purpose: an earlier draft of this branch used it
/// on build-host databases, which would never run the current version.)
const MESH_LOGIN_RESERVATIONS_MIGRATION: &str =
    include_str!("migrations/043_mesh_login_reservations.sql");

/// Migration 045: the end of a problem on its own alert.
const ALERT_PROBLEM_END_MIGRATION: &str = include_str!("migrations/045_alert_problem_end.sql");

/// Migration 033: Xiaomi mesh health (observations, login events).
const MESH_MANAGEMENT_MIGRATION: &str = include_str!("migrations/033_mesh_management.sql");

/// Migration 036: Xiaomi mesh write actions (audit trail, reboot cooldown).
const MESH_ACTIONS_MIGRATION: &str = include_str!("migrations/036_mesh_actions.sql");

/// Initialize the SQLite database pool and run migrations.
pub async fn init(database_url: &str) -> Result<SqlitePool> {
    init_with_pool_options(database_url, SqlitePoolOptions::new().max_connections(5)).await
}

pub(crate) async fn init_with_pool_options(
    database_url: &str,
    pool_options: SqlitePoolOptions,
) -> Result<SqlitePool> {
    let options = SqliteConnectOptions::from_str(database_url)?
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .busy_timeout(std::time::Duration::from_secs(5));

    let pool = pool_options.connect_with(options).await?;

    // Run migrations manually (avoids compile-time DATABASE_URL requirement).
    run_migrations(&pool).await?;
    info!("Database migrations applied");

    Ok(pool)
}

/// Apply migrations using a simple version-tracking approach.
/// Apply a `;`-separated migration once, guarded by its `_migrations`
/// version (SQLite `ALTER TABLE ADD COLUMN` is not idempotent).
async fn apply_versioned(pool: &SqlitePool, version: i64, sql: &str) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let applied = sqlx::query("SELECT 1 FROM _migrations WHERE version = ?")
        .bind(version)
        .fetch_optional(&mut *tx)
        .await?
        .is_some();
    if applied {
        return tx.commit().await;
    }
    for statement in sql.split(';') {
        let code = statement
            .lines()
            .skip_while(|l| {
                let t = l.trim();
                t.is_empty() || t.starts_with("--")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let stmt = code.trim();
        if stmt.is_empty() {
            continue;
        }
        // `ALTER TABLE t ADD COLUMN c …` is skipped when the column exists,
        // so a migration renumbered or re-run on a database that already has
        // it does not fail with "duplicate column".
        if let Some((table, column)) = added_column(stmt) {
            let exists: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?")
                    .bind(&table)
                    .bind(&column)
                    .fetch_one(&mut *tx)
                    .await?;
            if exists > 0 {
                continue;
            }
        }
        sqlx::query(stmt).execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO _migrations (version) VALUES (?)")
        .bind(version)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// Table and column of an `ALTER TABLE <t> ADD [COLUMN] <c> …` statement.
fn added_column(stmt: &str) -> Option<(String, String)> {
    let words: Vec<&str> = stmt.split_whitespace().collect();
    let upper: Vec<String> = words.iter().map(|w| w.to_ascii_uppercase()).collect();
    if upper.len() < 5 || upper[0] != "ALTER" || upper[1] != "TABLE" || upper[3] != "ADD" {
        return None;
    }
    let column = if upper[4] == "COLUMN" {
        words.get(5)?
    } else {
        words.get(4)?
    };
    let clean = |w: &str| {
        w.trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']')
            .to_string()
    };
    Some((clean(words[2]), clean(column)))
}

pub(crate) async fn run_migrations(pool: &SqlitePool) -> Result<()> {
    // Create migrations tracking table if it doesn't exist.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS _migrations (\
         version INTEGER PRIMARY KEY, \
         applied_at TEXT NOT NULL DEFAULT (datetime('now')))",
    )
    .execute(pool)
    .await?;

    // Check if migration 1 has been applied.
    let applied: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 1")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied {
        // Split on semicolons and execute each statement.
        for statement in INIT_MIGRATION.split(';') {
            // Strip leading comment lines to get to the actual SQL.
            let code = statement
                .lines()
                .skip_while(|l| l.trim().starts_with("--") || l.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            let stmt = code.trim();
            if stmt.is_empty() {
                continue;
            }
            sqlx::query(stmt).execute(pool).await?;
        }

        sqlx::query("INSERT INTO _migrations (version) VALUES (1)")
            .execute(pool)
            .await?;

        info!("Applied migration 001_init.sql");
    }

    // Migration 002: persistent sessions table.
    let applied_2: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 2")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_2 {
        // Use raw_sql to execute the migration as a multi-statement script,
        // avoiding fragile semicolon-splitting that breaks on embedded semicolons.
        sqlx::raw_sql(SESSIONS_MIGRATION).execute(pool).await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (2)")
            .execute(pool)
            .await?;

        info!("Applied migration 002_sessions.sql");
    }

    // Migration 003: clean up leftover test/dev agents.
    let applied_3: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 3")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_3 {
        sqlx::raw_sql(CLEANUP_TEST_AGENTS_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (3)")
            .execute(pool)
            .await?;

        info!("Applied migration 003_cleanup_test_agents.sql");
    }

    // Migration 004: device events table.
    let applied_4: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 4")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_4 {
        sqlx::raw_sql(DEVICE_EVENTS_MIGRATION).execute(pool).await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (4)")
            .execute(pool)
            .await?;

        info!("Applied migration 004_device_events.sql");
    }

    // Migration 005: port_scans table.
    let applied_5: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 5")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_5 {
        sqlx::raw_sql(PORT_SCANS_MIGRATION).execute(pool).await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (5)")
            .execute(pool)
            .await?;

        info!("Applied migration 005_port_scans.sql");
    }

    // Migration 006: mdns_services column.
    let applied_6: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 6")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_6 {
        sqlx::raw_sql(MDNS_SERVICES_MIGRATION).execute(pool).await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (6)")
            .execute(pool)
            .await?;

        info!("Applied migration 006_mdns_services.sql");
    }

    // Migration 007: alert management — acknowledge, mute, severity levels.
    let applied_7: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 7")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_7 {
        sqlx::raw_sql(ALERT_MANAGEMENT_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (7)")
            .execute(pool)
            .await?;

        info!("Applied migration 007_alert_management.sql");
    }

    // Migration 008: topology positions table.
    let applied_8: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 8")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_8 {
        sqlx::raw_sql(TOPOLOGY_POSITIONS_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (8)")
            .execute(pool)
            .await?;

        info!("Applied migration 008_topology_positions.sql");
    }

    // Migration 009: audit log table.
    let applied_9: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 9")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_9 {
        sqlx::raw_sql(AUDIT_LOG_MIGRATION).execute(pool).await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (9)")
            .execute(pool)
            .await?;

        info!("Applied migration 009_audit_log.sql");
    }

    // Migration 010: device enrichment columns.
    let applied_10: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 10")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_10 {
        sqlx::raw_sql(DEVICE_ENRICHMENT_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (10)")
            .execute(pool)
            .await?;

        info!("Applied migration 010_device_enrichment.sql");
    }

    // Migration 011: config backups table.
    let applied_11: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 11")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_11 {
        sqlx::raw_sql(CONFIG_BACKUPS_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (11)")
            .execute(pool)
            .await?;

        info!("Applied migration 011_config_backups.sql");
    }

    // Migration 012: device fingerprinting — sysinfo table + randomized MAC flag.
    let applied_12: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 12")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_12 {
        // SQLite doesn't support multiple ALTER TABLE in raw_sql, so split on semicolons.
        for statement in DEVICE_FINGERPRINTING_MIGRATION.split(';') {
            // Strip leading blank / comment-only lines to find the SQL body.
            let code = statement
                .lines()
                .skip_while(|l| {
                    let t = l.trim();
                    t.is_empty() || t.starts_with("--")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let stmt = code.trim();
            if stmt.is_empty() {
                continue;
            }
            sqlx::query(stmt).execute(pool).await?;
        }

        sqlx::query("INSERT INTO _migrations (version) VALUES (12)")
            .execute(pool)
            .await?;

        info!("Applied migration 012_device_fingerprinting.sql");
    }

    // Migration 013: speedtest history table.
    let applied_13: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 13")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_13 {
        sqlx::raw_sql(SPEEDTEST_HISTORY_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (13)")
            .execute(pool)
            .await?;

        info!("Applied migration 013_speedtest_history.sql");
    }

    // Migration 014: manual device editing — custom override fields.
    let applied_14: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 14")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_14 {
        for statement in DEVICE_CUSTOM_FIELDS_MIGRATION.split(';') {
            let code = statement
                .lines()
                .skip_while(|l| {
                    let t = l.trim();
                    t.is_empty() || t.starts_with("--")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let stmt = code.trim();
            if stmt.is_empty() {
                continue;
            }
            sqlx::query(stmt).execute(pool).await?;
        }

        sqlx::query("INSERT INTO _migrations (version) VALUES (14)")
            .execute(pool)
            .await?;

        info!("Applied migration 014_device_custom_fields.sql");
    }

    // Migration 015: SSH agentless monitoring targets and reports.
    let applied_15: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 15")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_15 {
        sqlx::raw_sql(SSH_TARGETS_MIGRATION).execute(pool).await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (15)")
            .execute(pool)
            .await?;

        info!("Applied migration 015_ssh_targets.sql");
    }

    // Migration 016: manual asset inventory fields.
    let applied_16: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 16")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_16 {
        for statement in MANUAL_ASSETS_MIGRATION.split(';') {
            let code = statement
                .lines()
                .skip_while(|l| {
                    let t = l.trim();
                    t.is_empty() || t.starts_with("--")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let stmt = code.trim();
            if stmt.is_empty() {
                continue;
            }
            sqlx::query(stmt).execute(pool).await?;
        }

        sqlx::query("INSERT INTO _migrations (version) VALUES (16)")
            .execute(pool)
            .await?;

        info!("Applied migration 016_manual_assets.sql");
    }

    // Migration 017: IT asset inventory table.
    let applied_17: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 17")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_17 {
        sqlx::raw_sql(ASSETS_MIGRATION).execute(pool).await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (17)")
            .execute(pool)
            .await?;

        info!("Applied migration 017_assets.sql");
    }

    // Migration 018: unique indexes on traffic_hourly and traffic_daily for rollup upserts.
    let applied_18: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 18")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_18 {
        sqlx::raw_sql(TRAFFIC_ROLLUP_INDEXES_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (18)")
            .execute(pool)
            .await?;

        info!("Applied migration 018_traffic_rollup_indexes.sql");
    }

    // Migration 019: alert rules table.
    let applied_19: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 19")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_19 {
        sqlx::raw_sql(ALERT_RULES_MIGRATION).execute(pool).await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (19)")
            .execute(pool)
            .await?;

        info!("Applied migration 019_alert_rules.sql");
    }

    // Migration 020: Caddy reverse proxy hosts table.
    let applied_20: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 20")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_20 {
        sqlx::raw_sql(CADDY_PROXY_HOSTS_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (20)")
            .execute(pool)
            .await?;

        info!("Applied migration 020_caddy_proxy_hosts.sql");
    }

    // Migration 021: asset status column.
    let applied_21: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 21")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_21 {
        for statement in ASSET_STATUS_MIGRATION.split(';') {
            let code = statement
                .lines()
                .skip_while(|l| {
                    let t = l.trim();
                    t.is_empty() || t.starts_with("--")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let stmt = code.trim();
            if stmt.is_empty() {
                continue;
            }
            sqlx::query(stmt).execute(pool).await?;
        }

        sqlx::query("INSERT INTO _migrations (version) VALUES (21)")
            .execute(pool)
            .await?;

        info!("Applied migration 021_asset_status.sql");
    }

    // Migration 022: Unbound local DNS records.
    let applied_22: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 22")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_22 {
        sqlx::raw_sql(UNBOUND_DNS_RECORDS_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (22)")
            .execute(pool)
            .await?;

        info!("Applied migration 022_unbound_dns_records.sql");
    }

    // Migration 023: DNS query log table.
    let applied_23: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 23")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_23 {
        sqlx::raw_sql(DNS_QUERY_LOG_MIGRATION).execute(pool).await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (23)")
            .execute(pool)
            .await?;

        info!("Applied migration 023_dns_query_log.sql");
    }

    // Purge DNS query logs older than 7 days on startup.
    let dns_deleted =
        sqlx::query("DELETE FROM dns_query_log WHERE queried_at < datetime('now', '-7 days')")
            .execute(pool)
            .await?
            .rows_affected();
    if dns_deleted > 0 {
        info!(dns_deleted, "Purged old DNS query logs on startup");
    }

    // Migration 024: DNS blocklist manager tables.
    let applied_24: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 24")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_24 {
        sqlx::raw_sql(DNS_BLOCKLISTS_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (24)")
            .execute(pool)
            .await?;

        info!("Applied migration 022_dns_blocklists.sql");
    }

    // Migration 025: Dynamic DNS client entries.
    let applied_25: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 25")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_25 {
        sqlx::raw_sql(DDNS_ENTRIES_MIGRATION).execute(pool).await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (25)")
            .execute(pool)
            .await?;

        info!("Applied migration 025_ddns_entries.sql");
    }

    // Migration 026: Remove VyOS settings.
    let applied_26: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 26")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_26 {
        sqlx::raw_sql(REMOVE_VYOS_SETTINGS_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (26)")
            .execute(pool)
            .await?;

        info!("Applied migration 026_remove_vyos_settings.sql");
    }

    // Migration 027: Add is_critical flag for infrastructure health.
    let applied_27: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 27")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_27 {
        for statement in DEVICE_CRITICAL_MIGRATION.split(';') {
            let code = statement
                .lines()
                .skip_while(|l| {
                    let t = l.trim();
                    t.is_empty() || t.starts_with("--")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let stmt = code.trim();
            if stmt.is_empty() {
                continue;
            }
            sqlx::query(stmt).execute(pool).await?;
        }

        sqlx::query("INSERT INTO _migrations (version) VALUES (27)")
            .execute(pool)
            .await?;

        info!("Applied migration 027_device_critical.sql");
    }

    // Migration 028: Rename VyOS artifacts.
    let applied_28: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 28")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_28 {
        for statement in RENAME_VYOS_ARTIFACTS_MIGRATION.split(';') {
            let code = statement
                .lines()
                .skip_while(|l| {
                    let t = l.trim();
                    t.is_empty() || t.starts_with("--")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let stmt = code.trim();
            if stmt.is_empty() {
                continue;
            }
            sqlx::query(stmt).execute(pool).await?;
        }

        sqlx::query("INSERT INTO _migrations (version) VALUES (28)")
            .execute(pool)
            .await?;

        info!("Applied migration 028_rename_vyos_artifacts.sql");
    }

    // Migration 029: extend device_sysinfo with fastfetch-derived helper fields.
    let applied_29: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 29")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_29 {
        sqlx::raw_sql(FASTFETCH_FIELDS_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (29)")
            .execute(pool)
            .await?;

        info!("Applied migration 029_fastfetch_fields.sql");
    }

    // Migration 030: external hostname seed + one-shot hotfix for missing names.
    let applied_30: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 30")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_30 {
        sqlx::raw_sql(PFSENSE_HOSTNAME_HOTFIX_MIGRATION)
            .execute(pool)
            .await?;

        sqlx::query("INSERT INTO _migrations (version) VALUES (30)")
            .execute(pool)
            .await?;

        info!("Applied migration 030_pfsense_hostname_hotfix.sql");
    }

    // Migration 031: raw fastfetch payload.
    let applied_31: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 31")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_31 {
        for statement in FASTFETCH_DATA_MIGRATION.split(';') {
            let code = statement
                .lines()
                .skip_while(|l| {
                    let t = l.trim();
                    t.is_empty() || t.starts_with("--")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let stmt = code.trim();
            if stmt.is_empty() {
                continue;
            }
            sqlx::query(stmt).execute(pool).await?;
        }

        sqlx::query("INSERT INTO _migrations (version) VALUES (31)")
            .execute(pool)
            .await?;

        info!("Applied migration 031_fastfetch_data.sql");
    }

    // Migration 032: RBAC multi-user, SMTP email, SNMP management.
    let applied_32: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 32")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_32 {
        for statement in RBAC_SMTP_SNMP_MIGRATION.split(';') {
            let code = statement
                .lines()
                .skip_while(|l| {
                    let t = l.trim();
                    t.is_empty() || t.starts_with("--")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let stmt = code.trim();
            if stmt.is_empty() {
                continue;
            }
            sqlx::query(stmt).execute(pool).await?;
        }

        sqlx::query("INSERT INTO _migrations (version) VALUES (32)")
            .execute(pool)
            .await?;

        info!("Applied migration 032_rbac_smtp_snmp.sql");
    }

    // Migration 033: Xiaomi mesh health.
    let applied_33: bool = sqlx::query("SELECT 1 FROM _migrations WHERE version = 33")
        .fetch_optional(pool)
        .await?
        .is_some();

    if !applied_33 {
        sqlx::raw_sql(MESH_MANAGEMENT_MIGRATION)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO _migrations (version) VALUES (33)")
            .execute(pool)
            .await?;
        info!("Applied migration 033_mesh_management.sql");
    }

    apply_versioned(pool, 34, CADDY_PROXY_HOSTS_V2_MIGRATION).await?;
    apply_versioned(pool, 35, CADDY_CERTIFICATES_MIGRATION).await?;
    apply_versioned(pool, 36, MESH_ACTIONS_MIGRATION).await?;
    apply_versioned(pool, 37, CADDY_UPSTREAM_TIMEOUTS_MIGRATION).await?;
    apply_versioned(pool, 38, CHANGES_MIGRATION).await?;
    apply_versioned(pool, 39, CATALOG_INTEGRITY_MIGRATION).await?;
    apply_versioned(pool, 40, MESH_NODE_LABELS_MIGRATION).await?;
    apply_versioned(pool, 41, CHANGE_RESTORE_RETRY_MIGRATION).await?;
    apply_versioned(pool, 43, MESH_LOGIN_RESERVATIONS_MIGRATION).await?;
    // Migration 044 re-runs 039 (idempotent): databases of an earlier draft
    // of the mesh branch recorded version 39 (and possibly an early 043) for
    // other migrations and never ran the catalog MAC normalisation or created
    // idx_alerts_open_groups.
    apply_versioned(pool, 44, CATALOG_INTEGRITY_MIGRATION).await?;
    apply_versioned(pool, 45, ALERT_PROBLEM_END_MIGRATION).await?;

    // Purge expired sessions on startup.
    let deleted = sqlx::query("DELETE FROM sessions WHERE expires_at <= datetime('now')")
        .execute(pool)
        .await?
        .rows_affected();
    if deleted > 0 {
        info!(deleted, "Purged expired sessions on startup");
    }

    // Purge device events older than 30 days on startup.
    let events_deleted =
        sqlx::query("DELETE FROM device_events WHERE occurred_at < datetime('now', '-30 days')")
            .execute(pool)
            .await?
            .rows_affected();
    if events_deleted > 0 {
        info!(events_deleted, "Purged old device events on startup");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_migrations_apply_cleanly() {
        let pool = init(":memory:").await.expect("DB init failed");

        // Verify all expected tables exist after migration.
        let expected_tables = [
            "caddy_access_lists",
            "caddy_npm_import_seen",
            "caddy_host_revisions",
            "caddy_certificates",
            "settings",
            "devices",
            "device_ips",
            "device_state_log",
            "agents",
            "agent_reports",
            "traffic_samples",
            "traffic_hourly",
            "traffic_daily",
            "alerts",
            "sessions",
            "device_events",
            "topology_positions",
            "audit_log",
            "config_backups",
            "device_sysinfo",
            "speedtest_history",
            "ssh_targets",
            "ssh_reports",
            "assets",
            "alert_rules",
            "caddy_proxy_hosts",
            "unbound_dns_records",
            "dns_query_log",
            "dns_blocklists",
            "dns_domain_overrides",
            "dns_blocked_domains",
            "ddns_entries",
            "external_hostnames",
            "users",
        ];

        for table in &expected_tables {
            let count: i64 = sqlx::query_scalar(&format!(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{table}'"
            ))
            .fetch_one(&pool)
            .await
            .unwrap_or_else(|e| panic!("Query failed for table '{table}': {e}"));

            assert_eq!(count, 1, "Table '{table}' should exist after migration");
        }
    }

    #[tokio::test]
    async fn catalog_migration_canonicalizes_legacy_macs_without_removing_ids() {
        let pool = init(":memory:").await.unwrap();
        sqlx::query(
            "INSERT INTO devices (id, mac, first_seen_at, last_seen_at) VALUES
                ('legacy', '02-00-5E-00-00-01', datetime('now'), datetime('now')),
                ('existing', '02:00:5e:00:00:02', datetime('now'), datetime('now')),
                ('alias', '02:00:5E:00:00:02', datetime('now'), datetime('now'))",
        )
        .execute(&pool)
        .await
        .unwrap();

        for _ in 0..2 {
            // The fixture adds legacy rows after database initialization.
            sqlx::query("DELETE FROM _migrations WHERE version = 39")
                .execute(&pool)
                .await
                .unwrap();
            apply_versioned(&pool, 39, CATALOG_INTEGRITY_MIGRATION)
                .await
                .unwrap();
        }
        let devices: Vec<(String, String)> =
            sqlx::query_as("SELECT id, mac FROM devices ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            devices,
            [
                ("alias".to_owned(), "02:00:5E:00:00:02".to_owned()),
                ("existing".to_owned(), "02:00:5e:00:00:02".to_owned()),
                ("legacy".to_owned(), "02:00:5e:00:00:01".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn test_add_column_migration_is_idempotent() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::query("CREATE TABLE _migrations (version INTEGER PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE t (a TEXT, b TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        // `b` exists already (e.g. the migration ran under another number).
        apply_versioned(
            &pool,
            900,
            "ALTER TABLE t ADD COLUMN b TEXT;\nALTER TABLE t ADD COLUMN c INTEGER NOT NULL DEFAULT 0;",
        )
        .await
        .expect("existing column skipped");
        let cols: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('t')")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(cols, 3);
        assert_eq!(
            added_column("ALTER TABLE changes ADD COLUMN restore_state TEXT"),
            Some(("changes".into(), "restore_state".into()))
        );
        assert_eq!(added_column("CREATE TABLE x (a TEXT)"), None);
    }

    /// A build-host database that ran the draft 042 (old reservation table,
    /// version 42 recorded) still gets the current reservation table: it
    /// ships as 043.
    #[tokio::test]
    async fn test_stale_draft_042_database_gets_the_reservation_table() {
        let path = std::env::temp_dir().join(format!("panoptikon-mig-{}.db", uuid::Uuid::new_v4()));
        let pool = init(path.to_str().unwrap()).await.unwrap();
        sqlx::query("DROP TABLE mesh_restore_reservations")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE mesh_login_reservations (node_ip TEXT PRIMARY KEY, created_at TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM _migrations WHERE version = 43")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT OR IGNORE INTO _migrations (version) VALUES (42)")
            .execute(&pool)
            .await
            .unwrap();
        run_migrations(&pool).await.unwrap();
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'mesh_%reservations'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(tables, vec!["mesh_restore_reservations".to_string()]);
        pool.close().await;
        let _ = std::fs::remove_file(path);
    }

    /// Gate review #5: a draft database that recorded version 39 (and an
    /// early 043) for other migrations, so the catalog migration never ran,
    /// converges at 044: the alerts index exists and legacy MACs are
    /// normalised.
    #[tokio::test]
    async fn test_draft_039_database_converges_at_044() {
        let pool = init(":memory:").await.unwrap();
        // Draft state: 39 and an early 043 recorded, the index and MAC
        // normalisation missing, 044 not applied yet.
        sqlx::query("DROP INDEX idx_alerts_open_groups")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO devices (id, mac, first_seen_at, last_seen_at) VALUES \
                ('legacy', '02-00-5E-00-00-01', datetime('now'), datetime('now'))",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM _migrations WHERE version = 44")
            .execute(&pool)
            .await
            .unwrap();
        let recorded_39: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM _migrations WHERE version IN (39, 43)")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(recorded_39, 2);

        run_migrations(&pool).await.unwrap();
        let index: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_alerts_open_groups'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(index, 1);
        let mac: String = sqlx::query_scalar("SELECT mac FROM devices WHERE id = 'legacy'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(mac, "02:00:5e:00:00:01");
        // Running again changes nothing.
        run_migrations(&pool).await.unwrap();
    }

    /// Existing alerts: only a certain end lowers one.
    #[tokio::test]
    async fn alert_problem_end_migration_keeps_uncertain_problems_open() {
        let pool = init(":memory:").await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO devices (id, mac, first_seen_at, last_seen_at, is_online) VALUES
                ('back', '02:00:5e:00:00:01', '2026-12-01', '2026-12-01', 1),
                ('gone', '02:00:5e:00:00:02', '2026-12-01', '2026-12-01', 0),
                ('unlogged', '02:00:5e:00:00:03', '2026-12-01', '2026-12-01', 1);
             INSERT INTO device_state_log (device_id, state, changed_at) VALUES
                ('back', 'online', '2026-12-01T09:00:00+00:00'),
                ('back', 'online', '2026-12-01T11:00:00+00:00'),
                ('gone', 'online', '2026-12-01T11:00:00+00:00'),
                ('gone', 'offline', '2026-12-01T11:05:00+00:00'),
                ('unlogged', 'online', '2026-12-01T09:00:00+00:00');
             INSERT INTO agents (id, api_key_hash, is_online, last_report_at) VALUES
                ('agent-back', 'x', 1, '2026-12-01T11:00:00+00:00'),
                ('agent-gone', 'x', 0, '2026-12-01T11:00:00+00:00');
             INSERT INTO alerts (id, type, device_id, agent_id, message, severity, created_at) VALUES
                ('d-back', 'device_offline', 'back', NULL, 'm', 'WARNING', '2026-12-01T10:00:00+00:00'),
                ('d-gone', 'device_offline', 'gone', NULL, 'm', 'WARNING', '2026-12-01T10:00:00+00:00'),
                ('d-unlogged', 'device_offline', 'unlogged', NULL, 'm', 'WARNING', '2026-12-01T10:00:00+00:00'),
                ('a-back', 'agent_offline', NULL, 'agent-back', 'm', 'WARNING', '2026-12-01T10:00:00+00:00'),
                ('a-gone', 'agent_offline', NULL, 'agent-gone', 'm', 'WARNING', '2026-12-01T10:00:00+00:00'),
                ('s-over', 'mesh_drift', NULL, NULL, 'Xiaomi mesh has 1 verified satellites (2 expected, 1 unverified)', 'CRITICAL', '2026-12-01 10:00:00'),
                ('s-first-text', 'mesh_drift', NULL, NULL, 'Mesh topology shows 0 of 3 satellites', 'CRITICAL', '2026-12-01 09:00:00'),
                ('s-first-text-new', 'mesh_drift', NULL, NULL, 'Mesh topology shows 0 of 3 satellites', 'CRITICAL', '2026-12-01 12:00:00'),
                ('s-end', 'mesh_drift', NULL, NULL, 'All expected Xiaomi mesh satellites are verified', 'INFO', '2026-12-01 11:00:00'),
                ('s-new', 'mesh_drift', NULL, NULL, 'Xiaomi mesh has 0 verified satellites (2 expected, 2 unverified)', 'CRITICAL', '2026-12-01 12:00:00'),
                ('n-drift', 'mesh_drift', NULL, NULL, 'Mesh node 192.0.2.3 drifted: band5_on off (want on)', 'WARNING', '2026-12-01 10:00:00'),
                ('n-text', 'mesh_drift', NULL, NULL, 'Mesh node 192.0.2.3 is back in the desired state', 'INFO', '2026-12-01 10:30:00');
             DELETE FROM _migrations WHERE version = 45;",
        )
        .execute(&pool)
        .await
        .unwrap();
        run_migrations(&pool).await.unwrap();
        let over: Vec<String> =
            sqlx::query_scalar("SELECT id FROM alerts WHERE resolved_at IS NOT NULL ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(over, ["a-back", "d-back", "s-first-text", "s-over"]);
    }

    #[tokio::test]
    async fn test_migrations_idempotent() {
        let pool = init(":memory:").await.expect("First init failed");
        // Running migrations again should not fail (idempotent).
        run_migrations(&pool)
            .await
            .expect("Second migration run should succeed");
    }

    #[tokio::test]
    async fn test_migration_tracking_table_exists() {
        let pool = init(":memory:").await.expect("DB init failed");

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='_migrations'",
        )
        .fetch_one(&pool)
        .await
        .expect("Query failed");

        assert_eq!(count, 1, "_migrations tracking table should exist");
    }

    #[tokio::test]
    async fn test_migration_version_recorded() {
        let pool = init(":memory:").await.expect("DB init failed");

        let version: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _migrations WHERE version = 1")
            .fetch_one(&pool)
            .await
            .expect("Query failed");

        assert_eq!(version, 1, "Migration version 1 should be recorded");
    }

    #[tokio::test]
    async fn test_settings_get_default_empty() {
        let pool = init(":memory:").await.expect("DB init failed");

        let row: Option<(String,)> =
            sqlx::query_as(r#"SELECT value FROM settings WHERE key = 'webhook_url'"#)
                .fetch_optional(&pool)
                .await
                .expect("Query failed");

        assert!(row.is_none(), "Fresh DB should have no webhook_url setting");
    }

    #[tokio::test]
    async fn test_settings_set_and_get() {
        let pool = init(":memory:").await.expect("DB init failed");

        let url = "https://example.com/webhook";

        sqlx::query(
            r#"INSERT INTO settings (key, value) VALUES ('webhook_url', ?)
               ON CONFLICT(key) DO UPDATE SET value = excluded.value"#,
        )
        .bind(url)
        .execute(&pool)
        .await
        .expect("Insert failed");

        let row: Option<(String,)> =
            sqlx::query_as(r#"SELECT value FROM settings WHERE key = 'webhook_url'"#)
                .fetch_optional(&pool)
                .await
                .expect("Query failed");

        assert_eq!(
            row.map(|(v,)| v),
            Some(url.to_string()),
            "webhook_url should be readable after set"
        );
    }
}
