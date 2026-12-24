//! Identifiers, revisions, checked strings and the error type.

use std::fmt;
use std::net::IpAddr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::decode::{nullable, present, Wire};

/// Largest integer that every JSON implementation represents exactly.
pub const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
/// Absolute limit for one frame.
pub const MAX_FRAME_BYTES: u32 = 8 * 1024 * 1024;
/// Smallest frame limit a peer may announce.
pub const MIN_FRAME_BYTES: u32 = 64 * 1024;

const MAX_MESSAGE_CHARS: usize = 1024;
const MAX_PATH_CHARS: usize = 256;
const MAX_DETAILS: usize = 100;

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_uuid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| is_hex(group, len))
}

/// `first` accepts the first byte, `rest` the others.
fn is_name(s: &str, max: usize, first: fn(u8) -> bool, rest: fn(u8) -> bool) -> bool {
    let bytes = s.as_bytes();
    (1..=max).contains(&bytes.len()) && first(bytes[0]) && bytes[1..].iter().all(|b| rest(*b))
}

fn is_capability_id(s: &str) -> bool {
    s.len() <= 96
        && s.split('.').all(|part| {
            is_name(
                part,
                96,
                |b| b.is_ascii_lowercase(),
                |b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_',
            )
        })
}

fn is_printable(s: &str) -> bool {
    !s.chars().any(|c| c.is_ascii_control())
}

fn is_prefix(s: &str) -> bool {
    let Some((address, length)) = s.split_once('/') else {
        return false;
    };
    let Ok(address) = address.parse::<IpAddr>() else {
        return false;
    };
    let max = if address.is_ipv4() { 32 } else { 128 };
    (1..=3).contains(&length.len())
        && length.bytes().all(|b| b.is_ascii_digit())
        && length.parse::<u16>().is_ok_and(|n| n <= max)
}

/// `edge` and `inner` list what is allowed besides lowercase letters and digits,
/// at the ends of the label and anywhere in it.
fn is_dns_label(s: &str, edge: &[u8], inner: &[u8]) -> bool {
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let bytes = s.as_bytes();
    let (Some(first), Some(last)) = (bytes.first(), bytes.last()) else {
        return false;
    };
    bytes.len() <= 63
        && [first, last].iter().all(|b| alnum(**b) || edge.contains(b))
        && bytes.iter().all(|b| alnum(*b) || inner.contains(b))
}

fn is_host_name(s: &str) -> bool {
    is_dns_label(s, b"", b"-")
}

fn is_dns_name(s: &str) -> bool {
    let (parents, last) = match s.rsplit_once('.') {
        Some((parents, last)) => (Some(parents), last),
        None => (None, s),
    };
    s.len() <= 253
        && is_host_name(last)
        && parents.is_none_or(|p| p.split('.').all(|label| is_dns_label(label, b"_", b"_-")))
}

/// Pins are compared as text, so a digest has exactly one valid form: the bits that the
/// last digit does not need are zero.
fn is_spki_pin(s: &str) -> bool {
    s.strip_prefix("sha256/")
        .and_then(|rest| rest.strip_suffix('='))
        .is_some_and(|b64| {
            b64.len() == 43
                && b64
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
                && b64.ends_with(|last| "AEIMQUYcgkosw048".contains(last))
        })
}

