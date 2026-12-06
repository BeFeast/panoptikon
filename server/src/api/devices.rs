use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::{collections::HashMap, net::UdpSocket};

use super::{AppError, AppState};

/// Agent summary attached to a device response.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AgentSummary {
    pub id: String,
    pub name: Option<String>,
    pub is_online: bool,
    pub cpu_percent: Option<f64>,
    pub memory_percent: Option<f64>,
}

/// A device as returned by the API.
#[derive(Debug, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub mac: String,
    pub name: Option<String>,
    pub hostname: Option<String>,
    pub vendor: Option<String>,
    pub icon: String,
    pub notes: Option<String>,
    pub is_known: bool,
    pub is_favorite: bool,
    pub first_seen_at: String,
    pub last_seen_at: String,
    pub is_online: bool,
    /// Current IP address(es) from device_ips table
    pub ips: Vec<String>,
    /// Last observation of each current IP, independent of the device last seen time.
    #[serde(default)]
    pub ip_seen_at: HashMap<String, String>,
    /// mDNS/Bonjour discovered service types (comma-separated)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mdns_services: Option<String>,
    /// Linked agent summary (if any)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentSummary>,
    /// Muted until timestamp (if device is muted)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted_until: Option<String>,
    /// OS family (e.g. "iOS", "Android", "Windows", "Linux", "macOS")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_family: Option<String>,
    /// OS version string (if known)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    /// Device type (e.g. "phone", "laptop", "router", "printer")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_type: Option<String>,
    /// Device model name (e.g. "iPhone SE 2022")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_model: Option<String>,
    /// Device brand (e.g. "Apple", "Samsung")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_brand: Option<String>,
    /// Which enrichment source provided the identification
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enrichment_source: Option<String>,
    /// Whether user has manually corrected the enrichment
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enrichment_corrected: Option<bool>,
    /// Whether the MAC address is locally administered (randomized)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_randomized_mac: Option<bool>,
    /// Custom name override (user-defined)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
    /// Custom device type override
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_type: Option<String>,
    /// Custom OS override
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_os: Option<String>,
    /// Custom vendor/manufacturer override
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_vendor: Option<String>,
    /// Custom model override
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_model: Option<String>,
    /// Icon override (user-picked)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_override: Option<String>,
    /// Whether this device was manually created (not auto-discovered)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_manual: Option<bool>,
    /// Physical location
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Asset owner
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Comma-separated tags
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<String>,
    /// Manual CPU spec entry
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_manual: Option<String>,
    /// Manual RAM spec entry
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ram_manual: Option<String>,
    /// Manual disk spec entry
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_manual: Option<String>,
    /// Purchase date
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purchase_date: Option<String>,
    /// Warranty expiry date
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warranty_expiry: Option<String>,
    /// Serial number (manual entry)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    /// Critical/pinned flag for infrastructure health calculation.
    /// NULL = auto-detect, true = manually pinned, false = manually excluded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_critical: Option<bool>,
    /// 24-hour online/offline status timeline (one boolean per hour, oldest first).
    /// Only populated on the list endpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_timeline: Option<Vec<bool>>,
}

/// Request body for creating a device.
#[derive(Debug, Deserialize)]
pub struct CreateDevice {
    pub mac: Option<String>,
    pub name: Option<String>,
    pub hostname: Option<String>,
    /// Manual asset fields
    pub is_manual: Option<bool>,
    pub ip: Option<String>,
    pub custom_name: Option<String>,
    pub custom_type: Option<String>,
    pub custom_os: Option<String>,
    pub custom_vendor: Option<String>,
    pub custom_model: Option<String>,
    pub notes: Option<String>,
    pub location: Option<String>,
    pub owner: Option<String>,
    pub tags: Option<String>,
    pub cpu_manual: Option<String>,
    pub ram_manual: Option<String>,
    pub disk_manual: Option<String>,
    pub purchase_date: Option<String>,
    pub warranty_expiry: Option<String>,
    pub serial_number: Option<String>,
}

/// Request body for updating a device.
#[derive(Debug, Default, Deserialize)]
pub struct UpdateDevice {
    pub name: Option<String>,
    pub icon: Option<String>,
    pub notes: Option<String>,
    pub is_known: Option<bool>,
    pub is_favorite: Option<bool>,
    pub is_critical: Option<bool>,
    pub custom_name: Option<String>,
    pub custom_type: Option<String>,
    pub custom_os: Option<String>,
    pub custom_vendor: Option<String>,
    pub custom_model: Option<String>,
    pub icon_override: Option<String>,
    pub location: Option<String>,
    pub owner: Option<String>,
    pub tags: Option<String>,
    /// Tags to add to the stored value (instead of replacing it with `tags`).
    pub tags_add: Option<Vec<String>>,
    /// Tags to remove from the stored value.
    pub tags_remove: Option<Vec<String>>,
    /// The order the operator gave: listed tags come first in this order,
    /// tags others added meanwhile follow in their stored order.
    pub tags_order: Option<Vec<String>>,
    pub cpu_manual: Option<String>,
    pub ram_manual: Option<String>,
    pub disk_manual: Option<String>,
    pub purchase_date: Option<String>,
    pub warranty_expiry: Option<String>,
    pub serial_number: Option<String>,
}

impl Device {
    fn from_row(row: sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        let agent = match row.try_get::<Option<String>, _>("agent_id") {
            Ok(Some(agent_id)) => Some(AgentSummary {
                id: agent_id,
                name: row.try_get("agent_name")?,
                is_online: row.try_get::<i32, _>("agent_is_online").unwrap_or(0) != 0,
                cpu_percent: row.try_get("agent_cpu_percent")?,
                memory_percent: row.try_get("agent_memory_percent")?,
            }),
            _ => None,
        };

        Ok(Self {
            id: row.try_get("id")?,
            mac: row.try_get("mac")?,
            name: row.try_get("name")?,
            hostname: row.try_get("hostname")?,
            vendor: row.try_get("vendor")?,
            icon: row
                .try_get::<String, _>("icon")
                .unwrap_or_else(|_| "device".to_string()),
            notes: row.try_get("notes")?,
            is_known: row.try_get::<i32, _>("is_known").unwrap_or(0) != 0,
            is_favorite: row.try_get::<i32, _>("is_favorite").unwrap_or(0) != 0,
            first_seen_at: row.try_get("first_seen_at")?,
            last_seen_at: row.try_get("last_seen_at")?,
            is_online: row.try_get::<i32, _>("is_online").unwrap_or(0) != 0,
            ips: vec![], // populated after query
            ip_seen_at: HashMap::new(),
            mdns_services: row.try_get("mdns_services").unwrap_or(None),
            agent,
            muted_until: row.try_get("muted_until").unwrap_or(None),
            os_family: row.try_get("os_family").unwrap_or(None),
            os_version: row.try_get("os_version").unwrap_or(None),
            device_type: row.try_get("device_type").unwrap_or(None),
            device_model: row.try_get("device_model").unwrap_or(None),
            device_brand: row.try_get("device_brand").unwrap_or(None),
            enrichment_source: row.try_get("enrichment_source").unwrap_or(None),
            enrichment_corrected: row
                .try_get::<i32, _>("enrichment_corrected")
                .ok()
                .map(|v| v != 0),
            is_randomized_mac: row
                .try_get::<i32, _>("is_randomized_mac")
                .ok()
                .map(|v| v != 0),
            custom_name: row.try_get("custom_name").unwrap_or(None),
            custom_type: row.try_get("custom_type").unwrap_or(None),
            custom_os: row.try_get("custom_os").unwrap_or(None),
            custom_vendor: row.try_get("custom_vendor").unwrap_or(None),
            custom_model: row.try_get("custom_model").unwrap_or(None),
            icon_override: row.try_get("icon_override").unwrap_or(None),
            is_manual: row.try_get::<i32, _>("is_manual").ok().map(|v| v != 0),
            location: row.try_get("location").unwrap_or(None),
            owner: row.try_get("owner").unwrap_or(None),
            tags: row.try_get("tags").unwrap_or(None),
            cpu_manual: row.try_get("cpu_manual").unwrap_or(None),
            ram_manual: row.try_get("ram_manual").unwrap_or(None),
            disk_manual: row.try_get("disk_manual").unwrap_or(None),
            purchase_date: row.try_get("purchase_date").unwrap_or(None),
            warranty_expiry: row.try_get("warranty_expiry").unwrap_or(None),
            serial_number: row.try_get("serial_number").unwrap_or(None),
            is_critical: row
                .try_get::<Option<i32>, _>("is_critical")
                .unwrap_or(None)
                .map(|v| v != 0),
            status_timeline: None,
        })
    }
}

