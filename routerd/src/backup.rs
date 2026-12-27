//! The file that `ctl backup` writes and `ctl import` reads.
//!
//! ```json
//! {"format": "panoptikon-routerd/backup/v1",
//!  "document": {"schema": "panoptikon.routerd/v1", "requires": [], "resources": {}},
//!  "provenance": {"record": {}, "device_signature": {"key_id": "...", "signature": "..."}},
//!  "local_policy": {"management": []},
//!  "secret_slots": ["pppoe-password", "pppoe-user"],
//!  "device_signature": {"key_id": "...", "signature": "..."}}
//! ```
//!
//! `provenance`, `local_policy` and the last `device_signature` are `null` if the device has
//! none. The file has the names of the secret slots and no value, and no key but public ones.
//!
//! There are two signatures of the device. The one in `provenance` is from the confirm and says
//! that this document was confirmed. It does not cover the policy and the slots, so the last one,
//! from the time of the backup, covers the whole file: the domain string
//! `panoptikon-routerd/backup/v1`, a zero byte and the canonical JSON of the file without that
//! field. [`Backup::verify`] wants both, from one key.

use std::collections::BTreeSet;

use anyhow::{anyhow, ensure, Context, Result};
use routerd_engine::canonical::{digest, to_canonical};
use routerd_engine::object::Object;
use routerd_engine::provenance::device_signature;
use routerd_engine::{DevicePurpose, DeviceSigner, PublicKey, SignedProvenance, SigningKey};
use routerd_protocol::common::SlotName;
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::transaction::{DeviceSignature, EvidenceType};
use routerd_protocol::{ErrorCode, ProtocolError, Wire};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::co_located::PolicyFile;

/// Longest file that is read.
pub const MAX_BACKUP: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Format {
    #[serde(rename = "panoptikon-routerd/backup/v1")]
    V1,
}

/// Everything in the file but the last signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backup {
    format: Format,
    #[serde(deserialize_with = "object")]
    pub document: DesiredState,
    #[serde(deserialize_with = "nullable_object")]
    pub provenance: Option<SignedProvenance>,
    #[serde(deserialize_with = "nullable_object")]
    pub local_policy: Option<PolicyFile>,
    /// The slots that were filled. Somebody has to fill them again on another device.
    #[serde(deserialize_with = "distinct")]
    pub secret_slots: BTreeSet<SlotName>,
    #[serde(deserialize_with = "nullable_signature")]
    device_signature: Option<DeviceSignature>,
}

fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(from: D) -> Result<T, D::Error> {
    Object::deserialize(from).map(|Object(found)| found)
}

/// The field may be `null` and may not be missing.
fn nullable_object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    from: D,
) -> Result<Option<T>, D::Error> {
    let found = Option::<Object<T>>::deserialize(from)?;
    Ok(found.map(|Object(found)| found))
}