string_type!(
    /// Lowercase UUID.
    Uuid,
    is_uuid,
    "a lowercase UUID"
);
string_type!(
    /// Lowercase hexadecimal SHA-256.
    Sha256,
    |s| is_hex(s, 64),
    "64 lowercase hexadecimal digits"
);
string_type!(
    /// 128 random bits issued by routerd, in hexadecimal.
    Challenge,
    |s| is_hex(s, 32),
    "32 lowercase hexadecimal digits"
);
string_type!(
    /// Resource or feature name such as `firewall.nat`.
    CapabilityId,
    is_capability_id,
    "a dotted lowercase capability ID"
);
string_type!(
    /// Free text for people. Never rendered into a configuration directive.
    Label,
    |s| s.chars().count() <= 256 && is_printable(s),
    "at most 256 characters without control characters"
);
string_type!(
    /// The person or automation Core names. Audit only, never authorization.
    Actor,
    |s| !s.is_empty() && s.chars().count() <= 128 && is_printable(s),
    "1 to 128 characters without control characters"
);
string_type!(
    /// Linux interface name.
    IfName,
    |s| is_name(
        s,
        15,
        |b| b.is_ascii_alphanumeric(),
        |b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)
    ),
    "an interface name"
);
string_type!(
    /// Firewall zone. `self` means the device where a rule accepts it.
    ZoneName,
    |s| is_name(
        s,
        16,
        |b| b.is_ascii_lowercase(),
        |b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
    ),
    "a zone name"
);
string_type!(
    /// Name of a secret provisioned on the device.
    SlotName,
    |s| is_name(
        s,
        63,
        |b| b.is_ascii_lowercase(),
        |b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
    ),
    "a secret slot name"
);
string_type!(
    /// PPPoE service name.
    ServiceName,
    |s| {
        let valid = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b);
        is_name(s, 64, valid, valid)
    },
    "a PPPoE service name"
);
string_type!(
    /// IPv4 or IPv6 address. The text is kept as sent, so digests still match.
    Ip,
    |s| s.parse::<IpAddr>().is_ok(),
    "an IP address"
);
string_type!(
    /// IP address with a prefix length. Host bits may be set.
    Prefix,
    is_prefix,
    "an IP prefix"
);
string_type!(
    /// Lowercase MAC address.
    MacAddr,
    |s| s.split(':').count() == 6 && s.split(':').all(|part| is_hex(part, 2)),
    "a lowercase MAC address"
);
string_type!(
    /// One DNS label.
    HostName,
    is_host_name,
    "a host name"
);
string_type!(
    /// Lowercase domain name without a trailing dot.
    DnsName,
    is_dns_name,
    "a domain name"
);
string_type!(
    /// Target of a diagnostic probe. Neither form can start with `-`.
    ProbeTarget,
    |s| s.parse::<IpAddr>().is_ok() || is_dns_name(s),
    "an IP address or a domain name"
);
string_type!(
    /// Public key pin.
    SpkiPin,
    is_spki_pin,
    "sha256/ and a base64 SHA-256 digest"
);

/// String of at most `MAX` characters without further meaning in this crate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Text<const MAX: usize>(String);

impl<const MAX: usize> Text<MAX> {
    pub fn new(value: impl Into<String>) -> Result<Self, ProtocolError> {
        let value = value.into();
        if value.chars().count() > MAX {
            return Err(ProtocolError::new(
                ErrorCode::SchemaInvalid,
                format!("expected at most {MAX} characters"),
            ));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de, const MAX: usize> Deserialize<'de> for Text<MAX> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(d)?).map_err(|e| serde::de::Error::custom(e.message))
    }
}

/// List with at least one item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct NonEmpty<T>(Vec<T>);

impl<T> NonEmpty<T> {
    pub fn new(items: Vec<T>) -> Result<Self, ProtocolError> {
        if items.is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::SchemaInvalid,
                "expected at least one item",
            ));
        }
        Ok(Self(items))
    }
}

impl<T> std::ops::Deref for NonEmpty<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for NonEmpty<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(Vec::deserialize(d)?).map_err(|e| serde::de::Error::custom(e.message))
    }
}

bounded_int!(
    /// Number of a configuration generation. Only routerd allocates one, and no
    /// number is used twice. 0 is the adopted platform configuration.
    Generation, u64, 0, MAX_SAFE_INTEGER
);
bounded_int!(
    /// Transport port.
    Port, u16, 1, u16::MAX
);
bounded_int!(
    /// Frame size a peer accepts, in bytes.
    FrameLimit, u32, MIN_FRAME_BYTES, MAX_FRAME_BYTES
);
bounded_int!(
    /// Request number, unique in one session. Not an idempotency key.
    RequestId, u64, 1, MAX_SAFE_INTEGER
);

impl Generation {
    /// The number after this one, or `None` when the range is used up.
    pub fn successor(self) -> Option<Self> {
        Self::new(self.0 + 1).ok()
    }
}

/// Resources that a v1 desired state can describe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ResourceKind {
    #[serde(rename = "interfaces")]
    Interfaces,
    #[serde(rename = "routes")]
    Routes,
    #[serde(rename = "wan.pppoe")]
    WanPppoe,
    #[serde(rename = "firewall.filter")]
    FirewallFilter,
    #[serde(rename = "firewall.nat")]
    FirewallNat,
    #[serde(rename = "dhcp.v4")]
    DhcpV4,
    #[serde(rename = "dns.resolver")]
    DnsResolver,
}