/// GET /api/v1/devices — list all devices.
pub async fn list(State(state): State<AppState>) -> Result<Json<Vec<Device>>, AppError> {
    let rows = sqlx::query(
        r#"
        SELECT d.id, d.mac, d.name, d.hostname, d.vendor, d.icon, d.notes,
               d.is_known, d.is_favorite, d.first_seen_at, d.last_seen_at, d.is_online,
               d.mdns_services, d.muted_until,
               d.os_family, d.os_version, d.device_type, d.device_model,
               d.device_brand, d.enrichment_source, d.enrichment_corrected, d.is_randomized_mac,
               d.custom_name, d.custom_type, d.custom_os, d.custom_vendor, d.custom_model, d.icon_override,
               d.is_manual, d.location, d.owner, d.tags, d.cpu_manual, d.ram_manual, d.disk_manual,
               d.purchase_date, d.warranty_expiry, d.serial_number,
               d.is_critical,
               a.id AS agent_id,
               a.name AS agent_name,
               r.cpu_percent AS agent_cpu_percent,
               CASE WHEN r.mem_total IS NOT NULL AND r.mem_total > 0
                    THEN CAST(r.mem_used AS REAL) * 100.0 / r.mem_total
                    ELSE NULL END AS agent_memory_percent,
               CASE WHEN a.last_report_at IS NOT NULL
                         AND a.last_report_at > datetime('now', '-120 seconds')
                    THEN 1 ELSE 0 END AS agent_is_online
        FROM devices d
        LEFT JOIN agents a ON a.device_id = d.id
        LEFT JOIN agent_reports r ON r.agent_id = a.id
            AND r.reported_at = (
                SELECT MAX(ar.reported_at) FROM agent_reports ar WHERE ar.agent_id = a.id
            )
        ORDER BY d.last_seen_at DESC
    "#,
    )
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        tracing::error!("Failed to list devices: {e}");
        AppError::Internal(e.to_string())
    })?;

    let mut devices: Vec<Device> = rows
        .into_iter()
        .filter_map(|r| Device::from_row(r).ok())
        .collect();

    // Fetch current IPs for all devices in one query
    if !devices.is_empty() {
        let ip_rows = sqlx::query(
            "SELECT device_id, ip, seen_at FROM device_ips WHERE is_current = 1 ORDER BY device_id",
        )
        .fetch_all(&state.db)
        .await
        .unwrap_or_default();

        for ip_row in ip_rows {
            let device_id: String = ip_row.try_get("device_id").unwrap_or_default();
            let ip: String = ip_row.try_get("ip").unwrap_or_default();
            if let Some(dev) = devices.iter_mut().find(|d| d.id == device_id) {
                dev.ip_seen_at.insert(ip.clone(), ip_row.get("seen_at"));
                dev.ips.push(ip);
            }
        }
    }

    // Compute 24-hour status timeline (24 hourly buckets) for all devices.
    if !devices.is_empty() {
        let now = chrono::Utc::now();
        let cutoff = now - chrono::Duration::hours(24);
        let cutoff_str = cutoff.to_rfc3339();

        // Fetch all events in the 24h window
        let event_rows = sqlx::query(
            r#"SELECT device_id, event_type, occurred_at
               FROM device_events
               WHERE occurred_at >= ?
               ORDER BY device_id, occurred_at ASC"#,
        )
        .bind(&cutoff_str)
        .fetch_all(&state.db)
        .await
        .unwrap_or_default();

        // Fetch the last event before the 24h window for each device (initial state)
        let prior_rows = sqlx::query(
            r#"SELECT e.device_id, e.event_type
               FROM device_events e
               INNER JOIN (
                   SELECT device_id, MAX(occurred_at) AS max_at
                   FROM device_events
                   WHERE occurred_at < ?
                   GROUP BY device_id
               ) latest ON e.device_id = latest.device_id AND e.occurred_at = latest.max_at"#,
        )
        .bind(&cutoff_str)
        .fetch_all(&state.db)
        .await
        .unwrap_or_default();

        // Build maps
        let mut prior_state: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        for row in &prior_rows {
            let did: String = row.try_get("device_id").unwrap_or_default();
            let etype: String = row.try_get("event_type").unwrap_or_default();
            prior_state.insert(did, etype == "online");
        }

        let mut events_by_device: std::collections::HashMap<
            String,
            Vec<(chrono::DateTime<chrono::Utc>, bool)>,
        > = std::collections::HashMap::new();
        for row in &event_rows {
            let did: String = row.try_get("device_id").unwrap_or_default();
            let etype: String = row.try_get("event_type").unwrap_or_default();
            let occurred_str: String = row.try_get("occurred_at").unwrap_or_default();
            let occurred = chrono::DateTime::parse_from_rfc3339(&occurred_str)
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .or_else(|_| {
                    chrono::NaiveDateTime::parse_from_str(&occurred_str, "%Y-%m-%d %H:%M:%S")
                        .map(|ndt| ndt.and_utc())
                })
                .unwrap_or(now);
            events_by_device
                .entry(did)
                .or_default()
                .push((occurred, etype == "online"));
        }

        // Compute 24 hourly buckets per device
        for dev in devices.iter_mut() {
            let mut current = *prior_state.get(&dev.id).unwrap_or(&false);
            let events = events_by_device.get(&dev.id);
            let mut timeline = Vec::with_capacity(24);
            let mut event_idx = 0usize;

            for hour in 0..24 {
                let bucket_start = cutoff + chrono::Duration::hours(hour);
                // Advance through events up to bucket_start
                if let Some(evts) = events {
                    while event_idx < evts.len() && evts[event_idx].0 <= bucket_start {
                        current = evts[event_idx].1;
                        event_idx += 1;
                    }
                }
                timeline.push(current);
            }
            dev.status_timeline = Some(timeline);
        }
    }

    Ok(Json(devices))
}

/// GET /api/v1/devices/:id — get a single device.
pub async fn get_one(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Device>, AppError> {
    let row = sqlx::query(
        r#"
        SELECT d.id, d.mac, d.name, d.hostname, d.vendor, d.icon, d.notes,
               d.is_known, d.is_favorite, d.first_seen_at, d.last_seen_at, d.is_online,
               d.mdns_services, d.muted_until,
               d.os_family, d.os_version, d.device_type, d.device_model,
               d.device_brand, d.enrichment_source, d.enrichment_corrected, d.is_randomized_mac,
               d.custom_name, d.custom_type, d.custom_os, d.custom_vendor, d.custom_model, d.icon_override,
               d.is_manual, d.location, d.owner, d.tags, d.cpu_manual, d.ram_manual, d.disk_manual,
               d.purchase_date, d.warranty_expiry, d.serial_number,
               d.is_critical,
               a.id AS agent_id,
               a.name AS agent_name,
               r.cpu_percent AS agent_cpu_percent,
               CASE WHEN r.mem_total IS NOT NULL AND r.mem_total > 0
                    THEN CAST(r.mem_used AS REAL) * 100.0 / r.mem_total
                    ELSE NULL END AS agent_memory_percent,
               CASE WHEN a.last_report_at IS NOT NULL
                         AND a.last_report_at > datetime('now', '-120 seconds')
                    THEN 1 ELSE 0 END AS agent_is_online
        FROM devices d
        LEFT JOIN agents a ON a.device_id = d.id
        LEFT JOIN agent_reports r ON r.agent_id = a.id
            AND r.reported_at = (
                SELECT MAX(ar.reported_at) FROM agent_reports ar WHERE ar.agent_id = a.id
            )
        WHERE d.id = ?
    "#,
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound)?;

    let mut device = Device::from_row(row)
        .map_err(|e| AppError::Internal(format!("Failed to parse device row: {e}")))?;

    // Fetch current IPs for the device.
    let ip_rows =
        sqlx::query("SELECT ip, seen_at FROM device_ips WHERE device_id = ? AND is_current = 1")
            .bind(&id)
            .fetch_all(&state.db)
            .await
            .unwrap_or_default();

    for ip_row in ip_rows {
        let ip: String = ip_row.try_get("ip").unwrap_or_default();
        device.ip_seen_at.insert(ip.clone(), ip_row.get("seen_at"));
        device.ips.push(ip);
    }

    Ok(Json(device))
}

/// Generate a locally-administered MAC address for manual devices without a real MAC.
/// Uses UUID v4 bytes to create a unique MAC with the locally-administered bit set.
fn generate_manual_mac() -> String {
    let uuid_bytes = uuid::Uuid::new_v4();
    let bytes = uuid_bytes.as_bytes();
    // Set locally administered bit (bit 1 of first octet) and clear multicast bit (bit 0)
    let first = (bytes[0] | 0x02) & 0xFE;
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        first, bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
    )
}

fn canonical_device_mac(mac: Option<&str>) -> Result<String, AppError> {
    let Some(mac) = mac.map(str::trim).filter(|mac| !mac.is_empty()) else {
        return Ok(generate_manual_mac());
    };
    let hex = mac.replace([':', '-'], "").to_ascii_lowercase();
    if hex.len() != 12 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::Validation("Enter a valid MAC address.".into()));
    }
    Ok((0..12)
        .step_by(2)
        .map(|i| &hex[i..i + 2])
        .collect::<Vec<_>>()
        .join(":"))
}

/// POST /api/v1/devices — create a new device.
pub async fn create(
    State(state): State<AppState>,
    Json(body): Json<CreateDevice>,
) -> Result<(StatusCode, Json<Device>), AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let is_manual = body.is_manual.unwrap_or(false);

    // For manual devices, MAC is optional — generate a unique locally-administered one if missing
    let mac = canonical_device_mac(body.mac.as_deref())?;

    let name = body.custom_name.clone().or(body.name.clone());

    sqlx::query(
        "INSERT INTO devices (id, mac, name, hostname, first_seen_at, last_seen_at, \
         is_manual, is_known, custom_name, custom_type, custom_os, custom_vendor, custom_model, \
         notes, location, owner, tags, cpu_manual, ram_manual, disk_manual, \
         purchase_date, warranty_expiry, serial_number) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&mac)
    .bind(&name)
    .bind(&body.hostname)
    .bind(&now)
    .bind(&now)
    .bind(is_manual as i32)
    .bind(if is_manual { 1 } else { 0 }) // manual devices are auto-known
    .bind(&body.custom_name)
    .bind(&body.custom_type)
    .bind(&body.custom_os)
    .bind(&body.custom_vendor)
    .bind(&body.custom_model)
    .bind(&body.notes)
    .bind(&body.location)
    .bind(&body.owner)
    .bind(&body.tags)
    .bind(&body.cpu_manual)
    .bind(&body.ram_manual)
    .bind(&body.disk_manual)
    .bind(&body.purchase_date)
    .bind(&body.warranty_expiry)
    .bind(&body.serial_number)
    .execute(&state.db)
    .await
    .map_err(|e| {
        if e.as_database_error()
            .is_some_and(|e| e.is_unique_violation())
        {
            return AppError::Conflict("A device with that MAC address already exists.".into());
        }
        tracing::error!("Failed to create device: {e}");
        AppError::Internal(e.to_string())
    })?;

    // If an IP was provided, insert it into device_ips for display
    let mut ips = vec![];
    if let Some(ref ip) = body.ip {
        if !ip.is_empty() {
            insert_device_ip(&state.db, &id, ip, &now)
                .await
                .map_err(|e| {
                    tracing::error!("Failed to insert device IP: {e}");
                    AppError::Internal(e.to_string())
                })?;
            ips.push(ip.clone());
        }
    }

    let device = Device {
        id,
        mac: mac.clone(),
        name,
        hostname: body.hostname,
        vendor: None,
        icon: "device".to_string(),
        notes: body.notes,
        is_known: is_manual,
        is_favorite: false,
        first_seen_at: now.clone(),
        last_seen_at: now.clone(),
        is_online: false,
        ip_seen_at: ips.iter().map(|ip| (ip.clone(), now.clone())).collect(),
        ips,
        mdns_services: None,
        agent: None,
        muted_until: None,
        os_family: None,
        os_version: None,
        device_type: None,
        device_model: None,
        device_brand: None,
        enrichment_source: None,
        enrichment_corrected: None,
        is_randomized_mac: None,
        custom_name: body.custom_name,
        custom_type: body.custom_type,
        custom_os: body.custom_os,
        custom_vendor: body.custom_vendor,
        custom_model: body.custom_model,
        icon_override: None,
        is_manual: Some(is_manual),
        location: body.location,
        owner: body.owner,
        tags: body.tags,
        cpu_manual: body.cpu_manual,
        ram_manual: body.ram_manual,
        disk_manual: body.disk_manual,
        purchase_date: body.purchase_date,
        warranty_expiry: body.warranty_expiry,
        serial_number: body.serial_number,
        is_critical: None,
        status_timeline: None,
    };

    Ok((StatusCode::CREATED, Json(device)))
}