fn nullable_signature<'de, D: Deserializer<'de>>(
    from: D,
) -> Result<Option<DeviceSignature>, D::Error> {
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct Strict(#[serde(deserialize_with = "device_signature")] DeviceSignature);
    Ok(Option::<Strict>::deserialize(from)?.map(|Strict(found)| found))
}

fn distinct<'de, D: Deserializer<'de>>(from: D) -> Result<BTreeSet<SlotName>, D::Error> {
    let listed = Vec::<SlotName>::deserialize(from)?;
    let count = listed.len();
    let slots = BTreeSet::from_iter(listed);
    if slots.len() < count {
        return Err(D::Error::custom("a slot is listed twice"));
    }
    Ok(slots)
}

impl Wire for Backup {
    fn validate(&self) -> Result<(), ProtocolError> {
        self.document.validate()?;
        let Some(SignedProvenance { record, .. }) = &self.provenance else {
            return Ok(());
        };
        if let Some(approval) = &record.approval {
            approval.validate().map_err(|error| {
                let place = error.path().unwrap_or_default();
                let place = format!("/provenance/record/approval{place}");
                ProtocolError::at(error.code, place, error.message.clone())
            })?;
        }
        if (record.evidence_type == EvidenceType::OperatorSigned) != record.approval.is_some() {
            return Err(ProtocolError::at(
                ErrorCode::SchemaInvalid,
                "/provenance/record/approval",
                "an approval belongs to operator_signed, which needs one",
            ));
        }
        Ok(())
    }
}

/// Any JSON in which no object has a field twice.
#[derive(Deserialize)]
#[serde(transparent)]
struct Raw(Value);

impl Wire for Raw {}

/// Why a backup counts as one without a valid signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsigned(pub String);

impl Backup {
    /// `key` is the one of the device, `None` before its first start.
    pub fn new(
        document: DesiredState,
        provenance: Option<SignedProvenance>,
        local_policy: Option<PolicyFile>,
        secret_slots: BTreeSet<SlotName>,
        key: Option<&SigningKey>,
    ) -> Result<Self> {
        let mut backup = Self {
            format: Format::V1,
            document,
            provenance,
            local_policy,
            secret_slots,
            device_signature: None,
        };
        if let Some(key) = key {
            let text = backup.signed_text()?;
            backup.device_signature = Some(DeviceSigner::sign(key, DevicePurpose::Backup, &text)?);
        }
        Ok(backup)
    }

    /// What the last signature covers.
    fn signed_text(&self) -> Result<String> {
        let mut file = serde_json::to_value(self).context("the backup does not encode")?;
        if let Some(fields) = file.as_object_mut() {
            fields.remove("device_signature");
        }
        Ok(to_canonical(&file)?)
    }

    pub fn encode(&self) -> Result<String> {
        Ok(format!("{}\n", to_canonical(self)?))
    }

    /// Read a file. There has to be nothing in it that is not understood here, at any depth. An
    /// error does not quote the file.
    pub fn decode(text: &[u8]) -> Result<Self> {
        let failed = |error: ProtocolError| {
            // It can have the name of a field in the file, which can have control characters.
            let place = error.path().unwrap_or_default().escape_debug().to_string();
            anyhow!("this is not a backup: {} {place}", error.message)
        };
        let Raw(raw) = Raw::decode(text).map_err(failed)?;
        ensure!(raw.is_object(), "this is not a backup: expected an object");
        let backup = Self::from_value(raw.clone()).map_err(failed)?;
        // For serde an array with the fields in their order is a struct too, and some structs of
        // the contract let unknown fields pass.
        ensure!(
            to_canonical(&raw).ok() == Some(to_canonical(&backup)?),
            "this is not a backup: some of it has another form than `ctl backup` writes"
        );
        Ok(backup)
    }

    /// Whether the device with this key has confirmed the document and made this backup, and
    /// nobody has changed it since.
    pub fn verify(&self, device: &PublicKey) -> Result<(), Unsigned> {
        let refuse = |reason: &str| Err(Unsigned(reason.to_owned()));
        let Some(provenance) = &self.provenance else {
            return refuse("it has no record of a confirm");
        };
        let Some(signature) = &self.device_signature else {
            return refuse("it is not signed");
        };
        if let Err(error) = provenance.verify(device) {
            return refuse(&format!("record of the confirm: {}", error.message));
        }
        if digest(&self.document).ok().as_ref() != Some(&provenance.record.document_digest) {
            return refuse("the document is not the one that was confirmed");
        }
        let signed = self
            .signed_text()
            .map_err(|error| Unsigned(error.to_string()))?;
        match device.verify_device(DevicePurpose::Backup, &signed, signature) {
            Ok(()) => Ok(()),
            Err(error) => refuse(&format!("backup as a whole: {}", error.message)),
        }
    }
}

#[cfg(test)]
mod tests {
    use routerd_engine::Provenance;
    use routerd_protocol::common::{Challenge, Generation, Sha256};
    use serde_json::json;

    use super::*;
    use crate::base::{approver, document, linux_json, uuid, variant};

    fn policy() -> PolicyFile {
        let path = json!({"interface": "eth1", "hardware": "02:00:00:00:00:02",
            "address": "192.0.2.1/24", "ports": [22, 443], "peers": ["192.0.2.0/24"]});
        PolicyFile::parse(json!({"management": [path]}).to_string().as_bytes()).unwrap()
    }

    fn provenance(doc: &DesiredState, key: &SigningKey) -> SignedProvenance {
        let sha256 = |digit: &str| Sha256::new(digit.repeat(64)).unwrap();
        let record = Provenance {
            device_id: uuid(0xd),
            store_epoch: uuid(0xe),
            boot_id: uuid(0xb),
            transaction_id: uuid(100),
            generation: Generation::new(2).unwrap(),
            base_generation: Generation::new(1).unwrap(),
            document_digest: digest(doc).unwrap(),
            manifest_digest: sha256("3"),
            plan_digest: sha256("2"),
            challenge: Challenge::new("0123456789abcdef0123456789abcdef").unwrap(),
            schema: doc.schema,
            routerd_version: "1.2.3".to_owned(),
            adapter_version: "1.2.3".to_owned(),
            evidence_type: EvidenceType::Local,
            approval: None,
            journal_hash: Some(sha256("4")),
        };
        record.sign(key).unwrap()
    }

    fn slots(names: &[&str]) -> BTreeSet<SlotName> {
        names.iter().map(|n| SlotName::new(*n).unwrap()).collect()
    }

    fn backup() -> Backup {
        let (doc, key) = (document(&linux_json()), approver("the device"));
        let provenance = provenance(&doc, &key);
        let slots = slots(&["pppoe-user", "pppoe-password"]);
        Backup::new(doc, Some(provenance), Some(policy()), slots, Some(&key)).unwrap()
    }

    fn reason(backup: &Backup, key: &str) -> String {
        backup.verify(approver(key).public()).unwrap_err().0
    }

    #[test]
    fn a_backup_is_read_as_it_was_written() {
        let backup = backup();
        let text = backup.encode().unwrap();
        let read = Backup::decode(text.as_bytes()).unwrap();
        assert_eq!(read, backup);
        read.verify(approver("the device").public()).unwrap();
        assert!(reason(&read, "another device").contains("another key"));

        // Somebody has formatted it. The signature is about the content.
        let value: Value = serde_json::from_str(&text).unwrap();
        let pretty = Backup::decode(format!("{value:#}").as_bytes()).unwrap();
        pretty.verify(approver("the device").public()).unwrap();

        let empty = Backup::new(
            document(&linux_json()),
            None,
            None,
            BTreeSet::new(),
            Some(&approver("the device")),
        );
        let empty = Backup::decode(empty.unwrap().encode().unwrap().as_bytes()).unwrap();
        assert!(reason(&empty, "the device").contains("no record of a confirm"));
    }

    /// Every part of the file on its own, with a value that is valid there.
    #[test]
    fn an_altered_part_is_noticed() {
        let good: Value = serde_json::from_str(&backup().encode().unwrap()).unwrap();
        let other = approver("the device");
        let doc = document(&variant(1));
        for (part, value) in [
            ("/document", json!(doc)),
            ("/provenance", json!(provenance(&doc, &other))),
            ("/provenance", Value::Null),
            ("/provenance/record/generation", json!(3)),
            ("/provenance/record/evidence_type", json!("operator")),
            ("/local_policy", Value::Null),
            ("/local_policy/management/0/ports", json!([22])),
            ("/secret_slots", json!(["pppoe-user"])),
            ("/secret_slots", json!([])),
            ("/device_signature", Value::Null),
            (
                "/device_signature",
                good["provenance"]["device_signature"].clone(),
            ),
        ] {
            let mut bad = good.clone();
            let place = bad.pointer_mut(part).unwrap();
            assert_ne!(*place, value, "{part}");
            *place = value;
            let read = Backup::decode(bad.to_string().as_bytes()).unwrap();
            assert!(!reason(&read, "the device").is_empty(), "{part}");
        }
        // Two parts that fit each other, and the key that has signed them is another one.
        let stranger = approver("another device");
        let mut forged = backup();
        forged.provenance = Some(provenance(&forged.document, &stranger));
        assert!(reason(&forged, "the device").contains("record of the confirm"));
        let forged = Backup::new(
            forged.document,
            backup().provenance,
            None,
            BTreeSet::new(),
            Some(&stranger),
        );
        assert!(reason(&forged.unwrap(), "the device").contains("as a whole"));

        // Signed by the device, as after a store that was edited: the record is about another
        // document.
        let key = approver("the device");
        let edited = Backup::new(doc, backup().provenance, None, BTreeSet::new(), Some(&key));
        let reason = reason(&edited.unwrap(), "the device");
        assert!(
            reason.contains("not the one that was confirmed"),
            "{reason}"
        );
    }

    /// A signature is not needed for this: `--unsigned` does not make sense of it either.
    #[test]
    fn an_approval_fits_its_evidence_and_its_scheme() {
        let good: Value = serde_json::from_str(&backup().encode().unwrap()).unwrap();
        let approval = json!({"scheme": "ed25519", "key_id": "a".repeat(64), "signature": "c2ln"});
        let read = |evidence: &str, approval: &Value| {
            let mut file = good.clone();
            file["provenance"]["record"]["evidence_type"] = json!(evidence);
            file["provenance"]["record"]["approval"] = approval.clone();
            Backup::decode(file.to_string().as_bytes()).map_err(|error| error.to_string())
        };
        read("operator_signed", &approval).unwrap();
        for evidence in ["local", "operator", "health_policy"] {
            read(evidence, &Value::Null).unwrap();
            let error = read(evidence, &approval).unwrap_err();
            assert!(error.contains("belongs to operator_signed"), "{error}");
        }
        let error = read("operator_signed", &Value::Null).unwrap_err();
        assert!(error.contains("belongs to operator_signed"), "{error}");

        let mut stray = approval.clone();
        stray["client_data"] = json!("e30");
        let mut half = stray.clone();
        half["scheme"] = json!("webauthn");
        for bad in [stray, half] {
            let error = read("operator_signed", &bad).unwrap_err();
            assert!(
                error.contains("/provenance/record/approval/scheme"),
                "{error}"
            );
        }
    }

    /// The values in the order of the declaration, which is a struct for serde.
    fn listed(value: &Value, fields: &str) -> Value {
        let fields: Vec<&str> = fields.split_whitespace().collect();
        assert_eq!(fields.len(), value.as_object().unwrap().len());
        json!(fields
            .into_iter()
            .map(|field| value.get(field).expect(field))
            .collect::<Vec<_>>())
    }

    #[test]
    fn a_file_has_one_form() {
        let text = backup().encode().unwrap();
        let good: Value = serde_json::from_str(&text).unwrap();
        let read = |text: &str| Backup::decode(text.as_bytes());
        read(&text).unwrap();
        let whole = "format document provenance local_policy secret_slots device_signature";
        assert!(read(&listed(&good, whole).to_string()).is_err());
        for (inner, fields) in [
            ("/document", "schema requires resources"),
            (
                "/document/resources/dns.resolver/host_overrides/0",
                "name addresses",
            ),
            ("/provenance", "record device_signature"),
            (
                "/provenance/record",
                "device_id store_epoch boot_id transaction_id generation base_generation document_digest \
                 manifest_digest plan_digest challenge schema routerd_version adapter_version \
                 evidence_type approval journal_hash",
            ),
            ("/provenance/device_signature", "key_id signature"),
            ("/local_policy", "management"),
            (
                "/local_policy/management/0",
                "interface hardware address ports peers",
            ),
            ("/device_signature", "key_id signature"),
        ] {
            let mut bad = good.clone();
            let place = bad.pointer_mut(inner).expect(inner);
            *place = listed(place, fields);
            assert!(read(&bad.to_string()).is_err(), "{inner}");
            let mut bad = good.clone();
            bad.pointer_mut(inner).unwrap()["more"] = json!(1);
            let error = read(&bad.to_string()).unwrap_err().to_string();
            assert!(error.contains("not a backup"), "{inner}: {error}");
        }
        for field in good.as_object().unwrap().keys() {
            let mut bad = good.clone();
            bad.as_object_mut().unwrap().remove(field);
            assert!(read(&bad.to_string()).is_err(), "{field}");
        }
        for (from, to) in [
            (
                "{\"device_signature\"",
                "{\"format\":\"x\",\"device_signature\"",
            ),
            ("\"requires\":", "\"requires\":[],\"requires\":"),
            ("backup/v1", "backup/v2"),
            ("[\"pppoe-password\"", "[\"pppoe-user\",\"pppoe-password\""),
            (
                "[\"pppoe-password\"",
                "[\"../device-key\",\"pppoe-password\"",
            ),
        ] {
            let bad = text.replacen(from, to, 1);
            assert_ne!(bad, text, "{from}");
            assert!(read(&bad).is_err(), "{to}");
        }
        for bad in ["", "null", "{}", "[]", &format!("{text}{text}")] {
            assert!(read(bad).is_err(), "{bad}");
        }
        let error = read("{\"\\u001b[2J\":1}").unwrap_err().to_string();
        assert!(!error.contains('\u{1b}'), "{error:?}");
        // What is in a file that is no backup is nobody's business.
        let error = read("{\"precious\":\"precious\"}").unwrap_err();
        assert!(!format!("{error:#}").contains(":\"precious"), "{error:#}");
    }
}