impl ResourceKind {
    pub const ALL: [Self; 7] = [
        Self::Interfaces,
        Self::Routes,
        Self::WanPppoe,
        Self::FirewallFilter,
        Self::FirewallNat,
        Self::DhcpV4,
        Self::DnsResolver,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interfaces => "interfaces",
            Self::Routes => "routes",
            Self::WanPppoe => "wan.pppoe",
            Self::FirewallFilter => "firewall.filter",
            Self::FirewallNat => "firewall.nat",
            Self::DhcpV4 => "dhcp.v4",
            Self::DnsResolver => "dns.resolver",
        }
    }
}

/// A point in the history of one device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    /// Created with the routerd store. A reset or replaced device has a new one.
    pub store_epoch: Uuid,
    /// The last-known-good generation, 0 until the first confirm.
    pub confirmed_generation: Generation,
    #[serde(deserialize_with = "nullable")]
    pub confirmed_digest: Option<Sha256>,
    /// The highest number ever allocated, whatever became of it.
    pub head_generation: Generation,
}

impl Revision {
    /// Refuse a write that was prepared against another revision. `self` is the
    /// device's own revision. The error carries it, so that Core can reconcile.
    ///
    /// Every field counts. After a reverted attempt only `head_generation` differs,
    /// and a different `store_epoch` means another device history.
    pub fn check_expected(&self, expected: &Revision) -> Result<(), ProtocolError> {
        if self == expected {
            return Ok(());
        }
        let mut error = ProtocolError::new(
            ErrorCode::StaleGeneration,
            "the expected revision is not the current revision of the device",
        );
        error.revision = Some(Box::new(self.clone()));
        Err(error)
    }
}

impl Wire for Revision {
    fn validate(&self) -> Result<(), ProtocolError> {
        if self.confirmed_generation > self.head_generation {
            return Err(ProtocolError::at(
                ErrorCode::SchemaInvalid,
                "/confirmed_generation",
                "must not be higher than head_generation",
            ));
        }
        if (self.confirmed_generation == Generation::MIN) != self.confirmed_digest.is_none() {
            return Err(ProtocolError::at(
                ErrorCode::SchemaInvalid,
                "/confirmed_digest",
                "must be null exactly when confirmed_generation is 0",
            ));
        }
        Ok(())
    }
}

macro_rules! error_codes {
    ($($variant:ident = $name:literal,)*) => {
        /// Error codes on the wire.
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub enum ErrorCode {
            $($variant,)*
            /// A code from a newer peer. Treated as a non-retryable failure.
            Unknown(String),
        }

        impl ErrorCode {
            /// Every code this crate knows.
            pub const KNOWN: &'static [Self] = &[$(Self::$variant,)*];

            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $name,)*
                    Self::Unknown(name) => name,
                }
            }
        }

        impl From<String> for ErrorCode {
            fn from(name: String) -> Self {
                match name.as_str() {
                    $($name => Self::$variant,)*
                    _ => Self::Unknown(name),
                }
            }
        }
    };
}

error_codes! {
    BadFrame = "bad_frame",
    PeerNotAuthorized = "peer_not_authorized",
    IdentityMismatch = "identity_mismatch",
    GrantMissing = "grant_missing",
    ProtocolUnsupported = "protocol_unsupported",
    OperationUnsupported = "operation_unsupported",
    UnknownField = "unknown_field",
    SchemaUnsupported = "schema_unsupported",
    SchemaInvalid = "schema_invalid",
    CapabilityMissing = "capability_missing",
    CapabilityChanged = "capability_changed",
    LocalPolicyViolation = "local_policy_violation",
    SecretMissing = "secret_missing",
    StaleGeneration = "stale_generation",
    PlanChanged = "plan_changed",
    DriftDetected = "drift_detected",
    IdempotencyConflict = "idempotency_conflict",
    TransactionOpen = "transaction_open",
    TransactionUnknown = "transaction_unknown",
    TransactionDecided = "transaction_decided",
    TransactionExpired = "transaction_expired",
    ConfirmNotReady = "confirm_not_ready",
    ConfirmChallengeInvalid = "confirm_challenge_invalid",
    EvidenceInsufficient = "evidence_insufficient",
    ApprovalInvalid = "approval_invalid",
    PathEvidenceInsufficient = "path_evidence_insufficient",
    ConfirmWindowOutOfRange = "confirm_window_out_of_range",
    WriteBlocked = "write_blocked",
    UnconfirmedBudget = "unconfirmed_budget",
    StoreUnavailable = "store_unavailable",
    AdapterCheckFailed = "adapter_check_failed",
    ArmFailed = "arm_failed",
    ApplyFailed = "apply_failed",
    RestoreFailed = "restore_failed",
    TooLarge = "too_large",
    Busy = "busy",
    Timeout = "timeout",
    Internal = "internal",
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ErrorCode {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ErrorCode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(Self::from)
    }
}