/// Record `ip` as the current address of a device created by hand.
pub(crate) async fn insert_device_ip(
    db: &sqlx::SqlitePool,
    device_id: &str,
    ip: &str,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT OR IGNORE INTO device_ips (device_id, ip, seen_at, is_current) VALUES (?, ?, ?, 1)",
    )
    .bind(device_id)
    .bind(ip)
    .bind(now)
    .execute(db)
    .await?;
    Ok(())
}

/// PATCH /api/v1/devices/:id — update device fields.
///
/// Absent fields keep their value. For the catalog fields `notes`,
/// `location`, `owner` and `tags` an empty string clears the value.
/// `tags_add` / `tags_remove` / `tags_order` change the stored tags instead
/// of replacing them, so a tag another client added meanwhile (bulk Add tag)
/// is kept. All fields are written in one transaction.
pub async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateDevice>,
) -> Result<StatusCode, AppError> {
    let edit = TagEdit {
        add: clean_tags(body.tags_add.as_deref().unwrap_or_default())?,
        remove: clean_tags(body.tags_remove.as_deref().unwrap_or_default())?,
        order: clean_tags(body.tags_order.as_deref().unwrap_or_default())?,
    };
    if body.tags.is_some() && !edit.is_empty() {
        return Err(AppError::Validation(
            "Send either tags or tags_add/tags_remove/tags_order, not both.".into(),
        ));
    }
    let affected = update_device(&state.db, &id, &body, &edit)
        .await
        .map_err(|e| {
            tracing::error!("Failed to update device {id}: {e}");
            AppError::Internal(e.to_string())
        })?;

    if affected == 0 {
        return Err(AppError::NotFound);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// A change to the stored tags (lower-case tags).
#[derive(Debug, Default)]
struct TagEdit {
    add: Vec<String>,
    remove: Vec<String>,
    order: Vec<String>,
}

impl TagEdit {
    fn is_empty(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty() && self.order.is_empty()
    }
}

/// The device fields plus a tag edit, in one transaction.
async fn update_device(
    db: &sqlx::SqlitePool,
    id: &str,
    body: &UpdateDevice,
    edit: &TagEdit,
) -> Result<u64, sqlx::Error> {
    let mut tx = db.begin().await?;
    let affected = update_device_row_in(&mut tx, id, body).await?;
    if affected > 0 && !edit.is_empty() {
        edit_device_tags_in(&mut tx, id, edit).await?;
    }
    tx.commit().await?;
    Ok(affected)
}

#[derive(Debug, Deserialize)]
pub struct AddDeviceTag {
    tag: String,
}

/// POST /api/v1/devices/:id/tags — append a tag to the current value.
pub async fn add_tag(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<AddDeviceTag>,
) -> Result<StatusCode, AppError> {
    let tag = body.tag.trim().to_lowercase();
    if tag.is_empty() || tag.contains(',') {
        return Err(AppError::Validation("Enter one tag without commas.".into()));
    }
    if !append_device_tag(&state.db, &id, &tag).await? {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

fn clean_tags(tags: &[String]) -> Result<Vec<String>, AppError> {
    tags.iter()
        .map(|t| {
            let t = t.trim().to_lowercase();
            if t.is_empty() || t.contains(',') {
                Err(AppError::Validation("Enter one tag without commas.".into()))
            } else {
                Ok(t)
            }
        })
        .collect()
}

async fn append_device_tag(
    db: &sqlx::SqlitePool,
    id: &str,
    tag: &str,
) -> Result<bool, sqlx::Error> {
    let edit = TagEdit {
        add: vec![tag.to_string()],
        ..Default::default()
    };
    edit_device_tags(db, id, &edit).await
}

/// Apply a tag edit to the stored comma-separated value. Returns false when
/// the device does not exist.
async fn edit_device_tags(
    db: &sqlx::SqlitePool,
    id: &str,
    edit: &TagEdit,
) -> Result<bool, sqlx::Error> {
    let mut tx = db.begin().await?;
    let found = edit_device_tags_in(&mut tx, id, edit).await?;
    tx.commit().await?;
    Ok(found)
}

/// The tag edit inside the caller's transaction; false when the device does not exist.
async fn edit_device_tags_in(
    tx: &mut sqlx::SqliteConnection,
    id: &str,
    TagEdit { add, remove, order }: &TagEdit,
) -> Result<bool, sqlx::Error> {
    // Read under the write lock so another writer cannot update the tags
    // between this query and the write.
    let Some(tags) = sqlx::query_scalar::<_, Option<String>>(
        "UPDATE devices SET tags = tags WHERE id = ? RETURNING tags",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(false);
    };
    let tags = tags.unwrap_or_default();
    let mut kept: Vec<String> = tags
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty() && !remove.contains(&t.to_lowercase()))
        .map(str::to_string)
        .collect();
    for tag in add {
        if !remove.contains(tag) && !kept.iter().any(|t| t.to_lowercase() == *tag) {
            kept.push(tag.clone());
        }
    }
    // Stable: tags missing from `order` keep their relative place after the listed ones.
    if !order.is_empty() {
        kept.sort_by_key(|t| {
            order
                .iter()
                .position(|o| *o == t.to_lowercase())
                .unwrap_or(usize::MAX)
        });
    }
    let updated = kept.join(",");
    let before: Vec<&str> = tags
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if kept != before {
        sqlx::query("UPDATE devices SET tags = NULLIF(?, ''), updated_at = ? WHERE id = ?")
            .bind(updated)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    Ok(true)
}

/// Apply an [`UpdateDevice`] to one row; returns the number of rows changed.
/// The tag edit fields are not applied here (see `update_device`).
#[cfg(test)]
pub(crate) async fn update_device_row(
    db: &sqlx::SqlitePool,
    id: &str,
    body: &UpdateDevice,
) -> Result<u64, sqlx::Error> {
    let mut conn = db.acquire().await?;
    update_device_row_in(&mut conn, id, body).await
}

async fn update_device_row_in(
    conn: &mut sqlx::SqliteConnection,
    id: &str,
    body: &UpdateDevice,
) -> Result<u64, sqlx::Error> {
    let now = chrono::Utc::now().to_rfc3339();
    let result = sqlx::query(
        "UPDATE devices SET \
         name = COALESCE(?, name), \
         icon = COALESCE(?, icon), \
         notes = CASE WHEN ? IS NULL THEN notes ELSE NULLIF(?, '') END, \
         is_known = COALESCE(?, is_known), \
         is_favorite = COALESCE(?, is_favorite), \
         is_critical = COALESCE(?, is_critical), \
         custom_name = COALESCE(?, custom_name), \
         custom_type = COALESCE(?, custom_type), \
         custom_os = COALESCE(?, custom_os), \
         custom_vendor = COALESCE(?, custom_vendor), \
         custom_model = COALESCE(?, custom_model), \
         icon_override = COALESCE(?, icon_override), \
         location = CASE WHEN ? IS NULL THEN location ELSE NULLIF(?, '') END, \
         owner = CASE WHEN ? IS NULL THEN owner ELSE NULLIF(?, '') END, \
         tags = CASE WHEN ? IS NULL THEN tags ELSE NULLIF(?, '') END, \
         cpu_manual = COALESCE(?, cpu_manual), \
         ram_manual = COALESCE(?, ram_manual), \
         disk_manual = COALESCE(?, disk_manual), \
         purchase_date = COALESCE(?, purchase_date), \
         warranty_expiry = COALESCE(?, warranty_expiry), \
         serial_number = COALESCE(?, serial_number), \
         updated_at = ? \
         WHERE id = ?",
    )
    .bind(&body.name)
    .bind(&body.icon)
    .bind(&body.notes)
    .bind(&body.notes)
    .bind(body.is_known.map(|v| v as i32))
    .bind(body.is_favorite.map(|v| v as i32))
    .bind(body.is_critical.map(|v| v as i32))
    .bind(&body.custom_name)
    .bind(&body.custom_type)
    .bind(&body.custom_os)
    .bind(&body.custom_vendor)
    .bind(&body.custom_model)
    .bind(&body.icon_override)
    .bind(&body.location)
    .bind(&body.location)
    .bind(&body.owner)
    .bind(&body.owner)
    .bind(&body.tags)
    .bind(&body.tags)
    .bind(&body.cpu_manual)
    .bind(&body.ram_manual)
    .bind(&body.disk_manual)
    .bind(&body.purchase_date)
    .bind(&body.warranty_expiry)
    .bind(&body.serial_number)
    .bind(&now)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected())
}

/// DELETE /api/v1/devices/:id/custom — reset all manual overrides to auto-detected values.
pub async fn reset_custom(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    let now = chrono::Utc::now().to_rfc3339();

    let result = sqlx::query(
        "UPDATE devices SET \
         custom_name = NULL, \
         custom_type = NULL, \
         custom_os = NULL, \
         custom_vendor = NULL, \
         custom_model = NULL, \
         icon_override = NULL, \
         notes = NULL, \
         location = NULL, \
         owner = NULL, \
         tags = NULL, \
         cpu_manual = NULL, \
         ram_manual = NULL, \
         disk_manual = NULL, \
         purchase_date = NULL, \
         warranty_expiry = NULL, \
         serial_number = NULL, \
         is_critical = NULL, \
         updated_at = ? \
         WHERE id = ?",
    )
    .bind(&now)
    .bind(&id)
    .execute(&state.db)
    .await
    .map_err(|e| {
        tracing::error!("Failed to reset custom fields for device {id}: {e}");
        AppError::Internal(e.to_string())
    })?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// A device event (online/offline transition).
#[derive(Debug, Serialize, Deserialize)]
pub struct DeviceEvent {
    pub id: i64,
    pub event_type: String,
    pub occurred_at: String,
}

/// Query parameters for the events endpoint.
#[derive(Debug, Deserialize)]
pub struct EventsQuery {
    pub limit: Option<i64>,
}

/// GET /api/v1/devices/:id/events?limit=50 — list recent state-change events.
pub async fn events(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<EventsQuery>,
) -> Result<Json<Vec<DeviceEvent>>, AppError> {
    let limit = params.limit.unwrap_or(50).min(500);

    let rows = sqlx::query(
        r#"SELECT id, event_type, occurred_at FROM device_events WHERE device_id = ? ORDER BY occurred_at DESC LIMIT ?"#,
    )
    .bind(&id)
    .bind(limit)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        tracing::error!("Failed to fetch device events for {id}: {e}");
        AppError::Internal(e.to_string())
    })?;

    let events: Vec<DeviceEvent> = rows
        .into_iter()
        .map(|row| DeviceEvent {
            id: row.try_get("id").unwrap_or(0),
            event_type: row.try_get("event_type").unwrap_or_default(),
            occurred_at: row.try_get("occurred_at").unwrap_or_default(),
        })
        .collect();

    Ok(Json(events))
}

/// Uptime statistics for a device.
#[derive(Debug, Serialize, Deserialize)]
pub struct UptimeStats {
    pub uptime_percent: f64,
    pub online_seconds: i64,
    pub total_seconds: i64,
}

/// Query parameters for the uptime endpoint.
#[derive(Debug, Deserialize)]
pub struct UptimeQuery {
    pub days: Option<i64>,
}

/// GET /api/v1/devices/:id/uptime?days=7 — calculate uptime percentage.
pub async fn uptime(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<UptimeQuery>,
) -> Result<Json<UptimeStats>, AppError> {
    let days = params.days.unwrap_or(7).clamp(1, 365);
    let total_seconds = days * 86400;

    let cutoff = chrono::Utc::now() - chrono::Duration::days(days);
    let cutoff_str = cutoff.to_rfc3339();

    let rows = sqlx::query(
        r#"SELECT event_type, occurred_at FROM device_events WHERE device_id = ? AND occurred_at >= ? ORDER BY occurred_at ASC"#,
    )
    .bind(&id)
    .bind(&cutoff_str)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        tracing::error!("Failed to fetch uptime data for {id}: {e}");
        AppError::Internal(e.to_string())
    })?;

    let now = chrono::Utc::now();

    // Also fetch the last event before the cutoff to know starting state
    let prior_event: Option<String> = sqlx::query(
        r#"SELECT event_type FROM device_events WHERE device_id = ? AND occurred_at < ? ORDER BY occurred_at DESC LIMIT 1"#,
    )
    .bind(&id)
    .bind(&cutoff_str)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        tracing::error!("Failed to fetch prior event for {id}: {e}");
        AppError::Internal(e.to_string())
    })?
    .map(|row| row.try_get("event_type").unwrap_or_default());

    // Determine initial state at start of window
    let mut is_online = prior_event.as_deref() == Some("online");
    let mut online_seconds: i64 = 0;
    let mut last_time = cutoff;

    for row in &rows {
        let event_type: String = row.try_get("event_type").unwrap_or_default();
        let occurred_at_str: String = row.try_get("occurred_at").unwrap_or_default();

        let occurred_at = chrono::DateTime::parse_from_rfc3339(&occurred_at_str)
            .map(|dt| dt.with_timezone(&chrono::Utc))
            .or_else(|_| {
                chrono::NaiveDateTime::parse_from_str(&occurred_at_str, "%Y-%m-%d %H:%M:%S")
                    .map(|ndt| ndt.and_utc())
            })
            .unwrap_or(now);

        if is_online {
            let duration = (occurred_at - last_time).num_seconds().max(0);
            online_seconds += duration;
        }

        is_online = event_type == "online";
        last_time = occurred_at;
    }

    // Account for time from last event to now
    if is_online {
        let duration = (now - last_time).num_seconds().max(0);
        online_seconds += duration;
    }

    // Clamp online_seconds to total_seconds
    online_seconds = online_seconds.min(total_seconds);

    let uptime_percent = if total_seconds > 0 {
        (online_seconds as f64 / total_seconds as f64) * 100.0
    } else {
        0.0
    };

    Ok(Json(UptimeStats {
        uptime_percent,
        online_seconds,
        total_seconds,
    }))
}