/// One finding inside a [`ProtocolError`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorDetail {
    /// JSON Pointer into the checked value.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub path: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub capability: Option<CapabilityId>,
    pub message: String,
}

/// The `Error` object of the contract, also used as the error type of this crate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ProtocolError {
    pub code: ErrorCode,
    pub message: String,
    /// The same request with the same IDs may be sent again.
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<ErrorDetail>,
    /// Current revision of the device, set for `stale_generation`.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub revision: Option<Box<Revision>>,
}

fn truncate(text: String, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

impl ProtocolError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            retryable: matches!(code, ErrorCode::Busy | ErrorCode::Timeout),
            code,
            message: truncate(message.into(), MAX_MESSAGE_CHARS),
            details: Vec::new(),
            revision: None,
        }
    }

    /// Error about the value at a JSON Pointer.
    pub fn at(code: ErrorCode, path: impl Into<String>, message: impl Into<String>) -> Self {
        let mut error = Self::new(code, message);
        error.details.push(ErrorDetail {
            path: Some(truncate(path.into(), MAX_PATH_CHARS)),
            capability: None,
            message: error.message.clone(),
        });
        error
    }

    /// `capability_missing` with one detail per ID.
    pub(crate) fn capabilities_missing(missing: impl IntoIterator<Item = CapabilityId>) -> Self {
        let mut error = Self::new(
            ErrorCode::CapabilityMissing,
            "the device does not offer everything this document needs",
        );
        error.details = missing
            .into_iter()
            .take(MAX_DETAILS)
            .map(|id| ErrorDetail {
                path: None,
                message: format!("{id} is not available"),
                capability: Some(id),
            })
            .collect();
        error
    }

    /// Put `prefix` in front of every path, after a check on a nested value.
    pub(crate) fn within(mut self, prefix: &str) -> Self {
        for detail in &mut self.details {
            if let Some(path) = &mut detail.path {
                path.insert_str(0, prefix);
            }
        }
        self
    }

    /// Pointer of the first finding that has one.
    pub fn path(&self) -> Option<&str> {
        self.details.iter().find_map(|d| d.path.as_deref())
    }

    /// Whether Core may repeat the request. False for a code it does not know.
    pub fn may_retry(&self) -> bool {
        self.retryable && !matches!(self.code, ErrorCode::Unknown(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn revision(confirmed: u64, head: u64) -> Revision {
        Revision {
            store_epoch: Uuid::new("0c7f2a52-55a0-4f0a-8b43-3d9a6b1f7c10").unwrap(),
            confirmed_generation: Generation::new(confirmed).unwrap(),
            confirmed_digest: (confirmed > 0).then(|| Sha256::new("1".repeat(64)).unwrap()),
            head_generation: Generation::new(head).unwrap(),
        }
    }

    #[test]
    fn typed_strings_refuse_injection() {
        for hostile in [
            "eth0; reboot",
            "eth0\nup /bin/sh",
            "$(id)",
            "`id`",
            "-f",
            "--config=/etc/passwd",
            "../../etc/shadow",
            "eth0|nc",
            "eth0\0",
            "",
        ] {
            assert!(IfName::new(hostile).is_err(), "IfName {hostile:?}");
            assert!(ZoneName::new(hostile).is_err(), "ZoneName {hostile:?}");
            assert!(HostName::new(hostile).is_err(), "HostName {hostile:?}");
            assert!(DnsName::new(hostile).is_err(), "DnsName {hostile:?}");
            assert!(ProbeTarget::new(hostile).is_err(), "Probe {hostile:?}");
            assert!(SlotName::new(hostile).is_err(), "SlotName {hostile:?}");
            assert!(Ip::new(hostile).is_err(), "Ip {hostile:?}");
            assert!(Prefix::new(hostile).is_err(), "Prefix {hostile:?}");
            assert!(CapabilityId::new(hostile).is_err(), "Cap {hostile:?}");
        }
        assert!(Label::new("two\nlines").is_err());
        assert!(Actor::new("").is_err());
    }

    #[test]
    fn typed_strings_accept_the_documented_forms() {
        for ok in ["eth0", "br-lan", "eth0.20", "a23456789012345"] {
            assert!(IfName::new(ok).is_ok(), "{ok}");
        }
        assert!(IfName::new("a234567890123456").is_err());
        for ok in ["192.0.2.0/24", "192.0.2.1/32", "2001:db8::/32", "::/0"] {
            assert!(Prefix::new(ok).is_ok(), "{ok}");
        }
        for bad in [
            "192.0.2.0/33",
            "192.0.2.0/+8",
            "192.0.2.0",
            "2001:db8::/129",
        ] {
            assert!(Prefix::new(bad).is_err(), "{bad}");
        }
        for ok in ["example.test", "_dmarc.example.test", "router", "a-b.c"] {
            assert!(DnsName::new(ok).is_ok(), "{ok}");
        }
        for bad in ["Example.test", "a..b", "a.", ".a", "a-.b", "a._b"] {
            assert!(DnsName::new(bad).is_err(), "{bad}");
        }
        assert!(MacAddr::new("02:00:00:00:00:01").is_ok());
        assert!(MacAddr::new("02:00:00:00:00:0G").is_err());
        assert!(SpkiPin::new(format!("sha256/{}=", "A".repeat(43))).is_ok());
        assert!(SpkiPin::new(format!("sha1/{}=", "A".repeat(43))).is_err());
        assert!(SpkiPin::new(format!("sha256/{}B=", "A".repeat(42))).is_err());
        assert!(Uuid::new("0C7F2A52-55a0-4f0a-8b43-3d9a6b1f7c10").is_err());
    }

    #[test]
    fn every_revision_field_makes_a_request_stale() {
        let current = revision(42, 45);
        assert!(current.check_expected(&current).is_ok());

        let mut other_epoch = current.clone();
        other_epoch.store_epoch = Uuid::new("00000000-0000-4000-8000-000000000000").unwrap();
        let mut other_digest = current.clone();
        other_digest.confirmed_digest = Some(Sha256::new("2".repeat(64)).unwrap());
        for expected in [
            revision(38, 45),
            revision(42, 44),
            revision(42, 46),
            other_epoch,
            other_digest,
        ] {
            let e = current.check_expected(&expected).unwrap_err();
            assert_eq!(e.code, ErrorCode::StaleGeneration);
            assert_eq!(e.revision.as_deref(), Some(&current));
            assert!(!e.may_retry());
        }
    }

    #[test]
    fn revision_must_be_consistent() {
        assert!(revision(0, 3).validate().is_ok());
        assert!(revision(4, 3).validate().is_err());
        let mut no_digest = revision(3, 3);
        no_digest.confirmed_digest = None;
        assert!(no_digest.validate().is_err());
    }

    #[test]
    fn generations_only_count_up_and_stop_at_the_limit() {
        assert_eq!(Generation::MIN.successor(), Generation::new(1).ok());
        assert_eq!(Generation::MAX.successor(), None);
    }

    #[test]
    fn error_codes_round_trip_and_unknown_codes_never_retry() {
        for code in ErrorCode::KNOWN {
            assert_eq!(ErrorCode::from(code.as_str().to_owned()), *code);
        }
        let mut e = ProtocolError::new(ErrorCode::from("from_the_future".to_owned()), "x");
        e.retryable = true;
        assert!(!e.may_retry());
        assert!(ProtocolError::new(ErrorCode::Busy, "x").may_retry());
    }

    #[test]
    fn error_text_is_bounded() {
        let e = ProtocolError::at(ErrorCode::UnknownField, "é".repeat(9000), "é".repeat(9000));
        assert_eq!(e.message.chars().count(), MAX_MESSAGE_CHARS);
        assert_eq!(e.path().unwrap().chars().count(), MAX_PATH_CHARS);
    }

    #[test]
    fn resource_names_match_their_wire_form() {
        for kind in ResourceKind::ALL {
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
        }
    }
}