/// Build a Wake-on-LAN magic packet from a MAC address string.
///
/// The magic packet is 102 bytes: 6 × 0xFF followed by 16 repetitions of the
/// 6-byte MAC address. Accepts MAC in "aa:bb:cc:dd:ee:ff" or "aa-bb-cc-dd-ee-ff" format.
pub fn build_magic_packet(mac: &str) -> Result<[u8; 102], String> {
    let mac_clean = mac.replace([':', '-'], "");
    if mac_clean.len() != 12 {
        return Err(format!("Invalid MAC address: {mac}"));
    }

    let mut mac_bytes = [0u8; 6];
    for i in 0..6 {
        mac_bytes[i] = u8::from_str_radix(&mac_clean[i * 2..i * 2 + 2], 16)
            .map_err(|_| format!("Invalid hex in MAC address: {mac}"))?;
    }

    let mut packet = [0u8; 102];
    // First 6 bytes: 0xFF
    packet[..6].fill(0xFF);
    // Next 96 bytes: MAC repeated 16 times
    for i in 0..16 {
        let offset = 6 + i * 6;
        packet[offset..offset + 6].copy_from_slice(&mac_bytes);
    }

    Ok(packet)
}

/// POST /api/v1/devices/:id/wake — send a Wake-on-LAN magic packet.
pub async fn wake(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    // Fetch the device to get its MAC address
    let row = sqlx::query(r#"SELECT mac FROM devices WHERE id = ?"#)
        .bind(&id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| {
            tracing::error!("Failed to fetch device {id} for WoL: {e}");
            AppError::Internal(e.to_string())
        })?
        .ok_or(AppError::NotFound)?;

    let mac: String = row.try_get("mac").map_err(|e| {
        tracing::error!("Failed to read MAC for device {id}: {e}");
        AppError::Internal(e.to_string())
    })?;

    if mac.is_empty() {
        return Err(AppError::Validation("Device has no MAC address".into()));
    }

    let packet = build_magic_packet(&mac).map_err(|e| {
        tracing::warn!("Invalid MAC for WoL on device {id}: {e}");
        AppError::Validation(e)
    })?;

    // Send magic packet via UDP broadcast
    let socket = UdpSocket::bind("0.0.0.0:0").map_err(|e| {
        tracing::error!("Failed to bind UDP socket for WoL: {e}");
        AppError::Internal(e.to_string())
    })?;

    socket.set_broadcast(true).map_err(|e| {
        tracing::error!("Failed to set SO_BROADCAST for WoL: {e}");
        AppError::Internal(e.to_string())
    })?;

    socket.send_to(&packet, "255.255.255.255:9").map_err(|e| {
        tracing::error!("Failed to send WoL magic packet for device {id}: {e}");
        AppError::Internal(e.to_string())
    })?;

    tracing::info!("Sent WoL magic packet for device {id} (MAC: {mac})");

    Ok(StatusCode::NO_CONTENT)
}

// ─── Port Scan ──────────────────────────────────────────

/// A single port entry from an nmap scan result.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct PortEntry {
    pub port: u16,
    pub protocol: String,
    pub state: String,
    pub service: String,
    pub version: String,
}

/// Response for the port scan endpoints.
#[derive(Debug, Serialize, Deserialize)]
pub struct PortScanResult {
    pub device_id: String,
    pub scanned_at: String,
    pub ports: Vec<PortEntry>,
}

/// Parse nmap text output into a list of open port entries.
///
/// Expects lines like:
/// ```text
/// 22/tcp   open  ssh     OpenSSH 8.4p1 Debian 5+deb11u1
/// 80/tcp   open  http    Apache httpd 2.4.54
/// 443/tcp  closed https
/// ```
///
/// Only ports with state "open" are returned.
pub fn parse_nmap_output(output: &str) -> Vec<PortEntry> {
    let mut results = Vec::new();

    for line in output.lines() {
        let trimmed = line.trim();
        // Match lines like "80/tcp   open  http   Apache httpd 2.4"
        // The pattern is: <port>/<proto>  <state>  <service>  [version...]
        if let Some(slash_pos) = trimmed.find('/') {
            // Port number must be at the start
            let port_str = &trimmed[..slash_pos];
            let port: u16 = match port_str.parse() {
                Ok(p) => p,
                Err(_) => continue,
            };

            let rest = &trimmed[slash_pos + 1..];
            // Split on whitespace to get: [proto, state, service, version...]
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 3 {
                continue;
            }

            let protocol = parts[0].to_string();
            let state = parts[1].to_string();

            // Only include open ports
            if state != "open" {
                continue;
            }

            let service = parts[2].to_string();
            let version = if parts.len() > 3 {
                parts[3..].join(" ")
            } else {
                String::new()
            };

            results.push(PortEntry {
                port,
                protocol,
                state,
                service,
                version,
            });
        }
    }

    results
}

/// POST /api/v1/devices/:id/scan — trigger an on-demand port scan.
///
/// Uses nmap when available for richer service/version detection,
/// otherwise falls back to an async TCP connect scan of the top-1000 ports.
pub async fn trigger_scan(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, impl IntoResponse> {
    // Check device exists and get its IP
    let ip: String = match sqlx::query_scalar(
        r#"SELECT ip FROM device_ips WHERE device_id = ? AND is_current = 1 LIMIT 1"#,
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await
    {
        Ok(Some(ip)) => ip,
        Ok(None) => {
            let exists: bool =
                sqlx::query_scalar::<_, i64>(r#"SELECT COUNT(*) FROM devices WHERE id = ?"#)
                    .bind(&id)
                    .fetch_one(&state.db)
                    .await
                    .unwrap_or(0)
                    > 0;
            if !exists {
                return Err((
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({"error": "Device not found"})),
                ));
            }
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "Device has no current IP address"})),
            ));
        }
        Err(e) => {
            tracing::error!("Failed to fetch device IP for scan: {e}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "Internal server error"})),
            ));
        }
    };

    // Rate limit: check last scan time
    let last_scan_at: Option<String> = sqlx::query_scalar(
        r#"SELECT scanned_at FROM port_scans WHERE device_id = ? ORDER BY scanned_at DESC LIMIT 1"#,
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await
    .unwrap_or(None);

    if let Some(ref last_at) = last_scan_at {
        if let Ok(last_time) = chrono::NaiveDateTime::parse_from_str(last_at, "%Y-%m-%d %H:%M:%S") {
            let now = chrono::Utc::now().naive_utc();
            let elapsed = (now - last_time).num_seconds();
            if elapsed < 60 {
                let retry_after = 60 - elapsed;
                return Err((
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({
                        "error": "Rate limited. Try again later.",
                        "retry_after": retry_after,
                    })),
                ));
            }
        }
    }

    // Validate IP
    let parsed_ip: std::net::IpAddr = ip.parse().map_err(|_| {
        tracing::error!("Invalid IP address for scan: {ip}");
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Invalid IP address"})),
        )
    })?;

    // Run port scan — nmap if available, TCP connect fallback otherwise
    let scan_result = crate::scanner::port_scanner::scan_host(parsed_ip).await;

    // Convert scanner PortEntry to API PortEntry
    let ports: Vec<PortEntry> = scan_result
        .ports
        .into_iter()
        .map(|p| PortEntry {
            port: p.port,
            protocol: p.protocol,
            state: p.state,
            service: p.service,
            version: p.version,
        })
        .collect();

    let result_json = serde_json::to_string(&ports).unwrap_or_else(|_| "[]".to_string());

    // Store in DB
    let scanned_at: String = sqlx::query_scalar(
        r#"INSERT INTO port_scans (device_id, result_json) VALUES (?, ?) RETURNING scanned_at"#,
    )
    .bind(&id)
    .bind(&result_json)
    .fetch_one(&state.db)
    .await
    .map_err(|e| {
        tracing::error!("Failed to store port scan result: {e}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "Failed to store scan result"})),
        )
    })?;

    Ok((
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-cache")],
        Json(PortScanResult {
            device_id: id,
            scanned_at,
            ports,
        }),
    ))
}

/// GET /api/v1/devices/:id/scan — get the latest cached port scan result.
/// Returns `null` (200 OK) when no scan has been performed yet.
pub async fn get_scan(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Option<PortScanResult>>, AppError> {
    let row = sqlx::query(
        r#"SELECT scanned_at, result_json FROM port_scans WHERE device_id = ? ORDER BY scanned_at DESC LIMIT 1"#,
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        tracing::error!("Failed to fetch port scan for device {id}: {e}");
        AppError::Internal(e.to_string())
    })?;

    match row {
        Some(row) => {
            let scanned_at: String = row.try_get("scanned_at").unwrap_or_default();
            let result_json: String = row.try_get("result_json").unwrap_or_default();
            let ports: Vec<PortEntry> = serde_json::from_str(&result_json).unwrap_or_default();

            Ok(Json(Some(PortScanResult {
                device_id: id,
                scanned_at,
                ports,
            })))
        }
        None => Ok(Json(None)),
    }
}

// ─── Enrichment Feedback ────────────────────────────────

/// Request body for correcting device enrichment.
#[derive(Debug, Deserialize)]
pub struct EnrichmentCorrection {
    pub os_family: Option<String>,
    pub os_version: Option<String>,
    pub device_type: Option<String>,
    pub device_model: Option<String>,
    pub device_brand: Option<String>,
}

/// PATCH /api/v1/devices/:id/enrichment — correct device enrichment data.
///
/// Sets `enrichment_corrected = 1` so automatic enrichment won't overwrite
/// the user's corrections.
pub async fn update_enrichment(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<EnrichmentCorrection>,
) -> Result<StatusCode, AppError> {
    let now = chrono::Utc::now().to_rfc3339();

    let result = sqlx::query(
        "UPDATE devices SET \
         os_family = COALESCE(?, os_family), \
         os_version = COALESCE(?, os_version), \
         device_type = COALESCE(?, device_type), \
         device_model = COALESCE(?, device_model), \
         device_brand = COALESCE(?, device_brand), \
         enrichment_corrected = 1, \
         enrichment_source = 'manual', \
         updated_at = ? \
         WHERE id = ?",
    )
    .bind(&body.os_family)
    .bind(&body.os_version)
    .bind(&body.device_type)
    .bind(&body.device_model)
    .bind(&body.device_brand)
    .bind(&now)
    .bind(&id)
    .execute(&state.db)
    .await
    .map_err(|e| {
        tracing::error!("Failed to update enrichment for device {id}: {e}");
        AppError::Internal(e.to_string())
    })?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// Check rate limit for port scans. Returns seconds remaining if rate limited.
pub async fn check_port_scan_rate_limit(
    db: &sqlx::SqlitePool,
    device_id: &str,
) -> Result<Option<i64>, sqlx::Error> {
    let last_scan_at: Option<String> = sqlx::query_scalar(
        r#"SELECT scanned_at FROM port_scans WHERE device_id = ? ORDER BY scanned_at DESC LIMIT 1"#,
    )
    .bind(device_id)
    .fetch_optional(db)
    .await?;

    if let Some(ref last_at) = last_scan_at {
        if let Ok(last_time) = chrono::NaiveDateTime::parse_from_str(last_at, "%Y-%m-%d %H:%M:%S") {
            let now = chrono::Utc::now().naive_utc();
            let elapsed = (now - last_time).num_seconds();
            if elapsed < 60 {
                return Ok(Some(60 - elapsed));
            }
        }
    }
    Ok(None)
}

/// Device sysinfo response — hardware inventory from agent.
#[derive(Debug, Serialize)]
pub struct DeviceSysinfo {
    pub device_id: String,
    pub reported_at: String,
    pub os_name: Option<String>,
    pub os_version: Option<String>,
    pub os_build: Option<String>,
    pub hardware_model: Option<String>,
    pub cpu_name: Option<String>,
    pub cpu_cores: Option<i32>,
    pub cpu_speed: Option<String>,
    pub ram_total: Option<String>,
    pub gpu_name: Option<String>,
    pub disk_name: Option<String>,
    pub disk_size: Option<String>,
    pub serial_number: Option<String>,
    pub hostname: Option<String>,
    pub uptime_seconds: Option<i64>,
    // Extended fastfetch fields:
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motherboard_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bios_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bios_vendor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ram_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ram_speed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_vram: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collector_source: Option<String>,
}

/// GET /api/v1/devices/:id/sysinfo — hardware inventory from agent.
pub async fn get_sysinfo(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Option<DeviceSysinfo>>, AppError> {
    let row = sqlx::query(
        r#"SELECT device_id, reported_at, os_name, os_version, os_build,
                  hardware_model, cpu_name, cpu_cores, cpu_speed, ram_total,
                  gpu_name, disk_name, disk_size, serial_number,
                  hostname, uptime_seconds,
                  motherboard_name, bios_version, bios_vendor,
                  ram_type, ram_speed, gpu_vram, gpu_type, collector_source
           FROM device_sysinfo
           WHERE device_id = ?"#,
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await?;

    let sysinfo = match row {
        Some(row) => Some(DeviceSysinfo {
            device_id: row.try_get("device_id")?,
            reported_at: row.try_get("reported_at")?,
            os_name: row.try_get("os_name")?,
            os_version: row.try_get("os_version")?,
            os_build: row.try_get("os_build")?,
            hardware_model: row.try_get("hardware_model")?,
            cpu_name: row.try_get("cpu_name")?,
            cpu_cores: row.try_get("cpu_cores")?,
            cpu_speed: row.try_get("cpu_speed")?,
            ram_total: row.try_get("ram_total")?,
            gpu_name: row.try_get("gpu_name")?,
            disk_name: row.try_get("disk_name")?,
            disk_size: row.try_get("disk_size")?,
            serial_number: row.try_get("serial_number")?,
            hostname: row.try_get("hostname")?,
            uptime_seconds: row.try_get("uptime_seconds")?,
            motherboard_name: row.try_get("motherboard_name")?,
            bios_version: row.try_get("bios_version")?,
            bios_vendor: row.try_get("bios_vendor")?,
            ram_type: row.try_get("ram_type")?,
            ram_speed: row.try_get("ram_speed")?,
            gpu_vram: row.try_get("gpu_vram")?,
            gpu_type: row.try_get("gpu_type")?,
            collector_source: row.try_get("collector_source")?,
        }),
        None => None,
    };

    Ok(Json(sysinfo))
}

/// POST /api/v1/devices/identify — manually trigger device identification
/// from external sources (MikroTik DHCP, Xiaomi router).
///
/// Useful when the user configures router credentials after devices are
/// already discovered. Re-queries all external sources and updates hostnames
/// for devices that don't already have one.
pub async fn identify_all(State(state): State<AppState>) -> Result<Json<IdentifyResult>, AppError> {
    // Fetch all devices with their MAC addresses.
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT id, mac FROM devices ORDER BY last_seen_at DESC")
            .fetch_all(&state.db)
            .await?;

    let count = rows.len();
    crate::scanner::device_identify::identify_from_external_sources(
        &state.db,
        &rows,
        &state.xiaomi_clients,
    )
    .await;

    // After external identification, re-run enrichment on devices that got new hostnames.
    for (device_id, mac) in &rows {
        let hostname: Option<String> =
            sqlx::query_scalar("SELECT hostname FROM devices WHERE id = ?")
                .bind(device_id)
                .fetch_optional(&state.db)
                .await?
                .flatten();
        let vendor: Option<String> = sqlx::query_scalar("SELECT vendor FROM devices WHERE id = ?")
            .bind(device_id)
            .fetch_optional(&state.db)
            .await?
            .flatten();
        let mdns_svcs: Option<String> =
            sqlx::query_scalar("SELECT mdns_services FROM devices WHERE id = ?")
                .bind(device_id)
                .fetch_optional(&state.db)
                .await?
                .flatten();
        let ip: Option<String> = sqlx::query_scalar(
            "SELECT ip FROM device_ips WHERE device_id = ? AND is_current = 1 LIMIT 1",
        )
        .bind(device_id)
        .fetch_optional(&state.db)
        .await?;

        let ip_str = ip.as_deref().unwrap_or("");
        crate::enrichment::enrich_device(
            &state.db,
            device_id,
            ip_str,
            mac,
            hostname.as_deref(),
            vendor.as_deref(),
            mdns_svcs.as_deref(),
            None,
        )
        .await;
    }

    Ok(Json(IdentifyResult {
        devices_checked: count,
    }))
}

#[derive(Debug, Serialize)]
pub struct IdentifyResult {
    pub devices_checked: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    /// Helper: create a fresh in-memory database with all migrations applied.
    async fn test_db() -> sqlx::SqlitePool {
        db::init(":memory:")
            .await
            .expect("in-memory DB init failed")
    }

    /// Helper: insert a test device and return its id.
    async fn insert_test_device(pool: &sqlx::SqlitePool, mac: &str) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            r#"INSERT INTO devices (id, mac, name, first_seen_at, last_seen_at)
               VALUES (?, ?, 'test-device', ?, ?)"#,
        )
        .bind(&id)
        .bind(mac)
        .bind(&now)
        .bind(&now)
        .execute(pool)
        .await
        .unwrap();
        id
    }

    #[test]
    fn device_write_canonicalizes_mac() {
        for raw in ["AA:BB:CC:DD:EE:FF", " AA-BB-CC-DD-EE-FF ", "AABBCCDDEEFF"] {
            assert_eq!(
                canonical_device_mac(Some(raw)).unwrap(),
                "aa:bb:cc:dd:ee:ff"
            );
        }
        assert!(matches!(
            canonical_device_mac(Some("invalid")),
            Err(AppError::Validation(_))
        ));
        let generated = canonical_device_mac(None).unwrap();
        assert_eq!(canonical_device_mac(Some(&generated)).unwrap(), generated);
    }

    #[tokio::test]
    async fn append_tag_keeps_existing_and_concurrent_edits() {
        let pool = test_db().await;
        let id = insert_test_device(&pool, "02:00:5e:00:00:72").await;
        let changed = UpdateDevice {
            tags: Some("Server, office printer".into()),
            ..Default::default()
        };
        update_device_row(&pool, &id, &changed).await.unwrap();

        let (a, b, retry) = tokio::join!(
            append_device_tag(&pool, &id, "media"),
            append_device_tag(&pool, &id, "iot"),
            append_device_tag(&pool, &id, "media"),
        );
        assert!(a.unwrap() && b.unwrap() && retry.unwrap());
        let tags: String = sqlx::query_scalar("SELECT tags FROM devices WHERE id = ?")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let mut tags: Vec<_> = tags.split(',').map(str::trim).collect();
        tags.sort_unstable();
        assert_eq!(tags, ["Server", "iot", "media", "office printer"]);
        assert!(!append_device_tag(&pool, "missing", "media").await.unwrap());
    }

    #[tokio::test]
    async fn tag_diff_keeps_a_concurrent_bulk_tag() {
        let pool = test_db().await;
        let id = insert_test_device(&pool, "02:00:5e:00:00:73").await;
        let changed = UpdateDevice {
            tags: Some("Server,media".into()),
            ..Default::default()
        };
        update_device_row(&pool, &id, &changed).await.unwrap();

        // The detail form loaded "server, media"; a bulk Add tag lands before Save.
        assert!(append_device_tag(&pool, &id, "iot").await.unwrap());
        let edit = TagEdit {
            add: vec!["office".to_string()],
            remove: vec!["media".to_string()],
            ..Default::default()
        };
        assert!(edit_device_tags(&pool, &id, &edit).await.unwrap());
        let tags: String = sqlx::query_scalar("SELECT tags FROM devices WHERE id = ?")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(tags, "Server,iot,office");

        // A reorder alone is saved; a tag missing from the order keeps its place after them.
        let reorder = TagEdit {
            order: vec!["office".to_string(), "server".to_string()],
            ..Default::default()
        };
        assert!(edit_device_tags(&pool, &id, &reorder).await.unwrap());
        let tags: String = sqlx::query_scalar("SELECT tags FROM devices WHERE id = ?")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(tags, "office,Server,iot");

        let all = TagEdit {
            remove: vec!["server".into(), "iot".into(), "office".into()],
            ..Default::default()
        };
        assert!(edit_device_tags(&pool, &id, &all).await.unwrap());
        let tags: Option<String> = sqlx::query_scalar("SELECT tags FROM devices WHERE id = ?")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(tags, None);
        assert!(!edit_device_tags(&pool, "missing", &edit).await.unwrap());
        assert!(clean_tags(&["a,b".to_string()]).is_err());
        assert_eq!(clean_tags(&[" IoT ".to_string()]).unwrap(), ["iot"]);
    }

    /// Helper: insert a test agent linked to a device and return its id.
    async fn insert_test_agent(pool: &sqlx::SqlitePool, device_id: &str) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let hash = bcrypt::hash("test_key", 4).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            r#"INSERT INTO agents (id, device_id, api_key_hash, name, last_report_at)
               VALUES (?, ?, ?, 'test-agent', ?)"#,
        )
        .bind(&id)
        .bind(device_id)
        .bind(&hash)
        .bind(&now)
        .execute(pool)
        .await
        .unwrap();
        id
    }

    /// Helper: insert an agent report.
    async fn insert_report(
        pool: &sqlx::SqlitePool,
        agent_id: &str,
        reported_at: &str,
        cpu_percent: f64,
        mem_used: i64,
        mem_total: i64,
    ) {
        sqlx::query(
            r#"INSERT INTO agent_reports (agent_id, reported_at, cpu_percent, mem_used, mem_total)
               VALUES (?, ?, ?, ?, ?)"#,
        )
        .bind(agent_id)
        .bind(reported_at)
        .bind(cpu_percent)
        .bind(mem_used)
        .bind(mem_total)
        .execute(pool)
        .await
        .unwrap();
    }

    /// Run the devices list query directly and return parsed Device structs.
    async fn query_devices(pool: &sqlx::SqlitePool) -> Vec<Device> {
        let rows = sqlx::query(
            r#"
            SELECT d.id, d.mac, d.name, d.hostname, d.vendor, d.icon, d.notes,
                   d.is_known, d.is_favorite, d.first_seen_at, d.last_seen_at, d.is_online,
                   d.mdns_services, d.muted_until,
                   d.os_family, d.os_version, d.device_type, d.device_model,
                   d.device_brand, d.enrichment_source, d.enrichment_corrected, d.is_randomized_mac,
                   d.custom_name, d.custom_type, d.custom_os, d.custom_vendor, d.custom_model, d.icon_override,
               d.is_manual, d.location, d.owner, d.tags, d.cpu_manual, d.ram_manual, d.disk_manual,
               d.purchase_date, d.warranty_expiry, d.serial_number,
               d.is_critical,
                   a.id AS agent_id,
                   a.name AS agent_name,
                   r.cpu_percent AS agent_cpu_percent,
                   CASE WHEN r.mem_total IS NOT NULL AND r.mem_total > 0
                        THEN CAST(r.mem_used AS REAL) * 100.0 / r.mem_total
                        ELSE NULL END AS agent_memory_percent,
                   CASE WHEN a.last_report_at IS NOT NULL
                             AND a.last_report_at > datetime('now', '-120 seconds')
                        THEN 1 ELSE 0 END AS agent_is_online
            FROM devices d
            LEFT JOIN agents a ON a.device_id = d.id
            LEFT JOIN agent_reports r ON r.agent_id = a.id
                AND r.reported_at = (
                    SELECT MAX(ar.reported_at) FROM agent_reports ar WHERE ar.agent_id = a.id
                )
            ORDER BY d.last_seen_at DESC
        "#,
        )
        .fetch_all(pool)
        .await
        .unwrap();

        rows.into_iter()
            .filter_map(|r| Device::from_row(r).ok())
            .collect()
    }

    #[tokio::test]
    async fn test_list_devices_no_agent() {
        let pool = test_db().await;
        insert_test_device(&pool, "AA:BB:CC:DD:EE:01").await;

        let devices = query_devices(&pool).await;
        assert_eq!(devices.len(), 1);
        assert!(
            devices[0].agent.is_none(),
            "Device without linked agent should have agent = None"
        );
    }

    #[tokio::test]
    async fn test_list_devices_with_agent() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:02").await;
        let agent_id = insert_test_agent(&pool, &device_id).await;
        let now = chrono::Utc::now().to_rfc3339();
        insert_report(&pool, &agent_id, &now, 45.5, 2048, 4096).await;

        let devices = query_devices(&pool).await;
        assert_eq!(devices.len(), 1);
        let agent = devices[0]
            .agent
            .as_ref()
            .expect("Device with linked agent should have agent populated");
        assert_eq!(agent.id, agent_id);
        assert!(agent.is_online, "Agent with recent report should be online");
        assert!(
            (agent.cpu_percent.unwrap() - 45.5).abs() < 0.01,
            "cpu_percent should be 45.5"
        );
        assert!(
            (agent.memory_percent.unwrap() - 50.0).abs() < 0.01,
            "memory_percent should be 50.0 (2048/4096*100)"
        );
    }

    #[tokio::test]
    async fn test_list_devices_agent_offline() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:03").await;
        let agent_id = insert_test_agent(&pool, &device_id).await;

        // Set last_report_at to a stale time (> 120 seconds ago).
        let stale_time = "2020-01-01T00:00:00Z";
        sqlx::query("UPDATE agents SET last_report_at = ? WHERE id = ?")
            .bind(stale_time)
            .bind(&agent_id)
            .execute(&pool)
            .await
            .unwrap();
        insert_report(&pool, &agent_id, stale_time, 10.0, 100, 1000).await;

        let devices = query_devices(&pool).await;
        assert_eq!(devices.len(), 1);
        let agent = devices[0]
            .agent
            .as_ref()
            .expect("Device with linked agent should have agent populated");
        assert!(
            !agent.is_online,
            "Agent with stale report should be offline"
        );
    }

    #[tokio::test]
    async fn test_memory_percent_calculation() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:04").await;
        let agent_id = insert_test_agent(&pool, &device_id).await;
        let now = chrono::Utc::now().to_rfc3339();

        // mem_used=1024, mem_total=4096 → 25.0%
        insert_report(&pool, &agent_id, &now, 0.0, 1024, 4096).await;

        let devices = query_devices(&pool).await;
        let agent = devices[0].agent.as_ref().unwrap();
        assert!(
            (agent.memory_percent.unwrap() - 25.0).abs() < 0.01,
            "memory_percent should be 25.0 (1024/4096*100)"
        );
    }

    #[tokio::test]
    async fn test_memory_percent_zero_total() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:05").await;
        let agent_id = insert_test_agent(&pool, &device_id).await;
        let now = chrono::Utc::now().to_rfc3339();

        // mem_total=0 → memory_percent should be None (avoid division by zero)
        insert_report(&pool, &agent_id, &now, 5.0, 100, 0).await;

        let devices = query_devices(&pool).await;
        let agent = devices[0].agent.as_ref().unwrap();
        assert!(
            agent.memory_percent.is_none(),
            "memory_percent should be None when mem_total is 0"
        );
    }

    // ─── Device Events Tests ────────────────────────────────

    /// Helper: insert a device event directly.
    async fn insert_device_event(
        pool: &sqlx::SqlitePool,
        device_id: &str,
        event_type: &str,
        occurred_at: &str,
    ) {
        sqlx::query(
            r#"INSERT INTO device_events (device_id, event_type, occurred_at) VALUES (?, ?, ?)"#,
        )
        .bind(device_id)
        .bind(event_type)
        .bind(occurred_at)
        .execute(pool)
        .await
        .unwrap();
    }

    /// Helper: count events for a device.
    async fn count_events(pool: &sqlx::SqlitePool, device_id: &str) -> i64 {
        sqlx::query_scalar(r#"SELECT COUNT(*) FROM device_events WHERE device_id = ?"#)
            .bind(device_id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn test_device_event_inserted_on_state_change() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:10").await;
        let now = chrono::Utc::now().to_rfc3339();

        // Set device to offline first
        sqlx::query(r#"UPDATE devices SET is_online = 0 WHERE id = ?"#)
            .bind(&device_id)
            .execute(&pool)
            .await
            .unwrap();

        // Simulate state change: offline → online
        let was_online = false;
        let new_online = true;

        if was_online != new_online {
            let event_type = if new_online { "online" } else { "offline" };
            sqlx::query(
                r#"INSERT INTO device_events (device_id, event_type, occurred_at) VALUES (?, ?, ?)"#,
            )
            .bind(&device_id)
            .bind(event_type)
            .bind(&now)
            .execute(&pool)
            .await
            .unwrap();
        }

        let count = count_events(&pool, &device_id).await;
        assert_eq!(count, 1, "One event should be created on state change");

        // Verify the event type
        let event_type: String =
            sqlx::query_scalar(r#"SELECT event_type FROM device_events WHERE device_id = ?"#)
                .bind(&device_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(event_type, "online", "Event type should be 'online'");
    }

    #[tokio::test]
    async fn test_no_event_if_state_unchanged() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:11").await;
        let now = chrono::Utc::now().to_rfc3339();

        // Set device to online
        sqlx::query(r#"UPDATE devices SET is_online = 1 WHERE id = ?"#)
            .bind(&device_id)
            .execute(&pool)
            .await
            .unwrap();

        // Simulate scan: device still online — no state change
        let was_online = true;
        let new_online = true;

        if was_online != new_online {
            sqlx::query(
                r#"INSERT INTO device_events (device_id, event_type, occurred_at) VALUES (?, ?, ?)"#,
            )
            .bind(&device_id)
            .bind("online")
            .bind(&now)
            .execute(&pool)
            .await
            .unwrap();
        }

        let count = count_events(&pool, &device_id).await;
        assert_eq!(count, 0, "No event should be created when state unchanged");
    }

    #[tokio::test]
    async fn test_events_endpoint_returns_sorted() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:12").await;

        // Insert events with different timestamps
        insert_device_event(&pool, &device_id, "online", "2026-02-20T10:00:00+00:00").await;
        insert_device_event(&pool, &device_id, "offline", "2026-02-20T12:00:00+00:00").await;
        insert_device_event(&pool, &device_id, "online", "2026-02-20T14:00:00+00:00").await;

        // Query events (should be sorted DESC by occurred_at)
        let rows: Vec<(String, String)> = sqlx::query(
            r#"SELECT event_type, occurred_at FROM device_events WHERE device_id = ? ORDER BY occurred_at DESC"#,
        )
        .bind(&device_id)
        .fetch_all(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|r| {
            let et: String = r.try_get("event_type").unwrap();
            let oa: String = r.try_get("occurred_at").unwrap();
            (et, oa)
        })
        .collect();

        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].0, "online", "Most recent event should be first");
        assert_eq!(rows[1].0, "offline");
        assert_eq!(rows[2].0, "online", "Oldest event should be last");
    }

    #[tokio::test]
    async fn test_uptime_calculation() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:13").await;

        // Create a known window of events within last 7 days
        // Timeline (relative to now):
        //   -6 days: online
        //   -5 days: offline  → 1 day online = 86400s
        //   -3 days: online
        //   -2 days: offline  → 1 day online = 86400s
        //   Total online: 2 days = 172800s out of 7 days = 604800s
        //   BUT there's also time from -2 days to now where device is offline

        let now = chrono::Utc::now();
        let t1 = (now - chrono::Duration::days(6)).to_rfc3339();
        let t2 = (now - chrono::Duration::days(5)).to_rfc3339();
        let t3 = (now - chrono::Duration::days(3)).to_rfc3339();
        let t4 = (now - chrono::Duration::days(2)).to_rfc3339();

        insert_device_event(&pool, &device_id, "online", &t1).await;
        insert_device_event(&pool, &device_id, "offline", &t2).await;
        insert_device_event(&pool, &device_id, "online", &t3).await;
        insert_device_event(&pool, &device_id, "offline", &t4).await;

        // Calculate uptime manually:
        // From cutoff (7 days ago) to t1 (6 days ago): offline → 1 day offline
        // t1 to t2: 1 day online
        // t2 to t3: 2 days offline
        // t3 to t4: 1 day online
        // t4 to now: 2 days offline
        // Total online: ~2 days = ~172800s
        // Total period: 7 days = 604800s
        // Uptime: ~28.57%

        // Query using the same logic as the uptime endpoint
        let days: i64 = 7;
        let total_seconds = days * 86400;
        let cutoff = now - chrono::Duration::days(days);
        let cutoff_str = cutoff.to_rfc3339();

        let rows = sqlx::query(
            r#"SELECT event_type, occurred_at FROM device_events WHERE device_id = ? AND occurred_at >= ? ORDER BY occurred_at ASC"#,
        )
        .bind(&device_id)
        .bind(&cutoff_str)
        .fetch_all(&pool)
        .await
        .unwrap();

        let prior_event: Option<String> = sqlx::query_scalar(
            r#"SELECT event_type FROM device_events WHERE device_id = ? AND occurred_at < ? ORDER BY occurred_at DESC LIMIT 1"#,
        )
        .bind(&device_id)
        .bind(&cutoff_str)
        .fetch_optional(&pool)
        .await
        .unwrap();

        let mut is_online = prior_event.as_deref() == Some("online");
        let mut online_seconds: i64 = 0;
        let mut last_time = cutoff;

        for row in &rows {
            let event_type: String = row.try_get("event_type").unwrap();
            let occurred_at_str: String = row.try_get("occurred_at").unwrap();
            let occurred_at = chrono::DateTime::parse_from_rfc3339(&occurred_at_str)
                .unwrap()
                .with_timezone(&chrono::Utc);

            if is_online {
                let duration = (occurred_at - last_time).num_seconds().max(0);
                online_seconds += duration;
            }

            is_online = event_type == "online";
            last_time = occurred_at;
        }

        if is_online {
            let duration = (now - last_time).num_seconds().max(0);
            online_seconds += duration;
        }

        online_seconds = online_seconds.min(total_seconds);

        let uptime_percent = (online_seconds as f64 / total_seconds as f64) * 100.0;

        // Expected: ~2 days online out of 7 ≈ 28.57%
        assert!(
            (uptime_percent - 28.57).abs() < 1.0,
            "Uptime should be approximately 28.57%, got {uptime_percent:.2}%"
        );
        assert!(
            online_seconds > 170000 && online_seconds < 175000,
            "Online seconds should be approximately 172800, got {online_seconds}"
        );
    }

    #[tokio::test]
    async fn test_event_retention_cleanup() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:14").await;

        // Insert an old event (40 days ago) and a recent event (1 day ago)
        let old_time = (chrono::Utc::now() - chrono::Duration::days(40)).to_rfc3339();
        let recent_time = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();

        insert_device_event(&pool, &device_id, "online", &old_time).await;
        insert_device_event(&pool, &device_id, "offline", &recent_time).await;

        // Verify both exist
        let count_before = count_events(&pool, &device_id).await;
        assert_eq!(count_before, 2, "Should have 2 events before cleanup");

        // Run retention cleanup (same as in db::run_migrations startup)
        sqlx::query(r#"DELETE FROM device_events WHERE occurred_at < datetime('now', '-30 days')"#)
            .execute(&pool)
            .await
            .unwrap();

        // Old event should be deleted, recent should remain
        let count_after = count_events(&pool, &device_id).await;
        assert_eq!(count_after, 1, "Only recent event should survive cleanup");

        // Verify the surviving event is the recent one
        let surviving_type: String =
            sqlx::query_scalar(r#"SELECT event_type FROM device_events WHERE device_id = ?"#)
                .bind(&device_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            surviving_type, "offline",
            "Surviving event should be the recent offline one"
        );
    }

    // ─── Wake-on-LAN (build_magic_packet) Tests ─────────────

    #[test]
    fn test_build_magic_packet_correct_length() {
        let packet = build_magic_packet("AA:BB:CC:DD:EE:FF").unwrap();
        assert_eq!(packet.len(), 102, "Magic packet must be exactly 102 bytes");
    }

    #[test]
    fn test_build_magic_packet_starts_with_ff() {
        let packet = build_magic_packet("AA:BB:CC:DD:EE:FF").unwrap();
        assert_eq!(&packet[..6], &[0xFF; 6], "First 6 bytes must all be 0xFF");
    }

    #[test]
    fn test_build_magic_packet_mac_repeated_16_times() {
        let packet = build_magic_packet("AA:BB:CC:DD:EE:FF").unwrap();
        let expected_mac = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF];
        for i in 0..16 {
            let offset = 6 + i * 6;
            assert_eq!(
                &packet[offset..offset + 6],
                &expected_mac,
                "MAC repetition {i} at offset {offset} does not match"
            );
        }
    }

    #[test]
    fn test_build_magic_packet_invalid_mac() {
        // Too short
        assert!(build_magic_packet("AA:BB:CC").is_err());
        // Invalid hex
        assert!(build_magic_packet("GG:HH:II:JJ:KK:LL").is_err());
        // Empty
        assert!(build_magic_packet("").is_err());
        // Too many octets
        assert!(build_magic_packet("AA:BB:CC:DD:EE:FF:00").is_err());
    }

    #[test]
    fn test_build_magic_packet_dash_format() {
        let packet = build_magic_packet("AA-BB-CC-DD-EE-FF").unwrap();
        assert_eq!(packet.len(), 102);
        let expected_mac = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF];
        // Verify first repetition
        assert_eq!(&packet[6..12], &expected_mac);
        // Verify last repetition
        assert_eq!(&packet[96..102], &expected_mac);
    }

    // ─── Port Scan Tests ────────────────────────────────────

    #[test]
    fn test_parse_nmap_output_open_ports() {
        let output = r#"Starting Nmap 7.93 ( https://nmap.org ) at 2026-02-20 22:00 UTC
Nmap scan report for 10.10.0.14
Host is up (0.0015s latency).
Not shown: 997 closed tcp ports (conn-refused)
PORT     STATE SERVICE VERSION
22/tcp   open  ssh     OpenSSH 8.4p1 Debian 5+deb11u1
80/tcp   open  http    Apache httpd 2.4.54
443/tcp  open  https

Service detection performed.
Nmap done: 1 IP address (1 host up) scanned in 6.42 seconds
"#;
        let ports = parse_nmap_output(output);
        assert_eq!(ports.len(), 3);

        assert_eq!(ports[0].port, 22);
        assert_eq!(ports[0].protocol, "tcp");
        assert_eq!(ports[0].state, "open");
        assert_eq!(ports[0].service, "ssh");
        assert_eq!(ports[0].version, "OpenSSH 8.4p1 Debian 5+deb11u1");

        assert_eq!(ports[1].port, 80);
        assert_eq!(ports[1].protocol, "tcp");
        assert_eq!(ports[1].service, "http");
        assert_eq!(ports[1].version, "Apache httpd 2.4.54");

        assert_eq!(ports[2].port, 443);
        assert_eq!(ports[2].service, "https");
        assert_eq!(ports[2].version, "");
    }

    #[test]
    fn test_parse_nmap_output_empty() {
        let output = r#"Starting Nmap 7.93 ( https://nmap.org ) at 2026-02-20 22:00 UTC
Nmap scan report for 10.10.0.14
Host is up (0.0015s latency).
All 1000 scanned ports on 10.10.0.14 are in ignored states.
Not shown: 1000 closed tcp ports (conn-refused)

Nmap done: 1 IP address (1 host up) scanned in 0.42 seconds
"#;
        let ports = parse_nmap_output(output);
        assert!(ports.is_empty(), "Empty nmap output should yield no ports");
    }

    #[test]
    fn test_parse_nmap_output_mixed_states() {
        let output = r#"PORT     STATE    SERVICE VERSION
22/tcp   open     ssh     OpenSSH 8.4p1
80/tcp   closed   http
443/tcp  filtered https
8080/tcp open     http-proxy
"#;
        let ports = parse_nmap_output(output);
        // Only open ports should be included
        assert_eq!(ports.len(), 2, "Only open ports should be in result");
        assert_eq!(ports[0].port, 22);
        assert_eq!(ports[0].service, "ssh");
        assert_eq!(ports[1].port, 8080);
        assert_eq!(ports[1].service, "http-proxy");
    }

    #[tokio::test]
    async fn test_port_scan_rate_limit_enforced() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:20").await;

        // Insert a scan result just now
        sqlx::query(r#"INSERT INTO port_scans (device_id, result_json) VALUES (?, '[]')"#)
            .bind(&device_id)
            .execute(&pool)
            .await
            .unwrap();

        // Check rate limit — should be enforced (< 60s ago)
        let result = check_port_scan_rate_limit(&pool, &device_id).await.unwrap();
        assert!(
            result.is_some(),
            "Rate limit should be enforced within 60s of last scan"
        );
        let remaining = result.unwrap();
        assert!(
            remaining > 0 && remaining <= 60,
            "Retry-after should be between 1 and 60, got {remaining}"
        );
    }

    #[tokio::test]
    async fn test_port_scan_stores_result() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:21").await;

        let ports = vec![PortEntry {
            port: 22,
            protocol: "tcp".to_string(),
            state: "open".to_string(),
            service: "ssh".to_string(),
            version: "OpenSSH 8.4".to_string(),
        }];
        let result_json = serde_json::to_string(&ports).unwrap();

        // Store scan result
        sqlx::query(r#"INSERT INTO port_scans (device_id, result_json) VALUES (?, ?)"#)
            .bind(&device_id)
            .bind(&result_json)
            .execute(&pool)
            .await
            .unwrap();

        // Retrieve it
        let row = sqlx::query(
            r#"SELECT scanned_at, result_json FROM port_scans WHERE device_id = ? ORDER BY scanned_at DESC LIMIT 1"#,
        )
        .bind(&device_id)
        .fetch_one(&pool)
        .await
        .unwrap();

        let stored_json: String = row.try_get("result_json").unwrap();
        let stored_ports: Vec<PortEntry> = serde_json::from_str(&stored_json).unwrap();
        let scanned_at: String = row.try_get("scanned_at").unwrap();

        assert_eq!(stored_ports.len(), 1);
        assert_eq!(stored_ports[0].port, 22);
        assert_eq!(stored_ports[0].service, "ssh");
        assert!(
            !scanned_at.is_empty(),
            "scanned_at should be auto-populated"
        );
    }

    async fn catalog_fields(
        pool: &sqlx::SqlitePool,
        id: &str,
    ) -> (Option<String>, Option<String>, Option<String>, i32) {
        let r = sqlx::query("SELECT owner, tags, notes, is_known FROM devices WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
        (
            r.get("owner"),
            r.get("tags"),
            r.get("notes"),
            r.get::<i32, _>("is_known"),
        )
    }

    #[tokio::test]
    async fn owner_and_tag_diff_commit_together_or_not_at_all() {
        let pool = test_db().await;
        let id = insert_test_device(&pool, "02:00:5e:00:00:74").await;
        let start = UpdateDevice {
            owner: Some("Alex".into()),
            tags: Some("server".into()),
            ..Default::default()
        };
        update_device_row(&pool, &id, &start).await.unwrap();

        // Owner and tag diff in one call.
        let body = UpdateDevice {
            owner: Some("Sam".into()),
            ..Default::default()
        };
        let add = TagEdit {
            add: vec!["media".to_string()],
            ..Default::default()
        };
        assert_eq!(update_device(&pool, &id, &body, &add).await.unwrap(), 1);
        assert_eq!(
            catalog_fields(&pool, &id).await,
            (Some("Sam".into()), Some("server,media".into()), None, 0)
        );

        // The tag write fails after the owner was written: neither change stays.
        sqlx::query(
            "CREATE TRIGGER fail_tag BEFORE UPDATE OF tags ON devices \
             WHEN NEW.tags LIKE '%boom%' BEGIN SELECT RAISE(ABORT, 'boom'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let body = UpdateDevice {
            owner: Some("Kim".into()),
            ..Default::default()
        };
        let add = TagEdit {
            add: vec!["boom".to_string()],
            ..Default::default()
        };
        assert!(update_device(&pool, &id, &body, &add).await.is_err());
        assert_eq!(
            catalog_fields(&pool, &id).await,
            (Some("Sam".into()), Some("server,media".into()), None, 0)
        );

        // Validation happens before any write.
        assert!(clean_tags(&["a,b".to_string()]).is_err());
        assert_eq!(
            update_device(&pool, "missing", &body, &add).await.unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn update_sets_and_clears_catalog_fields() {
        let pool = test_db().await;
        let id = insert_test_device(&pool, "AA:BB:CC:00:11:22").await;

        let set = UpdateDevice {
            owner: Some("Alex".into()),
            tags: Some("server,media".into()),
            notes: Some("rack 2".into()),
            is_known: Some(true),
            ..Default::default()
        };
        assert_eq!(update_device_row(&pool, &id, &set).await.unwrap(), 1);
        assert_eq!(
            catalog_fields(&pool, &id).await,
            (
                Some("Alex".into()),
                Some("server,media".into()),
                Some("rack 2".into()),
                1
            )
        );

        // Absent fields keep their value.
        let only_tags = UpdateDevice {
            tags: Some("server".into()),
            ..Default::default()
        };
        update_device_row(&pool, &id, &only_tags).await.unwrap();
        assert_eq!(
            catalog_fields(&pool, &id).await,
            (
                Some("Alex".into()),
                Some("server".into()),
                Some("rack 2".into()),
                1
            )
        );

        // An empty string clears the value.
        let clear = UpdateDevice {
            owner: Some(String::new()),
            tags: Some(String::new()),
            notes: Some(String::new()),
            ..Default::default()
        };
        update_device_row(&pool, &id, &clear).await.unwrap();
        assert_eq!(catalog_fields(&pool, &id).await, (None, None, None, 1));

        assert_eq!(
            update_device_row(&pool, "missing", &only_tags)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn insert_device_ip_records_a_current_address() {
        let pool = test_db().await;
        let id = insert_test_device(&pool, "AA:BB:CC:00:11:33").await;
        let now = chrono::Utc::now().to_rfc3339();
        insert_device_ip(&pool, &id, "192.0.2.10", &now)
            .await
            .unwrap();
        // A repeat is ignored, not an error.
        insert_device_ip(&pool, &id, "192.0.2.10", &now)
            .await
            .unwrap();
        let rows: Vec<(String, i32)> =
            sqlx::query_as("SELECT ip, is_current FROM device_ips WHERE device_id = ?")
                .bind(&id)
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(rows, vec![("192.0.2.10".to_string(), 1)]);
    }
}
